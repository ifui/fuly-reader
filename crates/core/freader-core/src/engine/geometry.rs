//! 几何与文本定位数据类型。

use bitflags::bitflags;

/// 页标识，从 0 开始编号。
///
/// TXT/MD 为连续滚动文档，恒使用 `PageId(0)` 表示全文。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId(pub usize);

/// 整数缩放档位，单位为百分比，只允许 `25..=400`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ZoomLevel(u16);

impl ZoomLevel {
    /// 允许的最小缩放百分比。
    pub const MIN_PERCENT: u16 = 25;
    /// 允许的最大缩放百分比。
    pub const MAX_PERCENT: u16 = 400;
    /// 默认缩放百分比（100%）。
    pub const DEFAULT_PERCENT: u16 = 100;

    /// 校验百分比并创建缩放档位；不在 `25..=400` 时返回 `None`。
    pub const fn from_percent(percent: u16) -> Option<Self> {
        if percent >= Self::MIN_PERCENT && percent <= Self::MAX_PERCENT {
            Some(Self(percent))
        } else {
            None
        }
    }

    /// 返回百分比数值。
    pub const fn percent(self) -> u16 {
        self.0
    }
}

impl Default for ZoomLevel {
    fn default() -> Self {
        Self(Self::DEFAULT_PERCENT)
    }
}

/// 像素尺寸，使用逻辑像素。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PageSize {
    /// 宽度，单位像素。
    pub width: u32,
    /// 高度，单位像素。
    pub height: u32,
}

impl PageSize {
    /// 零尺寸，用于表示未打开、文本页或不存在的页。
    pub const ZERO: Self = Self {
        width: 0,
        height: 0,
    };
}

/// 轴对齐矩形，使用页面左上角为原点的逻辑像素坐标。
///
/// 默认值以及四个分量全为 0 的矩形表示“没有几何信息”。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// 左边界的 x 坐标。
    pub x: f32,
    /// 上边界的 y 坐标。
    pub y: f32,
    /// 宽度。
    pub w: f32,
    /// 高度。
    pub h: f32,
}

impl Rect {
    /// 无几何信息的零矩形。
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    /// 根据左上角与宽高创建矩形。
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// 宽或高不大于 0 时返回 `true`。
    pub fn is_empty(self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

/// 位图页上的 tile 矩形，使用整数像素坐标。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TileRect {
    /// 左上角 x 坐标。
    pub x: u32,
    /// 左上角 y 坐标。
    pub y: u32,
    /// tile 宽度。
    pub w: u32,
    /// tile 高度。
    pub h: u32,
}

/// 一次 tile 渲染请求。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileRequest {
    /// 目标页。
    pub page: PageId,
    /// 缩放档位。
    pub zoom: ZoomLevel,
    /// 页面像素坐标中的 tile 矩形。
    pub rect: TileRect,
    /// 调用方的视口代数，用于丢弃过期结果。
    pub epoch: u64,
}

bitflags! {
    /// 文本 span 的用途标记。
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct SpanFlags: u8 {
        /// 该 span 来自搜索命中。
        const SEARCH_MATCH = 1 << 0;
        /// 该 span 是当前聚焦的搜索命中，可由 UI 追加标记。
        const CURRENT_MATCH = 1 << 1;
    }
}

/// 页面文本中的一个区间及其可选几何区域。
///
/// `start` 与 `end` 是从页面文本起点开始、以 UTF-8 字节计的左闭右开区间；
/// 对于 TXT/MD，页面文本是换行规范化后的全文。`rect` 使用该页的逻辑像素坐标，
/// 无法计算几何时使用 [`Rect::ZERO`]。
#[derive(Clone, Debug, PartialEq)]
pub struct TextSpan {
    /// 起始 UTF-8 字节偏移（包含）。
    pub start: usize,
    /// 结束 UTF-8 字节偏移（不包含）。
    pub end: usize,
    /// span 的页面几何区域；无几何信息时为零矩形。
    pub rect: Rect,
    /// span 的用途标记。
    pub flags: SpanFlags,
}

/// 一页上的一个或多个搜索命中区间。
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// 命中所在页。
    pub page: PageId,
    /// 命中的文本区间，按 `start` 递增排列。
    pub spans: Vec<TextSpan>,
}

/// 文档大纲节点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineNode {
    /// 展示标题。
    pub title: String,
    /// 可选的目标页。
    pub page: Option<PageId>,
    /// 子节点。
    pub children: Vec<OutlineNode>,
}
