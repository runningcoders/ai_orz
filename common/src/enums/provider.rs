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

    /// 该能力是否接受某个**可选配置项**（配置项 × 能力矩阵的单一事实源）
    ///
    /// 前端表单的可达性、上送时的 `Some/None`、后端落盘的归一化、列表徽标的显隐
    /// 都调本方法。禁止各写 `if is_agent_cap`（能力一变就得改 N 处）或
    /// `if !is_embedding()`（负面判据，每新增一个能力就静默扩大范围——
    /// 语音五官当初正是被它误伤成「对话类」）。
    ///
    /// 归零逻辑见 [`ProviderConfigField`] 的文档表；本方法只做映射，不重复推理。
    pub fn supports_field(&self, field: ProviderConfigField) -> bool {
        match field {
            // 有 token 上下文概念：Agent 压缩阈值 / Decision 小脑 prompt 预算 /
            // Embedding 的**输入上限**（向量模型按 token 截断，超长直接报错或丢弃尾部）
            ProviderConfigField::ContextWindow => self.has_context_window(),
            // 图像输入：Agent 走 chat 多模态消息；Embedding 走多模态向量端点
            // （DoubaoVision `/embeddings/multimodal`）；Decision 的 state 可带视觉 part
            ProviderConfigField::SupportsVision => self.has_vision_input(),
            // 以下三项只挂在 chat 协议上：流式 SSE、报文变体、reasoning 字段
            ProviderConfigField::AccessMode
            | ProviderConfigField::ApiFlavor
            | ProviderConfigField::ThinkingIntensity => self.is_agent(),
            ProviderConfigField::Voice => self.is_tts(),
        }
    }

    /// 该能力是否有 **token 上下文概念**（决定 `max_context_length` /
    /// `recommended_context_length` 是否可配）
    ///
    /// - Agent：压缩阈值以它为基准；
    /// - Decision：小脑 prompt 预算；
    /// - Embedding：**输入上限**——向量模型同样按 token 限制输入长度，
    ///   超长会被服务端直接报错或静默截断（不同厂商上限差异极大，从 512 到 8192+）。
    ///
    /// 与 [`Self::requires_context_window`] 的区别：本方法是「**可配**」，
    /// 后者是「**必填**」。Embedding 可配但非必填——存量 embedding provider 没有
    /// 这个字段，强制必填会在升级时把已配置好的模型判成残缺。
    pub fn has_context_window(&self) -> bool {
        matches!(
            self,
            ModelCapability::Agent | ModelCapability::Embedding | ModelCapability::Decision
        )
    }

    /// 该能力是否接收**图像输入**（决定 `supports_vision` 是否可配）
    ///
    /// 消费点（当前只有前两处真正读这位）：
    /// - Agent：chat 消息里的 `UserMultimodal`，无视觉时由 `NoVisionGuardDao` 降级；
    /// - Decision：小脑 state 里的视觉 part，`dao/cerebellum` 按本能力位决定
    ///   是否剥掉并留占位说明（换厂商只改那一处）；
    /// - Embedding：多模态**由厂商决定**（`DoubaoVision` 走 `/embeddings/multimodal`），
    ///   不走本配置位——这里可配是为了把「这个模型能吃图」这件事记在配置里，
    ///   供展示与后续图文混合检索接入；当前 `embed` 只收文本。
    ///
    /// Asr / Tts 不接收图像：输入是音频字节 / 文本。
    pub fn has_vision_input(&self) -> bool {
        matches!(
            self,
            ModelCapability::Agent | ModelCapability::Embedding | ModelCapability::Decision
        )
    }

    /// 该能力是否**需要** token 上下文窗口（`max_context_length` **必填**）
    ///
    /// 判据的唯一事实源：创建/更新 handler 的必填校验与快照导入校验都调本方法，
    /// 禁止各处自己写 `!is_embedding()`——那是两态推论，每次新增能力都会把
    /// 新能力静默归入「需要上下文窗口」，且编译不报错。
    ///
    /// 注意与 [`Self::has_context_window`] 的分工：那个是「能不能配」，这个是「必不必须」。
    ///
    /// - Agent / Decision：**必填**。该值是上下文压缩阈值的唯一来源，缺失会让
    ///   `ContextOverflowPolicy` 恒不命中、Agent 永不压缩。
    /// - Embedding：**可配但非必填**。它的 token 上限是真实存在的输入约束，
    ///   但存量配置没有这个字段，强制必填会在升级时把已跑通的向量模型判成残缺；
    ///   缺失时按「不设限/由服务端报错」保守处理。
    /// - Asr（耳朵）：不适用。实际上限是音频**时长**（如 ≤5 分钟 / ≤2GB）。
    /// - Tts（嘴巴）：不适用。上限是**字符数**（且为计费口径、非硬限制）。
    pub fn requires_context_window(&self) -> bool {
        matches!(self, ModelCapability::Agent | ModelCapability::Decision)
    }
}

