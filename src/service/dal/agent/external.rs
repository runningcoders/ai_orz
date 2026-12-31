//! ExternalAgentDal —— 外部 Agent 的 DAL 入口
//!
//! 组织管理与普通 Agent 共用 [`AgentDal`]（委托复用）；差异集中在两处：
//! 1. `prompt_builder()` 返回 [`ExternalPromptBuilder`]：独立拼装外包任务书，
//!    一次性给足人设 / 项目 / 任务完整要求 / 消息 / 记忆 / 知识与明确路径，
//!    不复用内部 Builder 的「索引 + 工具引导」；
//! 2. `session()` 返回 `ExternalSessionDao`（`dao/agent_runtime`）：表达一次性派单
//!    出站会话，协议转换下沉 `pkg::external_agent`。
//!
//! 外部 Agent 不装配 `Brain`、不参与 `run_think_loop`、不共享我们的工具面。

use crate::models::agent::Agent;
use crate::models::brain::Brain;
use crate::pkg::RequestContext;
use crate::service::dao::agent::{AgentQuery, AgentSearch};
use common::enums::VectorRebuildMode;
use common::error::Result;
use common::models::{AgentStats, ModelCallStats, StatsFetchOptions};
use std::sync::Arc;

use super::{AgentDal, AgentFetchOptions, ExternalPromptBuilder};
use crate::service::dao::agent_runtime::ExternalSessionDao;

/// 外部 Agent 派生 Dal
pub struct ExternalAgentDal {
    base: Arc<dyn AgentDal>,
    session: ExternalSessionDao,
}

impl ExternalAgentDal {
    pub fn new(base: Arc<dyn AgentDal>) -> Self {
        Self {
            base,
            session: ExternalSessionDao::new(),
        }
    }

    /// 取一次性派单出站会话 DAO
    pub fn session(&self) -> &ExternalSessionDao {
        &self.session
    }
}

#[async_trait::async_trait]
impl AgentDal for ExternalAgentDal {
    async fn create(&self, ctx: RequestContext, agent: &Agent) -> Result<()> {
        self.base.create(ctx, agent).await
    }

    async fn find_by_id(&self, ctx: RequestContext, id: &str) -> Result<Option<Agent>> {
        self.base.find_by_id(ctx, id).await
    }

    async fn get_agent(
        &self,
        ctx: RequestContext,
        id: &str,
        options: AgentFetchOptions,
    ) -> Result<Option<Agent>> {
        self.base.get_agent(ctx, id, options).await
    }

    async fn query(
        &self,
        ctx: RequestContext,
        query: AgentQuery,
    ) -> Result<common::api::PagedResult<Agent>> {
        self.base.query(ctx, query).await
    }

    async fn count(&self, ctx: RequestContext, query: AgentQuery) -> Result<u64> {
        self.base.count(ctx, query).await
    }

    async fn find_all(&self, ctx: RequestContext) -> Result<Vec<Agent>> {
        self.base.find_all(ctx).await
    }

    async fn search(
        &self,
        ctx: RequestContext,
        search: AgentSearch,
    ) -> Result<common::api::PagedResult<Agent>> {
        self.base.search(ctx, search).await
    }

    async fn update(&self, ctx: RequestContext, agent: &Agent) -> Result<()> {
        self.base.update(ctx, agent).await
    }

    async fn delete(&self, ctx: RequestContext, agent: &Agent) -> Result<()> {
        self.base.delete(ctx, agent).await
    }

    async fn wake_brain(&self, ctx: RequestContext, agent: &mut Agent, brain: Brain) -> Result<()> {
        self.base.wake_brain(ctx, agent, brain).await
    }

    async fn get_stats(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        options: StatsFetchOptions,
    ) -> Result<AgentStats> {
        self.base.get_stats(ctx, agent_id, options).await
    }

    async fn get_model_call_stats(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        options: StatsFetchOptions,
    ) -> Result<ModelCallStats> {
        self.base.get_model_call_stats(ctx, agent_id, options).await
    }

    async fn rebuild_vectors(
        &self,
        ctx: RequestContext,
        progress: &crate::pkg::background_task::TaskProgressCounter,
        mode: VectorRebuildMode,
    ) -> Result<()> {
        self.base.rebuild_vectors(ctx, progress, mode).await
    }

    /// 外包模式：独立任务书构建器（全量上下文 + 目录契约，无内部工具引导）
    fn prompt_builder(&self) -> Box<dyn crate::models::prompt_builder::PromptBuilder> {
        Box::new(ExternalPromptBuilder::new())
    }
}
