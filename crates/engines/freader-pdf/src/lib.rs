//! fuly-reader PDF 文档引擎。
//!
//! 当前实现 M0 的只读最小纵切面：通过进程级 `PDFium` 绑定打开本地 PDF，
//! 提供页数、页尺寸与 RGBA8 tile 渲染；文本层、搜索和大纲留待后续阶段。
//!
//! `PDFium` 采用 bblanchon/pdfium-binaries 的 BSD-3-Clause 预编译包，本 crate
//! 不在仓库内分发动态库。运行时通过 [`PdfiumFactory`] 指定动态库路径，或设置
//! `FREADER_PDFIUM_PATH` 指向动态库文件；未显式指定时依次尝试可执行文件目录、
//! 当前目录与系统动态库搜索路径。

mod binding;
mod engine;

pub use binding::{PDFIUM_VERSION, bind_pdfium_library};
pub use engine::{PdfiumEngine, PdfiumFactory};
