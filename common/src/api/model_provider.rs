//! Model Provider related API request/response DTOs - shared between backend and frontend

use crate::api::PaginationParams;
use crate::enums::{
    AudioProtocol, ChatApiFlavor, ModelAccessMode, ModelCapability, ModelProviderStatus,
    ProviderType, ThinkingIntensity,
};
use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Create Model Provider request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct CreateModelProviderRequest {
    /// Provider name
    pub name: String,
    /// Provider type
    pub provider_type: ProviderType,
    /// Model capability (0=Agent 对话/思考, 1=Embedding 向量, 2=Decision 小脑决策, 3=Asr 语音识别, 4=Tts 语音合成)
    pub capability: ModelCapability,
    /// Model name
    pub model_name: String,
    /// API Key
    pub api_key: String,
    /// 模型服务根地址（如 `https://<你的网关域名>/v1`）
    ///
    /// **必填**（`ProviderType::FastEmbed` 纯本地嵌入除外）：不同付费渠道/代理
    /// 网关的域名不同（path 后缀通用、域名不可猜），后端不内置任何默认域名兜底，
    /// 缺省会导致出站请求无地址可用而被拒绝。
    pub base_url: Option<String>,
    /// Description
    pub description: Option<String>,
    /// 上下文窗口长度（模型支持的最大 token 数）
    ///
    /// 用于运行时上下文压缩检测的基准值。**Agent / Decision 模型必填**
    /// （判据唯一事实源＝`ModelCapability::requires_context_window()`）——
    /// 缺失时压缩阈值无从计算，`ContextOverflowPolicy` 会退化为 threshold=0
    /// （恒不命中），Agent 将永远不会因上下文过长而压缩，只能撑到模型报错。
    /// Embedding 与语音模型（Asr / Tts）无 token 上下文窗口，可不填。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（建议的工作上下文上限，优先作为压缩触发阈值）
    ///
    /// 选填：未设置时按 `max_context_length * 60%` 自动计算。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
    /// 调用下游网关的访问模式（选填；缺省 Stream = 平台现状）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<ModelAccessMode>,
    /// 是否支持图像输入（vision 能力位，批5 UI 开关）
    ///
    /// 选填：缺省 false（保守降级）。与 provider_type 相互独立（DoubaoVision
    /// 系多模态 embedding 端点，不作判定源）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// chat 协议口味：Responses（主线）/ ChatCompletions（回退）
    ///
    /// 选填：缺省 Responses（与 `ChatApiFlavor::default()` 同语义，见枚举定义）。
    /// 自建网关 / 老旧 OpenAI 兼容层无 `/responses` 端点时显式传
    /// `"chat_completions"` 回退。**不做按 provider_type 的特判。**
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_flavor: Option<ChatApiFlavor>,
    /// 默认思考强度（0–100 分，选填；None = 不启用该字段）
    ///
    /// **兼任能力开关**：None 时请求体完全不下发 reasoning_effort /
    /// reasoning 字段（保持存量行为），Agent 覆盖与场景偏移均不生效。
    /// 只应对支持该字段的端点配置；具体下发值由平台按下游支持形式转换。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_intensity: Option<ThinkingIntensity>,
    /// 出站协议（跨能力的 wire 协议维度，与 provider_type 正交）
    ///
    /// 选填，但 **Asr / Tts 必须显式提供**：这两族端点不唯一（兼容族 / 原生族），
    /// 缺省猜测会打到错误路径族而下游只回 HTTP 400 空体 `{}`（2026-12-11 实测）。
    /// Agent / Embedding / Decision 缺省等价 `openai_compatible`（其历史唯一形态）。
    ///
    /// 取值：`"openai_compatible"` / `"dashscope_native"`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AudioProtocol>,
    /// 音色标识（仅 Tts 能力使用，如 `Cherry`；由下游 TTS 服务定义）
    ///
    /// 选填：缺省时不落 config，运行时按下游默认音色。仅 Tts 有意义，
    /// 单值 varchar，无 migration。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

/// Create Model Provider response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreateModelProviderResponse {
    /// Provider ID
    pub id: String,
    /// Provider name
    pub name: String,
    /// Provider type
    pub provider_type: ProviderType,
    /// Model name
    pub model_name: String,
    /// Description
    pub description: Option<String>,
    /// Created timestamp
    pub created_at: i64,
    /// 创建后的状态（0=已删除 1=启用 2=未启用 — embedding 已有启用者时创建为 2）
    pub status: i32,
    /// 本次操作触发的向量重建任务 ID（仅 Embedding 且即时生效时返回，None 表示未触发）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuild_task_id: Option<String>,
    /// 上下文窗口长度（模型支持的最大 token 数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（建议的工作上下文上限，优先作为压缩触发阈值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
}

