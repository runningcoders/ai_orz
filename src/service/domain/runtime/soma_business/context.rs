//! 真实思考上下文：按 Agent + 消息装配首轮对话，复用提示词基础设施
//!
//! 装配复用既有提示词唯一入口（[`fill_prompt_base`]）：System / 技能 / 工作空间 /
//! 项目 / 任务 / 用户画像 / 本体词表 / 记忆召回 / 前序消息 / 资源与视觉 / 当前消息
//! 全局收在这一处，本模块只负责把「取数 → 业务上下文 → 提示词」串起来，不重复拼装。
//!
//! 项目 / 任务 / 画像 / 动态指引由 [`TurnContextProvider`] 按消息解析：消费层已有
//! 完整策略（回复义务、协作压力、画像归属），迁移期通过端口注入；未注入时退化为
//! 只有消息与记忆的极简上下文。
//!
//! [`fill_prompt_base`]: crate::service::domain::runtime::awakening::fill_prompt_base

use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ToolDescriptor};
use crate::models::message::Message;
use crate::models::project::Project;
use crate::models::prompt_builder::PromptBuilder;
use crate::models::skill::SkillPo;
use crate::models::task::Task;
use crate::models::user::UserPo;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::awakening::{
    PromptBaseInput, build_scene_tool_descriptors, fetch_message_business_blocks, fill_prompt_base,
};
use crate::service::domain::runtime::soma::SomaRun;
use crate::service::domain::runtime::soma_business::OrganismHost;
use crate::service::domain::runtime::soma_business::ThinkContext;
use crate::service::domain::runtime::soma_business::think::CompactedTurn;
use crate::service::domain::runtime::soma_business::vision_frame::{
    describe_frames, frames_to_image_parts,
};
use crate::service::domain::runtime::types::{ThinkingOptions, config_resolve};
use crate::service::domain::runtime::{RuntimeDomainImpl, RuntimeMemoryContext};
use async_trait::async_trait;
use common::enums::ThinkingScene;
use common::error::Result;
use std::sync::Arc;

/// 一条消息对应的业务上下文（项目 / 任务 / 画像 / 动态指引）
#[derive(Debug, Clone, Default)]
pub struct TurnContext {
    /// 消息关联的项目实体
    pub project: Option<Project>,
    /// 消息关联的任务实体
    pub task: Option<Task>,
    /// 消息发送者画像（仅用户来源时注入）
    pub user_profile: Option<UserPo>,
    /// 本轮动态指引行（回复义务 + 协作压力，渲染为 append-only 尾部区块）
    pub turn_guidance_lines: Vec<String>,
    /// 本轮工作归属用户（消息 / 任务 / 项目 root_user_id 推导）
    pub root_user_id: Option<String>,
}

impl TurnContext {
    /// 把回合补充上下文合到 Run 基准上下文上（只补缺，不覆盖已有值）
    ///
    /// 组织优先取画像用户所属组织（消息行缺组织时的历史兜底），归属用户取
    /// `root_user_id` 推导结果。提示词 / 记忆召回据此拿到完整上下文。
    fn enrich_ctx(&self, base: &RequestContext) -> RequestContext {
        let mut builder = base.to_builder();
        if base.organization_id().is_none()
            && let Some(org_id) = self
                .user_profile
                .as_ref()
                .map(|user| user.organization_id.as_str())
                .filter(|org| !org.is_empty())
        {
            builder = builder.organization_id(org_id.to_string());
        }
        if base.user_id().is_none()
            && let Some(root_user_id) = self.root_user_id.as_deref().filter(|id| !id.is_empty())
        {
            builder = builder.user_id(root_user_id.to_string());
        }
        builder.build()
    }
}

/// 按消息解析业务上下文的端口（由装配方实现；失败不应阻断思考）
#[async_trait]
pub trait TurnContextProvider: Send + Sync + 'static {
    /// 解析一条消息的业务上下文
    async fn resolve(&self, run: &SomaRun, message: &Message) -> Result<TurnContext>;
}

/// 缺省实现：不注入任何业务上下文（只有消息 / 记忆 / 前序）
pub struct EmptyTurnContext;

