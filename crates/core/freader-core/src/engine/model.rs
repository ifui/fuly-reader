//! 引擎身份、能力、来源与文本数据模型。

use std::fmt;
use std::path::Path;

use bitflags::bitflags;

/// 文档引擎的格式类型。
///
/// 枚举作为编译期注册表的主键；后续新增格式时扩展变体，不使用动态库加载。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum EngineKind {
    /// 纯文本（TXT）。
    Text,
    /// Markdown（MD）。
    Markdown,
    /// PDF 文档。
    Pdf,
    /// 程序化演示引擎（仅在启用 `demo` feature 时构建）。
    Demo,
}

impl EngineKind {
    /// 全部已定义的引擎类型。
    pub const ALL: [Self; 4] = [Self::Text, Self::Markdown, Self::Pdf, Self::Demo];

    /// 返回稳定的诊断用 ASCII 标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Markdown => "markdown",
            Self::Pdf => "pdf",
            Self::Demo => "demo",
        }
    }

    /// 根据文件扩展名推断引擎类型，大小写不敏感。
    ///
    /// `.txt` 对应 [`EngineKind::Text`]；`.md`、`.markdown` 对应
    /// [`EngineKind::Markdown`]；`.pdf` 对应 [`EngineKind::Pdf`]；其余返回 `None`。
    /// 演示引擎不对应文件扩展名。
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("txt") {
            Some(Self::Text)
        } else if extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        {
            Some(Self::Markdown)
        } else if extension.eq_ignore_ascii_case("pdf") {
            Some(Self::Pdf)
        } else {
            None
        }
    }

    /// 返回该类型在注册表固定槽位中的下标。
    pub(crate) const fn slot(self) -> usize {
        match self {
            Self::Text => 0,
            Self::Markdown => 1,
            Self::Pdf => 2,
            Self::Demo => 3,
        }
    }
}

impl fmt::Display for EngineKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

bitflags! {
    /// 引擎静态能力位掩码。
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct Capabilities: u32 {
        /// 支持输出位图 tile（PDF/OFD/演示引擎）。
        const RENDER_BITMAP = 1 << 0;
        /// 支持通过 [`crate::engine::DocEngine::text_chunk`] 访问文本行（TXT/MD）。
        const TEXT_LAYER = 1 << 1;
        /// 支持 `search` 搜索。
        const SEARCH = 1 << 2;
        /// 支持 `outline` 大纲。
        const OUTLINE = 1 << 3;
    }
}

/// 调用方显式提供的文本编码提示。
///
/// M0 只列出验收范围内的编码；提示是否覆盖自动检测由文本引擎的打开流程决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EncodingHint {
    /// UTF-8。
    Utf8,
    /// 带 BOM 或无 BOM 的 UTF-16 小端。
    Utf16Le,
    /// 带 BOM 或无 BOM 的 UTF-16 大端。
    Utf16Be,
    /// GBK（`encoding_rs` 的 GBK 标签）。
    Gbk,
    /// Big5。
    Big5,
}

impl EncodingHint {
    /// 返回与 `DocInfo::encoding` 一致的规范编码名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Gbk => "GBK",
            Self::Big5 => "Big5",
        }
    }
}

/// 文档来源。M0 只支持文件路径，后续再扩展内存与流式来源。
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DocSource {
    /// 本地文件路径；读取范围以本次打开时的文件内容为准。
    File(std::path::PathBuf),
}

/// 打开文档的选项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenOpts {
    /// 是否只读。M0 仅支持 `true`；显式传入 `false` 必须被引擎拒绝，
    /// 不能静默按只读处理。
    pub read_only: bool,
    /// 可选的文本编码提示。
    pub encoding_hint: Option<EncodingHint>,
}

impl Default for OpenOpts {
    fn default() -> Self {
        Self {
            read_only: true,
            encoding_hint: None,
        }
    }
}

/// 打开成功后返回的文档摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocInfo {
    /// 展示用标题，通常来自文件名或文档元数据。
    pub title: String,
    /// 页数；连续文本文档为 1。
    pub page_count: usize,
    /// 来源的字节数。
    pub size_bytes: u64,
    /// 文本文档采用的规范编码名（如 `UTF-8`）；无文本含义时为 `None`。
    pub encoding: Option<&'static str>,
}

/// 搜索结果交付选项。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOpts {
    /// 是否忽略大小写。默认精确匹配；M0 只要求对 ASCII 字母忽略大小写，
    /// 非 ASCII 字符按原样匹配。
    pub case_insensitive: bool,
}

/// 文本页中的一条逻辑行。
///
/// `text` 不包含换行符；`start` 与 `end` 是该行在页面规范化 UTF-8 文本中的字节范围，
/// 满足 `end - start == text.len()`。空行满足 `start == end` 且 `text` 为空。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// 行内容，不含换行符。
    pub text: String,
    /// 行内容起始 UTF-8 字节偏移（包含）。
    pub start: usize,
    /// 行内容结束 UTF-8 字节偏移（不包含）。
    pub end: usize,
}
