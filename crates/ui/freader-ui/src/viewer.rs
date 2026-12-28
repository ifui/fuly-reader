//! 最小 PDF 阅读界面：工具栏、翻页、缩放和位图页面视图。

use std::path::Path;
use std::sync::Arc;

use freader_core::engine::{
    DocEngine, DocInfo, DocSource, OpenOpts, PageId, PageSize, TileRect, TileRequest, ZoomLevel,
};
use fui::{App, Bitmap, Key, Options, Scrollbar, Ui};

const ZOOM_STEP: u16 = 25;
const MIN_ZOOM: u16 = 25;
const MAX_ZOOM: u16 = 400;

/// freader 的 PDF 阅读窗口。
///
/// 在引擎可用时显示文档页面；打开或渲染失败时在窗口内显示错误信息和来源路径，
/// 而不是退出进程。窗口不修改源文件，所有操作均为只读。
pub struct ReaderApp {
    source_label: Arc<str>,
    state: ReaderState,
}

enum ReaderState {
    Ready(Viewer),
    Error { title: String, message: String },
}

/// 已打开的文档视图状态。
struct Viewer {
    engine: Box<dyn DocEngine>,
    info: DocInfo,
    page_index: usize,
    zoom: ZoomLevel,
    bitmap: Option<Bitmap>,
    page_pixels: PageSize,
    error: Option<String>,
}

impl ReaderApp {
    /// 使用已构建的引擎打开本地文档。
    ///
    /// 打开失败不会返回错误；窗口会显示来源路径和引擎给出的错误文本。
    /// 传入的引擎须为 `PDFium` 引擎或遵循同一契约、页尺寸在请求缩放范围内有效的引擎。
    pub fn load(mut engine: Box<dyn DocEngine>, source: &Path) -> Self {
        let source_label = source.display().to_string();
        let doc_source = DocSource::File(source.to_path_buf());
        let mut progress = |_| {};
        match engine.open(&doc_source, &OpenOpts::default(), &mut progress) {
            Ok(info) => {
                let Some(initial_zoom) = ZoomLevel::from_percent(ZoomLevel::DEFAULT_PERCENT) else {
                    return Self::error(source_label, "默认缩放值超出支持范围。");
                };
                let mut viewer = Viewer {
                    engine,
                    info,
                    page_index: 0,
                    zoom: initial_zoom,
                    bitmap: None,
                    page_pixels: PageSize::ZERO,
                    error: None,
                };
                if viewer.info.page_count == 0 {
                    viewer.error = Some("文档没有可显示的页面。".to_owned());
                } else {
                    viewer.refresh();
                }
                Self {
                    source_label: Arc::from(source_label),
                    state: ReaderState::Ready(viewer),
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
        self.bitmap = None;
        self.error = None;
        let Some(zoom) = ZoomLevel::from_percent(self.zoom.percent()) else {
            self.error = Some("缩放值超出支持范围。".to_owned());
            return;
        };
        let size = self.engine.page_size(PageId(self.page_index), zoom);
        self.page_pixels = size;
        if size.width == 0 || size.height == 0 {
            self.error = Some("页面尺寸无效，无法渲染。".to_owned());
            return;
        }

        let request = TileRequest {
            page: PageId(self.page_index),
            zoom,
            rect: TileRect {
                x: 0,
                y: 0,
                w: size.width,
                h: size.height,
            },
            epoch: 0,
        };
        let Some(bitmap) = self.engine.render_tile(&request) else {
            self.error = Some("引擎未返回页面位图。".to_owned());
            return;
        };
        let expected_bytes = match (bitmap.width as usize)
            .checked_mul(bitmap.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
        {
            Some(value) => value,
            None => {
                self.error = Some("页面位图尺寸溢出。".to_owned());
                return;
            }
        };
        if bitmap.width != size.width
            || bitmap.height != size.height
            || bitmap.stride as usize != size.width as usize * 4
            || bitmap.pixels.len() != expected_bytes
        {
            self.error = Some("引擎返回的页面位图尺寸或布局不符合契约。".to_owned());
            return;
        }
        match Bitmap::from_rgba(bitmap.width, bitmap.height, bitmap.pixels.into_vec()) {
            Some(bitmap) => self.bitmap = Some(bitmap),
            None => self.error = Some("页面位图无效，无法显示。".to_owned()),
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

        ui.scroll()
            .both_axes()
            .w_fill()
            .h_fill()
            .scrollbar(Scrollbar::Scroll)
            .children(|ui| {
                if let Some(bitmap) = &viewer.bitmap {
                    ui.image(bitmap)
                        .size(viewer.page_pixels.width, viewer.page_pixels.height)
                        .alt(format_args!("PDF 第 {} 页", viewer.page_index + 1));
                } else if viewer.error.is_none() {
                    ui.text("正在准备页面…");
                }
            });
    });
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
