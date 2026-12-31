//! 沉睡沉淀（Settle）的 Soma 实现
//!
//! 由旧 `legacy_settle` 图编排迁移而来，按 Soma 的模型重新组织：
//! - **信号触发**：一次沉淀由 [`OrganismSignal::Settle`] 唤醒专属 `Lane::Settle` 通路，
//!   结果经调用方持有的完成句柄回传（不再有图节点与共享 JSON 总线）；
//! - **组件自治**：会话自己持有批次 / 对话 / 工具等待集合等状态，按「取一批 → 思考 →
//!   写 Trace / 标记 Settled → 下一批」循环推进；
//! - **中枢策略**：路由仍由 `OrganismRouter` 决定，工具调用经中枢 `ToolPort` 派发，
//!   轮次输出经 `ThinkOutputEffector` 投影，运行态经 `ThinkRuntimeObserver` 上报。
//!
//! 行为约束保持不变：
//! - 只有终态 Final 才写记忆 Trace 并标记 Settled；溢出 / 超轮次 / 取消的批次是
//!   无效沉淀，保持 Active 交给下一次；
//! - 标记未生效（`marked < ids.len()`）立即阻断，绝不回环重打同一批。

use super::round_runner::{RoundTurn, run_round};
use super::trace_base_path;
use super::{
    AgentTools, BrainDalChannel, NeuralBrain, OrganismAction, OrganismRouter, OrganismSignal,
    RuntimeToolPort, ThinkBrain, ThinkOutputEffector, ThinkRuntimeObserver, ToolRunner,
};
use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ToolCallRequest, ToolDescriptor};
use crate::models::events::AgentLoopEvent;
use crate::models::memory::{Memory, MemoryPo, MemoryTrace, ShortTermMemoryIndexPo};
use crate::models::skill::SkillPo;
use crate::models::tool::Tool;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::request_context::RequestContext;
use crate::pkg::stats::AgentAwakeEvent;
use crate::pkg::tokens::estimate_tokens;
use crate::service::dao::memory::{MemoryQuery, MemorySortOrder};
use crate::service::domain::runtime::awakening::{mount_ontology_lexicon, workspace_path_args};
use crate::service::domain::runtime::busy_guard::BusyGuard;
use crate::service::domain::runtime::soma::{
    CancelToken, Lane, Processor, RunContext, Session, Soma, SomaRun, SomaSystem,
    SomaTraceObserver, SubmitOutcome,
};
use crate::service::domain::runtime::thinking_strength::{strength_base, strength_fallback};
use crate::service::domain::runtime::types::ThinkingOptions;
use crate::service::domain::runtime::{RuntimeDomain, RuntimeDomainImpl, RuntimeMemory};
use async_trait::async_trait;
use common::enums::{MemoryRole, MemoryStatus, MemoryType, ThinkingScene};
use common::error::{Result, err};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::oneshot;

// ==================== 待沉淀取数口径 ====================

/// 单批待沉淀记忆的条数上限（防呆硬护栏）
pub(crate) const PENDING_MAX_ITEMS: usize = common::constants::settle::PENDING_MAX_ITEMS;

/// 模型未配置上下文长度时的默认窗口（token）
const DEFAULT_CONTEXT_TOKENS: usize = 200_000;
/// 待沉淀列表最多占用可用上下文的比例
const PENDING_BUDGET_RATIO: f64 = 0.4;
/// 单批待沉淀列表的 token 硬上限
const MAX_PENDING_BUDGET_TOKENS: usize = 80_000;

/// 整次 run 最多扫的批次数（防呆护栏）
const MAX_SETTLE_BATCHES: usize = 64;

/// 标记未生效的阻断原因（统计 / AOP 口径，不要改写）
pub(crate) const MARK_SETTLE_FAILED: &str = "MarkSettledFailed";

/// 退出语义口径（与监控 / Trace 的 `exit_reason` 逐字节一致）
pub(crate) const EXIT_MAX_ROUNDS: &str = "MaxRoundsExceeded";
pub(crate) const EXIT_CANCELLED: &str = "cancelled";
pub(crate) const EXIT_OVERFLOW: &str = "overflow";

