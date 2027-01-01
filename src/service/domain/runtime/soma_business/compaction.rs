//! 上下文压缩与收尾记忆：Soma 思考会话的压缩回环、轮次耗尽总结与收尾记账
//!
//! 与旧图引擎共用同一套「追加压缩指令、复用主循环上下文」的底座纯函数
//! （[`compact_instruction`] / [`parse_compacted_summary`] / [`extract_user_reply`]），
//! 但压缩循环本身由思考会话驱动（不再经过旧 `run_think_loop`）：
//! - **溢出压缩**（[`CompactMode::Overflow`]）：上下文即将溢出，把本轮工作压成摘要
//!   写入短期记忆，会话据此重建首轮对话继续思考；
//! - **轮次耗尽收尾**（[`CompactMode::ForcedReply`]）：达到最大思考轮次后，用独立的
//!   `summary_max_rounds` 预算做一次总结，把 `<user_reply>` 作为给用户的最后答复；
//! - **正常收尾归档**（[`CompactMode::TurnArchive`]）：流程复杂（多轮 / 多工具 / 大工具
//!   结果）时在后台总结存档；简单轮次走轻量原文记账（[`TurnMemory::save_quick_turn`]）。
//!
//! 压缩 / 总结**豁免取消**：压缩循环使用独立的未取消令牌，主链取消不打断总结落库；
//! 压缩循环内的工具调用一律拦截（无副作用），由框架负责摘要落库，避免背景任务
//! 产生外部副作用。

use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
use crate::models::events::{AgentLoopEvent, PolicyExecEvent};
use crate::service::domain::runtime::compaction::{
    COMPACT_MAX_ROUNDS, CompactMode, TurnChainMetrics, build_compaction_policy,
    compact_instruction, context_capacity_of, extract_user_reply, parse_compacted_summary,
    quick_turn_hard_cap_tokens,
};
use crate::service::domain::runtime::soma::{CancelToken, SomaRun};
use crate::service::domain::runtime::soma_business::abort::{AbortKind, build_abort_summary};
use crate::service::domain::runtime::soma_business::think::{ThinkBrain, ThinkError, ThinkRequest};
use crate::service::domain::runtime::{RuntimeDomainImpl, RuntimeMemoryContext};
use async_trait::async_trait;
use common::enums::ThinkingScene;
use std::sync::Arc;

/// 轮次耗尽且模型未产出 `<user_reply>` 时的兜底回复（绝不把内部摘要漏给用户）
pub const FORCED_REPLY_FALLBACK: &str = "任务因思考轮次耗尽而终止，已执行上下文压缩退出流程。";

/// 单次 Run 内溢出压缩回环的次数上限（终止性护栏）
///
/// 正常一次压缩后上下文已回到阈值内；连续溢出说明模型 / 协议异常，宁可失败也
/// 不无限烧 token。与旧图引擎的唤醒循环预算（`MAX_LOOP_ROUNDS = 8`）同值。
pub(crate) const MAX_OVERFLOW_COMPACTIONS: usize = 8;

/// 一次压缩 / 总结循环的产出
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CompactOutcome {
    /// 压缩循环最后输出的 Final 文本（轮次耗尽场景据此提取给用户的回复）
    pub final_text: String,
    /// 解析出的压缩摘要（已由框架写入短期记忆）
    pub compacted_summary: Option<String>,
    /// 框架落库那条压缩记忆的 id（重建对话时用于排除重复注入）
    pub compacted_memory_id: Option<String>,
}

/// 收尾记忆端口：压缩摘要落库、轻量原文记账、历史记忆参考与归档分流裁决
///
/// 与 [`ThinkContext`](crate::service::domain::runtime::soma_business::ThinkContext)
/// 分开：上下文端口管「怎么拼提示词」，本端口管「这一轮留下了什么记忆」。
#[async_trait]
pub(crate) trait TurnMemory: Send + Sync + 'static {
    /// 由框架把压缩摘要写入短期记忆（`tags = ["compaction"]`），返回记忆 id
    async fn save_compacted(
        &self,
        run: &SomaRun,
        summary: &str,
        trace_ids: &[String],
    ) -> Option<String>;

    /// 轻量落档：不调模型，把本轮问答机械写进短期记忆（`tags = ["quick_turn"]`）
    async fn save_quick_turn(
        &self,
        run: &SomaRun,
        user_message: &str,
        reply: &str,
    ) -> Option<String>;

    /// 压缩后重建对话时的「更早记忆」参考（排除刚写入的压缩摘要本身）
    async fn past_memories(&self, run: &SomaRun, exclude_id: Option<&str>) -> Vec<String>;

    /// 正常收尾是否需要走 LLM 总结（策略分流 + 留痕）
    ///
    /// `false` ⇒ 调用方改用轻量原文记账，保证「聊过不忘」的同时不额外调模型。
    async fn should_archive(&self, run: &SomaRun, chain: &TurnChainMetrics) -> bool;

    /// 异常中断（取消 / 失败）兜底存档：不调模型，把中断时刻的进度写进短期记忆
    ///
    /// 默认空操作（不关心存档的实现无需实现）—— 没有记忆端口时行为零变化。
    async fn save_abort(
        &self,
        _run: &SomaRun,
        _kind: AbortKind,
        _reason: Option<&str>,
        _user_message: &str,
        _messages: &[ChatMessage],
        _rounds: usize,
    ) -> Option<String> {
        None
    }
}

