//! 慢通路思考会话：大脑 ↔ 工具回路的轮次状态机
//!
//! 会话只负责编排：等输入 → 调大脑（流式）→ 派发工具调用 → 等回执 → 再调大脑，
//! 最终答复经 [`OrganismAction::Reply`] 交效应器。上下文拼装、模型协议、工具执行
//! 全部在端口之外；外部新消息与工具回执在收件箱汇合，由会话在轮次边界自决吸收。

use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, TokenUsage};
use crate::models::message::Message;
use crate::service::domain::runtime::compaction::{CompactMode, measure_turn_chain};
use crate::service::domain::runtime::soma::{CancelToken, Processor, RunContext, Session, SomaRun};
use crate::service::domain::runtime::soma_business::compaction::{
    ARCHIVE_MAX_ROUNDS, CompactOutcome, MAX_OVERFLOW_COMPACTIONS, TurnMemory,
    forced_reply_compaction, run_compact_loop,
};
use crate::service::domain::runtime::soma_business::think::CompactedTurn;
use crate::service::domain::runtime::soma_business::{
    OrganismAction, OrganismSignal, ThinkBrain, ThinkContext, ThinkDelta, ThinkError, ThinkRequest,
};
use async_trait::async_trait;
use common::error::{Result, err};
use std::collections::HashSet;
use std::sync::Arc;

/// 慢通路处理器：每次 Run 打开一个独立的 [`ThinkSession`]
pub struct ThinkProcessor {
    context: Arc<dyn ThinkContext>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    max_rounds: Option<usize>,
    context_threshold: u64,
    summary_max_rounds: Option<usize>,
    turn_memory: Option<Arc<dyn TurnMemory>>,
}

impl ThinkProcessor {
    /// 装配处理器（上下文端口 + 大脑端口 + 模型调用参数）
    pub fn new(
        context: Arc<dyn ThinkContext>,
        brain: Arc<dyn ThinkBrain>,
        options: ModelCallOptions,
    ) -> Self {
        Self {
            context,
            brain,
            options,
            max_rounds: None,
            context_threshold: 0,
            summary_max_rounds: None,
            turn_memory: None,
        }
    }

    /// 设置单次 Run 最大思考轮次
    pub fn with_max_rounds(mut self, max_rounds: usize) -> Self {
        self.max_rounds = Some(max_rounds);
        self
    }

    /// 设置上下文溢出压缩阈值（输入 token；0 = 不启用）
    pub(crate) fn with_context_threshold(mut self, threshold: u64) -> Self {
        self.context_threshold = threshold;
        self
    }

    /// 设置轮次耗尽收尾的总结轮次预算
    pub(crate) fn with_summary_max_rounds(mut self, rounds: usize) -> Self {
        self.summary_max_rounds = Some(rounds);
        self
    }

    /// 注入收尾记忆端口（压缩落库 / 轻量记账 / 归档分流）
    pub(crate) fn with_turn_memory(mut self, memory: Arc<dyn TurnMemory>) -> Self {
        self.turn_memory = Some(memory);
        self
    }
}

impl Processor<OrganismSignal, OrganismAction> for ThinkProcessor {
    fn name(&self) -> &str {
        "think-processor"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        Ok(Box::new(ThinkSession {
            context: self.context.clone(),
            brain: self.brain.clone(),
            options: self.options.clone(),
            max_rounds: self.max_rounds.unwrap_or_else(|| {
                crate::config::try_get()
                    .map(|config| config.agent.max_thinking_rounds)
                    .unwrap_or(365)
            }),
            context_threshold: self.context_threshold,
            summary_max_rounds: self.summary_max_rounds.unwrap_or(3),
            turn_memory: self.turn_memory.clone(),
            messages: Vec::new(),
            opened: false,
            reply_target: None,
            anchor: None,
            supplemental: Vec::new(),
            awaiting: HashSet::new(),
            pending: Vec::new(),
            rounds: 0,
            last_input_tokens: 0,
            overflow_compactions: 0,
            compacted: None,
        }))
    }
}

