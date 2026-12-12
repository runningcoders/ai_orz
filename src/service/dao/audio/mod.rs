//! 语音出站能力 DAO（耳朵 ASR / 嘴巴 TTS 两条独立业务线）
//!
//! # 双轴解耦里的「业务层」
//!
//! ```text
//! AsrDao / TtsDao (本模块两个能力 trait)  ← domain / reflex 只认这两个，不认识协议与 HTTP
//!     │  AsrDaoImpl / TtsDaoImpl：内部按 provider 分发
//!     ▼
//! pkg/provider（协议层）  AsrProvider / TtsProvider × DashScopeProvider
//!     ├─ codec  pkg::adapter::audio       ← 纯函数，零 IO
//!     └─ audio_transport::AudioTransport  ← 通用基建 trait（真实实现 / 测试替身）
//! ```
//!
//! # DAO 不感知协议
//!
//! 本模块只有「耳朵 / 嘴巴」两种业务能力，不含任何协议字段（`/api/v1/services/...`
//! 路径、Bearer 头、SSE 开关、base_url 归一等全在 `pkg/provider::audio`）。DAO 的
//! 职责三件事：
//! 1. **按 provider 分发**：`asr_provider()` / `tts_provider()` 拿协议实现；
//! 2. **注入 transport**：`AsrDaoImpl` / `TtsDaoImpl` 持有 `Arc<dyn AudioTransport>`，
//!    测试可注入计数替身证明「没发生」（判据 O2/O3/O4 的 `calls() == 0`）——协议实现
//!    只认 transport 参数，不自己 `new` 客户端；
//! 3. **留痕与计量**：一次成功往返记一条 `model_call`（`asr` / `tts` 桶），失败打日志
//!    ——两者的判据都在 [`record_voice_call`] 与两个 impl 里，协议层不带 ctx、不打点。
//!
//! 需要「这条配置到底能不能用」时走 [`probe_tts`] / [`probe_asr`]：它们自己建客户端、
//! 自己造音频样本、自己把「下游明确回了空转写」翻译成 [`AsrProbe::ReachableButEmpty`]。
//! **不要**把这些搬回 Domain——域层拿到的是结论，不是 HTTP 对象或报文判别字段。
//!
//! # 耳朵与嘴巴是两条独立业务线 → 两个 trait + 两个 DAO
//!
//! [`AsrDao`]（耳朵：`transcribe`）与 [`TtsDao`]（嘴巴：`synthesize`）各只声明自己的
//! 能力方法。`capability=Asr` / `Tts` 是两条**不同**的 provider 记录。拆成两个 trait
//! 让类型系统挡住「拿 TTS 配置去调 ASR」这类错配，而不是留到运行时报错误。
//! DAO 实现（[`AsrDaoImpl`] / [`TtsDaoImpl`]）不带厂商名——厂商协议差异收敛在
//! `pkg/provider` 的 provider struct 里，加新厂商不动 DAO。
//!
//! # 本模块**不做**什么（越界即停手，见任务书）
//!
//! - 不做播放 / 队列 / 打断决策（V3 前端 + V4 接线）；
//! - 不做整段 `output.audio.url` 分支（只做流式 `output.audio.data`，设计 §八.6）；
//! - 不碰 `reflex` / `decide`（ASR/TTS 绝不进决定沙箱，红线 1）；
//! - 不产出 `SensorSignal`（音频字节绝不进信号，红线 2）。

pub mod asr;
pub mod probe;
pub mod tts;

#[cfg(test)]
#[path = "audio_tests.rs"]
mod audio_tests;

pub use asr::AsrDaoImpl;
pub use probe::{AsrProbe, TtsProbe, probe_asr, probe_tts};
pub use tts::TtsDaoImpl;

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::{AsrTranscript, AudioChunk};
use crate::pkg::stats::ModelCallEvent;
use async_trait::async_trait;
use common::error::Result;

/// 耳朵调用的 `call_kind` 取值（与 `dal::model_provider::call_kind_for_capability` 同源）
pub const ASR_CALL_KIND: &str = "asr";
/// 嘴巴调用的 `call_kind` 取值（同上）
pub const TTS_CALL_KIND: &str = "tts";

/// 记一条语音调用计量：一次真实往返 = 一条事件
///
/// 只记**成功**的那一次：失败/校验拦截时 `?` 已把控制流带走，不会走到这里，
/// 因此统计里的调用次数与服务端实际计费次数一致（不产生脏计数）。
/// ctx 里没有 Stats（如单测）时 `record_event!` 自动空转，不需要调用方判断。
pub(crate) async fn record_voice_call(
    ctx: &RequestContext,
    provider: &ModelProviderPo,
    call_kind: &'static str,
    started: std::time::Instant,
) {
    let event = ModelCallEvent::new(chrono::Utc::now().timestamp_millis())
        .with_call_kind(Some(call_kind.to_string()))
        .with_agent_id(ctx.agent_id.clone())
        .with_project_id(ctx.project_id.clone())
        .with_task_id(ctx.task_id.clone())
        .with_model_provider_id(Some(provider.id.clone()))
        .with_model_name(Some(provider.model_name.clone()))
        .with_organization_id(ctx.organization_id.clone())
        .with_user_id(ctx.user_id.clone())
        .with_duration_ms(Some(started.elapsed().as_millis() as u64));
    let _ = crate::record_event!(ctx, event);
}

/// 耳朵（ASR）能力 DAO：一段音频字节 → 一段文本
///
/// `transcribe` 蕴含「校验 → 组报文 → 发送 → 解码」四步，任一步失败即返回 `Err`；
/// **校验失败时一个字节都没发出去**（判据 O2 的 `calls() == 0`）。
///
/// 收 `ctx` 的原因与 `CerebellumDao::decide` 一致：业务层要留痕（失败日志）与计量
/// （`model_call` 的 `asr` 桶）。协议层仍不带 ctx——它只做报文转换，不打点。
#[async_trait]
pub trait AsrDao: Send + Sync {
    async fn transcribe(&self, ctx: RequestContext, audio: &[u8]) -> Result<AsrTranscript>;
}

/// 嘴巴（TTS）能力 DAO：一段文本 → 音频块序列
///
/// `synthesize` 蕴含「校验 → 组报文 → 发送 → 解码」四步，任一步失败即返回 `Err`；
/// **校验失败时一个字节都没发出去**（判据 O7 的 `calls() == 0`）。
#[async_trait]
pub trait TtsDao: Send + Sync {
    /// 空文本**不调下游**，直接返回空块序列（判据 O8：不是 `Err`，也不是发一次空请求）。
    async fn synthesize(&self, ctx: RequestContext, text: &str) -> Result<Vec<AudioChunk>>;
}
