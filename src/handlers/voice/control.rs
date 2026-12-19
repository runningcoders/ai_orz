//! Handler: `POST /api/v1/voice/control` —— 控制帧（`barge_in` / `vad_start` / `vad_end`）
//!
//! # 契约：**严格单字段**
//!
//! ```json
//! // 请求
//! { "kind": "barge_in" | "vad_start" | "vad_end" }
//! // 响应
//! { "disposition": "ignored_not_enabled" | "ignored_idle" | "cancelled" | "counted" }
//! ```
//!
//! ⚠️ 请求体的键集**恒等于 `{kind}`**，多一个键就是 400。这不是风格问题：
//! `decode_control_frame`（`pkg::adapter::audio_control`）把键集收紧为严格相等，
//! 是 W8「类型层 0 字段挡不住线缆多塞一个键」的**唯一防线**
//! （`{"kind":"barge_in","data_base64":"SUQz..."}` 会完整流过而无人拒绝）。
//!
//! # 两条明令禁止的做法（都是架构级的错）
//!
//! 1. **禁止在 handler 里先剥掉多余字段再交给解码器**：那会把「什么算合法控制帧」
//!    的白名单从一处分裂成两处，日后加字段要改两处，两处必然漂移。
//!    **安全边界只允许一个 enforcement point**——就在 `decode_control_frame` 里。
//! 2. **禁止改 `ControlDisposition` 枚举**：它在 `runtime/` 目录里，同事正在改；
//!    而且四态里有两态是**观测层**的细分，不是状态机的第四种状态（见下）。
//!
//! # 四态为什么不是三态
//!
//! `ControlDisposition::Ignored` 覆盖两种**生产诊断上完全不同**的事：
//!
//! - `ignored_not_enabled`：语音会话没开（配置 / 生命周期问题）
//! - `ignored_idle`：开着但机器没在说话（正常现象）
//!
//! 合并会把「控制面没接上」误报成「正常空闲」——那正是最需要被看见的故障。
//! 细分由本层派生（调用**前** snapshot `is_enabled()`，零竞态），bridge 一个字符不改。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::pkg::adapter::audio_control::decode_control_frame;
use crate::service::domain::runtime::reflex_audio_bridge::ControlDisposition;
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use axum::Extension;
use axum::Json;
use axum::extract::Query;
use common::error::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 控制帧响应：**只有 `disposition`**
///
/// ⚠️ 初版设计里的 `accepted` 字段已删除：它是 `disposition != ignored_*` 的派生量，
/// 冗余字段不写（两个字段必然有漂移的那一天）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlResponse {
    pub disposition: String,
}

impl ControlResponse {
    pub const IGNORED_NOT_ENABLED: &'static str = "ignored_not_enabled";
    pub const IGNORED_IDLE: &'static str = "ignored_idle";
    pub const CANCELLED: &'static str = "cancelled";
    pub const COUNTED: &'static str = "counted";
}

/// 核心逻辑：**同步薄壳**（只收一个已建好的桥，不碰 provider）
///
/// 判据 B1-4 的全部三层证据都打在这个函数上：
/// ① 单元层（独立实例 + enable + 挂住的替身造在飞句柄 ⇒ `cancels()==1`）
/// ② 持久层（同一实例第二次调用仍读到 1）
/// ③ 会话层（同一 Agent 的会话状态随载体跨重建实例共享，与本函数解耦）
///
/// # 四态派生规则（snapshot 在调用**之前**，零竞态）
///
/// | bridge 返回 | + `was_enabled` | → 响应 |
/// |---|---|---|
/// | `Cancelled` | — | `cancelled` |
/// | `Counted` | — | `counted` |
/// | `Ignored` | `false` | `ignored_not_enabled` |
/// | `Ignored` | `true` | `ignored_idle` |
pub fn handle_control_with(
    bridge: &ReflexAudioBridge,
    frame: AudioControlFrame,
) -> Result<ControlResponse> {
    // snapshot 必须在调用之前：调用本身不改 enabled，但把读取放在后面会让
    // 「读到的状态」与「当时的处置」之间隔了一次副作用，属没必要的推理负担。
    let was_enabled = bridge.is_enabled();
    let outcome = bridge.handle_control_frame(frame);
    let disposition = match outcome.disposition {
        ControlDisposition::Cancelled => ControlResponse::CANCELLED,
        ControlDisposition::Counted => ControlResponse::COUNTED,
        ControlDisposition::Ignored => {
            if was_enabled {
                ControlResponse::IGNORED_IDLE
            } else {
                ControlResponse::IGNORED_NOT_ENABLED
            }
        }
    };
    Ok(ControlResponse {
        disposition: disposition.to_string(),
    })
}

/// 解析请求体 → 帧（**唯一** 合法性判定入口在 `decode_control_frame`）
///
/// 本函数只做「`Value` → 帧」的一次转发，**没有任何自己的字段判定**：
/// 不剥字段、不补默认值、不重整键名。加任何一行判断都会形成第二个 enforcement point。
pub fn parse_frame(body: &Value) -> Result<AudioControlFrame> {
    decode_control_frame(body)
}

/// axum handler
///
/// 收 `Json<Value>` 而不是具名 struct：**具名 struct 会成为第二个白名单**。
/// serde 的 `deny_unknown_fields` 能拒多余键，但它给的是 serde 自己的错误文案与
/// 错误码，与 `decode_control_frame` 的 `unexpected_control_frame_field` 不同——
/// 于是同一个违规有两种响应，前端得认两套。收 `Value` 让所有判定都落在
/// 那一个 enforcement point 上。
/// 控制帧的桥定位参数（走 query，不碰 body 的 `{kind}` 单字段白名单）
#[derive(Debug, Default, Deserialize)]
pub struct ControlQuery {
    /// 目标 Agent（缺省回落全局默认桥）
    #[serde(default)]
    pub agent_id: Option<String>,
}

pub async fn control_handler(
    Extension(ctx): Extension<RequestContext>,
    Query(query): Query<ControlQuery>,
    Json(body): Json<Value>,
) -> common::error::Result<Json<common::api::ApiResponse<ControlResponse>>> {
    let frame = parse_frame(&body)?;
    let agent_id = query.agent_id.as_deref().unwrap_or("").trim();
    let bridge = super::bridge(&ctx, agent_id).await?;
    let response = handle_control_with(bridge.as_ref(), frame)?;
    Ok(Json(common::api::ApiResponse::success(response)))
}
