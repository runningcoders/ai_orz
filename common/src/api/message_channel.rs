//! Message Channel related API request/response DTOs - shared between backend and frontend

use crate::api::{PagedResult, PaginationParams};
use crate::enums::{ChannelStatus, ChannelType};
use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Nested channel configuration structs (reusable across multiple DTOs)
// ---------------------------------------------------------------------------

/// Lark 渠道配置（非敏感展示字段，用于响应 DTO）
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct LarkChannelConfig {
    /// 凭证引用 ID
    pub credential_id: Option<String>,
    /// 凭证名称（反查 users.identity_credentials，未找到为 None）
    pub credential_name: Option<String>,
    /// 身份模式（auto/bot/user）
    pub identity_mode: Option<String>,
    /// 用户 Open ID
    pub open_id: Option<String>,
    /// 用户昵称
    pub user_name: Option<String>,
    /// 是否监听入站消息（缺省 true）
    pub listen_inbound: bool,
}

/// 微信渠道配置（非敏感展示字段，用于响应 DTO）
///
/// iLink 长期凭证（bot_token 等）不在此出现：渠道只存 `credential_id` 引用，
/// 运行时按 ID 从凭据表解析（对齐 Lark 引用模式，见设计文档 §5.7）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct WechatChannelConfig {
    /// 凭证引用 ID（指向 user_credentials，kind=WechatIlink）
    pub credential_id: Option<String>,
    /// 凭证名称（反查凭据表，未找到为 None）
    pub credential_name: Option<String>,
    /// iLink bot 标识（`ilink_bot_id`，来自凭证，展示用）
    pub bot_id: Option<String>,
    /// 对端微信用户标识（入站首次到达时自动回填，可手填）
    pub peer_id: Option<String>,
    /// 是否建立 iLink 长轮询（缺省 true）
    pub listen_inbound: bool,
}

/// 邮件渠道配置（非敏感展示字段，用于响应 DTO）
///
/// SMTP/IMAP 连接参数与密码/授权码全部收敛进 EmailBot 凭证 detail
/// （platform = 邮箱提供商），渠道只存引用 + 对端地址（对齐 Lark/Wechat 引用模式）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct EmailChannelConfig {
    /// 凭证引用 ID（指向 user_credentials，kind=EmailBot）
    pub credential_id: Option<String>,
    /// 凭证名称（反查凭据表，未找到为 None）
    pub credential_name: Option<String>,
    /// 对端收件邮箱（用户对话框邮箱，出站推送目标）
    pub to_address: Option<String>,
}

/// Slack 渠道配置（非敏感展示字段，用于响应 DTO）
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct SlackChannelConfig {
    /// Channel ID
    pub channel_id: Option<String>,
}

/// Webhook 渠道配置（非敏感展示字段，用于响应 DTO）
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct WebhookChannelConfig {
    /// HTTP 方法
    pub method: Option<String>,
    /// 请求体模板
    pub body_template: Option<String>,
}

/// 消息渠道配置总结构体（用于响应 DTO，存放各渠道类型的非敏感展示字段）
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct MessageChannelConfig {
    /// 群消息触发策略（mention / all / prefix，缺省 mention）
    ///
    /// 渠道无关：所有支持群聊的渠道共用该配置。
    pub group_trigger: Option<String>,
    /// prefix 策略的触发前缀
    pub group_trigger_prefix: Option<String>,
    /// 群消息小脑判定超时（毫秒，缺省 1000）
    pub group_trigger_timeout_ms: Option<u64>,
    /// 入站回执策略（off / judged 缺省）
    ///
    /// 只约束「看到了但不处理」两类回执（判过不相关 / 无法判定）；飞书落为消息表情，
    /// 微信仅支持「确定处理」的一次性 typing。
    pub receipt_mode: Option<String>,
    /// 「确定处理」时轮换使用的表情（飞书；空数组=关闭）
    pub receipt_processing_emojis: Option<Vec<String>>,
    /// 「看到了但不处理」时轮换使用的表情（飞书；空数组=关闭）
    pub receipt_skipped_emojis: Option<Vec<String>>,
    /// 「无法判定、默认不处理」时轮换使用的表情（飞书；空数组=关闭）
    pub receipt_undetermined_emojis: Option<Vec<String>>,
    /// 微信收到消息后是否发送一次性 typing（缺省 true）
    pub wechat_typing_enabled: Option<bool>,
    /// 飞书渠道配置
    pub lark: Option<LarkChannelConfig>,
    /// 微信渠道配置
    pub wechat: Option<WechatChannelConfig>,
    /// 邮件渠道配置
    pub email: Option<EmailChannelConfig>,
    /// Slack 渠道配置
    pub slack: Option<SlackChannelConfig>,
    /// Webhook 渠道配置
    pub webhook: Option<WebhookChannelConfig>,
}

