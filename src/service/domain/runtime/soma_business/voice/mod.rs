//! 耳器官（`Lane::Voice`）：语音流进中枢的入口
//!
//! 语音通话的上行链路在 soma 里的落点（方案 `voice-in-soma-plan-v1` §3.1–3.4）：
//!
//! ```text
//! 浏览器麦克风 ──WS 二进制帧──▶ handler（笨管道）
//!                                 │ VoiceEarHandle::send_audio().await（专属有界 mpsc，满则挂起=背压）
//!                                 ▼
//!                         耳：VoiceSession（Lane::Voice 常驻会话）
//!                         切句 Segmenter → ASR → 产出 Utterance 信号
//!                                 │ emit_signal（Destination::Auto → Router → Lane::Think）
//!                                 ▼
//!                         大脑（ThinkSession）→ VoiceTurn 动作 → VoiceTurnEffector 提交两条 Processed 消息
//! ```
//!
//! 六条不变量（与方案一致，改它们要改设计文档）：
//!
//! 1. **音频字节不进 inbox**：字节走 [`VoiceEarHandle`] 的专属有界 mpsc 通道（写端
//!    `await` 形成背压），中枢里只流事件（`Utterance` / `VoiceStream` / `VoiceTurnCommitted`）。
//! 2. **`Lane::Voice` 常驻会话**：一次通话一条，跨 N 个 turn；不与 `Lane::Think` 共用
//!    取消令牌（耳不能被 barge-in 打断，它要继续收字节）。
//! 3. **`Utterance` 是无损投递**（`Delivery::Lossless`）：段就是话，满了拒绝并计数，不覆盖最旧。
//! 4. **消息分界 = 一次发言（turn）**：一次大脑 Final 写一条 user（turn 全文）+ 一条
//!    assistant，两条直接 `Processed`（不经 Pending 队列、不做 recovery 重投）。
//! 5. **打断一律 cancel 重来 + 耳侧拼接**：新段到就 `cx.cancel_lane(Lane::Think)` 并
//!    把本 turn 的 `uncommitted` 段拼成全文重新提交一个 `Utterance`（新 Run 能看到全文）。
//! 6. **语音 barge-in 不写「异常中断」短期记忆**（`ThinkSession::run` 按 `voice_turn`
//!    判定跳过 `save_abort`；理由见设计方案 §4.2）。
//!
//! 模块划分：
//! - [`segmenter`]：切句器（纯同步、零 IO）与三条服务端自持兜底阈值 —— 自
//!   `handlers/voice/call_session.rs` 原样迁入；
//! - [`state`]：每 Agent 一份的耳运行态（一次通话一个槽位 + 通道端点 + 切句 / ASR / 计数）；
//! - [`ear`]：`VoiceSession`（常驻会话）、`VoiceProcessor`、`CallFrameSink`；
//! - [`commit`]：`VoiceTurn` 动作的提交器（写 user 全文 + assistant 两条 `Processed`）；
//! - [`host`]：`open_voice_ear`（装配 Agent → 开流 `VoiceStream` → 返回写端句柄）。

pub mod commit;
pub mod ear;
pub mod host;
pub mod output;
pub mod segmenter;
pub mod state;

pub use commit::{
    RuntimeVoiceTurnCommitter, VoiceTurnCommitter, VoiceTurnEffector, VoiceTurnRecord,
};
pub use ear::{CallFrameSink, CallStats, FrameTxSink, VoiceProcessor, VoiceSession};
pub use host::open_voice_ear;
pub use output::{
    RuntimeVoiceMouth, SentenceCutter, VoiceMouthProvider, VoiceOutputEffector, VoiceSpeechConfig,
};
pub use segmenter::{
    CallPhase, DEFAULT_ASR_TIMEOUT_MS, MAX_CONTINUOUS_VOICE_MS, MAX_SEGMENT_BYTES, MAX_SEGMENT_MS,
    Segment, Segmenter,
};
pub use state::{
    DEFAULT_VOICE_CHANNEL_CAPACITY, VoiceEarHandle, VoiceEarSlot, VoiceEarState, VoiceInput,
};
