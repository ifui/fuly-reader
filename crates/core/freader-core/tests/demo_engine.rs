//! T4 演示引擎、合成位图与渲染管线接线测试。

#![cfg(feature = "demo")]

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use freader_core::demo::{
    DEMO_PAGE_BASE_HEIGHT, DEMO_PAGE_BASE_WIDTH, DEMO_PAGE_COUNT, DemoEngine, DemoEngineFactory,
};
use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocSource, EngineFactory, EngineKind, OpenOpts, OwnedBitmap,
    PageId, PageSize, SearchOpts, TileRect, TileRequest, ZoomLevel,
};
use freader_core::pipeline::{
    PipelineConfig, RenderPipeline, RenderPriority, RequestState, TileRenderStatus,
    TileWorkerFactory,
};

fn tile(page: usize, zoom: u16, x: u32, y: u32, w: u32, h: u32) -> TileRequest {
    TileRequest {
        page: PageId(page),
        zoom: ZoomLevel::from_percent(zoom).expect("测试缩放档位有效"),
        rect: TileRect { x, y, w, h },
        epoch: 0,
    }
}

fn opened() -> DemoEngine {
    let mut engine = DemoEngine::new();
    engine
        .open(
            &DocSource::File(PathBuf::from(r"D:\演示文档\样例.pdf")),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .expect("默认只读打开应成功");
    engine
}

#[test]
fn unopened_state_defaults_and_factory_build_are_predictable() {
    let factory = DemoEngineFactory::new();
    let engine = EngineFactory::build(&factory).expect("工厂应创建未打开实例");

    assert_eq!(engine.kind(), EngineKind::Demo);
    assert_eq!(engine.capabilities(), Capabilities::RENDER_BITMAP);
    assert_eq!(engine.page_count(), 0);
    assert_eq!(
        engine.page_size(PageId(0), ZoomLevel::default()),
        PageSize::ZERO
    );
    assert!(engine.outline().is_empty());
    assert_eq!(engine.render_tile(&tile(0, 100, 0, 0, 8, 8)), None);

    let text_error = engine.text_chunk(PageId(0), 0..1).expect_err("无文本层");
    assert!(matches!(text_error, DocError::Unsupported(_)));
    let mut sink_called = false;
    let search_error = engine
        .search("演示", &SearchOpts::default(), &mut |_| {
            sink_called = true;
        })
        .expect_err("无搜索能力");
    assert!(matches!(search_error, DocError::Unsupported(_)));
    assert!(!sink_called, "不支持搜索时不得调用结果 sink");
    assert_eq!(engine.page_count(), 0);
}

#[test]
fn opening_reports_metadata_and_zoom_geometry() {
    let mut engine = DemoEngine::new();
    let mut progress = Vec::new();
    let info = engine
        .open(
            &DocSource::File(PathBuf::from(r"D:\演示文档\样例.txt")),
            &OpenOpts::default(),
            &mut |value| progress.push(value),
        )
        .expect("只读打开应成功");
    assert_eq!(info.title, "样例.txt");
    assert_eq!(info.page_count, DEMO_PAGE_COUNT);
    assert_eq!(info.size_bytes, 0);
    assert_eq!(info.encoding, None);
    assert_eq!(progress, vec![1.0]);
    assert_eq!(engine.page_count(), DEMO_PAGE_COUNT);

    let at_default = engine.page_size(PageId(0), ZoomLevel::default());
    assert_eq!(
        at_default,
        PageSize {
            width: DEMO_PAGE_BASE_WIDTH,
            height: DEMO_PAGE_BASE_HEIGHT,
        }
    );
    assert_eq!(
        engine.page_size(
            PageId(DEMO_PAGE_COUNT - 1),
            ZoomLevel::from_percent(150).expect("150% 有效")
        ),
        PageSize {
            width: 5760,
            height: 3240,
        }
    );
    assert_eq!(
        engine.page_size(PageId(0), ZoomLevel::from_percent(25).expect("25% 有效")),
        PageSize {
            width: 960,
            height: 540,
        }
    );
    assert_eq!(
        engine.page_size(PageId(DEMO_PAGE_COUNT), ZoomLevel::default()),
        PageSize::ZERO
    );

    let mut reopened_without_name = DemoEngine::new();
    let bare = reopened_without_name
        .open(
            &DocSource::File(PathBuf::from("")),
            &OpenOpts::default(),
            &mut |_| {},
        )
        .expect("空路径也可作为演示文档打开");
    assert_eq!(bare.title, "渲染演示文档");

    let after_failure = reopened_without_name.open(
        &DocSource::File(PathBuf::from("ignored.txt")),
        &OpenOpts {
            read_only: false,
            encoding_hint: None,
        },
        &mut |_| panic!("失败的打开不应报告进度"),
    );
    assert!(matches!(after_failure, Err(DocError::Unsupported(_))));
    assert_eq!(
        reopened_without_name.page_count(),
        0,
        "只读拒绝必须清除先前打开状态"
    );
    assert_eq!(
        reopened_without_name.page_size(PageId(0), ZoomLevel::default()),
        PageSize::ZERO
    );
}

#[test]
fn rendered_bitmap_is_deterministic_and_checks_bounds() {
    let engine = opened();
    let request = tile(0, 100, 13, 17, 32, 24);
    let first = engine.render_tile(&request).expect("有效矩形应渲染");
    let second = engine.render_tile(&request).expect("重复渲染应成功");
    assert_eq!(first, second);
    assert!(first.is_valid());
    assert_eq!((first.width, first.height, first.stride), (32, 24, 128));
    assert_eq!(first.pixels.len(), 32 * 24 * 4);
    assert!(first.pixels.iter().skip(3).step_by(4).all(|alpha| *alpha == 255));

    let other_page =
        engine.render_tile(&tile(1, 100, 13, 17, 32, 24)).expect("第二页有效矩形应渲染");
    assert_ne!(first, other_page, "不同页的合成内容必须可区分");

    let at_150 = engine
        .render_tile(&tile(2, 150, 5760 - 24, 3240 - 24, 24, 24))
        .expect("150% 下的右下角边界矩形有效");
    assert_eq!((at_150.width, at_150.height), (24, 24));
    assert_eq!(
        engine.render_tile(&tile(2, 150, 5760 - 23, 3240 - 24, 24, 24)),
        None,
        "超出缩放后页面宽度应拒绝"
    );
    assert_eq!(
        engine.render_tile(&tile(2, 150, 5760 - 24, 3240 - 23, 24, 24)),
        None,
        "超出缩放后页面高度应拒绝"
    );
    let at_400 = engine
        .render_tile(&tile(2, 400, 15360 - 24, 8640 - 24, 24, 24))
        .expect("400% 下缩放后页面的右下角矩形有效");
    assert_eq!((at_400.width, at_400.height), (24, 24));
    assert_eq!(
        engine.render_tile(&tile(2, 400, 15360 - 23, 8640 - 24, 24, 24)),
        None,
        "超出 400% 缩放后页面宽度应拒绝"
    );
    assert_eq!(engine.render_tile(&tile(0, 100, 0, 0, 0, 4)), None);
    assert_eq!(engine.render_tile(&tile(0, 100, 0, 0, 4, 0)), None);
    assert_eq!(engine.render_tile(&tile(0, 100, u32::MAX, 0, 2, 2)), None);
    assert_eq!(
        engine.render_tile(&tile(DEMO_PAGE_COUNT, 100, 0, 0, 4, 4)),
        None
    );
}

#[test]
fn demo_factory_pipeline_returns_the_same_synthetic_tile() {
    let pipeline = RenderPipeline::new(
        PipelineConfig {
            workers: Some(2),
            memory_budget_bytes: 8 * 1024 * 1024,
        },
        Arc::new(DemoEngineFactory::new()),
    )
    .expect("演示工厂应能创建 worker");
    let request = tile(2, 100, 32, 48, 64, 32);
    assert_eq!(
        pipeline.request(request, RenderPriority::Visible),
        RequestState::Queued
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let result = loop {
        if let Some(result) = pipeline.poll() {
            break result;
        }
        assert!(Instant::now() < deadline, "等待演示 tile 渲染超时");
        thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(result.request, request);
    let rendered = match result.status {
        TileRenderStatus::Ready(bitmap) => bitmap,
        other => panic!("演示渲染应返回 Ready，实际为 {other:?}"),
    };
    assert_eq!(
        rendered,
        opened().render_tile(&request).expect("直接渲染应成功"),
        "并行 worker 与直接渲染必须产生相同位图"
    );

    let stats = pipeline.stats();
    assert_eq!(stats.worker_count, 2);
    assert_eq!(stats.completed_results, 1);
    assert_eq!(stats.failed_results, 0);
    assert_eq!(stats.cache_entries, 1);
    assert_eq!(stats.cache_bytes, 64 * 32 * 4);
    assert_eq!(
        pipeline.request(request, RenderPriority::Visible),
        RequestState::Cached,
        "再次请求应直接命中演示 tile 缓存"
    );
    assert_eq!(pipeline.stats().cache_hits, 1);

    // 复用小缓冲/大缓冲由 worker 处理，结果不能残留旧尺寸的可见内容。
    let small = OwnedBitmap::from_rgba(1, 1, vec![0; 4]).expect("构造一像素缓冲");
    let mut worker =
        TileWorkerFactory::build(&DemoEngineFactory::new()).expect("演示 worker 工厂构建成功");
    let reused = worker
        .render_tile(&request, Some(small))
        .expect("worker 应接受较小复用缓冲并自行扩容")
        .expect("有效请求应产生位图");
    assert_eq!(reused, rendered);
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
    })
}

#[test]
fn demo_tile_pixels_match_pre_optimization_golden() {
    let engine = opened();
    // 覆盖整页、文字区域边缘、不同缩放与非对齐小矩形；期望值由优化前的实现录得。
    let cases = [
        (0, 100, 0, 0, 960, 540, 0x75e8_ed70_3a90_7806),
        (0, 100, 0, 0, 240, 80, 0x8dba_eb88_9d37_8f32),
        (0, 100, 0, 0, 160, 32, 0x7bdf_b24f_2560_b8e9),
        (12, 100, 40, 40, 120, 40, 0x4855_d558_59da_f894),
        (99, 100, 3800, 2100, 40, 60, 0x4ac6_8cbc_4827_76a5),
        (7, 150, 5200, 1800, 200, 120, 0x29c7_2808_e28b_a591),
        (
            99,
            400,
            15360 - 960,
            8640 - 540,
            960,
            540,
            0x92e3_b000_5b04_984d,
        ),
        (42, 25, 0, 0, 240, 135, 0xff53_4e72_6a0b_229e),
        (58, 75, 2757, 1549, 123, 71, 0x271d_5b27_3a81_7d8a),
    ];
    for (page, zoom, x, y, w, h, expected) in cases {
        let bitmap = engine.render_tile(&tile(page, zoom, x, y, w, h)).expect("金样矩形应可渲染");
        assert_eq!(
            fnv1a(&bitmap.pixels),
            expected,
            "page={page} zoom={zoom} rect=({x},{y},{w},{h}) 的像素内容发生变化"
        );
    }
}
