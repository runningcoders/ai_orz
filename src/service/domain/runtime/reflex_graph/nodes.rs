//! 反射外层图的三个节点实现
//!
//! - `deliberate`：跑一次 `run_think_loop`，把结果（Final / Overflow）写进共享状态并产出信号
//! - `compact`：溢出时复用统一底座压缩 + 重建 prompt，更新累计轮次
//! - `archive`：Final 后 fire-and-forget 归档本轮完整 messages 为短期记忆
//!
//! 节点只做「调用 + 信号」，不认识 BusyGuard / 双通路状态机 / trace 口径——
//! 那些由 `ReflexLifecycle`（图外）持有。

use super::blueprint::{
    NODE_ARCHIVE, NODE_COMPACT, NODE_DELIBERATE, SIGNAL_FINAL, SIGNAL_OVERFLOW, SIGNAL_RESUME,
};
use super::deps::ReflexDeps;
use super::state::lock;
use crate::models::cortex_types::ChatMessage;
use crate::pkg::think_path::{
    ActivationBudget, NodeId, NodeOutcome, NodeSignal, PhaseId, ThinkBus, ThinkNode,
};
use crate::service::domain::runtime::compaction::CompactMode;
use crate::service::domain::runtime::thinking_strength::StrengthSlot;
use crate::service::domain::runtime::types::{ThinkLoopParams, ThinkLoopResult, WakeUsage};
use async_trait::async_trait;
use common::error::Result;
use std::sync::Arc;

/// 节点角色（共用一个实现，避免多份样板）
#[derive(Debug, Clone, Copy)]
enum Role {
    Deliberate,
    Compact,
    Archive,
}

#[derive(Debug)]
struct ReflexNode {
    id: NodeId,
    role: Role,
    deps: Arc<ReflexDeps>,
}

impl ReflexNode {
    fn new(id: &'static str, role: Role, deps: Arc<ReflexDeps>) -> Self {
        Self {
            id: NodeId::new(id),
            role,
            deps,
        }
    }
}

#[async_trait]
impl ThinkNode for ReflexNode {
    fn id(&self) -> NodeId {
        self.id.clone()
    }

    fn phase(&self) -> PhaseId {
        match self.role {
            Role::Deliberate => PhaseId::Deliberate,
            Role::Compact | Role::Archive => PhaseId::Consolidate,
        }
    }

    fn purpose(&self) -> &str {
        match self.role {
            Role::Deliberate => "跑一次 Reflex 思考循环并裁决去向",
            Role::Compact => "上下文溢出：压缩并重建 prompt",
            Role::Archive => "Final 后异步归档为短期记忆",
        }
    }

    fn budget(&self) -> ActivationBudget {
        match self.role {
            // 回环节点必须显式放开预算：默认只激活一次会让二次溢出无合法候选静默收尾
            Role::Deliberate => ActivationBudget {
                max_activations: super::blueprint::MAX_COMPACTIONS + 1,
                cooldown_steps: 0,
            },
            Role::Compact => ActivationBudget {
                max_activations: super::blueprint::MAX_COMPACTIONS,
                cooldown_steps: 0,
            },
            Role::Archive => ActivationBudget::default(),
        }
    }

    async fn run(&self, _bus: &mut ThinkBus) -> Result<NodeOutcome> {
        match self.role {
            Role::Deliberate => self.run_deliberate().await,
            Role::Compact => self.run_compact().await,
            Role::Archive => self.run_archive().await,
        }
    }
}

impl ReflexNode {
    /// 跑一次思考循环，按结果产出信号
    async fn run_deliberate(&self) -> Result<NodeOutcome> {
        let d = &self.deps;
        // 在作用域块内取出可变字段，guard 在块末即释放，绝不跨 await
        let (messages, start_round, usage) = {
            let mut state = lock(&d.runtime)?;
            (
                std::mem::take(&mut state.messages),
                state.start_round,
                Arc::clone(&state.usage),
            )
        };

        let mut params = ThinkLoopParams::new(
            d.ctx.clone(),
            &d.agent,
            common::enums::ThinkingScene::Reflex,
            &d.run_id,
            messages,
            &d.tool_descriptors,
        )
        .with_brain_dal(Arc::clone(&d.brain_dal))
        .with_monitoring(&d.think_runtime)
        .with_rounds(d.max_rounds, start_round)
        .with_usage(&usage);
        if let Some(inbox) = &d.inbox {
            params = params.with_reflex_inbox(inbox);
        }

        match d.domain.run_think_loop(params).await {
            Ok(ThinkLoopResult::Final {
                content, messages, ..
            }) => {
                let mut state = lock(&d.runtime)?;
                state.final_content = Some(content);
                state.messages = messages;
                state.outcome = Some(Ok(()));
                Ok(NodeSignal::Yield(SIGNAL_FINAL.to_string()).into())
            }
            Ok(ThinkLoopResult::ContextOverflow {
                messages,
                rounds_used,
                ..
            }) => {
                let mut state = lock(&d.runtime)?;
                state.messages = messages;
                state.start_round = rounds_used.max(WakeUsage::snapshot(&state.usage).rounds);
                Ok(NodeSignal::Yield(SIGNAL_OVERFLOW.to_string()).into())
            }
            Ok(_) => {
                crate::log_warn!(&d.ctx, "reflex", "reflex brain 未产出 Final");
                let mut state = lock(&d.runtime)?;
                state.outcome = Some(Err(common::error::err!(
                    Internal,
                    "reflex brain 未产出 Final"
                )));
                Ok(NodeSignal::Fail("reflex brain 未产出 Final".to_string()).into())
            }
            Err(e) => {
                crate::log_error!(&d.ctx, "reflex", "reflex brain 思考失败: {:?}", e);
                let mut state = lock(&d.runtime)?;
                state.outcome = Some(Err(e));
                Ok(NodeSignal::Fail("reflex brain 思考失败".to_string()).into())
            }
        }
    }

