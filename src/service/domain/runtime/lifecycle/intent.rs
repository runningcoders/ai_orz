//! 意图识别生命周期：把 `RuntimeAwakening::analyze_input_intent` 收进协议实现
//!
//! 真正的思考小循环在 `intent_analyze.rs`（`analyze_input_intent_inner`），这里只
//! 负责 enrich 上下文、循环事件包裹与结果回收，与 awaken / settle 同构。

use async_trait::async_trait;
use std::sync::Arc;

use crate::enrich_ctx;
use crate::models::events::AgentLoopEvent;
use crate::models::intent_analysis::IntentAnalysis;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::intent_analyze::IntentPhaseInput;
use crate::service::domain::runtime::lifecycle::{AgentLifecycle, LifecycleSpec, LifecycleTurn};
use common::enums::ThinkingScene;
use common::error::{Error, Result};

/// 意图识别的生命周期实现
pub(crate) struct IntentLifecycle {
    domain: Arc<RuntimeDomainImpl>,
    result: Option<IntentAnalysis>,
}

impl IntentLifecycle {
    pub(crate) fn new(domain: Arc<RuntimeDomainImpl>) -> Self {
        Self {
            domain,
            result: None,
        }
    }

    /// 取走结构化意图结果（成功执行后必定有值）
    pub(crate) fn take_result(&mut self) -> Option<IntentAnalysis> {
        self.result.take()
    }
}

#[async_trait]
impl AgentLifecycle for IntentLifecycle {
    fn spec(&self) -> LifecycleSpec {
        LifecycleSpec {
            name: "intent",
            scene: ThinkingScene::IntentAnalyze,
            streaming_inbox: false,
            context_compaction: false,
            artifact_emission: false,
        }
    }

    async fn prepare(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        let enriched = enrich_ctx!(&turn.ctx, turn.agent()?);
        turn.ctx = enriched;
        turn.run_id = format!("intent-analyze-{}", turn.ctx.log_id);

        // 发布循环启动事件（与 awaken/settle 对齐，监控可区分 Phase 1）
        let _ = crate::pkg::aop::publish(
            &turn.ctx,
            AgentLoopEvent::started(&turn.agent()?.po.id, &turn.run_id, "intent-analyze", None),
        )
        .await;
        Ok(())
    }

    async fn execute(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        let result = self
            .domain
            .analyze_input_intent_inner(
                turn.ctx.clone(),
                turn.agent()?,
                turn.message()?,
                &turn.options,
                &turn.run_id,
                IntentPhaseInput {
                    revision: None,
                    seed: None,
                    extra_attachment_ids: &[],
                    strength: None,
                },
            )
            .await?;
        match result {
            crate::service::domain::runtime::intent_analyze::IntentOutcome::Analysis(ia) => {
                self.result = Some(ia);
                Ok(())
            }
            // 取消（T5）：本生命周期（RuntimeAwakening::analyze_input_intent，
            // 全库无真实调用方）仍按「未产出结论」上抛 Err —— 主链路
            // legacy_awaken 的 IntentNode 才是取消的收尾出口（走 EXIT_CANCELLED）。
            crate::service::domain::runtime::intent_analyze::IntentOutcome::Cancelled {
                total_rounds,
            } => Err(common::error::err!(
                Internal,
                "intent lifecycle cancelled by user before Final (total_rounds={total_rounds})"
            )),
        }
    }

    async fn finish(&mut self, turn: &LifecycleTurn, failure: Option<&Error>) -> Result<()> {
        let status = match failure {
            Some(e) => format!("failed: {}", e),
            None => "success".to_string(),
        };
        // 发布循环完成事件（成功/失败均发布，监控可追踪 Phase 1 耗时与状态）
        let _ = crate::pkg::aop::publish(
            &turn.ctx,
            AgentLoopEvent::finished(
                &turn.agent()?.po.id,
                &turn.run_id,
                "intent-analyze",
                &status,
                turn.elapsed_ms(),
                None,
            ),
        )
        .await;
        Ok(())
    }
}
