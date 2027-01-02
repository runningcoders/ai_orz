//! 通话 WS 客户端：**纯逻辑层**（host 上可单测，零 `web_sys` 对象）
//!
//! # 为什么单独一层
//!
//! 本仓前端单测全在 host 上跑（无 `wasm-bindgen-test`），而 `WebSocket` /
//! `MediaRecorder` 在 host 上**构造即 panic**。所以把「该发什么帧、该不该重启
//! 采集、该不该念这句话、拨号成功没」这些**可判定的决策**全部收进本文件，
//! 真 `WebSocket` 的收发留在 wasm 侧的薄驱动里（不测）。
//!
//! # 五块职责（对应 C6-1 ~ C6-4 与 R14 ~ R16）
//!
//! | 块 | 内容 | 判据 |
//! |---|---|---|
//! | [`UplinkRouter`] | 上行分流：音频走二进制、控制帧走文本 | C6-1（帧类型不混 + 键集恰 `{kind}`）|
//! | [`pump_downlink`] | 下行帧分流：`speech` → 播放，`transcript` → 字幕（A6） | A6 |
//! | [`speak_once`] | HTTP TTS 流逐块分发（旧链路，A6 后生产不调用） | C6-2 |
//! | [`build_call_ws_url`] | 拨号回填 → WS 握手 URL 的 query | C6-3 |
//! | [`Dialer`] | 拨号 / 挂断 + 冲突零重试 | C6-4 |
//! | [`RecorderRestartPolicy`] | `vad_end` 后是否重启采集 | C6-R1 / R12 |
//!
//! # 三条口子口径（都由裁定写死，改动要先问）
//!
//! - **只按 `provisional` 分流**（R14）：`segment` / `call` 只用于日志留痕对齐，
//!   **不做去重键**——服务端 interim 与 final 用**同一对** `(segment, call)`、
//!   **同一份**文本，拿它去重会把 final 一起丢掉，结果是整段不播。
//! - **下行帧分走两条路**（A6，2026-12-31 语音回归修复）：`speech` → 音频块播放；
//!   `transcript` → 只做字幕。旧链路把 `transcript`（用户转写）送 TTS 复读且
//!   静默丢 `speech` 帧 ⇒ Agent 永远无声。编排在 [`pump_downlink`]。
//!   旧的 `SpeakGate` 串行闸随 `play_one` 两段式借用纪律（`RefMut` 不再跨 await）
//!   一并退场 —— 串行由 [`pump_downlink`] 串行 await `on_speech` 天然保证。
//! - **scheme 跟随 origin**（R16）：`http:` → `ws:`、`https:` → `wss:`。
//!   硬编码 `wss` 会让本地 `http://localhost` 直接握手失败，而失败表现是
//!   无状态码 `onerror`，会被误归因成「登录过期」。

// 本模块有一类 API 是**测试断言面**：它们只在 `#[cfg(test)]` 里被读
// （帧序列、闸门计数、段号、socket 取回）。生产代码不读它们不是因为它们没用，
// 而是因为生产侧的同等读数走在别处（UI 状态条读 `audio_frames`/`control_frames`、
// 段号读 `MicCapture::segment`）。把这些读数删掉就等于删掉 C6-1/R15 的证据形态
// （红线 5：删覆盖点属门禁红线），所以在这里精准 allow 而不是删。
#![allow(dead_code)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use common::api::voice::AudioChunk;

use super::stream::{FeedOutcome, PlaybackDriver};
use super::vad::VadEvent;
use crate::api::voice::{ControlKind, build_control_request};

/// 通话 WS 路径（与 `src/router.rs` 的 `/voice` nest 一致）
pub const CALL_WS_PATH: &str = "/api/v1/voice/call/ws";

/// 拨号 / 挂断路径
pub const CALL_START_PATH: &str = "/api/v1/voice/call/start";
pub const CALL_END_PATH: &str = "/api/v1/voice/call/end";

/// 撞冲突时的提示文案（C6-4 / R8：必须能被人看懂「怎么才能拨通」）
pub const CONFLICT_NOTICE: &str = "该 Agent 正在专注中，先退出再拨号";

/// WS 握手被拒的提示（R9-2）
///
/// 浏览器侧鉴权失败返 **302 重定向登录页**，WS 握手不跟随重定向，只给一个
/// **不带状态码**的 `onerror`。把它写成「网络异常」会把人往错误的排查方向带。
pub const HANDSHAKE_REJECTED_NOTICE: &str = "通话连接被拒（可能是登录已过期），请重新登录后再试";

/// 曾连上后被动掉线的提示（与「握手就没成功」区分，见 [`close_notice_on_disconnect`]）
pub const DISCONNECTED_NOTICE: &str = "通话连接已断开，可重新拨号";

/// 被动断线时的提示决策（纯函数，host 可单测）。
///
/// 浏览器对失败握手也 fire `error → close`：此时 `on_error` 刚写入「登录过期」
/// 具体文案，若 close 也写「连接已断开」就把它抹掉了（R9-2 回归）。故：
/// - `handshake_failed`：`None` = **保留现有文案**，一个字都不覆盖；
/// - 连上后掉线：`Some(泛化文案)` = 写「可重新拨号」。
///
/// 注意两种情况下**本地收尾照常做**（拨号归位 / 停采集 / 停计时 / 通知后端）：
/// 握手失败时这些早就启动了，不收尾就是「假通话」。本函数只管文案那一格。
pub fn close_notice_on_disconnect(handshake_failed: bool) -> Option<&'static str> {
    if handshake_failed {
        None
    } else {
        Some(DISCONNECTED_NOTICE)
    }
}

/// 同源地址不可用时的提示（R16）
///
/// `window.location.origin` 在 sandbox iframe / `file:` 场景下是字符串 `"null"`。
/// 这与 302 那个坑同族——都属于「连注册都注册不了」，**不是网络错误**。
pub const ORIGIN_UNAVAILABLE_NOTICE: &str = "无法建立通话连接：当前页面没有可用的同源地址（嵌入式 iframe 或本地文件打开），请在正常页面中重试";

// ─────────────────────────── C6-3：握手 URL ───────────────────────────

/// WS 握手参数（对应后端 `CallWsParams`）
///
/// `project_id` / `task_id` **是半绑定**：后端 `call_context()` 要求两者都非空
/// 才收敛成 `Some((project, task))`，只有一个时按「未指定」处理。这里就地
/// 对齐该口径，不发一个必然被忽略的半截绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallWsParams {
    pub agent_id: String,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
}

impl CallWsParams {
    /// 只带通话对象（拨号前 / 未绑定时）
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            project_id: None,
            task_id: None,
        }
    }

    /// 带上 `/call/start` 的返回（C6-3 的回填点）
    pub fn with_call(mut self, project_id: impl Into<String>, task_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self.task_id = Some(task_id.into());
        self
    }

    /// 半绑定归一：只有两者都非空才一起带出
    fn binding(&self) -> (Option<String>, Option<String>) {
        match (&self.project_id, &self.task_id) {
            (Some(p), Some(t)) if !p.trim().is_empty() && !t.trim().is_empty() => {
                (Some(p.clone()), Some(t.clone()))
            }
            _ => (None, None),
        }
    }
}

/// 握手 URL 构造失败
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallUrlError {
    /// 同源地址不可用（`origin` 为 `"null"` / 空 / 非 http(s)）
    OriginUnavailable,
}

impl std::fmt::Display for CallUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OriginUnavailable => write!(f, "{ORIGIN_UNAVAILABLE_NOTICE}"),
        }
    }
}

/// 同源 `origin` → WS 基址（**scheme 跟随 origin**，R16）
///
/// 入参形如 `http://localhost:3000` / `https://example.com`；`null` / 空 / 其他
/// scheme 一律 `None`，由调用方转成 [`ORIGIN_UNAVAILABLE_NOTICE`]。
pub fn ws_url_from_origin(origin: &str) -> Option<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "null" {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        return Some(format!("wss://{rest}"));
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        return Some(format!("ws://{rest}"));
    }
    // 已经是 ws/wss 基址时原样接受（部署直接配 WS 端点的情况）
    if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        return Some(trimmed.to_string());
    }
    None
}

/// 构造通话 WS 握手 URL（C6-3 的纯函数形态，host 断言字符串即可）
///
/// ⚠️ `build_query_string` **自带前导 `?`**，空参数时返回空串 ⇒ 这里直接
/// `format!("{base}{path}{qs}")`，**不许再补一个 `?`**。
pub fn build_call_ws_url(origin: &str, params: &CallWsParams) -> Result<String, CallUrlError> {
    let base = ws_url_from_origin(origin).ok_or(CallUrlError::OriginUnavailable)?;
    let (project_id, task_id) = params.binding();
    // 空的 `agent_id` 不发：发一个 `agent_id=` 会让后端 `resolve_agent_id`
    // 走「空白」分支报 `missing_agent_id`，与「压根没带」同错但更难读日志。
    let agent_id = {
        let trimmed = params.agent_id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let query = crate::api::build_query_string(&[
        ("agent_id", agent_id),
        ("project_id", project_id),
        ("task_id", task_id),
    ]);
    Ok(format!("{base}{CALL_WS_PATH}{query}"))
}

// ─────────────────────── C6-1 / 红线 2：上行帧分流 ───────────────────────

/// 上行 socket（只暴露两种帧，别的一律不许有）
///
/// 抽成 trait 的原因与 [`super::BusSink`] 同：让「发的是什么帧」变成可断言的
/// 序列，而不是「日志里有没有这句话」。真实现包 `web_sys::WebSocket`
/// （`send_with_u8_array` / `send_with_str`），只在 wasm 侧。
pub trait CallSocket {
    /// 推一帧音频字节（**二进制帧**）
    fn send_binary(&mut self, bytes: &[u8]);
    /// 发一帧控制（**文本帧**）
    fn send_text(&mut self, text: &str);
}

/// 假 socket 的记录单元（测试与外层观测用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameKind {
    /// 二进制帧 + 字节数
    Binary(usize),
    /// 文本帧 + 原文
    Text(String),
}

/// 非浏览器目标（host 单测）用的空 socket：不建连，但让类型与代码路径**只有一套**。
///
/// 有它，`VoicePanel` 里的上行分流就不需要 `cfg` 两套写法——host 上
/// `ws` 恒 `None`，自然走 HTTP ASR 那条既有路径。
#[derive(Debug, Default)]
pub struct NullSocket;

impl CallSocket for NullSocket {
    fn send_binary(&mut self, _bytes: &[u8]) {}
    fn send_text(&mut self, _text: &str) {}
}

/// 视觉帧上行结果（观测 + 测试用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionUplinkOutcome {
    /// 已发出：`bytes` = 整帧长度（5B 头 + payload）
    Sent { bytes: usize },
    /// payload 为空 → 丢弃 + 计数（不发空帧）
    DroppedEmpty,
    /// payload 超 `MAX_VISION_IMAGE_BYTES` → 丢弃 + 计数（不上行）
    DroppedTooLarge { payload_bytes: usize },
}

/// 上行路由器：**唯一的帧出口**（红线 2 的可测形态）
///
/// 两条路径各走各的方法，**不存在**「音频走文本」或「控制帧走二进制」的入口：
/// `push_audio` 里只调 `send_binary`，`send_control` 里只调 `send_text`。
/// 类型上就不可能混。
pub struct UplinkRouter<S: CallSocket> {
    socket: S,
    audio_frames: u32,
    audio_bytes: usize,
    control_frames: u32,
    vision_frames: u32,
    vision_bytes: usize,
    vision_dropped: u32,
}

impl<S: CallSocket> UplinkRouter<S> {
    pub fn new(socket: S) -> Self {
        Self {
            socket,
            audio_frames: 0,
            audio_bytes: 0,
            control_frames: 0,
            vision_frames: 0,
            vision_bytes: 0,
            vision_dropped: 0,
        }
    }

    /// 推一块音频。空块不发（`MediaRecorder` 停止时补发的空片是噪音）。
    ///
    /// ⚠️ 这里**不做任何编码**：不 base64、不包 JSON。服务端 `on_binary` 直收
    /// 裸字节，`call_session.rs` 有 `base64 == 0` 的硬判据，编码一次就打红。
    pub fn push_audio(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.socket.send_binary(bytes);
        self.audio_frames += 1;
        self.audio_bytes += bytes.len();
    }