    /// 溢出压缩 + 重建 prompt，更新累计轮次后回 deliberate
    async fn run_compact(&self) -> Result<NodeOutcome> {
        let d = &self.deps;
        let overflowed = {
            let state = lock(&d.runtime)?;
            state.messages.clone()
        };
        let strength_slot = StrengthSlot::default();
        let summary = match d
            .domain
            .compact_context(
                d.ctx.clone(),
                &overflowed,
                &d.agent,
                &d.run_id,
                std::slice::from_ref(&d.run_id),
                CompactMode::Overflow,
                &strength_slot,
            )
            .await
        {
            Ok(outcome) => outcome.compacted_summary,
            Err(e) => {
                crate::log_warn!(&d.ctx, "reflex", "reflex compaction failed: {:?}", e);
                None
            }
        };
        let Some(summary) = summary else {
            crate::log_warn!(
                &d.ctx,
                "reflex",
                "reflex compaction produced no summary; stopping after context overflow"
            );
            let mut state = lock(&d.runtime)?;
            state.outcome = Some(Err(common::error::err!(
                Internal,
                "reflex brain 压缩未产出摘要"
            )));
            return Ok(NodeSignal::Fail("reflex brain 压缩未产出摘要".to_string()).into());
        };
        let fresh = d.assemble_messages(Some(&summary)).await?;
        let mut state = lock(&d.runtime)?;
        state.messages = fresh;
        let resume_round = state.start_round;
        crate::log_info!(
            &d.ctx,
            "reflex",
            "reflex context overflow: compacted, resume from round {}",
            resume_round
        );
        Ok(NodeSignal::Yield(SIGNAL_RESUME.to_string()).into())
    }

    /// Final 后异步 TurnArchive 归档（不阻塞 Final 回写）
    ///
    /// 归档产出只用于框架写入短期记忆（及留痕），不回填当前轮决策，所以
    /// fire-and-forget 即可；失败仅 warn，不影响 Final 已交付的事实。
    async fn run_archive(&self) -> Result<NodeOutcome> {
        let d = &self.deps;
        let messages: Vec<ChatMessage> = {
            let state = lock(&d.runtime)?;
            state.messages.clone()
        };
        let domain = Arc::clone(&d.domain);
        let ctx = d.ctx.clone();
        let agent = Arc::clone(&d.agent);
        let run_id = d.run_id.clone();
        tokio::spawn(async move {
            let result = domain
                .compact_context(
                    ctx.clone(),
                    &messages,
                    &agent,
                    &run_id,
                    std::slice::from_ref(&run_id),
                    CompactMode::TurnArchive,
                    &StrengthSlot::default(),
                )
                .await;
            if let Err(e) = result {
                crate::log_warn!(
                    &ctx,
                    "reflex",
                    "reflex turn-archive compaction failed: {:?}",
                    e
                );
            }
        });
        Ok(NodeSignal::Done.into())
    }
}

/// 按蓝图顺序构造节点池
pub(crate) fn build_nodes(deps: Arc<ReflexDeps>) -> Vec<Arc<dyn ThinkNode>> {
    vec![
        Arc::new(ReflexNode::new(
            NODE_DELIBERATE,
            Role::Deliberate,
            Arc::clone(&deps),
        )),
        Arc::new(ReflexNode::new(
            NODE_COMPACT,
            Role::Compact,
            Arc::clone(&deps),
        )),
        Arc::new(ReflexNode::new(NODE_ARCHIVE, Role::Archive, deps)),
    ]
}