#[async_trait]
impl TurnContextProvider for EmptyTurnContext {
    async fn resolve(&self, _run: &SomaRun, _message: &Message) -> Result<TurnContext> {
        Ok(TurnContext::default())
    }
}

/// 上下文取数端口（PromptBuilder 工厂 + 语义记忆召回）
#[async_trait]
pub trait PromptSource: Send + Sync + 'static {
    /// 按 Agent 类型创建提示词构建器
    fn prompt_builder(&self, agent: &Agent) -> Box<dyn PromptBuilder>;

    /// 按当前消息 + 前序消息语义召回短期记忆摘要
    async fn recall_memories(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        message: &Message,
        prior: &[String],
        top_k: usize,
    ) -> Vec<String>;
}

/// Runtime Domain 实现：复用既有 PromptBuilder 工厂与记忆召回口径
#[async_trait]
impl PromptSource for RuntimeDomainImpl {
    fn prompt_builder(&self, agent: &Agent) -> Box<dyn PromptBuilder> {
        RuntimeDomainImpl::prompt_builder(self, agent)
    }

    async fn recall_memories(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        message: &Message,
        prior: &[String],
        top_k: usize,
    ) -> Vec<String> {
        <RuntimeDomainImpl as RuntimeMemoryContext>::recall_message_memories(
            self, ctx, agent_id, message, prior, top_k,
        )
        .await
    }
}

/// 真实思考上下文（慢通路 `ThinkContext` 实现）
///
/// 按 Agent 绑定一次、跨 Run 复用：工具与技能清单在装配时快照，提示词按消息实时装配。
pub struct RuntimeThinkContext {
    prompt: Arc<dyn PromptSource>,
    agent: Arc<Agent>,
    turn: Arc<dyn TurnContextProvider>,
    tools: Vec<ToolDescriptor>,
    skills: Vec<SkillPo>,
}

impl RuntimeThinkContext {
    /// 创建上下文（不注入业务上下文，等价于只带消息的极简装配）
    pub fn new(prompt: Arc<dyn PromptSource>, agent: Agent) -> Self {
        Self::with_turn_context(prompt, agent, Arc::new(EmptyTurnContext))
    }

    /// 创建上下文并注入业务上下文解析端口
    pub fn with_turn_context(
        prompt: Arc<dyn PromptSource>,
        agent: Agent,
        turn: Arc<dyn TurnContextProvider>,
    ) -> Self {
        let tools = build_scene_tool_descriptors(&agent, ThinkingScene::Awaken);
        let skills = agent.skills.iter().map(|skill| skill.po.clone()).collect();
        Self {
            prompt,
            agent: Arc::new(agent),
            turn,
            tools,
            skills,
        }
    }
}

#[async_trait]
impl ThinkContext for RuntimeThinkContext {
    fn tools(&self) -> Vec<ToolDescriptor> {
        self.tools.clone()
    }

