//! Agent 工具面：自切运行模式（进入 / 退出反射模式）
//!
//! 与控制面 `enter_reflex` / `exit_reflex` handler 共用同一个 Domain 入口，
//! 区别在于**目标恒为调用 Agent 自身**：不带 `id` 参数，从 `ctx.agent_id()` 取，
//! 避免 Agent 通过工具把别的 Agent 切进 / 切出反射模式。
//!
//! 两个工具各放在独立子模块：`register_handler_tool` 宏会在所在模块展开
//! `use crate::models::tool::{CoreTool, ToolPo}` 等导入，同模块挂两个会重复导入。

use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use crate::service::domain::runtime::mode::RuntimeModeOutcome;
use common::api::{RuntimeModeResponse, SelfRuntimeModeRequest};
use common::error::{Result, err};

/// 目标恒为调用 Agent 自身；非 Agent 上下文直接拒绝（不静默回退到空 id）。
fn self_agent_id(ctx: &RequestContext) -> Result<String> {
    ctx.agent_id()
        .cloned()
        .ok_or_else(|| err!(InvalidRequest, "自切运行模式要求调用方是 Agent"))
}

fn outcome_response(outcome: RuntimeModeOutcome, agent_id: String) -> RuntimeModeResponse {
    RuntimeModeResponse {
        agent_id,
        mode: outcome.mode().as_str().to_string(),
        message: match &outcome {
            RuntimeModeOutcome::Entered => "已进入反射模式（快通道会话已启动）".to_string(),
            RuntimeModeOutcome::Exited => "已退出反射模式，回到常规模式".to_string(),
            RuntimeModeOutcome::Unchanged(mode) => {
                let label = if mode.as_str() == "reflex" {
                    "反射模式"
                } else {
                    "常规模式"
                };
                format!("Agent 已处于{label}")
            }
            // 工具自切不带显式上下文，不会产生该分支；兜底文案保持与 REST 一致。
            RuntimeModeOutcome::SwitchRequired(_) => {
                "Agent 已处于反射模式：请先退出当前会话，再重新进入目标任务".to_string()
            }
        },
        switch_required: None,
    }
}

mod enter {
    use super::*;
    use ai_orz_macros::register_handler_tool;

    /// 把调用 Agent 自己切进反射模式（幂等）。
    #[register_handler_tool(
        id = "enter_reflex",
        name = "Enter Reflex Mode",
        description = "Switch YOURSELF into reflex mode (fast channel). Takes no arguments: the target is always the calling agent, never another agent. Starts the persistent fast-channel session, binds a project/task context and loads existing artifacts. Idempotent: if already in reflex mode it reports Unchanged without creating a new session or task. Use it when you need continuous rapid reaction to incoming messages instead of one-shot deliberate thinking. Returns the resulting mode and a short message.",
        params = "common::api::SelfRuntimeModeRequest",
        neural,
        tags = "reflex"
    )]
    pub async fn self_enter_reflex(
        ctx: RequestContext,
        _params: SelfRuntimeModeRequest,
    ) -> Result<RuntimeModeResponse> {
        let agent_id = self_agent_id(&ctx)?;
        // 工具自切不带上下文：沿用「首次新建、重复幂等」语义。
        let outcome = domain()
            .enter_reflex(ctx, &agent_id, None, None, None)
            .await?;
        Ok(outcome_response(outcome, agent_id))
    }
}

mod exit {
    use super::*;
    use ai_orz_macros::register_handler_tool;

    /// 把调用 Agent 自己切回常规模式（幂等）。
    #[register_handler_tool(
        id = "exit_reflex",
        name = "Exit Reflex Mode",
        description = "Switch YOURSELF back to standard mode. Takes no arguments: the target is always the calling agent. Clears the reflex mode bit and stops the fast-channel session; ongoing deliberate thinking is NOT cancelled. Idempotent: if already in standard mode it reports Unchanged. On a real exit, a review guidance is enqueued for the asynchronous brain to consolidate artifacts, skills and ontology. Returns the resulting mode and a short message.",
        params = "common::api::SelfRuntimeModeRequest",
        neural,
        tags = "reflex"
    )]
    pub async fn self_exit_reflex(
        ctx: RequestContext,
        _params: SelfRuntimeModeRequest,
    ) -> Result<RuntimeModeResponse> {
        let agent_id = self_agent_id(&ctx)?;
        let outcome = domain().exit_reflex(ctx, &agent_id).await?;
        Ok(outcome_response(outcome, agent_id))
    }
}