    /// 发一帧控制。报文由 [`build_control_request`] 生成 ⇒ 键集恒等于 `{kind}`。
    pub fn send_control(&mut self, kind: ControlKind) {
        let body = build_control_request(kind);
        match serde_json::to_string(&body) {
            Ok(text) => {
                self.socket.send_text(&text);
                self.control_frames += 1;
            }
            // Value 序列化不会失败；真失败了也不许静默——留一行日志
            Err(e) => tracing::warn!(kind = kind.as_str(), error = %e, "控制帧序列化失败"),
        }
    }

    /// 推一帧视觉（摄像头 0x02 / 屏幕 0x03）：帧头 `[ORZV][kind]` 由
    /// [`super::vision::build_uplink_frame`] 拼好，走**同一条 `send_binary` 出口**
    /// （红线 2：音频与视觉都是二进制帧，出口只有一个）。
    ///
    /// 两种丢弃都**计数**（不静默）：空 payload 与超
    /// `common::mime::MAX_VISION_IMAGE_BYTES`（10MB）。超限帧不上行。
    pub fn push_vision_frame(
        &mut self,
        kind: super::vision::VisionKind,
        payload: &[u8],
    ) -> VisionUplinkOutcome {
        if payload.is_empty() {
            self.vision_dropped += 1;
            return VisionUplinkOutcome::DroppedEmpty;
        }
        if !super::vision::payload_within_limit(payload) {
            self.vision_dropped += 1;
            return VisionUplinkOutcome::DroppedTooLarge {
                payload_bytes: payload.len(),
            };
        }
        let frame = super::vision::build_uplink_frame(kind, payload);
        self.socket.send_binary(&frame);
        self.vision_frames += 1;
        self.vision_bytes += frame.len();
        VisionUplinkOutcome::Sent { bytes: frame.len() }
    }

    /// 视觉上行帧计数（只数视觉，不混进 `audio_frames` —— 诊断行分开读数）
    pub fn vision_frames(&self) -> u32 {
        self.vision_frames
    }

    /// 视觉帧丢弃计数（空 / 超限）
    pub fn vision_dropped(&self) -> u32 {
        self.vision_dropped
    }

    /// 视觉上行字节总数（整帧：5B 头 + payload）
    pub fn vision_bytes(&self) -> usize {
        self.vision_bytes
    }

    /// 二进制帧计数（C6-1 断言「== 音频块上推次数」）
    pub fn audio_frames(&self) -> u32 {
        self.audio_frames
    }

    /// 文本帧计数（C6-1 断言「== VAD 边沿次数」）
    pub fn control_frames(&self) -> u32 {
        self.control_frames
    }

    /// 上行字节总数（观测用）
    pub fn audio_bytes(&self) -> usize {
        self.audio_bytes
    }

    /// 取回 socket（读帧序列）
    pub fn socket(&self) -> &S {
        &self.socket
    }
}

// ──────────────────── C6-R1 / R12：采集重启决策 ────────────────────

/// `vad_end` 之后采集器该做什么
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderAction {
    /// 重启采集：`stop()` → 等尾片 → `start()`，产出**自带 EBML Header** 的新段
    ///
    /// `previous_open == true` 表示上一次重启后**没有收到 `vad_start`** 就又来了
    /// 一个 `vad_end`——上一段并未真正「开口→闭合」，重启幂等但要在日志里留痕。
    Restart {
        /// 上一段是否未闭合（幂等标记，不是失败）
        previous_open: bool,
    },
    /// 不重启（`vad_start`，或降级档下的 `vad_end`）
    Continue,
}

/// 采集重启策略（R12：**一个可注入开关，不做 UA 嗅探、不做平台检测模块**）
///
/// - 生产（网页标准档）：[`Self::production`] ⇒ `vad_end` 重启采集，每段自带
///   EBML Header，服务端按魔数切段才生效。
/// - 降级档（移动端真机不支持分段重启时）：[`Self::degraded`] ⇒ 同一份代码把
///   开关置 `false`，单一连续采集。**实际效果 = 只有首段可转写**，这一条报告里
///   必须如实写（不许引用 `asr_segment_skipped`，那条路径上它恒为 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecorderRestartPolicy {
    restart_on_vad_end: bool,
    /// 自上次重启以来是否见过 `vad_start`
    speech_open: bool,
}

impl RecorderRestartPolicy {
    pub fn new(restart_on_vad_end: bool) -> Self {
        Self {
            restart_on_vad_end,
            speech_open: false,
        }
    }

    /// 网页端标准档（生产默认）
    pub fn production() -> Self {
        Self::new(true)
    }

    /// 移动端降级档
    pub fn degraded() -> Self {
        Self::new(false)
    }

    pub fn restart_on_vad_end(&self) -> bool {
        self.restart_on_vad_end
    }

    /// 喂一个 VAD 边沿，得到采集动作
    ///
    /// 这是 C6-R1 判据**唯一可执行的形态**：真 `MediaRecorder` 的 stop/start
    /// 调用留在 wasm 侧不测，决策本身在 host 上真跑。
    pub fn on_vad_event(&mut self, ev: VadEvent) -> RecorderAction {
        match ev {
            VadEvent::Start => {
                self.speech_open = true;
                RecorderAction::Continue
            }
            VadEvent::Stop => {
                let previous_open = !self.speech_open;
                self.speech_open = false;
                if self.restart_on_vad_end {
                    RecorderAction::Restart { previous_open }
                } else {
                    // 降级档：不重启、不断流，控制帧照常发（R3 的被测路径）
                    RecorderAction::Continue
                }
            }
        }
    }
}

// ─────────────────── R6-1 / R14：下行转写帧解析与分流 ───────────────────

/// 下行转写帧（服务端 `emit_transcript` 的五个键）
///
/// `segment` / `call` **必须解析**，但用途是**留痕对齐**——日志里能与服务端
/// `voice_call_segment_transcribed` 的 `segment= / call=` 逐字对上。**不做去重键**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptFrame {
    pub segment: u32,
    pub call: u32,
    pub provisional: bool,
    pub text: String,
}

/// 解析一条下行文本帧；非 `transcript` 或其他形状一律 `None`（不猜）
pub fn parse_transcript_frame(raw: &str) -> Option<TranscriptFrame> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    if value.get("kind")?.as_str()? != "transcript" {
        return None;
    }
    Some(TranscriptFrame {
        segment: u32::try_from(value.get("segment")?.as_u64()?).ok()?,
        call: u32::try_from(value.get("call")?.as_u64()?).ok()?,
        provisional: value.get("provisional")?.as_bool()?,
        text: value.get("text")?.as_str()?.to_string(),
    })
}

/// 下行语音帧（服务端 `speech_frame`：`voice/output.rs:499-510`）
///
/// 线上形状：`{"kind":"speech","sentence":n,"audio":"<b64>","seq":k,"last":bool}`。
/// `audio` 是 STANDARD base64；`last=true` 是**句终结帧**（`bytes` 为空，只作冲尾）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechFrame {
    /// 句序号（服务端 `sentence_no`，1 起；逐块共用同一句号）
    pub sentence: u32,
    /// 解码后的音频块（`last=true` 时 `bytes` 为空）
    pub chunk: AudioChunk,
}

/// 解析一条 `speech` 下行帧；非 `speech` 或形状不对一律 `None`（不猜）
pub fn parse_speech_frame(raw: &str) -> Option<SpeechFrame> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    if value.get("kind")?.as_str()? != "speech" {
        return None;
    }
    let sentence = u32::try_from(value.get("sentence")?.as_u64()?).ok()?;
    let audio = value.get("audio")?.as_str()?;
    let bytes = BASE64.decode(audio).ok()?;
    let seq = u32::try_from(value.get("seq")?.as_u64()?).ok()?;
    let last = value.get("last")?.as_bool()?;
    Some(SpeechFrame {
        sentence,
        chunk: AudioChunk { bytes, seq, last },
    })
}

/// 一条通话 WS 下行帧的分类结果（**未知 kind 不再静默丢**：返回 `Unknown` 供计数）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownlinkFrame {
    /// 用户转写（只做字幕，不送 TTS）
    Transcript(TranscriptFrame),
    /// Agent 语音块（要播放）
    Speech(SpeechFrame),
    /// 非 JSON / 未知 kind / 形状不符
    Unknown,
}

/// 下行帧分类：`transcript` → 字幕；`speech` → 播放；其余 → `Unknown`
pub fn classify_downlink_frame(raw: &str) -> DownlinkFrame {
    if let Some(t) = parse_transcript_frame(raw) {
        return DownlinkFrame::Transcript(t);
    }
    if let Some(s) = parse_speech_frame(raw) {
        return DownlinkFrame::Speech(s);
    }
    DownlinkFrame::Unknown
}

/// 一次下行编排的统计（观测口径：`unknown` 是旧链路静默丢掉的帧数）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DownlinkStats {
    /// 收到的 transcript 帧数（interim 与 final 都算；只看字幕不看次数）
    pub transcriptions: u32,
    /// 真正交给播放的 speech 块数（不含 `last=true` 的句终结帧、迟到帧与本句已失败后的延迟块）
    pub speeches: u32,
    /// 句终结帧（`last=true`）数量
    pub sentence_ends: u32,
    /// 未知帧数（非 JSON / 未知 kind / 形状不符）
    pub unknown: u32,
    /// A16：被打断后迟到的旧句帧（已拒收，未播放）
    pub stale: u32,
    /// A13：本句已失败后只缓存、等句尾整句重试的延迟块
    pub deferred: u32,
    /// A13：触发「整句串接重试一次」的次数
    pub retried: u32,
    /// A13：重试仍失败而被跳过的句子数
    pub skipped: u32,
}

/// A16 迟到帧守卫：barge-in 清队列后，旧句在途的 speech 帧不得串入新通话。
///
/// 判据是「播放代数」（`Player::generation`，每次 `clear()` 自增一次）：
/// - 当前句起始时快照代数；同一句内代数没变 ⇒ 正常收；
/// - 代数变了（期间发生过打断 / 挂断清队列）⇒ 该句余帧全部拒收（`discarding`），
///   直到看到该句的 `last=true` **或** 收到一条 transcript（用户新一句开始，
///   新 turn 的 speech 随之而来）；
/// - 不在句中时来帧 —— 直接开新句并重新快照代数（句间打断不会误杀新句）。
#[derive(Debug, Clone)]
pub struct LateFrameGuard {
    sentence: Option<u32>,
    gen_at_sentence: u64,
    discarding: bool,
}

impl LateFrameGuard {
    /// 用当前播放代数建守卫
    pub fn new(generation: u64) -> Self {
        Self {
            sentence: None,
            gen_at_sentence: generation,
            discarding: false,
        }
    }

    /// 收到 transcript：用户新一句开始 ⇒ 结束丢弃态（新 turn 的 speech 可以进来）
    pub fn observe_transcript(&mut self) {
        if self.discarding {
            self.discarding = false;
            self.sentence = None;
        }
    }

    /// 是否能收下这一块；`false` = 迟到帧，拒收
    pub fn admit(&mut self, frame: &SpeechFrame, generation: u64) -> bool {
        if self.discarding {
            if frame.chunk.last {
                self.discarding = false;
                self.sentence = None;
            }
            return false;
        }
        match self.sentence {
            None => {
                // 句间：开新句（独立终结帧只记账，不算开句）
                if frame.chunk.last {
                    return true;
                }
                self.sentence = Some(frame.sentence);
                self.gen_at_sentence = generation;
                true
            }
            Some(s) => {
                if generation != self.gen_at_sentence {
                    // 期间打断过：本句余帧是旧轮迟到帧
                    self.discarding = true;
                    if frame.chunk.last {
                        self.discarding = false;
                        self.sentence = None;
                    }
                    return false;
                }
                if frame.sentence != s {
                    // 没等到 last 就换句（流内错误 / 无终结帧）：按新句重开
                    self.sentence = if frame.chunk.last {
                        None
                    } else {
                        Some(frame.sentence)
                    };
                    self.gen_at_sentence = generation;
                    return true;
                }
                if frame.chunk.last {
                    self.sentence = None;
                }
                true
            }
        }
    }
}

/// A13 句子缓冲：一句的字节先攒齐（逐块解码失败时句尾整句串接重试一次用）。
#[derive(Debug, Default)]
pub struct SentenceBuffer {
    sentence: Option<u32>,
    bytes: Vec<u8>,
    failed: bool,
}

