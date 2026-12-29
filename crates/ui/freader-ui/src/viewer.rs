//! 最小 PDF 阅读界面：工具栏、翻页、缩放和异步 tile 页面视图。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use freader_core::engine::{
    DocEngine, DocError, DocInfo, DocSource, EngineKind, OpenOpts, PageId, PageSize, TileRequest,
    ZoomLevel,
};
use freader_core::pipeline::{
    PipelineConfig, RenderPipeline, RenderPriority, RequestState, SharedTileRenderStatus,
};
use fui::{App, Bitmap, Key, Options, Scrollbar, Ui};

use crate::session_log::SessionLog;

#[cfg(test)]
mod bench;
#[cfg(test)]
mod tests;
mod tiles;

use tiles::{
    SharedEngineWorkerFactory, plan_tiles, tile_columns, tile_in_view, to_fui_bitmap_shared,
};

const ZOOM_STEP: u16 = 25;
const MIN_ZOOM: u16 = 25;
const MAX_ZOOM: u16 = 400;
const RENDER_POLL_INTERVAL: Duration = Duration::from_millis(16);

/// freader 的单文档阅读窗口。
///
/// 在引擎可用时显示文档页面；打开或渲染失败时在窗口内显示错误信息和来源路径，
/// 而不是退出进程。窗口不修改源文件，所有操作均为只读。
///
/// 多标签工作区使用 [`ReaderWorkspace`](crate::ReaderWorkspace)；
/// 此结构仍保留给嵌入式调用和单文档测试。
pub struct ReaderApp {
    pub(crate) source_label: Arc<str>,
    pub(crate) state: ReaderState,
    session: SessionLog,
    export_state: LogExportState,
}

pub(crate) enum ReaderState {
    Ready(Box<Viewer>),
    Error { title: String, message: String },
}

enum LogExportState {
    Idle,
    Exported(PathBuf),
    Failed(String),
}

/// 已打开的文档视图状态。
pub(crate) struct Viewer {
    engine: Arc<dyn DocEngine>,
    pipeline: RenderPipeline,
    session: SessionLog,
    info: DocInfo,
    page_index: usize,
    zoom: ZoomLevel,
    page_pixels: PageSize,
    tiles: Vec<TileView>,
    pending: usize,
    epoch: u64,
    awaiting_layout: bool,
    reset_scroll: bool,
    error: Option<String>,
}

struct TileView {
    request: TileRequest,
    bitmap: Option<Bitmap>,
    needed: bool,
    inflight: bool,
}

impl ReaderApp {
    /// 使用已构建的引擎打开本地文档。
    ///
    /// 打开或创建渲染管线失败不会 panic；窗口会显示来源路径和错误文本。
    /// 传入的引擎须为 `PDFium` 引擎或遵循同一契约、页尺寸在请求缩放范围内有效的引擎。
    pub fn load(engine: Box<dyn DocEngine>, source: &Path) -> Self {
        Self::load_with_log(engine, source, SessionLog::disabled())
    }

    /// 使用已构建的引擎打开本地文档，并把打开、渲染与交互事件写入会话日志。
    ///
    /// 除日志由调用方提供外，行为与 [`ReaderApp::load`] 一致。主程序应在创建阅读窗口前
    /// 传入 [`SessionLog::start_default`] 得到的句柄，以记录完整会话。
    pub fn load_with_log(
        mut engine: Box<dyn DocEngine>,
        source: &Path,
        session: SessionLog,
    ) -> Self {
        let source_label = source.display().to_string();
        let doc_source = DocSource::File(source.to_path_buf());
        let kind = engine.kind();
        let mut progress = |_| {};
        match engine.open(&doc_source, &OpenOpts::default(), &mut progress) {
            Ok(info) => {
                session.record(
                    "engine_open",
                    &format!(
                        "result=ok kind={} pages={} size_bytes={}",
                        kind.as_str(),
                        info.page_count,
                        info.size_bytes
                    ),
                );
                Self::from_prepared_with_log(engine, info, source, session)
            }
            Err(error) => {
                session.record(
                    "engine_open",
                    &format!(
                        "result=failed kind={} error_kind={}",
                        kind.as_str(),
                        doc_error_kind(&error)
                    ),
                );
                Self::error_with_log(source_label, error.to_string(), session)
            }
        }
    }

