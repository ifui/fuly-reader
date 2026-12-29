//! 多标签工作区：后台打开、标签切换与错误隔离测试。

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocInfo, DocSource, EngineKind, Line, OpenOpts, OutlineNode,
    OwnedBitmap, PageId, PageSize, SearchHit, SearchOpts, TileRequest, ZoomLevel,
};
use fui::Shortcut;
use fui_test::{Harness, Role, Setup};

use crate::session_log::SessionLog;

use super::*;

#[derive(Default)]
struct GateState {
    entered: usize,
    released: bool,
}

/// 打开线程入口门闩：验证引擎构建阻塞时窗口仍能绘制并保留加载标签。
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

/// 两页、每页固定纯色的小型内存引擎，只用于工作区交互测试。
struct TestEngine;

impl DocEngine for TestEngine {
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
            title: "工作区测试".to_owned(),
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
        let color = match request.page.0 {
            0 => [200, 30, 30, 255],
            1 => [30, 30, 200, 255],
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

fn gated_opener(gate: Arc<Gate>) -> OpenDocument {
    Arc::new(move |path| {
        gate.enter();
        if path.file_name().is_some_and(|name| name == "broken.pdf") {
            return Err("测试：引擎构建失败".to_owned());
        }
        Ok(Box::new(TestEngine))
    })
}

fn pump_until(
    harness: &mut Harness<ReaderWorkspace>,
    what: &str,
    mut done: impl FnMut(&ReaderWorkspace) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.advance(Duration::from_millis(16));
        if done(&harness.app) {
            return;
        }
        assert!(Instant::now() < deadline, "等待{what}超时");
        thread::sleep(Duration::from_millis(1));
    }
}

fn wait_image(harness: &mut Harness<ReaderWorkspace>, alt: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.advance(Duration::from_millis(16));
        if harness.find(Role::Image, alt).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "等待页面图像 {alt} 超时");
        thread::sleep(Duration::from_millis(1));
    }
}

fn wait_ready(harness: &mut Harness<ReaderWorkspace>, id: u64) {
    pump_until(harness, "标签载入完成", |app| {
        app.tabs.iter().any(|tab| {
            tab.id == id
                && matches!(
                    &tab.state,
                    TabState::Document(reader)
                        if matches!(&reader.state, ReaderState::Ready(_))
                )
        })
    });
}

fn expand_sidebar(harness: &mut Harness<ReaderWorkspace>) {
    harness.click(Role::Button, "展开侧栏");
    harness.frame();
    assert!(harness.find(Role::Button, "收起侧栏").is_some());
}

#[test]
fn empty_workspace_has_sidebar_and_no_opener_is_explicit() {
    let app = ReaderWorkspace::without_opener(SessionLog::disabled());
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    assert!(harness.find(Role::Label, "没有打开的文档").is_some());
    assert!(harness.find(Role::Button, "打开文档").is_some());
    assert!(harness.find(Role::Button, "展开侧栏").is_some());
    assert!(harness.find(Role::Heading, "开始阅读").is_some());
    assert!(harness.find(Role::Button, "上一页").is_none());
    assert!(harness.find(Role::Label, "尚未打开文档").is_none());

    expand_sidebar(&mut harness);
    assert!(harness.find(Role::Heading, "开始阅读").is_some());
    assert!(harness.find(Role::Button, "上一页").is_some());
    assert!(harness.find(Role::Label, "尚未打开文档").is_some());

    let with_opener = Harness::with(
        Setup::new().size(1240, 820),
        ReaderWorkspace::new(
            SessionLog::disabled(),
            gated_opener(Arc::new(Gate::default())),
        ),
    );
    assert!(with_opener.find(Role::Label, "没有打开的文档").is_some());
    assert!(with_opener.find(Role::Label, "Ctrl+O 打开文档").is_none());
}

#[test]
fn slow_open_keeps_window_responsive_then_navigation_acts_on_active_tab() {
    let gate = Arc::new(Gate::default());
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    let release = ReleaseOnDrop(Arc::clone(&gate));
    expand_sidebar(&mut harness);

    harness.app.open_path(Path::new("alpha.pdf"));
    harness.frame();
    assert!(
        gate.wait_until_entered(1, Duration::from_secs(5)),
        "打开线程未进入门闩"
    );
    assert!(harness.find(Role::Heading, "正在打开文档…").is_some());
    assert_eq!(harness.app.tabs.len(), 1);
    assert!(harness.find(Role::Tab, "alpha.pdf").is_some());
    assert!(harness.find(Role::Label, "尚未打开文档").is_some());
    assert!(harness.find(Role::Image, "PDF 第 1 页").is_none());

    gate.release();
    wait_ready(&mut harness, 1);
    wait_image(&mut harness, "PDF 第 1 页");
    assert!(harness.find(Role::Heading, "1 / 2 页").is_some());
    assert!(harness.find(Role::Label, "缩放 100%").is_some());

    harness.click(Role::Button, "下一页");
    wait_image(&mut harness, "PDF 第 2 页");
    assert!(harness.find(Role::Heading, "2 / 2 页").is_some());
    harness.click(Role::Button, "放大");
    wait_image(&mut harness, "PDF 第 2 页");
    assert!(harness.find(Role::Label, "缩放 125%").is_some());

    // 第二个标签异步打开后自动激活，第一个标签保持自己的页码和缩放。
    harness.app.open_path(Path::new("beta.pdf"));
    wait_ready(&mut harness, 2);
    wait_image(&mut harness, "PDF 第 1 页");
    assert_eq!(harness.app.tabs.len(), 2);
    assert_eq!(harness.app.active, Some(2));
    assert!(harness.find(Role::Heading, "1 / 2 页").is_some());
    assert!(harness.find(Role::Label, "缩放 100%").is_some());
    assert!(harness.find(Role::Tab, "alpha.pdf").is_some());
    assert!(harness.find(Role::Tab, "beta.pdf").is_some());

    harness.click(Role::Tab, "alpha.pdf");
    assert_eq!(harness.app.active, Some(1));
    assert!(harness.find(Role::Heading, "2 / 2 页").is_some());
    assert!(harness.find(Role::Label, "缩放 125%").is_some());

    harness.shortcut(Shortcut::command('w'));
    harness.frame();
    assert_eq!(harness.app.tabs.len(), 1);
    assert_eq!(harness.app.active, Some(2));
    assert!(harness.find(Role::Heading, "1 / 2 页").is_some());
    assert!(harness.find(Role::Tab, "alpha.pdf").is_none());
    drop(release);
}