impl SentenceBuffer {
    /// 本句是否已有块解码失败（后续块只缓存不逐块播，等句尾整句重试）
    pub fn is_failed(&self) -> bool {
        self.failed
    }

    /// 记入一块；若跨句则先返回上一句「需要串接重试的整句字节」（没失败过则 None）
    pub fn push(&mut self, sentence: u32, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut flush = None;
        if self.sentence != Some(sentence) {
            flush = self.take_retry();
            self.sentence = Some(sentence);
            self.bytes.clear();
            self.failed = false;
        }
        self.bytes.extend_from_slice(bytes);
        flush
    }

    /// 标记本句有块解码失败（句尾需要整句串接重试）
    pub fn mark_failed(&mut self) {
        self.failed = true;
    }

    /// 取走整句串接字节（仅当有块失败过）；无论成败都清掉失败标记
    pub fn take_retry(&mut self) -> Option<Vec<u8>> {
        let failed = std::mem::take(&mut self.failed);
        if failed && self.sentence.is_some() && !self.bytes.is_empty() {
            Some(std::mem::take(&mut self.bytes))
        } else {
            None
        }
    }

    /// 句子结束：重置当前句状态
    pub fn end_sentence(&mut self) {
        self.sentence = None;
        self.bytes.clear();
        self.failed = false;
    }
}

/// 通话 WS 下行编排：**`speech` 逐块播放、`transcript` 只做字幕**（A6）
///
/// 旧链路（`pump_transcripts`）把 `transcript`（用户转写）当成要念的话送 TTS
/// 复读 —— 方向错了，且 `speech` 帧被静默丢弃（`parse_transcript_frame` 只认
/// `kind == "transcript"`）⇒ Agent 永远无声。本函数是修好后的唯一编排：
///
/// - `speech` 且 `last == false` ⇒ 打分（A16 迟到帧拒收）后入句缓冲，
///   `await on_speech(frame)`（返回 `false` = 该块解码失败 → 本句余块只缓存，
///   句尾整句串接重试一次）；本句已失败后到达的块只缓存不逐块播（`deferred`）；
/// - `speech` 且 `last == true` ⇒ 只计 `sentence_ends`（**本句**结束，不是通话结束；
///   后续句的帧继续来，仍照常播放）；若本句有失败块 ⇒ `on_sentence_retry(bytes)`
///   串接整句重试一次，仍失败计 `skipped`（调用方在回调里落 notice）；
/// - `transcript` ⇒ `on_transcript(frame)`（调用方只刷字幕，**不送 TTS**），
///   并通知迟到守卫「用户新一句开始」；
/// - 其余 ⇒ `unknown += 1` + warn（不再静默丢，日志可查）。
///
/// `boundary` 是「播放代数」读取口（`Player::generation`）：每次 `clear()`
/// 自增 ⇒ 守卫据此识别打断后的迟到帧。
///
/// 串行 await 保证同一时刻只有一条 `play_one` 在跑；回调是注入的，
/// host 单测跑的就是这份编排。
pub async fn pump_downlink<S, SFut, R, RFut, T, G>(
    mut receiver: futures_channel::mpsc::UnboundedReceiver<String>,
    mut boundary: G,
    mut on_transcript: T,
    mut on_speech: S,
    mut on_sentence_retry: R,
) -> DownlinkStats
where
    T: FnMut(TranscriptFrame),
    S: FnMut(SpeechFrame) -> SFut,
    SFut: std::future::Future<Output = bool>,
    R: FnMut(Vec<u8>) -> RFut,
    RFut: std::future::Future<Output = bool>,
    G: FnMut() -> u64,
{
    let mut stats = DownlinkStats::default();
    let mut guard = LateFrameGuard::new(boundary());
    let mut buffer = SentenceBuffer::default();
    // A12：未知 kind 只 warn 一次（可观测但不刷屏），计数照旧逐帧累加
    let mut warned_unknown = false;
    loop {
        // 非阻塞排空 + 阻塞等下一帧：`try_recv` 失败就是 Empty 或 Disconnected，
        // 后者 `recv().await` 立刻返回 Err ⇒ 收尾（剩余失败句仍要重试一次）。
        let raw = match receiver.try_recv() {
            Ok(raw) => raw,
            Err(_) => match receiver.recv().await {
                Ok(raw) => raw,
                Err(_) => break,
            },
        };
        let generation = boundary();
        match classify_downlink_frame(&raw) {
            DownlinkFrame::Transcript(frame) => {
                stats.transcriptions += 1;
                guard.observe_transcript();
                on_transcript(frame);
            }
            DownlinkFrame::Speech(frame) => {
                if !guard.admit(&frame, generation) {
                    stats.stale += 1;
                    continue;
                }
                if frame.chunk.last {
                    // 句终结帧：本句结束（不是通话结束），后续句照常收
                    stats.sentence_ends += 1;
                    if let Some(bytes) = buffer.take_retry() {
                        stats.retried += 1;
                        if !on_sentence_retry(bytes).await {
                            stats.skipped += 1;
                        }
                    }
                    buffer.end_sentence();
                    continue;
                }
                // A13：先缓冲整句字节；块级解码失败只标记，句尾整句串接重试一次
                if let Some(prev) = buffer.push(frame.sentence, &frame.chunk.bytes) {
                    stats.retried += 1;
                    if !on_sentence_retry(prev).await {
                        stats.skipped += 1;
                    }
                }
                if buffer.is_failed() {
                    // 本句已失败过：余块只缓冲不逐块播（等句尾整句重试）
                    stats.deferred += 1;
                    continue;
                }
                stats.speeches += 1;
                let played = on_speech(frame).await;
                if !played {
                    buffer.mark_failed();
                }
            }
            DownlinkFrame::Unknown => {
                stats.unknown += 1;
                if !warned_unknown {
                    warned_unknown = true;
                    tracing::warn!(bytes = raw.len(), "下行未知帧（kind 不识别），已计数不中断");
                }
            }
        }
    }
    // 流断了但末句有失败块：仍试一次整句串接
    if let Some(bytes) = buffer.take_retry() {
        stats.retried += 1;
        if !on_sentence_retry(bytes).await {
            stats.skipped += 1;
        }
    }
    stats
}

/// 这一帧该不该念（R6-1 / R14：**只按 `provisional` 分流**）
///
/// interim 直接丢弃：服务端同一段会先发 interim 再发 final，两者 `(segment, call)`
/// 与文本都相同，interim 触发就是同一句话念两遍。空文本也不念。
pub fn should_speak(frame: &TranscriptFrame) -> bool {
    !frame.provisional && !frame.text.trim().is_empty()
}

// ──────────────────── C6-4 / R8：拨号与挂断（可计数） ────────────────────

/// 拨号 / 挂断的错误分类
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// 409 + `switch_required`：该 Agent 正在专注中（**不许重试、不许强进**）
    Conflict,
    /// 其他失败（网络 / 5xx / 契约不符）
    Failed(String),
}

/// 拨号成功后的回填值（`/call/start` 的响应的三字段）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallStartOk {
    pub call_id: String,
    pub project_id: String,
    pub task_id: String,
}

/// 由 HTTP 状态码与消息分类（冲突形态实测是 409 + `field.kind="switch_required"`）
pub fn classify_call_error(http_status: u16, message: &str) -> CallError {
    if http_status == 409 {
        return CallError::Conflict;
    }
    CallError::Failed(format!("HTTP {http_status}: {message}"))
}

/// 通话连接状态
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DialState {
    /// 未通话
    #[default]
    Idle,
    /// 拨号请求在飞
    Dialing,
    /// 已建立（`project_id` / `task_id` 要回填进 WS 握手 query）
    Connected { project_id: String, task_id: String },
}

/// 拨号器：**纯决策 + 计数，零 IO**
///
/// # 为什么把「发起」与「收结果」拆成两步
///
/// 真实现里 `/call/start` 是 HTTP（异步），而本层要 host 可测（同步）。如果
/// 给本结构塞一个 `CallTransport` trait，测试测的就是「假 transport 有没有被
/// 调」，正式路径是另一段 async 代码 —— **两条路径，测的不是真代码**。
///
/// 拆成 [`Self::begin_dial`] / [`Self::complete_dial`] 之后，wasm 侧只是在这
/// 两步之间夹一个 await，**决策与计数全走同一份代码**：
/// 「`call_start` 次数 == 1」这条断言因此对真实路径成立，不是对假实现成立。
#[derive(Debug, Default)]
pub struct Dialer {
    start_calls: u32,
    end_calls: u32,
    state: DialState,
    notice: Option<String>,
}

impl Dialer {
    pub fn new() -> Self {
        Self::default()
    }

    /// 发起拨号：**计数 +1 并进入 `Dialing`**。
    ///
    /// 已在通话 / 正在拨号时返回 `false` —— 这就是「零重试」在代码里的形态：
    /// 重复点击不会产生第二次 `call_start`。
    pub fn begin_dial(&mut self) -> bool {
        if !matches!(self.state, DialState::Idle) {
            return false;
        }
        self.start_calls += 1;
        self.state = DialState::Dialing;
        self.notice = None;
        true
    }

    /// 收拨号结果。返回是否接通。
    ///
    /// 冲突时：只提示、**零重试**、**不发挂断**（通话没建立，挂断是错误动作）。
    pub fn complete_dial(&mut self, result: Result<CallStartOk, CallError>) -> bool {
        match result {
            Ok(ok) => {
                self.state = DialState::Connected {
                    project_id: ok.project_id,
                    task_id: ok.task_id,
                };
                true
            }
            Err(CallError::Conflict) => {
                self.state = DialState::Idle;
                self.notice = Some(CONFLICT_NOTICE.to_string());
                false
            }
            Err(CallError::Failed(message)) => {
                self.state = DialState::Idle;
                self.notice = Some(format!("拨号失败：{message}"));
                false
            }
        }
    }

    /// 发起挂断：**只有已接通才允许**，计数 +1。
    pub fn begin_hang_up(&mut self) -> bool {
        if !matches!(self.state, DialState::Connected { .. }) {
            return false;
        }
        self.end_calls += 1;
        true
    }

    /// 收挂断结果：无论成败都回到 `Idle`（本地不能停留在「以为还在通话」）
    pub fn complete_hang_up(&mut self, result: Result<(), CallError>) {
        self.state = DialState::Idle;
        if let Err(e) = result {
            self.notice = Some(format!("挂断失败：{e:?}"));
        }
    }

    /// `call_start` 被调用次数（C6-4 的核心断言）
    pub fn start_calls(&self) -> u32 {
        self.start_calls
    }

    /// `call_end` 被调用次数（冲突后必须为 0）
    pub fn end_calls(&self) -> u32 {
        self.end_calls
    }

    pub fn state(&self) -> &DialState {
        &self.state
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.state, DialState::Connected { .. })
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
    }

    /// 接通后回填进 WS 握手 query 的两字段
    pub fn call_binding(&self) -> Option<(&str, &str)> {
        match &self.state {
            DialState::Connected {
                project_id,
                task_id,
            } => Some((project_id.as_str(), task_id.as_str())),
            _ => None,
        }
    }
}

// ──────────────────── P0-5：拨号在飞 × 离场收尾 ────────────────────

/// 拨号中被离场放弃时的回传文案（P0-5）：落地任务补发 `/call/end` 后用它回传链路，
/// 链路据此退出而不进入建 WS / 开采集。
pub const DIAL_ABANDONED: &str = "已取消拨号";

/// 离场时对「拨号在飞」的处置结果（P0-5）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialAbandon {
    /// 无事可做（没在拨号 / 已处理过）
    None,
    /// 拨号在飞：已打「放弃」标，`/call/start` 成功落地时由落地任务补发 `/call/end`
    Pending,
    /// 拨号结果已成功落地但链路还没消费：调用方**现在**补发 `/call/end`
    Now,
}

