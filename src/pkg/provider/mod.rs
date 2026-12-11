//! 模型 Provider 协议层（基建层）
//!
//! # 双轴解耦
//!
//! ```text
//! 能力 DAO (service/dao)    ← 业务归一化 + 按 provider 分发 + 统计打点
//!     │  调能力 trait
//!     ▼
//! pkg/provider (本模块)     ← 纯协议层：provider struct × 能力 trait
//!     ChatProvider / EmbeddingProvider / DecisionProvider
//!     （Asr/Tts 在 service/dao/audio 各拆独立 AsrDao/TtsDao，codec 为本模块 adapter）
//!     trait 默认方法 = OpenAI 兼容兜底；新 provider 空 impl 即继承，异协议只 override 差异方法
//! ```
//!
//! # 红线
//!
//! - 本模块**不依赖** `service/dao|dal|domain`（分层单向）：只依赖 `models`/`pkg`/`common`。
//! - 统计打点不在本层（留在 DAO/DAL）——打点是业务语义，不是协议。
//! - `api_flavor` / `protocol` 是 provider struct 内部的**协议变体选择**，能力 DAO 不感知。
//!
//! # 为什么 trait 按能力拆
//!
//! 不同 provider 的能力集合不同（Jev 只有决策、FastEmbed 只有向量）。一个 trait 塞五个
//! 方法会逼 Jev 被迫「拥有」chat/embed 并返回 Unsupported —— 错误的能力集表达留在运行时。
//! 拆成五个 trait 后，**provider struct 实现哪几个 trait，就具备哪几种能力**（类型系统表达）。

pub mod openai;
pub mod responses;
pub mod systemone;

use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::api::cerebellum::{CerebellumQuestion, ThinkFastResult};
use common::enums::{ChatApiFlavor, ProviderType};
use common::error::Result;
use serde_json::Value;
use std::collections::BTreeMap;

/// 小脑快判断默认超时（毫秒）
///
/// 从 `service::dao::cerebellum` 下沉至此：systemone 协议实现要用它，而 pkg 不能反向依赖
/// service。DAO/DAL 侧保留 `pub use` 兼容引用（判别值唯一，无第二处派生数字）。
pub const DEFAULT_CEREBELLUM_TIMEOUT_MS: u64 = 5_000;

// ==================== 能力 trait ====================

/// 对话能力（大脑：think）
///
/// **默认方法 = OpenAI Chat Completions 兼容协议**：新 provider 空 impl 即继承基础实现
/// （`impl ChatProvider for NewProvider {}`）；异协议 provider 只 override 自己的方法
/// （如 [`ResponsesProvider`] override 到 `/responses`）。视觉降级是业务归一化，留在 DAO。
#[async_trait]
pub trait ChatProvider: Send + Sync {
    async fn chat(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        messages: &[ChatMessage],
        tools: &[ToolDescriptor],
        options: &ModelCallOptions,
    ) -> Result<ThinkResult> {
        openai::call_chat_completions(ctx, client, provider, messages, tools, options).await
    }

    /// 该 provider 在此能力下的 wire 协议口味（DAO 只按此分发，不认识 vendor）
    fn protocol_tag(&self) -> &'static str {
        "openai_chat_completions"
    }
}

/// 向量化能力（语义模型：embed）
///
/// **默认方法 = 标准 `/embeddings`**；DoubaoVision override 走 `/embeddings/multimodal`；
/// FastEmbed 不实现本 trait（本地引擎无远程协议）。返回协议层结果 `EmbeddingOutcome`，
/// 统计打点由 DAO 层用 outcome 的 usage/duration 完成。
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    async fn embed(
        &self,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        texts: &[String],
    ) -> Result<openai::EmbeddingOutcome> {
        openai::call_embeddings(client, provider, texts).await
    }

    fn protocol_tag(&self) -> &'static str {
        "openai_embeddings"
    }
}

