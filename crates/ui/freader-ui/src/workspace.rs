//! 多标签阅读工作区：顶部文档标签、左侧操作栏和后台打开。
//!
//! 引擎构建与文档解析在后台线程完成；UI 线程只创建轻量标签并轮询结果，
//! 因此打开大文件时窗口仍可绘制首帧、切换标签和继续翻页。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use freader_core::engine::{DocEngine, DocInfo, DocSource, EngineKind, OpenOpts};
use fui::{Align, App, Color, FileDialog, IconName, Scrollbar, Shortcut, Ui};

use crate::appearance;
use crate::session_log::SessionLog;
use crate::viewer::{ReaderAction, ReaderApp, ReaderState, doc_error_kind};

const OPEN_POLL_INTERVAL: Duration = Duration::from_millis(16);
const SIDEBAR_WIDTH: f32 = 224.0;
const SIDEBAR_COLLAPSED_WIDTH: f32 = 64.0;
const SIDEBAR_HANDLE_WIDTH: f32 = 24.0;
/// 顶栏总高，包含底部 1px 细线。
const HEADER_HEIGHT: f32 = 51.0;
const HEADER_RULE_HEIGHT: f32 = 1.0;
/// 空、加载、失败三类状态页的可读内容宽度上限。
const STATUS_PAGE_MAX_WIDTH: f32 = 520.0;

/// 后台构建一个尚未打开的文档引擎。
///
/// 工作区不直接依赖具体 PDF 后端；主程序提供工厂闭包，测试可提供内存引擎。
/// 返回的错误会显示在当前标签中，不会结束窗口。
pub type OpenDocument = Arc<dyn Fn(&Path) -> Result<Box<dyn DocEngine>, String> + Send + Sync>;

/// freader 的多文档阅读工作区。
pub struct ReaderWorkspace {
    session: SessionLog,
    opener: Option<OpenDocument>,
    tabs: Vec<DocumentTab>,
    active: Option<u64>,
    /// 最近一帧真正绘制的标签；用于在切回标签时恢复它自己的滚动位置。
    shown_tab: Option<u64>,
    next_id: u64,
    open_tx: Sender<OpenReply>,
    open_rx: Receiver<OpenReply>,
    export: ExportState,
    sidebar_expanded: bool,
}

struct DocumentTab {
    id: u64,
    path: PathBuf,
    key: PathBuf,
    source_label: Arc<str>,
    display_name: String,
    state: TabState,
}

enum TabState {
    Loading,
    Document(ReaderApp),
}

enum ExportState {
    Idle,
    Exported(PathBuf),
    Failed(String),
}

#[derive(Default)]
struct UiIntent {
    open: bool,
    export: bool,
    action: Option<ReaderAction>,
}

struct OpenReply {
    id: u64,
    path: PathBuf,
    elapsed: Duration,
    result: Result<PreparedDocument, OpenFailure>,
}

struct PreparedDocument {
    engine: Box<dyn DocEngine>,
    info: DocInfo,
    kind: EngineKind,
    open_elapsed: Duration,
}

struct OpenFailure {
    stage: OpenStage,
    kind: &'static str,
    message: String,
}

enum OpenStage {
    EngineBuild,
    DocumentOpen,
}

impl ReaderWorkspace {
    /// 创建没有文档、也没有文档打开器的工作区。
    pub fn without_opener(session: SessionLog) -> Self {
        let (open_tx, open_rx) = mpsc::channel();
        Self {
            session,
            opener: None,
            tabs: Vec::new(),
            active: None,
            shown_tab: None,
            next_id: 1,
            open_tx,
            open_rx,
            export: ExportState::Idle,
            sidebar_expanded: false,
        }
    }

    /// 创建由调用方提供引擎工厂的工作区。
    pub fn new(session: SessionLog, opener: OpenDocument) -> Self {
        Self::without_opener(session).with_opener(opener)
    }

