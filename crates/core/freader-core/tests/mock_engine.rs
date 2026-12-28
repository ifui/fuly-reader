//! 轻量 mock 引擎的契约测试：覆盖状态清理、文本/搜索/大纲与 tile 渲染边界。

#![cfg(feature = "demo")]

use std::path::PathBuf;
use std::sync::Arc;

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocSource, EngineFactory, EngineKind, OpenOpts, PageId,
    PageSize, Rect, SearchHit, SearchOpts, SpanFlags, TileRect, TileRequest, ZoomLevel,
};
use freader_core::mock::{MockEngine, MockEngineFactory};
use freader_core::registry::EngineRegistry;

fn source() -> DocSource {
    DocSource::File(PathBuf::from("ignored.mock"))
}

fn opened_engine() -> MockEngine {
    let mut engine = MockEngine::new();
    engine
        .open(&source(), &OpenOpts::default(), &mut |_| {})
        .expect("演示文档应打开成功");
    engine
}

fn tile_request(page: usize, x: u32, y: u32, w: u32, h: u32) -> TileRequest {
    TileRequest {
        page: PageId(page),
        zoom: ZoomLevel::default(),
        rect: TileRect { x, y, w, h },
        epoch: 0,
    }
}

fn collect_hits(engine: &MockEngine, query: &str, case_insensitive: bool) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    engine
        .search(query, &SearchOpts { case_insensitive }, &mut |hit| {
            hits.push(hit)
        })
        .expect("演示文档搜索应成功");
    hits
}