/// 一轮模型调用的走向
enum RoundOutcome {
    /// 已产出最终答复（或空内容收尾），等轮后检查点决定是否继续
    Final(String),
    /// 已派出工具调用，等回执补齐
    ToolCalls,
    /// 被取消，会话安静退出
    Cancelled,
    /// 模型调用失败
    Failed(String),
}

struct ThinkSession {
    context: Arc<dyn ThinkContext>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    max_rounds: usize,
    context_threshold: u64,
    summary_max_rounds: usize,
    turn_memory: Option<Arc<dyn TurnMemory>>,
    /// 当前对话（随工具往返与补充消息增长）
    messages: Vec<ChatMessage>,
    /// 是否已按首条消息装配过首轮对话
    opened: bool,
    /// 最近一条接收到的消息（最终答复的交付对象）
    reply_target: Option<Arc<Message>>,
    /// 触发本次 Run 的锚点消息（溢出压缩后重建对话沿用它）
    anchor: Option<Arc<Message>>,
    /// 本次 Run 内收到的补充消息渲染结果（压缩重建后重新追加，不丢输入）
    supplemental: Vec<ChatMessage>,
    /// 已发出 `ToolCall`、尚待回执的 call_id
    awaiting: HashSet<String>,
    /// 等待工具回执期间到达的补充消息：待回执补齐后再并入对话，
    /// 保证 `assistant(tool_calls)` 后紧跟对应的 `tool` 消息
    pending: Vec<ChatMessage>,
    /// 本 Run 已完成的模型调用轮数（轮次级投影的 0 基序号）
    rounds: usize,
    /// 最近一轮模型调用的输入 token（上下文溢出判定口径）
    last_input_tokens: u64,
    /// 本 Run 已执行的溢出压缩次数（终止性护栏）
    overflow_compactions: usize,
    /// 当前生效的压缩上下文（重建对话用）
    compacted: Option<CompactedTurn>,
}

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for ThinkSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let cancel = cx.cancel_token();
        let run = cx.run().clone();
        let mut ready = false;
        loop {
            // 收集阶段：攒够「有输入且没有未决工具调用」才进入下一轮模型调用
            while !ready {
                let Some(signal) = recv(&cx, &cancel).await else {
                    return Ok(());
                };
                ready = self.accept(&run, signal).await?;
            }
            // 轮前检查点：非阻塞吸收箱内已到达的输入（连发消息一次带走）
            while let Some(signal) = cx.inbox().try_recv() {
                let _ = self.accept(&run, signal).await?;
            }
            // 上下文溢出：先压缩回环（优先级高于轮次上限，与旧退出策略一致）
            if self.needs_overflow_compaction() {
                self.compact_overflow(&run).await?;
                continue;
            }
            // 轮次耗尽：不再发起主循环模型调用，转总结收尾并给用户兜底回复
            if self.rounds >= self.max_rounds {
                self.finish_exhausted(&cx, &run).await?;
                return Ok(());
            }
            match self.think_round(&cx, &run, &cancel).await? {
                RoundOutcome::Cancelled => return Ok(()),
                RoundOutcome::Failed(reason) => {
                    return Err(err!(Internal, "思考失败: {reason}"));
                }
                RoundOutcome::ToolCalls => ready = false,
                RoundOutcome::Final(content) => {
                    self.after_final(&run, &content).await;
                    // 轮后检查点：有补充输入就继续下一轮，否则会话结束
                    let mut more = false;
                    while let Some(signal) = cx.inbox().try_recv() {
                        if self.accept(&run, signal).await? {
                            more = true;
                        }
                    }
                    if !more {
                        return Ok(());
                    }
                    ready = true;
                }
            }
        }
    }
}

impl ThinkSession {
    /// 是否已到上下文溢出阈值（需先压缩再进入下一轮）
    fn needs_overflow_compaction(&self) -> bool {
        self.context_threshold > 0 && self.last_input_tokens >= self.context_threshold
    }

