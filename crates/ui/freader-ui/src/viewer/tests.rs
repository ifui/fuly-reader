//! 异步渲染接入的阻塞与过期结果测试。

use std::fs;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use freader_core::engine::{
    Capabilities, DocError, DocInfo, EngineKind, Line, OutlineNode, OwnedBitmap, PageSize,
    SearchHit, SearchOpts, ZoomLevel,
};
use fui_test::{Harness, Role, Setup};

use crate::session_log::SessionLog;

use super::*;

static NEXT_LOG_TEST: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "freader-ui-log-{}-{}-{name}",
            std::process::id(),
            NEXT_LOG_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("创建 UI 日志测试目录");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Default)]
struct GateState {
    entered: usize,
    released: bool,
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl Gate {
    fn enter(&self) {
        let mut state = self.state.lock().expect("门闩互斥量未中毒");
        state.entered += 1;
        self.changed.notify_all();
        while !state.released {
            state = self.changed.wait(state).expect("门闩等待未中毒");
        }
    }

    fn wait_until_entered(&self, expected: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().expect("门闩互斥量未中毒");
        while state.entered < expected {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, _) = self.changed.wait_timeout(state, remaining).expect("门闩等待未中毒");
            state = next;
        }
        true
    }

    fn release(&self) {
        self.state.lock().expect("门闩互斥量未中毒").released = true;
        self.changed.notify_all();
    }
}

struct ReleaseOnDrop(Arc<Gate>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

struct BlockingEngine {
    gate: Arc<Gate>,
}

impl DocEngine for BlockingEngine {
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
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        progress(1.0);
        Ok(DocInfo {
            title: "阻塞测试".to_owned(),
            page_count: 2,
            size_bytes: 0,
            encoding: None,
        })
    }

    fn page_count(&self) -> usize {
        2
    }

    fn page_size(&self, page: PageId, _zoom: ZoomLevel) -> PageSize {
        if page.0 < 2 {
            PageSize {
                width: 300,
                height: 200,
            }
        } else {
            PageSize::ZERO
        }
    }

    fn render_tile(&self, request: &TileRequest) -> Option<OwnedBitmap> {
        self.gate.enter();
        let color = match request.page.0 {
            0 => [255, 0, 0, 255],
            1 => [0, 0, 255, 255],
            _ => return None,
        };
        let pixels = usize::try_from(request.rect.w)
            .ok()?
            .checked_mul(usize::try_from(request.rect.h).ok()?)?
            .checked_mul(4)?;
        let mut bytes = Vec::with_capacity(pixels);
        for _ in 0..pixels / 4 {
            bytes.extend_from_slice(&color);
        }
        OwnedBitmap::from_rgba(request.rect.w, request.rect.h, bytes)
    }

    fn text_chunk(&self, _page: PageId, _range: Range<usize>) -> Result<Vec<Line>, DocError> {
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

struct LargePageEngine;

impl DocEngine for LargePageEngine {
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
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        progress(1.0);
        Ok(DocInfo {
            title: "大页测试".to_owned(),
            page_count: 1,
            size_bytes: 0,
            encoding: None,
        })
    }

    fn page_count(&self) -> usize {
        1
    }

    fn page_size(&self, page: PageId, _zoom: ZoomLevel) -> PageSize {
        if page.0 == 0 {
            PageSize {
                width: 3000,
                height: 3000,
            }
        } else {
            PageSize::ZERO
        }
    }

    fn render_tile(&self, request: &TileRequest) -> Option<OwnedBitmap> {
        let pixels = usize::try_from(request.rect.w)
            .ok()?
            .checked_mul(usize::try_from(request.rect.h).ok()?)?
            .checked_mul(4)?;
        OwnedBitmap::from_rgba(request.rect.w, request.rect.h, vec![60; pixels])
    }

    fn text_chunk(&self, _page: PageId, _range: Range<usize>) -> Result<Vec<Line>, DocError> {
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

fn viewer_state(harness: &Harness<ReaderApp>) -> &Viewer {
    let ReaderState::Ready(viewer) = &harness.app.state else {
        panic!("阅读器不应进入错误状态");
    };
    viewer
}

/// 等到当前可见 tile 全部就绪，并确认离屏 tile 的 UI 位图已经释放。
fn settle_visible(harness: &mut Harness<ReaderApp>) -> Vec<usize> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut quiet_frames = 0;
    loop {
        harness.advance(Duration::from_millis(16));
        let viewer = viewer_state(harness);
        assert!(viewer.error.is_none(), "渲染不应失败：{:?}", viewer.error);
        let ready = viewer.pending == 0
            && !viewer.awaiting_layout
            && viewer.tiles.iter().all(|tile| !tile.needed || tile.bitmap.is_some());
        if ready {
            quiet_frames += 1;
            if quiet_frames == 3 {
                break;
            }
        } else {
            quiet_frames = 0;
        }
        assert!(Instant::now() < deadline, "等待可见 tile 渲染结果超时");
        thread::sleep(Duration::from_millis(1));
    }
    let viewer = viewer_state(harness);
    assert_eq!(viewer.pending, 0);
    let visible = viewer
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(index, tile)| tile.needed.then_some(index))
        .collect::<Vec<_>>();
    let loaded = viewer
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(index, tile)| tile.bitmap.is_some().then_some(index))
        .collect::<Vec<_>>();
    assert_eq!(loaded, visible, "只应为当前可见 tile 保留 UI 位图");
    visible
}

