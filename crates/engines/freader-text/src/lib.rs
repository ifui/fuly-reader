//! fuly-reader TXT 文档引擎。
//!
//! 提供只读内存映射、编码检测与分块解码、后台行索引、超大单行软换行缓存和搜索。

mod encoding;
mod engine;
mod line_index;
mod mapping;
mod search;
mod wrap;

pub use engine::{TextEngine, TextEngineFactory};
pub use line_index::LineIndexStatus;
pub use wrap::WrapSegment;