    /// 溢出压缩回环：压缩当前工作对话并重建首轮对话，随后继续主循环
    async fn compact_overflow(&mut self, run: &SomaRun) -> Result<()> {
        if self.overflow_compactions >= MAX_OVERFLOW_COMPACTIONS {
            return Err(err!(
                Internal,
                "上下文溢出压缩达到上限（{MAX_OVERFLOW_COMPACTIONS} 次），停止本轮回环"
            ));
        }
        self.overflow_compactions += 1;
        self.last_input_tokens = 0;
        let Some(anchor) = self.anchor.clone() else {
            return Ok(());
        };
        crate::log_info!(
            &run.ctx,
            "soma.think",
            agent_id = %run.agent_id,
            run_id = %run.run_id,
            threshold = self.context_threshold,
            compaction = self.overflow_compactions,
            "上下文接近上限，执行溢出压缩"
        );
        let outcome = self.run_compaction(run, CompactMode::Overflow).await;
        self.reopen_with_compaction(run, &anchor, outcome).await
    }

    /// 运行一次压缩 / 总结循环（返回最终文本与摘要落库结果）
    async fn run_compaction(&self, run: &SomaRun, mode: CompactMode) -> CompactOutcome {
        run_compact_loop(
            self.brain.as_ref(),
            &self.options,
            self.context.tools(),
            run,
            mode,
            &self.messages,
            ARCHIVE_MAX_ROUNDS,
            self.turn_memory.as_deref(),
        )
        .await
    }

    /// 压缩后按「锚点消息 + 压缩上下文 + 本轮补充消息」重建首轮对话
    async fn reopen_with_compaction(
        &mut self,
        run: &SomaRun,
        anchor: &Message,
        outcome: CompactOutcome,
    ) -> Result<()> {
        let compacted = match outcome.compacted_summary {
            Some(summary) => {
                let past_memories = match self.turn_memory.as_deref() {
                    Some(memory) => {
                        memory
                            .past_memories(run, outcome.compacted_memory_id.as_deref())
                            .await
                    }
                    None => Vec::new(),
                };
                Some(CompactedTurn {
                    summary,
                    past_memories,
                })
            }
            None => None,
        };
        let mut fresh = self.context.open(run, anchor, compacted.as_ref()).await?;
        fresh.extend(self.supplemental.iter().cloned());
        self.messages = fresh;
        self.compacted = compacted;
        self.awaiting.clear();
        self.pending.clear();
        Ok(())
    }

    /// 轮次耗尽收尾：用独立总结预算争取给用户一句最后回复
    async fn finish_exhausted(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
    ) -> Result<()> {
        crate::log_warn!(
            &run.ctx,
            "soma.think",
            agent_id = %run.agent_id,
            run_id = %run.run_id,
            rounds = self.rounds,
            max_rounds = self.max_rounds,
            "达到最大思考轮次上限，进入总结收尾"
        );
        let content = forced_reply_compaction(
            self.brain.as_ref(),
            &self.options,
            self.context.tools(),
            run,
            &self.messages,
            self.summary_max_rounds,
            self.turn_memory.as_deref(),
        )
        .await;
        if let Some(to) = self.reply_target.clone() {
            cx.emit_action(OrganismAction::Reply { to, content })?;
        }
        Ok(())
    }

