//! Prompt Builder 模块
//!
//! 拆分自原 agent.rs（本次文件重构）：承载 Agent 的 Prompt 构建器实现。
//!
//! - [`default::DefaultPromptBuilder`]：Local Agent 默认实现（角色分离 + 完整区块）
//! - [`external::ExternalPromptBuilder`]：外包 Agent 独立任务书（全量上下文 + 目录契约）
//! - [`flat::FlatPromptBuilder`]：历史扁平化实现（仅保留兼容，派单不再使用）
//!
//! 所有区块拼装能力（技能分块 / 通用上下文 / 意图理解 / 回复规则 / 角色拆分等）
//! 均定义在 [`crate::models::prompt_builder::PromptBuilder`] trait 中，
//! `DefaultPromptBuilder` 完整实现，其他 Builder 用不上的方法走 trait 默认空实现。

mod default;
mod external;
mod flat;

pub use default::DefaultPromptBuilder;
pub use external::{ContextSection, ExternalPromptBuilder};
pub use flat::FlatPromptBuilder;

#[cfg(test)]
mod default_test;
#[cfg(test)]
mod prompt_builder_test;