    /// 为工作区配置打开新文档时使用的引擎工厂。
    pub fn with_opener(mut self, opener: OpenDocument) -> Self {
        self.opener = Some(opener);
        self
    }

    /// 显示只包含一条错误的工作区，用于路径校验等窗口创建前的失败。
    pub fn error(source_label: impl Into<String>, message: impl Into<String>) -> Self {
        Self::error_with_log(source_label, message, SessionLog::disabled())
    }

    /// 带会话日志的错误工作区；仍可关闭错误标签并从左栏打开其他文档。
    pub fn error_with_log(
        source_label: impl Into<String>,
        message: impl Into<String>,
        session: SessionLog,
    ) -> Self {
        let mut workspace = Self::without_opener(session);
        workspace.show_error(source_label, message);
        workspace
    }

    /// 在当前标签栏增加一个错误标签，用于源路径不存在等窗口创建前的失败。
    pub fn show_error(&mut self, source_label: impl Into<String>, message: impl Into<String>) {
        let label = source_label.into();
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let reader = ReaderApp::error_with_log(label.clone(), message, self.session.clone());
        self.tabs.push(DocumentTab {
            id,
            path: PathBuf::from(&label),
            key: PathBuf::from(&label),
            source_label: Arc::from(label.as_str()),
            display_name: display_name(Path::new(&label)),
            state: TabState::Document(reader),
        });
        self.active = Some(id);
    }

    /// 在后台打开文档。同一路径已经开有标签时只切换到该标签。
    ///
    /// 标签立即出现并显示加载状态；引擎构建、打开和出错都通过 UI 线程轮询接收。
    pub fn open_path(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if let Some(tab) = self.tabs.iter().find(|tab| tab.key == key) {
            self.active = Some(tab.id);
            self.session.record("tab_activated", "trigger=duplicate_open");
            return;
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let source_label = path.display().to_string();
        let display = display_name(&path);
        self.tabs.push(DocumentTab {
            id,
            path: path.clone(),
            key,
            source_label: Arc::from(source_label.as_str()),
            display_name: display,
            state: TabState::Loading,
        });
        self.active = Some(id);
        self.session.record("tab_open_requested", "mode=async");

        let Some(opener) = self.opener.clone() else {
            self.fail_loading_tab(id, "当前窗口没有配置文档打开器。", "no_opener");
            return;
        };
        let sender = self.open_tx.clone();
        let thread_path = path.clone();
        let spawn_result =
            thread::Builder::new().name("freader-document-open".to_owned()).spawn(move || {
                let reply = prepare_document(id, &thread_path, opener);
                let _ = sender.send(reply);
            });
        if spawn_result.is_err() {
            self.fail_loading_tab(
                id,
                "无法创建后台打开线程，当前平台可能不支持新的线程。",
                "open_thread_spawn_failed",
            );
        }
    }

    fn fail_loading_tab(&mut self, id: u64, message: &str, kind: &'static str) {
        self.session.record(
            "tab_open_error",
            &format!("stage=workspace error_kind={kind}"),
        );
        self.replace_with_error(id, "无法打开文档".to_owned(), message.to_owned());
    }

    fn replace_with_error(&mut self, id: u64, title: String, message: String) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let source_label = tab.source_label.clone();
        let mut reader =
            ReaderApp::error_with_log(source_label.to_string(), message, self.session.clone());
        if let ReaderState::Error { title: slot, .. } = &mut reader.state {
            *slot = title;
        }
        tab.state = TabState::Document(reader);
    }