/// 决策能力（小脑：think_fast，System One）
///
/// 默认实现走 System One `/systemone` 协议（Jev）。未来 OpenAI 兼容决策模型可加新
/// provider struct 实现本 trait 并 override，DAO 分发无需改 match。
#[async_trait]
pub trait DecisionProvider: Send + Sync {
    async fn decide(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        state: Value,
        questions: BTreeMap<String, CerebellumQuestion>,
    ) -> Result<ThinkFastResult>;

    fn protocol_tag(&self) -> &'static str {
        "systemone"
    }
}

// Asr / Tts 能力：`service::dao::audio` 已拆成 `AsrDao` / `TtsDao` 两个独立能力 trait，
// 各有自己的 DAO 实现（DashScopeAsrDao / DashScopeTtsDao）；codec 在 `pkg::adapter::audio`
// 纯函数、协议由 `config.protocol` 显式选择。不同 provider 各自实现对应 trait 即可，
// 无需在此重复声明空 trait。

// ==================== Provider struct（能力集合由 impl 表达） ====================

macro_rules! provider_struct {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(Debug, Clone, Copy, Default)]
            pub struct $name;
        )*
    };
}

provider_struct!(
    OpenAiCompatibleProvider,
    ResponsesProvider,
    DoubaoProvider,
    DoubaoVisionProvider,
    OllamaProvider,
    CustomProvider,
    FastEmbedProvider,
    JevProvider,
);

// ---- ChatProvider 实现 ----
// 空 impl = 继承 trait 默认方法（OpenAI Chat Completions）。加新兼容厂商只需在此加一行，
// 不写任何方法体——这是「继承基础提供商实现」在 Rust 里的落点。

impl ChatProvider for OpenAiCompatibleProvider {}
impl ChatProvider for DoubaoProvider {}
impl ChatProvider for OllamaProvider {}
impl ChatProvider for CustomProvider {}

/// Responses protocol：override 到 `/responses` wire 协议
#[async_trait]
impl ChatProvider for ResponsesProvider {
    async fn chat(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        messages: &[ChatMessage],
        tools: &[ToolDescriptor],
        options: &ModelCallOptions,
    ) -> Result<ThinkResult> {
        responses::call_responses(ctx, client, provider, messages, tools, options).await
    }

    fn protocol_tag(&self) -> &'static str {
        "openai_responses"
    }
}

// ---- EmbeddingProvider 实现 ----
// 空 impl = 继承标准 `/embeddings` 默认方法。

impl EmbeddingProvider for OpenAiCompatibleProvider {}
impl EmbeddingProvider for ResponsesProvider {}
impl EmbeddingProvider for DoubaoProvider {}
impl EmbeddingProvider for OllamaProvider {}
impl EmbeddingProvider for CustomProvider {}

/// DoubaoVision：override 走 `/embeddings/multimodal`（path 差异，复用同一 HTTP 基建）
#[async_trait]
impl EmbeddingProvider for DoubaoVisionProvider {
    async fn embed(
        &self,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        texts: &[String],
    ) -> Result<openai::EmbeddingOutcome> {
        openai::call_embeddings_multimodal(client, provider, texts).await
    }

    fn protocol_tag(&self) -> &'static str {
        "doubao_multimodal_embeddings"
    }
}

// FastEmbed 是本地引擎（无 HTTP），其 EmbeddingProvider 实现在 P1 补本地 client 后接入；
// 当前不实现该 trait —— 类型系统据此表达「FastEmbed 无远程向量协议」，DAO 入口自检
// 会返回明确的 Unsupported，而不是静默 fallback 到 openai_compatible（旧 TODO 反例）。

// ---- DecisionProvider 实现：System One ----

#[async_trait]
impl DecisionProvider for JevProvider {
    async fn decide(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        state: Value,
        questions: BTreeMap<String, CerebellumQuestion>,
    ) -> Result<ThinkFastResult> {
        systemone::think_fast(&ctx, client, provider, state, questions).await
    }
}

// ==================== 协议变体解析（provider 内部的事，DAO 不感知） ====================

