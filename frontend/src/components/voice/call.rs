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
//! | [`speak_once`] | 下行块 → `PlaybackDriver::feed` → 播 | C6-2（真 `enqueued()` 计数）|
//! | [`build_call_ws_url`] | 拨号回填 → WS 握手 URL 的 query | C6-3 |
//! | [`Dialer`] | 拨号 / 挂断 + 冲突零重试 | C6-4 |
//! | [`RecorderRestartPolicy`] | `vad_end` 后是否重启采集 | C6-R1 / R12 |
//!
//! # 三条口子口径（都由裁定写死，改动要先问）
//!
//! - **只按 `provisional` 分流**（R14）：`segment` / `call` 只用于日志留痕对齐，
//!   **不做去重键**——服务端 interim 与 final 用**同一对** `(segment, call)`、
//!   **同一份**文本，拿它去重会把 final 一起丢掉，结果是整段不播。
//! - **突发串行闸**（R15）：`play_one` 内部 `player.borrow_mut()` 跨 `await`
//!   存活，第二个 speak 同时进来会直接 `already mutably borrowed` panic。
//!   [`SpeakGate`] 保证同一时刻至多一个 speak 在跑。
//! - **scheme 跟随 origin**（R16）：`http:` → `ws:`、`https:` → `wss:`。
//!   硬编码 `wss` 会让本地 `http://localhost` 直接握手失败，而失败表现是
//!   无状态码 `onerror`，会被误归因成「登录过期」。

// 本模块有一类 API 是**测试断言面**：它们只在 `#[cfg(test)]` 里被读
// （帧序列、闸门计数、段号、socket 取回）。生产代码不读它们不是因为它们没用，
// 而是因为生产侧的同等读数走在别处（UI 状态条读 `audio_frames`/`control_frames`、
// 段号读 `MicCapture::segment`）。把这些读数删掉就等于删掉 C6-1/R15 的证据形态
// （红线 5：删覆盖点属门禁红线），所以在这里精准 allow 而不是删。
#![allow(dead_code)]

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
}

