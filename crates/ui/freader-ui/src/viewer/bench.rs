//! 真实 PDF 的阅读窗口滚动采样。
//!
//! 这是需要显式开启的离线基准，不是可移植的验收断言：设置 `FREADER_BENCH_PDF` 和
//! `FREADER_PDFIUM_PATH` 后，以 release 模式执行
//! `cargo test -p freader-ui viewer::bench::real_pdf_scroll_metrics --release --offline -- --ignored --nocapture --test-threads=1`。
//! `FREADER_BENCH_ZOOM`（默认 100）与 `FREADER_BENCH_SCROLL_STEPS`（默认 24 次、每次 120 像素）
//! 可覆盖采样条件。fui-test 用真实 UI 帧和真实 `PDFium` worker，但不呈现窗口，帧耗时不等于显示器刷新率。

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use freader_core::engine::EngineFactory;
use freader_pdf::PdfiumFactory;
use fui_test::{Harness, Setup};

use super::{ReaderApp, ReaderState, Viewer};

const WINDOW_WIDTH: u32 = 1100;
const WINDOW_HEIGHT: u32 = 820;
const SCROLL_STEP_PX: f32 = 120.0;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
}

fn viewer(harness: &Harness<ReaderApp>) -> &Viewer {
    let ReaderState::Ready(viewer) = &harness.app.state else {
        panic!("基准阅读器不应进入错误状态");
    };
    viewer
}

fn visible_indices(viewer: &Viewer) -> Vec<usize> {
    viewer
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(index, tile)| tile.needed.then_some(index))
        .collect()
}

fn missing_visible(viewer: &Viewer) -> usize {
    viewer.tiles.iter().filter(|tile| tile.needed && tile.bitmap.is_none()).count()
}

fn frame_ms(frame: Duration) -> f64 {
    frame.as_secs_f64() * 1000.0
}

fn percentile(sorted: &[Duration], numerator: usize, denominator: usize) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    sorted[(sorted.len() - 1) * numerator / denominator]
}

