//! 异步渲染接入的阻塞与过期结果测试。

use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use freader_core::engine::{
    Capabilities, DocError, DocInfo, EngineKind, Line, OutlineNode, OwnedBitmap, PageSize,
    SearchHit, SearchOpts, ZoomLevel,
};
use fui_test::{Harness, Role, Setup};

use super::*;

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