#[test]
fn large_page_requests_visible_tiles_then_releases_offscreen_bitmaps() {
    let app = ReaderApp::load(Box::new(LargePageEngine), Path::new("large.pdf"));
    let mut harness = Harness::with(Setup::new().size(1000, 700), app);
    assert_eq!(
        viewer_state(&harness).pipeline.worker_count(),
        1,
        "PDFium 串行后端不应为窗口启动多个渲染 worker"
    );
    let top = settle_visible(&mut harness);
    let total_tiles = viewer_state(&harness).tiles.len();
    assert!(total_tiles > top.len(), "大页应分成多屏 tile");
    assert_eq!(total_tiles, 36);
    assert!(!top.is_empty());

    harness.scroll_at((500.0, 400.0), 0.0, 1.0e9);
    let bottom = settle_visible(&mut harness);
    assert_ne!(top, bottom, "滚动后可见 tile 应改变");
    for &index in &top {
        let tile = &viewer_state(&harness).tiles[index];
        if !tile.needed {
            assert!(
                tile.bitmap.is_none(),
                "离开视口的 tile {index} 仍保留 UI 位图"
            );
        }
    }
    assert!(
        top.iter().any(|index| !bottom.contains(index)),
        "滚动后应释放顶部 tile"
    );
}

#[test]
fn blocked_render_keeps_ui_responsive_and_stale_page_is_discarded() {
    let gate = Arc::new(Gate::default());
    let engine = BlockingEngine {
        gate: Arc::clone(&gate),
    };
    let app = ReaderApp::load(Box::new(engine), Path::new("blocked.pdf"));
    let mut harness = Harness::with(Setup::new().size(1000, 700), app);
    let release = ReleaseOnDrop(Arc::clone(&gate));
    assert!(
        gate.wait_until_entered(1, Duration::from_secs(5)),
        "渲染 worker 未进入门闩"
    );
    assert!(harness.find(Role::Label, "正在准备页面…").is_some());
    assert!(harness.find(Role::Image, "PDF 第 1 页").is_none());

    // worker 仍被门闩阻塞时，UI 线程必须还能响应翻页。
    harness.click(Role::Button, "下一页");
    assert!(harness.find(Role::Label, "2 / 2 页").is_some());
    assert!(harness.find(Role::Image, "PDF 第 1 页").is_none());

    gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    let bitmap = loop {
        harness.advance(Duration::from_millis(16));
        let ready = match &harness.app.state {
            ReaderState::Ready(viewer) => viewer.tiles.first().and_then(|tile| tile.bitmap.clone()),
            ReaderState::Error { .. } => None,
        };
        if let Some(bitmap) = ready {
            break bitmap;
        }
        assert!(Instant::now() < deadline, "等待第二页渲染结果超时");
        thread::sleep(Duration::from_millis(1));
    };
    let ReaderState::Ready(viewer) = &harness.app.state else {
        panic!("阅读器不应进入错误状态");
    };
    assert_eq!(viewer.page_index, 1);
    assert_eq!(viewer.pending, 0);
    assert_eq!(bitmap.size(), (300, 200));
    assert_eq!(
        &bitmap.rgba()[..4],
        &[0, 0, 255, 255],
        "第一页的过期结果覆盖了第二页"
    );
    drop(release);
}

