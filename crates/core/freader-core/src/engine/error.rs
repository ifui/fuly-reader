//! 文档引擎错误类型。

use std::io;

/// freader 的统一错误类型。
///
/// UI 层按变体映射为用户文案；引擎层保留底层错误的诊断信息，不在这里输出日志或弹窗。
#[derive(Debug, thiserror::Error)]
pub enum DocError {
    /// 文件或底层字节流读写失败。
    #[error("I/O 错误：{0}")]
    Io(#[from] io::Error),

    /// 文件结构损坏，或格式不满足最低语法要求。
    #[error("文档格式错误：{0}")]
    Format(String),

    /// 引擎不支持该来源、选项、格式能力或操作。
    #[error("不支持的文档操作：{0}")]
    Unsupported(String),

    /// 文本无法按可用编码可靠解码。
    #[error("文本编码错误：{0}")]
    Encoding(String),

    /// 文档内部必需的资源或指定页不存在。
    #[error("文档资源不存在：{0}")]
    NotFound(String),
}
