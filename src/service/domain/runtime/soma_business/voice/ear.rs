//! 耳器官的通路会话：`Lane::Voice` 常驻 `VoiceSession` + 处理器 + 帧出口
//!
//! 生命周期与 `ThinkSession` 相反：一次通话一条 Run（`VoiceStream` 唤醒），
//! 跨 N 个 turn，不因 barge-in 退出——它必须继续收字节。退出只有三种：
//! 通道关闭（`VoiceInput::Close` / handler 释放句柄）、`Lane::Voice` 被显式
//! 取消（新通话顶替 / 系统 shutdown）、`shutdown` 中止。
//!
//! # 会话主循环
//!
//! ```text
//! 专属 mpsc（音频/控制/Close） ─┐
//! inbox（VoiceTurnCommitted）  ─┼─▶ select! ─▶ on_audio（切段 → ASR → Utterance）
//! cancel_token（Voice lane）    ─┘
//! ```
//!
//! - **音频字节**只从专属 mpsc 来（不进 inbox）；写端在 `VoiceEarHandle::send_audio` 里
//!   `await` 形成背压；
//! - **`VoiceTurnCommitted`**（来自 `Lane::Think` 的提交回执）走 inbox：收到即清空本 turn 的
//!   `uncommitted`，此后到达的段才是下一个 turn；
//! - 每个转写终稿 → 拼进 `uncommitted` → 全文作为一个 `Utterance` 投回中枢
//!   （`cx.cancel_lane(Lane::Think)` 先翻取消令牌，再 `emit_signal`）：
//!   - 大脑在跑（回应前 / 回应中）⇒ 取消当前 Think Run 重新想（barge-in）；
//!   - 大脑没在跑（上一轮已 Final）⇒ `cancel_lane` 返回 `false`，直接唤醒新 Run；
//!   - 是否「新 turn」**只认 commit**（`VoiceTurnCommitted`），不认段数。

use crate::pkg::RequestContext;
use crate::pkg::ws::FrameTx;
use crate::service::domain::runtime::soma::Lane;
use crate::service::domain::runtime::soma::{Processor, RunContext, Session, SomaRun};
use crate::service::domain::runtime::soma_business::signal::UtteranceContent;
use crate::service::domain::runtime::soma_business::voice::segmenter::CallPhase;
use crate::service::domain::runtime::soma_business::voice::state::{
    VoiceEarSlot, VoiceEarState, VoiceInput,
};
use crate::service::domain::runtime::soma_business::{OrganismAction, OrganismSignal};
use async_trait::async_trait;
use common::error::Result;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;

/// 文本帧出口（interim / final / 未来 retract）
///
/// 抽象成 trait 而不是直接持 `Arc<dyn FrameTx>`：`on_connected` 才拿到 tx，
/// 会话构造时还没有；离线单测也要能记录调用序（interim→final 的顺序断言载体）。
#[async_trait]
pub trait CallFrameSink: Send + Sync {
    /// 发一帧文本；`Err` 表示写端已关 / 发送失败（调用方只留痕，不重试）
    async fn send_text(&self, text: String) -> Result<()>;
}

/// 生产实现：转发到 `pkg::ws` 的帧句柄
pub struct FrameTxSink {
    tx: Arc<dyn FrameTx>,
}