    fn poll_open_results(&mut self) {
        let mut replies = Vec::new();
        while let Ok(reply) = self.open_rx.try_recv() {
            replies.push(reply);
        }
        for reply in replies {
            if !self.tabs.iter().any(|tab| tab.id == reply.id) {
                self.session.record("tab_open_discarded", "trigger=closed_before_ready");
                continue;
            }
            match reply.result {
                Ok(prepared) => {
                    self.session.record(
                        "engine_build",
                        &format!(
                            "result=ok backend={} elapsed_ms={}",
                            prepared.kind.as_str(),
                            reply
                                .elapsed
                                .as_millis()
                                .saturating_sub(prepared.open_elapsed.as_millis())
                        ),
                    );
                    self.session.record(
                        "engine_open",
                        &format!(
                            "result=ok kind={} pages={} size_bytes={} elapsed_ms={}",
                            prepared.kind.as_str(),
                            prepared.info.page_count,
                            prepared.info.size_bytes,
                            prepared.open_elapsed.as_millis()
                        ),
                    );
                    let reader = ReaderApp::from_prepared_with_log(
                        prepared.engine,
                        prepared.info,
                        &reply.path,
                        self.session.clone(),
                    );
                    if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == reply.id) {
                        tab.state = TabState::Document(reader);
                    }
                    let ready =
                        self.tabs.iter().find(|tab| tab.id == reply.id).is_some_and(|tab| {
                            matches!(
                                &tab.state,
                                TabState::Document(reader)
                                    if matches!(&reader.state, ReaderState::Ready(_))
                            )
                        });
                    self.session.record(
                        "tab_ready",
                        &format!(
                            "elapsed_ms={} result={}",
                            reply.elapsed.as_millis(),
                            if ready { "ok" } else { "error" }
                        ),
                    );
                }
                Err(failure) => {
                    match failure.stage {
                        OpenStage::EngineBuild => {
                            self.session.record(
                                "engine_build",
                                &format!(
                                    "result=failed error_kind={} elapsed_ms={}",
                                    failure.kind,
                                    reply.elapsed.as_millis()
                                ),
                            );
                            self.session.record("error_state", "stage=engine code=build_failed");
                        }
                        OpenStage::DocumentOpen => {
                            self.session.record(
                                "engine_open",
                                &format!(
                                    "result=failed error_kind={} elapsed_ms={}",
                                    failure.kind,
                                    reply.elapsed.as_millis()
                                ),
                            );
                            self.session.record("error_state", "stage=document code=open_failed");
                        }
                    }
                    self.session.record(
                        "tab_ready",
                        &format!("elapsed_ms={} result=error", reply.elapsed.as_millis()),
                    );
                    self.replace_with_error(reply.id, "无法打开文档".to_owned(), failure.message);
                }
            }
        }
    }

    fn tab_labels(&self) -> Vec<(u64, String)> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for tab in &self.tabs {
            *counts.entry(tab.display_name.as_str()).or_default() += 1;
        }
        self.tabs
            .iter()
            .map(|tab| {
                let mut title = tab.display_name.clone();
                if counts.get(tab.display_name.as_str()).copied().unwrap_or(0) > 1
                    && let Some(parent) = tab.path.parent().and_then(Path::file_name)
                {
                    title.push_str(" · ");
                    title.push_str(&parent.to_string_lossy());
                }
                (tab.id, title)
            })
            .collect()
    }

    fn has_loading_tab(&self) -> bool {
        self.tabs.iter().any(|tab| matches!(tab.state, TabState::Loading))
    }

    fn active_reader(&self) -> Option<&ReaderApp> {
        let active = self.active?;
        self.tabs.iter().find(|tab| tab.id == active).and_then(|tab| {
            if let TabState::Document(reader) = &tab.state {
                Some(reader)
            } else {
                None
            }
        })
    }

    fn active_reader_mut(&mut self) -> Option<&mut ReaderApp> {
        let active = self.active?;
        self.tabs.iter_mut().find(|tab| tab.id == active).and_then(|tab| {
            if let TabState::Document(reader) = &mut tab.state {
                Some(reader)
            } else {
                None
            }
        })
    }

    fn close_tab(&mut self, id: u64) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.tabs.remove(index);
        if self.active == Some(id) {
            self.active = self
                .tabs
                .get(index)
                .or_else(|| index.checked_sub(1).and_then(|previous| self.tabs.get(previous)))
                .map(|tab| tab.id);
        }
        self.session.record("tab_closed", "");
    }

    fn activate_tab(&mut self, id: u64) {
        if self.active != Some(id) && self.tabs.iter().any(|tab| tab.id == id) {
            self.active = Some(id);
            self.session.record("tab_activated", "trigger=select");
        }
    }

    fn export_log(&mut self) {
        self.session.record("log_export_requested", "trigger=button");
        self.export = match self.session.export() {
            Ok(path) => ExportState::Exported(path),
            Err(error) => ExportState::Failed(format!("日志导出失败：{error}")),
        };
    }

    fn ui_top_bar(&mut self, ui: &mut Ui<'_>, intent: &mut UiIntent) {
        let tabs = self.tab_labels();
        let mut selected = self.active.unwrap_or(0);
        let mut closed = None;
        let theme = ui.theme();
        let can_open = self.opener.is_some();
        ui.column().w_fill().children(|ui| {
            ui.row()
                .w_fill()
                .h(HEADER_HEIGHT - HEADER_RULE_HEIGHT)
                .px(16)
                .gap(12)
                .items_center()
                .bg_surface()
                .children(|ui| {
                    ui.image(&appearance::brand_mark()).size(18, 18).alt("fuly-reader 折页 F 标志");
                    ui.text("FULY-READER").text_sm().text_color(theme.foreground);
                    if tabs.is_empty() {
                        ui.text("没有打开的文档").text_sm().text_color(theme.muted_foreground);
                    } else {
                        ui.tabs(&mut selected, &tabs).quiet().closable(&mut closed);
                    }
                    if ui
                        .button("打开文档 (Ctrl+O)")
                        .icon(IconName::Plus)
                        .ghost()
                        .icon_only()
                        .tooltip("打开文档 (Ctrl+O)")
                        .disabled(!can_open)
                        .clicked()
                    {
                        intent.open = true;
                    }
                    ui.spacer();
                });
            ui.row().w_fill().h(HEADER_RULE_HEIGHT).bg(theme.border);
        });
        if let Some(closed) = closed {
            self.close_tab(closed);
        }
        if self.tabs.iter().any(|tab| tab.id == selected) {
            self.activate_tab(selected);
        } else if self.active.is_none() {
            self.active = self.tabs.first().map(|tab| tab.id);
        }
    }

    fn ui_sidebar(&mut self, ui: &mut Ui<'_>, intent: &mut UiIntent) {
        let theme = ui.theme();
        let nav_track = if theme.is_dark() {
            Color::hex(0x1c1c1c)
        } else {
            Color::hex(0xfafafa)
        };
        let muted = theme.muted_foreground;
        let success = theme.success;
        let danger = theme.danger;
        let ready = self.active_reader().and_then(ReaderApp::status);
        let has_ready = ready.is_some();
        let expanded = self.sidebar_expanded;
        let mut export_status = None;
        if let ExportState::Exported(path) = &self.export {
            export_status = Some(format!("日志已导出：{}", path.display()));
        } else if let ExportState::Failed(message) = &self.export {
            export_status = Some(message.clone());
        }

        if !expanded {
            ui.column()
                .w(SIDEBAR_COLLAPSED_WIDTH)
                .h_fill()
                .py(14)
                .gap(16)
                .items_center()
                .bg(nav_track)
                .children(|ui| {
                    ui.image(&appearance::brand_mark()).size(26, 26).alt("fuly-reader 折页 F 标志");
                    if ui
                        .button("打开文档")
                        .icon(IconName::FileOpen)
                        .ghost()
                        .icon_only()
                        .tooltip("打开文档 (Ctrl+O)")
                        .disabled(self.opener.is_none())
                        .clicked()
                    {
                        intent.open = true;
                    }
                    if let Some(status) = &ready {
                        ui.text(format!("{} / {}", status.page, status.page_count))
                            .text_sm()
                            .text_color(muted);
                    }
                    ui.spacer();
                });
            return;
        }

        ui.column().w(SIDEBAR_WIDTH).h_fill().p(16).gap(8).bg(nav_track).children(|ui| {
            // 控件区随窗口高度收缩并独立滚动，导出与说明常驻底部，矮窗口下也不被截断。
            ui.scroll().w_fill().h_fill().scrollbar(Scrollbar::Scroll).children(|ui| {
                ui.column().w_fill().gap(8).children(|ui| {
                    ui.heading("阅读");
                    ui.text("本地阅读工作区").text_sm().text_color(muted);
                    if ui
                        .button("打开文档")
                        .icon(IconName::FileOpen)
                        .primary()
                        .w_fill()
                        .disabled(self.opener.is_none())
                        .clicked()
                    {
                        intent.open = true;
                    }
                    ui.text("Ctrl+O 打开文档").text_sm().muted();
                    ui.separator();

                    ui.text("页面").text_sm().text_color(muted);
                    ui.row().w_fill().gap(6).children(|ui| {
                        if ui
                            .button("上一页")
                            .icon(IconName::ChevronLeft)
                            .outline()
                            .w_fill()
                            .disabled(!has_ready || ready.as_ref().is_some_and(|s| s.page <= 1))
                            .clicked()
                        {
                            intent.action = Some(ReaderAction::Previous);
                        }
                        if ui
                            .button("下一页")
                            .icon_end(IconName::ChevronRight)
                            .outline()
                            .w_fill()
                            .disabled(
                                !has_ready
                                    || ready.as_ref().is_some_and(|s| s.page >= s.page_count),
                            )
                            .clicked()
                        {
                            intent.action = Some(ReaderAction::Next);
                        }
                    });
                    ui.row().w_fill().gap(6).children(|ui| {
                        if ui
                            .button("首页")
                            .ghost()
                            .w_fill()
                            .disabled(!has_ready || ready.as_ref().is_some_and(|s| s.page <= 1))
                            .clicked()
                        {
                            intent.action = Some(ReaderAction::First);
                        }
                        if ui
                            .button("末页")
                            .ghost()
                            .w_fill()
                            .disabled(
                                !has_ready
                                    || ready.as_ref().is_some_and(|s| s.page >= s.page_count),
                            )
                            .clicked()
                        {
                            intent.action = Some(ReaderAction::Last);
                        }
                    });
                    ui.column()
                        .w_fill()
                        .p(10)
                        .gap(2)
                        .rounded_md()
                        .bordered()
                        .bg_surface()
                        .children(|ui| {
                            if let Some(status) = &ready {
                                ui.heading(format!("{} / {} 页", status.page, status.page_count));
                                let state = if status.rendering {
                                    "正在准备页面"
                                } else {
                                    "本页准备就绪"
                                };
                                ui.text(state).text_sm().text_color(muted);
                            } else {
                                ui.text("尚未打开文档").text_sm().text_color(muted);
                            }
                        });

                    ui.separator();
                    ui.text("缩放").text_sm().text_color(muted);
                    ui.row().w_fill().gap(6).children(|ui| {
                        if ui
                            .button("缩小")
                            .icon(IconName::ZoomOut)
                            .outline()
                            .w_fill()
                            .disabled(
                                !has_ready || ready.as_ref().is_some_and(|s| s.zoom_percent <= 25),
                            )
                            .clicked()
                        {
                            intent.action = Some(ReaderAction::ZoomOut);
                        }
                        if ui
                            .button("放大")
                            .icon(IconName::ZoomIn)
                            .outline()
                            .w_fill()
                            .disabled(
                                !has_ready || ready.as_ref().is_some_and(|s| s.zoom_percent >= 400),
                            )
                            .clicked()
                        {
                            intent.action = Some(ReaderAction::ZoomIn);
                        }
                    });
                    if let Some(status) = &ready {
                        ui.text(format!("缩放 {}%", status.zoom_percent))
                            .text_sm()
                            .text_color(muted);
                        if let Some(error) = &status.render_error {
                            ui.text(format!("渲染失败：{error}")).text_sm().text_color(danger);
                        }
                    }
                });
            });
            ui.separator();
            if ui
                .button("导出诊断日志")
                .icon(IconName::DownloadLine)
                .outline()
                .w_fill()
                .clicked()
            {
                intent.export = true;
            }
            if let Some(status) = export_status {
                let color = if matches!(self.export, ExportState::Failed(_)) {
                    danger
                } else {
                    success
                };
                ui.text(status).text_sm().text_color(color);
            }
            ui.text("本地读取 · 不修改原文件").text_sm().text_color(muted);
        });
    }

    /// 分割线本身与把手共用一个窄列；折叠状态只改变把手图标和提示。
    fn ui_sidebar_divider(&mut self, ui: &mut Ui<'_>) {
        let border = ui.theme().border;
        let expanded = self.sidebar_expanded;
        let mut toggle = false;
        ui.stack()
            .w(SIDEBAR_HANDLE_WIDTH)
            .h_fill()
            .items_center()
            .justify_center()
            .children(|ui| {
                ui.column().w(1).h_fill().bg(border);
                let (label, icon) = if expanded {
                    ("收起侧栏", IconName::ChevronLeft)
                } else {
                    ("展开侧栏", IconName::ChevronRight)
                };
                if ui.button(label).icon(icon).ghost().icon_only().tiny().tooltip(label).clicked() {
                    toggle = true;
                }
            });
        if toggle {
            self.sidebar_expanded = !self.sidebar_expanded;
        }
    }

    fn ui_center(&mut self, ui: &mut Ui<'_>, intent: &mut UiIntent) {
        let Some(index) =
            self.active.and_then(|active| self.tabs.iter().position(|tab| tab.id == active))
        else {
            self.ui_empty(ui);
            return;
        };
        let active = self.tabs[index].id;
        if self.shown_tab != Some(active) {
            self.shown_tab = Some(active);
            if let TabState::Document(reader) = &mut self.tabs[index].state {
                reader.preserve_scroll_on_show();
            }
        }

        match &mut self.tabs[index].state {
            TabState::Loading => {
                let name = self.tabs[index].display_name.clone();
                let theme = ui.theme();
                ui_status_page(ui, |ui| {
                    ui.icon(IconName::FileText).size(34).text_color(theme.muted_foreground);
                    ui.heading("正在打开文档…").text_align(Align::Center);
                    ui.text(name)
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .text_align(Align::Center);
                    ui.spinner().size(20);
                });
            }
            TabState::Document(reader) => match &mut reader.state {
                ReaderState::Ready(_) => {
                    ui.column().w_fill().h_fill().p(16).gap(8).children(|ui| {
                        reader.ui_document(ui);
                    });
                }
                ReaderState::Error { title, message } => {
                    let title = title.clone();
                    let message = message.clone();
                    let source_label = reader.source_label.clone();
                    let theme = ui.theme();
                    ui_status_page(ui, |ui| {
                        ui.icon(IconName::Warning).size(34).text_color(theme.danger);
                        ui.heading(title).text_align(Align::Center);
                        ui.text(format!("来源：{source_label}"))
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .text_align(Align::Center);
                        ui.text(message).text_align(Align::Center);
                        if ui.button("打开其他文档").primary().clicked() {
                            intent.open = true;
                        }
                        ui.text("当前标签不会影响其他文档；也可以从顶部标签栏关闭它。")
                            .text_sm()
                            .muted()
                            .text_align(Align::Center);
                    });
                }
            },
        }
    }

    fn ui_empty(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        ui_status_page(ui, |ui| {
            ui.icon(IconName::FileText).size(42).text_color(theme.muted_foreground);
            ui.title("开始阅读").text_align(Align::Center);
            ui.text("从左侧栏打开文档。每个文档都有独立标签，可同时保留并快速切换。")
                .text_sm()
                .text_color(theme.muted_foreground)
                .text_align(Align::Center);
            ui.text("Ctrl+O 打开文档 · Ctrl+W 关闭当前标签")
                .text_sm()
                .muted()
                .text_align(Align::Center);
        });
    }
}

