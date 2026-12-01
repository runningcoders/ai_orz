//! Runtime 运行模式切换（Domain 单点）
//!
//! `mode` 与 `state` 正交：这里翻状态位并调用 `ReflexHost` 启停常驻会话，
//! 不抢占 Busy、不取消正在跑的思考。会话由 `ReflexHost` 独占持有，handler 不碰；
//! 状态位与会话生命周期在这一个 Domain 入口里成对变更，避免前端看到模式却没循环。

use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::reflex::ReflexHost;
use crate::service::domain::runtime::RuntimeDomainImpl;
use common::enums::AgentRuntimeMode;
use common::error::{Result, err};

/// 模式切换结果（幂等：重复设置返回 `Unchanged` 而非错误）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeModeOutcome {
    Entered,
    Exited,
    Unchanged(AgentRuntimeMode),
}

impl RuntimeModeOutcome {
    /// 切换后的实际模式
    pub fn mode(&self) -> AgentRuntimeMode {
        match self {
            Self::Entered => AgentRuntimeMode::Reflex,
            Self::Exited => AgentRuntimeMode::Standard,
            Self::Unchanged(mode) => *mode,
        }
    }
}

impl RuntimeDomainImpl {
    /// 进入反射模式：存在性校验 → 确保会话 → 翻转正交状态位。
    ///
    /// 先起会话再翻 mode：任何时刻看到 `mode=Reflex` 都能指望 session 已存在，
    /// 窗口内先到的消息仍走常规链路（天然回退），不会投给一个不存在的会话。
    pub(crate) async fn enter_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        let started = ReflexHost::global().ensure_started(agent_id);
        let changed = AgentRuntimeStateManager::global().enter_reflex(agent_id);
        log_info!(
            &ctx,
            "enter_reflex",
            agent_id = %agent_id,
            changed = changed,
            started = started,
            "会话宿主已确保启动，反射模式状态位已设置"
        );

        Ok(if changed {
            RuntimeModeOutcome::Entered
        } else {
            RuntimeModeOutcome::Unchanged(AgentRuntimeMode::Reflex)
        })
    }

    /// 退出反射模式：先清状态位 → 再停会话，不取消慢通道思考。
    ///
    /// 清位在前形成**明确回退语义**：此后未消费的消息按 `mode=Standard` 走常规唤醒；
    /// 清位前已改道进 reflex 的信号不回放（快通道允许丢），丢弃由 output 事件留痕。
    pub(crate) async fn exit_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        let changed = AgentRuntimeStateManager::global().exit_reflex(agent_id);
        let stopped = ReflexHost::global().stop(agent_id).await;
        log_info!(
            &ctx,
            "exit_reflex",
            agent_id = %agent_id,
            changed = changed,
            stopped = stopped,
            "模式位已清除（后续消息回退常规唤醒），反射会话已停机"
        );

        Ok(if changed {
            RuntimeModeOutcome::Exited
        } else {
            RuntimeModeOutcome::Unchanged(AgentRuntimeMode::Standard)
        })
    }

    /// 与 `cancel_thinking` 同口径：只校验存在性，不设关系门。
    /// 静默接受拼错的 id 会让调用方以为切换成功，故必须显式 `NotFound`。
    async fn ensure_agent_exists(&self, ctx: &RequestContext, agent_id: &str) -> Result<()> {
        if self
            .agent_dal
            .find_by_id(ctx.clone(), agent_id)
            .await?
            .is_none()
        {
            return Err(err!(NotFound, "Agent {} 不存在", agent_id));
        }
        Ok(())
    }
}
