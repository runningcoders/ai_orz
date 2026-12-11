//! 模型 Provider 协议层（基建层）
//!
//! # 双轴解耦
//!
//! ```text
//! 能力 DAO (service/dao)    ← 业务归一化 + 按 provider 分发 + 统计打点
//!     │  调能力 trait
//!     ▼
//! pkg/provider (本模块)     ← 纯协议层：provider struct × 能力 trait
//!     ChatProvider / EmbeddingProvider / DecisionProvider / AsrProvider / TtsProvider
//!     trait 默认方法 = 兼容兜底；新 provider 空 impl 即继承，异协议只 override 差异方法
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

pub mod audio;
pub mod audio_transport;
pub mod openai;
pub mod responses;
pub mod systemone;

use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::{AsrTranscript, AudioChunk};
use crate::pkg::provider::audio_transport::AudioTransport;
use async_trait::async_trait;
use common::api::cerebellum::{CerebellumQuestion, ThinkFastResult};
use common::enums::{ChatApiFlavor, ModelCapability, ProviderType};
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

/// 耳朵能力（ASR：音频字节 → 文本）
///
/// 默认方法 = DashScope 原生协议（`audio::transcribe`）。新 provider 空 impl 即继承；
/// 异协议（如 OpenAI 兼容语音）override 自己的方法。transport 与 provider 配置都是
/// 参数——协议层不持有实例，业务 DAO 负责注入。
#[async_trait]
pub trait AsrProvider: Send + Sync {
    async fn transcribe(
        &self,
        transport: &dyn AudioTransport,
        provider: &ModelProviderPo,
        audio: &[u8],
    ) -> Result<AsrTranscript> {
        audio::transcribe(transport, provider, audio).await
    }

    fn protocol_tag(&self) -> &'static str {
        "dashscope_native_asr"
    }
}

/// 嘴巴能力（TTS：文本 → 音频块序列）
///
/// 默认方法 = DashScope 原生协议（`audio::synthesize`）。空文本早退、seq 重编等
/// 协议级编解码语义都在这里（属协议结果归一化，不是业务决策）。
#[async_trait]
pub trait TtsProvider: Send + Sync {
    async fn synthesize(
        &self,
        transport: &dyn AudioTransport,
        provider: &ModelProviderPo,
        text: &str,
    ) -> Result<Vec<AudioChunk>> {
        audio::synthesize(transport, provider, text).await
    }

    fn protocol_tag(&self) -> &'static str {
        "dashscope_native_tts"
    }
}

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
    DashScopeProvider,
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

// ---- AsrProvider / TtsProvider 实现 ----
// DashScopeProvider 空 impl = 继承 DashScope 原生协议默认方法。
// 新语音 provider（本地 ASR、其它云 TTS）加 struct + 按需要 override 即可，DAO 分发无需改。

impl AsrProvider for DashScopeProvider {}
impl TtsProvider for DashScopeProvider {}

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
        // FastEmbed 是本地引擎（进程内向量化，无 remote 协议），不在这张表里；
        // 它的能力由 [`LOCAL_CAPABILITIES`] 声明。DAO 入口据此自检报 Unsupported。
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

/// 按厂商类型取耳朵（ASR）协议实现
///
/// **只有 DashScope 原生族的实现**（`DashScopeProvider`）。语音报文形状按厂商不同，
/// 当前仅通义千问（DashScope）有实现；其它厂商要接入就加 provider struct +
/// 在此加一行，能力 DAO 与配置层都不用改（不猜协议、不静默兜底）。
pub fn asr_provider(provider_type: ProviderType) -> Option<&'static dyn AsrProvider> {
    match provider_type {
        ProviderType::Qwen => Some(&DashScopeProvider),
        _ => None,
    }
}

/// 按厂商类型取嘴巴（TTS）协议实现（与 ASR 同表）
pub fn tts_provider(provider_type: ProviderType) -> Option<&'static dyn TtsProvider> {
    match provider_type {
        ProviderType::Qwen => Some(&DashScopeProvider),
        _ => None,
    }
}

