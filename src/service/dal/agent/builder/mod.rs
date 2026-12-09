//! Prompt Builder 模块
//!
//! 拆分自原 agent.rs（本次文件重构）：承载 Agent 的 Prompt 构建器实现。
//!
//! - [`default::DefaultPromptBuilder`]：Local Agent 默认实现（角色分离 + 完整区块）
//! - [`flat::FlatPromptBuilder`]：外部 Cli/Remote Agent 扁平化实现
//!
//! 所有区块拼装能力（技能分块 / 通用上下文 / 意图理解 / 回复规则 / 角色拆分等）
//! 均定义在 [`crate::models::prompt_builder::PromptBuilder`] trait 中，
//! `DefaultPromptBuilder` 完整实现，其他 Builder 用不上的方法走 trait 默认空实现。

mod default;
mod flat;

pub use default::DefaultPromptBuilder;
pub use flat::FlatPromptBuilder;

#[cfg(test)]
mod default_test;
#[cfg(test)]
mod prompt_builder_test;