/// 沉淀场景额外放通的只读佐证工具（按工具 id 白名单）
pub(crate) const SETTLE_READONLY_TOOLS: &[&str] =
    &["fs_read", "tavily_search", "doubao_search", "http_fetch"];

/// 取出短期记忆索引（只读）
pub(crate) fn short_term_of(mem: &Memory) -> Option<&ShortTermMemoryIndexPo> {
    match &mem.po {
        MemoryPo::ShortTerm(index) => Some(index),
        _ => None,
    }
}

/// 计算待沉淀列表可用的 token 预算
fn pending_budget_tokens(agent: &Agent) -> usize {
    let context_tokens = agent
        .brain
        .as_ref()
        .and_then(|brain| brain.model_provider())
        .and_then(|provider| provider.recommended_context_length_tokens())
        .map(|v| v as usize)
        .unwrap_or(DEFAULT_CONTEXT_TOKENS);
    ((context_tokens as f64 * PENDING_BUDGET_RATIO) as usize).min(MAX_PENDING_BUDGET_TOKENS)
}

/// 计算一次 run 的 token 预算（对外只暴露这一个入口）
pub(crate) fn settle_budget_tokens(agent: &Agent) -> usize {
    pending_budget_tokens(agent).max(1)
}

/// 由调用方的条数提示与硬上限取小，得到本批候选集上限
pub(crate) fn batch_item_cap(settle_limit: usize) -> usize {
    settle_limit.clamp(1, PENDING_MAX_ITEMS)
}

/// 构建待沉淀短期记忆的编号摘要（按上下文预算自适应批量）
pub(crate) async fn build_pending_memories_summary(
    ctx: &RequestContext,
    memory: &dyn RuntimeMemory,
    agent_id: &str,
    budget_tokens: usize,
    max_items: usize,
) -> Result<Option<(String, Vec<String>, bool)>> {
    let candidates = memory
        .query(
            ctx.clone(),
            MemoryQuery {
                agent_id: Some(agent_id.to_string()),
                status: Some(MemoryStatus::Active),
                memory_type: Some(MemoryType::ShortTerm),
                limit: Some(max_items),
                order: MemorySortOrder::OldestFirst,
                ..Default::default()
            },
        )
        .await?;
    if candidates.is_empty() {
        return Ok(None);
    }

    let budget = budget_tokens.max(1);
    let mut summary = String::new();
    let mut used_tokens = 0usize;
    let mut ids = Vec::new();
    let mut truncated = false;
    for mem in &candidates {
        let Some(index) = short_term_of(mem) else {
            continue;
        };
        let line = format!("{}. [id={}] {}\n", ids.len() + 1, index.id, index.summary);
        let line_tokens = estimate_tokens(&line);
        if !summary.is_empty() && used_tokens + line_tokens > budget {
            truncated = true;
            break;
        }
        if ids.len() >= max_items {
            truncated = true;
            break;
        }
        used_tokens += line_tokens;
        summary.push_str(&line);
        ids.push(index.id.clone());
    }
    if ids.is_empty() {
        return Ok(None);
    }
    if candidates.len() >= max_items {
        truncated = true;
    }
    crate::log_info!(
        ctx,
        "soma.settle",
        agent_id = %agent_id,
        candidates = candidates.len(),
        included = ids.len(),
        budget,
        used_tokens,
        truncated,
        "待沉淀批次取数完成"
    );
    Ok(Some((summary, ids, truncated)))
}

// ==================== 请求 / 结果 ====================

/// 一次沉淀的产出
#[derive(Debug, Clone, Default)]
pub struct SettleOutcome {
    pub agent_id: String,
    /// 真正沉淀（终态 Final 且成功标记）的条数
    pub settled_count: usize,
    /// 终态批次 / 模型调用批次 / 阻断原因
    pub batches: usize,
    pub attempts: usize,
    pub blocked: Option<String>,
}

/// 沉淀请求信号载荷（携带调用方完成句柄）
pub struct SettleRequest {
    /// 发起沉淀的运行上下文（作为本 Run 基准上下文）
    pub ctx: RequestContext,
    /// 沉淀 Prompt 引用的历史 trace（独立沉淀通常为空）
    pub trace_ids: Vec<String>,
    /// 单批条数上限提示
    pub settle_limit: usize,
    completion: Arc<Mutex<Option<oneshot::Sender<Result<SettleOutcome>>>>>,
}