    /// 用后台线程已经打开并校验完成的引擎创建单文档视图。
    ///
    /// 打开动作留在后台线程可避免文件 I/O 和解析占用 UI 线程；管线本身仍需在
    /// UI 线程创建，以便其渲染结果与实际控件在同一生命周期内。
    pub(crate) fn from_prepared_with_log(
        engine: Box<dyn DocEngine>,
        info: DocInfo,
        source: &Path,
        session: SessionLog,
    ) -> Self {
        let source_label = source.display().to_string();
        let engine: Arc<dyn DocEngine> = Arc::from(engine);
        let factory = SharedEngineWorkerFactory::new(Arc::clone(&engine));
        let pipeline = match RenderPipeline::new(pipeline_config(engine.kind()), Arc::new(factory))
        {
            Ok(pipeline) => {
                session.record(
                    "render_pipeline",
                    &format!("result=ok workers={}", pipeline.worker_count()),
                );
                pipeline
            }
            Err(error) => {
                session.record("render_pipeline", "result=failed");
                return Self::error_with_log(
                    source_label,
                    format!("无法启动渲染管线：{error}"),
                    session,
                );
            }
        };
        let Some(initial_zoom) = ZoomLevel::from_percent(ZoomLevel::DEFAULT_PERCENT) else {
            session.record("render_error", "stage=document code=invalid_default_zoom");
            return Self::error_with_log(source_label, "默认缩放值超出支持范围。", session);
        };
        let mut viewer = Viewer {
            engine,
            pipeline,
            session: session.clone(),
            info,
            page_index: 0,
            zoom: initial_zoom,
            page_pixels: PageSize::ZERO,
            tiles: Vec::new(),
            pending: 0,
            epoch: 0,
            awaiting_layout: false,
            reset_scroll: false,
            error: None,
        };
        if viewer.info.page_count == 0 {
            viewer.record_error("document_empty_pages", "文档没有可显示的页面。");
        } else {
            viewer.refresh("initial");
        }
        Self {
            source_label: Arc::from(source_label),
            state: ReaderState::Ready(Box::new(viewer)),
            session,
            export_state: LogExportState::Idle,
        }
    }

    /// 创建只显示错误状态的阅读窗口。
    ///
    /// 用于动态库缺失、命令行路径缺失等发生在引擎构建前的错误。
    pub fn error(source_label: impl Into<String>, message: impl Into<String>) -> Self {
        Self::error_with_log(source_label, message, SessionLog::disabled())
    }

    /// 创建带会话日志的错误窗口；界面仍可直接一键导出日志。
    pub fn error_with_log(
        source_label: impl Into<String>,
        message: impl Into<String>,
        session: SessionLog,
    ) -> Self {
        Self {
            source_label: Arc::from(source_label.into()),
            state: ReaderState::Error {
                title: "无法打开文档".to_owned(),
                message: message.into(),
            },
            session,
            export_state: LogExportState::Idle,
        }
    }

    /// 工作区渲染当前标签的文档内容；旧单文档窗口仍可使用 [`App::ui`]。
    pub(crate) fn ui_document(&mut self, ui: &mut Ui<'_>) {
        if let ReaderState::Ready(viewer) = &mut self.state {
            viewer.poll_results();
            ui_viewer_document(ui, viewer, &self.source_label);
        }
    }

    /// 左侧导航栏展示的只读状态快照。
    pub(crate) fn status(&self) -> Option<DocumentStatus> {
        let ReaderState::Ready(viewer) = &self.state else {
            return None;
        };
        Some(DocumentStatus {
            page: viewer.page_index + 1,
            page_count: viewer.info.page_count,
            zoom_percent: viewer.zoom.percent(),
            rendering: viewer.pending > 0
                || viewer.awaiting_layout
                || viewer.tiles.iter().any(|tile| tile.needed && tile.bitmap.is_none()),
            render_error: viewer.error.clone(),
        })
    }

