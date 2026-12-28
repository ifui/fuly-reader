//! fuly-reader 核心库。
//!
//! 提供文档引擎抽象、共享数据模型、错误类型、引擎注册表与 T4 多线程渲染管线。
//! 公开接口在用户确认前仍处于待冻结状态。

pub mod engine;
pub mod pipeline;
pub mod registry;

#[cfg(feature = "demo")]
pub mod demo;
#[cfg(feature = "demo")]
pub mod mock;