impl std::fmt::Debug for SettleRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettleRequest")
            .field("settle_limit", &self.settle_limit)
            .field("trace_ids", &self.trace_ids.len())
            .finish()
    }
}

impl SettleRequest {
    /// 创建请求与完成接收端
    pub(crate) fn channel(
        ctx: RequestContext,
        trace_ids: Vec<String>,
        settle_limit: usize,
    ) -> (Arc<Self>, oneshot::Receiver<Result<SettleOutcome>>) {
        let (tx, rx) = oneshot::channel();
        (
            Arc::new(Self {
                ctx,
                trace_ids,
                settle_limit,
                completion: Arc::new(Mutex::new(Some(tx))),
            }),
            rx,
        )
    }

    /// 回填结果（只生效一次）
    fn complete(&self, result: Result<SettleOutcome>) {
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

// ==================== 入口装配 ====================

/// 一次沉淀调用的入参
pub(crate) struct SettleInput {
    /// 发起沉淀的 domain 实例（不取全局单例，测试可注入独立 DB 池）
    pub domain: Arc<RuntimeDomainImpl>,
    pub ctx: RequestContext,
    /// 已装配 Brain、含 tools + skills 的 Agent
    pub agent: Agent,
    pub options: ThinkingOptions,
    pub trace_ids: Vec<String>,
    pub settle_limit: usize,
}

/// 入口：跑一次沉淀（含 Resting 状态与 BusyGuard 兜底）
pub(crate) async fn run_settle(input: SettleInput) -> Result<SettleOutcome> {
    let agent_id = input.agent.po.id.clone();
    let mgr = AgentRuntimeStateManager::global();
    let already_resting = mgr.get_state(&agent_id) == common::enums::AgentRuntimeState::Resting;
    if !already_resting && !mgr.try_set_resting(&agent_id) {
        crate::log_info!(
            &input.ctx,
            "soma.settle",
            agent_id = %agent_id,
            "跳过沉淀：Agent 非全空闲状态"
        );
        return Ok(SettleOutcome {
            agent_id,
            blocked: Some("agent busy or resting".to_string()),
            ..Default::default()
        });
    }
    let _rest_guard = BusyGuard::new(agent_id.clone());

    let brain_dal = crate::service::dal::brain::dal();
    let brain_entity = input
        .agent
        .brain
        .clone()
        .ok_or_else(|| err!(Conflict, "Agent {agent_id} 大脑尚未装配"))?;
    let channel = Arc::new(BrainDalChannel::new(brain_dal, brain_entity));
    let brain: Arc<dyn ThinkBrain> = Arc::new(NeuralBrain::new(channel));
    run_settle_with_brain(input, brain).await
}

/// 入口（可注入大脑端口，测试用）
pub(crate) async fn run_settle_with_brain(
    input: SettleInput,
    brain: Arc<dyn ThinkBrain>,
) -> Result<SettleOutcome> {
    let SettleInput {
        domain,
        ctx,
        agent,
        options,
        trace_ids,
        settle_limit,
    } = input;
    let agent_id = agent.po.id.clone();
    let scene = ThinkingScene::Settle;
    let budget_tokens = settle_budget_tokens(&agent);
    let item_cap = batch_item_cap(settle_limit);
    let max_rounds = options.effective_max_rounds();
    let context_threshold =
        crate::service::domain::runtime::awakening::context_overflow_threshold(&agent).unwrap_or(0);
    let call_options = settle_call_options(&agent);
    let (tool_descriptors, settle_tools) = settle_tool_catalog(&agent, scene);
    let skills = settle_skills(&agent, scene);

    crate::log_info!(
        &ctx,
        "soma.settle",
        agent_id = %agent_id,
        budget_tokens,
        item_cap,
        trace_ids = trace_ids.len(),
        tools = tool_descriptors.len(),
        "沉淀启动"
    );

    let processor = SettleProcessor {
        domain: Arc::clone(&domain),
        agent: Arc::new(agent),
        brain: Arc::clone(&brain),
        options: call_options,
        max_rounds,
        context_threshold,
        tools: tool_descriptors,
        budget_tokens,
        item_cap,
        trace_ids: trace_ids.clone(),
        skills,
    };
    let runner: Arc<dyn ToolRunner> = domain.clone();
    let tool_port = Arc::new(RuntimeToolPort::new(
        Arc::new(AgentTools::new(settle_tools)),
        runner,
    ));
    let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(Lane::Settle, Arc::new(processor))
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
    let system = SomaSystem::start(agent_id.clone(), "settle", ctx.clone(), soma)?;

    let (request, rx) = SettleRequest::channel(ctx.clone(), trace_ids, settle_limit);
    match system.submit(OrganismSignal::Settle {
        request: Arc::clone(&request),
    }) {
        SubmitOutcome::Woken(Lane::Settle) => {}
        other => {
            system.shutdown();
            return Err(err!(
                Conflict,
                "Agent {agent_id} 沉淀信号未能进入有机体: {other:?}"
            ));
        }
    }

    let outcome = match rx.await {
        Ok(Ok(outcome)) => Ok(outcome),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(err!(
            Internal,
            "Agent {agent_id} 沉淀运行未返回结果（实例已关闭）"
        )),
    };
    system.shutdown();
    outcome
}

/// 沉淀场景的模型调用参数（思考强度按场景偏移计算）
fn settle_call_options(agent: &Agent) -> ModelCallOptions {
    let thinking_intensity = agent.brain.as_ref().and_then(|brain| {
        brain
            .model_provider()
            .and_then(|po| po.thinking_intensity())
            .map(|_| {
                strength_fallback(
                    strength_base(brain),
                    ThinkingScene::Settle.thinking_intensity_offset(),
                    0,
                )
            })
    });
    ModelCallOptions { thinking_intensity }
}

/// 沉淀场景的工具目录：可 JSON 描述符 + 供工具端口解析的实体清单
fn settle_tool_catalog(agent: &Agent, scene: ThinkingScene) -> (Vec<ToolDescriptor>, Vec<Tool>) {
    let tools: Vec<Tool> = agent
        .tools()
        .iter()
        .filter(|t| {
            scene.is_tool_allowed(&t.po.get_tags())
                || SETTLE_READONLY_TOOLS.contains(&t.po.id.as_str())
        })
        .filter(|t| t.po.id != SHORT_TERM_WRITE_TOOL)
        .cloned()
        .collect();
    let descriptors = tools.iter().map(ToolDescriptor::from).collect();
    (descriptors, tools)
}

/// 沉淀场景可见技能（按场景 tag 白名单）
fn settle_skills(agent: &Agent, scene: ThinkingScene) -> Vec<SkillPo> {
    agent
        .skills()
        .iter()
        .filter(|s| scene.is_tool_allowed(&s.po.parse_tags()))
        .map(|s| s.po.clone())
        .collect()
}

use crate::service::domain::runtime::compaction::SHORT_TERM_WRITE_TOOL;

// ==================== 通路处理器 / 会话 ====================

struct SettleProcessor {
    domain: Arc<RuntimeDomainImpl>,
    agent: Arc<Agent>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    max_rounds: usize,
    context_threshold: u64,
    tools: Vec<ToolDescriptor>,
    budget_tokens: usize,
    item_cap: usize,
    trace_ids: Vec<String>,
    skills: Vec<SkillPo>,
}

impl Processor<OrganismSignal, OrganismAction> for SettleProcessor {
    fn name(&self) -> &str {
        "settle-processor"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        Ok(Box::new(SettleSession {
            domain: Arc::clone(&self.domain),
            agent: Arc::clone(&self.agent),
            brain: Arc::clone(&self.brain),
            options: self.options.clone(),
            max_rounds: self.max_rounds,
            context_threshold: self.context_threshold,
            tools: self.tools.clone(),
            budget_tokens: self.budget_tokens,
            item_cap: self.item_cap,
            trace_ids: self.trace_ids.clone(),
            skills: self.skills.clone(),
            messages: Vec::new(),
            awaiting: HashSet::new(),
            last_input_tokens: 0,
        }))
    }
}

struct SettleSession {
    domain: Arc<RuntimeDomainImpl>,
    agent: Arc<Agent>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    max_rounds: usize,
    context_threshold: u64,
    tools: Vec<ToolDescriptor>,
    budget_tokens: usize,
    item_cap: usize,
    trace_ids: Vec<String>,
    skills: Vec<SkillPo>,
    /// 当前批次对话
    messages: Vec<ChatMessage>,
    /// 已发出 `ToolCall`、尚待回执的 call_id
    awaiting: HashSet<String>,
    /// 最近一轮模型调用的输入 token
    last_input_tokens: u64,
}

/// 一批沉淀的取数 / Prompt 装配结果
struct PreparedBatch {
    trace: MemoryTrace,
    ids: Vec<String>,
    prompt: String,
    initial_messages: Vec<ChatMessage>,
}

/// 单批思考结局
enum BatchExit {
    Final { content: String },
    Blocked(&'static str),
}

#[derive(Default)]
struct SettleStats {
    attempts: usize,
    batches: usize,
    memories: usize,
    blocked: Option<String>,
}

impl SettleSession {
    async fn prepare_batch(
        &self,
        ctx: &RequestContext,
        run_anchor: Option<&str>,
    ) -> Result<Option<(PreparedBatch, Option<String>)>> {
        let agent_id = self.agent.po.id.clone();
        let Some((summary, ids, _truncated)) = build_pending_memories_summary(
            ctx,
            self.domain.memory(),
            &agent_id,
            self.budget_tokens,
            self.item_cap,
        )
        .await?
        else {
            return Ok(None);
        };

        let trace = MemoryTrace::new(
            agent_id.clone(),
            ctx.log_id.clone(),
            ctx.uid(),
            ctx.organization_id.clone().unwrap_or_default(),
            MemoryRole::System,
            String::new(),
            ctx.task_id().cloned(),
        );
        let trace_id = trace.id.clone();
        let new_anchor = if run_anchor.is_none() {
            Some(trace_id.clone())
        } else {
            None
        };

        let settled_reference = self
            .domain
            .query_settled_reference(ctx.clone(), &agent_id)
            .await;
        let (default, user_home, user_shared, user_agent, agent_ws, project_ws) =
            workspace_path_args(ctx, &agent_id, ctx.project_id().map(String::as_str));
        let mut builder = self.domain.prompt_builder(&self.agent);
        builder.current_trace_id(&trace_id);
        builder.system_prompt(&self.agent);
        builder.skills(&self.skills);
        builder.workspace_context(
            default,
            user_home,
            user_shared,
            user_agent,
            agent_ws,
            project_ws,
        );
        mount_ontology_lexicon(ctx, builder.as_mut()).await;
        builder.settled_reference(&settled_reference);
        let prompt = builder.build_sleep_prompt(&summary, &self.trace_ids);
        let initial_messages = builder.build_sleep_initial_messages(&summary, &self.trace_ids);

        crate::log_info!(
            ctx,
            "soma.settle",
            agent_id = %agent_id,
            trace_id = %trace_id,
            items = ids.len(),
            "批次准备完成"
        );

        Ok(Some((
            PreparedBatch {
                trace,
                ids,
                prompt,
                initial_messages,
            },
            new_anchor,
        )))
    }

    /// 跑一批沉淀思考；工具调用经中枢 `ToolPort` 派发
    async fn think_batch(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
        initial_messages: Vec<ChatMessage>,
    ) -> Result<BatchExit> {
        self.messages = initial_messages;
        self.awaiting.clear();
        self.last_input_tokens = 0;
        let mut rounds = 0usize;
        loop {
            if cancel.is_cancelled() {
                return Ok(BatchExit::Blocked(EXIT_CANCELLED));
            }
            if self.context_threshold > 0 && self.last_input_tokens >= self.context_threshold {
                return Ok(BatchExit::Blocked(EXIT_OVERFLOW));
            }
            if rounds >= self.max_rounds {
                return Ok(BatchExit::Blocked(EXIT_MAX_ROUNDS));
            }
            let step = run_round(
                self.brain.as_ref(),
                &self.options,
                self.tools.clone(),
                cx,
                run,
                &mut self.messages,
                rounds,
                cancel,
                // settle 自有派发时机与 awaiting 表：不开早就绪派发（与今天一致）
                false,
            )
            .await?;
            match step.turn {
                RoundTurn::Cancelled => return Ok(BatchExit::Blocked(EXIT_CANCELLED)),
                RoundTurn::Failed(reason) => {
                    return Err(err!(Internal, "沉淀思考失败: {reason}"));
                }
                RoundTurn::Final { content } => {
                    return Ok(BatchExit::Final { content });
                }
                RoundTurn::ToolCalls { tool_calls } => {
                    rounds += 1;
                    self.last_input_tokens = step.input_tokens;
                    self.dispatch_tool_calls(cx, cancel, tool_calls).await?;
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
impl Session<OrganismSignal, OrganismAction> for SettleSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let cancel = cx.cancel_token();
        let run = cx.run().clone();
        let ctx = run.ctx.clone();
        let agent_id = self.agent.po.id.clone();

        let Some(signal) = recv_signal(&cx, &cancel).await else {
            return Ok(());
        };
        let OrganismSignal::Settle { request } = signal else {
            return Err(err!(Internal, "沉淀会话收到非 Settle 触发信号"));
        };

        let started_at = Instant::now();
        let mut stats = SettleStats::default();
        let mut run_anchor: Option<String> = None;
        let result = self
            .execute(&cx, &run, &cancel, &agent_id, &mut stats, &mut run_anchor)
            .await;
        match result {
            Ok(()) => {
                finalize_success(&ctx, &agent_id, run_anchor.as_deref(), started_at, &stats).await;
                let outcome = SettleOutcome {
                    agent_id,
                    settled_count: stats.memories,
                    batches: stats.batches,
                    attempts: stats.attempts,
                    blocked: stats.blocked.clone(),
                };
                request.complete(Ok(outcome));
                Ok(())
            }
            Err(e) => {
                finalize_error(
                    &ctx,
                    &agent_id,
                    run_anchor.as_deref(),
                    started_at,
                    &stats,
                    &e,
                )
                .await;
                request.complete(Err(err!(Internal, "{e}")));
                Err(e)
            }
        }
    }
}

impl SettleSession {
    async fn execute(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
        agent_id: &str,
        stats: &mut SettleStats,
        run_anchor: &mut Option<String>,
    ) -> Result<()> {
        let ctx = &run.ctx;
        let mut batches_run = 0usize;
        loop {
            if batches_run >= MAX_SETTLE_BATCHES {
                return Err(err!(
                    Internal,
                    "沉淀环路超过批次数上限 {MAX_SETTLE_BATCHES}，agent_id={agent_id}"
                ));
            }
            batches_run += 1;

            let Some((batch, new_anchor)) = self.prepare_batch(ctx, run_anchor.as_deref()).await?
            else {
                break;
            };
            if let Some(anchor) = new_anchor {
                *run_anchor = Some(anchor.clone());
                let _ = crate::pkg::aop::publish(
                    ctx,
                    AgentLoopEvent::started(agent_id, &anchor, "settle", None),
                )
                .await;
            }

            stats.attempts += 1;
            let PreparedBatch {
                mut trace,
                ids,
                prompt,
                initial_messages,
            } = batch;
            trace.input = prompt;
            trace.metadata.insert("scene".into(), "settle".into());
            trace.metadata.insert(
                "depended_trace_ids".into(),
                serde_json::to_string(&self.trace_ids).unwrap_or_default(),
            );
            if let Some(task_id) = ctx.task_id() {
                trace.metadata.insert("task_id".into(), task_id.clone());
            }
            if let Some(project_id) = ctx.project_id() {
                trace
                    .metadata
                    .insert("project_id".into(), project_id.clone());
            }

            match self.think_batch(cx, run, cancel, initial_messages).await? {
                BatchExit::Final { content } => {
                    trace.complete(content);
                    trace.metadata.insert("exit_reason".into(), "Final".into());
                    self.domain.write_thinking_trace(ctx.clone(), trace).await?;

                    let marked = match self
                        .domain
                        .mark_short_term_settled(ctx.clone(), agent_id, &ids)
                        .await
                    {
                        Ok(marked) => marked,
                        Err(e) => {
                            crate::log_warn!(
                                ctx,
                                "soma.settle",
                                "标记沉淀失败（留待下次重试）: {:?}",
                                e
                            );
                            0
                        }
                    };
                    stats.memories += marked;
                    if marked < ids.len() {
                        crate::log_warn!(
                            ctx,
                            "soma.settle",
                            agent_id = %agent_id,
                            items = ids.len(),
                            marked,
                            "本批未全部标记，停止本轮以避免重复取到同一批"
                        );
                        stats.blocked = Some(MARK_SETTLE_FAILED.to_string());
                        break;
                    }
                    stats.batches += 1;
                    crate::log_info!(
                        ctx,
                        "soma.settle",
                        agent_id = %agent_id,
                        items = ids.len(),
                        marked,
                        "批次沉淀完成"
                    );
                }
                BatchExit::Blocked(exit) => {
                    trace.complete(String::new());
                    trace
                        .metadata
                        .insert("exit_reason".into(), exit.to_string());
                    self.domain.write_thinking_trace(ctx.clone(), trace).await?;
                    crate::log_warn!(
                        ctx,
                        "soma.settle",
                        agent_id = %agent_id,
                        items = ids.len(),
                        exit,
                        "批次被阻断"
                    );
                    stats.blocked = Some(exit.to_string());
                    break;
                }
            }
        }
        Ok(())
    }
}

/// 成功收尾：有锚点才写统计事件与完成事件（空跑保持静默）
async fn finalize_success(
    ctx: &RequestContext,
    agent_id: &str,
    anchor: Option<&str>,
    started_at: Instant,
    stats: &SettleStats,
) {
    let Some(anchor) = anchor else {
        return;
    };
    let duration_ms = started_at.elapsed().as_millis() as u64;
    let status = match &stats.blocked {
        Some(exit) => format!("settle blocked: {exit}"),
        None => "settle success".to_string(),
    };
    if let Err(stats_err) = crate::record_event!(
        ctx,
        AgentAwakeEvent {
            agent_id: agent_id.to_string(),
            project_id: None,
            task_id: None,
            organization_id: ctx.organization_id.clone(),
            user_id: Some(ctx.uid()),
            message_id: None,
            call_count: stats.attempts as u64,
            duration_ms: duration_ms,
            status: status.clone(),
            exit_reason: "settle".to_string(),
        }
    ) {
        crate::log_warn!(ctx, "soma.settle", "记录沉淀统计失败: {:?}", stats_err);
    }
    let _ = crate::pkg::aop::publish(
        ctx,
        AgentLoopEvent::finished(agent_id, anchor, "settle", &status, duration_ms, None),
    )
    .await;
    crate::log_info!(
        ctx,
        "soma.settle",
        agent_id = %agent_id,
        batches = stats.batches,
        memories = stats.memories,
        attempts = stats.attempts,
        blocked = ?stats.blocked,
        "沉淀收尾完成"
    );
}

/// 错误收尾：统计 + 循环完成事件（无兜底存档，避免污染待沉淀队列）
async fn finalize_error(
    ctx: &RequestContext,
    agent_id: &str,
    anchor: Option<&str>,
    started_at: Instant,
    stats: &SettleStats,
    error: &common::error::Error,
) {
    let duration_ms = started_at.elapsed().as_millis() as u64;
    let status = format!("settle failed: {error}");
    let _ = crate::record_event!(
        ctx,
        AgentAwakeEvent {
            agent_id: agent_id.to_string(),
            project_id: None,
            task_id: None,
            organization_id: ctx.organization_id.clone(),
            user_id: Some(ctx.uid()),
            message_id: None,
            call_count: stats.attempts.max(1) as u64,
            duration_ms: duration_ms,
            status: status.clone(),
            exit_reason: "error".to_string(),
        }
    );
    if let Some(anchor) = anchor {
        let _ = crate::pkg::aop::publish(
            ctx,
            AgentLoopEvent::finished(agent_id, anchor, "settle", &status, duration_ms, None),
        )
        .await;
    }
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

#[cfg(test)]
#[path = "settle_tests.rs"]
mod tests;