impl<S: CallSocket> UplinkRouter<S> {
    pub fn new(socket: S) -> Self {
        Self {
            socket,
            audio_frames: 0,
            audio_bytes: 0,
            control_frames: 0,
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

/// 这一帧该不该念（R6-1 / R14：**只按 `provisional` 分流**）
///
/// interim 直接丢弃：服务端同一段会先发 interim 再发 final，两者 `(segment, call)`
/// 与文本都相同，interim 触发就是同一句话念两遍。空文本也不念。
pub fn should_speak(frame: &TranscriptFrame) -> bool {
    !frame.provisional && !frame.text.trim().is_empty()
}

// ───────────────────── R15：speak 串行闸（单飞） ─────────────────────

/// speak 串行闸：**同一时刻至多一个 speak 在执行**
///
/// 为什么是硬要求（R15）：`play_one` 里 `player.borrow_mut()` 是 `RefMut`，它
/// **跨越 `play_next().await` 存活**。wasm 单线程下第二个 speak 同时进来走到
/// `borrow_mut()` 就是 `already mutably borrowed` panic —— 不是交错播放，
/// 是整个任务直接死。
///
/// # 为什么只有两个入口（验收驳回的返工点）
///
/// 上一版把「接下来该念什么」拆散到 `submit` / `next_ready` / `finish` 三个
/// **返回值**里，接线处丢掉了 `submit` 的返回值 —— 首个 final 的文本只存在于
/// 那个返回值里（`active` 已被置 true，`next_ready` 从此恒 `None`，`finish`
/// 只在 `speak_text` 里调而 `speak_text` 永不执行）⇒ 闸门永久卡在 `active`，
/// 生产路径上一句话都念不出来，而 `starts` 还会 ++ 让人误以为念过。
///
/// 所以现在收成两个**必须被用掉**的入口：
/// - [`Self::on_final`]：一个 final 到达 ⇒ 空闲则返回「现在就念这句」；
/// - [`Self::on_finished`]：一段念完 ⇒ 返回「接着该念的下一段」（没有则 `None`，
///   同时闸门回到空闲）。
///
/// 唯一的调用方是 [`pump_transcripts`]（host 单测覆盖同一条路径），
/// 它把两个返回值都用进 `carry`，不需要调用方自觉。
///
/// # 排队策略：**按序全念（FIFO），一段不丢**
///
/// 上一版申报的是「只保留最新一段」。返工实测证明那条策略在真实编排里
/// **根本不可达**：`pump_transcripts` 只在空闲时才 drain channel，念的期间
/// 到达的 final 会留在 channel 里，念完再逐条取 —— 于是「覆盖旧 pending」
/// 那条分支永不执行。**申报一条不执行的策略，就是把不可达代码当承诺**
/// （正是这次驳回的同类问题），所以策略改成 FIFO：
///
/// - 服务端 `for segment in outcome.segments { consume_segment(..).await }` 是
///   **串行**的，final 天然按序到达；
/// - 丢整段话比晚一点念更糟；积压会在念完一段后立刻消费，不会越拖越远。
///
/// 队列无容量上限是**刻意的**：设上限就得再引入一套丢弃规则，那正是本轮
/// 要消灭的「规则没人验」形态。真机上若发现积压异常，先看 `starts` 与
/// `spoken` 的比值（编排层日志已打），而不是先加丢弃。
#[derive(Debug, Default)]
pub struct SpeakGate {
    active: bool,
    /// 等待开念的文本，**按到达顺序排列，不丢弃**
    pending: std::collections::VecDeque<String>,
    starts: u32,
}

impl SpeakGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// 一个 final 到达。
    ///
    /// - 闸门空闲 ⇒ `Some(text)`：调用方**必须**立刻念它（这是该文本的唯一载体）；
    /// - 有 speak 在跑 ⇒ `None`：已按序入队，念完由 [`Self::on_finished`] 放出。
    pub fn on_final(&mut self, text: String) -> Option<String> {
        if self.active {
            self.pending.push_back(text);
            None
        } else {
            self.active = true;
            self.starts += 1;
            Some(text)
        }
    }

    /// 一段念完（**成功与失败都必须调**，否则闸门永远关着）。
    ///
    /// 返回接着该念的下一段（按到达顺序），同时把 `active` 重新置真；
    /// 队列空则闸门回到空闲并返回 `None`。
    pub fn on_finished(&mut self) -> Option<String> {
        self.active = false;
        let next = self.pending.pop_front();
        if next.is_some() {
            self.active = true;
            self.starts += 1;
        }
        next
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 实际开念次数（用来核对「没有并发」与「闸门没卡死」）
    pub fn starts(&self) -> u32 {
        self.starts
    }

    /// 还在排队的段数（观测用；FIFO 下它只会被消费，不会被覆盖）
    pub fn queued(&self) -> usize {
        self.pending.len()
    }
}

/// 一次下行编排的统计（**编排口径**；单段 `enqueued` 由 [`speak_once`] 自己报）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PumpStats {
    /// 真正开念的段数（== `speak` 闭包被调用次数）
    pub spoken: u32,
    /// 闸门 `starts` 快照：**必须恒等于 `spoken`**，不等就说明闸门与实际播放脱节
    /// （上一版的卡死缺陷正是 `starts == 1` 而 `spoken == 0`）
    pub starts: u32,
    /// 收尾时仍排在闸门队列里的段数（正常收尾应为 0；非 0 说明 channel 先关、
    /// 还有话没来得及念 —— 这是「丢话」的唯一可观测出口）
    pub left_queued: usize,
    /// 被丢弃的帧数（非 transcript 形状 / interim / 空文本）
    pub ignored: u32,
}

/// 一帧进闸后的去路（只有三态，没有第四种可能）
enum Intake {
    /// 现在就念（闸门空闲）
    Speak(String),
    /// 已排队（有 speak 在跑，等 `on_finished` 取）
    Queued,
    /// 不念（非 transcript / interim / 空文本）
    Ignored,
}

/// 解析 + 分流 + 入闸：**「这帧该不该念」的唯一判定点**（R14：只按 `provisional`）
fn intake(raw: &str, gate: &mut SpeakGate) -> Intake {
    let Some(frame) = parse_transcript_frame(raw) else {
        return Intake::Ignored;
    };
    if !should_speak(&frame) {
        return Intake::Ignored;
    }
    match gate.on_final(frame.text) {
        Some(text) => Intake::Speak(text),
        None => Intake::Queued,
    }
}

/// 下行编排：**「收到帧 → 该念什么 → 念」的唯一实现**（C6-2 的编排层证据）
///
/// 三处关键性质，都是验收驳回直接命中过的：
/// 1. **`on_final` / `on_finished` 的返回值都被用进 `carry`** —— 不存在「返回了
///    但没人接」的静默失效（上一版的致命缺陷）；
/// 2. **念完必然调 `on_finished`**，闸门不会停在 `active` 上（卡死回归用例守着）；
/// 3. `speak` 是注入的：wasm 侧注入真拉流 + 真 `play_one`，host 侧注入计数闭包，
///    **两边跑的是同一份编排代码**（不是「测纯逻辑、跑另一套接线」）。
///
/// 与 [`speak_once`] 的分工：`speak_once` 负责「一段文本 → 若干块 → 真入队」，
/// 本函数负责「多段之间谁先谁后、要不要丢」。两者都不碰 `web_sys`。
pub async fn pump_transcripts<S, Fut>(
    mut receiver: futures_channel::mpsc::UnboundedReceiver<String>,
    mut gate: SpeakGate,
    mut speak: S,
) -> PumpStats
where
    S: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut stats = PumpStats::default();
    // `carry` 是「手里已经该念、但还没念」的那一句。两个返回值都只能进这里。
    let mut carry: Option<String> = None;
    loop {
        // ① 手里有货就念；念完把闸门的「接着念」结果接回 carry（不许丢）
        if let Some(text) = carry.take() {
            stats.spoken += 1;
            speak(text).await;
            carry = gate.on_finished();
            continue;
        }

        // ② 把**已经到达**的帧一次性收进闸：在跑期间攒下的多段 final 会在这里
        //    按到达顺序入队（FIFO：不丢弃任何一段，服务端 final 本身就是串行的）
        let mut drained = false;
        while let Ok(raw) = receiver.try_recv() {
            drained = true;
            match intake(&raw, &mut gate) {
                Intake::Speak(text) => carry = Some(text),
                Intake::Queued => {}
                Intake::Ignored => stats.ignored += 1,
            }
        }
        if drained {
            continue;
        }

        // ③ 缓冲空：阻塞等下一帧（等的时候不持有任何借用，也不持有闸门）
        let Ok(raw) = receiver.recv().await else {
            stats.starts = gate.starts();
            stats.left_queued = gate.queued();
            return stats;
        };
        match intake(&raw, &mut gate) {
            Intake::Speak(text) => carry = Some(text),
            Intake::Queued => {}
            Intake::Ignored => stats.ignored += 1,
        }
    }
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

/// 通话控制面板的两个开关（AC2：**都默认开**）。
///
/// 只管「开关的期望状态」，不管落点：麦克风落 `MediaStreamTrack::enabled`、
/// 声音落 `GainNode::gain`（都在 `runtime.rs`）。分开的理由与 P7 同源——
/// 纯逻辑在 host 上真跑单测，媒体调用只在真机路径上发生一次。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallControls {
    mic_on: bool,
    speaker_on: bool,
}

impl Default for CallControls {
    /// 默认全开：进通话要先能说能听，用户想关才关。
    fn default() -> Self {
        Self {
            mic_on: true,
            speaker_on: true,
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

    pub fn mic_on(&self) -> bool {
        self.mic_on
    }

    pub fn speaker_on(&self) -> bool {
        self.speaker_on
    }

    /// 重新开始一次通话时复位成默认（全开）：上一轮的静音不该被带进新通话
    /// ——「开新通话却听不见」是比「忘记关麦」更难查的一类缺陷。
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

    // ── R15：串行闸（不重叠）与「闸门不卡死」 ──

    /// 旧 API 的等价形态：空闲 ⇒ 立刻念，在跑 ⇒ 排队，念完接着念最新一段。
    #[test]
    fn c6_r15_speak_gate_never_runs_two_at_once() {
        let mut gate = SpeakGate::new();
        assert_eq!(
            gate.on_final("第一段".to_string()),
            Some("第一段".to_string())
        );
        assert_eq!(gate.starts(), 1, "同一时刻只有一个 speak 真正开跑");

        // 在跑期间任何新 final 都进不来（返回 None == 已排队）
        assert_eq!(gate.on_final("第二段".to_string()), None);
        assert_eq!(gate.on_final("第三段".to_string()), None);
        assert_eq!(gate.starts(), 1);
        assert_eq!(gate.queued(), 2, "在跑期间的 final 按序入队（FIFO 不丢）");

        // 念完按**到达顺序**放行（FIFO：先第二段，再第三段）
        assert_eq!(gate.on_finished(), Some("第二段".to_string()));
        assert_eq!(gate.starts(), 2);
        assert_eq!(gate.on_finished(), Some("第三段".to_string()));
        assert_eq!(gate.starts(), 3);
        assert_eq!(gate.on_finished(), None);
        assert!(!gate.is_active(), "没有排队项时闸门必须回到空闲");
    }

    /// 闸门卡死回归（验收驳回直接命中过的缺陷形态）：
    /// 连续 3 轮 on_final / on_finished 交替，`starts` 必须等于实际开念次数。
    ///
    /// 上一版把 `submit` 的返回值丢掉后，`starts` 会 1、2、3 地涨而实际念 0 次，
    /// 这条用例就是那个数字的判别器：**它只认「返回值被接住」的写法**。
    #[test]
    fn c6_r15_gate_never_latches_shut() {
        let mut gate = SpeakGate::new();
        let mut spoken: Vec<String> = Vec::new();
        for round in 0..3 {
            let text = format!("第{round}段");
            if let Some(t) = gate.on_final(text.clone()) {
                spoken.push(t);
            }
            // 念完必须能放出下一句（不卡死）
            if let Some(t) = gate.on_finished() {
                spoken.push(t);
            }
            assert!(!gate.is_active(), "第 {round} 轮结束闸门应是空闲");
        }
        assert_eq!(spoken, vec!["第0段", "第1段", "第2段"], "每轮都要真念出去");
        assert_eq!(
            gate.starts(),
            spoken.len() as u32,
            "starts 必须等于实际开念次数，不能自己空涨"
        );
    }

    // ── C6-2 编排层：pump_transcripts（不是绕过去的纯逻辑调用） ──

    /// 造一条下行帧（服务端 `emit_transcript` 的五个键，一字不差）
    fn transcript(segment: u32, call_idx: u32, provisional: bool, text: &str) -> String {
        format!(
            r#"{{"kind":"transcript","segment":{segment},"call":{call_idx},"provisional":{provisional},"text":"{text}"}}"#
        )
    }

    /// 1 个 final ⇒ speak 恰好 1 次，且念的就是那段文本。
    #[test]
    fn c6_2_pump_speaks_each_final_once() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(transcript(1, 1, false, "你好")).unwrap();
        drop(tx);

        let spoken: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
        let seen = std::rc::Rc::clone(&spoken);
        let stats = block_on(pump_transcripts(
            rx,
            SpeakGate::new(),
            move |text: String| {
                let seen = std::rc::Rc::clone(&seen);
                async move {
                    seen.borrow_mut().push(text);
                }
            },
        ));

        assert_eq!(*spoken.borrow(), vec!["你好".to_string()]);
        assert_eq!(stats.spoken, 1);
        assert_eq!(stats.starts, 1, "闸门计数必须与实际开念次数一致");
    }

    /// interim 进不来（R6-1）：N 条 interim ⇒ speak 调用 0 次。
    #[test]
    fn c6_2_pump_never_speaks_interim() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        for seg in 1..=3 {
            tx.unbounded_send(transcript(seg, seg, true, "你好"))
                .unwrap();
        }
        drop(tx);

        let calls = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let seen = std::rc::Rc::clone(&calls);
        let stats = block_on(pump_transcripts(rx, SpeakGate::new(), move |_: String| {
            let seen = std::rc::Rc::clone(&seen);
            async move {
                seen.set(seen.get() + 1);
            }
        }));

        assert_eq!(calls.get(), 0, "interim 触发 TTS 次数必须为 0");
        assert_eq!(stats.spoken, 0);
        assert_eq!(stats.ignored, 3, "三条 interim 都要被记成 ignored");
    }

