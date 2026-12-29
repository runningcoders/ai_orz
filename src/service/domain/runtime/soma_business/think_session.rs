//! 慢通路思考会话：大脑 ↔ 工具回路的轮次状态机
//!
//! 会话只负责编排：等输入 → 调大脑（流式）→ 派发工具调用 → 等回执 → 再调大脑，
//! 最终答复经 [`OrganismAction::Reply`] 交效应器。上下文拼装、模型协议、工具执行
//! 全部在端口之外；外部新消息与工具回执在收件箱汇合，由会话在轮次边界自决吸收。

use crate::models::cortex_types::{ChatMessage, ModelCallOptions};
use crate::models::message::Message;
use crate::service::domain::runtime::compaction::{CompactMode, measure_turn_chain};
use crate::service::domain::runtime::soma::{CancelToken, Processor, RunContext, Session, SomaRun};
use crate::service::domain::runtime::soma_business::abort::{AbortKind, abort_brief};
use crate::service::domain::runtime::soma_business::compaction::{
    ARCHIVE_MAX_ROUNDS, CompactOutcome, MAX_OVERFLOW_COMPACTIONS, TurnMemory,
    forced_reply_compaction, run_compact_loop,
};
use crate::service::domain::runtime::soma_business::think::CompactedTurn;
use crate::service::domain::runtime::soma_business::{
    OrganismAction, OrganismSignal, ThinkBrain, ThinkContext,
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
            produced: Vec::new(),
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
    /// 本 Run 内工具产出的附件 / 产物（跨轮累积，跨压缩周期保留）
    ///
    /// 最终答复经 `OrganismAction::Reply.produced` 交给效应器，在哨兵判定之后、
    /// 落库之前把 final 正文漏写的 `attachment:` / `artifact:` 引用补到末尾。
    produced: Vec<crate::models::produced_resource::ProducedResource>,
}

/// 会话主循环的两种正常出口（异常出口走 `Result::Err`）
enum LoopEnd {
    /// 正常收尾（Final / 轮次耗尽总结）
    Completed,
    /// 被取消（取消令牌抢先于输入，或本轮模型调用返回取消）
    Cancelled,
}

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for ThinkSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let cancel = cx.cancel_token();
        let run = cx.run().clone();
        let result = self.run_loop(&cx, &run, &cancel).await;
        // 异常中断兜底存档：不依赖模型，把中断时刻的进度写进短期记忆
        // （正常收尾不写；无记忆端口时 `save_abort` 默认空操作，行为零变化）
        match &result {
            Ok(LoopEnd::Cancelled) => {
                self.save_abort(&run, AbortKind::Cancelled, None).await;
            }
            Err(e) => {
                self.save_abort(&run, AbortKind::Error, Some(e.msg.as_str()))
                    .await;
            }
            Ok(LoopEnd::Completed) => {}
        }
        match result {
            Ok(_) => Ok(()),
            // 失败出口把「一句话进度概览」附在错误消息尾部（新链错误被压成字符串传给
            // 消费侧，没有 field 通道；旧链走 field.extra["abort_notice"]）
            Err(mut e) => {
                let brief = abort_brief(
                    AbortKind::Error,
                    self.rounds,
                    self.tool_calls(),
                    e.is_retryable(),
                );
                e.msg = format!("{}（{brief}）", e.msg);
                Err(e)
            }
        }
    }
}

impl ThinkSession {
    /// 本轮对话里已完成的工具调用次数（兜底概览用：以工具回执条数为准）
    fn tool_calls(&self) -> usize {
        self.messages
            .iter()
            .filter(|message| matches!(message, ChatMessage::Tool { .. }))
            .count()
    }

