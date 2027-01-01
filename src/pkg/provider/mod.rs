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
pub mod neural;
pub mod openai;
pub mod responses;
pub mod systemone;

use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::{AsrTranscript, AudioChunk};
use crate::pkg::neuro::NeuralExecutor;
use crate::pkg::provider::audio::AudioChunkStream;
use crate::pkg::provider::audio_transport::AudioTransport;
use async_trait::async_trait;
use common::api::cerebellum::{CerebellumQuestion, ThinkFastResult};
use common::enums::{ChatApiFlavor, ModelCapability, ProviderType, VoiceStyle};
use common::error::Result;
use serde_json::Value;
use std::collections::BTreeMap;

/// 错误字段键：传输层瞬态故障（断连 / 超时 / 读流中断）标记
///
/// 挂在 `Error.field.extra["transient"] = true` 上。这是**附加信息**：
/// - 不改 `ErrorCode` 语义（`transport_error` 仍是 `ErrorCode::Internal`）；
/// - 不改 `Error::is_retryable()` 的既有消费者（限流 / 5xx → consumer nack 重投通道）；
/// - 只有 `soma_business` 的同轮重试策略读它（`is_transient_error`）。
pub(crate) const ERROR_FIELD_TRANSIENT: &str = "transient";

/// 给错误打上「传输层瞬态故障」标记（`transport_error` 统一走这里）
///
/// 用 `ErrorField.extra` 而非新增 ErrorCode：新增/改动错误码会位移
/// `is_model_error` / HTTP 状态映射 / `code_str` 稳定性，并让 nack 通道开始
/// 重投传输断流（本单要避免的「叠第二层」）。`extra` 是既有公开通道，
/// 对既有读者零影响。
pub(crate) fn mark_transient(mut e: common::error::Error) -> common::error::Error {
    let mut field = e.field.take().map(|f| *f).unwrap_or_default();
    field.insert(
        ERROR_FIELD_TRANSIENT.to_string(),
        serde_json::Value::Bool(true),
    );
    e.field = Some(Box::new(field));
    e
}