/// 模型提供商的可选配置项（**只装「能力相关」的那些**）
///
/// 通用项（`name` / `model_name` / `api_key` / `base_url` / `description`）不进本枚举：
/// 每个能力都要填，没有矩阵可言。这里只回答「哪些能力下才有这个配置」，
/// 判据由 [`ModelCapability::supports_field`] 单点给出。
///
/// | 配置项 | Agent | Embedding | Decision | Asr | Tts |
/// |---|---|---|---|---|---|
/// | `ContextWindow` | ✅ | ✅ | ✅ | ❌ | ❌ |
/// | `AccessMode` | ✅ | ❌ | ❌ | ❌ | ❌ |
/// | `ApiFlavor` | ✅ | ❌ | ❌ | ❌ | ❌ |
/// | `SupportsVision` | ✅ | ✅ | ✅ | ❌ | ❌ |
/// | `ThinkingIntensity` | ✅ | ❌ | ❌ | ❌ | ❌ |
/// | `Voice` | ❌ | ❌ | ❌ | ❌ | ✅ |
///
/// 为什么是这几格（每条都能对着代码指出消费点）：
/// - `ContextWindow`：Token 上下文是 **Agent / Embedding / Decision 三者共有**的约束——
///   Agent 拿它算压缩阈值（`context_capacity_tokens`），Decision 拿它定小脑 prompt 预算，
///   Embedding 拿它标注**输入上限**（向量模型按 token 截断，超长报错或丢尾）。
///   Asr 的上限是音频**时长**、Tts 的是合成**字符数**，都不是 token。
/// - `AccessMode`：流式是 **chat SSE** 概念。Decision 走 systemone 单次响应、
///   Embedding 走 `/embeddings`、Asr/Tts 走音频 HTTP 收发，都没有 SSE 会话
///   （`resolve_access_mode` 只在 chat 协议被调用）。
/// - `ApiFlavor`：Responses / ChatCompletions 是 chat 报文变体。
/// - `SupportsVision`：图像通道有三条——Agent 的 chat 多模态消息、Embedding 的
///   多模态向量端点（`DoubaoVision` `/embeddings/multimodal`，由**厂商**选端点、
///   不读本配置位）、Decision 的 state 视觉 part（`dao/cerebellum` 按该能力位剥图并
///   留占位）。Asr/Tts 的输入是音频/文本，无图像。
/// - `ThinkingIntensity`：`reasoning` 只出现在 chat 请求体。
/// - `Voice`：TTS 合成参数；耳朵（Asr）没有音色概念。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderConfigField {
    /// 上下文窗口长度（`max_context_length` / `recommended_context_length`）
    ContextWindow,
    /// 下行调用访问模式（流式 / 非流式）
    AccessMode,
    /// chat 协议口味（Responses / ChatCompletions）
    ApiFlavor,
    /// 图像输入能力位
    SupportsVision,
    /// 思考强度（0–100）
    ThinkingIntensity,
    /// TTS 音色
    Voice,
}