    /// 正常收尾记账：简单轮次轻量原文落档，复杂轮次后台总结归档
    async fn after_final(&self, run: &SomaRun, reply: &str) {
        let Some(memory) = self.turn_memory.clone() else {
            return;
        };
        let Some(anchor) = self.anchor.as_ref() else {
            return;
        };
        let user_message = anchor.content().to_string();
        let chain = measure_turn_chain(&self.messages, self.rounds, &user_message, reply);
        if !memory.should_archive(run, &chain).await {
            let quick_id = memory.save_quick_turn(run, &user_message, reply).await;
            crate::log_info!(
                &run.ctx,
                "soma.think",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                quick_memory_id = ?quick_id,
                "正常收尾：轻量记忆落档"
            );
            return;
        }
        // 归档总结不阻塞 Final 交付：后台执行，失败仅留痕（与旧链路同取舍）
        let brain = self.brain.clone();
        let options = self.options.clone();
        let tools = self.context.tools();
        let messages = self.messages.clone();
        let run = run.clone();
        tokio::spawn(async move {
            let outcome = run_compact_loop(
                brain.as_ref(),
                &options,
                tools,
                &run,
                CompactMode::TurnArchive,
                &messages,
                ARCHIVE_MAX_ROUNDS,
                Some(memory.as_ref()),
            )
            .await;
            if outcome.compacted_summary.is_some() {
                crate::log_info!(
                    &run.ctx,
                    "soma.think",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    "正常收尾：后台归档总结完成"
                );
            } else {
                crate::log_warn!(
                    &run.ctx,
                    "soma.think",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    "正常收尾：后台归档未产出摘要，本轮工作未沉淀"
                );
            }
        });
    }

    /// 吸收一条收件箱信号；返回「是否可以进入下一轮模型调用」
    async fn accept(&mut self, run: &SomaRun, signal: OrganismSignal) -> Result<bool> {
        match signal {
            OrganismSignal::Message { message, .. } => {
                if self.opened {
                    let rendered = self.context.render(&message);
                    self.supplemental.push(rendered.clone());
                    if self.awaiting.is_empty() {
                        self.messages.push(rendered);
                    } else {
                        self.pending.push(rendered);
                    }
                } else {
                    self.anchor = Some(message.clone());
                    self.messages = self.context.open(run, &message, None).await?;
                    self.opened = true;
                }
                self.reply_target = Some(message);
                Ok(self.awaiting.is_empty())
            }
            OrganismSignal::ToolResult {
                call_id, content, ..
            } => {
                if !self.awaiting.remove(&call_id) {
                    crate::log_warn!(
                        &run.ctx,
                        "soma.think",
                        agent_id = %run.agent_id,
                        run_id = %run.run_id,
                        call_id = %call_id,
                        "收到未在等待中的工具结果，已忽略"
                    );
                    return Ok(false);
                }
                self.messages.push(ChatMessage::tool(call_id, content));
                if !self.awaiting.is_empty() {
                    return Ok(false);
                }
                self.messages.append(&mut self.pending);
                Ok(true)
            }
            // 路由错投的其它信号：不进入思考对话
            OrganismSignal::ReflexFrame { .. } | OrganismSignal::ToolCall { .. } => Ok(false),
        }
    }

