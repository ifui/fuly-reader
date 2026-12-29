//! 多线程渲染调度、优先级队列、去重、LRU 缓存与位图缓冲复用。
//!
//! 管线不依赖具体渲染后端；调用方实现 [`TileWorker`] 与 [`TileWorkerFactory`]，通过
//! [`RenderPipeline`] 提交 tile 请求并轮询完成结果。所有公开接口位于本模块根部，
//! 缓存与调度实现保持私有。

mod cache;
mod pool;
mod scheduler;

pub use pool::{
    AUTO_WORKER_CAP, DEFAULT_MEMORY_BUDGET_BYTES, MAX_WORKER_COUNT, PipelineConfig, PipelineStats,
    RenderPipeline, automatic_worker_count,
};
pub use scheduler::{
    RenderPriority, RequestState, SharedTileRenderResult, SharedTileRenderStatus, TileRenderResult,
    TileRenderStatus, TileWorker, TileWorkerFactory,
};
