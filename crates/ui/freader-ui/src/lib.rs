//! fuly-reader 阅读器界面。
//!
//! 提供基于 FUI 的多标签阅读工作区：顶部文档标签、左侧导航栏、后台打开文档、
//! 页码导航、25%–400% 缩放与只读位图显示。文本虚拟化和完整阅读功能将在后续阶段补充。

mod appearance;
mod session_log;
mod viewer;
mod workspace;

pub use session_log::SessionLog;
pub use viewer::{ReaderApp, run};
pub use workspace::{OpenDocument, ReaderWorkspace, run as run_workspace};