fn page_text(engine: &MockEngine, page: PageId) -> String {
    engine
        .text_chunk(page, 0..usize::MAX)
        .expect("演示文本页应可读取")
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn demo_unopened_state_is_empty_and_predictable() {
    let engine = MockEngine::new();
    assert_eq!(engine.kind(), EngineKind::Demo);
    assert_eq!(engine.capabilities(), Capabilities::all());
    assert_eq!(engine.page_count(), 0);
    assert_eq!(
        engine.page_size(PageId(0), ZoomLevel::default()),
        PageSize::ZERO
    );
    assert!(engine.outline().is_empty());
    assert_eq!(engine.render_tile(&tile_request(0, 0, 0, 1, 1)), None);
    match engine.text_chunk(PageId(0), 0..1) {
        Err(DocError::Unsupported(_)) => {}
        other => panic!("未打开文本访问应返回 Unsupported，实际为 {other:?}"),
    }
    let mut hits = 0usize;
    let result = engine.search("needle", &SearchOpts::default(), &mut |_| hits += 1);
    assert!(matches!(result, Err(DocError::Unsupported(_))));
    assert_eq!(hits, 0);
}

#[test]
fn demo_open_reports_metadata_and_monotonic_progress() {
    let mut progress = Vec::new();
    let mut engine = MockEngine::new();
    let info = engine
        .open(&source(), &OpenOpts::default(), &mut |value| {
            progress.push(value)
        })
        .expect("演示文档应打开成功");
    assert_eq!(progress, vec![0.0, 1.0]);
    assert!(progress.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(progress.last().copied(), Some(1.0));
    assert_eq!(info.title, "ignored.mock");
    assert_eq!(info.page_count, 2);
    assert_eq!(info.encoding, Some("UTF-8"));
    assert!(info.size_bytes > 0);
    assert_eq!(engine.page_count(), 2);
}

#[test]
fn demo_read_only_rejection_clears_a_previously_open_document() {
    let mut engine = opened_engine();
    assert_eq!(engine.page_count(), 2);
    let result = engine.open(
        &source(),
        &OpenOpts {
            read_only: false,
            ..OpenOpts::default()
        },
        &mut |_| {},
    );
    match result {
        Err(DocError::Unsupported(message)) => assert!(message.contains("只读")),
        Err(other) => panic!("只读拒绝应为 Unsupported，实际为 {other:?}"),
        Ok(_) => panic!("非只读模式不应打开成功"),
    }
    assert_eq!(engine.page_count(), 0);
    assert!(engine.outline().is_empty());
    assert_eq!(engine.render_tile(&tile_request(0, 0, 0, 1, 1)), None);
    assert!(matches!(
        engine.text_chunk(PageId(0), 0..1),
        Err(DocError::Unsupported(_))
    ));
    assert!(matches!(
        engine.search("needle", &SearchOpts::default(), &mut |_| {}),
        Err(DocError::Unsupported(_))
    ));
}

#[test]
fn demo_zoom_and_page_bounds_are_applied() {
    let engine = opened_engine();
    let sizes = [(25, 80, 45), (100, 320, 180), (400, 1280, 720)];
    for (percent, width, height) in sizes {
        let zoom = ZoomLevel::from_percent(percent).expect("档位应有效");
        assert_eq!(
            engine.page_size(PageId(0), zoom),
            PageSize { width, height },
            "{percent}%"
        );
    }
    assert_eq!(
        engine.page_size(PageId(2), ZoomLevel::default()),
        PageSize::ZERO
    );
    assert_eq!(
        engine.page_size(PageId(usize::MAX), ZoomLevel::default()),
        PageSize::ZERO
    );
}

#[test]
fn demo_tile_pixels_follow_request_and_ignore_epoch() {
    let engine = opened_engine();
    let request = tile_request(0, 1, 2, 3, 2);
    let bitmap = engine.render_tile(&request).expect("合法 tile 应渲染成功");
    assert_eq!(bitmap.width, 3);
    assert_eq!(bitmap.height, 2);
    assert_eq!(bitmap.stride, 12);
    assert_eq!(bitmap.pixels.len(), 24);
    assert!(bitmap.is_valid());
    assert_eq!(&bitmap.pixels[0..4], &[33, 66, 99, 255]);
    assert_eq!(&bitmap.pixels[4..8], &[34, 66, 100, 255]);

    let later_epoch = TileRequest {
        epoch: 99,
        ..request
    };
    assert_eq!(engine.render_tile(&later_epoch), Some(bitmap.clone()));
    let page_one = engine
        .render_tile(&tile_request(1, 0, 0, 1, 1))
        .expect("第二页 tile 应渲染成功");
    assert_eq!(page_one.pixels.as_ref(), &[48, 104, 80, 255]);

    let edge = engine
        .render_tile(&tile_request(0, 319, 179, 1, 1))
        .expect("右下角 tile 应渲染成功");
    assert_eq!(edge.pixels.as_ref(), &[95, 115, 146, 255]);
    assert!(edge.is_valid());
}

#[test]
fn demo_invalid_tile_requests_return_none() {
    let engine = opened_engine();
    let valid = tile_request(0, 0, 0, 1, 1);
    let requests = [
        TileRequest {
            rect: TileRect {
                x: 0,
                y: 0,
                w: 0,
                h: 1,
            },
            ..valid
        },
        TileRequest {
            rect: TileRect {
                x: 0,
                y: 0,
                w: 1,
                h: 0,
            },
            ..valid
        },
        TileRequest {
            rect: TileRect {
                x: 320,
                y: 0,
                w: 1,
                h: 1,
            },
            ..valid
        },
        TileRequest {
            rect: TileRect {
                x: 0,
                y: 180,
                w: 1,
                h: 1,
            },
            ..valid
        },
        TileRequest {
            rect: TileRect {
                x: u32::MAX,
                y: 0,
                w: 1,
                h: 1,
            },
            ..valid
        },
        TileRequest {
            rect: TileRect {
                x: 0,
                y: u32::MAX,
                w: 1,
                h: 1,
            },
            ..valid
        },
        TileRequest {
            page: PageId(2),
            ..valid
        },
    ];
    for (index, request) in requests.iter().enumerate() {
        assert!(
            engine.render_tile(request).is_none(),
            "非法请求 #{index} 应返回 None"
        );
    }
}

#[test]
fn demo_text_chunks_clip_ranges_and_preserve_offsets() {
    let engine = opened_engine();
    let all = engine.text_chunk(PageId(0), 0..usize::MAX).expect("全文应可读取");
    assert_eq!(
        all.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(),
        vec![
            "freader 演示文档",
            "alpha beta",
            "needle first",
            "needle second"
        ]
    );
    assert_eq!(all[0].start, 0);
    for (index, line) in all.iter().enumerate() {
        assert_eq!(line.end - line.start, line.text.len());
        if index > 0 {
            assert_eq!(line.start, all[index - 1].end + 1);
        }
    }
    assert_eq!(
        engine.text_chunk(PageId(0), 1..3).expect("子范围应可读取"),
        all[1..3].to_vec()
    );
    assert_eq!(
        engine.text_chunk(PageId(0), 2..usize::MAX).expect("越界 end 应被截断"),
        all[2..].to_vec()
    );
    for range in [4..8, 3..3, 5..9] {
        assert!(engine.text_chunk(PageId(0), range).expect("空范围应返回空集合").is_empty());
    }
    let second = engine.text_chunk(PageId(1), 0..10).expect("第二页应可读取");
    assert_eq!(second.len(), 2);
    assert_eq!(second[0].start, 0);
    assert_eq!(second[0].text, "第二页");
    assert_eq!(second[1].text, "Needle on page two");
    assert_eq!(second[1].start, second[0].end + 1);
    match engine.text_chunk(PageId(2), 0..1) {
        Err(DocError::NotFound(_)) => {}
        other => panic!("不存在页的文本访问应返回 NotFound，实际为 {other:?}"),
    }
}

#[test]
fn demo_search_is_ordered_and_respects_case_option() {
    let engine = opened_engine();
    let text_page_0 = page_text(&engine, PageId(0));
    let text_page_1 = page_text(&engine, PageId(1));

    let exact = collect_hits(&engine, "needle", false);
    assert_eq!(exact.len(), 2);
    for hit in &exact {
        assert_eq!(hit.page, PageId(0));
        assert_eq!(hit.spans.len(), 1);
        let span = &hit.spans[0];
        assert_eq!(span.flags, SpanFlags::SEARCH_MATCH);
        assert_eq!(span.rect, Rect::ZERO);
        assert_eq!(&text_page_0[span.start..span.end], "needle");
    }
    assert!(exact[0].spans[0].start < exact[1].spans[0].start);

    let insensitive = collect_hits(&engine, "NEEDLE", true);
    assert_eq!(
        insensitive.iter().map(|hit| hit.page).collect::<Vec<_>>(),
        vec![PageId(0), PageId(0), PageId(1)]
    );
    for hit in &insensitive {
        let text = if hit.page == PageId(0) {
            &text_page_0
        } else {
            &text_page_1
        };
        let span = &hit.spans[0];
        assert!(text[span.start..span.end].eq_ignore_ascii_case("needle"));
    }
    assert!(collect_hits(&engine, "NEEDLE", false).is_empty());
    assert_eq!(collect_hits(&engine, "Needle", false).len(), 1);

    let unicode = collect_hits(&engine, "第二页", false);
    assert_eq!(unicode.len(), 1);
    assert_eq!(unicode[0].page, PageId(1));
    let span = &unicode[0].spans[0];
    assert_eq!(&text_page_1[span.start..span.end], "第二页");
    assert!(collect_hits(&engine, "", false).is_empty());
    assert!(collect_hits(&engine, "不存在", true).is_empty());
}

#[test]
fn demo_outline_is_available_only_after_open() {
    let engine = opened_engine();
    let outline = engine.outline();
    assert_eq!(outline.len(), 1);
    assert_eq!(outline[0].title, "freader 演示");
    assert_eq!(outline[0].page, Some(PageId(0)));
    assert_eq!(outline[0].children.len(), 1);
    assert_eq!(outline[0].children[0].title, "第二页");
    assert_eq!(outline[0].children[0].page, Some(PageId(1)));
}

#[test]
fn demo_factory_builds_independent_instances_through_registry() {
    let factory: Arc<dyn EngineFactory> = Arc::new(MockEngineFactory);
    let mut registry = EngineRegistry::new();
    assert!(registry.register(EngineKind::Demo, factory.clone()).is_none());
    assert_eq!(
        registry.registered_kinds().collect::<Vec<_>>(),
        vec![EngineKind::Demo]
    );

    let mut first = registry.build(EngineKind::Demo).expect("构建演示引擎应成功");
    assert_eq!(first.page_count(), 0);
    first
        .open(&source(), &OpenOpts::default(), &mut |_| {})
        .expect("演示文档应打开成功");
    assert_eq!(first.page_count(), 2);

    let second = registry.build(EngineKind::Demo).expect("再次构建应成功");
    assert_eq!(second.page_count(), 0);
}
