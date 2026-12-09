//! 生命周期 / 图内部使用的最小 runtime 视图
//!
//! `RuntimeDomainImpl` 是组合根。图与轮级循环按真实分区 trait 取用能力，
//! 这里不再定义新的需求型 trait，只用继承把分区组合成一个黑盒句柄：
//!
//! - [`RuntimeMemoryContext`]（继承基础记忆能力）
//! - [`RuntimePrompt`]
//! - [`RuntimeThink`]
//! - [`RuntimeCompaction`]
//! - [`RuntimeIntent`]
//! - [`RuntimeAbort`]
//!
//! 其中 `Awakening` / `ToolExecution` 只在装配期或轮级图内部使用，
//! 不进入 `LifecycleRuntime`，避免把无关能力暴露给 deps。

use crate::service::domain::runtime::{
    RuntimeAbort, RuntimeCompaction, RuntimeIntent, RuntimeMemoryContext, RuntimePrompt,
    RuntimeThink,
};

/// 图与轮级循环依赖的最小 runtime 视图
///
/// 由真实分区 trait 继承组合而成；`RuntimeDomainImpl` 实现全部子 trait 后自动成立。
pub(crate) trait LifecycleRuntime:
    RuntimeMemoryContext
    + RuntimePrompt
    + RuntimeThink
    + RuntimeCompaction
    + RuntimeIntent
    + RuntimeAbort
    + Send
    + Sync
{
}

impl<T> LifecycleRuntime for T where
    T: RuntimeMemoryContext
        + RuntimePrompt
        + RuntimeThink
        + RuntimeCompaction
        + RuntimeIntent
        + RuntimeAbort
        + Send
        + Sync
{
}
