//! 思考输出投影效应器：轮次思考结果 → AOP 事件（`agent.think.output` + `agent.think.round`）
//!
//! 专注浮层 / 实时订阅消费的是轮次级快照（推理摘要 + 助手输出预览），与旧
//! `think_round` 的 `publish_think_output` 同口径；同时发布带 token 用量 / 耗时 /
//! 上下文阈值的 `ThinkRoundEvent` 供监控看板统计（与旧 `think_round` 节点同口径）。
//! 流式增量（`ThinkDelta`）当前 AOP 没有对应协议，这里吸收不发布，保留给后续
//! 实时流式投影扩展。

use crate::models::events::ThinkRoundEvent;
use crate::models::events::think_output::think_output_event;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::service::domain::runtime::soma::{Effector, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismAction;
use async_trait::async_trait;
use common::enums::AgentRuntimeMode;
use common::error::Result;

/// 新运行时无图编排，投影事件的 `graph_id` 使用稳定占位标识
const SOMA_GRAPH_ID: &str = "soma";

/// 轮次级思考输出投影效应器
pub struct ThinkOutputEffector;

impl ThinkOutputEffector {
    /// 创建投影效应器
    pub fn new() -> Self {
        Self
    }
}

impl Default for ThinkOutputEffector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Effector<OrganismAction> for ThinkOutputEffector {
    fn name(&self) -> &str {
        "think-output-effector"
    }

    fn supports(&self, action: &OrganismAction) -> bool {
        matches!(
            action,
            OrganismAction::ThinkRound { .. } | OrganismAction::ThinkDelta { .. }
        )
    }

    async fn execute(&self, run: &SomaRun, action: OrganismAction) -> Result<()> {
        let OrganismAction::ThinkRound {
            round,
            reasoning,
            content,
            thinking_intensity,
            tool_call_count,
            usage,
            duration_ms,
        } = action
        else {
            return Ok(());
        };
        let event = think_output_event(
            &run.agent_id,
            &run.scene,
            SOMA_GRAPH_ID,
            &run.run_id,
            round,
            reasoning,
            content,
            thinking_intensity,
        );
        crate::pkg::aop::publish(&run.ctx, event).await;
        // 轮级运行统计（监控看板 / 专注浮层水位）：与旧 `think_round` 同口径
        let threshold = AgentRuntimeStateManager::global()
            .lane_snapshot(&run.agent_id, AgentRuntimeMode::Standard)
            .map(|snap| snap.context_length_threshold)
            .unwrap_or(0);
        let stats = ThinkRoundEvent::new(
            &run.agent_id,
            &run.run_id,
            &run.scene,
            round,
            duration_ms,
            tool_call_count > 0,
            tool_call_count,
        )
        .with_model_usage(
            run.ctx.model_provider_id().cloned(),
            run.ctx.model_name().cloned(),
            &usage,
        )
        .with_context_threshold(threshold)
        .with_context(
            run.ctx.organization_id().cloned(),
            run.ctx.user_id().cloned(),
            run.ctx.task_id().cloned(),
            run.ctx.project_id().cloned(),
        );
        crate::pkg::aop::publish(&run.ctx, stats).await;
        Ok(())
    }
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
