//! A2A (Agent-to-Agent) Protocol API 类型
//!
//! 定义 A2A 协议 v1.0（规范 v1.0.1，2026-05-28）的核心实体，前后端共享。
//! 规范唯一事实来源：https://github.com/a2aproject/A2A/blob/main/specification/a2a.proto
//!
//! 相对 v0.3.0 的破坏性变更：
//! - JSON-RPC 方法名改为 PascalCase（SendMessage / GetTask / CancelTask / ...）
//! - Part 合并为单一结构，按 `text|raw|url|data` 成员存在性判别，移除 `kind`
//! - 枚举值改为 SCREAMING_SNAKE_CASE（TASK_STATE_* / ROLE_*）
//! - Task.messages → Task.history；任务结果以 Artifact 交付
//! - AgentCard 接口声明重构为 supportedInterfaces[]，协议版本下沉到每个接口
//! - Push 通知载荷改为 StreamResponse，配置扁平化

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// JSON-RPC 2.0 方法名（A2A v1.0 PascalCase）
pub mod methods {
    /// 发送非流式消息
    pub const SEND_MESSAGE: &str = "SendMessage";
    /// 发送并订阅流式消息
    pub const SEND_STREAMING_MESSAGE: &str = "SendStreamingMessage";
    /// 查询任务
    pub const GET_TASK: &str = "GetTask";
    /// 列出任务
    pub const LIST_TASKS: &str = "ListTasks";
    /// 取消任务
    pub const CANCEL_TASK: &str = "CancelTask";
    /// 订阅已有任务
    pub const SUBSCRIBE_TO_TASK: &str = "SubscribeToTask";
    /// 创建推送通知配置
    pub const CREATE_TASK_PUSH_NOTIFICATION_CONFIG: &str = "CreateTaskPushNotificationConfig";
    /// 获取推送通知配置
    pub const GET_TASK_PUSH_NOTIFICATION_CONFIG: &str = "GetTaskPushNotificationConfig";
    /// 列出推送通知配置
    pub const LIST_TASK_PUSH_NOTIFICATION_CONFIGS: &str = "ListTaskPushNotificationConfigs";
    /// 删除推送通知配置
    pub const DELETE_TASK_PUSH_NOTIFICATION_CONFIG: &str = "DeleteTaskPushNotificationConfig";
    /// 获取扩展 Agent Card
    pub const GET_EXTENDED_AGENT_CARD: &str = "GetExtendedAgentCard";
}

/// 协议协商头（A2A v1.0 §3.6）
pub const HEADER_A2A_VERSION: &str = "A2A-Version";
/// 协议版本（Major.Minor）
pub const PROTOCOL_VERSION: &str = "1.0";
/// v1.0 Agent Card 发现路径
pub const AGENT_CARD_PATH: &str = "/.well-known/agent-card.json";

// ===== Agent Card =====

/// Agent Card — 对外暴露的组织能力描述
///
/// 通过 `GET /.well-known/agent-card.json` 公开访问，无需认证。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentCard {
    /// 组织名称
    pub name: String,
    /// 组织描述（v1.0 必填）
    pub description: String,
    /// Agent 实现版本（如 "1.0.0"），非协议版本
    pub version: String,
    /// 支持的服务接口（按优先级排序，首项首选）
    #[serde(rename = "supportedInterfaces")]
    pub supported_interfaces: Vec<AgentInterface>,
    /// 能力声明
    pub capabilities: AgentCapabilities,
    /// 默认输入模式（MIME 类型）
    #[serde(rename = "defaultInputModes")]
    pub default_input_modes: Vec<String>,
    /// 默认输出模式（MIME 类型）
    #[serde(rename = "defaultOutputModes")]
    pub default_output_modes: Vec<String>,
    /// 对外技能列表（组织级，非具体 Agent）
    pub skills: Vec<AgentSkill>,
    /// 提供方信息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<AgentProvider>,
    /// 文档地址
    #[serde(rename = "documentationUrl", skip_serializing_if = "Option::is_none")]
    pub documentation_url: Option<String>,
    /// 图标地址
    #[serde(rename = "iconUrl", skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// 安全方案定义（名称 → 方案）
    #[serde(rename = "securitySchemes", skip_serializing_if = "Option::is_none")]
    pub security_schemes: Option<Value>,
    /// 安全要求
    #[serde(
        rename = "securityRequirements",
        skip_serializing_if = "Option::is_none"
    )]
    pub security_requirements: Option<Vec<Value>>,
    /// JWS 签名（RFC 7515 + RFC 8785 JCS）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signatures: Option<Vec<AgentCardSignature>>,
}