    /// 执行左侧导航栏的文档操作。`false` 表示当前标签没有可用文档。
    pub(crate) fn perform(&mut self, action: ReaderAction) -> bool {
        let ReaderState::Ready(viewer) = &mut self.state else {
            return false;
        };
        match action {
            ReaderAction::Previous => viewer.previous_page(),
            ReaderAction::Next => viewer.next_page(),
            ReaderAction::First => viewer.first_page(),
            ReaderAction::Last => viewer.last_page(),
            ReaderAction::ZoomIn => viewer.zoom_in(),
            ReaderAction::ZoomOut => viewer.zoom_out(),
        }
        true
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ReaderAction {
    Previous,
    Next,
    First,
    Last,
    ZoomIn,
    ZoomOut,
}

#[derive(Debug, Clone)]
pub(crate) struct DocumentStatus {
    pub(crate) page: usize,
    pub(crate) page_count: usize,
    pub(crate) zoom_percent: u16,
    pub(crate) rendering: bool,
    pub(crate) render_error: Option<String>,
}

pub(crate) fn doc_error_kind(error: &DocError) -> &'static str {
    match error {
        DocError::Io(_) => "io",
        DocError::Format(_) => "format",
        DocError::Unsupported(_) => "unsupported",
        DocError::Encoding(_) => "encoding",
        DocError::NotFound(_) => "not_found",
    }
}

/// 阅读窗口的管线配置。
///
/// M0 的 `PDFium` 后端由 `thread_safe` 绑定在每次调用上持全局锁，多 worker 不会并行渲染，
/// 反而会各自保留 `PDFium` 的临时页。真实 PDF 基准中单 worker 与 16 worker 的翻页/滚动耗时相当，
/// 但单 worker 的进程私有内存峰值明显更低，因此 PDF 只保留一个渲染 worker。
fn pipeline_config(kind: EngineKind) -> PipelineConfig {
    if kind == EngineKind::Pdf {
        return PipelineConfig {
            workers: Some(1),
            ..PipelineConfig::default()
        };
    }
    PipelineConfig::default()
}

impl App for ReaderApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let Self {
            source_label,
            state,
            session,
            export_state,
        } = self;
        let source_label = Arc::clone(source_label);
        match state {
            ReaderState::Ready(viewer) => ui_viewer(ui, viewer, &source_label, export_state),
            ReaderState::Error { title, message } => {
                ui_error(ui, &source_label, title, message, session, export_state);
            }
        }
    }
}

impl Viewer {
    fn refresh(&mut self, trigger: &'static str) {
        self.page_pixels = PageSize::ZERO;
        self.tiles.clear();
        self.pending = 0;
        self.awaiting_layout = false;
        self.reset_scroll = false;
        self.error = None;
        let Some(epoch) = self.epoch.checked_add(1) else {
            self.record_error("epoch_exhausted", "页面视图代数已耗尽，无法继续渲染。");
            return;
        };
        self.epoch = epoch;
        self.pipeline.set_epoch(epoch);
        let zoom = self.zoom;
        let size = self.engine.page_size(PageId(self.page_index), zoom);
        self.page_pixels = size;
        if size.width == 0 || size.height == 0 {
            self.record_error("invalid_page_size", "页面尺寸无效，无法渲染。");
            return;
        }

        self.tiles = plan_tiles(size)
            .into_iter()
            .map(|rect| TileView {
                request: TileRequest {
                    page: PageId(self.page_index),
                    zoom,
                    rect,
                    epoch,
                },
                bitmap: None,
                needed: false,
                inflight: false,
            })
            .collect();
        self.awaiting_layout = !self.tiles.is_empty();
        self.reset_scroll = self.awaiting_layout;
        self.session.record(
            "page_refresh",
            &format!(
                "trigger={trigger} page={} pages={} zoom_percent={} width={} height={} tiles={} epoch={}",
                self.page_index + 1,
                self.info.page_count,
                self.zoom.percent(),
                size.width,
                size.height,
                self.tiles.len(),
                self.epoch
            ),
        );
    }