/// 拨号在飞期间的共享判据（P0-5；`Rc<RefCell<DialFlight>>` 共享 —— 组件卸载后
/// `Signal` 归 scope 所有会失效，而 detached 的落地任务必须还持有这份判据）。
///
/// 场景：`call:<id>` → `begin_dial` → await `/call/start` 期间离场 → 组件卸载。
/// 卸载会 drop 掉启动链 future（dioxus `remove_scope` → `remove_task`），但
/// `/call/start` 已在飞（落地任务本身是 detached 的 `spawn_local`）：若它成功，
/// 后端已经 `enter_reflex` + 建了通话任务，前端若不补发 `/call/end`，就留下
/// 「没人在听、还在自己跑」的残留 reflex。
///
/// 状态机（`begin → land_ok/land_err → claim_ok/consumed` 与 `abandon` 交错）：
/// - `Dialing`：请求在飞、未离场
/// - `AbandonedDialing`：请求在飞、已离场 → 落地侧 `land_ok` 返回 `true`（自己补发 `/call/end`）
/// - `LandedOk`：成功落地、未离场 → 等链路 `claim_ok`
/// - `AbandonedLandedOk`：成功落地、链路未消费时已离场 → `abandon` 返回 `Now`（离场方立即补发）
///
/// **失败落地 `land_err` 一律回 `Idle`**：通话没建立，不得误发 `/call/end`。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DialFlight {
    state: DialFlightState,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum DialFlightState {
    #[default]
    Idle,
    Dialing,
    AbandonedDialing,
    LandedOk,
    AbandonedLandedOk,
}

impl DialFlight {
    pub fn new() -> Self {
        Self::default()
    }

    /// 拨号发起：标记「在飞」。每次 `begin_dial` 成功时调用。
    pub fn begin(&mut self) {
        self.state = DialFlightState::Dialing;
    }

    /// 离场收尾标记（use_drop / stop_all / hang_up 在 `Dialing` 期调用）。
    pub fn abandon(&mut self) -> DialAbandon {
        match self.state {
            DialFlightState::Dialing => {
                self.state = DialFlightState::AbandonedDialing;
                DialAbandon::Pending
            }
            DialFlightState::LandedOk => {
                self.state = DialFlightState::AbandonedLandedOk;
                DialAbandon::Now
            }
            _ => DialAbandon::None,
        }
    }

    /// `/call/start` 成功落地（落地任务调用）：返回 `true` ⇒ 这次通话已被离场放弃，
    /// **落地任务自己**必须补发 `/call/end`（此时链路可能已经卸载，不能靠它）。
    pub fn land_ok(&mut self) -> bool {
        match self.state {
            DialFlightState::AbandonedDialing => {
                self.state = DialFlightState::Idle;
                true
            }
            DialFlightState::Dialing => {
                self.state = DialFlightState::LandedOk;
                false
            }
            _ => false,
        }
    }

    /// `/call/start` 失败落地（落地任务调用）：清状态，**不**补发 `/call/end`。
    pub fn land_err(&mut self) {
        self.state = DialFlightState::Idle;
    }

    /// 链路消费成功结果：返回 `true` = 正常继续（`complete_dial` → `Connected`）；
    /// `false` = 已被离场放弃（离场方已补发 `/call/end`），链路**不得**进入 Connected。
    pub fn claim_ok(&mut self) -> bool {
        match self.state {
            DialFlightState::LandedOk => {
                self.state = DialFlightState::Idle;
                true
            }
            DialFlightState::AbandonedLandedOk => {
                self.state = DialFlightState::Idle;
                false
            }
            _ => false,
        }
    }
}

// ═══════════════ 五期 C8：通话面板的三个纯逻辑件（host 可测） ═══════════════
//
// 三者的共同点：**都是展示层的状态迁移，都不是 IO**。所以它们放这里、
// 由 host 档单测覆盖，UI 只做「把状态画出来」——这样通话面板的判据
// （AC2 / AC7）不依赖真机就能验。

/// 通话时长格式化：`90` → `"01:30"`，`3725` → `"1:02:05"`。
///
/// 口径：**只从 `DialState::Connected` 起算**（AC2）。进 `Dialing` 就开始跳秒
/// 会让人以为已经接通了。调用方负责「只在 Connected 后喂秒数」，本函数只做
/// 数字到字符串的纯转换。
///
/// 秒数不设上限：超过 1 小时自动升位到 `h:mm:ss`，不截断成 `59:59`。
pub fn format_call_duration(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// 时长秒数推进：**只在 `Connected` 时 +1，其它状态归零**。
///
/// AC2 的「时长仅 Connected 后开始秒级递增」在这里是可测的：拨号中（`Dialing`）
/// 读到的恒是 0，所以 UI 不可能在没接通时跳秒。归零而不是冻结，是因为
/// 「上一通的 03:21」出现在新一通拨号态里同样是错的读数。
pub fn advance_elapsed(state: &DialState, current: u64) -> u64 {
    match state {
        DialState::Connected { .. } => current.saturating_add(1),
        _ => 0,
    }
}

/// 通话控制面板的四个开关（v2：**默认纯语音** —— 说与听开，视觉两路关）。
///
/// 只管「开关的期望状态」，不管落点：麦克风落 `MediaStreamTrack::enabled`、
/// 声音落 `GainNode::gain`、摄像头/共享屏幕落 `getUserMedia`/`getDisplayMedia`
/// 拿到的轨道（都在 `runtime.rs`）。分开的理由与 P7 同源——
/// 纯逻辑在 host 上真跑单测，媒体调用只在真机路径上发生一次。
///
/// 视觉两路**互斥**：同一时刻最多一路开着。视觉预算（4 张 / 10MB）是同一条消息
/// 共享的，两路各出帧会很快把它占满；而且 `getDisplayMedia` 必须在用户手势里
/// 直调，「默认关 + 用户主动点开」既是产品口径也是浏览器硬要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallControls {
    mic_on: bool,
    speaker_on: bool,
    camera_on: bool,
    screen_on: bool,
}

impl Default for CallControls {
    /// 默认纯语音：麦克风与声音开（进通话要先能说能听），摄像头与共享屏幕关。
    fn default() -> Self {
        Self {
            mic_on: true,
            speaker_on: true,
            camera_on: false,
            screen_on: false,
        }
    }
}

impl CallControls {
    pub fn new() -> Self {
        Self::default()
    }

    /// 切换麦克风，返回切换后的状态（`true` = 现在开着）
    pub fn toggle_mic(&mut self) -> bool {
        self.mic_on = !self.mic_on;
        self.mic_on
    }

    /// 切换声音，返回切换后的状态（`true` = 现在开着）
    pub fn toggle_speaker(&mut self) -> bool {
        self.speaker_on = !self.speaker_on;
        self.speaker_on
    }

    /// 切换摄像头，返回切换后的状态（`true` = 现在开着）。
    ///
    /// 互斥：开摄像头自动把 `screen_on` 置 `false`（同时最多一路）。
    /// 关摄像头不碰 `screen_on`（它本来就是 false，或本来就是用户在用的那一路）。
    pub fn toggle_camera(&mut self) -> bool {
        self.camera_on = !self.camera_on;
        if self.camera_on {
            self.screen_on = false;
        }
        self.camera_on
    }

    /// 切换共享屏幕，返回切换后的状态（`true` = 现在开着）。
    ///
    /// 互斥：开共享屏幕自动把 `camera_on` 置 `false`（同时最多一路）。
    pub fn toggle_screen(&mut self) -> bool {
        self.screen_on = !self.screen_on;
        if self.screen_on {
            self.camera_on = false;
        }
        self.screen_on
    }

    pub fn mic_on(&self) -> bool {
        self.mic_on
    }

    pub fn speaker_on(&self) -> bool {
        self.speaker_on
    }

    /// 摄像头期望状态（默认关）。
    pub fn camera_on(&self) -> bool {
        self.camera_on
    }

    /// 共享屏幕期望状态（默认关）。
    pub fn screen_on(&self) -> bool {
        self.screen_on
    }

    /// 单路强制设置摄像头状态，不碰其他三路。
    ///
    /// 给「浏览器侧把轨道掐了」的场景用（`track.onended` → 状态机回 Idle →
    /// UI 必须跟着回关态）。**不能调 `reset()`**——那会把麦克风/声音一起复位，
    /// 把一次浏览器侧的结束变成「用户突然听不见」。开摄像头时同 `toggle_camera`
    /// 一样把 `screen_on` 置 false（保持两路互斥）。
    pub fn set_camera_on(&mut self, on: bool) {
        self.camera_on = on;
        if on {
            self.screen_on = false;
        }
    }

    /// 单路强制设置共享屏幕状态，不碰其他两路（理由同 `set_camera_on`）。
    pub fn set_screen_on(&mut self, on: bool) {
        self.screen_on = on;
        if on {
            self.camera_on = false;
        }
    }

    /// 重新开始一次通话时复位成默认（纯语音）：上一轮的静音与视觉开关
    /// 都不该被带进新通话——「开新通话却听不见」是比「忘记关麦」更难查的
    /// 一类缺陷，摄像头/共享屏幕同样不能悄悄开着进新通话。
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// 「已挂断」徽标：**展示层事实，不是拨号器状态**。
///
/// # 为什么不是 `DialState` 的第四个变体
///
/// [`DialState`] 是纯决策器的状态机，`complete_hang_up` 打回 `Idle` 是正确
/// 语义（挂断完成 = 可以再次拨号）。给它塞 `HungUp` 会污染 `begin_dial` 的
/// 守卫，也会让「能否重拨」变成两个地方都要判。
///
/// # 但也不能不与 `DialState` 联动
///
/// 只在本结构里记「挂断过」，会出现**双真相**：状态已是新通话（`Dialing` /
/// `Connected`），徽标还写着「已挂断」。所以 [`Self::sync_with`] 是**唯一**
/// 允许推进徽标的入口，它在 `Dialing` / `Connected` 时强制清空。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallBadge {
    last_hang_up: Option<String>,
}

impl CallBadge {
    pub fn new() -> Self {
        Self::default()
    }

    /// 与 `DialState` 联动：进入 `Dialing` / `Connected` 时**必须**清空。
    ///
    /// 返回是否发生了清空（便于调用方断言 / 记日志）。
    pub fn sync_with(&mut self, state: &DialState) -> bool {
        match state {
            DialState::Dialing | DialState::Connected { .. } => self.last_hang_up.take().is_some(),
            DialState::Idle => false,
        }
    }

    /// 记录一次挂断（由挂断动作在真正完成时调）。
    ///
    /// ⚠️ 调用方必须先跑 [`Self::sync_with`]，否则可能出现「刚连上就被盖上
    /// 已挂断徽标」的时序倒挂。
    pub fn mark_hang_up(&mut self, reason: impl Into<String>) {
        self.last_hang_up = Some(reason.into());
    }

    /// 徽标文案（`None` = 不显示）
    pub fn label(&self) -> Option<&str> {
        self.last_hang_up.as_deref()
    }

    pub fn is_shown(&self) -> bool {
        self.last_hang_up.is_some()
    }
}

// ───────────────── C6-2：块 → driver → 播（可测的窄面） ─────────────────

/// 一轮 speak 的观测结果
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpeakOutcome {
    /// 编排层累计入队块数（`PlaybackDriver::enqueued()` 的**单轮**读数）
    ///
    /// ⚠️ 这是**单段口径**：每段 final 各用一个新 driver。报告里报「多段累计」
    /// 必须写清是调用方逐段累加，不许把单段数字冒充总数。
    pub enqueued: u32,
    /// 真正交给播放函数的块数
    pub played: u32,
    /// 是否提前中止（停止标志 / 播放失败）
    pub stopped_early: bool,
}

// ══════════════════════ 真驱动（wasm 侧唯一碰 web_sys / 网络的地方） ══════════════════════
//
// 本段以下全部是 `target_arch = "wasm32"` 专属：上面那层纯逻辑在 host 上真跑单测，
// 这一层只做「把纯逻辑的决策落到真实对象上」，逐行短、无分支。host 编译时整块不存在，
// 所以不会出现「`WebSocket` 在 host 上构造即 panic」的问题。

/// 真 WebSocket 上行（薄包装，`send_*` 失败只记日志——连接已断时发什么都白搭）
#[cfg(target_arch = "wasm32")]
pub struct WebSocketSink {
    ws: web_sys::WebSocket,
}

#[cfg(target_arch = "wasm32")]
impl WebSocketSink {
    pub fn new(ws: web_sys::WebSocket) -> Self {
        // 下行只收文本帧（服务端零 `send_binary`），但显式声明一次免得将来漏配
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
        Self { ws }
    }
}

#[cfg(target_arch = "wasm32")]
impl CallSocket for WebSocketSink {
    fn send_binary(&mut self, bytes: &[u8]) {
        if let Err(e) = self.ws.send_with_u8_array(bytes) {
            tracing::warn!(error = ?e, "上行音频帧发送失败（连接可能已断）");
        }
    }

