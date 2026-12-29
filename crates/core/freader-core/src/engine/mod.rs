//! 文档引擎抽象与共享数据模型。
//!
//! 引擎只通过本模块的数据类型交换信息，不把 FUI 或窗口类型泄漏进核心层，
//! 以便核心引擎可以在无界面的测试与服务端复用。

mod bitmap;
mod error;
mod geometry;
mod model;

pub use bitmap::{OwnedBitmap, SharedBitmap};
pub use error::DocError;
pub use geometry::{
    OutlineNode, PageId, PageSize, Rect, SearchHit, SpanFlags, TextSpan, TileRect, TileRequest,
    ZoomLevel,
};
pub use model::{
    Capabilities, DocInfo, DocSource, EncodingHint, EngineKind, Line, OpenOpts, SearchOpts,
};

use std::ops::Range;

/// 阅读侧文档引擎的统一接口（M0 版）。
///
/// # 生命周期约定
///
/// - 工厂构建出的实例处于“未打开”状态；`open` 成功后才对外提供文档数据。
/// - 每次调用 `open` 都从空状态开始。即使打开失败，也不得暴露上一次文档或半初始化数据；
///   失败后引擎回到未打开状态。
/// - 未打开时 `page_count` 为 0、`page_size` 返回 [`PageSize::ZERO`]、`render_tile`
///   返回 `None`、`outline` 返回空切片，`text_chunk` 与 `search` 返回
///   [`DocError::Unsupported`]。`kind` 与 `capabilities` 不依赖是否已打开。
/// - 实现必须容忍调用方传入越界的 [`PageId`]、行范围与 tile 矩形，不得因此 panic；
///   具体返回值见各方法说明。
///
/// # 线程约定
///
/// 实现必须满足 `Send + Sync`。`open` 需要 `&mut self` 以获得独占可变访问；其余方法可被
/// 多个线程同时调用，实现内部应自行保证只读访问的线程安全。渲染 worker 使用独立实例，
/// 不依赖共享同一可变引擎句柄。
pub trait DocEngine: Send + Sync {
    /// 返回引擎处理的文档格式。
    fn kind(&self) -> EngineKind;

    /// 返回引擎静态支持的能力集合。
    ///
    /// 能力在实例生命周期内保持不变，不要求先打开文档。
    fn capabilities(&self) -> Capabilities;

    /// 打开并初始化文档，返回与后续查询一致的文档信息。
    ///
    /// 进度回调的取值必须在 `0.0..=1.0`，同一次打开内单调不减；成功时必须回调 `1.0`，
    /// 失败时允许停在中间值。M0 仅支持只读模式：`opts.read_only == false` 时返回
    /// [`DocError::Unsupported`]，且不得读取为可写模式。
    ///
    /// # Errors
    ///
    /// - [`DocError::Io`]：源文件无法打开或读取；
    /// - [`DocError::Format`]：内容损坏或结构不符合格式；
    /// - [`DocError::Unsupported`]：不支持该来源、选项或格式能力；
    /// - [`DocError::Encoding`]：无法按可用编码可靠解码；
    /// - [`DocError::NotFound`]：文档声明必需的内部资源缺失。
    ///
    /// 返回错误后，后续查询必须表现为未打开状态。
    fn open(
        &mut self,
        source: &DocSource,
        opts: &OpenOpts,
        progress: &mut dyn FnMut(f32),
    ) -> Result<DocInfo, DocError>;

    /// 返回当前文档的页数；未打开时为 0。
    ///
    /// TXT/MD 为连续滚动文档，成功打开后恒为 1；位图文档返回实际页数。
    fn page_count(&self) -> usize;

    /// 返回指定页在缩放档位下的像素尺寸。
    ///
    /// 仅位图页有确定值；文本页、未打开、缺少位图能力或 `page` 越界时返回
    /// [`PageSize::ZERO`]。
    fn page_size(&self, page: PageId, zoom: ZoomLevel) -> PageSize;

    /// 渲染位图页的一个 tile。
    ///
    /// 成功时返回的位图宽度、高度分别等于 `req.rect.w`、`req.rect.h`，像素为自顶向下
    /// 的 RGBA8；调用方负责保证矩形位于该页该缩放的范围内。缺少位图能力、未打开、
    /// 页越界、矩形为空或越界、暂不可渲染时返回 `None`，不得 panic。
    ///
    /// `req.epoch` 仅用于调用方关联视口代数，不改变渲染结果。
    fn render_tile(&self, req: &TileRequest) -> Option<OwnedBitmap>;

    /// 读取文本页的一段逻辑行。
    ///
    /// `line_range` 使用从 0 开始、左闭右开的逻辑行号。返回值按行号递增，每条 [`Line`]
    /// 对应一个逻辑行，不包含换行符。`end` 超出总行数时截断到总行数；`start` 超出总行数
    /// 或 `start >= end` 时返回空集合。缺少文本能力、未打开或页不适用时返回
    /// [`DocError::Unsupported`]；页号超出页数时返回 [`DocError::NotFound`]。
    ///
    /// # Errors
    ///
    /// 见上述约定：不支持文本访问时为 [`DocError::Unsupported`]，页号不存在时为
    /// [`DocError::NotFound`]。
    fn text_chunk(&self, page: PageId, line_range: Range<usize>) -> Result<Vec<Line>, DocError>;

    /// 在当前文档中搜索字面量 `query`，并把命中依次交给 `sink`。
    ///
    /// 缺少 [`Capabilities::SEARCH`]、未打开时返回 [`DocError::Unsupported`]。空查询不产生
    /// 命中并返回 `Ok(())`。命中按页号、再按首个 span 的 `start` 非降序交付；无命中仍返回
    /// `Ok(())`。实现不得保留 `sink`，也不得在搜索失败后补发伪命中。
    ///
    /// # Errors
    ///
    /// 仅在缺少搜索能力、文档未打开或读取过程中出现 I/O/编码错误时返回错误；
    /// “没有命中”不是错误。
    fn search(
        &self,
        query: &str,
        opts: &SearchOpts,
        sink: &mut dyn FnMut(SearchHit),
    ) -> Result<(), DocError>;

    /// 返回文档大纲。
    ///
    /// 缺少 [`Capabilities::OUTLINE`] 或未打开时返回空切片；返回的节点顺序与显示顺序一致。
    fn outline(&self) -> &[OutlineNode];
}

/// 文档引擎工厂。
///
/// 每调用一次 [`EngineFactory::build`] 都返回一个独立、未打开的新引擎。工厂实现必须满足
/// `Send + Sync`，可被渲染管线的多个 worker 并发调用。
pub trait EngineFactory: Send + Sync {
    /// 构建一个未打开的引擎实例。
    ///
    /// # Errors
    ///
    /// 构建期依赖不可用时返回 [`DocError::Unsupported`] 等错误；本方法不读取文档内容，
    /// 文档级错误应在 [`DocEngine::open`] 中报告。
    fn build(&self) -> Result<Box<dyn DocEngine>, DocError>;
}
