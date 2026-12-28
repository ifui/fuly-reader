//! PDF 阅读窗口的交互与错误状态测试。

use std::path::Path;
use std::time::{Duration, Instant};

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocInfo, DocSource, EngineKind, OpenOpts, OutlineNode,
    PageId, PageSize, SearchHit, SearchOpts, TileRequest, ZoomLevel,
};
use freader_core::mock::MockEngine;
use freader_ui::ReaderApp;
use fui::Key;
use fui_test::{Harness, Role, Setup};

fn mock_app() -> ReaderApp {
    ReaderApp::load(Box::new(MockEngine::new()), Path::new("demo.pdf"))
}

fn wait_for_image(harness: &mut Harness<ReaderApp>, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.advance(Duration::from_millis(16));
        if harness.find(Role::Image, name).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "等待页面位图超时：{name}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for_image_count(harness: &mut Harness<ReaderApp>, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.advance(Duration::from_millis(16));
        if harness.all(Role::Image).len() == count {
            return;
        }
        assert!(Instant::now() < deadline, "等待 {count} 个页面 tile 超时");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn toolbars_navigate_pages_and_zoom() {
    let mut harness = Harness::with(Setup::new().size(1000, 700), mock_app());

    assert!(harness.find(Role::Label, "1 / 2 页").is_some());
    assert!(harness.find(Role::Label, "缩放 100%").is_some());
    wait_for_image(&mut harness, "PDF 第 1 页");

    harness.click(Role::Button, "下一页");
    wait_for_image(&mut harness, "PDF 第 2 页");
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());

    harness.click(Role::Button, "放大");
    assert!(harness.find(Role::Label, "缩放 125%").is_some());

    harness.click(Role::Button, "缩小");
    assert!(harness.find(Role::Label, "缩放 100%").is_some());

    harness.key(Key::Left);
    assert!(harness.find(Role::Label, "1 / 2 页").is_some());

    harness.key(Key::PageDown);
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());

    harness.key(Key::Home);
    assert!(harness.find(Role::Label, "1 / 2 页").is_some());

    // 已在首页，继续按上一页不能下溢或丢失当前位图。
    harness.key(Key::Left);
    assert!(harness.find(Role::Label, "1 / 2 页").is_some());
    wait_for_image(&mut harness, "PDF 第 1 页");
}

#[test]
fn end_key_opens_last_page() {
    let mut harness = Harness::with(Setup::new().size(1000, 700), mock_app());

    harness.key(Key::End);
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    wait_for_image(&mut harness, "PDF 第 2 页");

    // 末页继续向后翻仍停留在末页。
    harness.key(Key::Right);
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
}

#[test]
fn error_state_shows_source_and_message_in_window() {
    let app = ReaderApp::error("missing.pdf", "文件不存在或不是普通文件。");
    let harness = Harness::with(Setup::new().size(1000, 700), app);

    assert!(harness.find(Role::Heading, "无法打开文档").is_some());
    assert!(harness.find(Role::Label, "来源：missing.pdf").is_some());
    assert!(harness.find(Role::Label, "文件不存在或不是普通文件。").is_some());
    assert!(harness.find(Role::Button, "下一页").is_none());
}

struct FailingOpen;

impl DocEngine for FailingOpen {
    fn kind(&self) -> EngineKind {
        EngineKind::Pdf
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::RENDER_BITMAP
    }

    fn open(
        &mut self,
        _source: &DocSource,
        _opts: &OpenOpts,
        _progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        Err(DocError::Format("模拟损坏 PDF".to_owned()))
    }

    fn page_count(&self) -> usize {
        0
    }

    fn page_size(&self, _page: PageId, _zoom: ZoomLevel) -> PageSize {
        PageSize::ZERO
    }

    fn render_tile(&self, _req: &TileRequest) -> Option<freader_core::engine::OwnedBitmap> {
        None
    }

    fn text_chunk(
        &self,
        _page: PageId,
        _line_range: std::ops::Range<usize>,
    ) -> Result<Vec<freader_core::engine::Line>, DocError> {
        Err(DocError::Unsupported("只读位图引擎".to_owned()))
    }

    fn search(
        &self,
        _query: &str,
        _opts: &SearchOpts,
        _sink: &mut dyn FnMut(SearchHit),
    ) -> Result<(), DocError> {
        Err(DocError::Unsupported("只读位图引擎".to_owned()))
    }

    fn outline(&self) -> &[OutlineNode] {
        &[]
    }
}

#[test]
fn engine_open_failure_is_rendered_in_window() {
    let app = ReaderApp::load(Box::new(FailingOpen), Path::new("broken.pdf"));
    let harness = Harness::with(Setup::new().size(1000, 700), app);

    assert!(harness.find(Role::Heading, "无法打开文档").is_some());
    assert!(harness.find(Role::Label, "来源：broken.pdf").is_some());
    assert!(harness.find(Role::Label, "文档格式错误：模拟损坏 PDF").is_some());
    assert!(harness.find(Role::Button, "下一页").is_none());
}

#[test]
fn zoom_above_tile_size_composes_adjacent_bitmaps() {
    let mut harness = Harness::with(Setup::new().size(1000, 700), mock_app());
    wait_for_image(&mut harness, "PDF 第 1 页");

    for _ in 0..3 {
        harness.click(Role::Button, "放大");
    }
    assert!(harness.find(Role::Label, "缩放 175%").is_some());
    wait_for_image_count(&mut harness, 2);

    let mut tiles = harness
        .all(Role::Image)
        .iter()
        .map(|element| element.rect())
        .collect::<Vec<_>>();
    tiles.sort_by(|left, right| left.x.total_cmp(&right.x));
    assert_eq!(tiles.len(), 2);
    assert_eq!((tiles[0].w, tiles[0].h), (512.0, 315.0));
    assert_eq!((tiles[1].w, tiles[1].h), (48.0, 315.0));
    assert_eq!(tiles[0].x + tiles[0].w, tiles[1].x);
    assert_eq!(tiles[0].y, tiles[1].y);

    // 翻到下一页时旧 epoch 的 tile 不能继续显示。
    harness.click(Role::Button, "下一页");
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    assert_eq!(harness.all(Role::Image).len(), 0);
    wait_for_image_count(&mut harness, 2);
}