/// Agent 接口声明（v1.0：协议版本下沉到接口级）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentInterface {
    /// 服务端点 URL
    pub url: String,
    /// 协议绑定：JSONRPC / GRPC / HTTP+JSON
    #[serde(rename = "protocolBinding")]
    pub protocol_binding: String,
    /// 协议版本（Major.Minor，如 "1.0"）
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    /// 默认租户
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// Agent 能力声明
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentCapabilities {
    /// 是否支持 SSE 流式
    #[serde(default)]
    pub streaming: bool,
    /// 是否支持推送通知
    #[serde(rename = "pushNotifications", default)]
    pub push_notifications: bool,
    /// 是否支持 GetExtendedAgentCard
    #[serde(
        rename = "extendedAgentCard",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub extended_agent_card: Option<bool>,
    /// 支持的扩展
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<Value>,
}

/// Agent 技能描述
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentSkill {
    /// 技能唯一标识
    pub id: String,
    /// 技能名称
    pub name: String,
    /// 技能描述
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 搜索标签
    #[serde(default)]
    pub tags: Vec<String>,
    /// 调用示例
    #[serde(skip_serializing_if = "Option::is_none")]
    pub examples: Option<Vec<String>>,
}

/// Agent 提供方
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentProvider {
    /// 提供方组织名称
    pub organization: String,
    /// 提供方地址
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Agent Card JWS 签名
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentCardSignature {
    /// JWS Protected Header（base64url）
    #[serde(rename = "protected")]
    pub protected: String,
    /// JWS 签名值（base64url）
    pub signature: String,
    /// 额外签名头
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<Value>,
}

// ===== JSON-RPC 2.0 =====

/// JSON-RPC 2.0 请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    /// 固定为 "2.0"
    pub jsonrpc: String,
    /// 请求标识
    pub id: Value,
    /// 方法名
    pub method: String,
    /// 方法参数
    #[serde(default)]
    pub params: Value,
}

/// JSON-RPC 2.0 响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    /// 固定为 "2.0"
    pub jsonrpc: String,
    /// 与请求一致的标识
    pub id: Value,
    /// 成功结果
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// 错误对象
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    /// 构造成功响应
    pub fn success(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// 构造错误响应
    pub fn error(id: Value, code: i32, message: String) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message,
                data: None,
            }),
        }
    }
}

/// JSON-RPC 错误
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    /// 错误码
    pub code: i32,
    /// 错误描述
    pub message: String,
    /// 附加错误数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 标准与 A2A v1.0.1 协议错误码（规范 §5.4 / §9.5）
pub mod error_codes {
    /// JSON 解析错误
    pub const PARSE_ERROR: i32 = -32700;
    /// 无效请求
    pub const INVALID_REQUEST: i32 = -32600;
    /// 方法不存在
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// 无效参数
    pub const INVALID_PARAMS: i32 = -32602;
    /// 服务端内部错误
    pub const INTERNAL_ERROR: i32 = -32603;
    /// 任务不存在（TaskNotFoundError）
    pub const TASK_NOT_FOUND: i32 = -32001;
    /// 任务不可取消（TaskNotCancelableError）
    pub const TASK_NOT_CANCELABLE: i32 = -32002;
    /// 不支持推送通知（PushNotificationNotSupportedError）
    pub const PUSH_NOTIFICATION_NOT_SUPPORTED: i32 = -32003;
    /// 不支持的操作（UnsupportedOperationError）
    pub const UNSUPPORTED_OPERATION: i32 = -32004;
    /// 不支持的内容类型（ContentTypeNotSupportedError）
    pub const CONTENT_TYPE_NOT_SUPPORTED: i32 = -32005;
    /// Agent 响应不符合规范（InvalidAgentResponseError）
    pub const INVALID_AGENT_RESPONSE: i32 = -32006;
    /// 未配置扩展 Agent Card（ExtendedAgentCardNotConfiguredError）
    pub const EXTENDED_AGENT_CARD_NOT_CONFIGURED: i32 = -32007;
    /// 要求声明扩展支持（ExtensionSupportRequiredError）
    pub const EXTENSION_SUPPORT_REQUIRED: i32 = -32008;
    /// 协议版本不支持（VersionNotSupportedError）
    pub const VERSION_NOT_SUPPORTED: i32 = -32009;
}

