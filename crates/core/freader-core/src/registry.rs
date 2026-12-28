//! 文档引擎注册表。
//!
//! 注册表只按 [`EngineKind`] 查找编译期注册的工厂，不加载动态库。工厂对象允许共享给多个
//! worker；每次构建都会获得独立的新实例。

use std::sync::Arc;

use crate::engine::{DocEngine, DocError, EngineFactory, EngineKind};

/// 按引擎类型保存工厂的注册表。
///
/// `EngineKind` 的全部变体在固定数组中有唯一槽位，不依赖哈希表；`register` 重复注册同一
/// 类型时替换旧工厂并返回它。
#[derive(Clone, Default)]
pub struct EngineRegistry {
    factories: [Option<Arc<dyn EngineFactory>>; EngineKind::ALL.len()],
}

impl EngineRegistry {
    /// 创建空注册表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册或替换某个引擎类型的工厂。
    ///
    /// 返回之前为该类型注册的工厂；首次注册时返回 `None`。
    pub fn register(
        &mut self,
        kind: EngineKind,
        factory: Arc<dyn EngineFactory>,
    ) -> Option<Arc<dyn EngineFactory>> {
        self.factories[kind.slot()].replace(factory)
    }

    /// 判断某个引擎类型是否已注册工厂。
    pub fn is_registered(&self, kind: EngineKind) -> bool {
        self.factories[kind.slot()].is_some()
    }

    /// 按 [`EngineKind::ALL`] 的稳定顺序返回已注册的引擎类型。
    pub fn registered_kinds(&self) -> impl Iterator<Item = EngineKind> + '_ {
        EngineKind::ALL.into_iter().filter(|kind| self.is_registered(*kind))
    }

    /// 构建指定类型的新引擎实例。
    ///
    /// # Errors
    ///
    /// 未注册该类型时返回 [`DocError::Unsupported`]；其余错误原样返回具体工厂
    /// [`EngineFactory::build`] 的错误。
    pub fn build(&self, kind: EngineKind) -> Result<Box<dyn DocEngine>, DocError> {
        let factory = self.factories[kind.slot()]
            .as_deref()
            .ok_or_else(|| DocError::Unsupported(format!("未注册文档引擎：{kind}")))?;
        factory.build()
    }
}
