//! Handler: `GET /api/v1/voice/call/ws` —— 语音通话 WS **管道**（T9 起）
//!
//! # 这一层现在只剩「搬运」
//!
//! T9 把语音通话接进 soma 神经中枢（方案 `voice-in-soma-plan-v1` §3.3–3.5）：
//! 切段 / 停顿判定 / ASR / interim-final 帧全部搬进了耳器官
//! （[`soma_business::voice`](crate::service::domain::runtime::soma_business::voice)，
//! `Lane::Voice` 常驻会话）。本文件从「1105 行的状态机」退化成**笨管道**：
//!
//! ```text
//! WS 二进制帧 ──▶ VoiceEarHandle::send_audio(bytes, now_ms).await
//!                   │ 专属有界 mpsc（容量 64，满则 await 挂起 = 背压，不丢帧）
//!                   ▼
//!                  耳：Segmenter → ASR → Utterance → Lane::Think → 大脑 → 提交点
//! ```
//!
//! 三条不变量没变（只是执行者换成了耳）：
//! - **音频字节只走 `on_binary`**，不做文本内联编码；
//! - **控制帧严格键集解码**（`decode_control_frame_bytes` 是唯一 enforcement point），
//!   解码失败不吞错；
//! - **控制帧一帧两消费**（R7-B）：① 先 `bridge.handle_control_frame`（既有 `vad_*`
//!   计数 / `barge_in` 取消在飞 TTS 的语义零回退）② 再经通道交给耳判切点。
//!
//! # 挂断（WS 断开收尾）
//!
//! `on_closed` 做两件事，顺序固定——**先 `ear.close()`，再 `exit_reflex`**：
//!
//! 1. `VoiceEarHandle::close()` → 耳做**尾部 flush**（尽力切一段、调一次 ASR）后
//!    退出常驻会话、置 `Ended`（语义整体在耳侧
//!    `voice/ear.rs::VoiceSession::shutdown_call`）；
//! 2. `domain().exit_reflex(ctx, &agent_id)` → 清反射会话与运行模式状态位（幂等；
//!    退出复盘由 `exit_reflex` 自己入队，本层不绕过它）。
//!
//! 两者落在不同宿主（耳在 `OrganismHost`，reflex 在 `ReflexHost`），互不依赖，所以
//! 顺序只决定「谁先开始」而不影响正确性：先把 Close 送进耳有界通道让尾段转写先启动。
//! `ear.close()` 失败**不早退**——耳已退出正是要清 reflex 的现场。
//!
//! **防误伤**：只有「本次通话仍是当前通话锚」才清 reflex（判据见 [`call_still_current`]）：
//! 该 voice_id 已被新通话顶替时，旧连接的 `on_closed` 不得动新通话的专注态。
//! 幂等由 `closed: AtomicBool` 保证（`on_closed` 双触发时第二次直接返回）。
//!
//! 「挂断」因此有两个入口（HTTP `/voice/call/end` 与 WS 断开 `on_closed`），都走同一条
//! `exit_reflex_impl`（幂等），都**不改任务状态**（挂断 ≠ 活干完）。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio_control::decode_control_frame_bytes;
use crate::pkg::adapter::vision_wire::{VisionWireDecision, classify_uplink};
use crate::pkg::ws::{FrameAction, FrameTx, WsServerHandler};
use crate::service::domain::runtime::domain;
use crate::service::domain::runtime::mode::RuntimeModeOutcome;
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use crate::service::domain::runtime::soma_business::vision_frame::VisionFrameSource;
use crate::service::domain::runtime::soma_business::voice::{
    FrameTxSink, VoiceEarHandle, open_voice_ear,
};
use crate::service::domain::runtime::soma_business::{OrganismHost, ReflexHost};
use async_trait::async_trait;
use axum::Extension;
use axum::Json;
use axum::extract::Query;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use common::api::ApiResponse;
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 注入时钟（**禁止会话自己读系统时间**：离线可测性的唯一前提）
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// 「当前在途通话的 voice_id」读取口（`None` = 无在途槽位）
///
/// 抽成闭包而不是直接调 `OrganismHost`：用例要能注入「已换新通话」的现场，
/// 不依赖真起一个有机体实例。生产默认实现读 `OrganismHost::current_voice_slot`。
pub type CurrentVoiceProbe = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// 生产取「当前在途通话 voice_id」：读 `OrganismHost` 的耳槽位（只读，无锁跨 await）
fn current_voice_of(agent_id: &str) -> Option<String> {
    OrganismHost::global()
        .current_voice_slot(agent_id)
        .map(|slot| slot.voice_id().to_string())
}

