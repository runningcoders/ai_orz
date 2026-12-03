//! 沉睡沉淀生命周期：把 `RuntimeAwakening::settle_pending` 的编排收进协议实现
//!
//! 图编排主体仍在 `legacy_settle`（`prepare` 取一批 → `settle` 思考写 Trace →
//! 回环 → `finalize`），这里只负责入口装配与结果回收，与常规唤醒保持同构。

use async_trait::async_trait;
use std::sync::Arc;

use crate::enrich_ctx;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::legacy_settle::context::{SettleDeps, SettleInput};
use crate::service::domain::runtime::lifecycle::{AgentLifecycle, LifecycleSpec, LifecycleTurn};
use common::enums::ThinkingScene;
use common::error::{Result, err};

/// 沉睡沉淀的生命周期实现
pub(crate) struct SettleLifecycle {
    domain: Arc<RuntimeDomainImpl>,
    /// 单批条数上限提示（实际批量由上下文预算决定）
    settle_limit: usize,
    deps: Option<Arc<SettleDeps>>,
    settled_count: Option<usize>,
}

impl SettleLifecycle {
    pub(crate) fn new(domain: Arc<RuntimeDomainImpl>, settle_limit: usize) -> Self {
        Self {
            domain,
            settle_limit,
            deps: None,
            settled_count: None,
        }
    }

    /// 本次真正沉淀的条数（成功执行后必定有值）
    pub(crate) fn take_settled_count(&mut self) -> Option<usize> {
        self.settled_count.take()
    }
}

#[async_trait]
impl AgentLifecycle for SettleLifecycle {
    fn spec(&self) -> LifecycleSpec {
        LifecycleSpec {
            name: "settle",
            scene: ThinkingScene::Settle,
            streaming_inbox: false,
            context_compaction: false,
            artifact_emission: false,
        }
    }

    async fn prepare(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        // 补充 Agent 上下文到 ctx，后续调用链可复用
        let enriched = enrich_ctx!(&turn.ctx, turn.agent()?);
        turn.ctx = enriched;

        crate::log_info!(
            &turn.ctx,
            "settle_pending",
            "settle entered, agent_id={}, settle_limit={}, has_project={}",
            turn.agent()?.po.id,
            self.settle_limit,
            turn.options.project.is_some(),
        );

        let input = SettleInput {
            // 节点要调 impl 级方法（`run_think_loop` / `query_settled_reference`），
            // 必须拿到具体类型；trait 只给了引用，字段全是 Arc，克隆一份即可。
            //
            // ⚠️ 不能退化成取全局单例：跑的是**调用方手上那个实例**的依赖，
            // 否则测试注入的 stub DAL 会被单例顶掉。
            domain: Arc::clone(&self.domain),
            ctx: turn.ctx.clone(),
            agent: turn.agent()?.clone(),
            options: turn.options.clone(),
            // 独立沉淀无父 trace；每批自己的 trace 在 prepare 节点里创建
            trace_ids: Vec::new(),
            settle_limit: self.settle_limit,
        };
        self.deps = Some(super::super::legacy_settle::context::build_deps(input));
        Ok(())
    }

    async fn execute(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        let deps = self
            .deps
            .take()
            .ok_or_else(|| err!(Internal, "settle lifecycle: deps 未准备"))?;
        let outcome = super::super::legacy_settle::runner::run_legacy_settle(deps).await?;

        crate::log_info!(
            &turn.ctx,
            "settle_pending",
            "settle finished, agent_id={}, fingerprint={}, steps={}, batches={}, attempts={}, settled={}, blocked={:?}",
            outcome.agent_id,
            outcome.fingerprint,
            outcome.steps,
            outcome.batches,
            outcome.attempts,
            outcome.settled_count,
            outcome.blocked
        );

        self.settled_count = Some(outcome.settled_count);
        Ok(())
    }
}