// ---------------------------------------------------------------------------
// Request-side nested config structs (include sensitive fields)
// ---------------------------------------------------------------------------

/// 创建/更新请求 - Lark 配置（含敏感字段）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CreateLarkChannelConfig {
    /// 凭证引用 ID
    pub credential_id: Option<String>,
    /// 身份模式（auto/bot/user）
    pub identity_mode: Option<String>,
    /// 用户 Open ID
    pub open_id: Option<String>,
    /// 用户昵称
    pub user_name: Option<String>,
    /// 是否监听入站消息
    pub listen_inbound: Option<bool>,
}

/// 创建/更新请求 - 微信配置（含敏感字段）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CreateWechatChannelConfig {
    /// 凭证引用 ID（指向 user_credentials，kind=WechatIlink；扫码登录成功后在凭据页取得）
    ///
    /// iLink 的 bot_token 属长期凭证，走凭据表加密存储，渠道仅存引用。
    pub credential_id: Option<String>,
    /// 对端微信用户标识（可留空：首条入站消息到达时自动回填）
    pub peer_id: Option<String>,
    /// 是否建立 iLink 长轮询（缺省 true）
    pub listen_inbound: Option<bool>,
}

/// 创建/更新请求 - 邮件配置（引用模式）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CreateEmailChannelConfig {
    /// 凭证引用 ID（指向 user_credentials，kind=EmailBot；SMTP 参数与密码全在凭证里）
    pub credential_id: Option<String>,
    /// 对端收件邮箱（用户对话框邮箱，出站推送目标）
    pub to_address: Option<String>,
}

/// 创建/更新请求 - Slack 配置（含敏感字段）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CreateSlackChannelConfig {
    /// Bot Token（敏感字段）
    pub bot_token: Option<String>,
    /// Channel ID
    pub channel_id: Option<String>,
}

/// 创建/更新请求 - Webhook 配置
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CreateWebhookChannelConfig {
    /// HTTP 方法
    pub method: Option<String>,
    /// 请求体模板
    pub body_template: Option<String>,
}

/// 创建/更新请求 - 渠道配置总结构体（用于请求 DTO，含各渠道敏感字段）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CreateMessageChannelConfig {
    /// 群消息触发策略（mention / all / prefix，缺省 mention）
    pub group_trigger: Option<String>,
    /// prefix 策略的触发前缀
    pub group_trigger_prefix: Option<String>,
    /// 群消息小脑判定超时（毫秒，缺省 1000）
    pub group_trigger_timeout_ms: Option<u64>,
    /// 入站回执策略（off / judged 缺省）
    pub receipt_mode: Option<String>,
    /// 「确定处理」时轮换使用的表情（飞书；空数组=关闭）
    pub receipt_processing_emojis: Option<Vec<String>>,
    /// 「看到了但不处理」时轮换使用的表情（飞书；空数组=关闭）
    pub receipt_skipped_emojis: Option<Vec<String>>,
    /// 「无法判定、默认不处理」时轮换使用的表情（飞书；空数组=关闭）
    pub receipt_undetermined_emojis: Option<Vec<String>>,
    /// 微信收到消息后是否发送一次性 typing（缺省 true）
    pub wechat_typing_enabled: Option<bool>,
    /// 飞书渠道配置
    pub lark: Option<CreateLarkChannelConfig>,
    /// 微信渠道配置
    pub wechat: Option<CreateWechatChannelConfig>,
    /// 邮件渠道配置
    pub email: Option<CreateEmailChannelConfig>,
    /// Slack 渠道配置
    pub slack: Option<CreateSlackChannelConfig>,
    /// Webhook 渠道配置
    pub webhook: Option<CreateWebhookChannelConfig>,
}

/// Create Message Channel request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct CreateMessageChannelRequest {
    /// Bound user ID; defaults to current logged-in user if empty
    pub user_id: Option<String>,
    /// Associated Agent ID; None means user global default channel
    pub agent_id: Option<String>,
    /// 项目绑定：非空表示该渠道专属于某项目（项目群渠道），NULL 表示所有项目通用。
    /// 与 agent_id 正交：可只绑项目、只绑 Agent，或两者都绑。
    #[serde(default)]
    pub scope_project: Option<String>,
    /// Channel type
    pub channel_type: ChannelType,
    /// User custom channel name
    pub channel_name: String,
    /// Webhook URL (for Feishu, Slack, generic webhook)
    pub webhook_url: Option<String>,
    /// Access token (only in request, not returned in response)
    pub access_token: Option<String>,
    /// Signing secret (only in request, not returned in response)
    pub secret: Option<String>,
    /// Channel-specific configuration (lark/wechat/email/slack/webhook)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<CreateMessageChannelConfig>,
}

