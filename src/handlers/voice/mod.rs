//! 语音五官 HTTP 入口层（耳朵 ASR / 嘴巴 TTS / 控制帧 / 通话）
//!
//! # 这一层存在的唯一理由
//!
//! 整条语音链路此前只缺一格：前端 HTTP 契约已写完、DAO / adapter / provider 三层
//! 已就位，中间没有 handler 把它们暴露出去。本模块就是那一格。
//!
//! # 八条路由
//!
//! | 方法 | 路径 | 干什么 |
//! |---|---|---|
//! | `POST` | `/api/v1/voice/asr` | 一段音频字节 → 一段文本（耳朵） |
//! | `GET`  | `/api/v1/voice/tts/stream?text=&agent_id=` | 一段文本 → SSE 音频块流（嘴巴） |
//! | `POST` | `/api/v1/voice/listen` | **耳朵工具**：音频附件/产物 ID → 转写文本 + 回写 description |
//! | `POST` | `/api/v1/voice/speak` | **嘴巴工具**：文本 → 音频附件（含 Markdown 引用） |
//! | `POST` | `/api/v1/voice/control?agent_id=` | 一条控制帧（`barge_in` / `vad_start` / `vad_end`） |
//! | `POST` | `/api/v1/voice/call/start` | 拨号：在 Reflex 项目下开一个通话任务并绑进反射会话 |
//! | `POST` | `/api/v1/voice/call/end`   | 挂断：退出反射模式（**不改任务状态**） |
//! | `GET`  | `/api/v1/voice/call/ws?agent_id=` | 通话 WS 会话：音频二进制帧上行 + 控制帧 + 转写下行（C5） |
//!
//! # 契约由本层定稿，前端来对齐
//!
//! 前端此前的 ASR 报文是**照抄 DashScope 厂商形状的临时占位**（其源码注释自认
//! 「端点落地时以服务端契约为准」）。**服务端定中立契约，绝不去适配厂商报文形状**——
//! 厂商差异收敛在 `pkg::provider`，一旦让 handler 认识厂商字段，加第二个厂商就要改 handler。
//!
//! # 本模块不做（越界即停手）
//!
//! - **转写落 message 与 reflex 注入已在 B3 落地**（见 `asr.rs` 模块文档「转写闭环」）：
//!   本模块只负责**调** `ReflexAudioBridge::deliver_transcript` 落库；**投递**由
//!   `dal::message::try_deliver_to_reflex` 在写路径上自动完成，本模块不复制那条链路。
//!   `injected` 是**前置条件判定值**，不是投递回执（判据源：`reflex_shortcut_eligible`）。
//! - 不在本层重写五门判据、不自己 INSERT message（会造出第二处落库点）
//! - 不进 `decide` 沙箱，不产出 `SensorSignal`（音频字节绝不进信号）
//! - 不在控制帧前置剥字段、不重建白名单：**安全边界只允许一个 enforcement point**
//!   （`pkg::adapter::audio_control::decode_control_frame`）

pub mod asr;
pub mod call;
pub mod call_session;
pub mod control;
pub mod listen_audio;
pub mod speak_text;
pub mod tts_stream;

use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::service::dao::audio::TtsDao;
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use common::error::Result;
use std::sync::Arc;

/// 生产取桥：按 agent_id 绑定到 Agent 运行时载体上的语音会话状态
///
/// # 生命周期（对齐 `runtime_data_bus_design`：不新增进程级 `HashMap<agent_id, _>`）
///
/// - **配置面不缓存**：每次请求现场经 domain 感官门面 `mouth_for` 装配嘴巴 DAO，
///   Agent 器官绑定 / provider 配置变更下一次请求即生效（旧 `BRIDGES` static 的
///   槽位在 `update_agent` 后永远指向旧 `TtsDao` 的问题从结构上消失）；
/// - **会话运行态**（启停 / 在飞合成句柄 / 控制计数）挂在
///   `AgentRuntimeInfo.voice`（[`AgentRuntimeStateManager::voice_state`]）：
///   每 Agent 一份、跨请求持久，随 Agent 运行时条目回收（`remove` 时中止在飞
///   合成并由 `Drop` 兜底），不再有进程级静态登记表；
/// - 空 `agent_id`（未带 query 的直连调用）归一化到空串键，只服务无 Agent 上下文
///   的历史路径；前端正常请求都带 `agent_id`，各 Agent 打断状态互相隔离。
pub async fn bridge(ctx: &RequestContext, agent_id: &str) -> Result<Arc<ReflexAudioBridge>> {
    let key = agent_id.trim();
    let gateway = build_tts_dao(ctx, key).await?;
    let session = AgentRuntimeStateManager::global().voice_state(key);
    let fresh = Arc::new(ReflexAudioBridge::with_session(gateway, session));
    // 生产口径：装配即开启语音会话，否则控制帧首行 `is_enabled()` 为假直接 Ignored（B1-4）
    fresh.set_enabled(true);
    Ok(fresh)
}

/// 经 domain 感官统一入口取嘴巴（对称 build_dao 的 ear_for）
///
/// 选路 / 现场造 DAO 全部收敛在 `senses` domain 门面 → `SensesDal`。
/// `agent_id` 为空（无上下文的控制面调用）时回落全局默认嘴巴。
pub(crate) async fn build_tts_dao(ctx: &RequestContext, agent_id: &str) -> Result<Arc<dyn TtsDao>> {
    crate::service::domain::senses::mouth_for(ctx.clone(), agent_id).await
}

/// 器官工具选路用的 Agent ID：显式参数优先（前端等直接调用），其次调用者自身（Agent
/// 工具调用），皆空时返回空串让 `senses` 门面走 `wake_default_senses`（全局默认器官）。
pub(crate) fn organ_agent_id<'a>(explicit: Option<&'a str>, ctx_agent: Option<&'a str>) -> &'a str {
    explicit
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| ctx_agent.map(str::trim).filter(|v| !v.is_empty()))
        .unwrap_or("")
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod voice_tests;