/// 空、加载、失败三类状态页共用的布局：在文档区正中，内容块限宽、间距 10px。
fn ui_status_page(ui: &mut Ui<'_>, content: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .h_fill()
        .p(16)
        .items_center()
        .justify_center()
        .children(|ui| {
            ui.column()
                .w_fill()
                .max_w(STATUS_PAGE_MAX_WIDTH)
                .items_center()
                .gap(10)
                .children(content);
        });
}

impl App for ReaderWorkspace {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.poll_open_results();

        let mut intent = UiIntent::default();
        if self.opener.is_some() && ui.shortcut_pressed(Shortcut::command('o')) {
            intent.open = true;
        }
        if ui.shortcut_pressed(Shortcut::command('w'))
            && let Some(active) = self.active
        {
            self.close_tab(active);
        }

        self.ui_top_bar(ui, &mut intent);
        ui.row().w_fill().h_fill().gap(0).children(|ui| {
            self.ui_sidebar(ui, &mut intent);
            self.ui_sidebar_divider(ui);
            self.ui_center(ui, &mut intent);
        });

        if let Some(action) = intent.action
            && let Some(reader) = self.active_reader_mut()
        {
            reader.perform(action);
        }
        if intent.export {
            self.export_log();
        }
        if intent.open {
            ui.show_file_dialog(
                "open-document",
                FileDialog::open_files().title("打开文档").filter("PDF 文档", &["pdf"]),
            );
        }
        if let Some(paths) = ui.file_dialog_result("open-document").map(|paths| paths.to_vec()) {
            for path in paths {
                self.open_path(path);
            }
        }

