//! 只读文件映射。
//!
//! 映射是文本引擎唯一持有的原始数据；所有解码都按需从该切片读取，避免把
//! 整个文件复制进内存。空文件使用空切片，以免部分平台无法映射零长度文件。

use freader_core::engine::{DocError, DocSource};
use memmap2::Mmap;
use std::fs::File;

/// 文件字节的只读视图。
pub(crate) enum MappedBytes {
    /// 零长度文件。
    Empty,
    /// 只读内存映射；文件生命周期由映射自身维持。
    Mmap(Mmap),
}

impl MappedBytes {
    /// 打开一个本地文件并建立只读映射。
    pub(crate) fn open(source: &DocSource) -> Result<Self, DocError> {
        let path = match source {
            DocSource::File(path) => path,
            _ => return Err(DocError::Unsupported("M0 仅支持文件来源".into())),
        };
        let file = File::open(path).map_err(DocError::Io)?;
        let metadata = file.metadata().map_err(DocError::Io)?;
        if metadata.len() == 0 {
            return Ok(Self::Empty);
        }
        // SAFETY: 映射为只读，文件句柄在本函数期间存活；映射对象持有内核映射，
        // 不依赖 `file` 变量的生命周期。文件在打开期间被外部截断的风险由调用方
        // 的只读约定承担，本引擎不执行任何写入。
        #[allow(unsafe_code)]
        let map = unsafe { Mmap::map(&file) }.map_err(DocError::Io)?;
        Ok(Self::Mmap(map))
    }

    /// 返回原始文件内容的只读切片。
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Mmap(map) => map,
        }
    }
}