    fn poll_results(&mut self) {
        while let Some(result) = self.pipeline.poll_shared() {
            let request = result.request;
            if request.epoch != self.epoch {
                continue;
            }
            let Some(index) = self.tiles.iter().position(|tile| tile.request == request) else {
                continue;
            };
            if !self.tiles[index].inflight {
                continue;
            }
            self.tiles[index].inflight = false;
            let needed = self.tiles[index].needed;
            self.pending = self.pending.saturating_sub(1);
            match result.status {
                SharedTileRenderStatus::Ready(bitmap) => {
                    if bitmap.width() != request.rect.w || bitmap.height() != request.rect.h {
                        self.record_error(
                            "bitmap_dimension_mismatch",
                            "引擎返回的页面位图尺寸或布局不符合契约。",
                        );
                    } else if needed {
                        if let Some(bitmap) = to_fui_bitmap_shared(bitmap) {
                            self.tiles[index].bitmap = Some(bitmap);
                        } else {
                            self.record_error(
                                "bitmap_dimension_mismatch",
                                "引擎返回的页面位图尺寸或布局不符合契约。",
                            );
                        }
                    }
                }
                SharedTileRenderStatus::Empty => {
                    self.record_error("bitmap_missing", "引擎未返回页面位图。");
                }
                SharedTileRenderStatus::Failed(message) => {
                    self.record_error("engine_render_failed", message);
                }
            }
        }
    }

    /// 只请求当前视口及预取边距内的 tile；离开视口的 UI 位图立即释放。
    ///
    /// 返回是否改变了需要重绘的状态（例如从缓存立即取到了新可见 tile）。
    fn schedule_visible(
        &mut self,
        horizontal: fui::ScrollMetrics,
        vertical: fui::ScrollMetrics,
    ) -> bool {
        let mut changed = false;
        let mut request_error: Option<(&'static str, &'static str)> = None;
        for index in 0..self.tiles.len() {
            let request = self.tiles[index].request;
            let needed = tile_in_view(
                request.rect,
                horizontal.offset,
                vertical.offset,
                horizontal.viewport,
                vertical.viewport,
            );
            if self.tiles[index].needed != needed {
                self.tiles[index].needed = needed;
                changed = true;
            }
            if !needed {
                if self.tiles[index].bitmap.take().is_some() {
                    changed = true;
                }
                continue;
            }
            if self.tiles[index].bitmap.is_some() || self.tiles[index].inflight {
                continue;
            }
            match self.pipeline.request(request, RenderPriority::Visible) {
                RequestState::Queued | RequestState::AlreadyInFlight => {
                    self.tiles[index].inflight = true;
                    self.pending += 1;
                }
                RequestState::Cached => {
                    let bitmap = self.pipeline.cached_tile_shared(&request);
                    match bitmap.and_then(to_fui_bitmap_shared) {
                        Some(bitmap) if bitmap.size() == (request.rect.w, request.rect.h) => {
                            self.tiles[index].bitmap = Some(bitmap);
                            changed = true;
                        }
                        _ => {
                            request_error.get_or_insert((
                                "invalid_cached_bitmap",
                                "缓存中的页面位图无效，无法显示。",
                            ));
                        }
                    }
                }
                RequestState::Rejected => {
                    request_error.get_or_insert(("request_rejected", "页面渲染请求无效。"));
                    break;
                }
                RequestState::Stale => {
                    request_error.get_or_insert(("request_stale", "页面渲染请求已过期。"));
                    break;
                }
                RequestState::Unavailable => {
                    request_error.get_or_insert(("pipeline_unavailable", "渲染管线当前不可用。"));
                    break;
                }
            }
        }
        if let Some((code, message)) = request_error {
            self.record_error(code, message);
        }
        changed
    }

    fn record_error(&mut self, code: &'static str, message: impl Into<String>) {
        if self.error.is_none() {
            self.session.record("render_error", &format!("stage=view code={code}"));
            self.error = Some(message.into());
        }
    }

