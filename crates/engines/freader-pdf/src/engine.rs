//! PDF 引擎的 `DocEngine` 实现。

use std::io;
use std::ops::Range;
use std::path::PathBuf;

use freader_core::engine::{
    Capabilities, DocEngine, DocError, DocInfo, DocSource, EngineFactory, EngineKind, Line,
    OpenOpts, OutlineNode, OwnedBitmap, PageId, PageSize, SearchHit, SearchOpts, TileRequest,
    ZoomLevel,
};
use pdfium_render::prelude::{
    PdfBitmap, PdfBitmapFormat, PdfDocument, PdfRenderConfig, PdfiumError, PdfiumInternalError,
};

use crate::binding::{bind_pdfium_library, pdfium};

fn library_error(message: impl Into<String>) -> DocError {
    DocError::Unsupported(message.into())
}

fn map_load_error(error: PdfiumError) -> DocError {
    match error {
        PdfiumError::PdfiumLibraryInternalError(inner) => match inner {
            PdfiumInternalError::FileError => {
                DocError::Io(io::Error::other("PDFium 无法读取 PDF 文件"))
            }
            PdfiumInternalError::FormatError => {
                DocError::Format("PDFium 无法解析 PDF 文档结构".into())
            }
            PdfiumInternalError::PasswordError => {
                DocError::Format("PDF 文档已加密，需要密码".into())
            }
            PdfiumInternalError::SecurityError => {
                library_error("PDF 文档的安全策略禁止当前打开方式")
            }
            PdfiumInternalError::PageError => DocError::Format("PDFium 无法加载文档页面".into()),
            PdfiumInternalError::Unknown => DocError::Format("PDFium 未知内部错误".into()),
        },
        other => DocError::Format(format!("PDFium 加载失败：{other}")),
    }
}

/// PDF 文档引擎工厂。
///
/// 工厂只保存动态库定位信息；每次 [`EngineFactory::build`] 都返回一个独立、未打开
/// 的 [`PdfiumEngine`]。指定动态库路径时，每次构建都会校验该路径存在。
#[derive(Clone, Debug, Default)]
pub struct PdfiumFactory {
    library_path: Option<PathBuf>,
}

impl PdfiumFactory {
    /// 创建自动探测 `PDFium` 的工厂。
    ///
    /// 探测顺序为 `FREADER_PDFIUM_PATH`、可执行文件目录、当前目录与系统动态库路径。
    pub fn new() -> Self {
        Self::default()
    }

    /// 创建使用指定 `PDFium` 动态库的工厂。
    pub fn with_library_path(path: impl Into<PathBuf>) -> Self {
        Self {
            library_path: Some(path.into()),
        }
    }

    fn prepare_binding(&self) -> Result<(), DocError> {
        if let Some(path) = &self.library_path {
            if !path.is_file() {
                return Err(library_error(format!(
                    "PDFium 动态库不存在或不是文件：{}",
                    path.display()
                )));
            }
            bind_pdfium_library(path)?;
        } else {
            pdfium()?;
        }
        Ok(())
    }
}

impl EngineFactory for PdfiumFactory {
    fn build(&self) -> Result<Box<dyn DocEngine>, DocError> {
        self.prepare_binding()?;
        Ok(Box::new(PdfiumEngine::default()))
    }
}

/// 基于 `PDFium` 的只读 PDF 文档引擎。
///
/// 通过 [`PdfiumFactory`] 构建。实例打开后只读；[`DocEngine::render_tile`] 每次使用
/// 独立位图输出自顶向下的 RGBA8 tile，不修改 PDF 内容。当前仅声明
/// [`Capabilities::RENDER_BITMAP`]。
#[derive(Default)]
pub struct PdfiumEngine {
    document: Option<PdfDocument<'static>>,
    title: String,
    size_bytes: u64,
}

fn page_dimension(points: f32, zoom: ZoomLevel) -> Option<u32> {
    if !points.is_finite() || points <= 0.0 {
        return None;
    }
    let value = (f64::from(points) * f64::from(zoom.percent()) / 100.0).round();
    if !value.is_finite() || value < 1.0 || value > f64::from(u32::MAX) {
        return None;
    }
    Some(value as u32)
}

fn valid_tile_bounds(size: PageSize, req: &TileRequest) -> bool {
    let right = u64::from(req.rect.x) + u64::from(req.rect.w);
    let bottom = u64::from(req.rect.y) + u64::from(req.rect.h);
    req.rect.w > 0
        && req.rect.h > 0
        && right <= u64::from(size.width)
        && bottom <= u64::from(size.height)
}

