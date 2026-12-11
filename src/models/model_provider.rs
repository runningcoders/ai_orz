//! 模型提供商实体

use crate::pkg::request_context::{EnrichContext, RequestContextBuilder};
use common::enums::{
    AudioProtocol, ChatApiFlavor, ModelAccessMode, ModelCapability, ModelProviderStatus,
    ProviderType, ThinkingIntensity,
};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use std::fmt;

/// 模型提供商配置（JSON 存储）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelProviderConfig {
    /// 上下文窗口长度（模型支持的最大 token 数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（建议的工作上下文上限，优先作为压缩触发阈值）
    ///
    /// 未设置时按 `max_context_length * 60%` 自动计算。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
    /// 最大输出 token 数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i32>,
    /// 默认温度值 (0.0 - 2.0)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_default: Option<f32>,
    /// 每分钟请求数限制
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpm_limit: Option<i32>,
    /// 每分钟 token 数限制
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tpm_limit: Option<i32>,
    /// 每日配额（token 或 请求数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_quota: Option<i64>,
    /// 下行调用访问模式（方案②：stream=流式 SSE / non_stream=非流式一次性响应）
    ///
    /// None=未配置（生效时等价 Stream，保持存量行为）；存量 config JSON 缺字段
    /// 自动兼容，无 migration。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<ModelAccessMode>,
    /// 请求超时（毫秒）。目前仅 Jev/System One 小脑 client 消费：
    /// 缺省时走 client 内建默认超时兜底（一期 dao/cerebellum 常量）。
    /// None=未配置；存量 config JSON 缺字段自动兼容，无 migration。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// 是否支持图像输入（vision 能力位，批5：UI 开关收编）
    ///
    /// 语义：chat 推理端点与决策（System One）端点能否接收图像（OpenAI vision
    /// content parts）。两条链路共用这一能力位：Cortex 未开启时把多模态消息降级为
    /// 文本占位，小脑未开启时把 `state` 里的视觉 part 剥掉并留占位说明。
    /// None=false（保守降级，保持批4 存量行为）；存量 config JSON 缺字段
    /// 自动兼容，零迁移。**与 provider_type 相互独立**（含 DoubaoVision——
    /// 批4 已裁定其语义=多模态 embedding 端点≠chat vision 能力位，UI 开关
    /// 不以其作判定源）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// Chat 协议口味（chat_completions=传统 /chat/completions；responses=Responses API）
    ///
    /// **与 provider_type 相互独立**（同 supports_vision 的裁定）：provider_type
    /// 回答「哪家厂商」，api_flavor 回答「哪种 wire 协议」。同一厂商可能两种协议
    /// 都提供（OpenAI 自家即如此），故协议不可编码进 ProviderType 枚举。
    ///
    /// None=未配置（生效时等价 ChatCompletions，保持存量行为）；存量 config JSON
    /// 缺字段自动兼容，无 migration。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_flavor: Option<ChatApiFlavor>,
    /// 默认思考强度（0–100 分，**兼任能力开关**）
    ///
    /// `None` = 未配置：请求体**完全不下发** reasoning_effort / reasoning 字段，
    /// 保持存量行为；此时 Agent 覆盖值与场景偏移均不生效（能力开关优先）。
    /// 非 None 时作为基准分数，再叠加 Agent 覆盖与场景偏移，请求下游前按
    /// 下游支持的形式转换（完整六档 minimal/low/medium/high/xhigh/max）。
    ///
    /// 只应对支持该字段的端点配置；不支持的网关保持 None，否则会被拒收。
    ///
    /// 存量 config JSON 缺字段自动兼容，无 migration。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_intensity: Option<ThinkingIntensity>,
    /// 出站协议（**跨能力**的 wire 协议维度；与 provider_type 正交）
    ///
    /// 语义：这条 provider 的请求按哪一族报文形状发出去。
    /// - `openai_compatible`：`{base}/chat/completions` / `/responses` / `/embeddings`
    /// - `dashscope_native`：`{base}/api/v1/services/...`（语音 / 图像 / 视频生成）
    ///
    /// # 为什么必须是显式配置项
    ///
    /// 同一个 host 上两套口径**不可混拼**（红线 1：协议差异不许靠 base_url 字符串猜）。
    /// 2026-12-11 真实端点实测：把 `/compatible-mode/v1` 当 base 再拼
    /// `/api/v1/services/aigc/multimodal-generation/generation`，下游回 HTTP 400
    /// **空体 `{}`**，不指向任何根因。
    ///
    /// # 缺省行为（红线 2：不许静默落兼容）
    ///
    /// `None` **不**等价于任一协议。消费方必须调
    /// [`Self::resolve_protocol`] 按**能力**取默认值：
    ///
    /// | 能力 | `None` 时的生效协议 | 为什么 |
    /// |---|---|---|
    /// | Agent / Embedding / Decision | `OpenAiCompatible` | 三者历史上只有这一族，`None` 是真实存量形态 |
    /// | Asr / Tts | **`Err`**（`ConfigInvalid`） | 语音存量记录也必须有显式协议：默认成兼容族会把请求打到错误路径族，而下游只回空体 400 |
    ///
    /// 换言之：**对话/向量/决策的缺省是「沿用已成立的历史事实」，语音的缺省是硬失败**。
    /// 这不是「按能力猜协议」（那样又回到字符串猜的形态），而是「哪些能力在引入本字段
    /// 之前事实上只有一种协议」这一可核对的历史前提。
    ///
    /// 存量 config JSON 缺字段自动兼容，无 migration（同 `timeout_ms` / `voice` 先例）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AudioProtocol>,
    /// TTS 音色（仅 Tts 能力消费；ASR / Agent / Embedding / Decision 忽略此字段）
    ///
    /// 语义：语音合成使用的音色标识，随请求体 `input.voice` 下发（下游必填）。
    /// **与 model_name 的版本系必须匹配**：3.0 系模型配 3.0 系音色列表、3.1 系配
    /// 3.1 系，跨系不通用。平台不复制一份音色清单（清单在服务端，复制=漂移），
    /// 故本字段只做透传，不做取值校验。
    ///
    /// None=未配置（adapter 尚未实现，本期只补配置位）；存量 config JSON 缺字段
    /// 自动兼容，无 migration（同 `timeout_ms` / `supports_vision` 先例）。
    ///
    /// 本期**只加这一个**语音字段：`format` / `sample_rate` / `max_input_seconds`
    /// 等一律不加——adapter 还没写，加了就是没人读的配置（反过度工程）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

