//! Model provider related enums

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[cfg(feature = "sqlx")]
use sqlx::Type;
use std::fmt;

/// Model provider type
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum ProviderType {
    /// OpenAI compatible
    #[default]
    OpenAI = 0,
    /// DeepSeek
    DeepSeek = 1,
    /// 通义千问
    Qwen = 2,
    /// 豆包
    Doubao = 3,
    /// Ollama local
    Ollama = 4,
    /// Custom OpenAI compatible
    Custom = 5,
    /// FastEmbed local embedding (纯本地向量化，无外部依赖)
    FastEmbed = 6,
    /// 豆包 Vision 多模态 Embedding（使用 /embeddings/multimodal endpoint）
    DoubaoVision = 7,
    /// jev（TypeSafe AI System One 决策模型，小脑 cerebellum）
    ///
    /// 协议维度：System One 形态（state + 类型化问题 → 带概率决策），
    /// 不兼容 OpenAI chat/completions，走 dao/cerebellum 独立 System One client。
    /// #[repr(i32)] 尾部追加变体，免 DB migration（仓库既有模式）。
    Jev = 8,
}

/// Model capability type - 区分模型是用于 Agent 思考还是 Embedding 向量化
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum ModelCapability {
    /// Agent 类型 - 支持对话、思考、工具调用
    #[default]
    Agent = 0,
    /// Embedding 类型 - 支持向量化
    Embedding = 1,
    /// Decision 类型 - 小脑快判断（cerebellum，System One 决策模型）
    ///
    /// 用途维度：标记「决策/快判断」用途，区别于 Agent（对话思考）与
    /// Embedding（向量化）。调度与展示按用途过滤（T1 报告 §3.2）。
    Decision = 2,
    /// Asr 类型 - 「耳朵」：语音识别（ASR，audio → text）
    ///
    /// 用途维度：语音输入转写。与 Agent（对话思考）/ Embedding（向量化）/
    /// Decision（快判断）互斥。**语音模型没有上下文窗口概念**：ASR 的实际上限是
    /// 音频时长（如 qwen-audio-3.0-asr-flash ≤5 分钟 / ≤2GB），不是 token 上下文，
    /// 故 `max_context_length` 校验对它豁免（handler 侧正向白名单）。
    ///
    /// `#[repr(i32)]` 尾部追加变体，免 DB migration（沿 ProviderType::Jev = 8 先例）。
    Asr = 3,
    /// Tts 类型 - 「嘴巴」：语音合成（TTS，text → audio）
    ///
    /// 用途维度：文本转语音播报。与 Asr 对称。TTS 的上限是**字符数**（且为计费口径、
    /// 非硬限制），同样没有 token 上下文概念，`max_context_length` 一并豁免。
    /// 音色走 `ModelProviderConfig::voice`（仅 Tts 消费）。
    ///
    /// `#[repr(i32)]` 尾部追加变体，免 DB migration。
    Tts = 4,
}

impl From<i32> for ProviderType {
    fn from(v: i32) -> Self {
        match v {
            0 => ProviderType::OpenAI,
            1 => ProviderType::DeepSeek,
            2 => ProviderType::Qwen,
            3 => ProviderType::Doubao,
            4 => ProviderType::Ollama,
            5 => ProviderType::Custom,
            6 => ProviderType::FastEmbed,
            7 => ProviderType::DoubaoVision,
            8 => ProviderType::Jev,
            _ => ProviderType::default(),
        }
    }
}

impl ProviderType {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }
}

impl fmt::Display for ProviderType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderType::OpenAI => write!(f, "openai"),
            ProviderType::DeepSeek => write!(f, "deepseek"),
            ProviderType::Qwen => write!(f, "qwen"),
            ProviderType::Doubao => write!(f, "doubao"),
            ProviderType::Ollama => write!(f, "ollama"),
            ProviderType::Custom => write!(f, "custom"),
            ProviderType::FastEmbed => write!(f, "fastembed"),
            ProviderType::DoubaoVision => write!(f, "doubao_vision"),
            ProviderType::Jev => write!(f, "jev"),
        }
    }
}

impl From<ProviderType> for i32 {
    fn from(t: ProviderType) -> i32 {
        t as i32
    }
}

