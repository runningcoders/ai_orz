//! 反射外层图的 `'static` 共享依赖容器
//!
//! 图节点由引擎以 `Arc<dyn ThinkNode>` 持有，不能借用 `LifecycleTurn`。因此这里
//! 把「图内会用到、且不可进 `ThinkBus`」的强类型数据一次性 clone 成 owned：
//! domain / ctx / agent / message / options / 工具集 / inbox / prompt 素材。
//! 与 `legacy_awaken::AwakenDeps` / `think_round::RoundDeps` 同一范式。

use super::state::ReflexRuntime;
use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ImagePart, ToolDescriptor};
use crate::models::message::Message;
use crate::models::prompt_builder::{ReflexPromptInput, ReflexPromptScene};
use crate::models::reflex_artifact::{REFLEX_ARTIFACT_FS_PATH, REFLEX_ARTIFACT_SOURCE_PATH};
use crate::models::skill::SkillPo;
use crate::pkg::request_context::RequestContext;
use crate::service::dal::brain::BrainDal;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::awakening::{
    PriorMessages, PromptBaseInput, fill_prompt_base,
};
use crate::service::domain::runtime::reflex_context_pack::ReflexContextPack;
use crate::service::domain::runtime::reflex_inbox::ReflexInbox;
use crate::service::domain::runtime::types::ThinkingOptions;
use common::error::Result;
use std::sync::{Arc, Mutex};

/// 重建 Reflex prompt 所需的素材快照（prepare 取数一次，回环复用）
#[derive(Debug, Clone)]
pub(crate) struct ReflexPromptSeed {
    pub(crate) pack: ReflexContextPack,
    pub(crate) artifact_index: String,
    pub(crate) skill_index: String,
    pub(crate) skills: Vec<SkillPo>,
}

/// 反射外层图的全部强类型依赖
pub(crate) struct ReflexDeps {
    pub(crate) domain: Arc<RuntimeDomainImpl>,
    pub(crate) ctx: RequestContext,
    pub(crate) agent: Arc<Agent>,
    pub(crate) message: Message,
    pub(crate) options: ThinkingOptions,
    pub(crate) run_id: String,
    pub(crate) tool_descriptors: Vec<ToolDescriptor>,
    pub(crate) think_runtime: Arc<crate::pkg::agent_runtime_state::AgentThinkRuntime>,
    pub(crate) brain_dal: Arc<dyn BrainDal>,
    pub(crate) inbox: Option<ReflexInbox>,
    pub(crate) max_rounds: usize,
    /// 反射场景元数据（prompt 拼装用）
    pub(crate) scene: ReflexPromptScene,
    pub(crate) guidance: String,
    pub(crate) project_id: String,
    pub(crate) task_id: String,
    pub(crate) images: Vec<ImagePart>,
    pub(crate) seed: ReflexPromptSeed,
    /// 跨节点可变状态
    pub(crate) runtime: Arc<Mutex<ReflexRuntime>>,
}

impl std::fmt::Debug for ReflexDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReflexDeps")
            .field("run_id", &self.run_id)
            .field("agent_id", &self.agent.po.id)
            .field("max_rounds", &self.max_rounds)
            .field("scene", &self.scene)
            .field("has_inbox", &self.inbox.is_some())
            .finish_non_exhaustive()
    }
}

impl ReflexDeps {
    /// 用素材 + 可选压缩摘要重建 Reflex 初始消息
    ///
    /// `compacted = None` 首轮；`Some(summary)` 溢出压缩后重跑——摘要经共享 builder
    /// 落进【上一轮工作压缩结果】区块，与 awaken 完全同口径。
    pub(crate) async fn assemble_messages(
        &self,
        compacted: Option<&str>,
    ) -> Result<Vec<ChatMessage>> {
        let seed = &self.seed;
        let mut builder = self.domain.prompt_builder(&self.agent);
        fill_prompt_base(
            builder.as_mut(),
            PromptBaseInput {
                ctx: &self.ctx,
                agent: &self.agent,
                message: &self.message,
                options: &self.options,
                trace_id: "reflex-guidance",
                memory_recall: &seed.pack.short_term_summaries,
                prior_messages: &PriorMessages {
                    scope: crate::models::prompt_builder::PriorMessageScope::Conversation,
                    items: seed.pack.recent_messages.clone(),
                    oldest_ts_ms: seed.pack.recent_oldest_ts_ms,
                },
                skills: &seed.skills,
                compacted,
                past_memories: &[],
                resource_lines: &[],
                vision_parts: &self.images,
            },
        )
        .await;
        let context_lines = seed.pack.render_lines();
        Ok(builder.build_reflex_initial_messages(ReflexPromptInput {
            scene: self.scene,
            guidance: &self.guidance,
            fs_path: REFLEX_ARTIFACT_FS_PATH,
            source_path: REFLEX_ARTIFACT_SOURCE_PATH,
            project_id: &self.project_id,
            task_id: &self.task_id,
            artifact_index: &seed.artifact_index,
            skill_index: &seed.skill_index,
            context_lines: &context_lines,
        }))
    }
}
