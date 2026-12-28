//! PDF 阅读窗口的交互与错误状态测试。

use std::path::Path;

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

#[test]
fn toolbars_navigate_pages_and_zoom() {
    let mut harness = Harness::with(Setup::new().size(1000, 700), mock_app());

    assert!(harness.find(Role::Label, "1 / 2 页").is_some());
    assert!(harness.find(Role::Label, "缩放 100%").is_some());
    assert!(harness.find(Role::Image, "PDF 第 1 页").is_some());

    harness.click(Role::Button, "下一页");
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    assert!(harness.find(Role::Image, "PDF 第 2 页").is_some());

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
    assert!(harness.find(Role::Image, "PDF 第 1 页").is_some());
}

#[test]
fn end_key_opens_last_page() {
    let mut harness = Harness::with(Setup::new().size(1000, 700), mock_app());

    harness.key(Key::End);
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    assert!(harness.find(Role::Image, "PDF 第 2 页").is_some());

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