impl From<i64> for ProviderType {
    fn from(v: i64) -> Self {
        (v as i32).into()
    }
}

impl From<i32> for ModelCapability {
    fn from(v: i32) -> Self {
        match v {
            0 => ModelCapability::Agent,
            1 => ModelCapability::Embedding,
            2 => ModelCapability::Decision,
            3 => ModelCapability::Asr,
            4 => ModelCapability::Tts,
            _ => ModelCapability::default(),
        }
    }
}

impl ModelCapability {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }

    /// Check if it's Agent capability
    pub fn is_agent(&self) -> bool {
        matches!(self, ModelCapability::Agent)
    }

    /// Check if it's Embedding capability
    pub fn is_embedding(&self) -> bool {
        matches!(self, ModelCapability::Embedding)
    }

    /// Check if it's Decision capability（小脑快判断）
    pub fn is_decision(&self) -> bool {
        matches!(self, ModelCapability::Decision)
    }

    /// Check if it's Asr capability（耳朵：语音识别）
    pub fn is_asr(&self) -> bool {
        matches!(self, ModelCapability::Asr)
    }

    /// Check if it's Tts capability（嘴巴：语音合成）
    pub fn is_tts(&self) -> bool {
        matches!(self, ModelCapability::Tts)
    }

    /// 该能力的端点族是否**不唯一**（⇒ `config.protocol` 必须显式配置）
    ///
    /// 判据：引入 `AudioProtocol` 之前，这个能力在该组织**事实上只走过一族端点**吗？
    /// - Agent / Embedding / Decision：只走过 `openai_compatible` 族
    ///   （`/chat/completions`、`/responses`、`/embeddings`）⇒ 缺省可沿用该历史事实。
    /// - Asr / Tts：DashScope 原生族与兼容族**都可承载**（同一 host 两套口径），
    ///   缺省必须硬失败——静默选一族就会打到错误路径族，而下游只回空体 400。
    ///
    /// ⚠️ 这不是「按能力猜协议」：它回答的是「这个能力有没有唯一的既成事实」，
    /// 而不是「这个能力大概该用哪个」。猜的五种能力全都猜错才叫猜；这里
    /// Agent/Embedding/Decision 的答案是**可核对的历史**，Asr/Tts 的答案是「无从判断」。
    pub fn requires_explicit_protocol(&self) -> bool {
        matches!(self, ModelCapability::Asr | ModelCapability::Tts)
    }

    /// 该能力是否**需要 token 上下文窗口**（`max_context_length` 必填）
    ///
    /// 判据的唯一事实源：创建/更新 handler 的校验与快照导入校验都调本方法，
    /// 禁止各处自己写 `!is_embedding()`——那是两态推论，每次新增能力都会把
    /// 新能力静默归入「需要上下文窗口」，且编译不报错。
    ///
    /// - Agent / Decision：**需要**。该值是上下文压缩阈值的唯一来源，缺失会让
    ///   `ContextOverflowPolicy` 恒不命中、Agent 永不压缩。
    /// - Embedding：不需要（无对话上下文概念）。
    /// - Asr（耳朵）：不需要。实际上限是音频**时长**（如 ≤5 分钟 / ≤2GB）。
    /// - Tts（嘴巴）：不需要。上限是**字符数**（且为计费口径、非硬限制）。
    pub fn requires_context_window(&self) -> bool {
        matches!(self, ModelCapability::Agent | ModelCapability::Decision)
    }
}

impl fmt::Display for ModelCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelCapability::Agent => write!(f, "agent"),
            ModelCapability::Embedding => write!(f, "embedding"),
            ModelCapability::Decision => write!(f, "decision"),
            ModelCapability::Asr => write!(f, "asr"),
            ModelCapability::Tts => write!(f, "tts"),
        }
    }
}

impl From<ModelCapability> for i32 {
    fn from(t: ModelCapability) -> i32 {
        t as i32
    }
}

impl From<i64> for ModelCapability {
    fn from(v: i64) -> Self {
        (v as i32).into()
    }
}

