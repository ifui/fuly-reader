//! 最小 PDF 阅读界面：工具栏、翻页、缩放和异步 tile 页面视图。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use freader_core::engine::{
    DocEngine, DocInfo, DocSource, EngineKind, OpenOpts, PageId, PageSize, TileRequest, ZoomLevel,
};
use freader_core::pipeline::{
    PipelineConfig, RenderPipeline, RenderPriority, RequestState, TileRenderStatus,
};
use fui::{App, Bitmap, Key, Options, Scrollbar, Ui};

#[cfg(test)]
mod bench;
#[cfg(test)]
mod tests;
mod tiles;

use tiles::{SharedEngineWorkerFactory, plan_tiles, tile_columns, tile_in_view, to_fui_bitmap};

const ZOOM_STEP: u16 = 25;
const MIN_ZOOM: u16 = 25;
const MAX_ZOOM: u16 = 400;
const RENDER_POLL_INTERVAL: Duration = Duration::from_millis(16);

/// freader 的 PDF 阅读窗口。
///
/// 在引擎可用时显示文档页面；打开或渲染失败时在窗口内显示错误信息和来源路径，
/// 而不是退出进程。窗口不修改源文件，所有操作均为只读。
pub struct ReaderApp {
    source_label: Arc<str>,
    state: ReaderState,
}

enum ReaderState {
    Ready(Box<Viewer>),
    Error { title: String, message: String },
}

/// 已打开的文档视图状态。
struct Viewer {
    engine: Arc<dyn DocEngine>,
    pipeline: RenderPipeline,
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
    pub fn load(mut engine: Box<dyn DocEngine>, source: &Path) -> Self {
        let source_label = source.display().to_string();
        let doc_source = DocSource::File(source.to_path_buf());
        let mut progress = |_| {};
        match engine.open(&doc_source, &OpenOpts::default(), &mut progress) {
            Ok(info) => {
                let engine: Arc<dyn DocEngine> = Arc::from(engine);
                let factory = SharedEngineWorkerFactory::new(Arc::clone(&engine));
                let pipeline =
                    match RenderPipeline::new(pipeline_config(engine.kind()), Arc::new(factory)) {
                        Ok(pipeline) => pipeline,
                        Err(error) => {
                            return Self::error(source_label, format!("无法启动渲染管线：{error}"));
                        }
                    };
                let Some(initial_zoom) = ZoomLevel::from_percent(ZoomLevel::DEFAULT_PERCENT) else {
                    return Self::error(source_label, "默认缩放值超出支持范围。");
                };
                let mut viewer = Viewer {
                    engine,
                    pipeline,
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
                    viewer.error = Some("文档没有可显示的页面。".to_owned());
                } else {
                    viewer.refresh();
                }
                Self {
                    source_label: Arc::from(source_label),
                    state: ReaderState::Ready(Box::new(viewer)),
                }
            }
            Err(error) => Self::error(source_label, error.to_string()),
        }
    }

    /// 创建只显示错误状态的阅读窗口。
    ///
    /// 用于动态库缺失、命令行路径缺失等发生在引擎构建前的错误。
    pub fn error(source_label: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            source_label: Arc::from(source_label.into()),
            state: ReaderState::Error {
                title: "无法打开文档".to_owned(),
                message: message.into(),
            },
        }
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
        let source_label = Arc::clone(&self.source_label);
        match &mut self.state {
            ReaderState::Ready(viewer) => ui_viewer(ui, viewer, &source_label),
            ReaderState::Error { title, message } => {
                ui_error(ui, &source_label, title, message);
            }
        }
    }
}

