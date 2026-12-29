//! 反射旁路大脑（Reflex Guidance）的 Soma 实现
//!
//! 由旧 `reflex_graph` 外层图迁移而来，按 Soma 的模型重新组织：
//! - **信号触发**：一次旁路思考由 [`OrganismSignal::ReflexGuidance`] 唤醒
//!   `Lane::ReflexBrain` 通路，Final 正文经调用方完成句柄回传；
//! - **组件自治**：会话自己持有对话 / 工具等待集合 / 累计轮次，循环语义如下：
//!   ```text
//!   每轮：drain 增量指导 → 一轮思考 →（工具调用）→ 溢出则压缩重建 → 下一轮
//!                                        └（Final）→ 异步 TurnArchive → 返回正文
//!   ```
//! - **中枢策略**：工具经中枢 `ToolPort` 派发，轮次输出经 `ThinkOutputEffector`
//!   投影，运行态经 `ThinkRuntimeObserver` 上报，轨迹经 `SomaTraceObserver` 写穿。
//!
//! 溢出压缩次数上限沿用旧蓝图的 [`MAX_COMPACTIONS`]（4 次），超过即失败，避免
//! 模型/协议异常时无限烧 token。

use super::round_runner::{RoundTurn, run_round};
use super::trace_base_path;
use super::{
    AgentTools, BrainDalChannel, NeuralBrain, OrganismAction, OrganismRouter, OrganismSignal,
    RuntimeToolPort, ThinkBrain, ThinkOutputEffector, ThinkRuntimeObserver, ToolRunner,
};
use crate::models::agent::Agent;
use crate::models::cortex_types::{
    ChatMessage, ImagePart, ModelCallOptions, ToolCallRequest, ToolDescriptor,
};
use crate::models::message::Message;
use crate::models::prompt_builder::{PriorMessageScope, ReflexPromptInput, ReflexPromptScene};
use crate::models::reflex_artifact::{REFLEX_ARTIFACT_FS_PATH, REFLEX_ARTIFACT_SOURCE_PATH};
use crate::models::skill::SkillPo;
use crate::models::tool::Tool;
use crate::pkg::request_context::RequestContext;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::awakening::{
    PriorMessages, PromptBaseInput, fill_prompt_base,
};
use crate::service::domain::runtime::compaction::CompactMode;
use crate::service::domain::runtime::reflex_context_pack::ReflexContextPack;
use crate::service::domain::runtime::reflex_inbox::ReflexInbox;
use crate::service::domain::runtime::soma::{
    CancelToken, Lane, Processor, RunContext, Session, Soma, SomaRun, SomaSystem,
    SomaTraceObserver, SubmitOutcome,
};
use crate::service::domain::runtime::thinking_strength::{
    StrengthSlot, strength_base, strength_fallback,
};
use crate::service::domain::runtime::types::ThinkingOptions;
use async_trait::async_trait;
use common::enums::ThinkingScene;
use common::error::{Result, err};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// 溢出压缩回环次数上限（终止性护栏）
pub(crate) const MAX_COMPACTIONS: usize = 4;

/// 重建 Reflex prompt 所需的素材快照（prepare 取数一次，回环复用）
#[derive(Debug, Clone)]
pub(crate) struct ReflexPromptSeed {
    pub(crate) pack: ReflexContextPack,
    pub(crate) artifact_index: String,
    pub(crate) skill_index: String,
    pub(crate) skills: Vec<SkillPo>,
}

/// 一次旁路思考的执行输入（由 `reflex_guidance` 的领域编排装配）
pub(crate) struct ReflexBrainInput {
    pub domain: Arc<RuntimeDomainImpl>,
    pub ctx: RequestContext,
    pub agent: Arc<Agent>,
    pub message: Message,
    pub options: ThinkingOptions,
    pub run_id: String,
    pub tool_descriptors: Vec<ToolDescriptor>,
    /// 与 `tool_descriptors` 同源的实体清单（供工具端口解析）
    pub tools: Vec<Tool>,
    pub inbox: Option<ReflexInbox>,
    pub max_rounds: usize,
    pub scene: ReflexPromptScene,
    pub guidance: String,
    pub project_id: String,
    pub task_id: String,
    pub images: Vec<ImagePart>,
    pub seed: ReflexPromptSeed,
}

/// 旁路思考完成句柄槽：调用方取走 `Sender` 后在此回传 Final 正文（或错误）
type CompletionSlot = Arc<Mutex<Option<oneshot::Sender<Result<Option<String>>>>>>;

/// 旁路思考请求信号载荷（携带调用方完成句柄）
pub struct ReflexGuidanceRequest {
    completion: CompletionSlot,
}

