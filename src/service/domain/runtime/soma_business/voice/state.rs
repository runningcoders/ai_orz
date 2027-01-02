//! 每 Agent 的「耳」运行态（[`VoiceEarState`]）与一次通话的槽位（[`VoiceEarSlot`]）
//!
//! # 为什么槽位里自带通道端点
//!
//! 「音频字节不进 inbox」是硬红线：字节走 [`VoiceEarSlot`] 自建的有界 mpsc 通道
//! （容量 [`DEFAULT_VOICE_CHANNEL_CAPACITY`]），写端是 [`VoiceEarHandle`]（handler 持
//! 有的句柄），读端由 `Lane::Voice` 的常驻会话（[`VoiceSession`](super::ear::VoiceSession)）
//! 在 `open()` 时取走。通道满 ⇒ `send().await` 挂起 ⇒ 反压 WS 读循环，而不是丢帧或覆盖。
//!
//! # 状态机与旧 `CallSession` 的差别
//!
//! 旧 `handlers/voice/call_session.rs` 的 `CallSession` 同时是「WS handler」+「切句状态机」，
//! 本模块把后者（切句 / 阶段 / 计数 / 段首守门 / ASR 超时 / interim-final 帧）原样搬进
//! [`VoiceEarSlot`]——**判据与阈值一个字没改**；handler 只剩「收帧 → 转发到通道」。
//!
//! 唯一的语义变化：**转写不再落 message**（那曾是 IM 语音消息的通路）。转写结果变成
//! `OrganismSignal::Utterance`（不落库、Lossless），提交点在大脑 Final 之后
//! （[`super::commit`] 写 user 全文 + assistant 两条 `Processed`）。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::sniff_audio_container;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::service::dao::audio::AsrDao;
use crate::service::domain::runtime::soma_business::vision_frame::VisionFrameSlots;
use crate::service::domain::runtime::soma_business::voice::ear::{CallFrameSink, CallStats};
use crate::service::domain::runtime::soma_business::voice::segmenter::{
    CallPhase, CutOutcome, Segment, Segmenter,
};
use common::error::{Result, err};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// 耳专属有界通道默认容量（帧数）
///
/// 一帧是 WS 二进制帧（网页端 ~20–40 ms 音频一片）；64 帧 ≈ 1.5–2 s 音频缓冲。
/// 满了 ⇒ 写端 `await` 挂起（背压），不丢帧、不覆盖——这是与 `Delivery::Latest`
/// 「覆盖最旧」相反的选择：音频丢一帧就少一个字。
pub const DEFAULT_VOICE_CHANNEL_CAPACITY: usize = 64;

/// 耳专属通道里流动的输入（**只流事件与字节，不进中枢 inbox**）
pub enum VoiceInput {
    /// 一帧音频字节 + 服务端注入时钟（毫秒）
    Audio {
        /// 音频字节（容器段切片）
        bytes: Vec<u8>,
        /// 服务端时钟毫秒（注入，便于用例精确到毫秒）
        now_ms: i64,
    },
    /// 一条控制帧（`vad_start` / `vad_end` / `barge_in`）
    Control {
        /// 控制帧
        frame: AudioControlFrame,
        /// 服务端时钟毫秒
        now_ms: i64,
    },
    /// 注入文本帧出口（WS `on_connected` 时下发；interim / final 帧经它发出）
    SetSink(Arc<dyn CallFrameSink>),
    /// 挂断：耳做尾部 flush（尽力切一段、调一次 ASR）后退出常驻会话
    Close,
}

/// 一次通话的耳槽位（**切句状态机 + 通道读端**）
pub struct VoiceEarSlot {
    /// 通话锚（= 通话任务 ID；`CallWsParams.task_id`）
    voice_id: String,
    /// 通话运行上下文（用户 / 组织 / 项目 / 任务 / agent）
    ctx: RequestContext,
    /// 通话对象 Agent
    agent_id: String,
    /// 切句缓冲（锁内只跑纯同步切句，guard 绝不跨 await）
    segmenter: Mutex<Segmenter>,
    /// 当前阶段
    phase: Mutex<CallPhase>,
    /// 文本帧出口（`on_connected` 时注入）
    sink: Mutex<Option<Arc<dyn CallFrameSink>>>,
    /// ASR DAO
    asr: Arc<dyn AsrDao>,
    /// 单段 ASR 的显式短超时上界（生产 `DEFAULT_ASR_TIMEOUT_MS`，用例可注 50 ms）
    asr_timeout: Duration,
    /// 计数（C5-1 / C5-4 的观测对象）
    stats: Arc<CallStats>,
    /// 通道写端（本槽位保留一份，用于「被新通话顶替」时的 best-effort 关闭）
    tx: mpsc::Sender<VoiceInput>,
    /// 通道读端（`Lane::Voice` 会话 `open()` 时 take；只能取走一次）
    rx: Mutex<Option<mpsc::Receiver<VoiceInput>>>,
    /// 视觉帧槽（每源 latest-wins 单槽；摄取层只做协议级校验，不做 mime 白名单）
    vision: VisionFrameSlots,
    /// 槽位作废闸门（被新通话顶替时置位；写端拒绝新字节）
    retired: AtomicBool,
}