impl FrameTxSink {
    /// 绑定 WS 帧句柄
    pub fn new(tx: Arc<dyn FrameTx>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl CallFrameSink for FrameTxSink {
    async fn send_text(&self, text: String) -> Result<()> {
        self.tx.send_text(text).await
    }
}

/// 通话计数（帧数 / 字节 / 切点 / 跳过 / 上游调用 / 残余丢弃）
#[derive(Debug, Default)]
pub struct CallStats {
    /// 收到的二进制帧数
    pub(crate) frames_in: AtomicUsize,
    /// 收到的音频字节数
    pub(crate) bytes_in: AtomicUsize,
    /// 判出的切点段数（含被守门跳过的段）
    pub(crate) segments_cut: AtomicUsize,
    /// 因未知容器被跳过的段数（不计数上游调用）
    pub(crate) segments_skipped: AtomicUsize,
    /// 真正发起的上游 ASR 调用次数
    pub(crate) asr_calls: AtomicUsize,
    /// 残余缓冲超限被丢弃的次数（不计数上游调用）
    pub(crate) residual_dropped: AtomicUsize,
    /// 收到的上行视觉帧数（已写入帧槽）
    pub(crate) vision_frames_in: AtomicUsize,
    /// 被丢弃的上行视觉帧数（空 payload / 未知 kind / 超内存护栏）
    pub(crate) vision_dropped: AtomicUsize,
    /// 真正注入 Think 的视觉帧张数（经 `image_part_admission` 准入后）
    pub(crate) vision_injected: AtomicUsize,
}

impl CallStats {
    /// 收到的二进制帧数
    pub fn frames_in(&self) -> usize {
        self.frames_in.load(Ordering::SeqCst)
    }
    /// 收到的音频字节数
    pub fn bytes_in(&self) -> usize {
        self.bytes_in.load(Ordering::SeqCst)
    }
    /// 判出的切点段数
    pub fn segments_cut(&self) -> usize {
        self.segments_cut.load(Ordering::SeqCst)
    }
    /// 被守门跳过的段数
    pub fn segments_skipped(&self) -> usize {
        self.segments_skipped.load(Ordering::SeqCst)
    }
    /// 上游 ASR 调用次数
    pub fn asr_calls(&self) -> usize {
        self.asr_calls.load(Ordering::SeqCst)
    }
    /// 残余超限丢弃次数
    pub fn residual_dropped(&self) -> usize {
        self.residual_dropped.load(Ordering::SeqCst)
    }
    /// 收到的上行视觉帧数
    pub fn vision_frames_in(&self) -> usize {
        self.vision_frames_in.load(Ordering::SeqCst)
    }
    /// 被丢弃的上行视觉帧数
    pub fn vision_dropped(&self) -> usize {
        self.vision_dropped.load(Ordering::SeqCst)
    }
    /// 注入 Think 的视觉帧张数
    pub fn vision_injected(&self) -> usize {
        self.vision_injected.load(Ordering::SeqCst)
    }
    /// 累加收到的上行视觉帧数
    pub(crate) fn add_vision_frames_in(&self, n: usize) {
        self.vision_frames_in.fetch_add(n, Ordering::SeqCst);
    }
    /// 累加被丢弃的上行视觉帧数
    pub(crate) fn add_vision_dropped(&self, n: usize) {
        self.vision_dropped.fetch_add(n, Ordering::SeqCst);
    }
    /// 累加注入 Think 的视觉帧张数
    pub(crate) fn add_vision_injected(&self, n: usize) {
        self.vision_injected.fetch_add(n, Ordering::SeqCst);
    }
}

/// 耳处理器：为 `Lane::Voice` 打开常驻 [`VoiceSession`]
///
/// 状态在 [`VoiceEarState`] 里（每 Agent 一份的当前通话槽位）；处理器本身无可变状态。
pub struct VoiceProcessor {
    state: Arc<VoiceEarState>,
}

impl VoiceProcessor {
    /// 绑定每 Agent 的耳运行态
    pub fn new(state: Arc<VoiceEarState>) -> Self {
        Self { state }
    }
}

impl Processor<OrganismSignal, OrganismAction> for VoiceProcessor {
    fn name(&self) -> &str {
        "voice-processor"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        let Some(slot) = self.state.current() else {
            // 没有在途通话（例如上一通电话的 VoiceTurnCommitted 在耳退出后才被投递）：
            // 打开一个立刻返回的空会话。
            //
            // ⚠️ 「空会话」必须自己排空收件箱（见 `IdleSession::run`）——**它并不是
            // 无副作用的**：不消费初始唤醒信号时，`RunDriver::drive` 会把该信号
            // re-submit 给自己，立刻又开一个空 Run，形成空转死循环（2027-01-01
            // soma_trace 写到 66.5 GiB 的线上事故根因）。
            return Ok(Box::new(IdleSession));
        };
        let Some(rx) = slot.take_receiver() else {
            crate::log_warn!(
                slot.ctx(),
                "voice_ear_session_reopened",
                agent_id = %slot.agent_id(),
                voice_id = %slot.voice_id(),
                "语音耳会话重复打开：通道读端已被取走（槽位仍为当前通话）"
            );
            return Ok(Box::new(IdleSession));
        };
        Ok(Box::new(VoiceSession {
            state: self.state.clone(),
            slot,
            rx,
            uncommitted: Vec::new(),
            seq: 0,
        }))
    }
}
/// 无通话可听时的空会话：**先排空收件箱再返回**
///
/// 这里的「排空」是自循环的切断点：中枢在会话返回后会把收件箱里剩余的
/// 信号 re-submit 回自己（`RunDriver::drive`）。如果空会话什么都不消费，
/// 那条唤醒信号就被原样重投 → 又唤醒一个空会话 → 无限循环。
struct IdleSession;

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for IdleSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let mut drained = 0usize;
        while cx.inbox().try_recv().is_some() {
            drained += 1;
        }
        crate::log_debug!(
            &cx.run().ctx,
            "voice_idle_session_drained",
            agent_id = %cx.run().agent_id,
            run_id = %cx.run().run_id,
            drained = drained,
            "空耳会话排空收件箱后返回（无在途通话）"
        );
        Ok(())
    }
}
/// `Lane::Voice` 常驻会话：一次通话一条，跨 N 个 turn
pub struct VoiceSession {
    state: Arc<VoiceEarState>,
    slot: Arc<VoiceEarSlot>,
    rx: mpsc::Receiver<VoiceInput>,
    /// 本 turn 尚未提交的段（段号 + 文本；`VoiceTurnCommitted { seq }` 到达时
    /// 只清 `seq <= committed.seq` 的段——提交回执经 inbox 异步到达，可能晚于
    /// 下一 turn 的第一段，直接 `clear()` 会把新段连带清掉）
    uncommitted: Vec<(u64, String)>,
    /// 本通话内 `Utterance` 的段序号（只增，从 1 起）
    seq: u64,
}