impl Viewer {
    fn refresh(&mut self) {
        self.page_pixels = PageSize::ZERO;
        self.tiles.clear();
        self.pending = 0;
        self.awaiting_layout = false;
        self.reset_scroll = false;
        self.error = None;
        let Some(epoch) = self.epoch.checked_add(1) else {
            self.error = Some("页面视图代数已耗尽，无法继续渲染。".to_owned());
            return;
        };
        self.epoch = epoch;
        self.pipeline.set_epoch(epoch);
        let zoom = self.zoom;
        let size = self.engine.page_size(PageId(self.page_index), zoom);
        self.page_pixels = size;
        if size.width == 0 || size.height == 0 {
            self.error = Some("页面尺寸无效，无法渲染。".to_owned());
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
    }

    fn poll_results(&mut self) {
        while let Some(result) = self.pipeline.poll() {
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
                TileRenderStatus::Ready(bitmap) => {
                    if bitmap.width != request.rect.w || bitmap.height != request.rect.h {
                        self.record_error("引擎返回的页面位图尺寸或布局不符合契约。");
                    } else if needed {
                        if let Some(bitmap) = to_fui_bitmap(bitmap) {
                            self.tiles[index].bitmap = Some(bitmap);
                        } else {
                            self.record_error("引擎返回的页面位图尺寸或布局不符合契约。");
                        }
                    }
                }
                TileRenderStatus::Empty => {
                    self.record_error("引擎未返回页面位图。");
                }
                TileRenderStatus::Failed(message) => self.record_error(message),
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
        let mut request_error = None;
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
                    let bitmap = self.pipeline.cached_tile(&request);
                    match bitmap.and_then(to_fui_bitmap) {
                        Some(bitmap) if bitmap.size() == (request.rect.w, request.rect.h) => {
                            self.tiles[index].bitmap = Some(bitmap);
                            changed = true;
                        }
                        _ => {
                            request_error.get_or_insert_with(|| {
                                "缓存中的页面位图无效，无法显示。".to_owned()
                            });
                        }
                    }
                }
                RequestState::Rejected => {
                    request_error.get_or_insert_with(|| "页面渲染请求无效。".to_owned());
                    break;
                }
                RequestState::Stale => {
                    request_error.get_or_insert_with(|| "页面渲染请求已过期。".to_owned());
                    break;
                }
                RequestState::Unavailable => {
                    request_error.get_or_insert_with(|| "渲染管线当前不可用。".to_owned());
                    break;
                }
            }
        }
        if let Some(error) = request_error {
            self.record_error(error);
        }
        changed
    }

    fn record_error(&mut self, message: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(message.into());
        }
    }

    fn previous_page(&mut self) {
        if self.page_index > 0 {
            self.page_index -= 1;
            self.refresh();
        }
    }

    fn next_page(&mut self) {
        if self.page_index + 1 < self.info.page_count {
            self.page_index += 1;
            self.refresh();
        }
    }

    fn first_page(&mut self) {
        if self.page_index != 0 {
            self.page_index = 0;
            self.refresh();
        }
    }

    fn last_page(&mut self) {
        let last = self.info.page_count.saturating_sub(1);
        if self.page_index != last {
            self.page_index = last;
            self.refresh();
        }
    }

    fn zoom_in(&mut self) {
        let next = (self.zoom.percent() + ZOOM_STEP).min(MAX_ZOOM);
        if next != self.zoom.percent() {
            self.set_zoom(next);
        }
    }

    fn zoom_out(&mut self) {
        let next = self.zoom.percent().saturating_sub(ZOOM_STEP).max(MIN_ZOOM);
        if next != self.zoom.percent() {
            self.set_zoom(next);
        }
    }

    fn set_zoom(&mut self, percent: u16) {
        if let Some(zoom) = ZoomLevel::from_percent(percent) {
            self.zoom = zoom;
            self.refresh();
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

fn ui_error(ui: &mut Ui<'_>, source_label: &str, title: &str, message: &str) {
    ui.column().w_fill().h_fill().p(24).gap(12).children(|ui| {
        ui.heading(title);
        ui.text(format_args!("来源：{source_label}"));
        ui.text(message);
        ui.text("用法：freader <PDF 文件路径>");
    });
}

fn ui_viewer(ui: &mut Ui<'_>, viewer: &mut Viewer, source_label: &str) {
    viewer.poll_results();
    viewer.handle_keys(ui);

    let mut redraw = false;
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
        });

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