        if self.has_loading_tab() {
            ui.request_repaint_after(OPEN_POLL_INTERVAL);
        }
    }
}

fn prepare_document(id: u64, path: &Path, opener: OpenDocument) -> OpenReply {
    let started = Instant::now();
    let mut engine = match opener(path) {
        Ok(engine) => engine,
        Err(message) => {
            return OpenReply {
                id,
                path: path.to_path_buf(),
                elapsed: started.elapsed(),
                result: Err(OpenFailure {
                    stage: OpenStage::EngineBuild,
                    kind: "engine_build",
                    message,
                }),
            };
        }
    };
    let kind = engine.kind();
    let open_started = Instant::now();
    let mut progress = |_| {};
    let result = engine.open(
        &DocSource::File(path.to_path_buf()),
        &OpenOpts::default(),
        &mut progress,
    );
    let open_elapsed = open_started.elapsed();
    let result = match result {
        Ok(info) => Ok(PreparedDocument {
            engine,
            info,
            kind,
            open_elapsed,
        }),
        Err(error) => Err(OpenFailure {
            stage: OpenStage::DocumentOpen,
            kind: doc_error_kind(&error),
            message: error.to_string(),
        }),
    };
    OpenReply {
        id,
        path: path.to_path_buf(),
        elapsed: started.elapsed(),
        result,
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// 启动 FUI 多标签阅读工作区。
///
/// # Errors
///
/// 窗口创建、平台事件循环或绘制初始化失败时返回 [`fui::Error`]。
pub fn run(app: ReaderWorkspace) -> Result<(), fui::Error> {
    fui::run(
        appearance::window_options("fuly-reader", 1240.0, 820.0),
        app,
    )
}

#[cfg(test)]
mod tests;