// ==================== 能力矩阵（provider × capability，单一事实源） ====================

/// 全部厂商类型（矩阵遍历顺序，与枚举声明顺序一致）
pub const ALL_PROVIDER_TYPES: &[ProviderType] = &[
    ProviderType::OpenAI,
    ProviderType::DeepSeek,
    ProviderType::Qwen,
    ProviderType::Doubao,
    ProviderType::DoubaoVision,
    ProviderType::Ollama,
    ProviderType::Custom,
    ProviderType::FastEmbed,
    ProviderType::Jev,
];

/// 全部能力类型（矩阵遍历顺序）
pub const ALL_CAPABILITIES: &[ModelCapability] = &[
    ModelCapability::Agent,
    ModelCapability::Embedding,
    ModelCapability::Decision,
    ModelCapability::Asr,
    ModelCapability::Tts,
];

/// 本地引擎能力表（**不走协议**的能力）
///
/// 分发表回答的是「这个厂商的这套能力用什么 wire 协议」，本地引擎没有 wire 协议、
/// 进程内算完就返回，因此**不会**出现在任何能力分发表里。若矩阵只查分发表，
/// 本地厂商就会显示「无任何能力」而被创建入口直接拒掉——那是把「没有协议」误判成
/// 「没有实现」，与 `requires_http_transport` 的语义相互打架（后者明确豁免了
/// FastEmbed 的 base_url，说明它本来就可配置）。
///
/// 所以矩阵判据是「分发表 ∪ 本表」。新增本地 provider 在这里加一行；
/// 走 HTTP 的厂商**不得**出现在本表（有 `local_capabilities_are_not_in_dispatch_tables` 锁）。
pub const LOCAL_CAPABILITIES: &[(ProviderType, ModelCapability)] =
    &[(ProviderType::FastEmbed, ModelCapability::Embedding)];

/// 该能力是否为该厂商的本地（无协议）能力
pub fn is_local_capability(provider_type: ProviderType, capability: ModelCapability) -> bool {
    LOCAL_CAPABILITIES.contains(&(provider_type, capability))
}

/// 该厂商是否具备指定能力（= 协议分发表有实现，或本地引擎能力表有声明）
///
/// **唯一判据**：直接问各能力的协议分发表 + 本地能力表，而不是另写一张映射表——
/// 否则「能不能配」与「运行时有没有实现」会各说一套，前端放行了运行时却 Unsupported。
pub fn supports_capability(provider_type: ProviderType, capability: ModelCapability) -> bool {
    if is_local_capability(provider_type, capability) {
        return true;
    }
    match capability {
        // 对话能力与协议口味无关：只要厂商有任一 chat 实现就成立（flavor 是变体选择）
        ModelCapability::Agent => chat_provider(provider_type, false).is_some(),
        ModelCapability::Embedding => embedding_provider(provider_type).is_some(),
        ModelCapability::Decision => decision_provider(provider_type).is_some(),
        ModelCapability::Asr => asr_provider(provider_type).is_some(),
        ModelCapability::Tts => tts_provider(provider_type).is_some(),
    }
}

/// 该厂商支持的全部能力（供前端「先选提供商 → 再选能力」过滤可选值）
pub fn supported_capabilities(provider_type: ProviderType) -> Vec<ModelCapability> {
    ALL_CAPABILITIES
        .iter()
        .copied()
        .filter(|capability| supports_capability(provider_type, *capability))
        .collect()
}

/// 完整能力矩阵：每个厂商 → 其支持的能力集合
pub fn provider_capability_matrix() -> Vec<(ProviderType, Vec<ModelCapability>)> {
    ALL_PROVIDER_TYPES
        .iter()
        .map(|pt| (*pt, supported_capabilities(*pt)))
        .collect()
}

#[cfg(test)]
mod provider_tests;
