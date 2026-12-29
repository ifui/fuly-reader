//! T4 多核扩展基准：100 页 × 4K 演示文档，输出不同 worker 数的吞吐与单块耗时。
//!
//! 运行：`cargo run -p freader-core --features demo --release --example t4_bench`
//! 可传入一个或多个 worker 数（例如 `-- 16`）只测指定配置。
//! 加 `--direct` 可绕过 `RenderPipeline`，让每个线程持有独立 worker、复用自有位图并直接渲染；
//! 加 `--direct-shared` 则走新共享位图接口，同样绕过管线。两者分别用于区分共享交付与
//! 管线调度的开销，都是同一台机器上的对照，不是 T4 管线验收结果。

use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use freader_core::demo::{
    DEMO_PAGE_BASE_HEIGHT, DEMO_PAGE_BASE_WIDTH, DEMO_PAGE_COUNT, DemoEngineFactory,
};
use freader_core::engine::{
    DocError, OwnedBitmap, PageId, SharedBitmap, TileRect, TileRequest, ZoomLevel,
};
use freader_core::pipeline::{
    PipelineConfig, RenderPipeline, RenderPriority, RequestState, SharedTileRenderStatus,
    TileWorker, TileWorkerFactory,
};

const TILE_WIDTH: u32 = DEMO_PAGE_BASE_WIDTH / 4;
const TILE_HEIGHT: u32 = DEMO_PAGE_BASE_HEIGHT / 4;

struct TimedWorker {
    inner: Box<dyn TileWorker>,
    times: Arc<Mutex<Vec<Duration>>>,
}

impl TileWorker for TimedWorker {
    fn render_tile(
        &mut self,
        request: &TileRequest,
        reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError> {
        let started = Instant::now();
        let result = self.inner.render_tile(request, reusable);
        self.times.lock().expect("计时互斥量未中毒").push(started.elapsed());
        result
    }

    fn render_tile_shared(
        &mut self,
        request: &TileRequest,
        reusable: Option<SharedBitmap>,
    ) -> Result<Option<SharedBitmap>, DocError> {
        let started = Instant::now();
        let result = self.inner.render_tile_shared(request, reusable);
        self.times.lock().expect("计时互斥量未中毒").push(started.elapsed());
        result
    }
}

struct TimedFactory {
    times: Arc<Mutex<Vec<Duration>>>,
}

impl TileWorkerFactory for TimedFactory {
    fn build(&self) -> Result<Box<dyn TileWorker>, DocError> {
        let inner = TileWorkerFactory::build(&DemoEngineFactory::new())?;
        Ok(Box::new(TimedWorker {
            inner,
            times: Arc::clone(&self.times),
        }))
    }
}

fn percentile(sorted: &[Duration], numerator: usize, denominator: usize) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = (sorted.len() - 1) * numerator / denominator;
    sorted[index]
}

fn print_worker_latency(mode: &str, workers: usize, wall: Duration, samples: &mut [Duration]) {
    samples.sort_unstable();
    let sum: Duration = samples.iter().copied().sum();
    let mean = sum / u32::try_from(samples.len()).unwrap_or(u32::MAX);
    let tiles_per_second = samples.len() as f64 / wall.as_secs_f64();
    println!(
        "mode={mode} workers={workers:2} wall_ms={:.2} tiles_per_s={:.1} worker_ms_mean={:.2} p50={:.2} p95={:.2}",
        wall.as_secs_f64() * 1000.0,
        tiles_per_second,
        mean.as_secs_f64() * 1000.0,
        percentile(samples, 50, 100).as_secs_f64() * 1000.0,
        percentile(samples, 95, 100).as_secs_f64() * 1000.0,
    );
}

fn run_direct(workers: usize, requests: &[TileRequest]) {
    let barrier = Barrier::new(workers + 1);
    let (wall, mut samples) = std::thread::scope(|scope| {
        let mut threads = Vec::with_capacity(workers);
        for worker_index in 0..workers {
            let barrier = &barrier;
            threads.push(scope.spawn(move || -> Vec<Duration> {
                let mut worker = TileWorkerFactory::build(&DemoEngineFactory::new())
                    .expect("构建直接对照用的演示 worker");
                barrier.wait();
                let mut times = Vec::new();
                let mut reusable = None;
                for request in requests.iter().skip(worker_index).step_by(workers) {
                    let started = Instant::now();
                    let bitmap = worker
                        .render_tile(request, reusable)
                        .expect("直接渲染演示 tile")
                        .expect("演示 tile 有渲染结果");
                    times.push(started.elapsed());
                    assert_eq!(
                        (bitmap.width, bitmap.height),
                        (request.rect.w, request.rect.h)
                    );
                    reusable = Some(bitmap);
                }
                times
            }));
        }
        let started = Instant::now();
        barrier.wait();
        let mut samples = Vec::with_capacity(requests.len());
        for thread in threads {
            samples.extend(thread.join().expect("直接对照线程未正常结束"));
        }
        (started.elapsed(), samples)
    });
    print_worker_latency("direct-owned", workers, wall, &mut samples);
}

