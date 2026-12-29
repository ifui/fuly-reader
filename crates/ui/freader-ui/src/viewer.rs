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
use fui::{App, Bitmap, Key, Scrollbar, Ui};

use crate::{appearance, session_log::SessionLog};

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
const PAGE_PADDING_Y: f32 = 24.0;
const PAGE_GAP_Y: f32 = 24.0;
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
    /// 当前缩放下所有页面的尺寸；纵向连续的布局高度完全由它们计算。
    page_sizes: Vec<PageSize>,
    /// 每页在滚动内容中的纵向起点（含顶部留白和前页间距）。
    page_tops: Vec<f32>,
    /// 仅把接近视口的页加入 `tiles`，不预先为整本文档构造 tile 元数据。
    page_planned: Vec<bool>,
    tiles: Vec<TileView>,
    pending: usize,
    epoch: u64,
    /// 上一帧滚动视口高度；末尾留同样多的空白，使最后一页也能滚到视口顶端。
    viewport_height: f32,
    awaiting_layout: bool,
    /// 下一次布局后需要滚到的页；翻页、缩放和初始显示都只设置这个意图。
    jump_to_page: Option<usize>,
    /// 本标签上次离开时的滚动位置。FUI 的控件 id 在标签间共享，切回时需主动恢复。
    scroll_x: f32,
    scroll_y: f32,
    restore_scroll: bool,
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
            page_sizes: Vec::new(),
            page_tops: Vec::new(),
            page_planned: Vec::new(),
            tiles: Vec::new(),
            pending: 0,
            epoch: 0,
            viewport_height: 0.0,
            awaiting_layout: false,
            jump_to_page: None,
            scroll_x: 0.0,
            scroll_y: 0.0,
            restore_scroll: false,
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

    /// 工作区切回这个标签时，恢复离开前由阅读视口报告的滚动位置。
    pub(crate) fn preserve_scroll_on_show(&mut self) {
        if let ReaderState::Ready(viewer) = &mut self.state {
            viewer.restore_scroll = true;
        }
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
        self.page_sizes.clear();
        self.page_tops.clear();
        self.page_planned.clear();
        self.tiles.clear();
        self.pending = 0;
        self.awaiting_layout = false;
        self.jump_to_page = None;
        self.error = None;
        let Some(epoch) = self.epoch.checked_add(1) else {
            self.record_error("epoch_exhausted", "页面视图代数已耗尽，无法继续渲染。");
            return;
        };
        self.epoch = epoch;
        self.pipeline.set_epoch(epoch);
        let zoom = self.zoom;
        let page_count = self.info.page_count;
        let mut page_sizes = Vec::with_capacity(page_count);
        for page in 0..page_count {
            page_sizes.push(self.engine.page_size(PageId(page), zoom));
        }
        let mut page_tops = Vec::with_capacity(page_count);
        let mut y = PAGE_PADDING_Y;
        for size in &page_sizes {
            page_tops.push(y);
            y += size.height as f32 + PAGE_GAP_Y;
        }
        let size = page_sizes.get(self.page_index).copied().unwrap_or(PageSize::ZERO);
        self.page_sizes = page_sizes;
        self.page_tops = page_tops;
        self.page_planned = vec![false; page_count];
        self.page_pixels = size;
        if size.width == 0 || size.height == 0 {
            self.record_error("invalid_page_size", "页面尺寸无效，无法渲染。");
            return;
        }
        self.plan_page_tiles(self.page_index);
        self.awaiting_layout = !self.tiles.is_empty();
        self.jump_to_page = self.awaiting_layout.then_some(self.page_index);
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

    fn plan_page_tiles(&mut self, page: usize) {
        if page >= self.page_sizes.len() || self.page_planned[page] {
            return;
        }
        self.page_planned[page] = true;
        let size = self.page_sizes[page];
        if size.width == 0 || size.height == 0 {
            return;
        }
        let zoom = self.zoom;
        let epoch = self.epoch;
        let added = plan_tiles(size).into_iter().map(|rect| TileView {
            request: TileRequest {
                page: PageId(page),
                zoom,
                rect,
                epoch,
            },
            bitmap: None,
            needed: false,
            inflight: false,
        });
        self.tiles.extend(added);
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
        let mut changed = vertical.viewport != self.viewport_height;
        self.viewport_height = vertical.viewport;
        if self.page_sizes.is_empty() {
            return changed;
        }
        let mut request_error: Option<(&'static str, &'static str)> = None;
        let prefetch_top = vertical.offset - tiles::TILE_PREFETCH_MARGIN;
        let prefetch_bottom = vertical.offset + vertical.viewport + tiles::TILE_PREFETCH_MARGIN;
        for page in 0..self.page_sizes.len() {
            let size = self.page_sizes[page];
            let height = size.height as f32;
            if height <= 0.0 {
                continue;
            }
            let top = self.page_tops[page];
            if top + height > prefetch_top && top < prefetch_bottom {
                self.plan_page_tiles(page);
            }
        }
        // 当前页取视口里最靠上的页；翻到某页顶端时该页即为当前页。
        // 这样一屏内可有下一页的上半部分，而“下一页”仍从顶边所在页推进。
        let anchor = (0..self.page_sizes.len())
            .find(|&page| {
                let height = self.page_sizes[page].height as f32;
                self.page_tops[page] + height > vertical.offset
            })
            .unwrap_or(self.page_index);
        if anchor != self.page_index {
            self.page_index = anchor;
            self.page_pixels = self.page_sizes[anchor];
            self.session.record(
                "page_anchor",
                &format!(
                    "page={} pages={} zoom_percent={}",
                    self.page_index + 1,
                    self.info.page_count,
                    self.zoom.percent()
                ),
            );
        }
        let content_width = horizontal
            .extent
            .max(horizontal.viewport)
            .max(self.page_sizes.iter().map(|size| size.width as f32).fold(0.0, f32::max));
        for index in 0..self.tiles.len() {
            let request = self.tiles[index].request;
            let page = request.page.0;
            let Some(size) = self.page_sizes.get(page) else {
                continue;
            };
            let page_left = ((content_width - size.width as f32) * 0.5).max(0.0);
            let page_top = self.page_tops.get(page).copied().unwrap_or(0.0);
            let needed = tile_in_view(
                request.rect,
                horizontal.offset - page_left,
                vertical.offset - page_top,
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

    fn navigate_to(&mut self, page: usize, trigger: &'static str) {
        if page >= self.info.page_count || page == self.page_index {
            return;
        }
        self.page_index = page;
        self.page_pixels = self.page_sizes.get(page).copied().unwrap_or(PageSize::ZERO);
        self.plan_page_tiles(page);
        self.jump_to_page = Some(page);
        self.awaiting_layout = true;
        self.session.record(
            "page_navigation",
            &format!(
                "trigger={trigger} page={} pages={} zoom_percent={} mode=continuous",
                page + 1,
                self.info.page_count,
                self.zoom.percent()
            ),
        );
    }

    fn previous_page(&mut self) {
        if self.page_index > 0 {
            self.navigate_to(self.page_index - 1, "previous_page");
        }
    }

    fn next_page(&mut self) {
        if self.page_index + 1 < self.info.page_count {
            self.navigate_to(self.page_index + 1, "next_page");
        }
    }

    fn first_page(&mut self) {
        if self.page_index != 0 {
            self.navigate_to(0, "first_page");
        }
    }

    fn last_page(&mut self) {
        let last = self.info.page_count.saturating_sub(1);
        if self.page_index != last {
            self.navigate_to(last, "last_page");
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
    let jump_to_page = viewer.jump_to_page.take();
    let restore_scroll = viewer.restore_scroll;
    let max_page_width = viewer.page_sizes.iter().map(|size| size.width as f32).fold(1.0, f32::max);
    let viewport_height = viewer.viewport_height;
    let theme = ui.theme();
    let background = theme.background;
    ui.column().w_fill().h_fill().gap(8).children(|ui| {
        let title = viewer.info.title.trim();
        if title.is_empty() || title == source_label {
            ui.text(format_args!(
                "{source_label}  ·  {} 字节",
                viewer.info.size_bytes
            ))
            .text_sm()
            .text_color(theme.muted_foreground);
        } else {
            ui.text(format_args!(
                "{title}  ·  {source_label}  ·  {} 字节",
                viewer.info.size_bytes
            ))
            .text_sm()
            .text_color(theme.muted_foreground);
        }

        if let Some(error) = &viewer.error {
            ui.text(format_args!("渲染失败：{error}")).text_sm().text_color(theme.danger);
        }
        let loading = viewer.error.is_none()
            && (viewer.awaiting_layout
                || viewer.tiles.iter().any(|tile| tile.needed && tile.bitmap.is_none()));
        if loading {
            ui.text("正在准备页面…").text_sm().text_color(theme.muted_foreground);
        }

        let page_sizes = &viewer.page_sizes;
        let tiles = &viewer.tiles;
        let (_, area) = ui
            .scroll()
            .both_axes()
            .w_fill()
            .h_fill()
            .bg(background)
            .scrollbar(Scrollbar::Scroll)
            .children_with_response(|ui| {
                ui.column()
                    .w_fill()
                    .min_w(max_page_width)
                    .py(PAGE_PADDING_Y)
                    .gap(PAGE_GAP_Y)
                    .items_center()
                    .children(|ui| {
                        for (page, size) in page_sizes.iter().enumerate() {
                            let width = size.width as f32;
                            let height = size.height as f32;
                            if width <= 0.0 || height <= 0.0 {
                                continue;
                            }
                            let columns = tile_columns(*size);
                            let page_tiles: Vec<&TileView> =
                                tiles.iter().filter(|tile| tile.request.page.0 == page).collect();
                            ui.column().w(width).h(height).gap(0).bg_surface().bordered().children(
                                |ui| {
                                    if page_tiles.is_empty() {
                                        ui.canvas(width, height).paint(|painter| {
                                            let color = painter.theme().surface;
                                            painter.rect(
                                                fui::Rect::new(0.0, 0.0, width, height),
                                                color,
                                            );
                                        });
                                        return;
                                    }
                                    for row in page_tiles.chunks(columns) {
                                        ui.row().gap(0).children(|ui| {
                                            for tile in row {
                                                let width = tile.request.rect.w;
                                                let height = tile.request.rect.h;
                                                if let Some(bitmap) = &tile.bitmap {
                                                    ui.image(bitmap).size(width, height).alt(
                                                        format_args!("PDF 第 {} 页", page + 1),
                                                    );
                                                } else {
                                                    ui.canvas(width, height).paint(|painter| {
                                                        let color = painter.theme().surface;
                                                        painter.rect(
                                                            fui::Rect::new(
                                                                0.0,
                                                                0.0,
                                                                width as f32,
                                                                height as f32,
                                                            ),
                                                            color,
                                                        );
                                                    });
                                                }
                                            }
                                        });
                                    }
                                },
                            );
                        }
                        if viewport_height > 0.0 {
                            ui.column().w(1.0).h(viewport_height);
                        }
                    });
            });
        if let Some(page) = jump_to_page {
            let y = viewer.page_tops.get(page).copied().unwrap_or(0.0);
            ui.set_scroll_offset(&area, y);
            ui.set_scroll_offset_x(&area, 0.0);
            viewer.restore_scroll = false;
            viewer.awaiting_layout = true;
            redraw = true;
        } else if restore_scroll {
            ui.set_scroll_offset(&area, viewer.scroll_y);
            ui.set_scroll_offset_x(&area, viewer.scroll_x);
            viewer.restore_scroll = false;
            viewer.awaiting_layout = true;
            redraw = true;
        } else if let (Some(horizontal), Some(vertical)) =
            (ui.scroll_metrics_x(&area), ui.scroll_metrics(&area))
        {
            viewer.scroll_x = horizontal.offset;
            viewer.scroll_y = vertical.offset;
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
    fui::run(
        appearance::window_options("fuly-reader", 1100.0, 820.0),
        app,
    )
}
