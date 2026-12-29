//! T4 渲染管线集成测试：优先级、去重、LRU 预算、复用、epoch 与并行 worker。

#![cfg(feature = "demo")]

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use freader_core::engine::{DocError, OwnedBitmap, PageId, SharedBitmap, TileRequest, ZoomLevel};
use freader_core::pipeline::{
    PipelineConfig, RenderPipeline, RenderPriority, RequestState, SharedTileRenderResult,
    SharedTileRenderStatus, TileRenderResult, TileRenderStatus, TileWorker, TileWorkerFactory,
    automatic_worker_count,
};

type RenderFn = Box<
    dyn FnMut(&TileRequest, Option<OwnedBitmap>) -> Result<Option<OwnedBitmap>, DocError> + Send,
>;

struct FnWorker {
    render: RenderFn,
}

impl TileWorker for FnWorker {
    fn render_tile(
        &mut self,
        request: &TileRequest,
        reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError> {
        (self.render)(request, reusable)
    }
}

type SharedRenderFn = Box<
    dyn FnMut(&TileRequest, Option<SharedBitmap>) -> Result<Option<SharedBitmap>, DocError> + Send,
>;

struct SharedFnWorker {
    render: SharedRenderFn,
}

impl TileWorker for SharedFnWorker {
    fn render_tile(
        &mut self,
        _request: &TileRequest,
        _reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError> {
        unreachable!("共享位图测试只应调用 render_tile_shared")
    }

    fn render_tile_shared(
        &mut self,
        request: &TileRequest,
        reusable: Option<SharedBitmap>,
    ) -> Result<Option<SharedBitmap>, DocError> {
        (self.render)(request, reusable)
    }
}

type WorkerBuilder = Box<dyn Fn(usize) -> Result<Box<dyn TileWorker>, DocError> + Send + Sync>;

struct FnFactory {
    builds: Arc<AtomicUsize>,
    make: WorkerBuilder,
}

impl TileWorkerFactory for FnFactory {
    fn build(&self) -> Result<Box<dyn TileWorker>, DocError> {
        let index = self.builds.fetch_add(1, Ordering::SeqCst);
        (self.make)(index)
    }
}

fn factory<F>(make: F) -> Arc<FnFactory>
where
    F: Fn(usize) -> Result<Box<dyn TileWorker>, DocError> + Send + Sync + 'static,
{
    Arc::new(FnFactory {
        builds: Arc::new(AtomicUsize::new(0)),
        make: Box::new(make),
    })
}

fn worker<F>(render: F) -> Result<Box<dyn TileWorker>, DocError>
where
    F: FnMut(&TileRequest, Option<OwnedBitmap>) -> Result<Option<OwnedBitmap>, DocError>
        + Send
        + 'static,
{
    Ok(Box::new(FnWorker {
        render: Box::new(render),
    }))
}

fn request(page: usize, w: u32, h: u32, epoch: u64) -> TileRequest {
    TileRequest {
        page: PageId(page),
        zoom: ZoomLevel::default(),
        rect: freader_core::engine::TileRect { x: 0, y: 0, w, h },
        epoch,
    }
}

fn pattern(
    request: &TileRequest,
    reusable: Option<OwnedBitmap>,
) -> Result<Option<OwnedBitmap>, DocError> {
    let row_bytes = request.rect.w as usize * 4;
    let required = row_bytes * request.rect.h as usize;
    let mut bitmap = match reusable {
        Some(mut bitmap) if bitmap.pixels.len() >= required => {
            bitmap.width = request.rect.w;
            bitmap.height = request.rect.h;
            bitmap.stride = row_bytes as u32;
            bitmap
        }
        _ => OwnedBitmap::from_rgba(request.rect.w, request.rect.h, vec![0; required])
            .ok_or_else(|| DocError::Format("无法构造测试位图".to_owned()))?,
    };
    for (index, byte) in bitmap.pixels[..required].iter_mut().enumerate() {
        *byte = (index as u8)
            .wrapping_add(request.page.0 as u8)
            .wrapping_add(request.rect.w as u8);
    }
    Ok(Some(bitmap))
}

fn shared_pattern(
    request: &TileRequest,
    reusable: Option<SharedBitmap>,
) -> Result<Option<SharedBitmap>, DocError> {
    let row_bytes = request.rect.w as usize * 4;
    let stride = u32::try_from(row_bytes).map_err(|_| DocError::Format("行宽溢出".to_owned()))?;
    let required = row_bytes
        .checked_mul(request.rect.h as usize)
        .ok_or_else(|| DocError::Format("位图大小溢出".to_owned()))?;
    let mut bitmap = match reusable {
        Some(mut bitmap) if bitmap.is_unique() && bitmap.pixels().len() >= required => {
            assert!(
                bitmap.reshape(request.rect.w, request.rect.h, stride),
                "容量足够的独占缓冲必须能改成请求几何"
            );
            bitmap
        }
        _ => SharedBitmap::allocate(request.rect.w, request.rect.h)
            .ok_or_else(|| DocError::Format("无法构造共享位图".to_owned()))?,
    };
    let pixels = bitmap
        .pixels_mut()
        .ok_or_else(|| DocError::Format("测试 worker 未取得独占缓冲".to_owned()))?;
    for (index, byte) in pixels[..required].iter_mut().enumerate() {
        *byte = (index as u8)
            .wrapping_add(request.page.0 as u8)
            .wrapping_add(request.rect.w as u8);
    }
    Ok(Some(bitmap))
}

fn wait_for_shared(
    pipeline: &RenderPipeline,
    count: usize,
    timeout: Duration,
) -> Vec<SharedTileRenderResult> {
    let deadline = Instant::now() + timeout;
    let mut received = Vec::with_capacity(count);
    while received.len() < count {
        while let Some(result) = pipeline.poll_shared() {
            received.push(result);
        }
        if received.len() >= count {
            return received;
        }
        assert!(
            Instant::now() < deadline,
            "等待 {count} 个共享渲染结果超时，目前收到 {} 个",
            received.len()
        );
        thread::sleep(Duration::from_millis(1));
    }
    received
}

fn wait_for(pipeline: &RenderPipeline, count: usize, timeout: Duration) -> Vec<TileRenderResult> {
    let deadline = Instant::now() + timeout;
    let mut received = Vec::with_capacity(count);
    while received.len() < count {
        while let Some(result) = pipeline.poll() {
            received.push(result);
        }
        if received.len() >= count {
            return received;
        }
        assert!(
            Instant::now() < deadline,
            "等待 {count} 个渲染结果超时，目前收到 {} 个",
            received.len()
        );
        thread::sleep(Duration::from_millis(1));
    }
    received
}

fn wait_for_rendered(rendered: &AtomicUsize, minimum: usize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while rendered.load(Ordering::SeqCst) < minimum {
        assert!(
            Instant::now() < deadline,
            "等待至少 {minimum} 次渲染完成超时，目前 {} 次",
            rendered.load(Ordering::SeqCst)
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn ready_bitmap(result: TileRenderResult) -> OwnedBitmap {
    match result.status {
        TileRenderStatus::Ready(bitmap) => bitmap,
        other => panic!("期望 Ready，实际为 {other:?}"),
    }
}

#[derive(Default)]
struct GateState {
    entered: bool,
    released: bool,
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl Gate {
    fn enter_and_wait(&self) {
        let mut state = self.state.lock().expect("门闩互斥量未中毒");
        state.entered = true;
        self.changed.notify_all();
        while !state.released {
            state = self.changed.wait(state).expect("门闩等待未中毒");
        }
    }

    fn wait_until_entered(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().expect("门闩互斥量未中毒");
        while !state.entered {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "等待 worker 进入门闩超时");
            let (next, _) = self.changed.wait_timeout(state, remaining).expect("门闩等待未中毒");
            state = next;
        }
    }

    fn release(&self) {
        self.state.lock().expect("门闩互斥量未中毒").released = true;
        self.changed.notify_all();
        // 释放后短暂让出，使刚被唤醒的 worker 有机会完成。
        thread::yield_now();
    }
}

#[test]
fn worker_count_and_factory_build_are_validated() {
    let builds = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&builds);
    let never = factory(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        worker(|_, _| Ok(None))
    });

    let invalid = RenderPipeline::new(
        PipelineConfig {
            workers: Some(0),
            ..PipelineConfig::default()
        },
        Arc::clone(&never) as Arc<dyn TileWorkerFactory>,
    );
    assert!(matches!(invalid, Err(DocError::Unsupported(_))));
    assert_eq!(builds.load(Ordering::SeqCst), 0);

    let too_many = RenderPipeline::new(
        PipelineConfig {
            workers: Some(65),
            ..PipelineConfig::default()
        },
        never,
    );
    assert!(matches!(too_many, Err(DocError::Unsupported(_))));
    assert_eq!(builds.load(Ordering::SeqCst), 0);
    assert!((1..=16).contains(&automatic_worker_count()));

    let failing = factory(|index| {
        if index == 1 {
            Err(DocError::Format("第二个 worker 构建失败".to_owned()))
        } else {
            worker(|_, _| Ok(None))
        }
    });
    let failed = RenderPipeline::new(
        PipelineConfig {
            workers: Some(3),
            ..PipelineConfig::default()
        },
        Arc::clone(&failing) as Arc<dyn TileWorkerFactory>,
    );
    assert!(
        matches!(failed, Err(DocError::Format(message)) if message == "第二个 worker 构建失败")
    );
    assert_eq!(failing.builds.load(Ordering::SeqCst), 2);

    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(2),
            memory_budget_bytes: 4096,
        },
        factory(|_| worker(pattern)),
    )
    .expect("有效配置应创建管线");
    assert_eq!(pipeline.worker_count(), 2);
    assert_eq!(pipeline.epoch(), 0);
    assert_eq!(pipeline.stats().worker_count, 2);
}

#[test]
fn requests_cache_lru_and_reuse_stay_within_budget() {
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(1),
            memory_budget_bytes: 8192,
        },
        factory(|_| worker(pattern)),
    )
    .expect("创建单 worker 管线");

    for page in 0..10 {
        let tile = request(page, 16, 16, 0);
        assert_eq!(
            pipeline.request(tile, RenderPriority::Visible),
            RequestState::Queued
        );
        let mut received = wait_for(&pipeline, 1, Duration::from_secs(5));
        let bitmap = ready_bitmap(received.remove(0));
        assert_eq!((bitmap.width, bitmap.height, bitmap.stride), (16, 16, 64));
        assert_eq!(bitmap.pixels.len(), 16 * 16 * 4);
    }

    let stats = pipeline.stats();
    assert_eq!(stats.completed_results, 10);
    assert_eq!(stats.failed_results, 0);
    assert_eq!(stats.cache_misses, 10);
    assert_eq!(stats.cache_capacity_bytes, 7168);
    assert_eq!(stats.pool_capacity_bytes, 1024);
    assert_eq!(stats.cache_entries, 7);
    assert_eq!(stats.cache_bytes, 7168);
    assert_eq!(stats.pool_bytes, 1024);
    assert!(stats.reused_buffers >= 1, "复用池应被后续请求使用");
    assert!(stats.cache_bytes + stats.pool_bytes <= stats.memory_budget_bytes);
    assert_eq!(stats.memory_budget_bytes, 8192);
    assert_eq!(stats.pool_buffers, 1);

    let cached = request(9, 16, 16, 0);
    let hits_before = stats.cache_hits;
    assert_eq!(
        pipeline.request(cached, RenderPriority::Visible),
        RequestState::Cached
    );
    let clone = pipeline.cached_tile(&cached).expect("最近页应仍在 LRU 中");
    assert_eq!((clone.width, clone.height), (16, 16));
    let after = pipeline.stats();
    assert_eq!(after.cache_hits, hits_before + 1);
    assert_eq!(after.cache_misses, stats.cache_misses);
    assert_eq!(after.completed_results, stats.completed_results);
}