/// Get Message Channel request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetMessageChannelRequest {
    /// Channel ID
    #[param(source = "path")]
    pub id: String,
}

/// Delete Message Channel request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct DeleteMessageChannelRequest {
    /// Channel ID
    #[param(source = "path")]
    pub id: String,
}

/// Message Channel list query parameters
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct ListMessageChannelsRequest {
    /// Filter by user ID; defaults to current logged-in user if empty
    #[param(source = "query")]
    pub user_id: Option<String>,
    /// Filter by Agent ID
    #[param(source = "query")]
    pub agent_id: Option<String>,
    /// Filter by channel type
    #[param(source = "query")]
    pub channel_type: Option<ChannelType>,
    /// Only return enabled channels
    #[param(source = "query")]
    pub only_enabled: Option<bool>,
    /// Limit result count
    #[param(source = "query")]
    pub limit: Option<usize>,
    /// Skip count
    #[param(source = "query")]
    pub offset: Option<usize>,
}

/// Message Channel 通用查询请求（POST body）
///
/// 支持完整查询条件 + 分页，query 是核心查询能力。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct MessageChannelQueryRequest {
    /// 按渠道 ID 查询（通常返回单条）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 按用户 ID 查询
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// 按 Agent ID 查询（用于 Agent 专属渠道）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 按项目绑定查询（scope_project 反查：项目 → 渠道）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_project: Option<String>,
    /// 按渠道类型查询
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_type: Option<ChannelType>,
    /// 只查询启用的渠道
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_enabled: Option<bool>,
    /// 按状态 IN 查询（支持多选）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_in: Option<Vec<ChannelStatus>>,
    /// 排序规则，如 "created_at ASC", "created_at DESC"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_by: Option<String>,
    /// 分页参数（limit + offset）
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

/// Update Message Channel request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct UpdateMessageChannelRequest {
    /// Channel ID
    #[param(source = "path")]
    pub id: String,

    /// Bound user ID
    pub user_id: Option<String>,
    /// Associated Agent ID; None means no change
    pub agent_id: Option<String>,
    /// 项目绑定；None=不修改，Some(__clear__)=解除项目绑定，Some(id)=绑定项目
    #[serde(default)]
    pub scope_project: Option<String>,
    /// Channel type
    pub channel_type: Option<ChannelType>,
    /// User custom channel name
    pub channel_name: Option<String>,
    /// Webhook URL
    pub webhook_url: Option<String>,
    /// Access token (only in request, not returned in response)
    pub access_token: Option<String>,
    /// Signing secret (only in request, not returned in response)
    pub secret: Option<String>,
    /// Channel-specific configuration (lark/wechat/email/slack/webhook)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<CreateMessageChannelConfig>,
}

/// Update Message Channel status request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct UpdateMessageChannelStatusRequest {
    /// Channel ID
    #[param(source = "path")]
    pub id: String,
    /// Target status. Deleted is not allowed via this API, use DELETE instead.
    pub status: ChannelStatus,
}

/// Test Message Channel connection request
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct TestMessageChannelConnectionRequest {
    /// Channel ID
    #[param(source = "path")]
    pub id: String,
}

/// Test Message Channel connection response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TestMessageChannelConnectionResponse {
    /// Whether connection test succeeded
    pub success: bool,
    /// Error message if failed
    pub error: Option<String>,
}

/// Create Message Channel response
pub type CreateMessageChannelResponse = MessageChannelDetail;

/// Update Message Channel response
pub type UpdateMessageChannelResponse = MessageChannelDetail;

/// Update Message Channel status response
pub type UpdateMessageChannelStatusResponse = MessageChannelDetail;

/// Get Message Channel response
pub type GetMessageChannelResponse = MessageChannelDetail;