    fn previous_page(&mut self) {
        if self.page_index > 0 {
            self.page_index -= 1;
            self.refresh("previous_page");
        }
    }

    fn next_page(&mut self) {
        if self.page_index + 1 < self.info.page_count {
            self.page_index += 1;
            self.refresh("next_page");
        }
    }

    fn first_page(&mut self) {
        if self.page_index != 0 {
            self.page_index = 0;
            self.refresh("first_page");
        }
    }

    fn last_page(&mut self) {
        let last = self.info.page_count.saturating_sub(1);
        if self.page_index != last {
            self.page_index = last;
            self.refresh("last_page");
        }
    }

    fn zoom_in(&mut self) {
        let next = (self.zoom.percent() + ZOOM_STEP).min(MAX_ZOOM);
        if next != self.zoom.percent() {
            self.set_zoom(next, "zoom_in");
        }
    }

    fn zoom_out(&mut self) {
        let next = self.zoom.percent().saturating_sub(ZOOM_STEP).max(MIN_ZOOM);
        if next != self.zoom.percent() {
            self.set_zoom(next, "zoom_out");
        }
    }

    fn set_zoom(&mut self, percent: u16, trigger: &'static str) {
        if let Some(zoom) = ZoomLevel::from_percent(percent) {
            self.session.record(
                "zoom_change",
                &format!("zoom_percent={percent} trigger={trigger}"),
            );
            self.zoom = zoom;
            self.refresh("zoom_change");
        }
    }

    fn handle_keys(&mut self, ui: &mut Ui<'_>) {
        let next_page = ui.key_pressed(Key::Right) || ui.key_pressed(Key::PageDown);
        let previous_page = ui.key_pressed(Key::Left) || ui.key_pressed(Key::PageUp);
        let first_page = ui.key_pressed(Key::Home);
        let last_page = ui.key_pressed(Key::End);
        if next_page {
            self.next_page();
        }
        if previous_page {
            self.previous_page();
        }
        if first_page {
            self.first_page();
        }
        if last_page {
            self.last_page();
        }
    }
}

fn export_log(session: &SessionLog, export_state: &mut LogExportState) {
    session.record("log_export_requested", "trigger=button");
    *export_state = match session.export() {
        Ok(path) => LogExportState::Exported(path),
        Err(error) => LogExportState::Failed(format!("日志导出失败：{error}")),
    };
}

fn ui_log_export_status(ui: &mut Ui<'_>, export_state: &LogExportState) {
    match export_state {
        LogExportState::Idle => {}
        LogExportState::Exported(path) => {
            ui.text(format_args!("日志已导出：{}", path.display()));
        }
        LogExportState::Failed(message) => {
            ui.text(message);
        }
    }
}

fn ui_error(
    ui: &mut Ui<'_>,
    source_label: &str,
    title: &str,
    message: &str,
    session: &SessionLog,
    export_state: &mut LogExportState,
) {
    ui.column().w_fill().h_fill().p(24).gap(12).children(|ui| {
        ui.heading(title);
        ui.text(format_args!("来源：{source_label}"));
        ui.text(message);
        if ui.button("导出日志").clicked() {
            export_log(session, export_state);
        }
        ui_log_export_status(ui, export_state);
        ui.text("用法：freader <PDF 文件路径>");
    });
}

fn ui_viewer(
    ui: &mut Ui<'_>,
    viewer: &mut Viewer,
    source_label: &str,
    export_state: &mut LogExportState,
) {
    viewer.poll_results();
    viewer.handle_keys(ui);

    ui.column().w_fill().h_fill().p(16).gap(10).children(|ui| {
        ui.row().w_fill().gap(8).children(|ui| {
            if ui.button("上一页").disabled(viewer.page_index == 0).clicked() {
                viewer.previous_page();
            }
            if ui
                .button("下一页")
                .disabled(viewer.page_index + 1 >= viewer.info.page_count)
                .clicked()
            {
                viewer.next_page();
            }
            ui.text(format_args!(
                "{} / {} 页",
                viewer.page_index + 1,
                viewer.info.page_count
            ));
            if ui.button("缩小").disabled(viewer.zoom.percent() <= MIN_ZOOM).clicked() {
                viewer.zoom_out();
            }
            if ui.button("放大").disabled(viewer.zoom.percent() >= MAX_ZOOM).clicked() {
                viewer.zoom_in();
            }
            ui.text(format_args!("缩放 {}%", viewer.zoom.percent()));
            if ui.button("导出日志").clicked() {
                export_log(&viewer.session, export_state);
            }
        });
        ui_log_export_status(ui, export_state);
        ui_viewer_document(ui, viewer, source_label);
    });
}

