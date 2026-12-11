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
//! 职责仅两件事：
//! 1. **按 provider 分发**：`asr_provider()` / `tts_provider()` 拿协议实现；
//! 2. **注入 transport**：调用方传 `Arc<dyn AudioTransport>`，测试可注入计数替身证明
//!    「没发生」（判据 O2/O3/O4 的 `calls() == 0`）——因为协议实现只认 transport 参数，
//!    不自己 `new` 客户端。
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
pub mod tts;

#[cfg(test)]
#[path = "audio_tests.rs"]
mod audio_tests;

pub use asr::AsrDaoImpl;
// 兼容再导出：音频基建（transport / 请求响应结构）属协议层，此处转发方便上游构造替身，
// 语义归属见 pkg::provider::audio_transport。
pub use crate::pkg::provider::audio::{DEFAULT_AUDIO_TIMEOUT_MS, resolve_timeout};
pub use crate::pkg::provider::audio_transport::{
    AudioHttpBody, AudioHttpRequest, AudioHttpResponse, AudioTransport, ReqwestAudioTransport,
    is_timeout_error,
};
pub use tts::TtsDaoImpl;

use crate::pkg::adapter::audio::{AsrTranscript, AudioChunk};
use async_trait::async_trait;
use common::error::Result;

/// 耳朵（ASR）能力 DAO：一段音频字节 → 一段文本
///
/// `transcribe` 蕴含「校验 → 组报文 → 发送 → 解码」四步，任一步失败即返回 `Err`；
/// **校验失败时一个字节都没发出去**（判据 O2 的 `calls() == 0`）。
#[async_trait]
pub trait AsrDao: Send + Sync {
    async fn transcribe(&self, audio: &[u8]) -> Result<AsrTranscript>;
}

/// 嘴巴（TTS）能力 DAO：一段文本 → 音频块序列
///
/// `synthesize` 蕴含「校验 → 组报文 → 发送 → 解码」四步，任一步失败即返回 `Err`；
/// **校验失败时一个字节都没发出去**（判据 O7 的 `calls() == 0`）。
#[async_trait]
pub trait TtsDao: Send + Sync {
    /// 空文本**不调下游**，直接返回空块序列（判据 O8：不是 `Err`，也不是发一次空请求）。
    async fn synthesize(&self, text: &str) -> Result<Vec<AudioChunk>>;
}