/// WS 收尾清 reflex 的防误伤判据：本次通话是否仍是当前通话锚
///
/// 两条同时成立才算「仍在生效」：
/// 1. 本次槽位**未被新通话顶替**（`VoiceEarState::install` 装新槽位时把旧槽置
///    `retired`——`voice/state.rs` 全仓唯一置位点；它同时覆盖「同一 voice_id 重连」）；
/// 2. `OrganismHost` 当前在途槽位的 `voice_id` 等于本次的。`None`（无在途槽位）按
///    「仍是当前」处理：残留 reflex 正是要清的对象；`Some(别的 id)` ⇒ 被新通话顶替。
pub fn call_still_current(
    own_voice_id: &str,
    own_retired: bool,
    current_voice_id: Option<&str>,
) -> bool {
    if own_retired {
        return false;
    }
    match current_voice_id {
        Some(current) => current == own_voice_id,
        None => true,
    }
}

/// WS 通话管道：把收到的帧原样转给耳（一次 upgrade 一份）
pub struct CallWsPipe {
    ctx: RequestContext,
    agent_id: String,
    /// 耳写端：音频 / 控制帧 / Close 都经它进专属有界通道（满则 await 挂起 = 背压）
    ear: VoiceEarHandle,
    /// 语音桥（控制帧既有语义：`vad_*` 计数 + `barge_in` 取消在飞 TTS；装配失败为 None）
    bridge: Option<Arc<ReflexAudioBridge>>,
    /// 注入时钟
    clock: Clock,
    /// 收尾一次性闸门（挂断双触发的幂等载体）
    closed: AtomicBool,
    /// 「耳已关」只留痕一次（之后每帧继续丢，不再刷日志）
    warned_closed: AtomicBool,
    /// 当前在途通话 voice_id 的读取口（防误伤判据：本次是否已被新通话顶替）
    current_voice: CurrentVoiceProbe,
}

impl CallWsPipe {
    /// 构造管道（`call_ws_handler` 与用例共用）
    pub fn new(
        ctx: RequestContext,
        agent_id: String,
        ear: VoiceEarHandle,
        bridge: Option<Arc<ReflexAudioBridge>>,
        clock: Clock,
    ) -> Self {
        Self {
            ctx,
            agent_id,
            ear,
            bridge,
            clock,
            closed: AtomicBool::new(false),
            warned_closed: AtomicBool::new(false),
            current_voice: Arc::new(current_voice_of),
        }
    }

    /// 换掉「当前在途通话」读取口（用例注入「已换新通话」的现场）
    pub fn with_current_voice_probe(mut self, probe: CurrentVoiceProbe) -> Self {
        self.current_voice = probe;
        self
    }

    /// 现在几点（唯一时钟读取点）
    fn now_ms(&self) -> i64 {
        (self.clock)()
    }
}

#[async_trait]
impl WsServerHandler for CallWsPipe {
    fn name(&self) -> &str {
        "voice-call"
    }

    async fn on_connected(&self, tx: Arc<dyn FrameTx>) {
        // 文本帧出口注入耳（interim / final 帧由耳经它下发）
        if let Err(error) = self.ear.set_sink(Arc::new(FrameTxSink::new(tx))).await {
            log_warn!(
                &self.ctx,
                "voice_call_ws_sink_inject_failed",
                agent_id = %self.agent_id,
                voice_id = %self.ear.voice_id(),
                err = %error,
                "通话 WS 已连接但文本帧出口注入耳失败（转写帧将不可见）"
            );
            return;
        }
        log_info!(
            &self.ctx,
            "voice_call_session_opened",
            agent_id = %self.agent_id,
            voice_id = %self.ear.voice_id(),
            "通话 WS 管道已建立（音频经专属通道进耳）"
        );
    }