/// Model Provider list item response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelProviderListItem {
    /// Provider ID
    pub id: String,
    /// Provider name
    pub name: String,
    /// Provider type
    pub provider_type: ProviderType,
    /// Model capability (0=Agent 对话/思考, 1=Embedding 向量, 2=Decision 小脑决策, 3=Asr 语音识别, 4=Tts 语音合成)
    pub capability: ModelCapability,
    /// Model name
    pub model_name: String,
    /// Description
    pub description: Option<String>,
    /// Provider status (0=deleted, 1=normal)
    pub status: i32,
    /// Created timestamp
    pub created_at: i64,
    /// 下行调用访问模式（后端解析 config，缺省 Stream，恒返回）
    pub access_mode: ModelAccessMode,
    /// 是否支持图像输入（后端解析 config，缺省 false，恒返回）
    pub supports_vision: bool,
    /// chat 协议口味（后端解析 config，缺省 Responses，恒返回）
    pub api_flavor: ChatApiFlavor,
    /// 默认思考强度（0–100 分，后端读取 config；None = 未配置，不启用该字段）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_intensity: Option<ThinkingIntensity>,
    /// 出站协议（后端读取 config + capability；**显式配置值**，None = 未配置）
    ///
    /// 注意这里回显的是「配置里写了什么」，不是「生效值」：生效值为 None 时
    /// 按 capability 派生（语音派生即配置错误）。两者分开回显，前端才能区分
    /// 「用户没配」与「配了兼容族」——合成一个字段会把这两种情况抹平。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AudioProtocol>,
}

/// Get Model Provider request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetModelProviderRequest {
    /// Provider ID
    #[param(source = "path")]
    pub id: String,
    /// 是否附带模型调用统计
    #[param(source = "query")]
    pub with_model_call_stats: Option<bool>,
    /// 统计时间范围起始（毫秒），需与 end_time 配对使用
    #[param(source = "query")]
    pub stats_start_time: Option<i64>,
    /// 统计时间范围结束（毫秒），需与 start_time 配对使用
    #[param(source = "query")]
    pub stats_end_time: Option<i64>,
    /// 统计时序查询粒度：Minutely / Hourly / Daily（大小写不敏感）
    ///
    /// 须与 `stats_start_time` / `stats_end_time` 的窗口匹配：窄窗口配粗粒度只会得到
    /// 1 个点（如最近 60 分钟配 `Daily`）。取值不在白名单内会被静默忽略并退回 `Daily`；
    /// 粒度对窗口而言过细时，后端会按桶数上限自动收敛到更粗的档位。
    #[param(source = "query")]
    pub stats_interval: Option<String>,
}

/// Get Model Provider response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GetModelProviderResponse {
    /// Provider ID
    pub id: String,
    /// Provider name
    pub name: String,
    /// Provider type
    pub provider_type: ProviderType,
    /// Model capability (0=Agent 对话/思考, 1=Embedding 向量, 2=Decision 小脑决策, 3=Asr 语音识别, 4=Tts 语音合成)
    pub capability: ModelCapability,
    /// Model name
    pub model_name: String,
    /// Custom Base URL
    pub base_url: Option<String>,
    /// Description
    pub description: Option<String>,
    /// Provider status (0=deleted, 1=normal)
    pub status: i32,
    /// Created timestamp
    pub created_at: i64,
    /// Updated timestamp
    pub updated_at: i64,
    /// 上下文窗口长度（模型支持的最大 token 数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（建议的工作上下文上限，优先作为压缩触发阈值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
    /// 模型调用统计（可选）
    pub stats: Option<crate::models::ModelCallStats>,
    /// 下行调用访问模式（后端解析 config，缺省 Stream，恒返回）
    pub access_mode: ModelAccessMode,
    /// 是否支持图像输入（后端解析 config，缺省 false，恒返回）
    pub supports_vision: bool,
    /// chat 协议口味（后端解析 config，缺省 Responses，恒返回）
    pub api_flavor: ChatApiFlavor,
    /// 默认思考强度（0–100 分，后端读取 config；None = 未配置，不启用该字段）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_intensity: Option<ThinkingIntensity>,
    /// 出站协议（后端读取 config；None = 配置里未写，见 Create 侧说明）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AudioProtocol>,
    /// 音色标识（后端读取 config；None = 未配置）
    ///
    /// 仅 Tts 能力有意义；取值由下游 TTS 服务定义，平台只透传不校验。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

