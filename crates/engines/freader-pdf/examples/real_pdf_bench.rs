//! 真实 PDF 的 `RenderPipeline` 性能样本。
//!
//! 运行：设置 `FREADER_PDFIUM_PATH` 后执行
//! `cargo run -p freader-pdf --release --example real_pdf_bench -- <PDF> [--zoom 400] [--pages 4] [--workers 1,4]`。
//! 每个 worker 独立打开同一份文档；计时不含打开文档与创建 worker 的时间。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freader_core::engine::{
    DocEngine, DocError, DocSource, EngineFactory, OpenOpts, OwnedBitmap, PageId, TileRect,
    TileRequest, ZoomLevel,
};
use freader_core::pipeline::{
    PipelineConfig, RenderPipeline, RenderPriority, RequestState, TileRenderStatus, TileWorker,
    TileWorkerFactory,
};
use freader_pdf::PdfiumFactory;

const TILE_EDGE: u32 = 512;

struct TimedWorker {
    engine: Box<dyn DocEngine>,
    times: Arc<Mutex<Vec<Duration>>>,
}

impl TileWorker for TimedWorker {
    fn render_tile(
        &mut self,
        request: &TileRequest,
        _reusable: Option<OwnedBitmap>,
    ) -> Result<Option<OwnedBitmap>, DocError> {
        let started = Instant::now();
        let bitmap = self.engine.render_tile(request);
        self.times.lock().expect("计时互斥量未中毒").push(started.elapsed());
        Ok(bitmap)
    }
}

struct PdfWorkerFactory {
    library: PathBuf,
    source: PathBuf,
    times: Arc<Mutex<Vec<Duration>>>,
}

impl TileWorkerFactory for PdfWorkerFactory {
    fn build(&self) -> Result<Box<dyn TileWorker>, DocError> {
        let engine = PdfiumFactory::with_library_path(&self.library).build()?;
        let mut engine = engine;
        engine.open(
            &DocSource::File(self.source.clone()),
            &OpenOpts::default(),
            &mut |_| {},
        )?;
        Ok(Box::new(TimedWorker {
            engine,
            times: Arc::clone(&self.times),
        }))
    }
}

fn percentile(sorted: &[Duration], numerator: usize, denominator: usize) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    sorted[(sorted.len() - 1) * numerator / denominator]
}

struct Options {
    source: PathBuf,
    zoom: ZoomLevel,
    pages: usize,
    workers: Vec<usize>,
}

fn parse_options() -> Result<Options, String> {
    let mut arguments = std::env::args().skip(1);
    let source = arguments.next().ok_or("缺少 PDF 文件路径")?;
    let mut options = Options {
        source: PathBuf::from(source),
        zoom: ZoomLevel::default(),
        pages: 4,
        workers: vec![1, 4],
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--zoom" => {
                let value = arguments.next().ok_or("--zoom 缺少百分比")?;
                let percent =
                    value.parse::<u16>().map_err(|_| format!("--zoom 不是整数：{value}"))?;
                options.zoom = ZoomLevel::from_percent(percent)
                    .ok_or_else(|| format!("缩放超出支持范围：{percent}%"))?;
            }
            "--pages" => {
                let value = arguments.next().ok_or("--pages 缺少页数")?;
                options.pages =
                    value.parse::<usize>().map_err(|_| format!("--pages 不是非负整数：{value}"))?;
                if options.pages == 0 {
                    return Err("--pages 必须大于 0".to_owned());
                }
            }
            "--workers" => {
                let value = arguments.next().ok_or("--workers 缺少 worker 列表")?;
                options.workers = value
                    .split(',')
                    .map(|item| {
                        item.parse::<usize>().map_err(|_| format!("--workers 含非法值：{item}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if options.workers.is_empty() {
                    return Err("--workers 不能为空".to_owned());
                }
            }
            _ => return Err(format!("未知参数：{argument}")),
        }
    }
    Ok(options)
}

fn main() {
    let options = match parse_options() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            eprintln!("用法：real_pdf_bench <PDF> [--zoom 25..=400] [--pages N] [--workers 1,4]");
            std::process::exit(2);
        }
    };
    let library = std::env::var_os("FREADER_PDFIUM_PATH").map(PathBuf::from).unwrap_or_default();
    if library.as_os_str().is_empty() || !library.is_file() {
        eprintln!("FREADER_PDFIUM_PATH 必须指向存在的 PDFium 动态库");
        std::process::exit(2);
    }
    let metadata = std::fs::metadata(&options.source).unwrap_or_else(|error| {
        eprintln!("无法读取 {}：{error}", options.source.display());
        std::process::exit(2);
    });
    let mut probe = PdfiumFactory::with_library_path(&library).build().unwrap_or_else(|error| {
        eprintln!("无法创建 PDFium 引擎：{error}");
        std::process::exit(2);
    });
    let info = probe
        .open(
            &DocSource::File(options.source.clone()),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .unwrap_or_else(|error| {
            eprintln!("无法打开 {}：{error}", options.source.display());
            std::process::exit(2);
        });
    let page_count = info.page_count.min(options.pages);
    let mut pages = Vec::with_capacity(page_count);
    let mut total_pixels = 0_u64;
    for page in 0..page_count {
        let size = probe.page_size(PageId(page), options.zoom);
        let mut tiles = Vec::new();
        let mut y = 0_u32;
        while y < size.height {
            let mut x = 0_u32;
            let height = (size.height - y).min(TILE_EDGE);
            while x < size.width {
                let width = (size.width - x).min(TILE_EDGE);
                tiles.push(TileRect {
                    x,
                    y,
                    w: width,
                    h: height,
                });
                total_pixels += u64::from(width) * u64::from(height);
                x += TILE_EDGE;
            }
            y += TILE_EDGE;
        }
        pages.push(tiles);
    }
    drop(probe);
    println!(
        "file={} bytes={} pages={} measured_pages={} zoom={}% tiles={} pixels={}",
        options.source.display(),
        metadata.len(),
        info.page_count,
        page_count,
        options.zoom.percent(),
        pages.iter().map(Vec::len).sum::<usize>(),
        total_pixels,
    );
    for &workers in &options.workers {
        run_once(
            &options,
            &library,
            pages.len(),
            workers,
            &pages,
            total_pixels,
        );
    }
}