/// 解析 chat 协议口味（唯一取值入口）
///
/// config 正常 → `api_flavor_or_default()`（缺省 Responses）；config 解析失败 →
/// `ChatCompletions`（覆盖面最广的兼容端点，且带告警，属显式降级而非静默兜底）。
pub fn chat_api_flavor(provider: &ModelProviderPo) -> ChatApiFlavor {
    match serde_json::from_str::<crate::models::model_provider::ModelProviderConfig>(
        &provider.config,
    ) {
        Ok(cfg) => cfg.api_flavor_or_default(),
        Err(e) => {
            log_warn!(
                "provider chat api_flavor probe: config parse failed, fallback to chat_completions, provider_id={} error={}",
                provider.id,
                e
            );
            ChatApiFlavor::ChatCompletions
        }
    }
}

// ==================== 分发：ProviderType → provider struct ====================

/// 按厂商类型取对话协议实现
///
/// `api_flavor` 是协议变体选择：Responses 走 [`ResponsesProvider`]，其余走各自厂商的
/// Chat Completions 实现（当前均为默认 OpenAI 兼容）。DAO 只拿返回值调 [`ChatProvider`]，
/// 不认识具体厂商协议。
pub fn chat_provider(
    provider_type: ProviderType,
    responses_flavor: bool,
) -> Option<&'static dyn ChatProvider> {
    // 先看厂商是否具备对话能力（能力集合由本 match 表达）；flavor 只是协议变体选择，
    // 不能让 Responses 口味绕过能力门禁（如把 Jev 标成 Responses 对话模型）。
    let has_chat = matches!(
        provider_type,
        ProviderType::OpenAI
            | ProviderType::DeepSeek
            | ProviderType::Qwen
            | ProviderType::Doubao
            | ProviderType::Ollama
            | ProviderType::Custom
    );
    if !has_chat {
        return None;
    }
    if responses_flavor {
        return Some(&ResponsesProvider);
    }
    match provider_type {
        ProviderType::Doubao => Some(&DoubaoProvider),
        ProviderType::Ollama => Some(&OllamaProvider),
        ProviderType::Custom => Some(&CustomProvider),
        _ => Some(&OpenAiCompatibleProvider),
    }
}

/// 按厂商类型取向量协议实现
pub fn embedding_provider(provider_type: ProviderType) -> Option<&'static dyn EmbeddingProvider> {
    match provider_type {
        ProviderType::OpenAI | ProviderType::DeepSeek | ProviderType::Qwen => {
            Some(&OpenAiCompatibleProvider)
        }
        ProviderType::Doubao => Some(&DoubaoProvider),
        ProviderType::DoubaoVision => Some(&DoubaoVisionProvider),
        ProviderType::Ollama => Some(&OllamaProvider),
        ProviderType::Custom => Some(&CustomProvider),
        // FastEmbed 本地引擎尚未实现；返回 None 让 DAO 入口自检报 Unsupported。
        ProviderType::FastEmbed | ProviderType::Jev => None,
    }
}

/// 该 provider 出站是否需要 HTTP transport（base_url 必填判据的唯一事实源）
///
/// 语义是「协议实现走不走网络」，不是「厂商叫什么名字」：FastEmbed 是纯本地向量引擎，
/// 无 HTTP 端点；其余 provider 的所有能力实现都走 HTTP。创建/更新 handler 与 seed
/// 导入校验统一调本函数，消除三处 `provider_type != FastEmbed` 散落。
/// 新增本地 provider 时只改这里一处。
pub fn requires_http_transport(provider_type: ProviderType) -> bool {
    provider_type != ProviderType::FastEmbed
}

/// 按厂商类型取决策协议实现
pub fn decision_provider(provider_type: ProviderType) -> Option<&'static dyn DecisionProvider> {
    match provider_type {
        ProviderType::Jev => Some(&JevProvider),
        _ => None,
    }
}

#[cfg(test)]
mod provider_tests;
