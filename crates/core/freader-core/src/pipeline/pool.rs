//! 多线程 tile 渲染管线：优先级队列、去重、epoch 过滤、LRU 缓存与缓冲复用。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};

use super::cache::{CacheState, TileKey, valid_tile_rect};
use super::scheduler::{
    PipelineShared, RenderPriority, RequestState, SharedTileRenderResult, SharedTileRenderStatus,
    TileRenderResult, TileRenderStatus, TileWorkerFactory, worker_loop,
};
use crate::engine::{DocError, OwnedBitmap, SharedBitmap, TileRequest};

/// 默认缓存总预算：256 MiB。
pub const DEFAULT_MEMORY_BUDGET_BYTES: usize = 256 * 1024 * 1024;

/// 自动 worker 数量的上限。
pub const AUTO_WORKER_CAP: usize = 16;

/// 显式配置允许的最大 worker 数量。
pub const MAX_WORKER_COUNT: usize = 64;

/// 完成结果队列最多保留的未取走结果数。
///
/// 队列满后 worker 会阻塞在下一次投递，等待调用方 `poll` 腾出位置；这样即使调用方
/// 短暂被抢占，也不会在通道里无限囤积完整位图；上限不随 worker 数增长。
const MAX_PENDING_RESULTS: usize = 4;

/// 建议默认 worker 数：可用逻辑核数减一，至少 1，最多 [`AUTO_WORKER_CAP`]。
pub fn automatic_worker_count() -> usize {
    let available = thread::available_parallelism().map_or(1, |count| count.get());
    available.saturating_sub(1).clamp(1, AUTO_WORKER_CAP)
}

/// 渲染管线配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineConfig {
    /// `None` 使用 [`automatic_worker_count`]；显式值必须在 `1..=64`。
    pub workers: Option<usize>,
    /// LRU 缓存与复用池共享的总字节预算；默认 256 MiB。
    pub memory_budget_bytes: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            workers: None,
            memory_budget_bytes: DEFAULT_MEMORY_BUDGET_BYTES,
        }
    }
}

/// 管线运行统计快照。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineStats {
    /// 实际启动的 worker 数。
    pub worker_count: usize,
    /// 配置的总预算。
    pub memory_budget_bytes: usize,
    /// LRU 缓存可用的容量。
    pub cache_capacity_bytes: usize,
    /// 当前缓存位图字节数。
    pub cache_bytes: usize,
    /// 当前缓存条目数。
    pub cache_entries: usize,
    /// 复用池保留的容量。
    pub pool_capacity_bytes: usize,
    /// 复用池当前字节数。
    pub pool_bytes: usize,
    /// 复用池当前位图数量。
    pub pool_buffers: usize,
    /// 缓存命中次数。
    pub cache_hits: u64,
    /// 请求未命中缓存的次数。
    pub cache_misses: u64,
    /// worker 从复用池取得旧位图的次数。
    pub reused_buffers: u64,
    /// 因 epoch 过期而被丢弃的完成结果数。
    pub stale_results_dropped: u64,
    /// 返回失败的完成结果数。
    pub failed_results: u64,
    /// 已向调用方交付的完成结果数。
    pub completed_results: u64,
}

/// 多线程 tile 渲染管线。
///
/// `request` 只负责入队；worker 完成后通过 `poll` 交付结果。调用方用 `set_epoch` 或更大的请求 epoch
/// 推进视口代数，旧代结果会被丢弃，正在执行的旧任务也不会污染缓存。
pub struct RenderPipeline {
    shared: Arc<PipelineShared>,
    visible_tx: Option<Sender<TileRequest>>,
    prefetch_tx: Option<Sender<TileRequest>>,
    results_rx: Option<Receiver<SharedTileRenderResult>>,
    handles: Vec<JoinHandle<()>>,
    worker_count: usize,
    memory_budget_bytes: usize,
}

impl RenderPipeline {
    /// 创建管线并为每个 worker 调用一次 `factory.build`。
    ///
    /// # Errors
    ///
    /// worker 数非法时返回 `DocError::Unsupported`；工厂错误原样传播；
    /// 线程创建失败转换为 `DocError::Io`。
    pub fn new(
        config: PipelineConfig,
        factory: Arc<dyn TileWorkerFactory>,
    ) -> Result<Self, DocError> {
        let worker_count = config.workers.unwrap_or_else(automatic_worker_count);
        if worker_count == 0 || worker_count > MAX_WORKER_COUNT {
            return Err(DocError::Unsupported(format!(
                "渲染 worker 数必须在 1..={MAX_WORKER_COUNT}，收到 {worker_count}"
            )));
        }

        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            workers.push(factory.build()?);
        }

        let (visible_tx, visible_rx) = unbounded::<TileRequest>();
        let (prefetch_tx, prefetch_rx) = unbounded::<TileRequest>();
        // 未轮询的完成结果持有完整位图；有界队列把完成结果的数量限制在固定常数，
        // 主线程被抢占时 worker 会通过反压暂停继续渲染，不再无限囤积结果。
        let result_capacity = worker_count.min(MAX_PENDING_RESULTS);
        let (result_tx, results_rx) = bounded::<SharedTileRenderResult>(result_capacity);
        let shared = Arc::new(PipelineShared::new(
            CacheState::new(config.memory_budget_bytes),
            result_tx,
        ));