/// 真实收尾记忆实现：复用 Runtime Domain 的短期记忆写入与压缩分流策略
pub(crate) struct RuntimeTurnMemory {
    agent: Agent,
    domain: Arc<RuntimeDomainImpl>,
}

impl RuntimeTurnMemory {
    /// 绑定 Agent 与 Runtime Domain 具体实现
    pub(crate) fn new(agent: &Agent) -> Self {
        Self {
            agent: agent.clone(),
            domain: crate::service::domain::runtime::domain_impl(),
        }
    }
}

#[async_trait]
impl TurnMemory for RuntimeTurnMemory {
    async fn save_compacted(
        &self,
        run: &SomaRun,
        summary: &str,
        trace_ids: &[String],
    ) -> Option<String> {
        self.domain
            .persist_compacted_memory(
                run.ctx.clone(),
                &self.agent.po.id,
                summary,
                trace_ids,
                &run.run_id,
            )
            .await
    }

    async fn save_quick_turn(
        &self,
        run: &SomaRun,
        user_message: &str,
        reply: &str,
    ) -> Option<String> {
        let hard_cap = quick_turn_hard_cap_tokens(context_capacity_of(&self.agent));
        RuntimeMemoryContext::persist_turn_memory(
            self.domain.as_ref(),
            run.ctx.clone(),
            &self.agent.po.id,
            user_message,
            reply,
            &run.run_id,
            hard_cap,
        )
        .await
    }

    async fn past_memories(&self, run: &SomaRun, exclude_id: Option<&str>) -> Vec<String> {
        RuntimeMemoryContext::query_past_memories(
            self.domain.as_ref(),
            run.ctx.clone(),
            &self.agent.po.id,
            exclude_id,
        )
        .await
    }

    async fn should_archive(&self, run: &SomaRun, chain: &TurnChainMetrics) -> bool {
        let policy = build_compaction_policy(&self.agent);
        let metrics = chain.into_policy_metrics();
        let hits = policy.evaluate(&metrics);
        let would_compress = !hits.is_empty();
        let _ = crate::pkg::aop::publish(
            &run.ctx,
            PolicyExecEvent::from_policy(
                policy.as_ref(),
                &metrics,
                hits.first().cloned().unwrap_or_else(|| "none".to_string()),
                would_compress,
            ),
        )
        .await;
        would_compress
    }

    async fn save_abort(
        &self,
        run: &SomaRun,
        kind: AbortKind,
        reason: Option<&str>,
        user_message: &str,
        messages: &[ChatMessage],
        rounds: usize,
    ) -> Option<String> {
        let capacity = context_capacity_of(&self.agent);
        let detail = build_abort_summary(kind, reason, user_message, messages, rounds, capacity);
        self.domain
            .persist_abort_memory(
                run.ctx.clone(),
                &self.agent.po.id,
                &detail,
                kind,
                std::slice::from_ref(&run.run_id),
                &run.run_id,
            )
            .await
    }
}

/// 压缩 / 总结场景下被拦截的工具调用回给模型的提示（场景不同，引导不同）
fn blocked_tool_message(mode: CompactMode) -> &'static str {
    match mode.scene() {
        ThinkingScene::Summary => {
            "当前是总结退出阶段（Summary），该工具不可执行，也没有产生任何副作用。\
             请直接输出本轮工作摘要与用户可见的收尾回复。"
        }
        _ => {
            "当前是上下文压缩阶段（Compact），该工具不可执行，也没有产生任何副作用。\
             请只输出压缩后的短期记忆摘要。"
        }
    }
}

