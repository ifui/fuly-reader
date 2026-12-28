//! `PDFium` 动态库的进程级绑定。
//!
//! pdfium-render 的全局绑定只能初始化一次，因此所有引擎实例共享进程内唯一的
//! [`Pdfium`] 会话；每个文档和每个渲染调用仍由各自拥有的句柄完成。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use freader_core::engine::DocError;
use pdfium_render::prelude::{Pdfium, PdfiumError};

/// 当前验证的 `PDFium` 预编译版本标识。
pub const PDFIUM_VERSION: &str = "chromium/8230（PDFium 162.0.8230.0）";

static PDFIUM: OnceLock<Pdfium> = OnceLock::new();
static BINDING_LOCK: Mutex<()> = Mutex::new(());

fn library_error(message: impl Into<String>) -> DocError {
    DocError::Unsupported(message.into())
}

fn missing_library(path: &Path) -> DocError {
    library_error(format!("PDFium 动态库不存在或不是文件：{}", path.display()))
}

fn load_error(path: &Path, error: &PdfiumError) -> DocError {
    library_error(format!(
        "无法加载 PDFium 动态库 {}：{error}",
        path.display()
    ))
}

fn install_bindings(
    bindings: Result<Box<dyn pdfium_render::prelude::PdfiumLibraryBindings>, PdfiumError>,
    path: Option<&Path>,
) -> Result<(), DocError> {
    match bindings {
        Ok(bindings) => {
            // 仍持有 BINDING_LOCK，且 OnceLock 只会在首次成功绑定时写入。
            let _ = PDFIUM.set(Pdfium::new(bindings));
            Ok(())
        }
        Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => {
            // 同进程的其他代码已经初始化全局绑定；复用该绑定并挂接会话。
            let _ = PDFIUM.set(Pdfium::default());
            Ok(())
        }
        Err(error) => match path {
            Some(path) => Err(load_error(path, &error)),
            None => Err(library_error(format!(
                "无法从系统路径加载 PDFium 动态库：{error}"
            ))),
        },
    }
}

/// 绑定指定路径的 `PDFium` 动态库。
///
/// 首次调用成功后，进程内的后续引擎共享该绑定；再次传入其他路径不会替换已绑定的库。
/// 失败时不会初始化全局绑定，可在修正路径或库文件后重试。
///
/// # Errors
///
/// 路径不存在、不是文件，或动态库无法加载时返回 [`DocError::Unsupported`]。
pub fn bind_pdfium_library(path: impl AsRef<Path>) -> Result<(), DocError> {
    let path = path.as_ref();
    if PDFIUM.get().is_some() {
        return Ok(());
    }
    let _guard = BINDING_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if PDFIUM.get().is_some() {
        return Ok(());
    }
    if !path.is_file() {
        return Err(missing_library(path));
    }
    install_bindings(Pdfium::bind_to_library(path), Some(path))
}

fn bind_system_library() -> Result<(), DocError> {
    if PDFIUM.get().is_some() {
        return Ok(());
    }
    let _guard = BINDING_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if PDFIUM.get().is_some() {
        return Ok(());
    }
    install_bindings(Pdfium::bind_to_system_library(), None)
}

fn default_library_candidates() -> Vec<PathBuf> {
    let library_name = Pdfium::pdfium_platform_library_name();
    let mut candidates = Vec::new();
    if let Some(directory) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        candidates.push(directory.join(&library_name));
    }
    if let Ok(directory) = std::env::current_dir() {
        candidates.push(directory.join(&library_name));
    }
    candidates
}

fn bind_default_library() -> Result<(), DocError> {
    if PDFIUM.get().is_some() {
        return Ok(());
    }
    if let Some(value) = std::env::var_os("FREADER_PDFIUM_PATH")
        && !value.is_empty()
    {
        return bind_pdfium_library(PathBuf::from(value));
    }
    for candidate in default_library_candidates() {
        if candidate.is_file() && bind_pdfium_library(&candidate).is_ok() {
            return Ok(());
        }
    }
    bind_system_library()
}

pub(crate) fn pdfium() -> Result<&'static Pdfium, DocError> {
    if PDFIUM.get().is_none() {
        bind_default_library()?;
    }
    PDFIUM.get().ok_or_else(|| library_error("PDFium 动态库尚未完成绑定"))
}