#[test]
fn visible_priority_precedes_prefetch_and_inflight_requests_deduplicate() {
    let gate = Arc::new(Gate::default());
    let blocked = Arc::clone(&gate);
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(1),
            memory_budget_bytes: 64 * 1024,
        },
        factory(move |_| {
            let blocked = Arc::clone(&blocked);
            worker(move |request, reusable| {
                if request.page.0 == 0 {
                    blocked.enter_and_wait();
                }
                pattern(request, reusable)
            })
        }),
    )
    .expect("创建单 worker 管线");

    let first = request(0, 16, 16, 0);
    assert_eq!(
        pipeline.request(first, RenderPriority::Visible),
        RequestState::Queued
    );
    assert_eq!(
        pipeline.request(first, RenderPriority::Visible),
        RequestState::AlreadyInFlight
    );
    gate.wait_until_entered(Duration::from_secs(5));

    let prefetch = request(1, 16, 16, 0);
    assert_eq!(
        pipeline.request(prefetch, RenderPriority::Prefetch),
        RequestState::Queued
    );
    assert_eq!(
        pipeline.request(prefetch, RenderPriority::Prefetch),
        RequestState::AlreadyInFlight
    );
    assert_eq!(
        pipeline.request(prefetch, RenderPriority::Visible),
        RequestState::AlreadyInFlight
    );
    let visible = request(2, 16, 16, 0);
    assert_eq!(
        pipeline.request(visible, RenderPriority::Visible),
        RequestState::Queued
    );
    assert_eq!(
        pipeline.request(visible, RenderPriority::Visible),
        RequestState::AlreadyInFlight
    );

    gate.release();
    let received = wait_for(&pipeline, 3, Duration::from_secs(5));
    let pages: Vec<usize> = received.iter().map(|result| result.request.page.0).collect();
    assert_eq!(pages, vec![0, 2, 1]);
    assert_eq!(pipeline.stats().completed_results, 3);
}