    async fn open(
        &self,
        run: &SomaRun,
        message: &Message,
        compacted: Option<&CompactedTurn>,
    ) -> Result<Vec<ChatMessage>> {
        let agent = self.agent.as_ref();
        let turn = match self.turn.resolve(run, message).await {
            Ok(turn) => turn,
            Err(e) => {
                crate::log_warn!(
                    &run.ctx,
                    "soma.think",
                    agent_id = %agent.po.id,
                    run_id = %run.run_id,
                    error = %e,
                    "解析轮次业务上下文失败，退化为极简上下文"
                );
                TurnContext::default()
            }
        };
        let ctx = turn.enrich_ctx(&run.ctx);
        let mut options = ThinkingOptions::new()
            .with_max_thinking_rounds(config_resolve::max_thinking_rounds(agent));
        if let Some(project) = turn.project {
            options = options.with_project(project);
        }
        if let Some(task) = turn.task {
            options = options.with_task(task);
        }
        if let Some(user) = turn.user_profile {
            options = options.with_user_profile(user);
        }
        if !turn.turn_guidance_lines.is_empty() {
            options = options.with_turn_guidance_lines(turn.turn_guidance_lines);
        }
        let prior_limit = config_resolve::prior_messages_limit(agent);
        let mut blocks =
            fetch_message_business_blocks(&ctx, &agent.po.id, message, &[], prior_limit).await;
        // 视觉帧直注（今天的兼容实现：把帧当图片信号传入大脑）：
        // 通话帧槽 → ImagePart，复用 `image_part_admission` 做准入（mime 白名单 / 10MB / 4 张）。
        // 槽空 → 零注入、零额外 token，行为与现状一致。快照在装配开始前 clone 一次，
        // 本轮不因中途新帧而变（帧槽是 latest-wins 状态流）。
        if let Some(slot) = OrganismHost::global().current_voice_slot(&agent.po.id) {
            let frames = slot.vision_frames().snapshot();
            if !frames.is_empty() {
                let parts = frames_to_image_parts(&frames, blocks.vision_parts.len());
                if !parts.is_empty() {
                    slot.stats().add_vision_injected(parts.len());
                    // 资源行只记张数 + 来源 + 字节数，base64 不进 trace / 提示词
                    blocks.resource_lines.push(describe_frames(&frames));
                    blocks.vision_parts.extend(parts);
                }
            }
        }
        let recalled = self
            .prompt
            .recall_memories(
                ctx.clone(),
                &agent.po.id,
                message,
                &blocks.prior.items,
                config_resolve::memory_recall_top_k(agent),
            )
            .await;
        let mut builder = self.prompt.prompt_builder(agent);
        fill_prompt_base(
            &mut *builder,
            PromptBaseInput {
                ctx: &ctx,
                agent,
                message,
                options: &options,
                trace_id: &run.run_id,
                memory_recall: &recalled,
                prior_messages: &blocks.prior,
                skills: &self.skills,
                compacted: compacted.map(|c| c.summary.as_str()),
                past_memories: compacted.map(|c| c.past_memories.as_slice()).unwrap_or(&[]),
                resource_lines: &blocks.resource_lines,
                vision_parts: &blocks.vision_parts,
            },
        )
        .await;
        Ok(builder.build_initial_messages())
    }

    async fn render(&self, run: &SomaRun, message: &Message) -> ChatMessage {
        // 历史 / 系统消息零图像 part（与 `open` 的 token 裁剪口径一致）
        if message.from_role() != common::enums::MessageRole::User {
            return ChatMessage::user(message.content().to_string());
        }
        let att_ids = message.attachment_ref_ids();
        // 视觉帧快照：装配开始前 clone 一次（不跨 await 持锁），本轮不因中途新帧而变
        let slot = run
            .ctx
            .agent_id()
            .and_then(|agent_id| OrganismHost::global().current_voice_slot(agent_id));
        let frames = slot
            .as_ref()
            .map(|slot| slot.vision_frames().snapshot())
            .unwrap_or_default();
        // 无附件且无视觉帧 → 逐字纯文本（槽空 = 零注入零额外 token）
        if att_ids.is_empty() && frames.is_empty() {
            return ChatMessage::user(message.content().to_string());
        }
        // 与首轮装配同源：4 张上限 / 10MB / 视觉白名单，超限降级成文本资源行；
        // 非图片附件（PDF / 文本等）只进资源行文本，不能静默消失。
        let (mut images, resource_lines) = if att_ids.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            crate::service::domain::runtime::awakening::resolve_injected_images(&run.ctx, &att_ids)
                .await
        };
        let mut text = message.content().to_string();
        if !resource_lines.is_empty() {
            text.push_str("\n\n");
            text.push_str(&resource_lines.join("\n"));
        }
        if !frames.is_empty() {
            // 附件图片先、视觉帧后，共享同一个 4 张预算（image_part_admission 内部判）
            let parts = frames_to_image_parts(&frames, images.len());
            if !parts.is_empty() {
                if let Some(slot) = slot.as_ref() {
                    slot.stats().add_vision_injected(parts.len());
                }
                text.push_str("\n\n");
                text.push_str(&describe_frames(&frames));
                images.extend(parts);
            }
        }
        if images.is_empty() {
            ChatMessage::user(text)
        } else {
            ChatMessage::user_multimodal(text, images)
        }
    }
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