    /// 发起一轮流式思考并按终态更新对话状态
    async fn think_round(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<RoundOutcome> {
        if cancel.is_cancelled() {
            return Ok(RoundOutcome::Cancelled);
        }
        let request = ThinkRequest {
            messages: self.messages.clone(),
            tools: self.context.tools(),
            options: self.options.clone(),
        };
        let reasoning_acc = std::sync::Mutex::new(String::new());
        let round_started = std::time::Instant::now();
        let result = {
            let on_delta = |delta: ThinkDelta| {
                if !delta.reasoning.is_empty()
                    && let Ok(mut acc) = reasoning_acc.lock()
                {
                    acc.push_str(&delta.reasoning);
                }
                let action = OrganismAction::ThinkDelta {
                    content: delta.content,
                    reasoning: delta.reasoning,
                };
                if let Err(e) = cx.emit_action(action) {
                    crate::log_warn!(&run.ctx, "soma.think", error = %e, "思考增量投递失败");
                }
            };
            self.brain
                .stream(run, request, &on_delta, cancel.clone())
                .await
        };
        if cancel.is_cancelled() {
            return Ok(RoundOutcome::Cancelled);
        }
        let streamed_reasoning = match reasoning_acc.into_inner() {
            Ok(text) => text,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 与旧轮次投影同口径：优先取模型返回的可读推理摘要（Responses 协议），
        // 无摘要时回退到流式推理增量拼接（Chat Completions 流式场景）。
        let reasoning = match &result {
            Ok(result) => {
                let summaries = reasoning_summaries(result);
                if summaries.is_empty() {
                    streamed_reasoning
                } else {
                    summaries.join("\n")
                }
            }
            Err(_) => streamed_reasoning,
        };
        let thinking_intensity = self.options.thinking_intensity.map(|v| v.score());
        let duration_ms = round_started.elapsed().as_millis() as u64;
        let usage = match &result {
            Ok(ok) => ok.usage().clone(),
            Err(_) => TokenUsage::default(),
        };
        // 溢出判定口径与旧 `context_overflow` 策略一致：取最近一轮的输入 token 数
        self.last_input_tokens = usage.input_tokens;
        match result {
            Err(ThinkError::Cancelled) => Ok(RoundOutcome::Cancelled),
            Err(ThinkError::Failed(reason)) => Ok(RoundOutcome::Failed(reason)),
            Ok(ThinkResult::Final { content, .. }) => {
                self.emit_round(
                    cx,
                    reasoning,
                    &content,
                    thinking_intensity,
                    0,
                    usage,
                    duration_ms,
                )?;
                self.finish_with_reply(cx, &content)?;
                Ok(RoundOutcome::Final(content))
            }
            Ok(ThinkResult::ToolCall {
                content,
                tool_calls,
                reasoning_items,
                ..
            }) => {
                let round_content = content.clone().unwrap_or_default();
                let tool_call_count = tool_calls.len();
                self.emit_round(
                    cx,
                    reasoning,
                    &round_content,
                    thinking_intensity,
                    tool_call_count,
                    usage,
                    duration_ms,
                )?;
                if tool_calls.is_empty() {
                    self.finish_with_reply(cx, &round_content)?;
                    return Ok(RoundOutcome::Final(round_content));
                }
                // Responses 协议：推理项必须原样回传下一轮，顺序在助手消息之前
                for item in reasoning_items {
                    self.messages.push(ChatMessage::reasoning(item));
                }
                self.messages.push(ChatMessage::Assistant {
                    content: content.filter(|c| !c.trim().is_empty()),
                    tool_calls: Some(tool_calls.clone()),
                });
                self.awaiting.clear();
                for call in tool_calls {
                    self.awaiting.insert(call.id.clone());
                    cx.emit_signal(OrganismSignal::tool_call(
                        call.id,
                        call.name,
                        call.arguments,
                    ))?;
                }
                Ok(RoundOutcome::ToolCalls)
            }
        }
    }

    /// 发出一条轮次级思考输出动作（投影效应器据此发布 AOP 事件）
    #[allow(clippy::too_many_arguments)]
    fn emit_round(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        reasoning: String,
        content: &str,
        thinking_intensity: Option<u8>,
        tool_call_count: usize,
        usage: TokenUsage,
        duration_ms: u64,
    ) -> Result<()> {
        let round = self.rounds;
        self.rounds += 1;
        cx.emit_action(OrganismAction::ThinkRound {
            round,
            reasoning,
            content: content.to_string(),
            thinking_intensity,
            tool_call_count,
            usage,
            duration_ms,
        })
    }

    /// 把本轮终态答复交给效应器（空正文也交：效应器负责抑制发送并触发收尾）
    fn finish_with_reply(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        content: &str,
    ) -> Result<()> {
        if let Some(to) = self.reply_target.clone() {
            cx.emit_action(OrganismAction::Reply {
                to,
                content: content.to_string(),
            })?;
        }
        if !content.trim().is_empty() {
            self.messages.push(ChatMessage::assistant(content));
        }
        Ok(())
    }
}

/// 提取模型返回的可读推理摘要（`encrypted_content` 绝不进入投影/轨迹）
fn reasoning_summaries(result: &ThinkResult) -> Vec<String> {
    result
        .reasoning_items()
        .iter()
        .flat_map(|item| item.summary.iter())
        .filter(|summary| !summary.is_empty())
        .cloned()
        .collect()
}

/// 等一条收件箱信号；取消优先于入队信号
async fn recv(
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
#[path = "think_tests.rs"]
mod tests;