/// 模型下行调用访问模式（model_provider config JSON 内可选字段，非 DB 独立列）
///
/// 平台默认以 stream 模式调用下游网关；部分下游网关不支持 stream，
/// 可配置为 NonStream 走非流式调用。缺省（未配置/脏配置兜底）恒为 Stream
/// = 平台历史行为，存量配置零影响。
///
/// serde 线上取值契约：`"stream"` / `"non_stream"`（snake_case；
/// `non_stream` 不带连字符 —— 方案 §2.1 定稿取值，见 access_mode_serde_roundtrip 单测锁）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelAccessMode {
    /// 流式调用（平台现状默认）
    #[default]
    Stream,
    /// 非流式调用（下游网关不支持 stream 时的兼容模式）
    NonStream,
}

/// Chat 协议口味（model_provider config JSON 内可选字段，非 DB 独立列）
///
/// 维度正交于 [`ProviderType`]：ProviderType 回答「哪家厂商/哪个端点」，
/// api_flavor 回答「用哪种 wire 协议」。同一厂商可能同时提供两种协议
/// （OpenAI 自家即如此），故不可把协议塞进 ProviderType（否则 Custom 类型
/// 枚举爆炸）。先例：`ModelProviderConfig::supports_vision` 注释已确立
/// 「与 provider_type 相互独立」原则。
///
/// 缺省（未配置/脏配置兜底）恒为 Responses = **平台主线协议**。
///
/// ⚠️ 语义变更（2026-10-21）：缺省由 `ChatCompletions` 改为 `Responses`。
/// 取舍：Responses 是能力主线（方舟的 MCP / 知识库 / 联网搜索 / 上下文缓存
/// 仅此协议提供），且主流实现均已覆盖（方舟、OpenAI、Ollama v0.13.3+）。
/// 未提供 `/responses` 端点的自建/老旧网关由用户**显式**配置
/// `api_flavor: "chat_completions"` 回退——不做按 provider_type 的特判。
///
/// serde 线上取值契约：`"chat_completions"` / `"responses"`（snake_case）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChatApiFlavor {
    /// 传统 `/chat/completions` 协议（兼容回退选项，需显式配置）
    ChatCompletions,
    /// OpenAI Responses API（`/responses`）：input item 数组 + 语义事件流。
    ///
    /// 平台主线协议，也是 `Default`。
    ///
    /// 与 ChatCompletions 的差异不在传输形态（两者都支持 stream/non_stream，
    /// 由 `access_mode` 独立控制），而在请求体结构与 SSE 事件模型，故实现
    /// 拆分为独立的 `ResponsesCortexDao`。
    #[default]
    Responses,
}

/// 出站协议（**跨能力**的 wire 协议维度）
///
/// # 为什么它与 `ProviderType` 正交
///
/// `ProviderType` 回答「哪家厂商 / 凭据归谁」；`AudioProtocol` 回答「这条请求按
/// 哪种报文形状发出去」。同一家（如 Qwen / Token Plan）在同一 host 上同时提供
/// **两套互不兼容**的口径：
///
/// - `{host}/compatible-mode/v1/...`：OpenAI 兼容（chat/completions、responses）
/// - `{host}/api/v1/services/...`：DashScope 原生（语音、图像、视频生成）
///
/// 两者**不可混拼**：把 `/compatible-mode/v1` 当 base 再拼 `/api/v1/services/...`
/// 会得到 `.../compatible-mode/v1/api/v1/services/...`，下游回「url error」或
/// 空体 400 且不指向根因（2026-12-11 真实端点实测）。
///
/// 因此协议**不能**靠 base_url 字符串猜，必须是 provider 上的显式配置项 +
/// 代码里的显式分派（红线 1）。
///
/// # 为什么不是 `ProviderType` 的新变体
///
/// 新增 `QwenDashscope` / `QwenCompatible` 会把「实例」与「协议」焊死：同账号
/// 双口径就得建两条 provider 记录、两份 api_key、两份配额与启用状态，而它们的
/// 凭据与厂商完全一样。判据句：**换协议时要不要换凭据？** 不要 ⇒ 协议不是厂商。
///
/// # 与 `ChatApiFlavor` 的关系
///
/// `ChatApiFlavor` 是**对话面**的协议细分（Responses / ChatCompletions，二者共用
/// `/v1` 根与同一套鉴权，差异在请求体与事件模型）；本枚举是**跨能力**的端点族
/// 划分（兼容族 / 原生族 / WS 族）。二者不是一回事，不合并：对话模型的两个
/// flavor 仍归 `ChatApiFlavor` 管，本枚举只回答「走兼容族还是原生族」。
///
/// serde 线上取值契约：`"openai_compatible"` / `"dashscope_native"`。
///
/// ⚠️ **逐变体显式 `rename`，不能用 `rename_all = "snake_case"`**：
/// serde 的 snake_case 会在驼峰边界插下划线，`DashScopeNative` 会变成
/// `"dash_scope_native"`、`OpenAiCompatible` 变成 `"open_ai_compatible"`——
/// 与用户手填的 `dashscope_native` 差一个下划线，读取时静默解析失败
/// （反序列化报错被上层当成「字段缺失」）。本仓既有教训：契约要对得上
/// **下游/用户实际会写的字符串**，不是「看起来像 snake_case」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum AudioProtocol {
    /// OpenAI 兼容族：`{base}/chat/completions`、`{base}/responses`、`{base}/embeddings`
    ///
    /// 覆盖 Agent / Embedding / Decision（`decision-model` 亦走兼容族）。
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    /// DashScope 原生族：`{base}/api/v1/services/...`
    ///
    /// 覆盖 Asr（`aigc/multimodal-generation/generation`）与
    /// Tts（`audio/tts/SpeechSynthesizer`）。二者 base 只含 host+scheme。
    #[serde(rename = "dashscope_native")]
    DashScopeNative,
}

