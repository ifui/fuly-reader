//! fuly-reader 阅读器界面。
//!
//! 当前提供基于 FUI 的最小 PDF 阅读窗口：页码导航、25%–400% 缩放与只读位图显示。
//! 文本虚拟化视图和完整阅读功能将在后续阶段补充。

mod session_log;
mod viewer;

pub use session_log::SessionLog;
pub use viewer::{ReaderApp, run};