    /// 文本帧 = 控制帧（严格键集解码，安全边界唯一 enforcement point）
    async fn on_frame(&self, text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
        let frame = match decode_control_frame_bytes(text.as_bytes()) {
            Ok(frame) => frame,
            Err(error) => {
                // 不吞错、不静默降级：未知 kind / 多余字段一律走既有 Err 路径留痕。
                // 连接照常继续（断连与否不由本方法决定）。
                log_warn!(
                    &self.ctx,
                    "voice_call_control_frame_rejected",
                    agent_id = %self.agent_id,
                    err = %error,
                    "通话控制帧被拒（严格键集：安全边界只有 decode_control_frame 一处）"
                );
                return FrameAction::Continue;
            }
        };
        let now_ms = self.now_ms();
        // ① 桥：既有 vad_* 计数 / barge_in 取消在飞 TTS 的语义（R7-B 顺序：先桥后耳）
        if let Some(bridge) = self.bridge.as_ref() {
            let _ = bridge.handle_control_frame(frame);
        }
        // ② 耳：经专属通道交给切句器（vad_start / vad_end 参与切点判定）
        if let Err(error) = self.ear.send_control(frame, now_ms).await
            && !self.warned_closed.swap(true, Ordering::SeqCst)
        {
            log_warn!(
                &self.ctx,
                "voice_call_ear_closed",
                agent_id = %self.agent_id,
                voice_id = %self.ear.voice_id(),
                err = %error,
                "耳通道已关闭：后续控制帧不再转发（本通电话已收尾或被新通话顶替）"
            );
        }
        FrameAction::Continue
    }

    /// 二进制帧：视觉帧（帧头 `[ORZV][kind][payload]`）与音频字节的**协议级分流**
    ///
    /// - 前 4B == `ORZV` 且 len ≥ 5 → 视觉帧：0x02 摄像头 / 0x03 屏幕 → 写本通话帧槽
    ///   （latest-wins，**同步、绝不 await**，不阻塞音频读循环）；未知 kind / 空 payload /
    ///   超 `MAX_VISION_IMAGE_BYTES` 内存护栏 → `vision_dropped` 计数后丢弃，不 panic。
    ///   摄取层**只做协议级校验**，不做 mime 白名单、不看张数（那是 Think 注入消费层的事）。
    /// - 其余 → 原样走音频通路（C1 通路，不做文本内联编码）：
    ///   `send_audio(...).await` 是**背压点**：耳通道满 ⇒ 本 await 挂起 ⇒ 反压 WS 读循环，
    ///   而不是丢帧或覆盖（音频丢一帧就少一个字）。
    async fn on_binary(&self, bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let now_ms = self.now_ms();
        let decision = classify_uplink(&bytes);
        let uplink: Option<(u8, Vec<u8>)> = match decision {
            VisionWireDecision::Audio => None,
            VisionWireDecision::Uplink { kind, payload } => Some((kind, payload.to_vec())),
            VisionWireDecision::EmptyPayload { .. } | VisionWireDecision::UnknownKind { .. } => {
                self.ear.slot().stats().add_vision_dropped(1);
                return Ok(());
            }
        };
        if let Some((kind, payload)) = uplink {
            let slot = self.ear.slot();
            if payload.len() as i64 > common::mime::MAX_VISION_IMAGE_BYTES {
                slot.stats().add_vision_dropped(1);
                return Ok(());
            }
            match VisionFrameSource::from_uplink_kind(kind) {
                Some(source) => {
                    slot.vision_frames().put(source, payload, now_ms);
                    slot.stats().add_vision_frames_in(1);
                }
                None => slot.stats().add_vision_dropped(1),
            }
            return Ok(());
        }
        if let Err(error) = self.ear.send_audio(bytes, now_ms).await
            && !self.warned_closed.swap(true, Ordering::SeqCst)
        {
            log_warn!(
                &self.ctx,
                "voice_call_ear_closed",
                agent_id = %self.agent_id,
                voice_id = %self.ear.voice_id(),
                err = %error,
                "耳通道已关闭：后续音频帧不再转发（本通电话已收尾或被新通话顶替）"
            );
        }
        Ok(())
    }

    /// 连接关闭：向耳发 `Close`（尾部 flush 由耳完成）→ 清 reflex；幂等（第二次直接返回）
    ///
    /// 顺序：先 `ear.close()` 再 `exit_reflex`。耳在 `OrganismHost`、reflex 在
    /// `ReflexHost`，两套宿主互不依赖，顺序只决定谁先开始 —— 先把 Close 送进耳通道
    /// 让尾段转写先启动。`ear.close()` 失败**不早退**：耳已退出正是要清 reflex 的现场。
    async fn on_closed(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            log_info!(
                &self.ctx,
                "voice_call_close_already_ended",
                agent_id = %self.agent_id,
                "通话收尾已执行过（挂断双触发），本次直接返回"
            );
            return;
        }
        let voice_id = self.ear.voice_id().to_string();
        // 挂断即清视觉帧槽：帧是「通话期状态」，不留到通话结束之后
        self.ear.slot().vision_frames().clear();
        match self.ear.close().await {
            Ok(()) => log_info!(
                &self.ctx,
                "voice_call_ws_closed",
                agent_id = %self.agent_id,
                voice_id = %voice_id,
                "通话 WS 管道关闭：已向耳发送 Close（尾部 flush 由耳完成）"
            ),
            Err(error) => log_warn!(
                &self.ctx,
                "voice_call_close_send_failed",
                agent_id = %self.agent_id,
                voice_id = %voice_id,
                err = %error,
                "WS 挂断：Close 未能送入耳通道（耳可能已退出），继续收尾 reflex"
            ),
        }
        // 收尾 reflex（幂等）：被新通话顶替时不得动新通话的专注态
        self.exit_reflex_on_close(&voice_id).await;
    }
}

