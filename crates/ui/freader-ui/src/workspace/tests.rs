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
use fui::{Rect, Shortcut};
use fui_test::{Harness, Role, Setup};

use crate::appearance::{MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH, light_theme};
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

fn pixel(harness: &Harness<ReaderWorkspace>, x: u32, y: u32) -> u32 {
    let snapshot = harness.snapshot();
    assert!(
        x < snapshot.width && y < snapshot.height,
        "像素 ({x}, {y}) 超出窗口"
    );
    snapshot.pixels[(y * snapshot.width + x) as usize] & 0x00ff_ffff
}

fn assert_pixel(harness: &Harness<ReaderWorkspace>, x: u32, y: u32, expected: u32, what: &str) {
    let actual = pixel(harness, x, y);
    assert_eq!(
        actual, expected,
        "{what}：像素 ({x}, {y}) 为 #{actual:06x}，应为 #{expected:06x}"
    );
}

fn center_x(rect: Rect) -> f32 {
    rect.x + rect.w / 2.0
}

/// 按 UI 设计文档校正后的框架尺寸：顶栏 51px（含线）、导航宽度、页面居中，
/// 以及最小窗口下展开侧栏的底部操作区仍然完整可见。
#[test]
fn documented_frame_metrics_hold_at_default_and_minimum_window() {
    let gate = Arc::new(Gate::default());
    gate.release();
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820).theme(light_theme()), app);
    harness.app.open_path(Path::new("alpha.pdf"));
    wait_ready(&mut harness, 1);
    wait_image(&mut harness, "PDF 第 1 页");

    // 顶栏总高 51px：内容行 50px + 底部 1px 细线，细线下方就是阅读台面。
    assert_pixel(&harness, 1200, 0, 0xffffff, "顶栏首行");
    assert_pixel(&harness, 1200, 49, 0xffffff, "顶栏内容行末行");
    assert_pixel(&harness, 1200, 50, 0xd8d8d8, "顶栏底部细线");
    assert_pixel(&harness, 1200, 51, 0xf2f2f2, "细线下方的阅读台面");

    // 收起态：64px 导航轨 + 12px 把手列，页面在剩余文档区居中。
    assert_pixel(&harness, 10, 180, 0xfafafa, "收起导航轨");
    assert_pixel(&harness, 70, 180, 0xf2f2f2, "收起把手列");
    assert_pixel(&harness, 76, 180, 0xd8d8d8, "收起竖线");
    let page = harness.get(Role::Image, "PDF 第 1 页").rect();
    assert!(
        (center_x(page) - 664.0).abs() <= 0.5,
        "收起侧栏后页面应居中于文档区：{page:?}"
    );
    assert!(
        page.x >= 88.0 && page.x + page.w <= 1240.0,
        "页面不应侵入导航：{page:?}"
    );

    // 展开态：224px 导航 + 12px 把手列，竖线随右边界移动，页面重新居中。
    expand_sidebar(&mut harness);
    wait_image(&mut harness, "PDF 第 1 页");
    assert_pixel(&harness, 76, 180, 0xfafafa, "展开导航表面");
    assert_pixel(&harness, 200, 180, 0xfafafa, "展开导航表面右侧");
    assert_pixel(&harness, 236, 180, 0xd8d8d8, "展开竖线");
    let page = harness.get(Role::Image, "PDF 第 1 页").rect();
    assert!(
        (center_x(page) - 744.0).abs() <= 0.5,
        "展开侧栏后页面应居中于文档区：{page:?}"
    );

    // 最小窗口：960×640 下展开侧栏，底部操作与说明仍完整可见，页面重新居中。
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(
        Setup::new()
            .size(MIN_WINDOW_WIDTH as u32, MIN_WINDOW_HEIGHT as u32)
            .theme(light_theme()),
        app,
    );
    harness.app.open_path(Path::new("alpha.pdf"));
    wait_ready(&mut harness, 1);
    wait_image(&mut harness, "PDF 第 1 页");
    expand_sidebar(&mut harness);
    wait_image(&mut harness, "PDF 第 1 页");

    let export = harness.get(Role::Button, "导出诊断日志").rect();
    assert!(
        export.y >= HEADER_HEIGHT && export.y + export.h <= MIN_WINDOW_HEIGHT,
        "最小高度下导出按钮应完整可见：{export:?}"
    );
    let note = harness.get(Role::Label, "本地读取 · 不修改原文件").rect();
    assert!(
        note.y >= HEADER_HEIGHT && note.y + note.h <= MIN_WINDOW_HEIGHT,
        "最小高度下底部说明应完整可见：{note:?}"
    );
    assert!(export.y + export.h <= note.y, "导出按钮与说明不应重叠");
    assert!(
        note.x >= 0.0 && note.x + note.w <= SIDEBAR_WIDTH,
        "底部说明不应溢出侧栏：{note:?}"
    );
    assert!(
        export.x >= 0.0 && export.x + export.w <= SIDEBAR_WIDTH,
        "导出按钮不应溢出侧栏：{export:?}"
    );
    let page = harness.get(Role::Image, "PDF 第 1 页").rect();
    assert!(
        (center_x(page) - 604.0).abs() <= 0.5,
        "最小窗口展开侧栏后页面应居中：{page:?}"
    );
    assert!(
        page.x >= 248.0 && page.x + page.w <= MIN_WINDOW_WIDTH,
        "最小窗口下页面不应被侧栏遮住：{page:?}"
    );
}

