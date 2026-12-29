//! PDF 阅读窗口的交互与错误状态测试。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocInfo, DocSource, EngineKind, OpenOpts, OutlineNode,
    PageId, PageSize, SearchHit, SearchOpts, TileRequest, ZoomLevel,
};
use freader_core::mock::MockEngine;
use freader_ui::{ReaderApp, SessionLog};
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

fn wait_for_named_image_rects(
    harness: &mut Harness<ReaderApp>,
    name: &str,
    count: usize,
) -> Vec<fui::Rect> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.advance(Duration::from_millis(16));
        let tiles = harness
            .all(Role::Image)
            .iter()
            .filter(|element| element.name() == Some(name))
            .map(|element| element.rect())
            .collect::<Vec<_>>();
        if tiles.len() >= count {
            return tiles;
        }
        assert!(
            Instant::now() < deadline,
            "等待 {name} 的 {count} 个页面 tile 超时，实际 {} 个",
            tiles.len()
        );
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
    // 连续滚动会同时预取并渲染后续页，必须按页的可访问名称筛选。
    let mut tiles = wait_for_named_image_rects(&mut harness, "PDF 第 1 页", 2);

    tiles.sort_by(|left, right| left.x.total_cmp(&right.x));
    assert_eq!(tiles.len(), 2);
    assert_eq!((tiles[0].w, tiles[0].h), (512.0, 315.0));
    assert_eq!((tiles[1].w, tiles[1].h), (48.0, 315.0));
    assert_eq!(tiles[0].x + tiles[0].w, tiles[1].x);
    assert_eq!(tiles[0].y, tiles[1].y);

    // 连续滚动下翻到下一页会把该页滚到顶部，上一页仍可能在预取区内，不能统计全窗口图片数。
    harness.click(Role::Button, "下一页");
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    let mut second = wait_for_named_image_rects(&mut harness, "PDF 第 2 页", 2);
    second.sort_by(|left, right| left.x.total_cmp(&right.x));
    assert_eq!(
        second.iter().map(|rect| (rect.w, rect.h)).collect::<Vec<_>>(),
        vec![(512.0, 315.0), (48.0, 315.0)]
    );
    assert_eq!(second[0].x + second[0].w, second[1].x);
    assert_eq!(second[0].y, second[1].y);
}

static NEXT_LOG_TEST: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "freader-ui-error-log-{}-{}-{name}",
            std::process::id(),
            NEXT_LOG_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("创建错误窗口日志测试目录");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn error_window_exports_open_failure_log() {
    let directory = TestDir::new("open-failure");
    let log = SessionLog::start_in(&directory.path);
    let app = ReaderApp::load_with_log(
        Box::new(FailingOpen),
        Path::new("敏感错误文档.pdf"),
        log.clone(),
    );
    let mut harness = Harness::with(Setup::new().size(1000, 700), app);
    assert!(harness.find(Role::Heading, "无法打开文档").is_some());
    harness.click(Role::Button, "导出日志");

    let exported = fs::read_dir(&directory.path)
        .expect("列出错误窗口日志目录")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with("-export.log"))
        .expect("错误窗口也应能一键导出日志");
    let expected = format!("日志已导出：{}", exported.display());
    assert!(harness.find(Role::Label, &expected).is_some());
    let text = fs::read_to_string(&exported).expect("读取错误窗口导出日志");
    assert!(text.contains("event=engine_open result=failed kind=pdf error_kind=format"));
    assert!(text.contains("event=log_export_requested trigger=button"));
    assert!(!text.contains("敏感错误文档.pdf"));
    assert!(!text.contains("模拟损坏 PDF"));
    log.finish("window_closed");
}