impl VoiceSession {
    /// 收一条 `VoiceTurnCommitted`：按段号裁剪掉已提交的段（只清 `seq <= committed.seq`）
    fn on_inbox_signal(&mut self, signal: &OrganismSignal) {
        if let OrganismSignal::VoiceTurnCommitted { voice_id, seq } = signal
            && voice_id == self.slot.voice_id()
        {
            self.uncommitted.retain(|(seg, _)| *seg > *seq);
        }
    }

    /// 把 inbox 里已排队的信号同步吸掉（非阻塞）
    fn drain_inbox(&mut self, cx: &RunContext<OrganismSignal, OrganismAction>) {
        while let Some(signal) = cx.inbox().try_recv() {
            self.on_inbox_signal(&signal);
        }
    }

    /// 一段转写终稿 → 拼进本 turn 缓冲 → 全文作为一个 `Utterance` 投回中枢
    ///
    /// 先 `cancel_lane(Lane::Think)`（有活跃 Think Run 即 barge-in；无则 false）再
    /// `emit_signal`：取消后的旧槽位在 `deliver` 看来不活跃，新 Utterance 会唤醒
    /// 新 Run（`SomaSystem::deliver` 的 retired 语义）。
    fn publish_utterance(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        ctx: &Arc<RequestContext>,
        text: String,
    ) -> Result<()> {
        // 提交回执可能刚到 inbox（Final → VoiceTurnCommitted），先吸掉再拼：
        // 否则上一 turn 的全文会被并进这一个 turn。
        self.drain_inbox(cx);
        self.seq += 1;
        self.uncommitted.push((self.seq, text));
        let full: String = self
            .uncommitted
            .iter()
            .map(|(_, text)| text.as_str())
            .collect();
        let interrupted = cx.cancel_lane(Lane::Think);
        if interrupted {
            crate::log_info!(
                ctx,
                "voice_ear_barge_in",
                agent_id = %self.slot.agent_id(),
                voice_id = %self.slot.voice_id(),
                seq = self.seq,
                chars = full.chars().count(),
                "新段到达且大脑在回应：取消当前 Think Run 并以全文重投 Utterance"
            );
        }
        cx.emit_signal(OrganismSignal::utterance(
            self.slot.voice_id().to_string(),
            self.seq,
            UtteranceContent::Text(full),
            Some(ctx.clone()),
        ))
    }

