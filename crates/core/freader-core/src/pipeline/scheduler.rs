//! 渲染任务类型、优先级调度与 worker 循环。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crossbeam_channel::{Receiver, Sender, select_biased};

use super::cache::{CacheState, TileKey};
use crate::engine::{DocError, OwnedBitmap, TileRequest};

/// 单个 worker 持有的独立渲染器。
///
/// `reusable` 是同字节容量的旧位图，渲染器可以直接覆盖其像素以减少分配；也可以忽略并返回新位图。
pub trait TileWorker: Send {
    /// 渲染一个裁切块。`Ok(None)` 表示该请求没有可渲染内容。
    ///
    /// # Errors
    ///
    /// 渲染失败时返回错误，管线会将其包装为 [`TileRenderStatus::Failed`] 交付调用方。
    fn render_tile(
        &mut self,
        request: &TileRequest,
        reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError>;
}

/// 为每个 worker 创建独立渲染器；同一工厂会被 `RenderPipeline::new` 调用多次。
pub trait TileWorkerFactory: Send + Sync {
    /// 构建一个尚未绑定到线程的渲染器。
    ///
    /// # Errors
    ///
    /// 依赖不可用或后端初始化失败时返回错误，`RenderPipeline::new` 会中止创建。
    fn build(&self) -> Result<Box<dyn TileWorker>, DocError>;
}

/// 调度优先级：当前可见区域总是先于预取。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderPriority {
    /// 当前视口需要的块。
    Visible,
    /// 预取或预热块，只在没有可见任务时运行。
    Prefetch,
}

/// `RenderPipeline::request` 的结果，调用方无需等待渲染完成。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestState {
    /// 已入队，将会有一次对应 epoch 的结果。
    Queued,
    /// 同一块、同一 epoch 已经在途，不会重复排队。
    AlreadyInFlight,
    /// 命中缓存，可直接调用 `cached_tile` 获取副本。
    Cached,
    /// 请求 epoch 落后于当前 epoch，任务被丢弃。
    Stale,
    /// 裁切矩形为空或越出可表示范围，无法提交。
    Rejected,
    /// worker 通道已关闭，任务无法入队。
    Unavailable,
}

/// 一个 tile 的渲染结果分类。
#[derive(Debug)]
pub enum TileRenderStatus {
    /// 已渲染的紧凑位图（可带少量复用容量）。
    Ready(OwnedBitmap),
    /// worker 明确表示没有可渲染内容。
    Empty,
    /// worker 返回错误或非法位图。
    Failed(String),
}

/// 管线投递的一次完成结果；`request` 携带页、缩放、裁切与 epoch。
#[derive(Debug)]
pub struct TileRenderResult {
    /// 原始请求。
    pub request: TileRequest,
    /// 渲染状态。
    pub status: TileRenderStatus,
}

pub(crate) struct PipelineShared {
    pub(crate) cache: Mutex<CacheState>,
    pub(crate) epoch: AtomicU64,
    pub(crate) closing: AtomicBool,
    pub(crate) results: Sender<TileRenderResult>,
}

impl PipelineShared {
    pub(crate) fn new(cache: CacheState, results: Sender<TileRenderResult>) -> Self {
        Self {
            cache: Mutex::new(cache),
            epoch: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            results,
        }
    }

    pub(crate) fn lock_cache(&self) -> MutexGuard<'_, CacheState> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn is_current_epoch(&self, epoch: u64) -> bool {
        epoch >= self.epoch.load(Ordering::Acquire)
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }
}

/// 每个 worker 线程的入口。
pub(crate) fn worker_loop(
    mut worker: Box<dyn TileWorker>,
    visible_rx: Receiver<TileRequest>,
    prefetch_rx: Receiver<TileRequest>,
    shared: Arc<PipelineShared>,
) {
    loop {
        if shared.is_closing() {
            break;
        }
        let request = select_biased! {
            recv(visible_rx) -> received => received,
            recv(prefetch_rx) -> received => received,
        };
        let Ok(request) = request else {
            break;
        };
        if shared.is_closing() {
            break;
        }
        let key = TileKey::from_request(&request);
        let epoch = request.epoch;
        if !shared.is_current_epoch(epoch) {
            shared.lock_cache().unmark_inflight(&key, epoch);
            continue;
        }

        let reusable = shared.lock_cache().acquire_buffer(&request.rect);
        let status = match worker.render_tile(&request, reusable) {
            Ok(Some(bitmap))
                if bitmap.width == request.rect.w
                    && bitmap.height == request.rect.h
                    && bitmap.is_valid() =>
            {
                TileRenderStatus::Ready(bitmap)
            }
            Ok(Some(_)) => TileRenderStatus::Failed(
                "worker 返回的位图与请求尺寸不符或不满足 RGBA8 约束".to_owned(),
            ),
            Ok(None) => TileRenderStatus::Empty,
            Err(error) => TileRenderStatus::Failed(error.to_string()),
        };
        let _ = shared.results.send(TileRenderResult { request, status });
    }
}
