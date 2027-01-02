//! 慢通路思考会话：大脑 ↔ 工具回路的轮次状态机
//!
//! 会话只负责编排：等输入 → 调大脑（流式）→ 派发工具调用 → 等回执 → 再调大脑，
//! 最终答复经 [`OrganismAction::Reply`] 交效应器。上下文拼装、模型协议、工具执行
//! 全部在端口之外；外部新消息与工具回执在收件箱汇合，由会话在轮次边界自决吸收。

use crate::models::cortex_types::{ChatMessage, ModelCallOptions};
use crate::models::message::{Message, MessagePo};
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
use common::enums::{MessageRole, MessageType};
use common::error::{Result, err};
use std::collections::HashSet;
use std::sync::Arc;

/// 慢通路处理器：每次 Run 打开一个独立的 [`ThinkSession`]
pub struct ThinkProcessor {
    context: Arc<dyn ThinkContext>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    max_rounds: Option<usize>,
    /// 输入 token 水位（0 = 不启用；由 `text_budget::think_input_token_threshold` 派生）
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
    ///
    /// 统一走 `text_budget::think_input_token_threshold` 单一真相源
    /// （容量份额 + 上游 1 MiB 字符折算的 token 硬顶）；0 / 未配 ⇒ 不启用。
    pub(crate) fn with_context_threshold(mut self, threshold: u64) -> Self {
        self.context_threshold = if threshold == 0 {
            0
        } else {
            crate::pkg::text_budget::think_input_token_threshold(Some(threshold)).unwrap_or(0)
                as u64
        };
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
            voice_turn: None,
            voice_pending: None,
        }))
    }
}

/// 一次语音发言（turn）的会话状态
///
/// 语音通话的提交单位是「一次发言」而不是「一段」：段到 → 拼进 `transcript`
/// （替换对话里的 user 文本，不新开 turn）；大脑 Final → 提交点写一条 user
/// （turn 全文）+ 一条 assistant，直接 `Processed`。
struct VoiceTurn {
    /// 通话锚（= 通话任务 ID）
    voice_id: String,
    /// 本 turn 最后一段的序号（提交时带给 `VoiceTurn` 动作）
    seq: u64,
    /// 本次发言的全文（段拼接）
    transcript: String,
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
    /// 输入 token 水位（0 = 不启用；发请求前估算与模型回报共用同一口径）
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
    /// 语音 turn 状态（`Some` = 本 Run 是语音发言，提交点走 `VoiceTurn` 而非 `Reply`）
    voice_turn: Option<VoiceTurn>,
    /// 挂起的语音段（C10）：本 Run 已有非语音对话在跑时到达的 `Utterance`，
    /// 不丢弃而是暂存于此，Run 结束时原样重投（`take` 后 `emit_signal` → 新 Run）。
    /// 只留最新一条：耳侧每次发来的都是「本 turn 至此刻的全文」，最新即最全。
    voice_pending: Option<OrganismSignal>,
}

/// 按总 token 水位扣除不可压缩的工具底座，得压缩请求里 messages 的 token 上界
///
/// 工具描述符在压缩请求中原样存在、压缩动不了；若把它算进 messages 预算，
/// 每次重建都会立刻再次超限，连烧 `MAX_OVERFLOW_COMPACTIONS` 次后误报失败。
/// 底座已超容量 ⇒ `None`（压缩无解，不裁），由 `compact_overflow` 前置守卫终止。
fn message_token_budget(
    threshold: u64,
    tools: &[crate::models::cortex_types::ToolDescriptor],
) -> Option<usize> {
    if threshold == 0 {
        return None;
    }
    let budget = (threshold as usize).saturating_sub(super::think_budget::tools_tokens(tools));
    (budget > 0).then_some(budget)
}

/// 同一轮同一请求的最大重试次数（≤2；总尝试 ≤3）——判据 R2
pub(crate) const THINK_MAX_RETRIES: u32 = 2;
/// 重试退避基数（毫秒）：第 1 次重试 200ms、第 2 次 400ms（指数）
pub(crate) const THINK_RETRY_BASE_BACKOFF_MS: u64 = 200;
/// 重试退避指数部分的硬上限（毫秒）
pub(crate) const THINK_RETRY_MAX_BACKOFF_MS: u64 = 1_000;