impl VoiceEarSlot {
    /// 新建一次通话的耳槽位 + 写端句柄
    pub fn new(
        voice_id: impl Into<String>,
        ctx: RequestContext,
        asr: Arc<dyn AsrDao>,
        asr_timeout: Duration,
        channel_capacity: usize,
    ) -> (Arc<Self>, VoiceEarHandle) {
        let (tx, rx) = mpsc::channel(channel_capacity.max(1));
        let agent_id = ctx.agent_id().cloned().unwrap_or_default();
        let slot = Arc::new(Self {
            voice_id: voice_id.into(),
            ctx,
            agent_id,
            segmenter: Mutex::new(Segmenter::new()),
            phase: Mutex::new(CallPhase::Idle),
            sink: Mutex::new(None),
            asr,
            asr_timeout,
            stats: Arc::new(CallStats::default()),
            tx: tx.clone(),
            rx: Mutex::new(Some(rx)),
            vision: VisionFrameSlots::default(),
            retired: AtomicBool::new(false),
        });
        let handle = VoiceEarHandle {
            slot: slot.clone(),
            tx,
        };
        (slot, handle)
    }

    /// 通话锚
    pub fn voice_id(&self) -> &str {
        &self.voice_id
    }

    /// 通话运行上下文
    pub fn ctx(&self) -> &RequestContext {
        &self.ctx
    }

    /// 通话对象 Agent
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// 计数快照
    pub fn stats(&self) -> &Arc<CallStats> {
        &self.stats
    }

    /// 视觉帧槽（每源 latest-wins 单槽；摄取层只写协议级校验过的帧）
    pub fn vision_frames(&self) -> &VisionFrameSlots {
        &self.vision
    }