/// 只绘制当前文档的元信息、状态和页面视口，不包含旧版工具栏。
///
/// 工作区把导航操作放在左侧栏，因此直接复用这一部分，避免复制页面渲染路径。
pub(crate) fn ui_viewer_document(ui: &mut Ui<'_>, viewer: &mut Viewer, source_label: &str) {
    let mut redraw = false;
    ui.column().w_fill().h_fill().gap(8).children(|ui| {
        let title = viewer.info.title.trim();
        if title.is_empty() || title == source_label {
            ui.text(format_args!(
                "{source_label}  ·  {} 字节",
                viewer.info.size_bytes
            ));
        } else {
            ui.text(format_args!(
                "{title}  ·  {source_label}  ·  {} 字节",
                viewer.info.size_bytes
            ));
        }

        if let Some(error) = &viewer.error {
            ui.text(format_args!("渲染失败：{error}"));
        }
        let loading = viewer.error.is_none()
            && (viewer.awaiting_layout
                || viewer.tiles.iter().any(|tile| tile.needed && tile.bitmap.is_none()));
        if loading {
            ui.text("正在准备页面…");
        }

        let reset_scroll = std::mem::take(&mut viewer.reset_scroll);
        let (_, area) = ui
            .scroll()
            .both_axes()
            .w_fill()
            .h_fill()
            .scrollbar(Scrollbar::Scroll)
            .children_with_response(|ui| {
                let columns = tile_columns(viewer.page_pixels);
                if columns == 0 {
                    return;
                }
                for row in viewer.tiles.chunks(columns) {
                    ui.row().gap(0).children(|ui| {
                        for tile in row {
                            let width = tile.request.rect.w;
                            let height = tile.request.rect.h;
                            if let Some(bitmap) = &tile.bitmap {
                                ui.image(bitmap)
                                    .size(width, height)
                                    .alt(format_args!("PDF 第 {} 页", viewer.page_index + 1));
                            } else {
                                ui.canvas(width, height).paint(|painter| {
                                    let color = painter.theme().secondary;
                                    painter.rect(
                                        fui::Rect::new(0.0, 0.0, width as f32, height as f32),
                                        color,
                                    );
                                });
                            }
                        }
                    });
                }
            });
        if reset_scroll {
            ui.set_scroll_offset(&area, 0.0);
            ui.set_scroll_offset_x(&area, 0.0);
            viewer.awaiting_layout = true;
            redraw = true;
        } else if let (Some(horizontal), Some(vertical)) =
            (ui.scroll_metrics_x(&area), ui.scroll_metrics(&area))
        {
            viewer.awaiting_layout = false;
            redraw = viewer.schedule_visible(horizontal, vertical);
        } else {
            viewer.awaiting_layout = true;
            redraw = true;
        }
    });
    if viewer.pending > 0 || redraw {
        ui.request_repaint_after(RENDER_POLL_INTERVAL);
    }
}

/// 启动 FUI 阅读窗口。
///
/// 窗口拥有 1100×820 的初始逻辑尺寸；调用方传入已构建的 [`ReaderApp`]。
///
/// # Errors
///
/// 窗口创建、平台事件循环或绘制初始化失败时返回 [`fui::Error`]。
pub fn run(app: ReaderApp) -> Result<(), fui::Error> {
    fui::run(Options::new("fuly-reader").size(1100, 820), app)
}