/// Update Model Provider request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct UpdateModelProviderRequest {
    /// Provider ID
    #[param(source = "path")]
    pub id: String,

    /// New provider name
    pub name: Option<String>,
    /// New provider type
    pub provider_type: Option<ProviderType>,
    /// New model name
    pub model_name: Option<String>,
    /// New API Key
    pub api_key: Option<String>,
    /// New custom Base URL
    ///
    /// 不允许清空（`ProviderType::FastEmbed` 除外）：后端已无默认域名兜底，
    /// 空值会让该 provider 的所有出站请求在运行时失败。
    pub base_url: Option<String>,
    /// New description
    pub description: Option<String>,
    /// New status (0=deleted/disabled, 1=normal/enabled)
    pub status: Option<i32>,
    /// 上下文窗口长度（模型支持的最大 token 数）
    ///
    /// None 表示不修改；传入 0 表示清除配置——**Agent / Decision 模型不允许清除**
    /// （原因同创建：清除后压缩阈值退化为 0，压缩机制失效），会被拒绝。
    /// 判据同创建侧，唯一事实源＝`ModelCapability::requires_context_window()`；
    /// Embedding 与语音模型（Asr / Tts）无 token 上下文窗口，允许清除。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（建议的工作上下文上限，优先作为压缩触发阈值）
    ///
    /// None 表示不修改；传入 0 表示清除配置（回退到 max_context_length * 60%）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
    /// 调用下游网关的访问模式
    ///
    /// None 表示不变更（Update 无清除语义；如需回退 stream，显式传 `"stream"`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<ModelAccessMode>,
    /// 是否支持图像输入（vision 能力位，批5 UI 开关）
    ///
    /// None 表示不变更（partial update 语义沿 access_mode 先例）；编辑 UI
    /// 恒传当前选值，无 None 分支歧义。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// chat 协议口味
    ///
    /// None 表示不变更（partial update 语义沿 access_mode 先例）；编辑 UI 恒传
    /// 当前选值。回退到传统协议需显式传 `"chat_completions"`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_flavor: Option<ChatApiFlavor>,
    /// 默认思考强度（0–100 分，**整体替换**：None = 不启用）
    ///
    /// 与其他字段的 partial update 不同：本字段允许清空（回退到「不下发」的
    /// 存量行为），编辑 UI 恒传当前选值，故不做「None=不变更」语义。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_intensity: Option<ThinkingIntensity>,
    /// 出站协议（跨能力；None = 不变更）
    ///
    /// 沿 access_mode / supports_vision 的 partial update 先例：None 不丢数据。
    /// 语音 provider 配错协议不会在这里被拦（本层只存配置），而由 adapter
    /// 在发请求前判死——存什么回显什么，判定发生在使用点。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AudioProtocol>,
    /// 音色标识（仅 Tts 能力使用）
    ///
    /// None 表示不变更（沿 access_mode / supports_vision 先例，**不丢数据**）；
    /// 传入 trim 后为空的字符串表示清除配置（与本结构 max_context_length 的
    /// `Some(0)`=清除同构，不引入新语义）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

/// Update Model Provider response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UpdateModelProviderResponse {
    /// Provider ID
    pub id: String,
    /// Provider name
    pub name: String,
    /// Provider type
    pub provider_type: ProviderType,
    /// Model capability (0=Agent 对话/思考, 1=Embedding 向量, 2=Decision 小脑决策, 3=Asr 语音识别, 4=Tts 语音合成)
    pub capability: ModelCapability,
    /// Model name
    pub model_name: String,
    /// Custom Base URL
    pub base_url: Option<String>,
    /// Description
    pub description: Option<String>,
    /// Provider status (0=deleted/disabled, 1=normal/enabled)
    pub status: i32,
    /// Updated timestamp
    pub updated_at: i64,
    /// 上下文窗口长度（模型支持的最大 token 数）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（建议的工作上下文上限，优先作为压缩触发阈值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
}

/// Test connection request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct TestConnectionRequest {
    /// Optional test prompt
    pub prompt: Option<String>,
}

/// Test connection response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TestConnectionResponse {
    /// Whether the test succeeded
    pub success: bool,
    /// Model response (on success)
    pub response: Option<String>,
    /// Error message (on failure)
    pub error: Option<String>,
}