impl std::fmt::Debug for ReflexGuidanceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReflexGuidanceRequest")
    }
}

impl ReflexGuidanceRequest {
    fn channel() -> (Arc<Self>, oneshot::Receiver<Result<Option<String>>>) {
        let (tx, rx) = oneshot::channel();
        (
            Arc::new(Self {
                completion: Arc::new(Mutex::new(Some(tx))),
            }),
            rx,
        )
    }

    fn complete(&self, result: Result<Option<String>>) {
        let sender = self
            .completion
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(tx) = sender {
            let _ = tx.send(result);
        }
    }
}

/// 入口：跑一次反射旁路思考，返回 Final 正文
pub(crate) async fn run_guidance(input: ReflexBrainInput) -> Result<Option<String>> {
    let agent_id = input.agent.po.id.clone();
    let brain_entity = input
        .agent
        .brain
        .clone()
        .ok_or_else(|| err!(Conflict, "Agent {agent_id} 大脑尚未装配"))?;
    let channel = Arc::new(BrainDalChannel::new(
        crate::service::dal::brain::dal(),
        brain_entity,
    ));
    let brain: Arc<dyn ThinkBrain> = Arc::new(NeuralBrain::new(channel));
    run_guidance_with_brain(input, brain).await
}

/// 入口（可注入大脑端口，测试用）
pub(crate) async fn run_guidance_with_brain(
    input: ReflexBrainInput,
    brain: Arc<dyn ThinkBrain>,
) -> Result<Option<String>> {
    let ReflexBrainInput {
        domain,
        ctx,
        agent,
        message,
        options,
        run_id,
        tool_descriptors,
        tools,
        inbox,
        max_rounds,
        scene,
        guidance,
        project_id,
        task_id,
        images,
        seed,
    } = input;
    let agent_id = agent.po.id.clone();
    let context_threshold =
        crate::service::domain::runtime::awakening::context_overflow_threshold(&agent).unwrap_or(0);
    let call_options = reflex_call_options(&agent);
    let skills = seed.skills.clone();
    let prompt_ctx = Arc::new(ReflexPromptContext {
        domain: Arc::clone(&domain),
        ctx: ctx.clone(),
        agent: Arc::clone(&agent),
        message,
        options: options.clone(),
        scene,
        guidance: guidance.clone(),
        project_id: project_id.clone(),
        task_id: task_id.clone(),
        images,
        seed: seed.clone(),
    });

    let processor = ReflexBrainProcessor {
        domain: Arc::clone(&domain),
        agent: Arc::clone(&agent),
        brain: Arc::clone(&brain),
        options: call_options,
        tool_descriptors,
        inbox,
        max_rounds,
        context_threshold,
        run_id: run_id.clone(),
        prompt_ctx,
        skills,
    };
    let runner: Arc<dyn ToolRunner> = domain.clone();
    let tool_port = Arc::new(RuntimeToolPort::new(
        Arc::new(AgentTools::new(tools)),
        runner,
    ));
    let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(Lane::ReflexBrain, Arc::new(processor))
        .tool(tool_port)
        .effector(Arc::new(ThinkOutputEffector::new()))
        .observer(Arc::new(ThinkRuntimeObserver::new(
            max_rounds,
            context_threshold,
        )));
    if let Some(base) = trace_base_path() {
        builder = builder.observer(Arc::new(SomaTraceObserver::new(base)));
    }
    let soma = Arc::new(builder.build()?);
    let system = SomaSystem::start(agent_id.clone(), "reflex", ctx.clone(), soma)?;

    let (request, rx) = ReflexGuidanceRequest::channel();
    match system.submit(OrganismSignal::ReflexGuidance {
        request: Arc::clone(&request),
    }) {
        SubmitOutcome::Woken(Lane::ReflexBrain) => {}
        other => {
            system.shutdown();
            return Err(err!(
                Conflict,
                "Agent {agent_id} 反射旁路信号未能进入有机体: {other:?}"
            ));
        }
    }

    let result = match rx.await {
        Ok(result) => result,
        Err(_) => Err(err!(
            Internal,
            "Agent {agent_id} 反射旁路运行未返回结果（实例已关闭）"
        )),
    };
    system.shutdown();
    result
}

/// 反射场景的模型调用参数（思考强度按 Reflex 场景偏移计算）
fn reflex_call_options(agent: &Agent) -> ModelCallOptions {
    let thinking_intensity = agent.brain.as_ref().and_then(|brain| {
        brain
            .model_provider()
            .and_then(|po| po.thinking_intensity())
            .map(|_| {
                strength_fallback(
                    strength_base(brain),
                    ThinkingScene::Reflex.thinking_intensity_offset(),
                    0,
                )
            })
    });
    ModelCallOptions { thinking_intensity }
}