#[test]
fn stale_epoch_results_are_discarded_without_caching() {
    let gate = Arc::new(Gate::default());
    let blocked = Arc::clone(&gate);
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(1),
            memory_budget_bytes: 64 * 1024,
        },
        factory(move |_| {
            let blocked = Arc::clone(&blocked);
            worker(move |request, reusable| {
                if request.epoch == 1 && request.page.0 == 1 {
                    blocked.enter_and_wait();
                }
                pattern(request, reusable)
            })
        }),
    )
    .expect("创建单 worker 管线");

    let old = request(1, 16, 16, 1);
    assert_eq!(
        pipeline.request(old, RenderPriority::Visible),
        RequestState::Queued
    );
    gate.wait_until_entered(Duration::from_secs(5));

    pipeline.set_epoch(2);
    pipeline.set_epoch(1);
    assert_eq!(pipeline.epoch(), 2, "epoch 只能单调递增");
    assert_eq!(
        pipeline.request(old, RenderPriority::Visible),
        RequestState::Stale
    );
    assert_eq!(
        pipeline.request(request(7, 16, 16, 1), RenderPriority::Visible),
        RequestState::Stale
    );
    let fresh = request(2, 16, 16, 2);
    assert_eq!(
        pipeline.request(fresh, RenderPriority::Visible),
        RequestState::Queued
    );

    gate.release();
    let received = wait_for(&pipeline, 1, Duration::from_secs(5));
    assert_eq!(received[0].request, fresh);
    assert!(pipeline.cached_tile(&old).is_none(), "过期位图不得进入缓存");
    assert!(pipeline.cached_tile(&fresh).is_some());

    let stats = pipeline.stats();
    assert_eq!(stats.stale_results_dropped, 1);
    assert_eq!(stats.completed_results, 1);
    assert_eq!(stats.cache_entries, 1);
}