impl ModelProviderConfig {
    /// 解析下行调用访问模式（方案 §2.3 口径）：字段缺省 → Stream（保持存量行为）
    pub fn access_mode_or_default(&self) -> ModelAccessMode {
        self.access_mode.unwrap_or(ModelAccessMode::Stream)
    }

    /// 解析 vision 能力位（批5 口径）：字段缺省 → false（保守降级，保持存量行为）
    pub fn supports_vision_or_default(&self) -> bool {
        self.supports_vision.unwrap_or(false)
    }

    /// 解析 chat 协议口味：字段缺省 → Responses（平台主线协议）
    ///
    /// 未提供 `/responses` 端点的自建/老旧网关由用户显式配 `"chat_completions"`
    /// 回退；**不做按 provider_type 的特判**（厂商 × 协议是正交两维）。
    pub fn api_flavor_or_default(&self) -> ChatApiFlavor {
        self.api_flavor.unwrap_or(ChatApiFlavor::Responses)
    }

    /// 解析出站协议（**唯一取值入口**，禁止各处自己 `unwrap_or`）
    ///
    /// `provider_capability` 决定「`None` 时怎么办」，见字段文档的映射表。
    /// 语音（Asr / Tts）缺协议返回 `Err`——这是**可判定的行为**，不是静默兜底。
    ///
    /// 返回值同时带上「是显式配置还是能力默认」，让调用方能区分
    /// 「用户选了兼容族」与「历史记录本来就只有兼容族」——两者行为相同，
    /// 但排障时是完全不同的结论（前者是选择，后者是缺省）。
    pub fn resolve_protocol(
        &self,
        provider_capability: ModelCapability,
    ) -> std::result::Result<AudioProtocol, String> {
        if let Some(protocol) = self.protocol {
            return Ok(protocol);
        }
        if provider_capability.requires_explicit_protocol() {
            return Err(format!(
                "{provider_capability} 能力必须显式配置 config.protocol：\
                 该能力的端点族不唯一（兼容族 / 原生族），\
                 缺省猜测会把请求打到错误路径族而下游只回空体 400"
            ));
        }
        Ok(AudioProtocol::OpenAiCompatible)
    }

