//! 语音五官 HTTP 入口层（耳朵 ASR / 嘴巴 TTS / 控制帧 / 通话）
//!
//! # 这一层存在的唯一理由
//!
//! 整条语音链路此前只缺一格：前端 HTTP 契约已写完、DAO / adapter / provider 三层
//! 已就位，中间没有 handler 把它们暴露出去。本模块就是那一格。
//!
//! # 六条路由
//!
//! | 方法 | 路径 | 干什么 |
//! |---|---|---|
//! | `POST` | `/api/v1/voice/asr` | 一段音频字节 → 一段文本（耳朵） |
//! | `GET`  | `/api/v1/voice/tts/stream?text=` | 一段文本 → SSE 音频块流（嘴巴） |
//! | `POST` | `/api/v1/voice/control` | 一条控制帧（`barge_in` / `vad_start` / `vad_end`） |
//! | `POST` | `/api/v1/voice/call/start` | 拨号：在 Reflex 项目下开一个通话任务并绑进反射会话 |
//! | `POST` | `/api/v1/voice/call/end`   | 挂断：退出反射模式（**不改任务状态**） |
//! | `GET`  | `/api/v1/voice/call/ws`    | 通话 WS 会话：音频二进制帧上行 + 控制帧 + 转写下行（C5） |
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
pub mod tts_stream;

use crate::pkg::RequestContext;
use crate::pkg::provider::audio::resolve_timeout;
use crate::pkg::provider::audio_transport::ReqwestAudioTransport;
use crate::service::dao::audio::TtsDao;
use crate::service::dao::audio::TtsDaoImpl;
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use common::enums::ModelCapability;
use common::error::{Error, ErrorCode, Result};
use std::future::Future;
use std::sync::{Arc, OnceLock};

/// 进程级单实例槽位（生产用；测试用自己 leak 的 slot，互不污染）
static BRIDGE: OnceLock<Arc<ReflexAudioBridge>> = OnceLock::new();

/// 参数化的单例装配（**生产传 `&BRIDGE`，测试传自己 leak 的 slot**）
///
/// # 为什么槽位要作参数，而不是写死 `static`
///
/// 写死 static 的版本在这两处物理上跑不起来：
///
/// 1. 建桥要先查一次 DAL（`get_default_provider_by_capability` 是 `async`），而
///    `OnceLock::get_or_init` 不能 await；
/// 2. 更重要的是**测试**：`dal::model_provider::dal()` 未 `init` 即 panic，而 `init`
///    要拉起整个 DAO 栈；就算拉起来，`BRIDGE` 是进程级 static，用例之间互相污染
///    （执行顺序不定）。`Arc::ptr_eq(&bridge(), &bridge())` 在这样的测试环境里
///    要么 panic、要么被迫 `#[ignore]`，两条都不可接受。
///
/// 做成参数后，单例性判据（B1-4 ③）可以在**零 DB、零下游**的条件下机器断言。
///
/// # 三条性质
///
/// 1. **失败不缓存**：`build` 返 `Err` 时 slot 仍为空，下次请求重试（provider 修好
///    就恢复，而不是永久 500）；
/// 2. **并发安全**：`get_or_init` 兜竞态，输的那份被丢弃；
/// 3. **必开语音会话**：`set_enabled(true)` 在 `fresh` 构造后**立刻**打。顺序不能反——
///    `handle_control_frame` 首行 `if !is_enabled()` 直接返回 `Ignored` 且**不计数**，
///    反了就是「生产控制面等于没接」且 B1-4 ① 恒 0。
async fn bridge_in<F, Fut>(
    slot: &OnceLock<Arc<ReflexAudioBridge>>,
    build: F,
) -> Result<Arc<ReflexAudioBridge>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Arc<dyn TtsDao>>>,
{
    if let Some(existing) = slot.get() {
        return Ok(existing.clone());
    }
    let gateway = build().await?;
    let fresh = Arc::new(ReflexAudioBridge::new(gateway));
    fresh.set_enabled(true);
    Ok(slot.get_or_init(|| fresh).clone())
}

/// 生产取桥：惰性装配 + 进程级单例
pub async fn bridge(ctx: &RequestContext) -> Result<Arc<ReflexAudioBridge>> {
    bridge_in(&BRIDGE, || async { build_tts_dao(ctx).await }).await
}

/// 按 `capability=Tts` 选路 → 造 `TtsDaoImpl`
///
/// # 为什么是 `get_default_provider_by_capability` 而不是 `find_enabled_...`
///
/// 两者在仓内是**成对的两个语义**：前者回答「启用位有没有人占」（limit 1，不过滤
/// api_key），后者回答「该调哪一个」（过滤 api_key 非空）。运行时选路用后者——
/// 用前者会选中一条 `api_key` 为空的 Normal 记录并真的发出请求。
pub(crate) async fn build_tts_dao(ctx: &RequestContext) -> Result<Arc<dyn TtsDao>> {
    // TODO(B3): handler 直连 DAL 是跳过 Domain 的越位（语音域 B3 落地时必须收回
    // Domain）。B1 从零建入口层只能先这样——本单不新建 Domain，也不假装已经有。
    let provider = crate::service::dal::model_provider::dal()
        .get_default_provider_by_capability(ctx.clone(), ModelCapability::Tts)
        .await?
        .ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidRequest,
                "未配置可用的语音合成（TTS）provider：需要一个 capability=Tts、\
                 status=Normal 且 api_key 非空的记录"
                    .to_string(),
            )
        })?;
    let transport = ReqwestAudioTransport::new(resolve_timeout(&provider.po))?;
    Ok(Arc::new(TtsDaoImpl::new(provider.po, Arc::new(transport))))
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod voice_tests;