/// 该错误是否带「传输层瞬态故障」标记（同轮重试策略的唯一判据）
pub(crate) fn is_transient_error(e: &common::error::Error) -> bool {
    e.field
        .as_ref()
        .and_then(|f| f.get(ERROR_FIELD_TRANSIENT))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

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

    /// 神经通路入口：从执行端读 `Start`，逐 SSE chunk 回填信号与终态
    ///
    /// 与 [`Self::chat`] 共用请求构建、SSE 解析与结果装配，仅消费路径不同。
    async fn chat_channel(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        executor: NeuralExecutor,
    ) {
        neural::call_chat_completions_channel(ctx, client, provider, executor).await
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
///
/// `timeout_ms` 是场景级覆盖（`DecisionRequest.timeout_ms`），优先于 provider 配置：
/// DAL 的外层超时管整批预算，协议层的 HTTP timeout 管单次往返，两层必须同口径，
/// 否则「场景声明 5000ms、provider 配 1200ms」时后者抢先断，覆盖形同虚设。
#[async_trait]
pub trait DecisionProvider: Send + Sync {
    async fn decide(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        state: Value,
        questions: BTreeMap<String, CerebellumQuestion>,
        timeout_ms: Option<u64>,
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
    /// `voice_style` 是业务层标准音色档位（模型无关）；协议实现负责翻译成下游
    /// `input.voice`，无对应档位时回落模型默认音色。
    async fn synthesize(
        &self,
        transport: &dyn AudioTransport,
        provider: &ModelProviderPo,
        text: &str,
        voice_style: Option<VoiceStyle>,
    ) -> Result<Vec<AudioChunk>> {
        audio::synthesize(transport, provider, text, voice_style).await
    }

    /// 流式合成：一段文本 → **音频块流**（首块到达即可开播，不必等整条语音合成完）
    ///
    /// 与 [`Self::synthesize`] 的关系是「一条实现 + 一个聚合消费者」：
    /// [`Self::synthesize`] 的内部就是 collect 本条流（见 `audio::synthesize`）。
    /// 因此两条入口的报文、校验、超时来源、残帧判据**只有一份**。
    ///
    /// 返回 `Err` 表示**还没交出一个块**就失败了（配置缺失 / 非 2xx / 等响应头超时）；
    /// 返回 `Ok(stream)` 之后的失败都以流内 `Err` 项出现。
    async fn synthesize_stream(
        &self,
        transport: &dyn AudioTransport,
        provider: &ModelProviderPo,
        text: &str,
        voice_style: Option<VoiceStyle>,
    ) -> Result<AudioChunkStream> {
        audio::synthesize_stream(transport, provider, text, voice_style).await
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
    SystemOneProvider,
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

    /// Responses 神经通路：逐条回填正文 / 推理增量，终态仍从 envelope 装配
    ///
    /// 聚合路径 [`Self::chat`]（只读终态 envelope）保持不变；本方法在流式响应上
    /// 额外把 `response.output_text.delta` 等语义事件转成 `NeuralSignal::Delta`，
    /// 让「边生成边消费正文」的上层（语音下行口器官、流式 UI）真正拿到增量。
    async fn chat_channel(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        executor: NeuralExecutor,
    ) {
        responses::call_responses_channel(ctx, client, provider, executor).await;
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
impl DecisionProvider for SystemOneProvider {
    async fn decide(
        &self,
        ctx: RequestContext,
        client: &reqwest::Client,
        provider: &ModelProviderPo,
        state: Value,
        questions: BTreeMap<String, CerebellumQuestion>,
        timeout_ms: Option<u64>,
    ) -> Result<ThinkFastResult> {
        systemone::think_fast(&ctx, client, provider, state, questions, timeout_ms).await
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
    // 走 `try_config`（= `models::model_provider::parse_config` 唯一入口），
    // 不与任何其它消费点各写一份 `serde_json::from_str`——同一份配置一旦有两套
    // 反序列化口径，「PO 认、快照不认」这类漂移就会重新长出来。
    match provider.try_config() {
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
        // 它当前**没有任何已接入实现**，所以矩阵判它无能力（见 `supports_capability`），
        // 创建入口会明确拒绝，运行时不会走到这里。
        ProviderType::FastEmbed | ProviderType::Jev => None,
    }
}

/// 该 provider 出站是否需要 HTTP transport（base_url 必填判据的唯一事实源）
///
/// 语义是「协议实现走不走网络」，不是「厂商叫什么名字」：FastEmbed 是纯本地向量引擎，
/// 无 HTTP 端点；其余 provider 的所有能力实现都走 HTTP。创建/更新 handler 与 seed
/// 导入校验统一调本函数，消除三处 `provider_type != FastEmbed` 散落。
/// 新增本地 provider 时只改这里一处。
///
/// ⚠️ FastEmbed 目前**没有任何已接入实现**，矩阵判其无能力、创建入口会先拒掉，
/// 因此本豁免暂时走不到；保留它是因为它是「本地引擎」这一事实的正确表述，
/// P1 接入本地向量后（矩阵放行）自动生效，届时无需再改。
pub fn requires_http_transport(provider_type: ProviderType) -> bool {
    provider_type != ProviderType::FastEmbed
}

/// 按厂商类型取决策协议实现
///
/// **System One 是一套协议，不是一家厂商**：Jev 与通义千问（百炼 MaaS）都打
/// `POST {base}/systemone`，报文形状完全一致，因此共用同一个 `SystemOneProvider`。
/// 曾只登记 `Jev`，后果是库里已配好的 Qwen 决策模型在矩阵里「不支持决策」
///（创建表单不列出）、`get_default_cerebellum_provider` 的协议自检把它静默筛掉
///（配了却永远选不中），而前端详情页早把 Qwen 列进了决策组——三处口径不一致。
///
/// 加新厂商时先问「它是否也打 `/systemone`」：是则在此加一行，否则新建 provider
/// struct 并实现本 trait（别为了少写一行而把这行当成厂商白名单）。
pub fn decision_provider(provider_type: ProviderType) -> Option<&'static dyn DecisionProvider> {
    match provider_type {
        ProviderType::Jev | ProviderType::Qwen => Some(&SystemOneProvider),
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

/// ⚠️ **FastEmbed 当前没有任何已接入实现**（本地引擎 P1 才落地，`fastembed` crate
/// 进了依赖但还没有一行调用）。因此它在本矩阵里**如实显示为无能力**：
///
/// - 「可配置」与「可运行」必须是同一个事实源。曾有一张 `LOCAL_CAPABILITIES`
///   （「不走协议但声明具备」）把 `FastEmbed × Embedding` 判成可用，结果是创建入口
///   放行、`CortexDao::embed` 立刻 `UnsupportedOperation`，而引导页又把 FastEmbed
///   设成默认向量模型——新用户的第一条路径就撞在这里。
/// - 「没有协议」与「没有实现」是两件事：前者该豁免 `base_url`（见
///   [`requires_http_transport`]），后者**不该**声明具备能力。
///
/// 本地引擎落地时：加一个 `FastEmbedProvider` 并 `impl EmbeddingProvider`，然后在
/// [`embedding_provider`] 的分发表里加一行——矩阵自动跟着变成可用，本注释需同步删除。
///
/// 该厂商是否具备指定能力（**判据 = 各能力协议分发表确有实现**）
///
/// 直接问分发表，不另写映射表、也不收「已声明但未接入」的占位——
/// 否则「能不能配」与「运行时有没有实现」会各说一套，前端放行了运行时却 Unsupported。
pub fn supports_capability(provider_type: ProviderType, capability: ModelCapability) -> bool {
    match capability {
        // 对话能力与协议口味无关：只要厂商有任一 chat 实现就成立（flavor 是变体选择）
        ModelCapability::Agent => chat_provider(provider_type, false).is_some(),
        ModelCapability::Embedding => embedding_provider(provider_type).is_some(),
        ModelCapability::Decision => decision_provider(provider_type).is_some(),
        ModelCapability::Asr => asr_provider(provider_type).is_some(),
        ModelCapability::Tts => tts_provider(provider_type).is_some(),
    }
}

/// 一条 provider 记录能否作为指定能力的**可调用目标**（绑定校验 / 默认选路的统一口径）
///
/// 四条件缺一不可：
/// 1. `status == Normal`（停用 / 已删记录不可用）；
/// 2. 声明能力与目标能力一致（错配记录能落库，但不可被选为该器官）；
/// 3. `api_key` 非空（空 key 无法调用下游 API）；
/// 4. 协议分发表对该厂商确实有该能力的实现（`supports_capability`）。
///
/// 绑定解析、默认兜底、写入侧校验共用本函数，避免三处口径漂移。
pub fn provider_record_usable(provider: &ModelProviderPo, capability: ModelCapability) -> bool {
    provider.status == common::enums::ModelProviderStatus::Normal
        && provider.capability == capability
        && !provider.api_key.trim().is_empty()
        && supports_capability(provider.provider_type, capability)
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