fn run_once(
    options: &Options,
    library: &Path,
    page_count: usize,
    workers: usize,
    pages: &[Vec<TileRect>],
    total_pixels: u64,
) {
    let times = Arc::new(Mutex::new(Vec::new()));
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(workers),
            memory_budget_bytes: 256 * 1024 * 1024,
        },
        Arc::new(PdfWorkerFactory {
            library: library.to_path_buf(),
            source: options.source.clone(),
            times: Arc::clone(&times),
        }),
    )
    .unwrap_or_else(|error| {
        eprintln!("无法创建 {workers} worker 管线：{error}");
        std::process::exit(2);
    });
    let mut total_tiles = 0_usize;
    let started = Instant::now();
    for (page, tiles) in pages.iter().enumerate() {
        for tile in tiles {
            let request = TileRequest {
                page: PageId(page),
                zoom: options.zoom,
                rect: *tile,
                epoch: 0,
            };
            assert_eq!(
                pipeline.request(request, RenderPriority::Visible),
                RequestState::Queued,
                "基准请求应全部进入队列"
            );
            total_tiles += 1;
        }
    }
    let mut received = 0_usize;
    let mut pixels = 0_u64;
    while received < total_tiles {
        while let Some(result) = pipeline.poll() {
            match result.status {
                TileRenderStatus::Ready(bitmap) => {
                    pixels += u64::from(bitmap.width) * u64::from(bitmap.height);
                    received += 1;
                }
                TileRenderStatus::Failed(error) => {
                    eprintln!("worker {workers} 渲染失败：{error}");
                    std::process::exit(1);
                }
                TileRenderStatus::Empty => {
                    eprintln!("worker {workers} 返回空 tile：{:?}", result.request);
                    std::process::exit(1);
                }
            }
        }
        if received < total_tiles {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    let wall = started.elapsed();
    assert_eq!(pixels, total_pixels, "页面尺寸计算与返回位图总像素不一致");
    assert_eq!(page_count, pages.len());
    let mut samples = times.lock().expect("计时互斥量未中毒").clone();
    samples.sort_unstable();
    let mean = if samples.is_empty() {
        Duration::ZERO
    } else {
        samples.iter().copied().sum::<Duration>() / u32::try_from(samples.len()).unwrap_or(u32::MAX)
    };
    let stats = pipeline.stats();
    println!(
        "workers={workers:2} wall_ms={:.2} tiles_per_s={:.1} Mpix_per_s={:.1} worker_ms_mean={:.2} p50={:.2} p95={:.2} cache_mib={:.2} pool_mib={:.2} reused={} hits={} misses={}",
        wall.as_secs_f64() * 1000.0,
        total_tiles as f64 / wall.as_secs_f64(),
        total_pixels as f64 / wall.as_secs_f64() / 1_000_000.0,
        mean.as_secs_f64() * 1000.0,
        percentile(&samples, 50, 100).as_secs_f64() * 1000.0,
        percentile(&samples, 95, 100).as_secs_f64() * 1000.0,
        stats.cache_bytes as f64 / (1024.0 * 1024.0),
        stats.pool_bytes as f64 / (1024.0 * 1024.0),
        stats.reused_buffers,
        stats.cache_hits,
        stats.cache_misses,
    );
}