    /// 一段在念期间来了 2 个 final ⇒ **按到达顺序全念，一段不丢**（FIFO 策略）。
    ///
    /// 这条用例同时守着两件事：
    /// ① 编排层真的消费了队列（念的期间到达的帧不会烂在 channel 里）；
    /// ② 顺序是到达顺序（服务端 `consume_segment(..).await` 串行 ⇒ final 天然有序，
    ///    前端没有理由打乱它）。
    #[test]
    fn c6_2_pump_drains_queued_finals_in_order() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(transcript(1, 1, false, "第一段"))
            .unwrap();
        // 发送端放进 `Rc<RefCell<Option<_>>>`：第 1 段开念时才塞第 2/3 段
        // （模拟「念的时候又来 final」），随后 drop 掉它让 channel 关闭 ——
        // 否则编排循环的 `recv()` 永远等不到下一帧（测试自己死锁）。
        let sender = std::rc::Rc::new(std::cell::RefCell::new(Some(tx)));

        let spoken: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
        let seen = std::rc::Rc::clone(&spoken);
        let stats = block_on(pump_transcripts(
            rx,
            SpeakGate::new(),
            move |text: String| {
                let seen = std::rc::Rc::clone(&seen);
                let sender = std::rc::Rc::clone(&sender);
                async move {
                    seen.borrow_mut().push(text.clone());
                    if text == "第一段"
                        && let Some(tx) = sender.borrow_mut().take()
                    {
                        tx.unbounded_send(transcript(2, 2, false, "第二段"))
                            .unwrap();
                        tx.unbounded_send(transcript(3, 3, false, "第三段"))
                            .unwrap();
                        // tx 在此 drop ⇒ channel 关闭，编排循环能收尾
                    }
                }
            },
        ));