    fn send_text(&mut self, text: &str) {
        if let Err(e) = self.ws.send_with_str(text) {
            tracing::warn!(error = ?e, "上行控制帧发送失败（连接可能已断）");
        }
    }
}

/// 拨号的 HTTP 实现（**与 host 测共用同一套决策代码**：这里只做 IO）
///
/// 不挂 `cfg(wasm32)`：`reqwest` 在 host 上照样能编译，且这样「拨号 → 回填 →
/// 握手」的编排就只有一套写法，不会被 `cfg` 拆成两份后各自漂移。
pub async fn http_call_start(agent_id: &str) -> Result<CallStartOk, CallError> {
    let body = serde_json::json!({ "agent_id": agent_id });
    match crate::api::api_post_json_raw(CALL_START_PATH, &body).await {
        Ok(raw) => {
            // 本仓信封：`{code,message,data}`
            let data = raw.get("data").cloned().unwrap_or(serde_json::Value::Null);
            let pick = |key: &str| data.get(key).and_then(|v| v.as_str()).map(str::to_string);
            match (pick("call_id"), pick("project_id"), pick("task_id")) {
                (Some(call_id), Some(project_id), Some(task_id)) => Ok(CallStartOk {
                    call_id,
                    project_id,
                    task_id,
                }),
                _ => Err(CallError::Failed(format!("拨号响应形状不符：{raw}"))),
            }
        }
        Err(e) => Err(classify_call_error(e.http_status, &e.message)),
    }
}

pub async fn http_call_end(agent_id: &str) -> Result<(), CallError> {
    let body = serde_json::json!({ "agent_id": agent_id });
    crate::api::api_post_json_raw(CALL_END_PATH, &body)
        .await
        .map(|_| ())
        .map_err(|e| classify_call_error(e.http_status, &e.message))
}