impl fmt::Display for AudioProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioProtocol::OpenAiCompatible => write!(f, "openai_compatible"),
            AudioProtocol::DashScopeNative => write!(f, "dashscope_native"),
        }
    }
}

#[cfg(test)]
mod access_mode_tests {
    use super::*;

    #[test]
    fn access_mode_default_is_stream() {
        assert_eq!(ModelAccessMode::default(), ModelAccessMode::Stream);
    }

    #[test]
    fn access_mode_serde_roundtrip() {
        // 锁定线上取值契约：stream / non_stream（snake_case）
        assert_eq!(
            serde_json::to_string(&ModelAccessMode::Stream).unwrap(),
            "\"stream\""
        );
        assert_eq!(
            serde_json::to_string(&ModelAccessMode::NonStream).unwrap(),
            "\"non_stream\""
        );
        let s: ModelAccessMode = serde_json::from_str("\"stream\"").unwrap();
        assert_eq!(s, ModelAccessMode::Stream);
        let ns: ModelAccessMode = serde_json::from_str("\"non_stream\"").unwrap();
        assert_eq!(ns, ModelAccessMode::NonStream);
    }
}

#[cfg(test)]
mod api_flavor_tests {
    use super::*;

    #[test]
    fn api_flavor_default_is_responses() {
        // 主线协议：未配置即 Responses（2026-10-21 语义变更，见枚举定义注释）
        assert_eq!(ChatApiFlavor::default(), ChatApiFlavor::Responses);
    }

    #[test]
    fn api_flavor_serde_roundtrip() {
        // 锁定线上取值契约：chat_completions / responses（snake_case）
        assert_eq!(
            serde_json::to_string(&ChatApiFlavor::ChatCompletions).unwrap(),
            "\"chat_completions\""
        );
        assert_eq!(
            serde_json::to_string(&ChatApiFlavor::Responses).unwrap(),
            "\"responses\""
        );
        let cc: ChatApiFlavor = serde_json::from_str("\"chat_completions\"").unwrap();
        assert_eq!(cc, ChatApiFlavor::ChatCompletions);
        let r: ChatApiFlavor = serde_json::from_str("\"responses\"").unwrap();
        assert_eq!(r, ChatApiFlavor::Responses);
    }
}

#[cfg(test)]
mod cerebellum_variant_tests {
    use super::*;

    #[test]
    fn jev_variant_roundtrip() {
        assert_eq!(ProviderType::Jev.to_i32(), 8);
        assert_eq!(ProviderType::from_i32(8), ProviderType::Jev);
        assert_eq!(ProviderType::from(8_i64), ProviderType::Jev);
        // 尾部追加不破坏既有变体
        assert_eq!(ProviderType::from_i32(7), ProviderType::DoubaoVision);
        assert_eq!(ProviderType::from_i32(0), ProviderType::OpenAI);
        // 未知值兜底 default，不 panic
        assert_eq!(ProviderType::from_i32(9), ProviderType::default());
        assert_eq!(ProviderType::Jev.to_string(), "jev");
    }

