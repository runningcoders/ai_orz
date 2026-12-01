//! Runtime 运行模式切换（Domain 单点）
//!
//! `mode` 与 `state` 正交：这里只翻状态位，不创建反射 session、不抢占 Busy、
//! 不取消正在跑的思考。常驻循环本体在 `pkg::reflex::ReflexSession`，由调用方持有；
//! 首期刻意不在这里装配它，避免把「模式标记」与「会话生命周期」耦成一张全局表。

use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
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
    /// 进入反射模式：存在性校验 → 翻转正交状态位
    pub(crate) async fn enter_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        let changed = AgentRuntimeStateManager::global().enter_reflex(agent_id);
        log_info!(
            &ctx,
            "enter_reflex",
            agent_id = %agent_id,
            changed = changed,
            "反射模式状态位已设置（常驻循环由调用方持有，本期不在此启动）"
        );

        Ok(if changed {
            RuntimeModeOutcome::Entered
        } else {
            RuntimeModeOutcome::Unchanged(AgentRuntimeMode::Reflex)
        })
    }

    /// 退出反射模式：只清状态位，不取消慢通道思考
    pub(crate) async fn exit_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        let changed = AgentRuntimeStateManager::global().exit_reflex(agent_id);
        log_info!(
            &ctx,
            "exit_reflex",
            agent_id = %agent_id,
            changed = changed,
            "反射模式状态位已清除（不影响正在进行的 Busy 思考）"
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