impl PdfiumEngine {
    fn page_size_inner(&self, page: PageId, zoom: ZoomLevel) -> Option<PageSize> {
        let document = self.document.as_ref()?;
        let page_index = i32::try_from(page.0).ok()?;
        // 先确认页索引有效，避免对大索引构造无效请求。
        let page = document.pages().get(page_index).ok()?;
        let width = page_dimension(page.width().value, zoom)?;
        let height = page_dimension(page.height().value, zoom)?;
        Some(PageSize { width, height })
    }
}

impl DocEngine for PdfiumEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Pdf
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::RENDER_BITMAP
    }

    fn open(
        &mut self,
        source: &DocSource,
        opts: &OpenOpts,
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError> {
        self.document = None;
        self.title.clear();
        self.size_bytes = 0;

        if !opts.read_only {
            return Err(DocError::Unsupported("PDF 引擎仅支持只读打开".into()));
        }
        let path = match source {
            DocSource::File(path) => path,
            _ => return Err(DocError::Unsupported("PDF 引擎当前仅支持本地文件".into())),
        };
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(DocError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("PDF 来源不是文件：{}", path.display()),
            )));
        }
        progress(0.0);
        let session = pdfium()?;
        let document = session.load_pdf_from_file(path, None).map_err(map_load_error)?;
        let raw_page_count = document.pages().len();
        if raw_page_count <= 0 {
            return Err(DocError::Format("PDF 文档不包含页面".into()));
        }
        let page_count = usize::try_from(raw_page_count)
            .map_err(|_| DocError::Format("PDF 页面数量超出平台可表示范围".into()))?;
        let title = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| path.display().to_string());
        let info = DocInfo {
            title,
            page_count,
            size_bytes: metadata.len(),
            encoding: None,
        };
        self.title = info.title.clone();
        self.size_bytes = info.size_bytes;
        self.document = Some(document);
        progress(1.0);
        Ok(info)
    }

    fn page_count(&self) -> usize {
        self.document.as_ref().map_or(0, |document| {
            usize::try_from(document.pages().len()).unwrap_or(0)
        })
    }

    fn page_size(&self, page: PageId, zoom: ZoomLevel) -> PageSize {
        self.page_size_inner(page, zoom).unwrap_or(PageSize::ZERO)
    }

    fn render_tile(&self, req: &TileRequest) -> Option<OwnedBitmap> {
        let document = self.document.as_ref()?;
        let size = self.page_size_inner(req.page, req.zoom)?;
        if !valid_tile_bounds(size, req) {
            return None;
        }
        let page_index = i32::try_from(req.page.0).ok()?;
        let page_width = i32::try_from(size.width).ok()?;
        let page_height = i32::try_from(size.height).ok()?;
        let origin_x = -i32::try_from(req.rect.x).ok()?;
        let origin_y = -i32::try_from(req.rect.y).ok()?;
        let tile_width = i32::try_from(req.rect.w).ok()?;
        let tile_height = i32::try_from(req.rect.h).ok()?;
        let page = document.pages().get(page_index).ok()?;
        let config = PdfRenderConfig::new()
            .set_fixed_size(page_width, page_height)
            .set_origin(origin_x, origin_y)
            .set_format(PdfBitmapFormat::BGRA)
            .set_reverse_byte_order(true);
        let mut bitmap = PdfBitmap::empty(tile_width, tile_height, PdfBitmapFormat::BGRA).ok()?;
        page.render_into_bitmap_with_config(&mut bitmap, &config).ok()?;
        let bytes = bitmap.as_rgba_bytes();
        OwnedBitmap::from_rgba(req.rect.w, req.rect.h, bytes)
    }

    fn text_chunk(&self, _page: PageId, _line_range: Range<usize>) -> Result<Vec<Line>, DocError> {
        Err(library_error("PDF 文本层尚未实现"))
    }

    fn search(
        &self,
        _query: &str,
        _opts: &SearchOpts,
        _sink: &mut dyn FnMut(SearchHit),
    ) -> Result<(), DocError> {
        Err(library_error("PDF 搜索尚未实现"))
    }

    fn outline(&self) -> &[OutlineNode] {
        &[]
    }
}

// 编译期确认工厂与引擎满足 DocEngine 的线程边界；实际并发由 pdfium-render 的
// thread_safe feature 串行化对 PDFium 的调用。
const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}
    let _ = assert_send_sync::<PdfiumEngine>;
    let _ = assert_send_sync::<PdfiumFactory>;
};