    /// 处理一帧音频：切段 → 逐段 ASR → 产出 Utterance
    async fn on_audio(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        ctx: &Arc<RequestContext>,
        bytes: Vec<u8>,
        now_ms: i64,
    ) -> Result<()> {
        let segments = self.slot.push_audio(&bytes, now_ms);
        for segment in segments {
            if let Some(text) = self.slot.consume_segment(segment, true).await {
                self.publish_utterance(cx, ctx, text)?;
            }
        }
        Ok(())
    }

    /// 挂断：尾部尽力切一段 → 一次 ASR（不发帧）→ 有文本则照样产出 Utterance → 置 Ended
    async fn shutdown_call(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        ctx: &Arc<RequestContext>,
    ) -> Result<()> {
        if let Some(tail) = self.slot.take_tail() {
            crate::log_info!(
                ctx,
                "voice_call_tail_flush",
                agent_id = %self.slot.agent_id(),
                bytes = tail.bytes.len(),
                "连接关闭：残余缓冲尽力切为一段并调一次上游"
            );
            if let Some(text) = self.slot.consume_segment(tail, false).await {
                self.publish_utterance(cx, ctx, text)?;
            }
        }
        self.slot.set_phase(CallPhase::Ended);
        // 通话结束即清槽：视觉帧是过程量，不跨会话残留（下轮对话不该看到上轮画面）
        self.slot.vision_frames().clear();
        let stats = self.slot.stats();
        crate::log_info!(
            ctx,
            "voice_call_session_closed",
            agent_id = %self.slot.agent_id(),
            segments_cut = stats.segments_cut(),
            segments_skipped = stats.segments_skipped(),
            asr_calls = stats.asr_calls(),
            residual_dropped = stats.residual_dropped(),
            vision_frames_in = stats.vision_frames_in(),
            vision_dropped = stats.vision_dropped(),
            vision_injected = stats.vision_injected(),
            "通话 WS 会话结束"
        );
        Ok(())
    }
}

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for VoiceSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let ctx = Arc::new(cx.run().ctx.clone());
        let cancel = cx.cancel_token();
        crate::log_info!(
            &ctx,
            "voice_ear_session_opened",
            agent_id = %self.slot.agent_id(),
            voice_id = %self.slot.voice_id(),
            "语音耳常驻会话已启动（Lane::Voice）"
        );
        loop {
            self.drain_inbox(&cx);
            tokio::select! {
                biased;
                // 耳 lane 被显式取消（新通话顶替 / shutdown）：直接退出，不做尾部 flush
                _ = cancel.cancelled() => {
                    crate::log_info!(
                        &ctx,
                        "voice_ear_session_cancelled",
                        agent_id = %self.slot.agent_id(),
                        voice_id = %self.slot.voice_id(),
                        "语音耳会话被取消（新通话顶替或系统关闭）"
                    );
                    break;
                }
                signal = cx.inbox().recv() => {
                    match signal {
                        Some(signal) => self.on_inbox_signal(&signal),
                        None => break,
                    }
                }
                input = self.rx.recv() => {
                    let Some(input) = input else { break };
                    match input {
                        VoiceInput::Audio { bytes, now_ms } => {
                            self.on_audio(&cx, &ctx, bytes, now_ms).await?;
                        }
                        VoiceInput::Control { frame, now_ms } => {
                            self.slot.handle_control(frame, now_ms);
                        }
                        VoiceInput::SetSink(sink) => {
                            self.slot.set_sink(sink);
                        }
                        VoiceInput::Close => {
                            self.shutdown_call(&cx, &ctx).await?;
                            break;
                        }
                    }
                }
            }
        }
        self.state.clear(&self.slot);
        Ok(())
    }
}

#[cfg(test)]
#[path = "ear_tests.rs"]
mod tests;