#[test]
fn interactions_are_logged_and_export_button_reports_path() {
    let directory = TestDir::new("session-export");
    let log_dir = directory.path.join("日志 目录");
    let log = SessionLog::start_in(&log_dir);
    let gate = Arc::new(Gate::default());
    gate.release();
    let app = ReaderApp::load_with_log(
        Box::new(BlockingEngine { gate }),
        Path::new("敏感文档名称.pdf"),
        log.clone(),
    );
    let mut harness = Harness::with(Setup::new().size(1000, 700), app);
    let _ = settle_visible(&mut harness);

    harness.click(Role::Button, "放大");
    let _ = settle_visible(&mut harness);
    harness.click(Role::Button, "下一页");
    let _ = settle_visible(&mut harness);
    let viewer = viewer_state(&harness);
    assert_eq!(viewer.page_index, 1);
    assert_eq!(viewer.zoom.percent(), 125);

    harness.click(Role::Button, "导出日志");
    let exported = fs::read_dir(&log_dir)
        .expect("列出日志目录")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with("-export.log"))
        .expect("点击导出后应生成独立快照");
    let expected_status = format!("日志已导出：{}", exported.display());
    assert!(
        harness.find(Role::Label, &expected_status).is_some(),
        "界面应显示导出文件完整路径"
    );
    let exported_text = fs::read_to_string(&exported).expect("读取导出的日志");
    assert!(exported_text.contains("event=engine_open result=ok kind=pdf pages=2 size_bytes=0"));
    assert!(exported_text.contains("event=render_pipeline result=ok workers=1"));
    assert!(
        exported_text
            .contains("event=page_refresh trigger=initial page=1 pages=2 zoom_percent=100")
    );
    assert!(exported_text.contains("event=zoom_change zoom_percent=125 trigger=zoom_in"));
    assert!(exported_text.contains("event=page_refresh trigger=zoom_change"));
    assert!(
        exported_text
            .contains("event=page_refresh trigger=next_page page=2 pages=2 zoom_percent=125")
    );
    assert!(exported_text.contains("event=log_export_requested trigger=button"));
    assert!(
        !exported_text.contains("敏感文档名称.pdf"),
        "日志不应泄露来源路径"
    );

    {
        let ReaderState::Ready(viewer) = &mut harness.app.state else {
            panic!("阅读器不应进入错误状态");
        };
        viewer.record_error("synthetic_failure", "带有敏感细节的模拟渲染错误");
    }
    log.finish("window_closed");
    let session_text =
        fs::read_to_string(log.session_path().expect("自动日志路径")).expect("读取会话日志");
    assert!(session_text.contains("event=render_error stage=view code=synthetic_failure"));
    assert!(session_text.contains("event=log_export_saved bytes="));
    assert!(session_text.contains("event=session_end reason=window_closed"));
    assert!(!session_text.contains("带有敏感细节的模拟渲染错误"));
}