/// Test Model Provider connection request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct TestModelProviderConnectionRequest {
    /// Provider ID to test
    #[param(source = "path")]
    pub id: String,
    /// Optional test prompt
    pub prompt: Option<String>,
}

/// Call model request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct CallModelRequest {
    /// Provider ID
    #[param(source = "path")]
    pub id: String,
    /// Prompt to call
    pub prompt: String,
}

/// Call model response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CallModelResponse {
    /// Generated result
    pub result: String,
}

/// Delete Model Provider request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct DeleteModelProviderRequest {
    /// Provider ID
    #[param(source = "path")]
    pub id: String,
}

/// Delete Model Provider response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeleteModelProviderResponse {
    /// Whether deletion succeeded
    pub success: bool,
}

/// List Model Providers request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct ListModelProvidersRequest {
    // No parameters needed - all providers are returned
}

/// List Model Providers response
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ListModelProvidersResponse {
    /// List of all model providers
    pub providers: Vec<ModelProviderListItem>,
}

/// Model Provider 通用查询请求（POST body）
///
/// 支持完整查询条件 + 分页，query 是核心查询能力。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct ModelProviderQueryRequest {
    /// 按提供方类型查询
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_type: Option<ProviderType>,
    /// 按能力类型查询 (0=Agent 对话/思考, 1=Embedding 向量, 2=Decision 小脑决策, 3=Asr 语音识别, 4=Tts 语音合成)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability: Option<ModelCapability>,
    /// 按状态查询
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ModelProviderStatus>,
    /// 排除指定状态
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_status: Option<ModelProviderStatus>,
    /// 分页参数（limit + offset）
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

/// Model Provider list item response alias (frontend compatibility)
pub type ListModelProvidersResponseItem = ModelProviderListItem;

/// Test Model Provider connectivity response (alias for frontend compatibility)
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TestModelProviderConnectionResponse {
    /// Whether the test succeeded
    pub success: bool,
    /// Test result message
    pub message: String,
    /// Model result (on success)
    pub result: Option<String>,
}

/// Switch Embedding Provider request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct SwitchEmbeddingProviderRequest {
    /// Provider ID
    #[param(source = "path")]
    pub id: String,
    /// User confirmation flag (must be true)
    pub confirm: bool,
}

/// Switch Embedding Provider response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SwitchEmbeddingProviderResponse {
    /// New provider ID
    pub id: String,
    /// New provider name
    pub name: String,
    /// Previous provider ID (if existed)
    pub previous_provider_id: Option<String>,
    /// Previous provider name (if existed)
    pub previous_provider_name: Option<String>,
}

/// Rebuild status
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RebuildStatus {
    /// Rebuild is queued but not started yet
    Pending,
    /// Rebuild is currently running
    Running,
    /// Rebuild finished successfully
    Completed,
    /// Rebuild failed with an error
    Failed,
}

/// Rebuild progress response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RebuildProgressResponse {
    /// Task ID
    pub task_id: String,
    /// Rebuild status
    pub status: RebuildStatus,
    /// Current entity being processed (e.g., "memory", "skill")
    pub current_entity: Option<String>,
    /// Current entity index (0..total_entities)
    pub current_entity_index: usize,
    /// Total entities to rebuild
    pub total_entities: usize,
    /// Number of records processed in current entity
    pub processed_records: usize,
    /// Total records in current entity
    pub total_records: usize,
    /// Start timestamp (ms)
    pub started_at: i64,
    /// Finish timestamp (ms, optional)
    pub finished_at: Option<i64>,
    /// Error message (if failed)
    pub error: Option<String>,
}

/// Get rebuild progress request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetRebuildProgressRequest {
    /// Task ID to query
    #[param(source = "query")]
    pub task_id: String,
}

/// GET /api/v1/finance/model-providers/token-stats 请求
///
/// 工作台顶栏 Token QPS 曲线用：查询当前组织最近 N 分钟的分钟级模型调用时序。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, Params)]
pub struct GetTokenStatsRequest {
    /// 时间窗口（分钟），默认 60，上限 1440（24 小时）
    #[param(source = "query")]
    pub minutes: Option<u32>,
}

/// GET /api/v1/finance/model-providers/token-stats 响应
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct TokenStatsResponse {
    /// 分钟级时序点（按 `interval_start` 升序）
    pub points: Vec<crate::models::TimeSeriesPoint>,
    /// 窗口内模型调用总次数
    pub total_calls: u64,
    /// 窗口内输入 Token 合计
    pub total_tokens_input: u64,
    /// 窗口内输出 Token 合计
    pub total_tokens_output: u64,
}