fn run_direct_shared(workers: usize, requests: &[TileRequest]) {
    let barrier = Barrier::new(workers + 1);
    let (wall, mut samples) = std::thread::scope(|scope| {
        let mut threads = Vec::with_capacity(workers);
        for worker_index in 0..workers {
            let barrier = &barrier;
            threads.push(scope.spawn(move || -> Vec<Duration> {
                let mut worker = TileWorkerFactory::build(&DemoEngineFactory::new())
                    .expect("构建共享直连对照的演示 worker");
                barrier.wait();
                let mut times = Vec::new();
                let mut reusable = None;
                for request in requests.iter().skip(worker_index).step_by(workers) {
                    let started = Instant::now();
                    let bitmap = worker
                        .render_tile_shared(request, reusable)
                        .expect("共享直连渲染演示 tile")
                        .expect("演示 tile 有渲染结果");
                    times.push(started.elapsed());
                    assert_eq!(
                        (bitmap.width(), bitmap.height()),
                        (request.rect.w, request.rect.h)
                    );
                    reusable = Some(bitmap);
                }
                times
            }));
        }
        let started = Instant::now();
        barrier.wait();
        let mut samples = Vec::with_capacity(requests.len());
        for thread in threads {
            samples.extend(thread.join().expect("共享直连对照线程未正常结束"));
        }
        (started.elapsed(), samples)
    });
    print_worker_latency("direct-shared", workers, wall, &mut samples);
}

fn main() {
    let tiles_x = DEMO_PAGE_BASE_WIDTH / TILE_WIDTH;
    let tiles_y = DEMO_PAGE_BASE_HEIGHT / TILE_HEIGHT;
    let total_tiles = DEMO_PAGE_COUNT * tiles_x as usize * tiles_y as usize;
    let total_pixels =
        u64::from(DEMO_PAGE_BASE_WIDTH) * u64::from(DEMO_PAGE_BASE_HEIGHT) * DEMO_PAGE_COUNT as u64;
    println!(
        "geometry={}x{} pages={} tiles={} tile={}x{} pixels={}",
        DEMO_PAGE_BASE_WIDTH,
        DEMO_PAGE_BASE_HEIGHT,
        DEMO_PAGE_COUNT,
        total_tiles,
        TILE_WIDTH,
        TILE_HEIGHT,
        total_pixels
    );

    let mut direct = false;
    let mut direct_shared = false;
    let mut requested = Vec::new();
    for argument in std::env::args().skip(1) {
        if argument == "--direct" {
            direct = true;
        } else if argument == "--direct-shared" {
            direct_shared = true;
        } else if let Ok(workers) = argument.parse::<usize>() {
            requested.push(workers);
        } else {
            eprintln!("未知参数：{argument}；只接受 --direct、--direct-shared 和正整数 worker 数");
            std::process::exit(2);
        }
    }
    if direct && direct_shared {
        eprintln!("--direct 与 --direct-shared 只能选择一种");
        std::process::exit(2);
    }
    let worker_counts: Vec<usize> = if requested.is_empty() {
        vec![1, 2, 4, 8, 16]
    } else {
        requested
    };

    let mut requests = Vec::with_capacity(total_tiles);
    for page in 0..DEMO_PAGE_COUNT {
        for row in 0..tiles_y {
            for column in 0..tiles_x {
                requests.push(TileRequest {
                    page: PageId(page),
                    zoom: ZoomLevel::default(),
                    rect: TileRect {
                        x: column * TILE_WIDTH,
                        y: row * TILE_HEIGHT,
                        w: TILE_WIDTH,
                        h: TILE_HEIGHT,
                    },
                    epoch: 0,
                });
            }
        }
    }

    for workers in worker_counts {
        if workers == 0 {
            panic!("worker 数必须大于零");
        }
        if direct {
            run_direct(workers, &requests);
            continue;
        }
        if direct_shared {
            run_direct_shared(workers, &requests);
            continue;
        }
        let times = Arc::new(Mutex::new(Vec::with_capacity(total_tiles)));
        let pipeline = RenderPipeline::new(
            PipelineConfig {
                workers: Some(workers),
                memory_budget_bytes: 256 * 1024 * 1024,
            },
            Arc::new(TimedFactory {
                times: Arc::clone(&times),
            }),
        )
        .expect("创建基准管线");

        let started = Instant::now();
        for request in &requests {
            assert_eq!(
                pipeline.request(*request, RenderPriority::Visible),
                RequestState::Queued
            );
        }
        let mut received = 0;
        while received < total_tiles {
            while let Some(result) = pipeline.poll_shared() {
                assert!(matches!(result.status, SharedTileRenderStatus::Ready(_)));
                received += 1;
            }
            if received < total_tiles {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        let wall = started.elapsed();

        let mut samples = times.lock().expect("计时互斥量未中毒").clone();
        samples.sort_unstable();
        let sum: Duration = samples.iter().copied().sum();
        let mean = sum / u32::try_from(samples.len()).unwrap_or(u32::MAX);
        let p50 = percentile(&samples, 50, 100);
        let p95 = percentile(&samples, 95, 100);
        let tiles_per_second = total_tiles as f64 / wall.as_secs_f64();
        let megapixels_per_second = total_pixels as f64 / wall.as_secs_f64() / 1_000_000.0;
        println!(
            "mode=pipeline-shared workers={workers:2} wall_ms={:.2} tiles_per_s={:.1} Mpix_per_s={:.1} worker_ms_mean={:.2} p50={:.2} p95={:.2}",
            wall.as_secs_f64() * 1000.0,
            tiles_per_second,
            megapixels_per_second,
            mean.as_secs_f64() * 1000.0,
            p50.as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0,
        );
        let stats = pipeline.stats();
        println!(
            "  cache_mib={:.2} pool_mib={:.2} reused={} hits={} misses={}",
            stats.cache_bytes as f64 / (1024.0 * 1024.0),
            stats.pool_bytes as f64 / (1024.0 * 1024.0),
            stats.reused_buffers,
            stats.cache_hits,
            stats.cache_misses,
        );
    }
}