// ==================== Prompt 上下文装配 ====================

/// 重建 Reflex prompt 的素材上下文（与旧 `ReflexDeps::assemble_messages` 同口径）
struct ReflexPromptContext {
    domain: Arc<RuntimeDomainImpl>,
    ctx: RequestContext,
    agent: Arc<Agent>,
    message: Message,
    options: ThinkingOptions,
    scene: ReflexPromptScene,
    guidance: String,
    project_id: String,
    task_id: String,
    images: Vec<ImagePart>,
    seed: ReflexPromptSeed,
}

impl ReflexPromptContext {
    async fn assemble_messages(&self, compacted: Option<&str>) -> Result<Vec<ChatMessage>> {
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
                    scope: PriorMessageScope::Conversation,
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

// ==================== 通路处理器 / 会话 ====================

struct ReflexBrainProcessor {
    domain: Arc<RuntimeDomainImpl>,
    agent: Arc<Agent>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    tool_descriptors: Vec<ToolDescriptor>,
    inbox: Option<ReflexInbox>,
    max_rounds: usize,
    context_threshold: u64,
    run_id: String,
    prompt_ctx: Arc<ReflexPromptContext>,
    skills: Vec<SkillPo>,
}

impl Processor<OrganismSignal, OrganismAction> for ReflexBrainProcessor {
    fn name(&self) -> &str {
        "reflex-brain-processor"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        Ok(Box::new(ReflexBrainSession {
            domain: Arc::clone(&self.domain),
            agent: Arc::clone(&self.agent),
            brain: Arc::clone(&self.brain),
            options: self.options.clone(),
            tool_descriptors: self.tool_descriptors.clone(),
            inbox: self.inbox.clone(),
            max_rounds: self.max_rounds,
            context_threshold: self.context_threshold,
            run_id: self.run_id.clone(),
            prompt_ctx: Arc::clone(&self.prompt_ctx),
            messages: Vec::new(),
            awaiting: HashSet::new(),
            last_input_tokens: 0,
            _skills: self.skills.clone(),
        }))
    }
}

struct ReflexBrainSession {
    domain: Arc<RuntimeDomainImpl>,
    agent: Arc<Agent>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    tool_descriptors: Vec<ToolDescriptor>,
    inbox: Option<ReflexInbox>,
    max_rounds: usize,
    context_threshold: u64,
    run_id: String,
    prompt_ctx: Arc<ReflexPromptContext>,
    messages: Vec<ChatMessage>,
    awaiting: HashSet<String>,
    last_input_tokens: u64,
    _skills: Vec<SkillPo>,
}

impl ReflexBrainSession {
    async fn run_brain(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<Option<String>> {
        self.messages = self.prompt_ctx.assemble_messages(None).await?;
        self.awaiting.clear();
        self.last_input_tokens = 0;
        let mut rounds = 0usize;
        let mut compactions = 0usize;
        loop {
            if cancel.is_cancelled() {
                return Err(err!(Internal, "reflex brain 未产出 Final"));
            }
            if rounds >= self.max_rounds {
                crate::log_warn!(&run.ctx, "soma.reflex", "reflex brain 未产出 Final");
                return Err(err!(Internal, "reflex brain 未产出 Final"));
            }
            if let Some(inbox) = &self.inbox {
                let pending = match inbox.drain(&run.ctx).await {
                    Ok(pending) => pending,
                    Err(e) => {
                        crate::log_warn!(
                            &run.ctx,
                            "soma.reflex",
                            "drain 反射增量指导失败，本轮跳过注入: {}",
                            e
                        );
                        Vec::new()
                    }
                };
                if !pending.is_empty() {
                    crate::log_info!(
                        &run.ctx,
                        "soma.reflex",
                        "本轮注入 {} 条增量指导，round={}",
                        pending.len(),
                        rounds
                    );
                    for (index, item) in pending.iter().enumerate() {
                        let message = if item.images.is_empty() {
                            ChatMessage::user(item.numbered_text(index))
                        } else {
                            ChatMessage::user_multimodal(
                                item.numbered_text(index),
                                item.images.clone(),
                            )
                        };
                        self.messages.push(message);
                    }
                }
            }
            let step = run_round(
                self.brain.as_ref(),
                &self.options,
                self.tool_descriptors.clone(),
                cx,
                run,
                &mut self.messages,
                rounds,
                cancel,
            )
            .await?;
            match step.turn {
                RoundTurn::Cancelled => {
                    return Err(err!(Internal, "reflex brain 未产出 Final"));
                }
                RoundTurn::Failed(reason) => {
                    crate::log_error!(&run.ctx, "soma.reflex", "reflex brain 思考失败: {}", reason);
                    return Err(err!(Internal, "reflex brain 思考失败: {reason}"));
                }
                RoundTurn::Final { content } => {
                    spawn_archive(
                        Arc::clone(&self.domain),
                        run.ctx.clone(),
                        Arc::clone(&self.agent),
                        self.run_id.clone(),
                        self.messages.clone(),
                    );
                    return Ok(Some(content));
                }
                RoundTurn::ToolCalls { tool_calls } => {
                    rounds += 1;
                    self.last_input_tokens = step.input_tokens;
                    self.dispatch_tool_calls(cx, cancel, tool_calls).await?;
                    if cancel.is_cancelled() {
                        return Err(err!(Internal, "reflex brain 未产出 Final"));
                    }
                    if self.context_threshold > 0
                        && self.last_input_tokens >= self.context_threshold
                    {
                        if compactions >= MAX_COMPACTIONS {
                            return Err(err!(Internal, "reflex brain 压缩次数超过上限"));
                        }
                        let summary = match self
                            .domain
                            .compact_context(
                                run.ctx.clone(),
                                &self.messages,
                                &self.agent,
                                &self.run_id,
                                std::slice::from_ref(&self.run_id),
                                CompactMode::Overflow,
                                &StrengthSlot::default(),
                            )
                            .await
                        {
                            Ok(outcome) => outcome.compacted_summary,
                            Err(e) => {
                                crate::log_warn!(
                                    &run.ctx,
                                    "soma.reflex",
                                    "反射上下文压缩失败: {:?}",
                                    e
                                );
                                None
                            }
                        };
                        let Some(summary) = summary else {
                            crate::log_warn!(
                                &run.ctx,
                                "soma.reflex",
                                "反射上下文压缩未产出摘要，停止于溢出轮"
                            );
                            return Err(err!(Internal, "reflex brain 压缩未产出摘要"));
                        };
                        self.messages = self.prompt_ctx.assemble_messages(Some(&summary)).await?;
                        compactions += 1;
                        crate::log_info!(
                            &run.ctx,
                            "soma.reflex",
                            "反射上下文溢出已压缩，从 round={} 继续",
                            rounds
                        );
                    }
                }
            }
        }
    }

    async fn dispatch_tool_calls(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        cancel: &CancelToken,
        tool_calls: Vec<ToolCallRequest>,
    ) -> Result<()> {
        self.awaiting.clear();
        for call in &tool_calls {
            self.awaiting.insert(call.id.clone());
        }
        for call in tool_calls {
            cx.emit_signal(OrganismSignal::tool_call(
                call.id,
                call.name,
                call.arguments,
            ))?;
        }
        while !self.awaiting.is_empty() {
            let Some(signal) = recv_signal(cx, cancel).await else {
                return Ok(());
            };
            if let OrganismSignal::ToolResult {
                call_id, content, ..
            } = signal
                && self.awaiting.remove(&call_id)
            {
                self.messages.push(ChatMessage::tool(call_id, content));
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for ReflexBrainSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let cancel = cx.cancel_token();
        let run = cx.run().clone();
        let Some(signal) = recv_signal(&cx, &cancel).await else {
            return Ok(());
        };
        let OrganismSignal::ReflexGuidance { request } = signal else {
            return Err(err!(Internal, "反射旁路会话收到非 ReflexGuidance 信号"));
        };
        let result = self.run_brain(&cx, &run, &cancel).await;
        match result {
            Ok(content) => {
                request.complete(Ok(content));
                Ok(())
            }
            Err(e) => {
                request.complete(Err(err!(Internal, "{e}")));
                Err(e)
            }
        }
    }
}

/// Final 后异步 TurnArchive 归档（不阻塞 Final 回写，失败仅告警）
fn spawn_archive(
    domain: Arc<RuntimeDomainImpl>,
    ctx: RequestContext,
    agent: Arc<Agent>,
    run_id: String,
    messages: Vec<ChatMessage>,
) {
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
            crate::log_warn!(&ctx, "soma.reflex", "反射 TurnArchive 归档失败: {:?}", e);
        }
    });
}

/// 等一条收件箱信号；取消优先
async fn recv_signal(
    cx: &RunContext<OrganismSignal, OrganismAction>,
    cancel: &CancelToken,
) -> Option<OrganismSignal> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        signal = cx.inbox().recv() => signal,
    }
}