    /// 上下文**容量上限**的唯一取值入口：`recommended_context_length` >
    /// `max_context_length × 60%` > `None`（未配置）。
    ///
    /// 三处共用这一条链（禁止各算一遍导致漂移）：上下文压缩阈值
    /// （`think_loop::context_overflow_threshold`）、由它派生的记忆索引块预算、
    /// 以及需要「按模型容量」估输入预算的决策点（如 `chain_reply`）。
    ///
    /// ⚠️ 返回的是**容量上限**，不是「本次可用预算」——需要时延/成本约束的调用方
    /// 必须再与自己的上限取小。`chain_reply` 已按 AMan 2026-11-11 终裁取消时延轴
    /// （容量即预算，未配置则不裁），此处不再声称「按容量拉满必然超时」。
    pub fn recommended_context_length_tokens(&self) -> Option<u64> {
        // 本处是**容量** 0.6 的唯一实现：`legacy_settle/pending.rs` 的沉淀批预算
        // 曾自己重写一遍同样的取值链（「推荐值 > max × 60%」），已收敛到本方法，
        // 那里只保留自己的「批占比 40% + 8 万封顶」——同一语义两处出现 = 漂移。
        const CAPACITY_RATIO: f64 = 0.6;
        if let Some(rec) = self.recommended_context_length
            && rec > 0
        {
            return Some(rec as u64);
        }
        self.max_context_length
            .filter(|&v| v > 0)
            .map(|v| (v as f64 * CAPACITY_RATIO) as u64)
    }

    /// 上下文容量的**两层夹逼**：`min(推荐值, 最大长度)`（未配置 ⇒ `None`）
    ///
    /// 推荐值是裁剪基准（软目标），最大长度是唯一硬顶；推荐值虚高或配置写反时
    /// 按最大长度封顶，否则请求会被 provider 直接拒绝。小脑各场景的预算都从这里
    /// 取容量，再按各自份额分配，禁止在场景侧拍固定字符 / token 数。
    pub fn context_capacity_tokens(&self) -> Option<u64> {
        let soft = self.recommended_context_length_tokens()?;
        Some(match self.max_context_length.filter(|&v| v > 0) {
            Some(hard) => soft.min(hard as u64),
            None => soft,
        })
    }
}

/// 模型提供商持久化对象
///
/// 对应 SQL 建表语句：`migrations/20260420000000_initial.sql`
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ModelProviderPo {
    pub id: String,
    pub name: String,
    pub provider_type: ProviderType,
    pub model_name: String,
    pub capability: ModelCapability,
    pub api_key: String,
    pub base_url: Option<String>,
    pub description: Option<String>,
    pub config: String, // JSON 存储配置
    pub status: ModelProviderStatus,
    pub created_by: String,
    pub modified_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 模型提供商业务对象
///
/// 只包含持久化配置，不包含 Cortex，Cortex 由 Brain 持有
#[derive(Clone)]
pub struct ModelProvider {
    pub po: ModelProviderPo,
    /// ✅ 模型调用统计（可选）
    /// - 普通查询返回：None
    /// - with_model_call_stats=true 时返回：Some(ModelCallStats)
    pub stats: Option<common::models::ModelCallStats>,
}

impl fmt::Debug for ModelProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelProvider")
            .field("po", &self.po)
            .field("stats", &self.stats)
            .finish()
    }
}

