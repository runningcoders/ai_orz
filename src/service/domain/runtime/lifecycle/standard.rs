//! 常规唤醒生命周期：把 `RuntimeAwakening::awaken` 的编排收进协议实现
//!
//! 行为与原 `awaken` 逐字对齐：预生成 Trace → 装配 `legacy_awaken` 依赖 →
//! 跑图编排 → 映射为 [`AwakeningResult`]。忙状态 / 压缩回环 / 统计上报 /
//! 异常兜底仍由 `legacy_awaken` 内部负责，这里只是把「入参转换 + 结果映射」
//! 放进生命周期钩子，便于将来替换成别的唤醒实现。

use async_trait::async_trait;
use std::sync::Arc;

use crate::enrich_ctx;
use crate::models::memory::MemoryTrace;
use crate::service::domain::runtime::legacy_awaken::context::{AwakenDeps, AwakenInput};
use crate::service::domain::runtime::lifecycle::{AgentLifecycle, LifecycleSpec, LifecycleTurn};
use crate::service::domain::runtime::{AwakeningResult, RuntimeDomainImpl};
use common::enums::{MemoryRole, ThinkingScene};
use common::error::{Result, err};

/// 常规唤醒的生命周期实现
pub(crate) struct StandardLifecycle {
    domain: Arc<RuntimeDomainImpl>,
    /// `prepare` 装配的图编排依赖，`execute` 取出消费
    deps: Option<Arc<AwakenDeps>>,
    /// `execute` 产出的唤醒结果，由调用方在 runner 结束后取走
    outcome: Option<AwakeningResult>,
}

impl StandardLifecycle {
    pub(crate) fn new(domain: Arc<RuntimeDomainImpl>) -> Self {
        Self {
            domain,
            deps: None,
            outcome: None,
        }
    }

    /// 取走唤醒结果（成功执行后必定有值）
    pub(crate) fn take_outcome(&mut self) -> Option<AwakeningResult> {
        self.outcome.take()
    }
}

#[async_trait]
impl AgentLifecycle for StandardLifecycle {
    fn spec(&self) -> LifecycleSpec {
        LifecycleSpec {
            name: "standard",
            scene: ThinkingScene::Awaken,
            streaming_inbox: true,
            context_compaction: true,
            artifact_emission: true,
        }
    }

    async fn prepare(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        // 补充 Agent 上下文到 ctx，后续调用链可复用
        let enriched = enrich_ctx!(&turn.ctx, turn.agent()?);
        turn.ctx = enriched;

        crate::log_info!(
            &turn.ctx,
            "awaken",
            "awaken entered, agent_id={}, message_id={}, max_rounds={:?}, has_project={}, has_task={}, has_profile={}",
            turn.agent()?.po.id,
            turn.message()?.po.id,
            turn.options.max_thinking_rounds,
            turn.options.project.is_some(),
            turn.options.task.is_some(),
            turn.options.user_profile.is_some(),
        );

        // 预先构造 MemoryTrace 拿到 trace_id（input / output 由收尾节点回填）
        let trace = MemoryTrace::new(
            turn.agent()?.po.id.clone(),
            turn.ctx.log_id.clone(),
            turn.ctx.uid(),
            turn.ctx.organization_id.clone().unwrap_or_default(),
            MemoryRole::System,
            String::new(),
            turn.ctx.task_id().cloned(),
        );
        turn.run_id = trace.id.clone();
        crate::log_info!(
            &turn.ctx,
            "awaken",
            "trace prepared, agent_id={}, trace_id={}",
            turn.agent()?.po.id,
            trace.id
        );

        let input = AwakenInput {
            // 节点要调 impl 级方法（`run_think_loop` / `query_past_memories`），
            // 必须拿到具体类型；trait 只给了引用，字段全是 Arc，克隆一份即可。
            //
            // ⚠️ 不能退化成取全局单例：`awaken` 跑的必须是**调用方手上那个实例**
            // 的依赖，否则测试注入的 stub DAL 会被单例顶掉。
            domain: Arc::clone(&self.domain),
            ctx: turn.ctx.clone(),
            agent: turn.agent()?.clone(),
            message: turn.message()?.clone(),
            options: turn.options.clone(),
            trace,
            shadow: false, // 非影子：该落库落库、该发事件发事件
        };
        let deps = super::super::legacy_awaken::context::build_deps(input);
        crate::log_info!(
            &turn.ctx,
            "awaken",
            "deps built, agent_id={}, trace_id={}, tools={}, skills={}",
            turn.agent()?.po.id,
            deps.trace_id,
            turn.agent()?.tools().len(),
            turn.agent()?.skills().len(),
        );
        self.deps = Some(deps);
        Ok(())
    }

    async fn execute(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        let deps = self
            .deps
            .take()
            .ok_or_else(|| err!(Internal, "standard lifecycle: deps 未准备"))?;
        let outcome = super::super::legacy_awaken::runner::run_legacy_awaken(deps).await;
        match &outcome {
            Ok(o) => crate::log_info!(
                &turn.ctx,
                "awaken",
                "graph finished, agent_id={}, fingerprint={}, steps={}, exit={}",
                turn.agent()?.po.id,
                o.fingerprint,
                o.steps,
                o.exit
            ),
            Err(e) => crate::log_error!(
                &turn.ctx,
                "awaken",
                "graph failed, agent_id={}, error={}",
                turn.agent()?.po.id,
                e
            ),
        }
        let outcome = outcome?;

        // 路径指纹：排查「这次为什么走到这条分支」成本最低的线索。
        // 一次唤醒可能经历 prepare#1>deliberate#1>compact#1>prepare#2>…，
        // 单看 exit_reason 看不出回环走了几次。
        crate::log_info!(
            &turn.ctx,
            "awaken",
            "think path finished: {} steps={} exit={}",
            outcome.fingerprint,
            outcome.steps,
            outcome.exit
        );

        self.outcome = Some(AwakeningResult {
            agent_id: outcome.agent_id,
            trace_ids: outcome.trace_ids,
            raw_input: outcome.raw_input,
            raw_output: outcome.raw_output,
            injected_ids: outcome.injected_ids,
            collected: outcome.collected,
            cancelled: outcome.exit == super::super::legacy_awaken::nodes::EXIT_CANCELLED,
        });
        Ok(())
    }
}