    /// 当前阶段
    pub fn phase(&self) -> CallPhase {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 置阶段
    pub(crate) fn set_phase(&self, phase: CallPhase) {
        let mut guard = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        *guard = phase;
    }

    /// 注入文本帧出口
    pub fn set_sink(&self, sink: Arc<dyn CallFrameSink>) {
        let mut guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(sink);
    }

    /// 取文本帧出口（下行「口」器官用：`None` = WS 尚未连上或已挂断）
    pub fn sink(&self) -> Option<Arc<dyn CallFrameSink>> {
        self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 取走通道读端（`Lane::Voice` 会话 `open()` 唯一一次）
    pub fn take_receiver(&self) -> Option<mpsc::Receiver<VoiceInput>> {
        self.rx.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// 槽位是否已被新通话顶替（写端拒绝新字节）
    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }

    /// 顶替补位：置 retired 并 best-effort 发一条 `Close`（通道满时只能留痕）
    pub(crate) fn retire(&self) {
        if self.retired.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.tx.try_send(VoiceInput::Close).is_err() {
            log_warn!(
                &self.ctx,
                "voice_ear_retire_close_dropped",
                agent_id = %self.agent_id,
                voice_id = %self.voice_id,
                "旧通话槽位被顶替：通道已满或已关闭，Close 未能入队（旧会话会在下一次读空后自行退出）"
            );
        }
    }

    /// 收一帧音频字节 → 切句（**纯同步**；留痕按判据分档，判定与观测分离）
    ///
    /// 返回本轮切出的完整段（由调用方逐段 `consume_segment`）。
    pub fn push_audio(&self, bytes: &[u8], now_ms: i64) -> Vec<Segment> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.stats.frames_in.fetch_add(1, Ordering::SeqCst);
        self.stats.bytes_in.fetch_add(bytes.len(), Ordering::SeqCst);

        let outcome = {
            let mut guard = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(bytes, now_ms)
        };
        self.log_cut_outcome(&outcome);

        if outcome.segments.is_empty() {
            self.set_phase(CallPhase::Listening);
        }
        outcome.segments
    }

    /// 切句结果留痕（判据分档：`prefix_fragment` 是常态 debug；真丢了 warn）
    fn log_cut_outcome(&self, outcome: &CutOutcome) {
        if let Some(reason) = outcome.dropped_residual_reason {
            self.stats.residual_dropped.fetch_add(1, Ordering::SeqCst);
            if reason == "prefix_fragment" {
                log_debug!(
                    &self.ctx,
                    "voice_call_prefix_fragment_dropped",
                    agent_id = %self.agent_id,
                    bytes = outcome.dropped_residual_bytes,
                    "切点前的碎片已丢弃（无容器 Header，送上游必判 unknown）"
                );
            } else {
                log_warn!(
                    &self.ctx,
                    "voice_call_residual_dropped",
                    agent_id = %self.agent_id,
                    reason = reason,
                    bytes = outcome.dropped_residual_bytes,
                    "残余缓冲超限被丢弃：等不到下一个容器魔数，不计数、不调上游"
                );
            }
        }
        if let Some(reason) = outcome.forced_cut_reason {
            log_info!(
                &self.ctx,
                "voice_call_segment_forced",
                agent_id = %self.agent_id,
                reason = reason,
                bytes = outcome
                    .segments
                    .last()
                    .map(|segment| segment.bytes.len())
                    .unwrap_or(0),
                "服务端自持兜底触发：到阈值强制切段"
            );
        }
    }

    /// 处理一条控制帧（只参与切点判定：`vad_start` / `vad_end`；`barge_in` 与切句无关）
    ///
    /// 桥侧（`ReflexAudioBridge::handle_control_frame`）的既有计数/取消语义在
    /// WS handler 里先行调用（R7-B 顺序：先桥后耳），本方法只管切句器的时钟。
    pub fn handle_control(&self, frame: AudioControlFrame, now_ms: i64) {
        let mut guard = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
        match frame {
            AudioControlFrame::VadStart => guard.mark_vad_start(now_ms),
            AudioControlFrame::VadEnd => guard.mark_vad_end(),
            AudioControlFrame::BargeIn => {}
        }
    }

    /// 取走残余（`Close` 的尾部尽力切）
    pub fn take_tail(&self) -> Option<Segment> {
        let mut guard = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
        guard.take_tail()
    }

    /// 消费一段：段首守门 → 调上游 → interim / final 帧 → 返回终稿文本
    ///
    /// 返回 `Some(text)` 表示要产出 `Utterance`（终稿非空）；`None` 表示跳过/失败/超时
    /// （不重试、不落库——与失败同口径）。
    ///
    /// `emit_frames == false` 用于 `Close` 的尾部 flush：连接已断，发帧只会制造假 warn。
    pub async fn consume_segment(&self, segment: Segment, emit_frames: bool) -> Option<String> {
        if segment.bytes.is_empty() {
            return None;
        }
        let segments_cut = self.stats.segments_cut.fetch_add(1, Ordering::SeqCst) + 1;

        // ── 段首守门（R9 A-4）：未知容器一律不许送 ASR ──
        let (format, _mime) = sniff_audio_container(&segment.bytes);
        if format == "unknown" {
            self.stats.segments_skipped.fetch_add(1, Ordering::SeqCst);
            log_warn!(
                &self.ctx,
                "asr_segment_skipped",
                agent_id = %self.agent_id,
                reason = "unknown_container",
                bytes = segment.bytes.len(),
                started_ms = segment.started_ms,
                "段被跳过：段首字节不命中任何已知容器魔数（本侧在发出前就会声明 format=unknown）"
            );
            self.set_phase(CallPhase::Listening);
            return None;
        }

        self.set_phase(CallPhase::Thinking);
        let call_index = self.stats.asr_calls.fetch_add(1, Ordering::SeqCst) + 1;

        // ── 显式短超时上界（R16-3）：不许无界 ──
        // 生产 15 s（`DEFAULT_ASR_TIMEOUT_MS`），用例可注 50 ms 走超时分支。
        // 超时**不重试**（重试会掩盖真实故障），且终态位照置。
        let transcribe = timeout(
            self.asr_timeout,
            self.asr.transcribe(self.ctx.clone(), &segment.bytes),
        )
        .await;
        match transcribe {
            Ok(Ok(transcript)) => {
                self.set_phase(CallPhase::Speaking);
                if emit_frames {
                    // interim 先发（可能被替换），final 后发（终稿）。
                    // 契约：interim 0..N 次 + final 恰 1 次，final 后不得再有 interim。
                    self.emit_transcript(segments_cut, call_index, &transcript.text, true)
                        .await;
                    self.emit_transcript(segments_cut, call_index, &transcript.text, false)
                        .await;
                }
                let text = transcript.text;
                log_info!(
                    &self.ctx,
                    "voice_call_segment_transcribed",
                    agent_id = %self.agent_id,
                    segment = segments_cut,
                    call = call_index,
                    bytes = segment.bytes.len(),
                    declared_format = format,
                    chars = text.chars().count(),
                    "通话段转写完成（交耳产出 Utterance，不直接落 message）"
                );
                self.set_phase(CallPhase::Idle);
                (!text.trim().is_empty()).then_some(text)
            }
            Ok(Err(error)) => {
                // 单次、无重试：上游失败只留痕，段不重放（重放会掩盖真实故障）
                log_warn!(
                    &self.ctx,
                    "voice_call_segment_transcribe_failed",
                    agent_id = %self.agent_id,
                    segment = segments_cut,
                    call = call_index,
                    bytes = segment.bytes.len(),
                    err = %error,
                    "通话段转写失败（不重试）"
                );
                self.set_phase(CallPhase::Idle);
                None
            }
            Err(_elapsed) => {
                // 超时：与失败同口径——不重试、只留痕一次、不产出 Utterance、不卡住收尾路径。
                log_warn!(
                    &self.ctx,
                    "voice_call_segment_transcribe_timeout",
                    agent_id = %self.agent_id,
                    segment = segments_cut,
                    call = call_index,
                    bytes = segment.bytes.len(),
                    timeout_ms = self.asr_timeout.as_millis(),
                    "通话段转写超时（不重试；单次上界由此截断）"
                );
                self.set_phase(CallPhase::Idle);
                None
            }
        }
    }

    /// 下发一帧转写（`provisional` 区分预告 / 终稿）
    async fn emit_transcript(&self, segment: usize, call: usize, text: &str, provisional: bool) {
        let payload = serde_json::json!({
            "kind": "transcript",
            "segment": segment,
            "call": call,
            "provisional": provisional,
            "text": text,
        });
        let sink = {
            let guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(sink) = sink else {
            return;
        };
        if let Err(error) = sink.send_text(payload.to_string()).await {
            log_warn!(
                &self.ctx,
                "voice_call_frame_send_failed",
                agent_id = %self.agent_id,
                provisional = provisional,
                err = %error,
                "通话转写帧发送失败（写端已关，仅留痕不重试）"
            );
        }
    }
}

/// 耳的写端句柄（WS handler 持有）：有界通道 `await` 写入形成背压
#[derive(Clone)]
pub struct VoiceEarHandle {
    slot: Arc<VoiceEarSlot>,
    tx: mpsc::Sender<VoiceInput>,
}

impl VoiceEarHandle {
    /// 通话锚
    pub fn voice_id(&self) -> &str {
        self.slot.voice_id()
    }

    /// 槽位（统计 / 阶段观测）
    pub fn slot(&self) -> &Arc<VoiceEarSlot> {
        &self.slot
    }

    /// 写端是否已失效（槽位被顶替或会话已收尾）
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// 送一帧音频字节（**背压点**：通道满 ⇒ `send().await` 挂起，不丢帧）
    pub async fn send_audio(&self, bytes: Vec<u8>, now_ms: i64) -> Result<()> {
        if self.slot.is_retired() {
            return Err(err!(Conflict, "语音耳槽位已被新通话顶替"));
        }
        self.tx
            .send(VoiceInput::Audio { bytes, now_ms })
            .await
            .map_err(|_| err!(Internal, "语音耳通道已关闭"))
    }

    /// 送一条控制帧
    pub async fn send_control(&self, frame: AudioControlFrame, now_ms: i64) -> Result<()> {
        self.tx
            .send(VoiceInput::Control { frame, now_ms })
            .await
            .map_err(|_| err!(Internal, "语音耳通道已关闭"))
    }

    /// 注入文本帧出口（WS `on_connected` 时调用）
    pub async fn set_sink(&self, sink: Arc<dyn CallFrameSink>) -> Result<()> {
        self.tx
            .send(VoiceInput::SetSink(sink))
            .await
            .map_err(|_| err!(Internal, "语音耳通道已关闭"))
    }

    /// 挂断：请求耳做尾部 flush 并退出常驻会话
    pub async fn close(&self) -> Result<()> {
        self.tx
            .send(VoiceInput::Close)
            .await
            .map_err(|_| err!(Internal, "语音耳通道已关闭"))
    }
}

/// 每 Agent 一份的耳运行态（挂在 `HostEntry` 上，随 `SomaSystem` 生命周期）
#[derive(Default)]
pub struct VoiceEarState {
    current: Mutex<Option<Arc<VoiceEarSlot>>>,
}

impl VoiceEarState {
    /// 新建（尚无通话）
    pub fn new() -> Self {
        Self::default()
    }

    /// 装入一次通话的槽位；旧槽位（若有）置 retired + best-effort Close
    pub fn install(&self, slot: Arc<VoiceEarSlot>) {
        let old = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(slot);
        if let Some(old) = old {
            old.retire();
        }
    }

    /// 当前通话槽位
    pub fn current(&self) -> Option<Arc<VoiceEarSlot>> {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 清掉当前槽位（仅当仍是同一槽位）
    pub fn clear(&self, slot: &Arc<VoiceEarSlot>) {
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            *guard = None;
        }
    }
}