impl ModelProvider {
    /// 创建新的 ModelProvider
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        provider_type: ProviderType,
        capability: ModelCapability,
        model_name: String,
        api_key: String,
        base_url: Option<String>,
        description: Option<String>,
        creator: String,
    ) -> Self {
        Self {
            po: ModelProviderPo::new(
                name,
                provider_type,
                capability,
                model_name,
                api_key,
                base_url,
                description,
                creator,
            ),
            stats: None,
        }
    }

    /// 从 PO 创建业务对象
    pub fn from_po(po: ModelProviderPo) -> Self {
        Self { po, stats: None }
    }

    /// 获取 ID
    pub fn id(&self) -> &str {
        self.po.id.as_str()
    }

    /// 获取名称
    pub fn name(&self) -> &str {
        self.po.name.as_str()
    }

    /// 获取模型名称
    pub fn model_name(&self) -> &str {
        self.po.model_name.as_str()
    }

    /// 获取模型能力类型
    pub fn capability(&self) -> ModelCapability {
        self.po.capability
    }

    /// 获取 API Key
    pub fn api_key(&self) -> &str {
        self.po.api_key.as_str()
    }

    /// 更新时间戳
    pub fn touch(&mut self, modifier: &str) {
        self.po.modified_by = modifier.to_string();
        self.po.updated_at = common::constants::utils::current_timestamp_ms();
    }
}

impl ModelProviderPo {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        provider_type: ProviderType,
        capability: ModelCapability,
        model_name: String,
        api_key: String,
        base_url: Option<String>,
        description: Option<String>,
        creator: String,
    ) -> Self {
        Self {
            id: generate_id(),
            name,
            provider_type,
            model_name,
            capability,
            api_key,
            base_url: base_url
                .map(|s| if s.is_empty() { None } else { Some(s) })
                .unwrap_or_default(),
            description: description
                .map(|s| if s.is_empty() { None } else { Some(s) })
                .unwrap_or_default(),
            config: "{}".to_string(),
            status: ModelProviderStatus::Normal,
            created_by: creator.clone(),
            modified_by: creator,
            created_at: common::constants::utils::current_timestamp_ms(),
            updated_at: common::constants::utils::current_timestamp_ms(),
        }
    }

    /// 解析配置为 ModelProviderConfig 对象
    pub fn config(&self) -> ModelProviderConfig {
        serde_json::from_str(&self.config).unwrap_or_default()
    }

    /// 更新配置（完整替换）
    pub fn set_config(&mut self, config: &ModelProviderConfig) {
        self.config = serde_json::to_string(config).unwrap_or_else(|_| "{}".to_string());
    }

    /// 更新部分配置字段
    pub fn update_config<F>(&mut self, f: F)
    where
        F: FnOnce(&mut ModelProviderConfig),
    {
        let mut config = self.config();
        f(&mut config);
        self.set_config(&config);
    }
}

/// Model Provider ID 统一为 UUIDv7 simple（无横杠）。
fn generate_id() -> String {
    common::new_id!(ModelProvider)
}

impl crate::pkg::request_context::EnrichContext for ModelProviderPo {
    fn enrich(
        &self,
        builder: crate::pkg::request_context::RequestContextBuilder,
    ) -> crate::pkg::request_context::RequestContextBuilder {
        builder
            .model_provider_id(self.id.clone())
            .model_name(self.model_name.clone())
    }
}