    /// 会话主循环：等输入 → 轮前检查 → 溢出压缩 / 轮次耗尽 → 一轮思考
    async fn run_loop(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<LoopEnd> {
        let mut ready = false;
        loop {
            // 收集阶段：攒够「有输入且没有未决工具调用」才进入下一轮模型调用
            while !ready {
                let Some(signal) = recv(cx, cancel).await else {
                    return Ok(LoopEnd::Cancelled);
                };
                ready = self.accept(run, signal).await?;
            }
            // 轮前检查点：非阻塞吸收箱内已到达的输入（连发消息一次带走）
            while let Some(signal) = cx.inbox().try_recv() {
                let _ = self.accept(run, signal).await?;
            }
            // 上下文溢出：先压缩回环（优先级高于轮次上限，与旧退出策略一致）
            if self.needs_overflow_compaction() {
                self.compact_overflow(run).await?;
                continue;
            }
            // 轮次耗尽：不再发起主循环模型调用，转总结收尾并给用户兜底回复
            if self.rounds >= self.max_rounds {
                self.finish_exhausted(cx, run).await?;
                return Ok(LoopEnd::Completed);
            }
            match self.think_round(cx, run, cancel).await? {
                RoundOutcome::Cancelled => return Ok(LoopEnd::Cancelled),
                RoundOutcome::Failed(reason) => {
                    return Err(err!(Internal, "思考失败: {reason}"));
                }
                RoundOutcome::ToolCalls => ready = false,
                RoundOutcome::Final(content) => {
                    self.after_final(run, &content).await;
                    // 轮后检查点：有补充输入就继续下一轮，否则会话结束
                    let mut more = false;
                    while let Some(signal) = cx.inbox().try_recv() {
                        if self.accept(run, signal).await? {
                            more = true;
                        }
                    }
                    if !more {
                        return Ok(LoopEnd::Completed);
                    }
                    ready = true;
                }
            }
        }
    }

    /// 异常中断兜底存档（不调模型）：锚点消息即用户原始诉求，`messages` 即进度快照
    async fn save_abort(&self, run: &SomaRun, kind: AbortKind, reason: Option<&str>) {
        let Some(memory) = self.turn_memory.as_ref() else {
            return;
        };
        let Some(anchor) = self.anchor.as_ref() else {
            return;
        };
        let user_message = anchor.content().to_string();
        let memory_id = memory
            .save_abort(
                run,
                kind,
                reason,
                &user_message,
                &self.messages,
                self.rounds,
            )
            .await;
        crate::log_info!(
            &run.ctx,
            "soma.think",
            agent_id = %run.agent_id,
            run_id = %run.run_id,
            kind = kind.as_str(),
            rounds = self.rounds,
            memory_id = ?memory_id,
            "思考会话异常中断，已写兜底存档"
        );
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
    ///
    /// 产物必定带 [`exhausted_final_notice`] 标注（正常总结与
    /// [`FORCED_REPLY_FALLBACK`](super::compaction::FORCED_REPLY_FALLBACK) 两条路
    /// 统一加前缀）：轮次耗尽不是错误，仍以正常 Final 形态交效应器发出，
    /// 终态为 [`LoopEnd::Completed`]（不引入 Err / 重投）。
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
        let summary = forced_reply_compaction(
            self.brain.as_ref(),
            &self.options,
            self.context.tools(),
            run,
            &self.messages,
            self.summary_max_rounds,
            self.turn_memory.as_deref(),
        )
        .await;
        let content = format!("{}{summary}", exhausted_final_notice(self.max_rounds));
        if let Some(to) = self.reply_target.clone() {
            cx.emit_action(OrganismAction::Reply {
                to,
                content,
                produced: self.produced.clone(),
            })?;
        } else {
            crate::log_warn!(
                &run.ctx,
                "soma.think",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                rounds = self.rounds,
                max_rounds = self.max_rounds,
                "轮次耗尽但无回复对象（reply_target 为空），跳过 Reply 兜底"
            );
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
                    let rendered = self.context.render(run, &message).await;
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
                call_id,
                content,
                produced,
                ..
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
                // 本轮工具产出累积：供最终答复正文查漏补缺（跨轮 / 跨压缩周期保留）
                self.produced.extend(produced);
                self.messages.push(ChatMessage::tool(call_id, content));
                if !self.awaiting.is_empty() {
                    return Ok(false);
                }
                self.messages.append(&mut self.pending);
                Ok(true)
            }
            // 路由错投的其它信号：不进入思考对话
            OrganismSignal::ReflexFrame { .. }
            | OrganismSignal::ToolCall { .. }
            | OrganismSignal::Settle { .. }
            | OrganismSignal::ReflexGuidance { .. } => Ok(false),
        }
    }

    /// 发起一轮流式思考并按终态更新对话状态
    async fn think_round(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<RoundOutcome> {
        let step = super::round_runner::run_round(
            self.brain.as_ref(),
            &self.options,
            self.context.tools(),
            cx,
            run,
            &mut self.messages,
            self.rounds,
            cancel,
        )
        .await?;
        match step.turn {
            super::round_runner::RoundTurn::Cancelled => Ok(RoundOutcome::Cancelled),
            super::round_runner::RoundTurn::Failed(reason) => Ok(RoundOutcome::Failed(reason)),
            super::round_runner::RoundTurn::Final { content } => {
                self.rounds += 1;
                self.last_input_tokens = step.input_tokens;
                self.finish_with_reply(cx, &content)?;
                Ok(RoundOutcome::Final(content))
            }
            super::round_runner::RoundTurn::ToolCalls { tool_calls } => {
                self.rounds += 1;
                self.last_input_tokens = step.input_tokens;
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
                produced: self.produced.clone(),
            })?;
        }
        Ok(())
    }
}

/// 轮次耗尽 Final 的固定标注前缀：明示「已达上限 + 这是阶段性总结」，
/// 让用户知道这次回复不是最终结论、任务仍可在下一轮唤醒里继续。
pub(crate) fn exhausted_final_notice(max_rounds: usize) -> String {
    format!("已达最大思考轮次上限（{max_rounds} 轮），这是当前执行的阶段性总结。\n\n")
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