/// 第 `attempt` 次重试（1 基）的退避毫秒：指数 + 抖动（0..=BASE/2）
///
/// 纯函数：`jitter_nanos` 由调用方取自时钟低位，便于单测钉上下界。
/// 上界 = `MAX_BACKOFF + BASE/2` = 1100ms（两次重试总和 ≤ 1.5s，不拖长思考）。
pub(crate) fn think_retry_backoff_ms(attempt: u32, jitter_nanos: u64) -> u64 {
    let shift = attempt.saturating_sub(1).min(16);
    let exp = THINK_RETRY_BASE_BACKOFF_MS.saturating_mul(1u64 << shift);
    let capped = exp.min(THINK_RETRY_MAX_BACKOFF_MS);
    let jitter = jitter_nanos % (THINK_RETRY_BASE_BACKOFF_MS / 2 + 1);
    capped.saturating_add(jitter)
}

/// 取本机时钟低位作抖动源（零新依赖；不要求高质量随机）
fn retry_jitter_nanos(attempt: u32) -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    nanos ^ (u64::from(attempt).wrapping_mul(0x9E37_79B9))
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
            Ok(LoopEnd::Cancelled) if self.voice_turn.is_some() => {
                // 语音 barge-in 是正常会话语义（用户重说一句），不是异常中断：
                // 不写「异常中断」短期记忆，否则每次打断都会刷一条「被取消的任务」。
                crate::log_info!(
                    &run.ctx,
                    "soma.think",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    rounds = self.rounds,
                    "语音 barge-in：取消当前思考（不写异常中断存档）"
                );
            }
            Ok(LoopEnd::Cancelled) => {
                self.save_abort(&run, AbortKind::Cancelled, None).await;
            }
            Err(e) => {
                self.save_abort(&run, AbortKind::Error, Some(e.msg.as_str()))
                    .await;
            }
            Ok(LoopEnd::Completed) => {}
        }
        // C10 hold 的出口：本 Run 结束（Final / 轮次耗尽 / 取消 / 失败）时，把挂起的
        // 语音段 `take` 出来原样重投。走 `emit_signal` 而非改自身状态：RunDriver 在
        // 会话返回后按序冲刷输出，此时槽位已 closing → 中枢为它唤醒一个新 Run。
        if let Some(pending) = self.voice_pending.take() {
            crate::log_info!(
                &run.ctx,
                "soma.think",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                "本 Run 结束：重投挂起的语音段（唤醒新 Run）"
            );
            if let Err(e) = cx.emit_signal(pending) {
                crate::log_warn!(
                    &run.ctx,
                    "soma.think",
                    agent_id = %run.agent_id,
                    run_id = %run.run_id,
                    error = %e,
                    "重投挂起语音段失败（信号丢弃）"
                );
            }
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
                    // 语音：一次发言 = 一个 Run（不把后续发言并进同一次提交）
                    if self.voice_turn.is_some() {
                        return Ok(LoopEnd::Completed);
                    }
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
    /// 是否已到上下文 token 溢出阈值（需先压缩再进入下一轮）
    ///
    /// 同一 token 口径的两道闸（0 = 不启用）：
    /// - 发请求前：`estimate_tokens(messages + tools) >= context_threshold`
    ///   （「请求先把上游撞爆、last_input_tokens 来不及涨」的那道闸，判据 R6）；
    /// - 发请求后：模型回报的 `last_input_tokens >= context_threshold`。
    ///
    /// 工具底座已单独 ≥ 阈值时跳过前置闸：压缩 messages 解决不了，避免空转。
    fn needs_overflow_compaction(&self) -> bool {
        if self.context_threshold == 0 {
            return false;
        }
        if self.last_input_tokens >= self.context_threshold {
            return true;
        }
        let tools = self.context.tools();
        if super::think_budget::tools_tokens(&tools) as u64 >= self.context_threshold {
            return false;
        }
        super::think_budget::estimate_think_input_tokens(&self.messages, &tools) as u64
            >= self.context_threshold
    }

    /// 溢出压缩回环：压缩当前工作对话并重建首轮对话，随后继续主循环
    async fn compact_overflow(&mut self, run: &SomaRun) -> Result<()> {
        if self.context_threshold > 0 {
            let tools = self.context.tools();
            let tools_cost = super::think_budget::tools_tokens(&tools) as u64;
            if tools_cost >= self.context_threshold {
                return Err(err!(
                    Internal,
                    "工具描述符底座已超上下文容量（{tools_cost} token ≥ {}），压缩无法收敛",
                    self.context_threshold
                ));
            }
        }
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
        self.reopen_with_compaction(run, &anchor, outcome).await?;
        if self.context_threshold > 0 {
            let tools = self.context.tools();
            let after =
                super::think_budget::estimate_think_input_tokens(&self.messages, &tools) as u64;
            if after >= self.context_threshold {
                return Err(err!(
                    Internal,
                    "上下文压缩后仍超容量（{after} token ≥ {}），停止本轮回环",
                    self.context_threshold
                ));
            }
        }
        Ok(())
    }

    /// 运行一次压缩 / 总结循环（返回最终文本与摘要落库结果）
    async fn run_compaction(&self, run: &SomaRun, mode: CompactMode) -> CompactOutcome {
        let tools = self.context.tools();
        let token_budget = message_token_budget(self.context_threshold, &tools);
        run_compact_loop(
            self.brain.as_ref(),
            &self.options,
            tools,
            run,
            mode,
            &self.messages,
            ARCHIVE_MAX_ROUNDS,
            self.turn_memory.as_deref(),
            token_budget,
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
        let tools = self.context.tools();
        let token_budget = message_token_budget(self.context_threshold, &tools);
        let summary = forced_reply_compaction(
            self.brain.as_ref(),
            &self.options,
            tools,
            run,
            &self.messages,
            self.summary_max_rounds,
            self.turn_memory.as_deref(),
            token_budget,
        )
        .await;
        let content = format!("{}{summary}", exhausted_final_notice(self.max_rounds));
        if let Some(turn) = &self.voice_turn {
            // 总结走 `run_compact_loop`（空回调、不产增量）——语音 Run 的这段正文
            // 从未经 `ThinkDelta` 抵达口器官。这里在收尾边界（VoiceSpeechEnd）之前
            // 补一条 ThinkDelta，否则「轮次耗尽的最后一句」只有文字、没有声音。
            if !content.trim().is_empty() {
                cx.emit_action(OrganismAction::ThinkDelta {
                    content: content.clone(),
                    reasoning: String::new(),
                })?;
            }
            return self.emit_voice_turn(cx, turn, &content);
        }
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
        let token_budget = message_token_budget(self.context_threshold, &tools);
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
                token_budget,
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
            OrganismSignal::Utterance {
                voice_id,
                seq,
                content,
                ctx,
            } => {
                let text = content.as_text().to_string();
                match self.voice_turn.as_mut() {
                    Some(turn) => {
                        // 同一 turn 内追加（大脑回应前到达）：不新开 turn。
                        // 耳侧发来的 `Utterance` 内容恒为「本 turn 至此刻的全文」（段在耳侧
                        // 拼接），所以这里是**用最新全文替换**而不是追加（追加会重复）。
                        // 对话里的 user 文本同步替换成全文（下一轮模型看到的即全文）
                        turn.seq = seq;
                        turn.transcript = text;
                        let anchor =
                            voice_anchor(run, &voice_id, seq, &turn.transcript, ctx.as_deref());
                        self.anchor = Some(Arc::new(anchor.clone()));
                        self.reply_target = Some(Arc::new(anchor));
                        if let Some(index) = self
                            .messages
                            .iter()
                            .rposition(|message| matches!(message, ChatMessage::User { .. }))
                        {
                            self.messages[index] = ChatMessage::user(turn.transcript.clone());
                        }
                        Ok(self.awaiting.is_empty())
                    }
                    None if !self.opened => {
                        let anchor =
                            Arc::new(voice_anchor(run, &voice_id, seq, &text, ctx.as_deref()));
                        self.anchor = Some(anchor.clone());
                        self.messages = self.context.open(run, &anchor, None).await?;
                        self.opened = true;
                        self.reply_target = Some(anchor.clone());
                        self.voice_turn = Some(VoiceTurn {
                            voice_id,
                            seq,
                            transcript: text,
                        });
                        Ok(self.awaiting.is_empty())
                    }
                    None => {
                        // 已有非语音对话在跑（消息先到）：本 Run 不并入语音 turn，
                        // 但段不丢（C10 hold）：暂存 pending 槽，Run 结束时重投。
                        crate::log_info!(
                            &run.ctx,
                            "soma.think",
                            agent_id = %run.agent_id,
                            run_id = %run.run_id,
                            seq = seq,
                            "语音段到达时本 Run 已有非语音对话：挂起 pending，Run 结束后重投"
                        );
                        self.voice_pending =
                            Some(OrganismSignal::utterance(voice_id, seq, content, ctx));
                        Ok(false)
                    }
                }
            }
            // 路由错投的其它信号：不进入思考对话
            OrganismSignal::ReflexFrame { .. }
            | OrganismSignal::ToolCall { .. }
            | OrganismSignal::Settle { .. }
            | OrganismSignal::ReflexGuidance { .. }
            | OrganismSignal::VoiceStream { .. }
            | OrganismSignal::VoiceTurnCommitted { .. } => Ok(false),
        }
    }

    /// 一轮流式思考 + 有界重试（判据 R2/R3/R4/R5）
    ///
    /// 重试门槛严格：`retryable && !streamed`。
    /// - `retryable` 只对 [`ThinkError::Transient`] 为真（传输层断流 / 空闲超时）；
    ///   鉴权 / 400 / 内容过滤 / 截断 / 限流（429）/ 5xx 均不是 `Transient` ⇒ 本层 0 次重试
    ///   （限流与 5xx 交既有 consumer nack / AOP 重投通道，不叠第二层）。
    /// - `streamed` 为真（已吐正文/推理增量，或已「就绪即派」出工具调用）⇒ 不重试，
    ///   避免重复投递可见文本、重复派同一 `tool_call_id`。
    /// - 最多重试 [`THINK_MAX_RETRIES`] 次（总尝试 ≤ 3），指数退避 + 抖动；
    ///   每次重试打一条 warn（attempt / max / backoff_ms / reason 四要素）。
    /// - 失败轮不 `emit_round`、不写 `self.rounds`、不动 `self.messages` ⇒
    ///   重试不重跑已完成轮次、不重复写 round 事件；`save_abort` / `abort_brief`
    ///   只在重试耗尽后由 `Session::run` 走首次失败的同一路径。
    async fn think_round_with_retry(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<super::round_runner::RoundStep> {
        let mut retries: u32 = 0;
        loop {
            let step = super::round_runner::run_round(
                self.brain.as_ref(),
                &self.options,
                self.context.tools(),
                cx,
                run,
                &mut self.messages,
                self.rounds,
                cancel,
                // 本会话持有 awaiting 并对账终态 ⇒ 开启「工具就绪即派」
                true,
            )
            .await?;
            let reason = match &step.turn {
                super::round_runner::RoundTurn::Failed(reason) => Some(reason.as_str()),
                _ => None,
            };
            let can_retry = step.retryable
                && !step.streamed
                && retries < THINK_MAX_RETRIES
                && !cancel.is_cancelled();
            let (Some(reason), true) = (reason, can_retry) else {
                return Ok(step);
            };
            retries += 1;
            let backoff_ms = think_retry_backoff_ms(retries, retry_jitter_nanos(retries));
            crate::log_warn!(
                &run.ctx,
                "soma.think",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                attempt = retries,
                max = THINK_MAX_RETRIES,
                backoff_ms = backoff_ms,
                reason = %reason,
                "思考瞬态失败，本轮内重试"
            );
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
        }
    }

    /// 发起一轮流式思考并按终态更新对话状态
    async fn think_round(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<RoundOutcome> {
        let step = self.think_round_with_retry(cx, run, cancel).await?;
        let early_dispatched = step.early_dispatched;
        match step.turn {
            super::round_runner::RoundTurn::Cancelled => Ok(RoundOutcome::Cancelled),
            super::round_runner::RoundTurn::Failed(reason) => Ok(RoundOutcome::Failed(reason)),
            super::round_runner::RoundTurn::Final { content } => {
                self.rounds += 1;
                self.last_input_tokens = step.input_tokens;
                // 早派过、但模型最终给了 Final（终态没有 tool_calls）：以终态为准，
                // 早派那次撤不回，只 warn 留痕（其回执会被当「未在等待中」忽略）
                for call in &early_dispatched {
                    crate::log_warn!(
                        &run.ctx,
                        "soma.think",
                        agent_id = %run.agent_id,
                        run_id = %run.run_id,
                        call_id = %call.id,
                        tool = %call.name,
                        "流式早派的工具调用未被终态确认（终态无 tool_calls），以终态为准"
                    );
                }
                self.finish_with_reply(cx, &content)?;
                Ok(RoundOutcome::Final(content))
            }
            super::round_runner::RoundTurn::ToolCalls { tool_calls } => {
                self.rounds += 1;
                self.last_input_tokens = step.input_tokens;
                self.awaiting.clear();
                // 终态是唯一权威：按 id 对账早派清单
                for call in &tool_calls {
                    // HashSet 天然幂等：早派点与终态重复带同一 id 也只登记一次
                    self.awaiting.insert(call.id.clone());
                    match early_dispatched.iter().find(|seen| seen.id == call.id) {
                        Some(early) => {
                            // 已早派 ⇒ 不重派；参数/名字不一致以终态为准 + warn 留痕
                            // （已按旧参数跑掉的那次撤不回，如实记录不静默）
                            if early.name != call.name || early.arguments != call.arguments {
                                crate::log_warn!(
                                    &run.ctx,
                                    "soma.think",
                                    agent_id = %run.agent_id,
                                    run_id = %run.run_id,
                                    call_id = %call.id,
                                    tool = %call.name,
                                    "流式早派的工具调用参数与终态不一致，以终态为准"
                                );
                            }
                        }
                        None => cx.emit_signal(OrganismSignal::tool_call(
                            call.id.clone(),
                            call.name.clone(),
                            call.arguments.clone(),
                        ))?,
                    }
                }
                // 早派过、但终态没有的 id：以终态为准，不入 awaiting
                // （其回执走既有「收到未在等待中的工具结果，已忽略」分支）
                for early in &early_dispatched {
                    if !tool_calls.iter().any(|call| call.id == early.id) {
                        crate::log_warn!(
                            &run.ctx,
                            "soma.think",
                            agent_id = %run.agent_id,
                            run_id = %run.run_id,
                            call_id = %early.id,
                            tool = %early.name,
                            "流式早派的工具调用不在终态 tool_calls 中，以终态为准"
                        );
                    }
                }
                Ok(RoundOutcome::ToolCalls)
            }
        }
    }

    /// 语音 turn 提交三连发：`VoiceTurn`（提交点）→ `VoiceTurnCommitted`（耳清段）→
    /// `VoiceSpeechEnd`（下行「口」器官冲尾句）。
    ///
    /// 三条输出走同一 `out_tx`（RunDriver 按 emit 序消费），动作再经同一串行动作
    /// worker 落序——口器官因此必定先收完本轮全部 `ThinkDelta` 再收到收尾边界。
    /// 被取消的 Run 不走到这里 ⇒ 不冲尾句、不念半截。
    fn emit_voice_turn(
        &self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        turn: &VoiceTurn,
        reply: &str,
    ) -> Result<()> {
        cx.emit_action(OrganismAction::VoiceTurn {
            voice_id: turn.voice_id.clone(),
            seq: turn.seq,
            transcript: turn.transcript.clone(),
            reply: reply.to_string(),
            produced: self.produced.clone(),
        })?;
        cx.emit_signal(OrganismSignal::voice_turn_committed(
            turn.voice_id.clone(),
            turn.seq,
        ))?;
        cx.emit_action(OrganismAction::VoiceSpeechEnd {
            voice_id: turn.voice_id.clone(),
        })?;
        Ok(())
    }

    /// 把本轮终态答复交给效应器（空正文也交：效应器负责抑制发送并触发收尾）
    fn finish_with_reply(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        content: &str,
    ) -> Result<()> {
        if let Some(turn) = &self.voice_turn {
            // 语音提交点：一次发言 = 一条消息（user 全文 + assistant，直接 Processed）
            return self.emit_voice_turn(cx, turn, content);
        }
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

/// 语音 turn 的内存锚点消息（**不落库**：消息只是提交点的记录）
///
/// 构造一条 `Message` 只是为了让 `ThinkContext::open(run, anchor, ..)` 与既有
/// `Reply { to: Arc<Message> }` 的 Message 锚零改动；id 带 `voice:` 前缀便于辨识。
fn voice_anchor(
    run: &SomaRun,
    voice_id: &str,
    seq: u64,
    text: &str,
    ctx: Option<&crate::pkg::RequestContext>,
) -> Message {
    let user_id = ctx
        .and_then(|ctx| ctx.user_id().cloned())
        .unwrap_or_default();
    let mut po = MessagePo::new(
        format!("voice:{voice_id}:{seq}"),
        run.ctx.project_id().cloned(),
        run.ctx.task_id().cloned(),
        user_id.clone(),
        run.agent_id.clone(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        text.to_string(),
        None,
        Default::default(),
        None,
        None,
        run.ctx.organization_id().cloned(),
        "voice".to_string(),
    );
    po.root_user_id = user_id;
    Message::from_po(po)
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

#[cfg(test)]
#[path = "think_early_dispatch_tests.rs"]
mod early_dispatch_tests;

#[cfg(test)]
#[path = "think_retry_tests.rs"]
mod retry_tests;