#[test]
fn invalid_requests_do_not_advance_the_epoch() {
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(1),
            memory_budget_bytes: 64 * 1024,
        },
        factory(|_| worker(pattern)),
    )
    .expect("创建单 worker 管线");

    let invalid = request(0, 0, 8, 99);
    assert_eq!(
        pipeline.request(invalid, RenderPriority::Visible),
        RequestState::Rejected
    );
    assert_eq!(pipeline.epoch(), 0, "非法请求不得推进 epoch");

    let valid = request(0, 8, 8, 0);
    assert_eq!(
        pipeline.request(valid, RenderPriority::Visible),
        RequestState::Queued
    );
    let received = wait_for(&pipeline, 1, Duration::from_secs(5));
    assert_eq!(received[0].request, valid);
    assert_eq!(pipeline.epoch(), 0);
}

#[test]
fn failed_empty_and_invalid_worker_results_are_reported() {
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(1),
            memory_budget_bytes: 64 * 1024,
        },
        factory(|_| {
            worker(|request, reusable| match request.page.0 {
                0 => Err(DocError::Format("模拟渲染失败".to_owned())),
                1 => Ok(None),
                2 => Ok(Some(
                    OwnedBitmap::from_rgba(1, 1, vec![0, 0, 0, 255])
                        .expect("构造非法尺寸的测试位图"),
                )),
                3 => pattern(request, reusable),
                _ => Ok(None),
            })
        }),
    )
    .expect("创建单 worker 管线");

    assert_eq!(
        pipeline.request(request(0, 8, 8, 0), RenderPriority::Visible),
        RequestState::Queued
    );
    let failed = wait_for(&pipeline, 1, Duration::from_secs(5)).remove(0);
    assert!(
        matches!(failed.status, TileRenderStatus::Failed(message) if message.contains("模拟渲染失败"))
    );

    assert_eq!(
        pipeline.request(request(1, 8, 8, 0), RenderPriority::Visible),
        RequestState::Queued
    );
    let empty = wait_for(&pipeline, 1, Duration::from_secs(5)).remove(0);
    assert!(matches!(empty.status, TileRenderStatus::Empty));

    assert_eq!(
        pipeline.request(request(2, 8, 8, 0), RenderPriority::Visible),
        RequestState::Queued
    );
    let invalid = wait_for(&pipeline, 1, Duration::from_secs(5)).remove(0);
    assert!(
        matches!(invalid.status, TileRenderStatus::Failed(message) if message.contains("位图"))
    );
    assert!(pipeline.cached_tile(&request(2, 8, 8, 0)).is_none());

    assert_eq!(
        pipeline.request(request(3, 8, 8, 0), RenderPriority::Visible),
        RequestState::Queued
    );
    let bitmap = ready_bitmap(wait_for(&pipeline, 1, Duration::from_secs(5)).remove(0));
    assert_eq!((bitmap.width, bitmap.height), (8, 8));

    assert_eq!(
        pipeline.request(request(0, 8, 8, 0), RenderPriority::Visible),
        RequestState::Queued,
        "失败的在途任务也必须被清理"
    );
    let failed_again = wait_for(&pipeline, 1, Duration::from_secs(5)).remove(0);
    assert!(matches!(failed_again.status, TileRenderStatus::Failed(_)));

    let stats = pipeline.stats();
    assert_eq!(stats.completed_results, 5);
    assert_eq!(stats.failed_results, 3);
    assert_eq!(stats.cache_entries, 1);
}