    #[test]
    fn decision_capability_roundtrip() {
        assert_eq!(ModelCapability::Decision.to_i32(), 2);
        assert_eq!(ModelCapability::from_i32(2), ModelCapability::Decision);
        assert!(ModelCapability::Decision.is_decision());
        assert!(!ModelCapability::Agent.is_decision());
        assert!(!ModelCapability::Embedding.is_decision());
        // 既有变体不漂移
        assert_eq!(ModelCapability::from_i32(0), ModelCapability::Agent);
        assert_eq!(ModelCapability::from_i32(1), ModelCapability::Embedding);
        assert_eq!(ModelCapability::Decision.to_string(), "decision");
    }

    #[test]
    fn decision_capability_serde_roundtrip() {
        let s = serde_json::to_string(&ModelCapability::Decision).unwrap();
        let back: ModelCapability = serde_json::from_str(&s).unwrap();
        assert_eq!(back, ModelCapability::Decision);
    }

    /// 语音五官（P0a）：Asr=3 / Tts=4 的 i32 往返 + Display 契约 + 既有变体不漂移
    #[test]
    fn voice_capability_roundtrip_and_no_drift() {
        // roundtrip：3↔Asr、4↔Tts
        assert_eq!(ModelCapability::Asr.to_i32(), 3);
        assert_eq!(ModelCapability::Tts.to_i32(), 4);
        assert_eq!(ModelCapability::from_i32(3), ModelCapability::Asr);
        assert_eq!(ModelCapability::from_i32(4), ModelCapability::Tts);
        assert_eq!(ModelCapability::from(3_i64), ModelCapability::Asr);
        assert_eq!(ModelCapability::from(4_i64), ModelCapability::Tts);
        assert_eq!(i32::from(ModelCapability::Asr), 3);
        assert_eq!(i32::from(ModelCapability::Tts), 4);

        // Display 契约（前端徽章直接渲染它；走 `_` 通配会静默显示错词）
        assert_eq!(ModelCapability::Asr.to_string(), "asr");
        assert_eq!(ModelCapability::Tts.to_string(), "tts");

        // 既有变体不漂移：0/1/2 语义不变
        assert_eq!(ModelCapability::Agent.to_i32(), 0);
        assert_eq!(ModelCapability::Embedding.to_i32(), 1);
        assert_eq!(ModelCapability::Decision.to_i32(), 2);
        assert_eq!(ModelCapability::from_i32(0), ModelCapability::Agent);
        assert_eq!(ModelCapability::from_i32(1), ModelCapability::Embedding);
        assert_eq!(ModelCapability::from_i32(2), ModelCapability::Decision);
        // 未知值兜底 default，不 panic
        assert_eq!(ModelCapability::from_i32(5), ModelCapability::default());
        assert_eq!(ModelCapability::from_i32(-1), ModelCapability::default());
    }

    /// 语音五官（P0a）：Asr / Tts 与其他能力互斥，谓词不得互相污染
    #[test]
    fn voice_capability_predicates_are_mutually_exclusive() {
        // Asr：只认 is_asr
        assert!(ModelCapability::Asr.is_asr());
        assert!(!ModelCapability::Asr.is_tts());
        assert!(!ModelCapability::Asr.is_agent());
        assert!(!ModelCapability::Asr.is_embedding());
        assert!(!ModelCapability::Asr.is_decision());

        // Tts：只认 is_tts
        assert!(ModelCapability::Tts.is_tts());
        assert!(!ModelCapability::Tts.is_asr());
        assert!(!ModelCapability::Tts.is_agent());
        assert!(!ModelCapability::Tts.is_embedding());
        assert!(!ModelCapability::Tts.is_decision());

        // 反向：既有变体都不认语音谓词
        for cap in [
            ModelCapability::Agent,
            ModelCapability::Embedding,
            ModelCapability::Decision,
        ] {
            assert!(!cap.is_asr(), "{cap:?} 不得被判为 Asr");
            assert!(!cap.is_tts(), "{cap:?} 不得被判为 Tts");
        }
    }

