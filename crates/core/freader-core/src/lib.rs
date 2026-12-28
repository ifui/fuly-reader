//! fuly-reader 核心库。
//!
//! M0 的 T1 提供文档引擎抽象、共享数据模型、错误类型与引擎注册表；
//! 渲染管线在 T4 接入。公开接口在用户确认前仍处于待冻结状态。

pub mod engine;
pub mod registry;

#[cfg(feature = "demo")]
pub mod mock;