/// 运行一次压缩 / 总结循环
///
/// 复用主循环完整上下文（追加压缩指令，不重拼 System / 工具 schema 以保持前缀缓存），
/// 用独立的压缩轮次预算驱动大脑直到拿到 Final；随后解析摘要并由框架落库。
/// 失败（模型异常 / 预算内未产出 Final / 未按标记输出摘要）不向上抛错，由调用方降级。
///
/// 不接收原 Run 的取消令牌：压缩 / 总结豁免取消，避免主链取消把落库中的总结打断。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_compact_loop(
    brain: &dyn ThinkBrain,
    options: &ModelCallOptions,
    tools: Vec<ToolDescriptor>,
    run: &SomaRun,
    mode: CompactMode,
    messages: &[ChatMessage],
    max_rounds: usize,
    memory: Option<&dyn TurnMemory>,
    // 压缩请求自身的输入 token 上界（None = 不裁；判据 R7）
    token_budget: Option<usize>,
) -> CompactOutcome {
    let ctx = &run.ctx;
    let scene = mode.scene();
    let started = std::time::Instant::now();
    let trace_id = format!("{}-{}", scene.as_str(), run.run_id);
    let _ = crate::pkg::aop::publish(
        ctx,
        AgentLoopEvent::started(&run.agent_id, &trace_id, scene.as_str(), None),
    )
    .await;

    let mut loop_messages = messages.to_vec();
    loop_messages.push(ChatMessage::user(compact_instruction(
        mode.with_user_reply(),
    )));
    // R7：压缩请求自身也受 token 上界约束 —— 超限先裁最旧消息 / 工具回执再发
    // （否则「超限 → 压缩失败 → 下一轮又超限」会在回环里反复撞同一堵墙）
    if let Some(budget) = token_budget {
        let trim = super::think_budget::trim_messages_to_token_budget(&mut loop_messages, budget);
        if trim.changed() {
            crate::log_warn!(
                ctx,
                "soma.compact",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                scene = scene.as_str(),
                before_tokens = trim.before_tokens,
                after_tokens = trim.after_tokens,
                budget = budget,
                dropped_messages = trim.dropped_messages,
                truncated_messages = trim.truncated_messages,
                "压缩请求输入超过 token 上界，已按降级路径裁剪"
            );
        }
    }
    let mut final_text = String::new();
    for _ in 0..max_rounds.max(1) {
        let request = ThinkRequest {
            messages: loop_messages.clone(),
            tools: tools.clone(),
            options: options.clone(),
        };
        let result = brain
            .stream(run, request, &|_| {}, CancelToken::new())
            .await;
        match result {
            Ok(ThinkResult::Final { content, .. }) => {
                final_text = content;
                break;
            }
            Ok(ThinkResult::ToolCall {
                content,
                tool_calls,
                reasoning_items,
                ..
            }) => {
                if tool_calls.is_empty() {
                    final_text = content.unwrap_or_default();
                    break;
                }
                for item in reasoning_items {
                    loop_messages.push(ChatMessage::reasoning(item));
                }
                loop_messages.push(ChatMessage::Assistant {
                    content: content.filter(|c| !c.trim().is_empty()),
                    tool_calls: Some(tool_calls.clone()),
                });
                for call in tool_calls {
                    loop_messages.push(ChatMessage::tool(call.id, blocked_tool_message(mode)));
                }
            }
            Err(ThinkError::Cancelled) => {
                crate::log_warn!(
                    ctx,
                    "soma.compact",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    scene = scene.as_str(),
                    "压缩循环被取消，按无产物降级"
                );
                break;
            }
            Err(ThinkError::Failed(reason) | ThinkError::Transient(reason)) => {
                crate::log_warn!(
                    ctx,
                    "soma.compact",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    scene = scene.as_str(),
                    error = %reason,
                    "压缩循环模型调用失败，按无产物降级"
                );
                break;
            }
        }
    }

    let compacted_summary = if final_text.is_empty() {
        None
    } else {
        parse_compacted_summary(&final_text)
    };
    let compacted_memory_id = match (&compacted_summary, memory) {
        (Some(summary), Some(memory)) => {
            memory
                .save_compacted(run, summary, std::slice::from_ref(&run.run_id))
                .await
        }
        (Some(_), None) => None,
        (None, _) => {
            crate::log_warn!(
                ctx,
                "soma.compact",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                scene = scene.as_str(),
                "压缩产出未包含摘要标记，本轮工作未能沉淀"
            );
            None
        }
    };

    let _ = crate::pkg::aop::publish(
        ctx,
        AgentLoopEvent::finished(
            &run.agent_id,
            &trace_id,
            scene.as_str(),
            "success",
            started.elapsed().as_millis() as u64,
            None,
        ),
    )
    .await;

    CompactOutcome {
        final_text,
        compacted_summary,
        compacted_memory_id,
    }
}

/// 轮次耗尽收尾：用独立的总结预算争取一句给用户的最后回复
///
/// 只认 `<user_reply>` 标记；缺失时用 [`FORCED_REPLY_FALLBACK`]，绝不把内部摘要
/// 泄漏给用户。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn forced_reply_compaction(
    brain: &dyn ThinkBrain,
    options: &ModelCallOptions,
    tools: Vec<ToolDescriptor>,
    run: &SomaRun,
    messages: &[ChatMessage],
    summary_max_rounds: usize,
    memory: Option<&dyn TurnMemory>,
    token_budget: Option<usize>,
) -> String {
    let outcome = run_compact_loop(
        brain,
        options,
        tools,
        run,
        CompactMode::ForcedReply,
        messages,
        summary_max_rounds.max(1),
        memory,
        token_budget,
    )
    .await;
    extract_user_reply(&outcome.final_text).unwrap_or_else(|| FORCED_REPLY_FALLBACK.to_string())
}

/// 正常收尾归档的压缩轮次预算（说明：与溢出回环共用 [`COMPACT_MAX_ROUNDS`]）
pub(crate) const ARCHIVE_MAX_ROUNDS: usize = COMPACT_MAX_ROUNDS;