// ===== Task =====

/// A2A Task — 对应 ai_orz 的 Project
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aTask {
    /// 任务唯一标识（服务端生成，= ai_orz project id）
    pub id: String,
    /// 上下文标识
    #[serde(rename = "contextId", skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    /// 任务状态
    pub status: A2aTaskStatus,
    /// 产出物（v1.0 任务结果以 Artifact 交付）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<A2aArtifact>,
    /// 交互历史（v1.0 由 messages 改名为 history）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<A2aMessage>,
    /// 元数据
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// 任务状态
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aTaskStatus {
    /// 状态枚举（SCREAMING_SNAKE_CASE）
    pub state: A2aTaskState,
    /// 可选状态消息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<A2aMessage>,
    /// ISO 8601 毫秒精度时间戳
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// 任务状态枚举（v1.0：SCREAMING_SNAKE_CASE）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum A2aTaskState {
    /// 未指定
    #[serde(rename = "TASK_STATE_UNSPECIFIED")]
    Unspecified,
    /// 已提交
    #[serde(rename = "TASK_STATE_SUBMITTED")]
    Submitted,
    /// 处理中
    #[serde(rename = "TASK_STATE_WORKING")]
    Working,
    /// 需要输入
    #[serde(rename = "TASK_STATE_INPUT_REQUIRED")]
    InputRequired,
    /// 需要认证
    #[serde(rename = "TASK_STATE_AUTH_REQUIRED")]
    AuthRequired,
    /// 已完成
    #[serde(rename = "TASK_STATE_COMPLETED")]
    Completed,
    /// 已失败
    #[serde(rename = "TASK_STATE_FAILED")]
    Failed,
    /// 已取消
    #[serde(rename = "TASK_STATE_CANCELED")]
    Canceled,
    /// 已拒绝
    #[serde(rename = "TASK_STATE_REJECTED")]
    Rejected,
}

impl A2aTaskState {
    /// 是否为终态（终态时服务端应关流 / 停止轮询）
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }
}

// ===== Message & Part =====

/// 消息角色（v1.0：ROLE_*）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum A2aMessageRole {
    /// 未指定
    #[serde(rename = "ROLE_UNSPECIFIED")]
    Unspecified,
    /// 用户
    #[serde(rename = "ROLE_USER")]
    User,
    /// Agent
    #[serde(rename = "ROLE_AGENT")]
    Agent,
}

/// A2A 消息 — 对应 ai_orz 的 MessagePo
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aMessage {
    /// 消息标识（创建方生成，v1.0 必填）
    #[serde(rename = "messageId")]
    pub message_id: String,
    /// 角色
    pub role: A2aMessageRole,
    /// 消息内容（至少一个 Part）
    pub parts: Vec<A2aPart>,
    /// 上下文标识
    #[serde(rename = "contextId", skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    /// 关联 Task ID
    #[serde(rename = "taskId", skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// 适用的扩展 URI
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// 引用的任务 ID
    #[serde(
        rename = "referenceTaskIds",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub reference_task_ids: Vec<String>,
}

/// 统一 Part（v1.0：text / raw / url / data 四选一，按成员存在性判别）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aPart {
    /// 文本内容
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// base64 编码的原始字节
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// 资源 URL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 结构化数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// 媒体类型（MIME）
    #[serde(rename = "mediaType", skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// 文件名
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl A2aPart {
    /// 构造文本 Part
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            raw: None,
            url: None,
            data: None,
            media_type: None,
            filename: None,
            metadata: None,
        }
    }

    /// 构造结构化数据 Part
    pub fn data(data: Value) -> Self {
        Self {
            text: None,
            raw: None,
            url: None,
            data: Some(data),
            media_type: None,
            filename: None,
            metadata: None,
        }
    }

    /// 提取文本内容（忽略二进制/数据 Part）
    pub fn as_text(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

// ===== Artifact =====

/// 任务产物
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aArtifact {
    /// 产物唯一标识
    #[serde(rename = "artifactId")]
    pub artifact_id: String,
    /// 产物内容
    pub parts: Vec<A2aPart>,
    /// 产物名称
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 产物描述
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// 适用的扩展 URI
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
}

// ===== StreamResponse =====

/// 流式 / 推送通知统一载荷（四选一，按成员名判别）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StreamResponse {
    /// 完整任务快照
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<A2aTask>,
    /// 独立消息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<A2aMessage>,
    /// 任务状态更新事件
    #[serde(rename = "statusUpdate", skip_serializing_if = "Option::is_none")]
    pub status_update: Option<TaskStatusUpdateEvent>,
    /// 任务产物更新事件
    #[serde(rename = "artifactUpdate", skip_serializing_if = "Option::is_none")]
    pub artifact_update: Option<TaskArtifactUpdateEvent>,
}