        assert_eq!(
            *spoken.borrow(),
            vec![
                "第一段".to_string(),
                "第二段".to_string(),
                "第三段".to_string()
            ],
            "FIFO：三段按到达顺序全念，一段不丢"
        );
        assert_eq!(stats.spoken, 3);
        assert_eq!(stats.starts, 3, "starts == spoken ⇒ 闸门没卡也没虚涨");
        assert_eq!(stats.left_queued, 0, "收尾时队列必须已排空（否则就是丢话）");
    }

    /// 非 transcript 形状 / 空文本一律不念，也不影响后续正常念。
    #[test]
    fn c6_2_pump_ignores_noise_and_keeps_going() {
        let (tx, rx) = futures_channel::mpsc::unbounded::<String>();
        tx.unbounded_send(r#"{"kind":"other"}"#.to_string())
            .unwrap();
        tx.unbounded_send("not json".to_string()).unwrap();
        tx.unbounded_send(transcript(1, 1, false, "   ")).unwrap();
        tx.unbounded_send(transcript(1, 1, false, "真的话"))
            .unwrap();
        drop(tx);

        let spoken: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
        let seen = std::rc::Rc::clone(&spoken);
        let stats = block_on(pump_transcripts(
            rx,
            SpeakGate::new(),
            move |text: String| {
                let seen = std::rc::Rc::clone(&seen);
                async move {
                    seen.borrow_mut().push(text);
                }
            },
        ));

        assert_eq!(*spoken.borrow(), vec!["真的话".to_string()]);
        assert_eq!(stats.ignored, 3, "两条噪声 + 一条空文本");
        assert_eq!(stats.spoken, 1);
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

    #[test]
    fn c8_controls_default_to_on() {
        let controls = CallControls::new();
        assert!(controls.mic_on(), "麦克风默认开——进通话要先能说");
        assert!(controls.speaker_on(), "声音默认开——进通话要先能听");
    }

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
    }

    #[test]
    fn c8_controls_reset_clears_previous_mute() {
        let mut controls = CallControls::new();
        controls.toggle_mic();
        controls.toggle_speaker();
        assert!(!controls.mic_on() && !controls.speaker_on());
        controls.reset();
        // 「开新通话却听不见」比「忘记关麦」更难查，所以复位必须真的全开
        assert!(controls.mic_on(), "新通话必须回到默认开");
        assert!(controls.speaker_on(), "新通话必须回到默认开");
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
}