/// 念一段：拉流（注入）→ 逐块分发（`PlaybackDriver`）→ 逐块播放（注入）
///
/// 两个注入点是为了 host 测不需要网络与 `AudioContext`：
/// `fetch` 与 `play` 可以传返回固定值的闭包，中间的入队/取块逻辑是**同一份**代码。
///
/// ⚠️ 红线 1：本函数必须**在 `spawn_local` 里**被调用，**不许在 WS 的 `onmessage`
/// 回调里 await** —— 那会把上行音频与控制帧一起堵住。
pub async fn speak_once<FE, P, Fut>(
    text: String,
    should_stop: &dyn Fn() -> bool,
    fetch: FE,
    mut play: P,
) -> (SpeakOutcome, Option<String>)
where
    FE: std::future::Future<Output = Result<Vec<AudioChunk>, String>>,
    P: FnMut(AudioChunk) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    if text.trim().is_empty() {
        return (SpeakOutcome::default(), None);
    }
    let chunks = match fetch.await {
        Ok(chunks) => chunks,
        // 拉流失败只进 notice：WS 保持连接、不重试（R6-3）
        Err(e) => {
            return (
                SpeakOutcome::default(),
                Some(format!("TTS 流拉取失败：{e}")),
            );
        }
    };
    if chunks.is_empty() {
        // 后端未配语音端点时这里是**正常路径**：不提示、不重试
        return (SpeakOutcome::default(), None);
    }

    let mut driver = PlaybackDriver::new();
    let mut ok = true;
    let mut error: Option<String> = None;
    let mut played = 0u32;

    for chunk in chunks {
        if should_stop() {
            break;
        }
        if driver.feed(chunk) == FeedOutcome::StreamEnded {
            continue;
        }
        let Some(next) = driver.next_chunk() else {
            continue;
        };
        match play(next).await {
            Ok(()) => played += 1,
            Err(e) => {
                ok = false;
                error = Some(format!("播放失败：{e}"));
                break;
            }
        }
    }

    let outcome = SpeakOutcome {
        enqueued: driver.enqueued(),
        played,
        stopped_early: !ok || should_stop(),
    };
    // 「这一轮播完了吗」必须可观测（V3 的静默不出声正是状态不可观测）：
    // `is_finished` = 收到终结帧且队列已空；`stream_ended` 单独看终结帧到没到。
    if !(driver.is_finished() || driver.stream_ended()) {
        tracing::debug!(
            enqueued = outcome.enqueued,
            played = outcome.played,
            queued = driver.queued(),
            "TTS 流提前中断：队列或终结帧不完整"
        );
    }
    (outcome, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── R9-2：握手失败 vs 掉线的文案决策 ──

    #[test]
    fn handshake_failure_keeps_the_specific_notice() {
        // 浏览器对失败握手也 fire close；此时 on_error 已写「登录过期」，
        // 返回 None = 一个字都不覆盖。
        assert_eq!(close_notice_on_disconnect(true), None);
    }

    #[test]
    fn established_disconnect_gets_generic_notice() {
        assert_eq!(
            close_notice_on_disconnect(false),
            Some("通话连接已断开，可重新拨号")
        );
    }

    // ── C6-1：帧类型不混（正向守恒三条） ──

    #[derive(Default)]
    struct RecordingSocket {
        frames: Vec<FrameKind>,
    }

    impl CallSocket for RecordingSocket {
        fn send_binary(&mut self, bytes: &[u8]) {
            self.frames.push(FrameKind::Binary(bytes.len()));
        }

        fn send_text(&mut self, text: &str) {
            self.frames.push(FrameKind::Text(text.to_string()));
        }
    }

    /// 文本帧的键集必须恰好是 `{"kind"}`（红线 2 的可测形态，多一键就红）
    fn assert_keyset_is_kind_only(text: &str) {
        let value: serde_json::Value = serde_json::from_str(text).expect("控制帧必须是合法 JSON");
        let object = value.as_object().expect("控制帧必须是对象");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["kind"],
            "控制帧键集必须恰为 {{kind}}，实际 {keys:?}"
        );
    }

    #[test]
    fn c6_1_frames_keep_binary_and_text_apart() {
        let mut router = UplinkRouter::new(RecordingSocket::default());
        // 音频块 ×3 与 VAD 边沿交替
        router.push_audio(&[1, 2, 3]);
        router.send_control(ControlKind::VadStart);
        router.push_audio(&[4, 5]);
        router.push_audio(&[6]);
        router.send_control(ControlKind::VadEnd);

        let frames = &router.socket().frames;
        assert_eq!(
            *frames,
            vec![
                FrameKind::Binary(3),
                FrameKind::Text("{\"kind\":\"vad_start\"}".to_string()),
                FrameKind::Binary(2),
                FrameKind::Binary(1),
                FrameKind::Text("{\"kind\":\"vad_end\"}".to_string()),
            ]
        );

        // ① 二进制帧计数 == 音频块上推次数
        assert_eq!(router.audio_frames(), 3);
        // ② 文本帧计数 == VAD 边沿次数
        assert_eq!(router.control_frames(), 2);
        // ③ 每条文本帧 parse 后键集恰 {kind}
        for frame in frames {
            if let FrameKind::Text(text) = frame {
                assert_keyset_is_kind_only(text);
            }
        }
    }

    #[test]
    fn c6_1_binary_path_never_carries_control_frames() {
        let mut router = UplinkRouter::new(RecordingSocket::default());
        router.send_control(ControlKind::BargeIn);
        // 控制帧不产生任何二进制帧（守恒的另一半）
        assert_eq!(router.audio_frames(), 0);
        assert_eq!(router.control_frames(), 1);
        assert!(matches!(
            router.socket().frames.as_slice(),
            [FrameKind::Text(_)]
        ));
    }

    #[test]
    fn c6_1_empty_audio_block_is_not_sent() {
        let mut router = UplinkRouter::new(RecordingSocket::default());
        router.push_audio(&[]);
        assert_eq!(router.audio_frames(), 0);
        assert!(router.socket().frames.is_empty());
    }

    /// 降级档跑同一组守恒断言（R3：不另写一套）
    #[test]
    fn c6_r3_degraded_policy_keeps_control_frames_flowing() {
        let mut policy = RecorderRestartPolicy::degraded();
        let mut router = UplinkRouter::new(RecordingSocket::default());

        assert_eq!(
            policy.on_vad_event(VadEvent::Start),
            RecorderAction::Continue
        );
        router.send_control(ControlKind::VadStart);
        router.push_audio(&[9, 9]);
        // 降级档：vad_end 不重启采集，但控制帧照常发
        assert_eq!(
            policy.on_vad_event(VadEvent::Stop),
            RecorderAction::Continue
        );
        router.send_control(ControlKind::VadEnd);

        assert_eq!(router.audio_frames(), 1);
        assert_eq!(router.control_frames(), 2);
    }

    // ── C6-R1：重启决策（host 可执行的唯一形态） ──

    #[test]
    fn c6_r1_vad_end_restarts_in_production_mode() {
        let mut policy = RecorderRestartPolicy::production();
        assert_eq!(
            policy.on_vad_event(VadEvent::Start),
            RecorderAction::Continue
        );
        assert_eq!(
            policy.on_vad_event(VadEvent::Stop),
            RecorderAction::Restart {
                previous_open: false
            }
        );
    }

    #[test]
    fn c6_r1_vad_start_never_restarts() {
        let mut policy = RecorderRestartPolicy::production();
        assert_eq!(
            policy.on_vad_event(VadEvent::Start),
            RecorderAction::Continue
        );
        assert_eq!(
            policy.on_vad_event(VadEvent::Start),
            RecorderAction::Continue
        );
    }

    #[test]
    fn c6_r1_second_vad_end_still_restarts_and_flags_unclosed_segment() {
        let mut policy = RecorderRestartPolicy::production();
        policy.on_vad_event(VadEvent::Start);
        assert_eq!(
            policy.on_vad_event(VadEvent::Stop),
            RecorderAction::Restart {
                previous_open: false
            }
        );
        // 没有新的 vad_start 又来一个 vad_end：仍要重启（幂等），但标记上一段未闭合
        assert_eq!(
            policy.on_vad_event(VadEvent::Stop),
            RecorderAction::Restart {
                previous_open: true
            }
        );
    }

    #[test]
    fn c6_r1_degraded_switch_is_the_only_difference() {
        assert!(RecorderRestartPolicy::production().restart_on_vad_end());
        assert!(!RecorderRestartPolicy::degraded().restart_on_vad_end());
        // 同一份代码、同一个决策函数，只有开关不同
        let mut degraded = RecorderRestartPolicy::degraded();
        degraded.on_vad_event(VadEvent::Start);
        assert_eq!(
            degraded.on_vad_event(VadEvent::Stop),
            RecorderAction::Continue
        );
    }

    // ── C6-3：握手 URL ──

    #[test]
    fn c6_3_ws_url_carries_project_and_task() {
        let params = CallWsParams::new("agent-1").with_call("prj-9", "task-8");
        let url = build_call_ws_url("http://localhost:3000", &params).expect("同源可用");
        assert!(
            url.starts_with("ws://localhost:3000/api/v1/voice/call/ws?"),
            "{url}"
        );
        assert!(url.contains("agent_id=agent-1"), "{url}");
        assert!(url.contains("project_id=prj-9"), "{url}");
        assert!(url.contains("task_id=task-8"), "{url}");
        // 只带一次 `?`（build_query_string 自带前导问号，不许重复补）
        assert_eq!(url.matches('?').count(), 1, "{url}");
    }

    #[test]
    fn c6_3_half_binding_is_dropped_as_unspecified() {
        let mut params = CallWsParams::new("agent-1");
        params.project_id = Some("prj-9".to_string());
        // task_id 缺失 ⇒ 两个都不带（后端 call_context 的半绑定口径）
        let url = build_call_ws_url("http://h:1", &params).expect("同源可用");
        assert!(!url.contains("project_id"), "{url}");
        assert!(!url.contains("task_id"), "{url}");
        assert!(url.contains("agent_id=agent-1"), "{url}");
    }

    #[test]
    fn c6_3_no_query_means_no_trailing_question_mark() {
        let url = build_call_ws_url("http://h:1", &CallWsParams::new("")).expect("同源可用");
        assert_eq!(url, "ws://h:1/api/v1/voice/call/ws");
        assert!(!url.ends_with('?'));
    }

    #[test]
    fn c6_r16_scheme_follows_origin() {
        assert_eq!(
            ws_url_from_origin("http://localhost:3000").as_deref(),
            Some("ws://localhost:3000")
        );
        assert_eq!(
            ws_url_from_origin("https://api.example.com/").as_deref(),
            Some("wss://api.example.com")
        );
        assert_eq!(
            ws_url_from_origin("wss://edge.example.com").as_deref(),
            Some("wss://edge.example.com")
        );
    }

    #[test]
    fn c6_r16_missing_origin_is_not_a_network_error() {
        assert_eq!(ws_url_from_origin("null"), None);
        assert_eq!(ws_url_from_origin(""), None);
        assert_eq!(ws_url_from_origin("   "), None);
        let err = build_call_ws_url("null", &CallWsParams::new("a")).unwrap_err();
        assert_eq!(err, CallUrlError::OriginUnavailable);
        let text = err.to_string();
        // 不许写成「网络错误」，要给出可操作动作
        assert!(!text.contains("网络错误"), "{text}");
        assert!(text.contains("同源"), "{text}");
    }

    // ── R6-1 / R14：转写帧解析与分流 ──

    #[test]
    fn c6_r14_interim_and_final_share_segment_and_call() {
        let interim = parse_transcript_frame(
            r#"{"kind":"transcript","segment":3,"call":7,"provisional":true,"text":"你好"}"#,
        )
        .expect("interim 可解析");
        let final_frame = parse_transcript_frame(
            r#"{"kind":"transcript","segment":3,"call":7,"provisional":false,"text":"你好"}"#,
        )
        .expect("final 可解析");

        // 同一对 (segment, call) + 同一份文本 ⇒ 不能当去重键，否则 final 被丢
        assert_eq!(
            (interim.segment, interim.call),
            (final_frame.segment, final_frame.call)
        );
        assert_eq!(interim.text, final_frame.text);
        assert_ne!(should_speak(&interim), should_speak(&final_frame));
        assert!(!should_speak(&interim));
        assert!(should_speak(&final_frame));
    }

    #[test]
    fn c6_r1_non_transcript_or_malformed_frames_are_ignored() {
        assert!(parse_transcript_frame(r#"{"kind":"other"}"#).is_none());
        assert!(parse_transcript_frame(r#"{"kind":"transcript"}"#).is_none());
        assert!(parse_transcript_frame("not json").is_none());
    }

    // ── C6-2：块真进播放队列（单段口径） ──

    fn chunk(seq: u32, last: bool) -> AudioChunk {
        AudioChunk {
            bytes: if last { Vec::new() } else { vec![seq as u8; 4] },
            seq,
            last,
        }
    }

    /// 用假的 fetch / play 驱动**真实的 `speak_once`**：这是 C6-2 的可执行形态。
    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut fut = Box::pin(fut);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("被测 future 不应 pending（假 fetch/play 全部立即就绪）"),
        }
    }

    #[test]
    fn c6_2_speak_once_feeds_real_driver() {
        let chunks = vec![
            chunk(0, false),
            chunk(1, false),
            chunk(2, false),
            chunk(3, true),
        ];
        let mut played = Vec::new();
        let (outcome, error) = block_on(speak_once(
            "你好".to_string(),
            &|| false,
            async move { Ok::<_, String>(chunks) },
            |c: AudioChunk| {
                played.push(c.seq);
                async { Ok::<(), String>(()) }
            },
        ));
        assert!(error.is_none());
        assert_eq!(outcome.enqueued, 3, "终结帧不入队");
        assert_eq!(outcome.played, 3);
        assert_eq!(played, vec![0, 1, 2], "出队序列 == 入队序列");
        assert!(!outcome.stopped_early);
    }

    #[test]
    fn c6_r6_3_fetch_failure_only_reports_and_does_not_retry() {
        let mut fetch_calls = 0u32;
        let (outcome, error) = block_on(speak_once(
            "你好".to_string(),
            &|| false,
            async {
                fetch_calls += 1;
                Err::<Vec<AudioChunk>, String>("boom".to_string())
            },
            |_: AudioChunk| async { Ok::<(), String>(()) },
        ));
        assert_eq!(fetch_calls, 1, "失败不重试");
        assert_eq!(outcome.enqueued, 0);
        assert!(error.expect("要进 notice").contains("TTS 流拉取失败"));
    }

    #[test]
    fn c6_r6_1_empty_interim_text_never_reaches_tts() {
        // interim 帧被 `should_speak` 挡住 ⇒ `speak_once` 压根不会被调用。
        // 这里再从另一侧兜一层：即便被调用，空文本也不发请求。
        let mut fetch_calls = 0u32;
        let (outcome, error) = block_on(speak_once(
            "   ".to_string(),
            &|| false,
            async {
                fetch_calls += 1;
                Ok::<_, String>(Vec::new())
            },
            |_: AudioChunk| async { Ok::<(), String>(()) },
        ));
        assert_eq!(fetch_calls, 0, "空文本不发请求");
        assert!(error.is_none(), "空文本不是错误");
        assert_eq!(outcome.enqueued, 0);
    }

    #[test]
    fn c6_2_stop_flag_ends_the_round_early() {
        let chunks = vec![chunk(0, false), chunk(1, false), chunk(2, false)];
        let calls = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let seen = std::rc::Rc::clone(&calls);
        let (outcome, error) = block_on(speak_once(
            "你好".to_string(),
            &|| true,
            async move { Ok::<_, String>(chunks) },
            move |_| {
                seen.set(seen.get() + 1);
                async { Ok::<(), String>(()) }
            },
        ));
        assert!(error.is_none());
        assert!(outcome.stopped_early);
        assert_eq!(calls.get(), 0, "停止标志置位后一块都不许播");
    }

    // ── A6：speech 下行帧解析 + pump_downlink（speech→播放，transcript→字幕） ──

    /// 造一条 transcript 下行帧（服务端 `emit_transcript` 的五个键，一字不差）
    fn transcript(segment: u32, call_idx: u32, provisional: bool, text: &str) -> String {
        format!(
            r#"{{"kind":"transcript","segment":{segment},"call":{call_idx},"provisional":{provisional},"text":"{text}"}}"#
        )
    }

    fn speech(seq: u32, last: bool, sentence: u32) -> String {
        let payload = if last { Vec::new() } else { vec![seq as u8; 3] };
        let b64 = BASE64.encode(&payload);
        format!(
            r#"{{"kind":"speech","sentence":{sentence},"audio":"{b64}","seq":{seq},"last":{last}}}"#
        )
    }

    /// speech 帧解析：`audio` base64 还原成原字节，`sentence`/`seq`/`last` 三字段对齐。
    /// 断的是「后端 `voice/output.rs` `speech_frame` 的契约字段没被前端认全」——
    /// 旧版 `parse_transcript_frame` 只认 kind=transcript，speech 帧静默丢 = Agent 无声。
    #[test]
    fn a6_speech_frame_parses_into_audio_chunk() {
        let frame = parse_speech_frame(&speech(7, false, 2)).expect("合法 speech 帧必须能解析");
        assert_eq!(frame.sentence, 2);
        assert_eq!(frame.chunk.bytes, vec![7u8; 3], "base64 必须还原成原始字节");
        assert_eq!(frame.chunk.seq, 7);
        assert!(!frame.chunk.last);
    }

    /// 句终结帧（`last=true`，`audio` 空串）：照常解析，`bytes` 空 + `last` 真。
    #[test]
    fn a6_speech_terminator_keeps_last_true_and_empty_bytes() {
        let frame = parse_speech_frame(&speech(9, true, 2)).expect("终结帧必须能解析");
        assert!(frame.chunk.bytes.is_empty());
        assert!(frame.chunk.last);
        assert_eq!(frame.chunk.seq, 9);
    }

    /// 非 speech / 坏 base64 / 缺字段：一律 None（不猜、不 panic）。
    #[test]
    fn a6_speech_frame_rejects_wrong_kind_and_bad_base64() {
        assert!(parse_speech_frame(r#"{"kind":"transcript","text":"你好"}"#).is_none());
        assert!(
            parse_speech_frame(
                r#"{"kind":"speech","sentence":1,"audio":"!!!","seq":0,"last":false}"#
            )
            .is_none()
        );
        assert!(parse_speech_frame(r#"{"kind":"speech","sentence":1}"#).is_none());
        assert!(parse_speech_frame("not json").is_none());
    }

    /// 分类：transcript / speech / 其余→Unknown（**未知 kind 不再静默丢**，
    /// 旧链路把 speech 当 Unknown 丢掉，这条断言钉的就是那个缺陷形态）。
    #[test]
    fn a6_classify_downlink_never_silently_drops_speech() {
        assert!(matches!(
            classify_downlink_frame(&transcript(1, 1, false, "你好")),
            DownlinkFrame::Transcript(_)
        ));
        assert!(matches!(
            classify_downlink_frame(&speech(0, false, 1)),
            DownlinkFrame::Speech(_)
        ));
        assert_eq!(
            classify_downlink_frame(r#"{"kind":"other"}"#),
            DownlinkFrame::Unknown
        );
        assert_eq!(classify_downlink_frame("not json"), DownlinkFrame::Unknown);
    }

    /// 编排：speech 块按到达顺序逐块进 `on_speech`（带句子号/序号），
    /// transcript 只进 `on_transcript`（**绝不触发 on_speech** —— 停掉「用户转写送 TTS 复读」）。
    /// A11：`last=true` 只表示**本句**结束（不是通话结束），后续句的帧照常进播放。
    #[test]
    fn a6_pump_downlink_plays_speech_and_only_subtitles_transcript() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(transcript(1, 1, false, "你说的话"))
            .unwrap();
        tx.unbounded_send(speech(0, false, 1)).unwrap();
        tx.unbounded_send(transcript(2, 2, true, "中间转写"))
            .unwrap();
        tx.unbounded_send(speech(1, false, 1)).unwrap();
        tx.unbounded_send(speech(2, true, 1)).unwrap();
        tx.unbounded_send(speech(0, false, 2)).unwrap();
        tx.unbounded_send(speech(0, true, 2)).unwrap();
        drop(tx);

        let subtitles: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
        let sub_seen = std::rc::Rc::clone(&subtitles);
        let played: std::rc::Rc<std::cell::RefCell<Vec<(u32, u32)>>> = Default::default();
        let play_seen = std::rc::Rc::clone(&played);
        let stats = block_on(pump_downlink(
            rx,
            || 0u64,
            move |frame: TranscriptFrame| sub_seen.borrow_mut().push(frame.text),
            move |frame: SpeechFrame| {
                let seen = std::rc::Rc::clone(&play_seen);
                async move {
                    seen.borrow_mut().push((frame.sentence, frame.chunk.seq));
                    true
                }
            },
            |_bytes: Vec<u8>| async { true },
        ));

        assert_eq!(
            *subtitles.borrow(),
            vec!["你说的话".to_string(), "中间转写".to_string()]
        );
        assert_eq!(
            *played.borrow(),
            vec![(1, 0), (1, 1), (2, 0)],
            "只有 speech 非终结块进播放，且按到达顺序；句1 last 之后句2 照常播（A11）"
        );
        assert_eq!(stats.speeches, 3);
        assert_eq!(stats.sentence_ends, 2, "last=true 只冲尾本句，不入队不播放");
        assert_eq!(stats.transcriptions, 2);
        assert_eq!(stats.unknown, 0);
        assert_eq!(stats.stale, 0);
    }

    /// 未知帧 / 非法 JSON 只计数，不影响后续 speech 正常播放（不再静默丢）。
    #[test]
    fn a6_pump_downlink_counts_unknown_and_keeps_going() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(r#"{"kind":"other"}"#.to_string())
            .unwrap();
        tx.unbounded_send("not json".to_string()).unwrap();
        tx.unbounded_send(speech(0, false, 1)).unwrap();
        drop(tx);

        let plays = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let seen = std::rc::Rc::clone(&plays);
        let stats = block_on(pump_downlink(
            rx,
            || 0u64,
            |_frame: TranscriptFrame| {},
            move |_frame: SpeechFrame| {
                let seen = std::rc::Rc::clone(&seen);
                async move {
                    seen.set(seen.get() + 1);
                    true
                }
            },
            |_bytes: Vec<u8>| async { true },
        ));
        assert_eq!(stats.unknown, 2, "未知帧必须被计数，不许静默吞");
        assert_eq!(stats.speeches, 1);
        assert_eq!(plays.get(), 1);
    }

    /// A13：块级解码失败 → 同句余块只缓存不逐块播（`deferred`）→ 句尾整句串接重试一次；
    /// 重试成功 `retried == 1` 且 `skipped == 0`；下一句照常逐块播放。
    #[test]
    fn a13_block_decode_failure_retries_once_with_whole_sentence() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(speech(0, false, 1)).unwrap();
        tx.unbounded_send(speech(1, false, 1)).unwrap();
        tx.unbounded_send(speech(2, true, 1)).unwrap();
        tx.unbounded_send(speech(0, false, 2)).unwrap();
        drop(tx);

        let attempted: std::rc::Rc<std::cell::RefCell<Vec<u32>>> = Default::default();
        let attempt_seen = std::rc::Rc::clone(&attempted);
        let retried_bytes: std::rc::Rc<std::cell::RefCell<Vec<Vec<u8>>>> = Default::default();
        let retry_seen = std::rc::Rc::clone(&retried_bytes);
        let stats = block_on(pump_downlink(
            rx,
            || 0u64,
            |_frame: TranscriptFrame| {},
            move |frame: SpeechFrame| {
                let seen = std::rc::Rc::clone(&attempt_seen);
                async move {
                    seen.borrow_mut().push(frame.chunk.seq);
                    // 句1 首块失败（模拟 decodeAudioData 失败）
                    frame.sentence != 1
                }
            },
            move |bytes: Vec<u8>| {
                let seen = std::rc::Rc::clone(&retry_seen);
                async move {
                    seen.borrow_mut().push(bytes);
                    true
                }
            },
        ));

        assert_eq!(
            *attempted.borrow(),
            vec![0, 0],
            "句1 首块失败后句内余块只缓存不逐块播（deferred 1 个）；句2 照常逐块播"
        );
        assert_eq!(
            *retried_bytes.borrow(),
            vec![vec![0, 0, 0, 1, 1, 1]],
            "句尾整句串接 = 句1 全部块（块0 字节 + 块1 字节）串成一个整句载荷"
        );
        assert_eq!(stats.retried, 1);
        assert_eq!(stats.skipped, 0);
        assert_eq!(stats.deferred, 1);
    }

    /// A13：整句串接重试仍失败 → `skipped == 1`（调用方落 notice + 跳过该句），
    /// 且不影响下一句继续播（不 panic / 不卡死）。
    #[test]
    fn a13_sentence_retry_failure_skips_sentence_and_keeps_playing() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(speech(0, false, 1)).unwrap();
        tx.unbounded_send(speech(1, true, 1)).unwrap();
        tx.unbounded_send(speech(0, false, 2)).unwrap();
        drop(tx);

        let plays = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let play_seen = std::rc::Rc::clone(&plays);
        let stats = block_on(pump_downlink(
            rx,
            || 0u64,
            |_frame: TranscriptFrame| {},
            move |frame: SpeechFrame| {
                let seen = std::rc::Rc::clone(&play_seen);
                async move {
                    if frame.sentence == 1 {
                        return false;
                    }
                    seen.set(seen.get() + 1);
                    true
                }
            },
            |_bytes: Vec<u8>| async { false },
        ));
        assert_eq!(stats.retried, 1);
        assert_eq!(stats.skipped, 1);
        assert_eq!(plays.get(), 1, "跳过句1 后句2 仍要播放（不卡死）");
    }

    /// A16：打断后（播放代数变化）旧句在途帧不得串入新通话 ——
    /// 同句余帧拒收（`stale`），直到该句 `last` 或用户新一句 transcript 到来；
    /// 下一句（代数一致的新句）照常播。
    #[test]
    fn a16_stale_sentence_frames_after_barge_in_are_dropped() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        // 句1 首块到达时代数 0；随后打断让代数变 1
        tx.unbounded_send(speech(0, false, 1)).unwrap();
        tx.unbounded_send(speech(1, false, 1)).unwrap();
        tx.unbounded_send(speech(2, true, 1)).unwrap();
        // 新一句：用户在打断后说的话 → transcript，再是新的 speech 句 2
        tx.unbounded_send(transcript(2, 2, false, "新一句"))
            .unwrap();
        tx.unbounded_send(speech(0, false, 2)).unwrap();
        drop(tx);

        let generation = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let gen_for_boundary = std::rc::Rc::clone(&generation);
        let played: std::rc::Rc<std::cell::RefCell<Vec<(u32, u32)>>> = Default::default();
        let play_seen = std::rc::Rc::clone(&played);
        let generation_for_play = std::rc::Rc::clone(&generation);
        let stats = block_on(pump_downlink(
            rx,
            move || gen_for_boundary.get(),
            |_frame: TranscriptFrame| {},
            move |frame: SpeechFrame| {
                let seen = std::rc::Rc::clone(&play_seen);
                let gen_after = std::rc::Rc::clone(&generation_for_play);
                async move {
                    seen.borrow_mut().push((frame.sentence, frame.chunk.seq));
                    // 模拟：播完句1 首块后用户抢话（barge-in → clear → 代数自增）
                    if frame.sentence == 1 && frame.chunk.seq == 0 {
                        gen_after.set(gen_after.get() + 1);
                    }
                    true
                }
            },
            |_bytes: Vec<u8>| async { true },
        ));

        assert_eq!(
            *played.borrow(),
            vec![(1, 0), (2, 0)],
            "打断后句1 余帧被拒收；transcript 之后的新句 2 照常播"
        );
        assert_eq!(stats.stale, 2, "句1 的 seq1 + last 帧都算迟到帧");
    }

    // ── C6-4 / R8：拨号与挂断 ──

    fn start_ok() -> CallStartOk {
        CallStartOk {
            call_id: "call-1".to_string(),
            project_id: "prj-9".to_string(),
            task_id: "task-8".to_string(),
        }
    }

    #[test]
    fn c6_4_conflict_prompts_and_never_retries() {
        let mut dialer = Dialer::new();
        assert!(dialer.begin_dial());
        assert!(!dialer.complete_dial(Err(CallError::Conflict)));

        // 恰好一次，没有重试
        assert_eq!(dialer.start_calls(), 1);
        // 冲突后状态回到 Idle：此刻**没有任何自动再次拨号**，start_calls 仍是 1
        // 通话没建立，不该发挂断
        assert!(!dialer.begin_hang_up());
        assert_eq!(dialer.end_calls(), 0);
        // 提示必须写清「怎么才能拨通」
        let notice = dialer.notice().expect("冲突必须有提示");
        assert!(
            notice.contains("正在专注") || notice.contains("先退出"),
            "{notice}"
        );
        assert_eq!(dialer.call_binding(), None);
        assert!(!dialer.is_connected());
    }

    #[test]
    fn c6_4_dial_while_dialing_does_not_double_call() {
        let mut dialer = Dialer::new();
        assert!(dialer.begin_dial());
        // 上一次还在飞时重复点击：不许再发一次
        assert!(!dialer.begin_dial());
        assert_eq!(dialer.start_calls(), 1);
        dialer.complete_dial(Err(CallError::Conflict));
        // 冲突后回到 Idle，可以再次拨号（这是用户主动动作，不是自动重试）
        assert!(dialer.begin_dial());
        assert_eq!(dialer.start_calls(), 2);
    }

    #[test]
    fn c6_4_success_backfills_project_and_task() {
        let mut dialer = Dialer::new();
        assert!(dialer.begin_dial());
        assert!(dialer.complete_dial(Ok(start_ok())));
        assert_eq!(dialer.call_binding(), Some(("prj-9", "task-8")));

        // 回填值直接喂给握手 URL（C6-3 的端到端衔接）
        let (project_id, task_id) = dialer.call_binding().expect("已接通");
        let params = CallWsParams::new("agent-1").with_call(project_id, task_id);
        let url = build_call_ws_url("http://h:1", &params).expect("同源可用");
        assert!(url.contains("project_id=prj-9"));
        assert!(url.contains("task_id=task-8"));

        assert!(dialer.begin_hang_up());
        dialer.complete_hang_up(Ok(()));
        assert_eq!(dialer.end_calls(), 1);
        assert!(!dialer.is_connected());
    }

    #[test]
    fn c6_4_hang_up_without_call_is_a_no_op() {
        let mut dialer = Dialer::new();
        assert!(dialer.begin_dial());
        assert!(!dialer.complete_dial(Err(CallError::Failed("boom".into()))));
        assert!(!dialer.begin_hang_up());
        assert_eq!(dialer.end_calls(), 0, "未接通不发挂断请求");
    }

    #[test]
    fn c6_4_conflict_is_classified_from_409() {
        assert_eq!(classify_call_error(409, "whatever"), CallError::Conflict);
        match classify_call_error(500, "boom") {
            CallError::Failed(message) => assert!(message.contains("500")),
            other => panic!("500 不该被判成冲突：{other:?}"),
        }
    }

    // ── P0-5：拨号中离场（Dialing 残留 reflex） ──

    /// 断的是：Dialing 期间离场（abandon → Pending）后 `call_start` 成功回来 →
    /// `land_ok` 必须返回 true（落地侧据此补发 `/call/end`），且每轮只补一次。
    #[test]
    fn p0_5_abandoned_dial_reports_call_end_after_start_succeeds() {
        let mut flight = DialFlight::new();
        flight.begin();
        assert_eq!(
            flight.abandon(),
            DialAbandon::Pending,
            "Dialing 期离场必须能打上放弃标记"
        );
        assert!(
            flight.land_ok(),
            "离场后 call_start 成功落地 ⇒ 必须补发 /call/end（否则残留 reflex）"
        );
        assert!(!flight.land_ok(), "同一轮只补发一次 /call/end");
    }

    /// 断的是：`call_start` 失败时**不误发** `/call/end`；未离场的正常拨号
    /// 成功也不该被当成「要补挂断」；落地未消费时离场 → Now。
    #[test]
    fn p0_5_failed_or_normal_dial_never_triggers_call_end() {
        let mut flight = DialFlight::new();
        flight.begin();
        assert_eq!(flight.abandon(), DialAbandon::Pending);
        flight.land_err();
        assert!(
            !flight.land_ok(),
            "拨号失败：通话没建立，不得补发 /call/end"
        );
        assert_eq!(flight.abandon(), DialAbandon::None, "失败后离场无事可做");

        // 未离场：成功落地也不补发（由 complete_dial → Connected 接管）
        flight.begin();
        assert!(!flight.land_ok(), "未离场的正常拨号成功不得被当成要补挂断");
        assert!(flight.claim_ok(), "未离场：链路可正常消费成功结果");
        assert_eq!(flight.abandon(), DialAbandon::None, "消费后离场无事可做");

        // 成功落地但链路还没消费时离场 → 离场方立即补发；链路此后不得进入 Connected
        flight.begin();
        assert!(!flight.land_ok());
        assert_eq!(
            flight.abandon(),
            DialAbandon::Now,
            "结果已成功落地但未消费：离场方现在就补发 /call/end"
        );
        assert!(!flight.claim_ok(), "已被放弃：链路不得进入 Connected");
        assert_eq!(flight.abandon(), DialAbandon::None, "只补一次");

        // Idle 期 abandon 是 no-op
        assert_eq!(flight.abandon(), DialAbandon::None);
    }

    // ══════════════ 五期 C8：通话面板三个纯逻辑件 ══════════════

    #[test]
    fn c8_duration_formats_minutes_and_seconds() {
        // 口径：只在 Connected 后喂秒数，所以 0 就是刚接通那一刻
        assert_eq!(format_call_duration(0), "00:00");
        assert_eq!(format_call_duration(1), "00:01");
        assert_eq!(format_call_duration(59), "00:59");
        // 分秒进位：不是 00:60
        assert_eq!(format_call_duration(60), "01:00");
        assert_eq!(format_call_duration(90), "01:30");
        assert_eq!(format_call_duration(3599), "59:59");
        // 跨小时升位，且分钟必须补零（1:02:05 而不是 1:2:5）
        assert_eq!(format_call_duration(3600), "1:00:00");
        assert_eq!(format_call_duration(3725), "1:02:05");
        // 长通话不截断（没有把 2 小时压成 59:59 这类上限）
        assert_eq!(format_call_duration(7384), "2:03:04");
    }

    #[test]
    fn c8_elapsed_only_advances_while_connected() {
        let connected = DialState::Connected {
            project_id: "p".into(),
            task_id: "t".into(),
        };
        // 拨号中恒为 0：UI 不可能在没接通时跳秒
        assert_eq!(advance_elapsed(&DialState::Idle, 0), 0);
        assert_eq!(advance_elapsed(&DialState::Dialing, 7), 0, "拨号中必须归零");
        // 接通后逐秒 +1
        assert_eq!(advance_elapsed(&connected, 0), 1);
        assert_eq!(advance_elapsed(&connected, 59), 60);
        // 挂断回到 Idle 归零（不冻结上一通的读数）
        assert_eq!(advance_elapsed(&DialState::Idle, 1234), 0);
        // 饱和不 panic
        assert_eq!(advance_elapsed(&connected, u64::MAX), u64::MAX);
    }

    /// 断什么：默认值回归成「全开」时，进通话的第一次帧就会带摄像头画面。
    #[test]
    fn c8_controls_default_to_on() {
        let controls = CallControls::new();
        assert!(controls.mic_on(), "麦克风默认开——进通话要先能说");
        assert!(controls.speaker_on(), "声音默认开——进通话要先能听");
        // v2：默认纯语音，视觉两路必须关（摄像头不得在用户未点开前采集）
        assert!(!controls.camera_on(), "摄像头默认关——默认是纯语音");
        assert!(!controls.screen_on(), "共享屏幕默认关——需用户手势主动发起");
    }

    /// 断什么：可视化开关的往返翻转与「互不影响」边界。
    #[test]
    fn c8_controls_toggle_round_trip() {
        let mut controls = CallControls::new();
        assert!(!controls.toggle_mic(), "第一次切换后应为关");
        assert!(!controls.mic_on());
        assert!(controls.speaker_on(), "切麦克风不影响声音开关");
        assert!(controls.toggle_mic(), "再切一次应回到开");
        assert!(controls.mic_on());

        assert!(!controls.toggle_speaker());
        assert!(!controls.speaker_on());
        assert!(controls.mic_on(), "切声音不影响麦克风开关");
        assert!(controls.toggle_speaker());

        // 视觉：从默认关出发，第一次切换应为开，再切回关
        assert!(controls.toggle_camera(), "摄像头第一次切换后应为开");
        assert!(controls.camera_on());
        assert!(controls.speaker_on(), "切摄像头不影响声音开关");
        assert!(!controls.toggle_camera(), "再切一次应回到关");
        assert!(!controls.camera_on());

        assert!(controls.toggle_screen(), "共享屏幕第一次切换后应为开");
        assert!(controls.screen_on());
        assert!(controls.mic_on(), "切共享屏幕不影响麦克风开关");
        assert!(!controls.toggle_screen(), "再切一次应回到关");
        assert!(!controls.screen_on());
    }

    /// 断什么：reset 只复位麦克风/声音、把视觉开关留在上一通的状态。
    #[test]
    fn c8_controls_reset_clears_previous_mute() {
        let mut controls = CallControls::new();
        controls.toggle_mic();
        controls.toggle_speaker();
        controls.toggle_camera();
        assert!(!controls.mic_on() && !controls.speaker_on());
        assert!(controls.camera_on());
        controls.reset();
        // 「开新通话却听不见」比「忘记关麦」更难查，所以复位必须真的全开
        assert!(controls.mic_on(), "新通话必须回到默认开");
        assert!(controls.speaker_on(), "新通话必须回到默认开");
        // 视觉两路必须回默认关：上一通的摄像头不能悄悄被带进新通话
        assert!(!controls.camera_on(), "新通话摄像头必须回到默认关");
        assert!(!controls.screen_on(), "新通话共享屏幕必须回到默认关");
    }

    /// 断什么：两路视觉能同时为开（互斥失效）——视觉预算会被两路帧占满。
    #[test]
    fn c8_controls_camera_and_screen_are_mutually_exclusive() {
        let mut controls = CallControls::new();
        assert!(controls.toggle_camera(), "先开摄像头");
        assert!(controls.camera_on() && !controls.screen_on());
        assert!(controls.toggle_screen(), "再开共享屏幕");
        assert!(controls.screen_on(), "共享屏幕现在是开");
        assert!(!controls.camera_on(), "开共享屏幕必须自动关摄像头");
        assert!(controls.toggle_camera(), "再开摄像头");
        assert!(controls.camera_on());
        assert!(!controls.screen_on(), "开摄像头必须自动关共享屏幕");

        // 关掉一路不会把另一路带开
        assert!(!controls.toggle_camera(), "关摄像头");
        assert!(!controls.camera_on() && !controls.screen_on());
    }

    /// 断什么：浏览器侧掐掉轨道后，UI 用 reset() 回关态会把麦克风/声音
    /// 一起复位（用户突然听不见）；或单路 setter 漏掉互斥/串改别的开关。
    #[test]
    fn c8_controls_single_switch_setters_do_not_touch_the_others() {
        let mut controls = CallControls::new();
        controls.set_camera_on(true);
        assert!(controls.camera_on());
        assert!(
            controls.mic_on() && controls.speaker_on(),
            "设摄像头不能碰麦克风/声音"
        );
        assert!(!controls.screen_on());

        // onended 回关态走的就是这条
        controls.set_camera_on(false);
        assert!(!controls.camera_on());
        assert!(
            controls.mic_on() && controls.speaker_on(),
            "回关态不能把说与听一起复位"
        );

        // 置 true 仍守两路互斥
        controls.set_screen_on(true);
        assert!(controls.screen_on() && !controls.camera_on());
        controls.set_camera_on(true);
        assert!(
            controls.camera_on() && !controls.screen_on(),
            "单路置开也必须守互斥"
        );
        controls.set_screen_on(false);
        assert!(
            !controls.screen_on() && controls.camera_on(),
            "关一路不带关另一路"
        );
    }

    #[test]
    fn c8_badge_starts_hidden() {
        let badge = CallBadge::new();
        assert!(!badge.is_shown());
        assert_eq!(badge.label(), None);
    }

    #[test]
    fn c8_badge_survives_idle_but_is_cleared_by_new_call() {
        let mut badge = CallBadge::new();
        badge.mark_hang_up("已挂断");

        // Idle 档不清：这正是「挂断后要看见徽标」的那一屏
        assert!(!badge.sync_with(&DialState::Idle), "Idle 不清徽标");
        assert_eq!(badge.label(), Some("已挂断"));

        // 一进拨号就必须清空 —— 否则出现「状态是新通话、徽标还是已挂断」的双真相
        assert!(badge.sync_with(&DialState::Dialing), "Dialing 必须清空徽标");
        assert!(!badge.is_shown());
    }

    #[test]
    fn c8_badge_is_cleared_on_connected_too() {
        let mut badge = CallBadge::new();
        badge.mark_hang_up("已挂断");
        let connected = DialState::Connected {
            project_id: "prj-1".into(),
            task_id: "task-1".into(),
        };
        assert!(
            badge.sync_with(&connected),
            "直接进 Connected（不经 Dialing 的路径）也必须清空"
        );
        assert!(!badge.is_shown());
    }

    #[test]
    fn c8_badge_sync_is_idempotent_when_already_clean() {
        let mut badge = CallBadge::new();
        // 没有徽标时 sync 必须返回 false（没有发生清空），且不 panic
        assert!(!badge.sync_with(&DialState::Dialing));
        assert!(!badge.sync_with(&DialState::Connected {
            project_id: "p".into(),
            task_id: "t".into(),
        }));
        assert!(!badge.is_shown());
    }

    /// 联动语义的**完整一轮**：挂断 → Idle 见徽标 → 重拨清徽标。
    ///
    /// 这条是 AC7「徽标迁移」的端到端判据：单独测 `mark_hang_up` 或单独测
    /// `sync_with` 都证明不了两者串起来不会留下双真相。
    #[test]
    fn c8_badge_follows_a_full_dial_hang_up_redial_cycle() {
        let mut dialer = Dialer::new();
        let mut badge = CallBadge::new();

        // 第一通：拨号 → 接通 → 挂断
        assert!(dialer.begin_dial());
        badge.sync_with(dialer.state());
        assert!(!badge.is_shown(), "拨号中不该有徽标");

        assert!(dialer.complete_dial(Ok(CallStartOk {
            call_id: "c-1".into(),
            project_id: "prj-1".into(),
            task_id: "task-1".into(),
        })));
        badge.sync_with(dialer.state());
        assert!(!badge.is_shown());

        assert!(dialer.begin_hang_up());
        dialer.complete_hang_up(Ok(()));
        badge.mark_hang_up("已挂断");
        badge.sync_with(dialer.state());
        assert!(matches!(dialer.state(), DialState::Idle));
        assert_eq!(badge.label(), Some("已挂断"));

        // 第二通：重拨，徽标必须让位
        assert!(dialer.begin_dial(), "挂断后应能重拨");
        assert!(badge.sync_with(dialer.state()), "重拨必须清掉上一通的徽标");
        assert!(!badge.is_shown());
        assert_eq!(dialer.start_calls(), 2);
    }

    // ── v2.1 §2 / §10：视觉帧走同一条 send_binary 出口（含超限丢弃计数）──

    /// 断什么：视觉帧没走 send_binary、帧头 kind 写错、或者被算进 audio_frames
    /// （诊断行「上行 音频/控制」读数被视觉帧污染）。
    #[test]
    fn v21_vision_frame_goes_out_on_send_binary_with_header() {
        use super::super::vision::{VISION_HEADER_LEN, VisionKind};
        let mut router = UplinkRouter::new(RecordingSocket::default());
        let outcome = router.push_vision_frame(VisionKind::Camera, &[0xAB, 0xCD, 0xEF]);
        assert_eq!(
            outcome,
            VisionUplinkOutcome::Sent {
                bytes: VISION_HEADER_LEN + 3
            }
        );
        let outcome = router.push_vision_frame(VisionKind::Screen, &[0x11]);
        assert_eq!(
            outcome,
            VisionUplinkOutcome::Sent {
                bytes: VISION_HEADER_LEN + 1
            }
        );
        assert_eq!(
            router.socket().frames,
            vec![FrameKind::Binary(8), FrameKind::Binary(6)],
            "视觉帧必须走 send_binary 出口（不是文本帧）"
        );
        assert_eq!(router.vision_frames(), 2);
        assert_eq!(router.vision_bytes(), 8 + 6);
        assert_eq!(router.vision_dropped(), 0);
        // 红线 2 的另一半：视觉帧不许混进音频计数
        assert_eq!(router.audio_frames(), 0);
        assert_eq!(router.audio_bytes(), 0);
        assert_eq!(router.control_frames(), 0);
    }

    /// 断什么：超 MAX_VISION_IMAGE_BYTES 的帧被真发出去；或丢弃不计数（静默）。
    #[test]
    fn v21_vision_frame_over_limit_is_dropped_and_counted() {
        use super::super::vision::VisionKind;
        let max = common::mime::MAX_VISION_IMAGE_BYTES as usize;
        let mut router = UplinkRouter::new(RecordingSocket::default());
        let outcome = router.push_vision_frame(VisionKind::Camera, &vec![0u8; max + 1]);
        assert_eq!(
            outcome,
            VisionUplinkOutcome::DroppedTooLarge {
                payload_bytes: max + 1
            }
        );
        assert!(
            router.socket().frames.is_empty(),
            "超限帧不得上行（socket 一个字节都不该收到）"
        );
        assert_eq!(router.vision_frames(), 0);
        assert_eq!(router.vision_dropped(), 1);

        // 恰好上限：应放行（边界不许差一）
        let ok = router.push_vision_frame(VisionKind::Camera, &vec![0u8; max]);
        assert!(matches!(ok, VisionUplinkOutcome::Sent { .. }));
        assert_eq!(router.vision_frames(), 1);
        assert_eq!(router.vision_dropped(), 1);
    }

    /// 断什么：空 payload 被当成一帧发出去（toBlob 失败时的空 Blob 会变成噪音帧）。
    #[test]
    fn v21_vision_frame_empty_payload_is_dropped_and_counted() {
        use super::super::vision::VisionKind;
        let mut router = UplinkRouter::new(RecordingSocket::default());
        assert_eq!(
            router.push_vision_frame(VisionKind::Screen, &[]),
            VisionUplinkOutcome::DroppedEmpty
        );
        assert!(router.socket().frames.is_empty());
        assert_eq!(router.vision_dropped(), 1);
        assert_eq!(router.vision_frames(), 0);
    }
}