    /// 语音五官（P0a）：`requires_context_window` 是「max_context_length 必填」
    /// 判据的唯一事实源。Asr / Tts 必须豁免——否则第一次配置语音模型就会被
    /// 「对话类模型必须填写上下文窗口」挡住（真两态推论踩过的坑）。
    #[test]
    fn requires_context_window_only_for_agent_and_decision() {
        assert!(ModelCapability::Agent.requires_context_window());
        assert!(ModelCapability::Decision.requires_context_window());
        assert!(!ModelCapability::Embedding.requires_context_window());
        // 语音五官没有 token 上下文概念：ASR 限音频时长，TTS 限合成字符数
        assert!(
            !ModelCapability::Asr.requires_context_window(),
            "Asr 无 token 上下文窗口，必须豁免（上限是音频时长）"
        );
        assert!(
            !ModelCapability::Tts.requires_context_window(),
            "Tts 无 token 上下文窗口，必须豁免（上限是合成字符数）"
        );
    }

    /// 语音五官（P0a）：serde roundtrip 与线上取值契约
    ///
    /// ⚠️ 两条通道的编码**不同**，别混：
    /// - **DB**（`#[cfg_attr(feature = "sqlx", derive(Type))]` + `repr(i32)`）：
    ///   存判别值 `3` / `4`（零 migration 的依据）。
    /// - **JSON / API / 前端**（serde derive 无 rename）：存**变体名**
    ///   `"Asr"` / `"Tts"`，与既有 `"Agent"` / `"Embedding"` / `"Decision"` 一致。
    ///
    /// 本测试锁的是 JSON 通道；DB 通道由 roundtrip 的 `to_i32` / `from_i32` 覆盖。
    #[test]
    fn voice_capability_serde_roundtrip() {
        for cap in [ModelCapability::Asr, ModelCapability::Tts] {
            let s = serde_json::to_string(&cap).unwrap();
            let back: ModelCapability = serde_json::from_str(&s).unwrap();
            assert_eq!(back, cap);
        }
        // JSON 契约：变体名（与既有变体同一条 serde 路径）
        assert_eq!(
            serde_json::to_string(&ModelCapability::Asr).unwrap(),
            "\"Asr\""
        );
        assert_eq!(
            serde_json::to_string(&ModelCapability::Tts).unwrap(),
            "\"Tts\""
        );
        // 既有变体的 JSON 取值不得漂移
        assert_eq!(
            serde_json::to_string(&ModelCapability::Decision).unwrap(),
            "\"Decision\""
        );
    }
}

#[cfg(test)]
mod audio_protocol_tests {
    use super::*;

    #[test]
    fn audio_protocol_serde_roundtrip() {
        // 锁定线上取值契约：snake_case
        assert_eq!(
            serde_json::to_string(&AudioProtocol::OpenAiCompatible).unwrap(),
            "\"openai_compatible\""
        );
        assert_eq!(
            serde_json::to_string(&AudioProtocol::DashScopeNative).unwrap(),
            "\"dashscope_native\""
        );
        for p in [
            AudioProtocol::OpenAiCompatible,
            AudioProtocol::DashScopeNative,
        ] {
            let s = serde_json::to_string(&p).unwrap();
            let back: AudioProtocol = serde_json::from_str(&s).unwrap();
            assert_eq!(back, p);
        }
    }

    /// 红线 2 的类型侧证据：**未知协议名必须反序列化失败，不得静默落兼容**。
    ///
    /// 这个枚举刻意不 derive `Default`（对比 `ChatApiFlavor` 有 Default）：
    /// 协议缺失是「配置没写」而不是「用哪个都行」，静默兜底正是 AMan 这次
    /// 踩的形态（填了兼容地址，代码猜成原生、或反之）。
    #[test]
    fn unknown_audio_protocol_value_is_rejected() {
        assert!(serde_json::from_str::<AudioProtocol>("\"daschope_native\"").is_err());
        assert!(serde_json::from_str::<AudioProtocol>("\"\"").is_err());
        assert!(serde_json::from_str::<AudioProtocol>("null").is_err());
    }
}