impl CallWsPipe {
    /// WS 断开后的 reflex 收尾：只收**本次通话仍在生效**时的 reflex
    ///
    /// 判据（[`call_still_current`]）：槽位未被顶替（`!is_retired()`）且当前在途
    /// `voice_id` 等于本次。被顶替时打 `superseded=true` 的 info 直接返回。
    async fn exit_reflex_on_close(&self, voice_id: &str) {
        let current = (self.current_voice)(&self.agent_id);
        let retired = self.ear.slot().is_retired();
        if !call_still_current(voice_id, retired, current.as_deref()) {
            log_info!(
                &self.ctx,
                "voice_call_ws_closed_exit_reflex",
                agent_id = %self.agent_id,
                voice_id = %voice_id,
                superseded = true,
                changed = false,
                current_voice_id = ?current,
                "通话 WS 关闭：本次通话已被新通话顶替（或槽位已作废），不动当前 reflex"
            );
            return;
        }
        match domain().exit_reflex(self.ctx.clone(), &self.agent_id).await {
            Ok(outcome) => log_info!(
                &self.ctx,
                "voice_call_ws_closed_exit_reflex",
                agent_id = %self.agent_id,
                voice_id = %voice_id,
                superseded = false,
                changed = matches!(outcome, RuntimeModeOutcome::Exited),
                "通话 WS 关闭：已退出 reflex（幂等；退出复盘由 exit_reflex 自行入队）"
            ),
            Err(error) => log_warn!(
                &self.ctx,
                "voice_call_ws_closed_exit_reflex_failed",
                agent_id = %self.agent_id,
                voice_id = %voice_id,
                err = %error,
                "通话 WS 关闭：exit_reflex 失败（reflex 可能残留，需 /call/end 或 exit-reflex 兜底）"
            ),
        }
    }
}

/// WS 建会话失败（耳装配失败，`on_closed` 永远不会被调到）时清掉**绑定到本次通话**的 reflex
///
/// 只在 `ReflexHost` 当前绑定的 `task_id` 等于本次 `voice_id` 时退（幂等）；绑定是别的
/// 任务时不动——那是另一通会话。补的是「WS 根本没起来 ⇒ 没人收尾 reflex」那条同族漏。
pub(super) async fn exit_reflex_if_bound_to(ctx: &RequestContext, agent_id: &str, voice_id: &str) {
    let bound = ReflexHost::global().context(agent_id);
    let bound_to_call = bound
        .as_ref()
        .is_some_and(|binding| binding.task_id == voice_id);
    if !bound_to_call {
        return;
    }
    match domain().exit_reflex(ctx.clone(), agent_id).await {
        Ok(outcome) => log_info!(
            ctx,
            "voice_call_ws_open_failed_exit_reflex",
            agent_id = %agent_id,
            voice_id = %voice_id,
            changed = matches!(outcome, RuntimeModeOutcome::Exited),
            "通话 WS 未能建立：已退出绑定到本次通话的 reflex（幂等）"
        ),
        Err(error) => log_warn!(
            ctx,
            "voice_call_ws_open_failed_exit_reflex_failed",
            agent_id = %agent_id,
            voice_id = %voice_id,
            err = %error,
            "通话 WS 未能建立且 reflex 退出失败（reflex 可能残留）"
        ),
    }
}