#[test]
fn one_job_per_worker_runs_on_distinct_threads() {
    let worker_count = 4;
    let barrier = Arc::new(Barrier::new(worker_count));
    let threads = Arc::new(Mutex::new(HashSet::<ThreadId>::new()));
    let make_barrier = Arc::clone(&barrier);
    let make_threads = Arc::clone(&threads);
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(worker_count),
            memory_budget_bytes: 256 * 1024,
        },
        factory(move |_| {
            let barrier = Arc::clone(&make_barrier);
            let threads = Arc::clone(&make_threads);
            worker(move |request, reusable| {
                threads.lock().expect("线程集合互斥量未中毒").insert(thread::current().id());
                let rendered = pattern(request, reusable)?.expect("测试模式始终返回位图");
                barrier.wait();
                Ok(Some(rendered))
            })
        }),
    )
    .expect("创建四 worker 管线");

    for page in 0..worker_count {
        assert_eq!(
            pipeline.request(request(page, 24, 12, 0), RenderPriority::Visible),
            RequestState::Queued
        );
    }
    let received = wait_for(&pipeline, worker_count, Duration::from_secs(5));
    assert_eq!(received.len(), worker_count);
    assert_eq!(
        threads.lock().expect("线程集合互斥量未中毒").len(),
        worker_count,
        "每个 worker 必须由独立线程运行"
    );
    assert_eq!(
        pipeline.stats().completed_results,
        u64::try_from(worker_count).expect("测试 worker 数可表示为 u64")
    );
}