#[test]
fn opening_same_path_activates_existing_tab_and_duplicate_names_are_disambiguated() {
    let gate = Arc::new(Gate::default());
    gate.release();
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    harness.app.open_path(Path::new("first/同名.pdf"));
    wait_ready(&mut harness, 1);
    harness.app.open_path(Path::new("second/同名.pdf"));
    wait_ready(&mut harness, 2);
    assert_eq!(harness.app.tabs.len(), 2);
    assert_eq!(harness.app.active, Some(2));

    harness.click(Role::Tab, "同名.pdf · first");
    assert_eq!(harness.app.active, Some(1));
    harness.app.open_path(Path::new("first/同名.pdf"));
    assert_eq!(harness.app.tabs.len(), 2, "重复路径不应再启动打开任务");
    assert_eq!(harness.app.active, Some(1));
    assert!(harness.find(Role::Tab, "同名.pdf · first").is_some());
    assert!(harness.find(Role::Tab, "同名.pdf · second").is_some());
}

#[test]
fn open_failure_stays_in_its_tab_and_other_tabs_remain_usable() {
    let gate = Arc::new(Gate::default());
    gate.release();
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    expand_sidebar(&mut harness);

    harness.app.open_path(Path::new("broken.pdf"));
    pump_until(&mut harness, "打开失败", |app| {
        matches!(
            app.tabs.first().map(|tab| &tab.state),
            Some(TabState::Document(reader))
                if matches!(reader.state, ReaderState::Error { .. })
        )
    });
    assert!(harness.find(Role::Heading, "无法打开文档").is_some());
    assert!(harness.find(Role::Label, "测试：引擎构建失败").is_some());
    assert!(harness.find(Role::Button, "打开其他文档").is_some());

    harness.app.open_path(Path::new("good.pdf"));
    wait_ready(&mut harness, 2);
    wait_image(&mut harness, "PDF 第 1 页");
    assert_eq!(harness.app.tabs.len(), 2);
    assert_eq!(harness.app.active, Some(2));

    harness.click(Role::Tab, "broken.pdf");
    assert_eq!(harness.app.active, Some(1));
    assert!(harness.find(Role::Heading, "无法打开文档").is_some());
    harness.click(Role::Tab, "good.pdf");
    assert_eq!(harness.app.active, Some(2));
    assert!(harness.find(Role::Heading, "1 / 2 页").is_some());
}

#[test]
fn closing_a_loading_tab_discards_its_late_reply() {
    let gate = Arc::new(Gate::default());
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    let release = ReleaseOnDrop(Arc::clone(&gate));

    harness.app.open_path(Path::new("cancelled.pdf"));
    harness.frame();
    assert!(gate.wait_until_entered(1, Duration::from_secs(5)));
    harness.shortcut(Shortcut::command('w'));
    harness.frame();
    assert!(harness.app.tabs.is_empty());
    assert!(harness.find(Role::Heading, "开始阅读").is_some());

    gate.release();
    for _ in 0..20 {
        harness.advance(Duration::from_millis(16));
        thread::sleep(Duration::from_millis(2));
    }
    assert!(harness.app.tabs.is_empty(), "已关闭标签不应被迟到结果复活");
    assert!(harness.find(Role::Heading, "开始阅读").is_some());
    drop(release);
}

#[test]
fn keyboard_open_reaches_system_dialog_and_chosen_paths_open_tabs() {
    let gate = Arc::new(Gate::default());
    gate.release();
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);

    harness.shortcut(Shortcut::command('o'));
    let (dialog_id, _) = harness.output().file_dialog.clone().expect("Ctrl+O 应请求系统文件对话框");
    harness.ctx.input.file_dialog = Some((
        dialog_id,
        vec![
            PathBuf::from("从对话框选择-a.pdf"),
            PathBuf::from("从对话框选择-b.pdf"),
        ],
    ));
    harness.frame();
    assert_eq!(harness.app.tabs.len(), 2);
    wait_ready(&mut harness, 1);
    wait_ready(&mut harness, 2);
    assert_eq!(harness.app.active, Some(2));
    assert!(harness.find(Role::Tab, "从对话框选择-a.pdf").is_some());
    assert!(harness.find(Role::Tab, "从对话框选择-b.pdf").is_some());
}
