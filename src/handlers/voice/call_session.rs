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
//! # 挂断
//!
//! `on_closed` → `VoiceEarHandle::close()` → 耳做**尾部 flush**（尽力切一段、调一次
//! ASR）后退出常驻会话、置 `Ended`。幂等由 `closed: AtomicBool` 保证（`on_closed`
//! 双触发时第二次直接返回）。
//!
//! 此前「`on_closed` 幂等 + 尾部 flush」的语义整体搬到了耳侧
//! （`voice/ear.rs::VoiceSession::shutdown_call` + `voice/ear_tests.rs` 的用例）。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio_control::decode_control_frame_bytes;
use crate::pkg::ws::{FrameAction, FrameTx, WsServerHandler};
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use crate::service::domain::runtime::soma_business::voice::{
    FrameTxSink, VoiceEarHandle, open_voice_ear,
};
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
        }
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

    /// 二进制帧 = 音频字节（C1 通路，不做文本内联编码）
    ///
    /// `send_audio(...).await` 是**背压点**：耳通道满 ⇒ 本 await 挂起 ⇒ 反压 WS 读循环，
    /// 而不是丢帧或覆盖（音频丢一帧就少一个字）。
    async fn on_binary(&self, bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let now_ms = self.now_ms();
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

    /// 连接关闭：向耳发 `Close`（尾部 flush 由耳完成）；幂等（挂断双触发第二次直接返回）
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
        if let Err(error) = self.ear.close().await {
            log_warn!(
                &self.ctx,
                "voice_call_close_send_failed",
                agent_id = %self.agent_id,
                voice_id = %self.ear.voice_id(),
                err = %error,
                "WS 挂断：Close 未能送入耳通道（耳可能已退出）"
            );
            return;
        }
        log_info!(
            &self.ctx,
            "voice_call_ws_closed",
            agent_id = %self.agent_id,
            voice_id = %self.ear.voice_id(),
            "通话 WS 管道关闭：已向耳发送 Close（尾部 flush 由耳完成）"
        );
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