        let mut handles = Vec::with_capacity(worker_count);
        for (index, worker) in workers.into_iter().enumerate() {
            let visible = visible_rx.clone();
            let prefetch = prefetch_rx.clone();
            let worker_shared = Arc::clone(&shared);
            let spawned = thread::Builder::new()
                .name(format!("freader-render-{index}"))
                .spawn(move || worker_loop(worker, visible, prefetch, worker_shared));
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    shared.closing.store(true, Ordering::Release);
                    drop(visible_tx);
                    drop(prefetch_tx);
                    drop(results_rx);
                    for handle in handles {
                        let _ = handle.join();
                    }
                    return Err(DocError::Io(error));
                }
            }
        }
        drop(visible_rx);
        drop(prefetch_rx);
        Ok(Self {
            shared,
            visible_tx: Some(visible_tx),
            prefetch_tx: Some(prefetch_tx),
            results_rx: Some(results_rx),
            handles,
            worker_count,
            memory_budget_bytes: config.memory_budget_bytes,
        })
    }

    /// 当前实际 worker 数量。
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// 设置当前 epoch；只会向前推进，传入旧值不会回退。
    pub fn set_epoch(&self, epoch: u64) {
        self.shared.epoch.fetch_max(epoch, Ordering::AcqRel);
    }

    /// 当前 epoch。
    pub fn epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::Acquire)
    }

    /// 提交一个渲染请求。非法矩形或旧 epoch 不会入队。
    pub fn request(&self, request: TileRequest, priority: RenderPriority) -> RequestState {
        if !valid_tile_rect(&request.rect) {
            return RequestState::Rejected;
        }
        let current = self.shared.epoch.fetch_max(request.epoch, Ordering::AcqRel);
        if request.epoch < current {
            return RequestState::Stale;
        }
        let key = TileKey::from_request(&request);
        {
            let mut state = self.shared.lock_cache();
            if state.touch_cache_hit(&key) {
                return RequestState::Cached;
            }
            state.note_cache_miss();
            if !state.mark_inflight(key, request.epoch) {
                return RequestState::AlreadyInFlight;
            }
        }

        let sender = match priority {
            RenderPriority::Visible => self.visible_tx.as_ref(),
            RenderPriority::Prefetch => self.prefetch_tx.as_ref(),
        };
        let sent = sender.is_some_and(|sender| sender.send(request).is_ok());
        if !sent {
            self.shared.lock_cache().unmark_inflight(&key, request.epoch);
            return RequestState::Unavailable;
        }
        RequestState::Queued
    }

    /// 读取共享缓存位图；只增加引用计数，不存在或已淘汰时返回 `None`。
    pub fn cached_tile_shared(&self, request: &TileRequest) -> Option<SharedBitmap> {
        let key = TileKey::from_request(request);
        self.shared.lock_cache().cached(&key)
    }

    /// 读取一份独立的自有缓存位图；不存在或缓存已淘汰时返回 `None`。
    pub fn cached_tile(&self, request: &TileRequest) -> Option<OwnedBitmap> {
        self.cached_tile_shared(request).map(|bitmap| bitmap.to_owned())
    }

    /// 非阻塞取出一条共享位图完成结果；过期结果会被丢弃并计入统计。
    ///
    /// 调用方持有的位图与缓存共享同一份像素，无需再为显示复制。
    pub fn poll_shared(&self) -> Option<SharedTileRenderResult> {
        loop {
            let result = self.results_rx.as_ref()?.try_recv().ok()?;
            let key = TileKey::from_request(&result.request);
            let epoch = result.request.epoch;
            if !self.shared.is_current_epoch(epoch) {
                let mut state = self.shared.lock_cache();
                state.unmark_inflight(&key, epoch);
                state.note_stale_result();
                continue;
            }

            let failed = matches!(&result.status, SharedTileRenderStatus::Failed(_));
            {
                let mut state = self.shared.lock_cache();
                state.unmark_inflight(&key, epoch);
                if let SharedTileRenderStatus::Ready(bitmap) = &result.status {
                    state.insert_cache(key, bitmap.clone());
                }
                state.note_completed(failed);
            }
            return Some(result);
        }
    }

    /// 非阻塞取出一条自有位图完成结果；过期结果会被丢弃并计入统计。
    ///
    /// 这是需要 [`OwnedBitmap`] 的旧调用方的兼容入口：读取 ready 结果时会复制一次像素。
    pub fn poll(&self) -> Option<TileRenderResult> {
        let result = self.poll_shared()?;
        let status = match result.status {
            SharedTileRenderStatus::Ready(bitmap) => TileRenderStatus::Ready(bitmap.into_owned()),
            SharedTileRenderStatus::Empty => TileRenderStatus::Empty,
            SharedTileRenderStatus::Failed(message) => TileRenderStatus::Failed(message),
        };
        Some(TileRenderResult {
            request: result.request,
            status,
        })
    }

    /// 当前统计快照。
    pub fn stats(&self) -> PipelineStats {
        let snapshot = self.shared.lock_cache().snapshot();
        PipelineStats {
            worker_count: self.worker_count,
            memory_budget_bytes: self.memory_budget_bytes,
            cache_capacity_bytes: snapshot.cache_capacity_bytes,
            cache_bytes: snapshot.cache_bytes,
            cache_entries: snapshot.cache_entries,
            pool_capacity_bytes: snapshot.pool_capacity_bytes,
            pool_bytes: snapshot.pool_bytes,
            pool_buffers: snapshot.pool_buffers,
            cache_hits: snapshot.cache_hits,
            cache_misses: snapshot.cache_misses,
            reused_buffers: snapshot.reused_buffers,
            stale_results_dropped: snapshot.stale_results_dropped,
            failed_results: snapshot.failed_results,
            completed_results: snapshot.completed_results,
        }
    }
}

impl Drop for RenderPipeline {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        drop(self.visible_tx.take());
        drop(self.prefetch_tx.take());
        // 先关闭结果接收端，唤醒因结果队列已满而阻塞在 send 的 worker。
        drop(self.results_rx.take());
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}