/// 空、加载、失败三类状态页共用居中的窄栏：标题、说明、按钮与文档区同轴，
/// 长错误文案限宽换行而不贴着左边缘铺开。
#[test]
fn status_pages_are_centered_and_constrain_their_copy() {
    const EMPTY_HINT: &str = "从左侧栏打开文档。每个文档都有独立标签，可同时保留并快速切换。";
    const EMPTY_SHORTCUT: &str = "Ctrl+O 打开文档 · Ctrl+W 关闭当前标签";
    const ERROR_MESSAGE: &str = "测试：这个文件无法打开，因为页目录已经损坏，无法建立页码索引。请确认文件完整后重试，或者先导出诊断日志以便排查问题。";
    const ERROR_NOTE: &str = "当前标签不会影响其他文档；也可以从顶部标签栏关闭它。";
    const CENTER: f32 = 664.0;

    let app = ReaderWorkspace::without_opener(SessionLog::disabled());
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    harness.frame();
    let title = harness.get(Role::Heading, "开始阅读").rect();
    assert!(
        (center_x(title) - CENTER).abs() <= 0.5,
        "空状态标题应与文档区同轴：{title:?}"
    );
    let hint = harness.get(Role::Label, EMPTY_HINT).rect();
    assert!(
        (center_x(hint) - CENTER).abs() <= 0.5,
        "空状态说明应与文档区同轴：{hint:?}"
    );
    assert!(
        hint.w <= STATUS_PAGE_MAX_WIDTH + 0.5,
        "空状态说明应限制在内容栏内：{hint:?}"
    );
    let shortcut = harness.get(Role::Label, EMPTY_SHORTCUT).rect();
    assert!(
        (center_x(shortcut) - CENTER).abs() <= 0.5,
        "空状态快捷键提示应与文档区同轴：{shortcut:?}"
    );

    // 加载态：门闩挡住引擎构建时，标题与文件名同样居中。
    let gate = Arc::new(Gate::default());
    let app = ReaderWorkspace::new(SessionLog::disabled(), gated_opener(Arc::clone(&gate)));
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    let release = ReleaseOnDrop(Arc::clone(&gate));
    harness.app.open_path(Path::new("正在载入的文档.pdf"));
    harness.frame();
    assert!(
        gate.wait_until_entered(1, Duration::from_secs(5)),
        "打开线程未进入门闩"
    );
    let heading = harness.get(Role::Heading, "正在打开文档…").rect();
    assert!(
        (center_x(heading) - CENTER).abs() <= 0.5,
        "加载状态标题应与文档区同轴：{heading:?}"
    );
    let name = harness.get(Role::Label, "正在载入的文档.pdf").rect();
    assert!(
        (center_x(name) - CENTER).abs() <= 0.5,
        "加载状态文件名应与文档区同轴：{name:?}"
    );
    assert!(
        name.w <= STATUS_PAGE_MAX_WIDTH + 0.5,
        "加载状态文件名应限制在内容栏内：{name:?}"
    );
    drop(release);

    // 失败态：长文案限宽换行，整组内容与按钮保持居中。
    let app = ReaderWorkspace::error("alpha.pdf", ERROR_MESSAGE);
    let mut harness = Harness::with(Setup::new().size(1240, 820), app);
    harness.frame();
    for (role, name) in [
        (Role::Heading, "无法打开文档"),
        (Role::Label, "来源：alpha.pdf"),
        (Role::Label, ERROR_MESSAGE),
        (Role::Label, ERROR_NOTE),
    ] {
        let rect = harness.get(role, name).rect();
        assert!(
            (center_x(rect) - CENTER).abs() <= 0.5,
            "失败状态“{name}”应与文档区同轴：{rect:?}"
        );
    }
    let message = harness.get(Role::Label, ERROR_MESSAGE).rect();
    assert!(
        message.w <= STATUS_PAGE_MAX_WIDTH + 0.5,
        "失败状态长文案应限宽换行：{message:?}"
    );
    let action = harness.get(Role::Button, "打开其他文档").rect();
    assert!(
        (center_x(action) - CENTER).abs() <= 0.5,
        "失败状态主按钮应与文档区同轴：{action:?}"
    );
    assert!(
        action.y > message.y + message.h,
        "失败状态主按钮应在错误信息下方：{action:?} / {message:?}"
    );
}