fn report_frames(label: &str, samples: &[Duration]) {
    if samples.is_empty() {
        println!("[bench] {label}_frames=0");
        return;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let total = samples.iter().fold(Duration::ZERO, |sum, sample| sum + *sample);
    let over = samples.iter().filter(|sample| **sample > Duration::from_micros(16_667)).count();
    println!(
        "[bench] {label}_frames={} mean_ms={:.2} p50_ms={:.2} p95_ms={:.2} max_ms={:.2} over_16_7ms={} sum_ms={:.2}",
        samples.len(),
        frame_ms(total) / samples.len() as f64,
        frame_ms(percentile(&sorted, 1, 2)),
        frame_ms(percentile(&sorted, 19, 20)),
        frame_ms(*sorted.last().expect("非空帧样本有最大值")),
        over,
        frame_ms(total),
    );
}

fn measure_frame(harness: &mut Harness<ReaderApp>, samples: &mut Vec<Duration>) {
    let started = Instant::now();
    harness.advance(FRAME_INTERVAL);
    samples.push(started.elapsed());
}

fn settle_visible(
    harness: &mut Harness<ReaderApp>,
    samples: &mut Vec<Duration>,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    let mut quiet = 0;
    loop {
        measure_frame(harness, samples);
        let viewer = viewer(harness);
        assert!(viewer.error.is_none(), "渲染失败：{:?}", viewer.error);
        let ready = viewer.pending == 0
            && !viewer.awaiting_layout
            && viewer.tiles.iter().all(|tile| !tile.needed || tile.bitmap.is_some());
        if ready {
            quiet += 1;
            if quiet == 3 {
                break;
            }
        } else {
            quiet = 0;
        }
        assert!(Instant::now() < deadline, "等待可见 tile 超时");
        thread::sleep(Duration::from_millis(1));
    }
}

fn report_memory(label: &str, viewer: &Viewer) {
    let ui_bitmap_bytes: usize = viewer
        .tiles
        .iter()
        .filter_map(|tile| tile.bitmap.as_ref())
        .map(|bitmap| bitmap.rgba().len())
        .sum();
    let stats = viewer.pipeline.stats();
    println!(
        "[bench] {label}_memory ui_mib={:.2} cache_mib={:.2} cache_entries={} pool_mib={:.2} pool_buffers={} total_mib={:.2}",
        ui_bitmap_bytes as f64 / (1024.0 * 1024.0),
        stats.cache_bytes as f64 / (1024.0 * 1024.0),
        stats.cache_entries,
        stats.pool_bytes as f64 / (1024.0 * 1024.0),
        stats.pool_buffers,
        (ui_bitmap_bytes + stats.cache_bytes + stats.pool_bytes) as f64 / (1024.0 * 1024.0),
    );
    println!(
        "[bench] {label}_pipeline workers={} cache_hits={} cache_misses={} reused={} completed={} stale_dropped={} failed={}",
        stats.worker_count,
        stats.cache_hits,
        stats.cache_misses,
        stats.reused_buffers,
        stats.completed_results,
        stats.stale_results_dropped,
        stats.failed_results,
    );
}

fn report_view(label: &str, viewer: &Viewer) {
    let visible = visible_indices(viewer);
    println!(
        "[bench] {label}_view tiles={} visible={} loaded={} missing_visible={} pending={} page_pixels={}x{}",
        viewer.tiles.len(),
        visible.len(),
        viewer.tiles.iter().filter(|tile| tile.bitmap.is_some()).count(),
        missing_visible(viewer),
        viewer.pending,
        viewer.page_pixels.width,
        viewer.page_pixels.height,
    );
    if let (Some(first), Some(last)) = (visible.first(), visible.last()) {
        println!("[bench] {label}_visible_indices {first}..={last}");
    }
}

#[test]
#[ignore = "需设置 FREADER_BENCH_PDF 的真实 PDF 滚动采样；不会在普通测试运行"]
fn real_pdf_scroll_metrics() {
    let source = PathBuf::from(
        std::env::var_os("FREADER_BENCH_PDF").expect("需设置 FREADER_BENCH_PDF 指向真实 PDF 文件"),
    );
    let bytes = std::fs::metadata(&source).expect("应能读取 FREADER_BENCH_PDF").len();
    let zoom = env_usize("FREADER_BENCH_ZOOM", 100);
    let scroll_steps = env_usize("FREADER_BENCH_SCROLL_STEPS", 24);
    assert!(
        (25..=400).contains(&zoom),
        "FREADER_BENCH_ZOOM 必须在 25..=400"
    );
    let zoom = u16::try_from(zoom).expect("缩放值在 u16 范围内");

    println!(
        "[bench] pdf={} bytes={bytes} window={WINDOW_WIDTH}x{WINDOW_HEIGHT} zoom={zoom}% scroll_steps={scroll_steps} scroll_step_px={SCROLL_STEP_PX}",
        source.display()
    );
    let factory = PdfiumFactory::new();
    let engine = factory.build().expect("需能加载 PDFium；请设置 FREADER_PDFIUM_PATH");
    let opened = Instant::now();
    let mut app = ReaderApp::load(engine, &source);
    let open_ms = frame_ms(opened.elapsed());
    {
        let ReaderState::Ready(viewer) = &mut app.state else {
            panic!("真实 PDF 打开失败；基准不能统计错误窗口");
        };
        if viewer.zoom.percent() != zoom {
            viewer.set_zoom(zoom, "benchmark");
        }
    }

    let harness_setup = Instant::now();
    let mut harness = Harness::with(Setup::new().size(WINDOW_WIDTH, WINDOW_HEIGHT), app);
    let harness_setup_ms = frame_ms(harness_setup.elapsed());
    let initial_started = Instant::now();
    let mut initial_frames = Vec::new();
    settle_visible(&mut harness, &mut initial_frames, Duration::from_secs(60));
    let initial_visible_ms = frame_ms(initial_started.elapsed());
    let initial = viewer(&harness);
    println!(
        "[bench] initial open_ms={open_ms:.2} harness_setup_and_first_frame_ms={harness_setup_ms:.2} visible_ms={initial_visible_ms:.2} total_to_visible_ms={:.2} pages={}",
        open_ms + harness_setup_ms + initial_visible_ms,
        initial.info.page_count,
    );
    report_frames("initial", &initial_frames);
    report_view("initial", initial);
    report_memory("initial", initial);
    let initial_hits = initial.pipeline.stats().cache_hits;

    let top_visible = visible_indices(initial);
    let pointer = (
        f32::from(WINDOW_WIDTH as u16) / 2.0,
        f32::from(WINDOW_HEIGHT as u16) - 160.0,
    );
    let mut scroll_frames = Vec::new();
    let mut peak_missing = 0;
    let scroll_started = Instant::now();
    for _ in 0..scroll_steps {
        let started = Instant::now();
        harness.scroll_at(pointer, 0.0, SCROLL_STEP_PX);
        scroll_frames.push(started.elapsed());
        peak_missing = peak_missing.max(missing_visible(viewer(&harness)));
        measure_frame(&mut harness, &mut scroll_frames);
        peak_missing = peak_missing.max(missing_visible(viewer(&harness)));
    }
    let burst_ms = frame_ms(scroll_started.elapsed());
    settle_visible(&mut harness, &mut scroll_frames, Duration::from_secs(90));
    let scroll_total_ms = frame_ms(scroll_started.elapsed());
    let after_scroll = viewer(&harness);
    let bottom_visible = visible_indices(after_scroll);
    println!(
        "[bench] scroll burst_wall_ms={burst_ms:.2} total_to_visible_ms={scroll_total_ms:.2} peak_missing_visible={peak_missing} visible_set_changed={}",
        top_visible != bottom_visible,
    );
    report_frames("scroll", &scroll_frames);
    report_view("scroll", after_scroll);
    report_memory("scroll", after_scroll);
    let scroll_stats = after_scroll.pipeline.stats();
    println!(
        "[bench] scroll_delta hits={} misses={} completed={} stale_dropped={} failed={}",
        scroll_stats.cache_hits - initial_hits,
        scroll_stats.cache_misses,
        scroll_stats.completed_results,
        scroll_stats.stale_results_dropped,
        scroll_stats.failed_results,
    );

    let hits_before_return = scroll_stats.cache_hits;
    let return_started = Instant::now();
    let mut return_frames = Vec::new();
    harness.scroll_at(pointer, 0.0, -1.0e9);
    settle_visible(&mut harness, &mut return_frames, Duration::from_secs(60));
    let return_ms = frame_ms(return_started.elapsed());
    let returned = viewer(&harness);
    println!(
        "[bench] return_to_top wall_ms={return_ms:.2} restored_visible_set={} cache_hits_delta={}",
        visible_indices(returned) == top_visible,
        returned.pipeline.stats().cache_hits - hits_before_return,
    );
    report_frames("return", &return_frames);
    report_memory("return", returned);
}