/// 任务状态更新事件
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskStatusUpdateEvent {
    /// 任务 ID
    #[serde(rename = "taskId")]
    pub task_id: String,
    /// 上下文 ID
    #[serde(rename = "contextId")]
    pub context_id: String,
    /// 新状态
    pub status: A2aTaskStatus,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// 任务产物更新事件
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskArtifactUpdateEvent {
    /// 任务 ID
    #[serde(rename = "taskId")]
    pub task_id: String,
    /// 上下文 ID
    #[serde(rename = "contextId")]
    pub context_id: String,
    /// 产物内容
    pub artifact: A2aArtifact,
    /// 是否追加到已有产物
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<bool>,
    /// 是否为最后一块
    #[serde(rename = "lastChunk", default, skip_serializing_if = "Option::is_none")]
    pub last_chunk: Option<bool>,
    /// 产物索引
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i32>,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// 回调入站载荷：规范为 StreamResponse，兼容裸 Task 快照
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum A2aCallbackPayload {
    /// v1.0 标准 StreamResponse 载荷
    StreamResponse(Box<StreamResponse>),
    /// 兼容裸 Task 快照
    Task(Box<A2aTask>),
}

impl A2aCallbackPayload {
    /// 提取其中的任务快照（StreamResponse 仅有 statusUpdate 等事件时返回 None）
    pub fn into_task(self) -> Option<A2aTask> {
        match self {
            Self::StreamResponse(r) => r.task,
            Self::Task(t) => Some(*t),
        }
    }
}

// ===== 方法参数 =====

/// `SendMessage` 请求参数（SendMessageRequest）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2aSendMessageParams {
    /// 消息内容（必填）
    pub message: A2aMessage,
    /// 发送配置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration: Option<SendMessageConfiguration>,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// 租户
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// `SendMessage` 响应（A2aSendMessageResponse：task 或 message 二选一）
///
/// 与 `GetTask` / `CancelTask` 直接返回 Task 不同，JSON-RPC `SendMessage`
/// 的 `result` 必须是本包装对象，按成员存在性判别。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct A2aSendMessageResponse {
    /// 创建或更新的任务
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<A2aTask>,
    /// 直接返回的独立消息（未创建 Task 时）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<A2aMessage>,
}

/// `SendMessage` 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageConfiguration {
    /// 可接受的输出模式
    #[serde(
        rename = "acceptedOutputModes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub accepted_output_modes: Vec<String>,
    /// 返回的历史消息条数
    #[serde(rename = "historyLength", skip_serializing_if = "Option::is_none")]
    pub history_length: Option<i32>,
    /// 是否立即返回而不等待任务完成
    #[serde(rename = "returnImmediately", skip_serializing_if = "Option::is_none")]
    pub return_immediately: Option<bool>,
    /// 推送通知配置
    #[serde(
        rename = "taskPushNotificationConfig",
        skip_serializing_if = "Option::is_none"
    )]
    pub task_push_notification_config: Option<TaskPushNotificationConfig>,
}

/// 推送通知配置（v1.0 扁平化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskPushNotificationConfig {
    /// HTTPS webhook URL
    pub url: String,
    /// 供接收方校验的 token
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// 服务端向 webhook 认证的方式
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authentication: Option<Value>,
}

/// 创建推送配置参数（CreateTaskPushNotificationConfig）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTaskPushNotificationConfigParams {
    /// 任务 ID
    #[serde(rename = "taskId")]
    pub task_id: String,
    /// 推送通知配置
    #[serde(rename = "pushNotificationConfig")]
    pub push_notification_config: TaskPushNotificationConfig,
}

/// `GetTask` 请求参数（TaskQueryParams）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetTaskParams {
    /// 任务 ID
    pub id: String,
    /// 返回的历史消息条数
    #[serde(rename = "historyLength", skip_serializing_if = "Option::is_none")]
    pub history_length: Option<i32>,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// `CancelTask` 请求参数（TaskIdParams）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelTaskParams {
    /// 任务 ID
    pub id: String,
    /// 元数据
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}