/// Message Channel list item response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MessageChannelListItem {
    /// Channel ID
    pub id: String,
    /// Organization ID
    pub org_id: String,
    /// Bound user ID
    pub user_id: String,
    /// Associated Agent ID
    pub agent_id: Option<String>,
    /// 项目绑定（非空=专属项目，NULL=通用）
    pub scope_project: Option<String>,
    /// Channel type
    pub channel_type: ChannelType,
    /// User custom channel name
    pub channel_name: String,
    /// Webhook URL
    pub webhook_url: Option<String>,
    /// Channel status
    pub status: ChannelStatus,
    /// Whether access token is configured
    pub has_access_token: bool,
    /// Whether secret is configured
    pub has_secret: bool,
    /// Whether there are sensitive fields in config
    pub has_config_secret: bool,
    /// Channel-specific configuration (non-sensitive display fields)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<MessageChannelConfig>,
    /// Last successful push timestamp
    pub last_pushed_at: Option<i64>,
    /// Last push error message
    pub last_error: Option<String>,
    /// Created timestamp
    pub created_at: i64,
    /// Updated timestamp
    pub updated_at: i64,
}

/// Message Channel detail response
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MessageChannelDetail {
    /// Channel ID
    pub id: String,
    /// Organization ID
    pub org_id: String,
    /// Bound user ID
    pub user_id: String,
    /// Associated Agent ID
    pub agent_id: Option<String>,
    /// 项目绑定（非空=专属项目，NULL=通用）
    pub scope_project: Option<String>,
    /// Channel type
    pub channel_type: ChannelType,
    /// User custom channel name
    pub channel_name: String,
    /// Webhook URL
    pub webhook_url: Option<String>,
    /// Channel status
    pub status: ChannelStatus,
    /// Whether access token is configured
    pub has_access_token: bool,
    /// Whether secret is configured
    pub has_secret: bool,
    /// Whether there are sensitive fields in config
    pub has_config_secret: bool,
    /// Channel-specific configuration (non-sensitive display fields)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<MessageChannelConfig>,
    /// Last successful push timestamp
    pub last_pushed_at: Option<i64>,
    /// Last push error message
    pub last_error: Option<String>,
    /// Creator ID
    pub created_by: String,
    /// Last modifier ID
    pub modified_by: String,
    /// Created timestamp
    pub created_at: i64,
    /// Updated timestamp
    pub updated_at: i64,
}

/// 渠道绑定的外部会话（列表项）
///
/// 入站路由按「应用 + 租户 + 会话」绑定到渠道；本 DTO 把该渠道下的会话列表
/// 分页暴露给前端，用于查看 / 核对自动绑定的私聊与群会话。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MessageChannelConversationItem {
    /// 绑定记录 ID
    pub id: String,
    /// 归属渠道 ID
    pub channel_id: String,
    /// 渠道类型
    pub channel_type: ChannelType,
    /// 外部应用 ID（飞书 app_id；为空表示平台无应用概念）
    pub app_id: String,
    /// 外部租户 key（飞书 tenant_key；为空表示平台无租户概念）
    pub tenant_key: String,
    /// 外部会话 ID（飞书 chat_id，私聊 / 群聊均有）
    pub chat_id: String,
    /// 会话类型：`p2p` / `group`（空串=历史数据未记录）
    pub chat_type: String,
    /// 群显示名（入站自动同步的群名；用户可改备注覆盖）
    pub display_name: Option<String>,
    /// 已绑定的项目 ID（NULL=未绑定）
    pub project_id: Option<String>,
    /// 绑定的用户 ID（NULL=未绑定；p2p 会话 ↔ 用户）
    pub user_id: Option<String>,
    /// 首次绑定时间（毫秒）
    pub created_at: i64,
    /// 最近一次绑定刷新时间（毫秒）
    pub updated_at: i64,
}

/// 更新会话绑定（项目归属 / 群备注）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct UpdateMessageChannelConversationRequest {
    /// Channel ID（路径参数，与会话列表接口一致）
    #[param(source = "path")]
    pub id: String,
    /// 会话记录 ID（body）
    pub conversation_id: String,
    /// 要绑定的项目 ID；`None` = 不改，空串 / `__clear__` = 解绑
    pub project_id: Option<String>,
    /// 要绑定的用户 ID；`None` = 不改，空串 / `__clear__` = 解绑（仅 p2p 会话可绑）
    pub user_id: Option<String>,
    /// 群显示名/备注；传 `None` 表示不改，`Some("")` 清空
    pub display_name: Option<String>,
}

/// 查询渠道会话列表请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct ListMessageChannelConversationsRequest {
    /// Channel ID
    #[param(source = "path")]
    pub id: String,
    /// Limit result count
    #[param(source = "query")]
    pub limit: Option<usize>,
    /// Skip count
    #[param(source = "query")]
    pub offset: Option<usize>,
}

/// 查询渠道会话列表响应
pub type ListMessageChannelConversationsResponse = PagedResult<MessageChannelConversationItem>;