impl EnrichContext for ModelProvider {
    fn enrich(&self, builder: RequestContextBuilder) -> RequestContextBuilder {
        self.po.enrich(builder)
    }
}

#[cfg(test)]
mod access_mode_config_tests {
    use super::*;

    /// 存量 config JSON（无 access_mode 字段）必须零变化兼容（方案②：无 migration）
    #[test]
    fn legacy_config_without_access_mode_deserializes_to_default_stream() {
        let cfg: ModelProviderConfig =
            serde_json::from_str(r#"{"max_context_length":128000}"#).expect("legacy config");
        assert_eq!(cfg.max_context_length, Some(128_000));
        assert_eq!(cfg.access_mode, None);
        assert_eq!(cfg.access_mode_or_default(), ModelAccessMode::Stream);
    }

    /// access_mode 仅在已设置时序列化；取值为 serde snake_case 契约值
    #[test]
    fn access_mode_roundtrips_with_snake_case_value() {
        let empty = ModelProviderConfig::default();
        assert!(
            !serde_json::to_string(&empty)
                .unwrap()
                .contains("access_mode"),
            "未设置时不得序列化 access_mode 字段"
        );

        let cfg = ModelProviderConfig {
            access_mode: Some(ModelAccessMode::NonStream),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("non_stream"), "json: {json}");
        let back: ModelProviderConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.access_mode, Some(ModelAccessMode::NonStream));
    }