#[test]
fn completed_results_are_bounded_until_polled_again() {
    let worker_count = 2;
    let total = 12;
    let rendered = Arc::new(AtomicUsize::new(0));
    let count_render = Arc::clone(&rendered);
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(worker_count),
            memory_budget_bytes: 256 * 1024,
        },
        factory(move |_| {
            let count_render = Arc::clone(&count_render);
            worker(move |request, reusable| {
                let bitmap = pattern(request, reusable)?;
                count_render.fetch_add(1, Ordering::SeqCst);
                Ok(bitmap)
            })
        }),
    )
    .expect("创建两 worker 管线");

    for page in 0..total {
        assert_eq!(
            pipeline.request(request(page, 24, 12, 0), RenderPriority::Visible),
            RequestState::Queued
        );
    }
    // 无人取走结果时，两个 worker 填满可缓冲的位置后必须停下等待，而不是把 12 块全渲染出来。
    wait_for_rendered(&rendered, worker_count, Duration::from_secs(5));
    thread::sleep(Duration::from_millis(100));
    let unpolled = rendered.load(Ordering::SeqCst);
    assert!(
        unpolled < total,
        "未轮询时不应把全部 {total} 个结果都渲染完，实际 {unpolled} 个"
    );

    // 轮询腾出位置后，被背压阻塞的 worker 必须继续工作，且不能丢失或重复结果。
    let received = wait_for(&pipeline, total, Duration::from_secs(5));
    let pages: HashSet<usize> = received.iter().map(|result| result.request.page.0).collect();
    assert_eq!(pages.len(), total);
    assert_eq!(rendered.load(Ordering::SeqCst), total);
    assert_eq!(pipeline.stats().completed_results, total as u64);
}

#[test]
fn drop_wakes_workers_blocked_on_full_result_queue() {
    let worker_count = 2;
    let total = 12;
    let rendered = Arc::new(AtomicUsize::new(0));
    let count_render = Arc::clone(&rendered);
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(worker_count),
            memory_budget_bytes: 256 * 1024,
        },
        factory(move |_| {
            let count_render = Arc::clone(&count_render);
            worker(move |request, reusable| {
                let bitmap = pattern(request, reusable)?;
                count_render.fetch_add(1, Ordering::SeqCst);
                Ok(bitmap)
            })
        }),
    )
    .expect("创建两 worker 管线");

    for page in 0..total {
        assert_eq!(
            pipeline.request(request(page, 24, 12, 0), RenderPriority::Visible),
            RequestState::Queued
        );
    }
    wait_for_rendered(&rendered, worker_count * 2, Duration::from_secs(5));
    let (done_tx, done_rx) = mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(pipeline);
        done_tx.send(()).expect("通知 Drop 完成");
    });
    let completed = done_rx.recv_timeout(Duration::from_secs(5)).is_ok();
    assert!(
        completed,
        "结果队列已满时 Drop 必须关闭接收端并唤醒阻塞的 worker，不能等待 join 挂起"
    );
    dropper.join().expect("负责 Drop 的测试线程正常结束");
}

#[test]
fn shared_results_back_the_cache_and_only_unique_evictions_enter_pool() {
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(1),
            memory_budget_bytes: 8 * 1024,
        },
        factory(|_| {
            Ok(Box::new(SharedFnWorker {
                render: Box::new(shared_pattern),
            }) as Box<dyn TileWorker>)
        }),
    )
    .expect("创建共享位图管线");

    let mut held = None;
    for page in 0..10 {
        let next = request(page, 16, 16, 0);
        assert_eq!(
            pipeline.request(next, RenderPriority::Visible),
            RequestState::Queued
        );
        let mut results = wait_for_shared(&pipeline, 1, Duration::from_secs(5));
        let result = results.pop().expect("等待到一个共享结果");
        assert_eq!(result.request, next);
        let bitmap = match &result.status {
            SharedTileRenderStatus::Ready(bitmap) => bitmap.clone(),
            other => panic!("期望共享 Ready，实际为 {other:?}"),
        };
        let cached = pipeline.cached_tile_shared(&next).expect("交付的共享结果必须同时进入缓存");
        assert_eq!(
            bitmap.pixels().as_ptr(),
            cached.pixels().as_ptr(),
            "交付结果与缓存必须指向同一份像素，而不是复制两份"
        );
        if page == 0 {
            held = Some(bitmap);
        } else {
            drop(bitmap);
        }
        drop(cached);
        if page == 7 {
            assert_eq!(
                pipeline.stats().pool_buffers,
                0,
                "调用方仍持有已逐出位图时，缓存不得把它放回复用池"
            );
        }
    }

    let held = held.expect("首个位图应一直由调用方持有");
    assert!(
        held.pixels()
            .iter()
            .enumerate()
            .all(|(index, byte)| { *byte == (index as u8).wrapping_add(16) }),
        "已逐出但被调用方持有的像素必须保持原样，不能被后续渲染覆写"
    );
    assert!(
        pipeline.stats().reused_buffers >= 1,
        "唯一所有权归还后，复用池缓冲应交给后续 worker"
    );
    drop(held);
}
