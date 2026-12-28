//! 思考输出投影效应器：轮次思考结果 → AOP 事件（`agent.think.output`）
//!
//! 专注浮层 / 实时订阅消费的是轮次级快照（推理摘要 + 助手输出预览），与旧
//! `think_round` 的 `publish_think_output` 同口径；流式增量（`ThinkDelta`）当前
//! AOP 没有对应协议，这里吸收不发布，保留给后续实时流式投影扩展。

use crate::models::events::think_output::think_output_event;
use crate::service::domain::runtime::soma::{Effector, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismAction;
use async_trait::async_trait;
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
        Ok(())
    }
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