    /// 批5：存量 config JSON（无 supports_vision 字段）反序列化 → None，语义等价 false
    #[test]
    fn legacy_config_without_supports_vision_defaults_to_false() {
        let cfg: ModelProviderConfig =
            serde_json::from_str(r#"{"max_context_length":128000}"#).expect("legacy config");
        assert_eq!(cfg.supports_vision, None);
        assert!(
            !cfg.supports_vision_or_default(),
            "缺省 None 语义必须等价 false（保守降级）"
        );
    }

    /// 批5：supports_vision 仅在已设置时序列化；true/false roundtrip 保形
    #[test]
    fn supports_vision_roundtrips_and_none_is_not_serialized() {
        let empty = ModelProviderConfig::default();
        assert!(
            !serde_json::to_string(&empty)
                .unwrap()
                .contains("supports_vision"),
            "未设置时不得序列化 supports_vision 字段"
        );

        for value in [true, false] {
            let cfg = ModelProviderConfig {
                supports_vision: Some(value),
                ..Default::default()
            };
            let json = serde_json::to_string(&cfg).unwrap();
            let back: ModelProviderConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(back.supports_vision, Some(value));
            assert_eq!(back.supports_vision_or_default(), value);
        }
    }

    /// 存量 config JSON（无 api_flavor 字段）→ None，语义等价 Responses（主线协议）。
    ///
    /// 与上面 `supports_vision` 的「缺省=保守降级 false」相反：协议缺省取**能力更强**
    /// 的一侧，因为 Responses 是主线（MCP / 知识库 / 联网搜索 / 缓存仅此协议提供），
    /// 且主流实现均已覆盖。存量记录无需 migration，缺省即切换。
    #[test]
    fn legacy_config_without_api_flavor_defaults_to_responses() {
        let cfg: ModelProviderConfig =
            serde_json::from_str(r#"{"max_context_length":128000}"#).expect("legacy config");
        assert_eq!(cfg.api_flavor, None);
        assert_eq!(cfg.api_flavor_or_default(), ChatApiFlavor::Responses);
    }

    /// 显式 `chat_completions` 必须能覆盖缺省（自建/老旧网关的回退路径可用），
    /// 且未设置时不得序列化（存量 JSON 零污染）
    #[test]
    fn explicit_chat_completions_overrides_default() {
        let empty = ModelProviderConfig::default();
        assert!(
            !serde_json::to_string(&empty)
                .unwrap()
                .contains("api_flavor"),
            "未设置时不得序列化 api_flavor 字段"
        );

        let cfg = ModelProviderConfig {
            api_flavor: Some(ChatApiFlavor::ChatCompletions),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("chat_completions"), "json: {json}");
        let back: ModelProviderConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.api_flavor, Some(ChatApiFlavor::ChatCompletions));
        assert_eq!(back.api_flavor_or_default(), ChatApiFlavor::ChatCompletions);
    }

    /// 存量 config JSON（无 thinking_intensity 字段）→ None = 能力开关关闭（保持现状不下发）
    #[test]
    fn legacy_config_without_thinking_intensity_stays_disabled() {
        let cfg: ModelProviderConfig =
            serde_json::from_str(r#"{"max_context_length":128000}"#).expect("legacy config");
        assert_eq!(cfg.thinking_intensity, None);
    }

    /// 语音五官（P0a）：voice 未设置时不得序列化（存量 JSON 零污染），
    /// 设置后 serde 往返相等
    #[test]
    fn voice_none_is_not_serialized_and_some_roundtrips() {
        // None：key 完全不出现在 JSON 里
        let empty = ModelProviderConfig::default();
        let json = serde_json::to_string(&empty).unwrap();
        assert!(
            !json.contains("voice"),
            "未设置时不得序列化 voice 字段，实际：{json}"
        );

        // Some：往返相等
        for voice in ["Cherry", "longxiaochun_v2"] {
            let cfg = ModelProviderConfig {
                voice: Some(voice.to_string()),
                ..Default::default()
            };
            let json = serde_json::to_string(&cfg).unwrap();
            assert!(json.contains("\"voice\""), "json: {json}");
            let back: ModelProviderConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(back.voice.as_deref(), Some(voice));
        }
    }

    /// 语音五官（P0a）：存量 config JSON（无 voice 字段）反序列化零变化兼容
    #[test]
    fn legacy_config_without_voice_deserializes_to_none() {
        let cfg: ModelProviderConfig =
            serde_json::from_str(r#"{"max_context_length":128000}"#).expect("legacy config");
        assert_eq!(cfg.voice, None);
        assert_eq!(cfg.max_context_length, Some(128_000));
    }

    /// thinking_intensity 仅在已设置时序列化，且 roundtrip 按分数保形
    #[test]
    fn thinking_intensity_roundtrips_and_none_is_not_serialized() {
        let empty = ModelProviderConfig::default();
        assert!(
            !serde_json::to_string(&empty)
                .unwrap()
                .contains("thinking_intensity"),
            "未设置时不得序列化 thinking_intensity 字段"
        );

        let cfg = ModelProviderConfig {
            thinking_intensity: Some(ThinkingIntensity::MAX),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"thinking_intensity\":100"), "json: {json}");
        let back: ModelProviderConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.thinking_intensity, Some(ThinkingIntensity::MAX));
    }
}

#[cfg(test)]
mod recommended_context_length_tests {
    use super::*;

    #[test]
    fn recommended_wins_over_ratio() {
        let cfg = ModelProviderConfig {
            max_context_length: Some(128_000),
            recommended_context_length: Some(64_000),
            ..Default::default()
        };
        assert_eq!(cfg.recommended_context_length_tokens(), Some(64_000));
    }

    #[test]
    fn falls_back_to_sixty_percent_of_max() {
        let cfg = ModelProviderConfig {
            max_context_length: Some(128_000),
            ..Default::default()
        };
        assert_eq!(cfg.recommended_context_length_tokens(), Some(76_800));
    }

    #[test]
    fn zero_or_missing_config_yields_none() {
        assert_eq!(
            ModelProviderConfig::default().recommended_context_length_tokens(),
            None
        );
        let cfg = ModelProviderConfig {
            max_context_length: Some(0),
            recommended_context_length: Some(0),
            ..Default::default()
        };
        assert_eq!(cfg.recommended_context_length_tokens(), None);
    }
}