impl ProviderConfigField {
    /// 全部配置项（矩阵遍历与真值表测试用；新增项在此追加）
    pub const ALL: &'static [ProviderConfigField] = &[
        ProviderConfigField::ContextWindow,
        ProviderConfigField::AccessMode,
        ProviderConfigField::ApiFlavor,
        ProviderConfigField::SupportsVision,
        ProviderConfigField::ThinkingIntensity,
        ProviderConfigField::Voice,
    ];

    /// 稳定标识（日志、测试断言用；**不进线上契约**，别当 serde 取值）
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderConfigField::ContextWindow => "context_window",
            ProviderConfigField::AccessMode => "access_mode",
            ProviderConfigField::ApiFlavor => "api_flavor",
            ProviderConfigField::SupportsVision => "supports_vision",
            ProviderConfigField::ThinkingIntensity => "thinking_intensity",
            ProviderConfigField::Voice => "voice",
        }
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
        // Embedding **可配但非必填**：向量模型有 token 输入上限，但存量配置没有
        // 这个字段，强制必填会把已跑通的向量模型判成残缺。
        assert!(
            !ModelCapability::Embedding.requires_context_window(),
            "Embedding 的上下文窗口是可选配置，不得纳入必填"
        );
        // 但「可配」必须为真，否则表单上看不到 max/recommended 上下文输入框
        assert!(
            ModelCapability::Embedding.has_context_window(),
            "Embedding 同样受 token 输入上限约束，必须可配上下文窗口"
        );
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

    /// 「必填」必须是「可配」的子集：前者是后者的收紧，不能反过来。
    /// 否则表单不渲染输入框、后端却要求必填 —— 用户永远填不完。
    #[test]
    fn requires_context_window_is_subset_of_has_context_window() {
        for cap in [
            ModelCapability::Agent,
            ModelCapability::Embedding,
            ModelCapability::Decision,
            ModelCapability::Asr,
            ModelCapability::Tts,
        ] {
            assert!(
                !cap.requires_context_window() || cap.has_context_window(),
                "{cap} 被判必填却不可配，表单无法完成填写"
            );
        }
    }

    /// 视觉通道：Agent（chat 多模态）、Embedding（多模态向量）、Decision（state 视觉 part）
    /// 三者都收图像；视听能力（Asr/Tts）不收。
    #[test]
    fn vision_input_covers_agent_embedding_decision() {
        for cap in [
            ModelCapability::Agent,
            ModelCapability::Embedding,
            ModelCapability::Decision,
        ] {
            assert!(
                cap.has_vision_input(),
                "{cap} 接收图像输入，必须可配 supports_vision"
            );
        }
        for cap in [ModelCapability::Asr, ModelCapability::Tts] {
            assert!(
                !cap.has_vision_input(),
                "{cap} 不接收图像，不得暴露 vision 开关"
            );
        }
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
mod config_field_matrix_tests {
    use super::*;

    /// 配置项 × 能力真值表：一行一个配置项，逐格断言。
    ///
    /// 锁这张表而不是只锁个别格子：漏一格就会让某个能力**看不到自己该有的配置**
    /// （或看到不该有的），且编译不报错——正是本轮要消灭的那类静默漂移。
    #[test]
    fn config_field_matrix_is_exact() {
        use ModelCapability::{Agent, Asr, Decision, Embedding, Tts};
        use ProviderConfigField::*;

        // (配置项, [Agent, Embedding, Decision, Asr, Tts])
        let table: [(ProviderConfigField, [bool; 5]); 6] = [
            (ContextWindow, [true, true, true, false, false]),
            (AccessMode, [true, false, false, false, false]),
            (ApiFlavor, [true, false, false, false, false]),
            (SupportsVision, [true, true, true, false, false]),
            (ThinkingIntensity, [true, false, false, false, false]),
            (Voice, [false, false, false, false, true]),
        ];
        let caps = [Agent, Embedding, Decision, Asr, Tts];

        for (field, expect) in table {
            for (cap, want) in caps.iter().zip(expect) {
                assert_eq!(
                    cap.supports_field(field),
                    want,
                    "{} × {} 判据不符真值表（期望 {want}）",
                    cap,
                    field.as_str()
                );
            }
        }
    }

    /// 通用项不进矩阵：每个能力都必须接受这四项，故它们没有对应枚举值。
    #[test]
    fn all_fields_are_covered_by_every_capability_check() {
        // ALL 必须覆盖真值表的每一行（否则新增了枚举值却忘了定义判据）
        assert_eq!(ProviderConfigField::ALL.len(), 6);
        for field in ProviderConfigField::ALL.iter().copied() {
            for cap in [
                ModelCapability::Agent,
                ModelCapability::Embedding,
                ModelCapability::Decision,
                ModelCapability::Asr,
                ModelCapability::Tts,
            ] {
                // 调用不得 panic 且结果是确定的布尔（矩阵外的项应为 false）
                let _ = cap.supports_field(field);
            }
        }
    }

    /// 关键回归：语音能力不得再被负面判据（`!is_embedding()`）误伤，
    /// 也不得反向获得 chat 专属配置。
    #[test]
    fn voice_capabilities_only_get_their_own_field() {
        use ProviderConfigField::*;
        for cap in [ModelCapability::Asr, ModelCapability::Tts] {
            assert!(!cap.supports_field(ContextWindow), "{cap} 无 token 上下文");
            assert!(!cap.supports_field(AccessMode), "{cap} 无 SSE 会话");
            assert!(!cap.supports_field(ApiFlavor));
            assert!(!cap.supports_field(SupportsVision));
            assert!(!cap.supports_field(ThinkingIntensity));
        }
        assert!(
            !ModelCapability::Asr.supports_field(Voice),
            "耳朵没有音色概念"
        );
        assert!(ModelCapability::Tts.supports_field(Voice));
    }
}