/// WS 握手查询参数
///
/// # 为什么走查询串而不是首帧 JSON
///
/// WS 握手无法带 body；而通话上下文必须在**建会话时**就位（先于任何音频帧）。
/// 用首帧约定会造出「会话已建立但上下文未定」的中间态，那段时间到达的音频无处归属。
/// C4 `/call/start` 的返回值原样回填即可（`project_id` / `task_id`）。
#[derive(Debug, Clone, Deserialize)]
pub struct CallWsParams {
    /// 通话对象 Agent（必填；`ctx.agent_id` 在 HTTP / WS 路径上恒为 `None`）
    #[serde(default)]
    pub agent_id: Option<String>,
    /// C4 `/call/start` 返回的项目 ID
    #[serde(default)]
    pub project_id: Option<String>,
    /// C4 `/call/start` 返回的通话任务 ID（= `call_id`）
    #[serde(default)]
    pub task_id: Option<String>,
}

/// 构造带 `kind` 判别字段的错误（与 `asr::kind_error` 同形）
fn kind_error(kind: &str, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(ErrorCode::InvalidRequest, message).with_field(field)
}

/// 从查询串取 Agent ID（缺失 / 空串 / 纯空白一律 `missing_agent_id`）
pub fn resolve_agent_id(raw: Option<&str>) -> Result<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            kind_error(
                "missing_agent_id",
                "缺少 agent_id：通话必须指明打给哪个 Agent".to_string(),
            )
        })
}

/// 通话上下文收敛（半绑定按未指定处理，与 `asr::call_context` 同语义）
pub fn call_context(params: &CallWsParams) -> Option<(String, String)> {
    match (params.project_id.as_deref(), params.task_id.as_deref()) {
        (Some(project_id), Some(task_id))
            if !project_id.trim().is_empty() && !task_id.trim().is_empty() =>
        {
            Some((project_id.to_string(), task_id.to_string()))
        }
        _ => None,
    }
}

/// 本次通话的锚（`voice_id`）
///
/// 正常路径 = `/call/start` 回填的 `task_id`（= `call_id`，一次通话一个任务）。
/// 老客户端直连 WS、没带 `task_id` 时现场造一个 `call_...` 锚——通话照常进行，
/// 只是没有任务归属（`run.ctx.task_id` 为 `None`，提交点落库也不带 task_id）。
fn resolve_voice_id(params: &CallWsParams) -> String {
    params
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| common::new_id!("call"))
}

/// axum handler: `GET /api/v1/voice/call/ws`
///
/// 鉴权已由外层 `jwt_auth_middleware` + `request_context_middleware` 完成
/// （挂在 `protected_routes` 内，与 voice 其余五条路由同层）。
pub async fn call_ws_handler(
    ws: WebSocketUpgrade,
    Extension(ctx): Extension<RequestContext>,
    Query(params): Query<CallWsParams>,
) -> Response {
    let agent_id = match resolve_agent_id(params.agent_id.as_deref()) {
        Ok(agent_id) => agent_id,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiResponse::<()>::error(400, error.msg)),
            )
                .into_response();
        }
    };
    let context = call_context(&params);
    let voice_id = resolve_voice_id(&params);
    ws.on_upgrade(move |socket| async move {
        // 耳装配：加载 Agent → 大脑 → ASR（全在 upgrade 闭包内 await 一次，不是每帧）
        let ear = match open_voice_ear(ctx.clone(), &agent_id, &voice_id, context).await {
            Ok(ear) => ear,
            Err(error) => {
                log_warn!(
                    &ctx,
                    "voice_call_ws_ear_unavailable",
                    agent_id = %agent_id,
                    voice_id = %voice_id,
                    err = %error,
                    "通话 WS 无法装配耳器官（Agent / 大脑 / ASR 任一步失败），会话不建立"
                );
                exit_reflex_if_bound_to(&ctx, &agent_id, &voice_id).await;
                return;
            }
        };
        // 桥装配失败不阻断通话（与 `asr_handler` 同一降级口径）：控制帧的既有
        // vad_* 计数 / TTS barge-in 取消降级为「只进耳判切点」。
        let bridge = match super::bridge(&ctx, &agent_id).await {
            Ok(bridge) => Some(bridge),
            Err(error) => {
                log_warn!(
                    &ctx,
                    "voice_call_ws_bridge_unavailable",
                    agent_id = %agent_id,
                    err = %error,
                    "语音桥装配失败：本次通话控制帧只进耳（vad 计数 / TTS 打断降级）"
                );
                None
            }
        };
        let clock: Clock = Arc::new(|| chrono::Utc::now().timestamp_millis());
        let pipe = CallWsPipe::new(ctx.clone(), agent_id, ear, bridge, clock);
        crate::pkg::ws::serve_server(socket, Arc::new(pipe)).await;
    })
}

#[cfg(test)]
#[path = "call_session_tests.rs"]
mod call_session_tests;
