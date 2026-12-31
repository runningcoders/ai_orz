use crate::pkg::storage::{self, Storage, VectorStore};
/// 请求上下文（贯穿整个请求生命周期）
use ai_orz_macros::LogFields;
use axum::http;
use common::constants::http_header;
use common::enums::{CallerType, MessageRole};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqlitePool;
use std::collections::BTreeMap;
use std::sync::Arc;

/// 工具调用的可观测档位（决定 `ToolCallDao::execute` 是否发 AOP 留痕）。
///
/// - `Standard`（默认）：存量行为，started + finished 都发布，落 ToolCallEntry。
/// - `Lightweight`：高频快判链路（Reflex 每 tick 一次工具调用）专用，跳过 AOP
///   publish 与失败 trace_ref，避免几秒内写满日志；`ToolCallEntry` 仍构造返回。
///
/// ⚠️ 归属：这是**单次调用链**的档位，随 `RequestContext::to_builder()` 在同链路
/// 透传；**不进 [`ContextCarrier`]**——否则工具产生的 AOP 事件被下游消费者唤醒
/// 的 Agent 继承，会把它们的工具调用也静默降级成「不记录」（同 `tool_call_id` 禁传）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CallProfile {
    #[default]
    Standard,
    Lightweight,
}

impl CallProfile {
    pub fn is_lightweight(self) -> bool {
        self == Self::Lightweight
    }
}

/// 请求上下文
///
/// 【不可变约定】构建完成后即为不可变对象。
/// 如需修改，通过 `ctx.to_builder()` 克隆并重建。
///
/// 【字段分类】
/// - 追踪标识：log_id
/// - 用户身份：user_id, username, user_role
/// - 组织维度：organization_id
/// - 业务维度：agent_id, project_id, task_id
/// - 模型维度：model_provider_id, model_name
/// - 基础设施：storage（SQLite + Vector + Stats）
#[derive(Clone, LogFields)]
pub struct RequestContext {
    /// 日志追踪 ID
    #[log_field]
    pub log_id: String,
    /// 当前用户 ID
    #[log_field]
    pub user_id: Option<String>,
    /// 当前用户名
    #[log_field]
    pub username: Option<String>,
    /// 当前组织 ID
    #[log_field]
    pub organization_id: Option<String>,
    /// 调用方所属组织 ID（R3 计量地基：iss 优先，存量回退 organization_id；
    /// Phase 2 跨组织调用时与 organization_id（目标组织）分化）
    #[log_field]
    pub caller_organization_id: Option<String>,
    /// 当前用户角色（数值，对应 UserRole 枚举）
    #[log_field]
    pub user_role: Option<i32>,
    /// 调用方类型（User/Agent/System），默认 User
    #[log_field]
    pub caller_type: common::enums::CallerType,

    /// 当前 Agent ID（可选，Agent 执行时有值）
    #[log_field]
    pub agent_id: Option<String>,
    /// 当前 Task ID（可选，Task 执行时有值）
    #[log_field]
    pub task_id: Option<String>,
    /// 当前 Project ID（可选，Project 上下文时有值）
    #[log_field]
    pub project_id: Option<String>,
    /// 当前 Model Provider ID（可选，Cortex 创建时有值）
    #[log_field]
    pub model_provider_id: Option<String>,
    /// 当前 Model 名称（可选，Cortex 创建时有值）
    #[log_field]
    pub model_name: Option<String>,

    /// 当前工具调用 ID（可选，ToolCallDao::execute 单点注入/业务指定幂等键）
    ///
    /// 【归属】这是**单次工具执行**的标识，不是链路标识：**不随 [`ContextCarrier`] 传播**。
    /// 若随事件流转，下游消费者与其唤醒的 Agent 会整体继承生产者那一次的 id，
    /// 造成「一条链路上所有工具调用共用一个 call_id」（同时也把 DAO 的业务幂等分支
    /// 从「业务显式指定」误开成「链路继承」）。
    #[log_field]
    pub tool_call_id: Option<String>,

    /// `tool_call_id` 是否由上游**预分配**（不是业务方显式指定的幂等键）
    ///
    /// `true` 时 `ToolCallDao::execute` 跳过「业务指定 call_id」的幂等查重
    /// （`read_call_by_id` 会全量扫 sidecar 索引）：预分配的是全新随机 UUID v7，
    /// 查历史必然落空，查一次只是白白扫描。dispatch 为了让 in-flight 行动槽
    /// 提前拿到 call_id（取消时按它精确过滤进程 registry）而预分配它。
    /// ⚠️ 同 `tool_call_id`：单次调用级字段，不随 [`ContextCarrier`] 传播。
    pub tool_call_id_preallocated: bool,

    /// 本次唤醒的入口消息 ID（消息链锚点）
    ///
    /// 【归属】与 `tool_call_id` 不同，这是**链上下文**而非单次调用级标识：
    /// 由 `MessageConsumer::rebuild_context` 从 `message.po.id` 注入，供同一轮
    /// 唤醒里的工具把「任务派单」等衍生消息挂回发起任务的那条消息链
    /// （`reply_to_id` 指向它、`root_id` 现场反查继承）。
    /// ❌ **不随 [`ContextCarrier`] 传播**：下游消费者 / 事件唤醒出的 Agent 必须
    /// 有自己的入口消息，继承上游锚点会把整条链挂到别人名下。`to_carrier`
    /// 显式列字段，本字段不在其中。
    pub trigger_message_id: Option<String>,

    /// 工具调用可观测档位（见 [`CallProfile`]；默认 Standard，不改存量行为）
    /// ⚠️ 随 `to_builder` 透传，不进 `ContextCarrier` / `base_env`。
    pub call_profile: CallProfile,

    /// 对局上下文变量（Reflex 对局内从 `artifact.match` 注入的扁平字符串 map）。
    ///
    /// 供 HTTP `header_injections` / Shell `env_injections` 的 `{{match.<key>}}`
    /// 模板渲染取值；**可能含对局 token / 校验凭据**，因此不标 `#[log_field]`、
    /// 不随 [`ContextCarrier`] 传播、不进 [`Self::base_env`] / Prompt / trace。
    pub match_vars: BTreeMap<String, String>,

    /// 统一存储门面（SQLite + Vector）
    storage: Storage,
}

/// Debug 输出时隐藏 match_vars 的值（只保留键数量），避免对局 token 经 {:?} 泄露
struct RedactedMatchVars<'a>(&'a BTreeMap<String, String>);

impl std::fmt::Debug for RedactedMatchVars<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<redacted {} keys>", self.0.len())
    }
}

impl std::fmt::Debug for RequestContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestContext")
            .field("log_id", &self.log_id)
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("organization_id", &self.organization_id)
            .field("caller_organization_id", &self.caller_organization_id)
            .field("user_role", &self.user_role)
            .field("caller_type", &self.caller_type)
            .field("agent_id", &self.agent_id)
            .field("task_id", &self.task_id)
            .field("project_id", &self.project_id)
            .field("model_provider_id", &self.model_provider_id)
            .field("model_name", &self.model_name)
            .field("tool_call_id", &self.tool_call_id)
            .field("trigger_message_id", &self.trigger_message_id)
            .field("call_profile", &self.call_profile)
            .field("match_vars", &RedactedMatchVars(&self.match_vars))
            .field("storage", &self.storage)
            .finish()
    }
}

// ==================== Builder ====================

/// RequestContext 构建器
///
/// 【使用方式】
/// ```ignore
/// // 从零构建
/// let ctx = RequestContext::builder()
///     .user_id("user-001")
///     .organization_id("org-001")
///     .build();
///
/// // 从现有上下文扩展
/// let new_ctx = ctx.to_builder()
///     .agent_id("agent-001")
///     .project_id("proj-001")
///     .build();
/// ```
pub struct RequestContextBuilder {
    log_id: Option<String>,
    user_id: Option<String>,
    username: Option<String>,
    organization_id: Option<String>,
    caller_organization_id: Option<String>,
    user_role: Option<i32>,
    caller_type: Option<CallerType>,
    agent_id: Option<String>,
    task_id: Option<String>,
    project_id: Option<String>,
    model_provider_id: Option<String>,
    model_name: Option<String>,
    tool_call_id: Option<String>,
    tool_call_id_preallocated: bool,
    trigger_message_id: Option<String>,
    call_profile: CallProfile,
    match_vars: BTreeMap<String, String>,
    storage: Option<Storage>,
}

impl std::fmt::Debug for RequestContextBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestContextBuilder")
            .field("log_id", &self.log_id)
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("organization_id", &self.organization_id)
            .field("caller_organization_id", &self.caller_organization_id)
            .field("user_role", &self.user_role)
            .field("caller_type", &self.caller_type)
            .field("agent_id", &self.agent_id)
            .field("task_id", &self.task_id)
            .field("project_id", &self.project_id)
            .field("model_provider_id", &self.model_provider_id)
            .field("model_name", &self.model_name)
            .field("tool_call_id", &self.tool_call_id)
            .field("trigger_message_id", &self.trigger_message_id)
            .field("call_profile", &self.call_profile)
            .field("match_vars", &RedactedMatchVars(&self.match_vars))
            .field("storage", &self.storage)
            .finish()
    }
}

impl RequestContextBuilder {
    pub fn new() -> Self {
        Self {
            log_id: None,
            user_id: None,
            username: None,
            organization_id: None,
            caller_organization_id: None,
            user_role: None,
            caller_type: None,
            agent_id: None,
            task_id: None,
            project_id: None,
            model_provider_id: None,
            model_name: None,
            tool_call_id: None,
            tool_call_id_preallocated: false,
            trigger_message_id: None,
            call_profile: CallProfile::default(),
            match_vars: BTreeMap::new(),
            storage: None,
        }
    }

    pub fn log_id(mut self, log_id: impl Into<String>) -> Self {
        self.log_id = Some(log_id.into());
        self
    }

    /// 清空随单次运行变化的字段（消息 / 项目 / 任务 / 归属用户 / 组织 / 模型等）
    ///
    /// 用于把常驻基准上下文还原为中性基底，再按新消息重新绑定，避免上一轮
    /// 的用户 / 项目 / 任务 / 触发消息残留到下一轮。
    pub(crate) fn reset_run_scope(mut self) -> Self {
        self.user_id = None;
        self.username = None;
        self.organization_id = None;
        self.caller_organization_id = None;
        self.user_role = None;
        self.caller_type = None;
        self.agent_id = None;
        self.task_id = None;
        self.project_id = None;
        self.model_provider_id = None;
        self.model_name = None;
        self.tool_call_id = None;
        self.tool_call_id_preallocated = false;
        self.trigger_message_id = None;
        self
    }

    pub fn user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    pub fn username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    pub fn organization_id(mut self, organization_id: impl Into<String>) -> Self {
        self.organization_id = Some(organization_id.into());
        self
    }

    pub fn user_role(mut self, role: i32) -> Self {
        self.user_role = Some(role);
        self
    }

    /// 设置调用方类型
    pub fn caller_type(mut self, ct: CallerType) -> Self {
        self.caller_type = Some(ct);
        self
    }

    /// 条件设置调用方类型（None 时跳过）
    pub fn try_caller_type(mut self, ct: Option<impl Into<CallerType>>) -> Self {
        if let Some(c) = ct {
            self.caller_type = Some(c.into());
        }
        self
    }

    pub fn agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }

    pub fn task_id(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    pub fn project_id(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    pub fn model_provider_id(mut self, model_provider_id: impl Into<String>) -> Self {
        self.model_provider_id = Some(model_provider_id.into());
        self
    }

    pub fn model_name(mut self, model_name: impl Into<String>) -> Self {
        self.model_name = Some(model_name.into());
        self
    }

    pub fn tool_call_id(mut self, tool_call_id: impl Into<String>) -> Self {
        self.tool_call_id = Some(tool_call_id.into());
        self
    }

    /// 标记 `tool_call_id` 是预分配的（非业务幂等键）——见字段文档
    pub fn tool_call_id_preallocated(mut self, preallocated: bool) -> Self {
        self.tool_call_id_preallocated = preallocated;
        self
    }

    /// 设置本次唤醒的入口消息 ID（消息链锚点，见字段说明）
    pub fn trigger_message_id(mut self, message_id: impl Into<String>) -> Self {
        self.trigger_message_id = Some(message_id.into());
        self
    }

    /// 设置工具调用可观测档位（高频快判链路传 Lightweight，见 [`CallProfile`]）
    pub fn call_profile(mut self, profile: CallProfile) -> Self {
        self.call_profile = profile;
        self
    }

    /// 设置对局上下文变量（Reflex 对局内从产物 `artifact.match` 注入）
    pub fn match_vars(mut self, match_vars: BTreeMap<String, String>) -> Self {
        self.match_vars = match_vars;
        self
    }

    pub fn try_user_id(mut self, user_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = user_id {
            self.user_id = Some(v.into());
        }
        self
    }

    pub fn try_username(mut self, username: Option<impl Into<String>>) -> Self {
        if let Some(v) = username {
            self.username = Some(v.into());
        }
        self
    }

    pub fn try_organization_id(mut self, organization_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = organization_id {
            self.organization_id = Some(v.into());
        }
        self
    }

    pub fn try_caller_organization_id(
        mut self,
        caller_organization_id: Option<impl Into<String>>,
    ) -> Self {
        if let Some(v) = caller_organization_id {
            self.caller_organization_id = Some(v.into());
        }
        self
    }

    pub fn try_user_role(mut self, user_role: Option<i32>) -> Self {
        if let Some(v) = user_role {
            self.user_role = Some(v);
        }
        self
    }

    pub fn try_agent_id(mut self, agent_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = agent_id {
            self.agent_id = Some(v.into());
        }
        self
    }

    pub fn try_task_id(mut self, task_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = task_id {
            self.task_id = Some(v.into());
        }
        self
    }

    pub fn try_project_id(mut self, project_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = project_id {
            self.project_id = Some(v.into());
        }
        self
    }

    pub fn try_model_provider_id(mut self, model_provider_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = model_provider_id {
            self.model_provider_id = Some(v.into());
        }
        self
    }

    pub fn try_model_name(mut self, model_name: Option<impl Into<String>>) -> Self {
        if let Some(v) = model_name {
            self.model_name = Some(v.into());
        }
        self
    }

    pub fn try_tool_call_id(mut self, tool_call_id: Option<impl Into<String>>) -> Self {
        if let Some(v) = tool_call_id {
            self.tool_call_id = Some(v.into());
        }
        self
    }

    pub fn storage(mut self, storage: Storage) -> Self {
        self.storage = Some(storage);
        self
    }

    pub fn build(self) -> RequestContext {
        RequestContext {
            log_id: self.log_id.unwrap_or_else(RequestContext::generate_log_id),
            user_id: self.user_id,
            username: self.username,
            organization_id: self.organization_id,
            caller_organization_id: self.caller_organization_id,
            user_role: self.user_role,
            caller_type: self.caller_type.unwrap_or_default(),
            agent_id: self.agent_id,
            task_id: self.task_id,
            project_id: self.project_id,
            model_provider_id: self.model_provider_id,
            model_name: self.model_name,
            tool_call_id: self.tool_call_id,
            tool_call_id_preallocated: self.tool_call_id_preallocated,
            trigger_message_id: self.trigger_message_id,
            call_profile: self.call_profile,
            match_vars: self.match_vars,
            storage: self.storage.unwrap_or_else(|| storage::get().clone()),
        }
    }
}

impl Default for RequestContextBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestContext {
    /// 创建一个新的 Builder（从零构建）
    pub fn builder() -> RequestContextBuilder {
        RequestContextBuilder::new()
    }

    /// 从当前上下文克隆后创建 Builder（扩展已有上下文）
    pub fn to_builder(&self) -> RequestContextBuilder {
        RequestContextBuilder {
            log_id: Some(self.log_id.clone()),
            user_id: self.user_id.clone(),
            username: self.username.clone(),
            organization_id: self.organization_id.clone(),
            caller_organization_id: self.caller_organization_id.clone(),
            user_role: self.user_role,
            caller_type: Some(self.caller_type),
            agent_id: self.agent_id.clone(),
            task_id: self.task_id.clone(),
            project_id: self.project_id.clone(),
            model_provider_id: self.model_provider_id.clone(),
            model_name: self.model_name.clone(),
            tool_call_id: self.tool_call_id.clone(),
            tool_call_id_preallocated: self.tool_call_id_preallocated,
            trigger_message_id: self.trigger_message_id.clone(),
            call_profile: self.call_profile,
            match_vars: self.match_vars.clone(),
            storage: Some(self.storage.clone()),
        }
    }

    /// 从 header 中提取上下文
    pub fn from_headers(headers: &http::HeaderMap) -> Self {
        // 1. 优先从 header 获取 log_id
        let log_id = headers
            .get(http_header::LOG_ID)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .map(|s| s.to_string());

        // 2. 从 header 获取用户信息
        let user_id = headers
            .get(http_header::USER_ID)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .map(|s| s.to_string());

        let username = headers
            .get(http_header::USERNAME)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .map(|s| s.to_string());

        // 3. 从 header 获取组织 ID（后续 JWT 解析结果会覆盖）
        let organization_id = headers
            .get(http_header::ORGANIZATION_ID)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .map(|s| s.to_string());

        // 4. 从 header 获取用户角色（JWT 中间件注入的 X-User-Role 数值）
        let user_role = headers
            .get(http_header::USER_ROLE)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .and_then(|s| s.parse::<i32>().ok());

        // 5. 解析 caller_type：优先从 X-Caller-Type header 读取
        let caller_type = headers
            .get(http_header::CALLER_TYPE)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .map(|s| match s.to_lowercase().as_str() {
                "user" | "0" => CallerType::User,
                "agent" | "1" => CallerType::Agent,
                "system" | "2" => CallerType::System,
                _ => CallerType::User,
            })
            .unwrap_or(CallerType::User);

        let mut builder = Self::builder();
        if let Some(id) = log_id {
            builder = builder.log_id(id);
        }
        if let Some(id) = user_id {
            builder = builder.user_id(id);
        }
        if let Some(name) = username {
            builder = builder.username(name);
        }
        if let Some(id) = organization_id {
            builder = builder.organization_id(id);
        }
        // 5.5 调用方所属组织（R3 计量地基：JWT 中间件注入，存量请求无此 header）
        let caller_organization_id = headers
            .get(http_header::CALLER_ORGANIZATION_ID)
            .and_then(|v: &http::HeaderValue| v.to_str().ok())
            .map(|s| s.to_string());
        if let Some(id) = caller_organization_id {
            builder = builder.try_caller_organization_id(Some(id));
        }
        if let Some(role) = user_role {
            builder = builder.user_role(role);
        }
        builder = builder.caller_type(caller_type);
        builder.build()
    }

    /// 生成新的上下文（带自动生成的 log_id）
    pub fn new(user_id: Option<String>, username: Option<String>) -> Self {
        let mut builder = Self::builder();
        if let Some(id) = user_id {
            builder = builder.user_id(id);
        }
        if let Some(name) = username {
            builder = builder.username(name);
        }
        builder.build()
    }

    /// 创建 System 调用方的 ctx（用于 Cron、A2A 回调、AOP 调度等系统触发场景）
    pub fn new_system() -> Self {
        Self::builder().caller_type(CallerType::System).build()
    }

    /// 从指定 Storage 创建上下文（测试辅助，由 test_support 调用）
    pub fn from_storage(user_id: &str, storage: Storage) -> Self {
        Self::builder()
            .user_id(user_id.to_string())
            .storage(storage)
            .build()
    }

    /// 生成新的 log_id
    ///
    /// 格式：年月日时分秒毫秒3位随机数，直接拼接无分隔符
    /// 示例：20260331011345000123
    pub fn generate_log_id() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};

        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();

        let secs = now.as_secs();
        let millis = now.subsec_millis();
        let random = rand_simple() % 1000; // 3位随机数

        // 格式：YYYYMMDDHHmmssSSSXXX（年月日时分秒毫秒3位随机）
        // 2026 03 31 01 13 45 000 123 -> 20260331011345000123
        format!("{}{:03}{:03}", format_timestamp(secs), millis, random)
    }

    /// 获取当前用户 ID（未登录返回空字符串）
    pub fn uid(&self) -> String {
        self.user_id.clone().unwrap_or_default()
    }

    /// 获取用户名（未登录返回空字符串）
    pub fn uname(&self) -> String {
        self.username.clone().unwrap_or_default()
    }

    /// 获取当前 Agent ID
    pub fn agent_id(&self) -> Option<&String> {
        self.agent_id.as_ref()
    }

    /// 获取本次唤醒的入口消息 ID（消息链锚点）
    pub fn trigger_message_id(&self) -> Option<&String> {
        self.trigger_message_id.as_ref()
    }

    /// `tool_call_id` 是否为预分配（见字段文档）
    pub fn tool_call_id_preallocated(&self) -> bool {
        self.tool_call_id_preallocated
    }

    /// 工具调用可观测档位（轻量链路跳过 AOP 打点，见 [`CallProfile`]）
    pub fn call_profile(&self) -> CallProfile {
        self.call_profile
    }

    /// 对局上下文变量（Reflex 产物 `artifact.match`）
    pub fn match_vars(&self) -> &BTreeMap<String, String> {
        &self.match_vars
    }

    /// 获取当前 Task ID
    pub fn task_id(&self) -> Option<&String> {
        self.task_id.as_ref()
    }

    /// 获取当前 Project ID
    pub fn project_id(&self) -> Option<&String> {
        self.project_id.as_ref()
    }

    /// 获取当前 Organization ID
    pub fn organization_id(&self) -> Option<&String> {
        self.organization_id.as_ref()
    }

    /// 获取调用方所属组织 ID（R3 计量维度；未注入时回退 organization_id）
    pub fn caller_organization_id(&self) -> Option<&String> {
        self.caller_organization_id
            .as_ref()
            .or(self.organization_id.as_ref())
    }

    /// 获取当前 User Role（数值，对应 UserRole 枚举）
    pub fn user_role(&self) -> Option<i32> {
        self.user_role
    }

    /// 获取调用方类型
    pub fn caller_type(&self) -> CallerType {
        self.caller_type
    }

    /// 获取调用方 ID（用于 stats operator_id 等场景）
    ///
    /// - Agent → agent_id
    /// - User → user_id
    /// - System → None（系统触发无操作者 ID）
    pub fn caller_id(&self) -> Option<String> {
        match self.caller_type {
            CallerType::Agent => self.agent_id.clone(),
            CallerType::User => self.user_id.clone(),
            CallerType::System => None,
        }
    }

    /// 获取调用方 ID，System 场景回退为 "system"（用于审计字段 created_by / modified_by 等）
    ///
    /// ⚠️ 消息发送的发送方请用 [`Self::message_sender_id`]：后台唤醒场景
    /// `caller_type` 是 System 但**确实有**执行者（被唤醒的 Agent），本方法会丢掉它。
    pub fn caller_id_or_system(&self) -> String {
        self.caller_id().unwrap_or_else(|| "system".to_string())
    }

    /// 消息发送方 ID（用于 `MessagePo.from_id`）
    ///
    /// 取值优先 `agent_id`：消息唤醒的消费侧 `rebuild_context` 会把**被唤醒的
    /// Agent**（`to_id`，即项目 / 任务的 owner Agent）写进 `agent_id`——无论触发
    /// 消息来自用户中继、协作 Agent 还是系统——而 `caller_type` 未必是 Agent
    /// （System 来源的存量消息、后台触发场景）。若走 `caller_id()`，System 分支
    /// 会拿到 `None`，消息 `from_id` 落成字面量 `"system"`（一个不存在的 Agent），
    /// 用户侧会看到「来自 system 的消息」。
    ///
    /// 其余场景回退顺序不变：User → `user_id`（前端直调），确实无 Agent / 用户
    /// 上下文（纯定时任务）才回退 `"system"`。
    pub fn message_sender_id(&self) -> String {
        self.agent_id
            .clone()
            .or_else(|| self.caller_id())
            .unwrap_or_else(|| "system".to_string())
    }

    /// 消息发送方角色（用于 `MessagePo.from_role`），与 [`Self::message_sender_id`] 配套
    ///
    /// 规则与 `message_sender_id` 对齐：`agent_id` 有值即视为 Agent 发送（后台唤醒
    /// 场景 `caller_type` 是 System 但执行者是被唤醒的 Agent，from_id 已是真实
    /// Agent，from_role 若仍落 System 会出现「Agent ID + System 角色」的错位记录）。
    /// ⚠️ 角色必须跟 [`Self::message_sender_id`] 实际取到的 ID 对齐：ID 落 `system`
    /// 哨兵（调用方缺 ID）时恒为 `System`，否则写出 `from_id=system + from_role=User`
    /// / `Agent` 的错位记录。其余场景按 ID 来源判：`agent_id` 有值即 `Agent`，
    /// 无则回退 `caller_role()`（User / System 原样）。
    pub fn message_sender_role(&self) -> MessageRole {
        let sender_id = self.message_sender_id();
        if common::constants::message::is_system_sender(&sender_id) {
            MessageRole::System
        } else if self.agent_id.is_some() {
            MessageRole::Agent
        } else {
            self.caller_role()
        }
    }

    /// 调用方类型映射为 MessageRole（用于消息发送 from_role 场景）
    pub fn caller_role(&self) -> MessageRole {
        match self.caller_type {
            CallerType::Agent => MessageRole::Agent,
            CallerType::User => MessageRole::User,
            CallerType::System => MessageRole::System,
        }
    }

    /// 获取当前 User ID
    pub fn user_id(&self) -> Option<&String> {
        self.user_id.as_ref()
    }

    /// 获取当前 Model Provider ID
    pub fn model_provider_id(&self) -> Option<&String> {
        self.model_provider_id.as_ref()
    }

    /// 获取当前 Model 名称
    pub fn model_name(&self) -> Option<&String> {
        self.model_name.as_ref()
    }

    /// 获取当前工具调用 ID（由 ToolCallDao::execute 注入，或业务指定作为幂等键）
    pub fn tool_call_id(&self) -> Option<&String> {
        self.tool_call_id.as_ref()
    }

    /// 获取 DB pool
    pub fn db_pool(&self) -> &SqlitePool {
        // 从统一 Storage 获取，保持向后兼容
        self.storage.sqlite()
    }

    /// 获取向量存储（统一 Trait 接口）
    pub fn vector_store(&self) -> Arc<dyn VectorStore> {
        self.storage.vector().clone()
    }

    /// 获取统一存储门面
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// 获取统计模块
    pub fn stats(&self) -> &crate::pkg::stats::Stats {
        self.storage.stats()
    }

    /// 安全获取统计模块（返回 Option，避免未初始化时 panic）
    pub fn stats_opt(&self) -> Option<&crate::pkg::stats::Stats> {
        self.storage.stats_opt()
    }

    /// 生成可通过 AOP 事件传输的子 context（主 context 的可序列化衍生子集）
    ///
    /// 仅抽取可序列化、可用于链路串联的关键标识字段（见 [`ContextCarrier`]）。
    /// storage 等基础设施不可序列化，不携带；消费侧还原时会用全局 storage 兜底。
    /// **单次调用级字段（如 `tool_call_id`）不在其中**——理由见 [`ContextCarrier`] 的红线说明。
    pub fn to_carrier(&self) -> ContextCarrier {
        ContextCarrier::from_context(self)
    }

    /// 基础上下文 → 子进程环境变量对（env 是 context 的又一种载体）
    ///
    /// 凡需要起子进程、或向外部透传「我是谁 / 我在替谁干活」的地方
    /// （`shell_env::resolve` 的末位注入、git 辅助子进程、脚本自省运行环境）
    /// 都从这里取值，**不要在别处手搓 `AI_ORZ_*` 键名**。
    ///
    /// # 契约（写死，勿再漂移）
    ///
    /// - **只放标识字段**：不查库、不解析凭据、不做策略裁决。与
    ///   `credential_requirements` 通道**正交**：那条管「工具需要什么值、从哪取」，
    ///   本方法回答「平台自己是谁」。二者不重叠、不互相覆盖。
    /// - **`None` / 空白串不产出该变量**：不写空串。空串会让下游两种判据给出相反
    ///   结论（`env | grep AI_ORZ_PROJECT_ID` 命中 vs `[ -z "$AI_ORZ_PROJECT_ID" ]` 为真），
    ///   缺变量只有一种解释。
    /// - **`tool_call_id` 在此是正确用法**：[`ContextCarrier`] 禁它是防跨链路污染
    ///   （随 carrier 流转会传给下游并再也换不掉）；env 只作用于本次子进程，
    ///   恰好是「单次调用级」该出现的地方。
    /// - `model_provider_id` / `model_name` 不属于基础身份，不入本集合（留作扩展点）。
    pub fn base_env(&self) -> Vec<(&'static str, String)> {
        let mut env: Vec<(&'static str, String)> = Vec::with_capacity(9);
        push_env(&mut env, ENV_LOG_ID, Some(self.log_id.as_str()));
        push_env(&mut env, ENV_CALLER_TYPE, Some(self.caller_type.as_str()));
        push_env(&mut env, ENV_USER_ID, self.user_id.as_deref());
        push_env(&mut env, ENV_USERNAME, self.username.as_deref());
        push_env(
            &mut env,
            ENV_ORGANIZATION_ID,
            self.organization_id.as_deref(),
        );
        push_env(&mut env, ENV_AGENT_ID, self.agent_id.as_deref());
        push_env(&mut env, ENV_PROJECT_ID, self.project_id.as_deref());
        push_env(&mut env, ENV_TASK_ID, self.task_id.as_deref());
        push_env(&mut env, ENV_TOOL_CALL_ID, self.tool_call_id.as_deref());
        env
    }
}

// ==================== 基础身份环境变量（`base_env` 的产出契约）====================
//
// 键名是**平台与脚本之间的公开契约**：git commit-msg hook、worktree 脚本、
// 子进程自省代码都按这些名字读取，改动等于破坏兼容，只能新增不能改名。

/// 日志追踪 ID（恒有）
pub const ENV_LOG_ID: &str = "AI_ORZ_LOG_ID";
/// 调用方类型（`User` / `Agent` / `System`，恒有）
pub const ENV_CALLER_TYPE: &str = "AI_ORZ_CALLER_TYPE";
/// 用户 ID
pub const ENV_USER_ID: &str = "AI_ORZ_USER_ID";
/// 用户名
pub const ENV_USERNAME: &str = "AI_ORZ_USERNAME";
/// 组织 ID
pub const ENV_ORGANIZATION_ID: &str = "AI_ORZ_ORGANIZATION_ID";
/// Agent ID
pub const ENV_AGENT_ID: &str = "AI_ORZ_AGENT_ID";
/// Project ID
pub const ENV_PROJECT_ID: &str = "AI_ORZ_PROJECT_ID";
/// Task ID
pub const ENV_TASK_ID: &str = "AI_ORZ_TASK_ID";
/// 工具调用 ID（单次调用级；仅 env 载体可用，见 `base_env` 契约）
pub const ENV_TOOL_CALL_ID: &str = "AI_ORZ_TOOL_CALL_ID";

/// 追加一条 env：`None` / 空白串不产出（见 [`RequestContext::base_env`] 契约）
fn push_env(env: &mut Vec<(&'static str, String)>, key: &'static str, value: Option<&str>) {
    let Some(value) = value else { return };
    let trimmed = value.trim();
    if !trimmed.is_empty() {
        env.push((key, trimmed.to_string()));
    }
}

// ==================== Context Carrier（事件可传输上下文子集）====================

/// 事件 JSON 顶层注入 key：可传输子 context
pub const AOP_CONTEXT_CARRIER_KEY: &str = "context_carrier";

/// 可通过 AOP 事件传输的上下文子集（[`RequestContext`] 的可序列化衍生）。
///
/// 作用：在生产者→消费者边界，把主 context 中“可序列化、可传输”的关键标识字段
/// 抽出来随事件一起流转，消费侧据此重建出与生产者同源的 [`RequestContext`]，
/// 从而把整条链路（log_id 等）串联起来排查问题。
///
/// 【红线】只允许放「链路级」字段——即同一条链路内恒定不变的标识
/// （log_id、归属组织/用户/Agent/项目/任务、调用方类型、模型配置）。
/// **禁止放「单次调用级」字段**：这类字段每次业务动作都要换新值，一旦随 carrier 流转，
/// 下游消费者与其唤醒出来的 Agent 会整体继承生产者那一次的值，且此后不断被再传播，
/// 永远换不掉。典型反面案例是 `tool_call_id`（见 [`RequestContext`] 同名字段的说明）。
///
/// 【扩展点】后续要新增可传递字段，只需：
/// 1. 在此结构体增加字段；
/// 2. 在 [`RequestContext::to_carrier`] 中写入；
/// 3. 在 [`ContextCarrier::into_context`] 中读出（infra 字段 storage 由全局兜底）。
/// 4. 业务事件结构体与消费者实现均无需改动。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextCarrier {
    /// 日志追踪 ID（链路串联主键）
    pub log_id: String,
    /// 当前用户 ID
    pub user_id: Option<String>,
    /// 当前用户名
    pub username: Option<String>,
    /// 当前组织 ID
    pub organization_id: Option<String>,
    /// 调用方所属组织 ID（R3 计量地基）
    pub caller_organization_id: Option<String>,
    /// 当前用户角色（数值）
    pub user_role: Option<i32>,
    /// 调用方类型
    pub caller_type: CallerType,
    /// 当前 Agent ID
    pub agent_id: Option<String>,
    /// 当前 Task ID
    pub task_id: Option<String>,
    /// 当前 Project ID
    pub project_id: Option<String>,
    /// 当前 Model Provider ID
    pub model_provider_id: Option<String>,
    /// 当前 Model 名称
    pub model_name: Option<String>,
}

impl ContextCarrier {
    /// 从主 context 生成可传输子 context（抽取可序列化标识字段）
    pub fn from_context(ctx: &RequestContext) -> Self {
        Self {
            log_id: ctx.log_id.clone(),
            user_id: ctx.user_id.clone(),
            username: ctx.username.clone(),
            organization_id: ctx.organization_id.clone(),
            caller_organization_id: ctx.caller_organization_id.clone(),
            user_role: ctx.user_role,
            caller_type: ctx.caller_type,
            agent_id: ctx.agent_id.clone(),
            task_id: ctx.task_id.clone(),
            project_id: ctx.project_id.clone(),
            model_provider_id: ctx.model_provider_id.clone(),
            model_name: ctx.model_name.clone(),
        }
    }

    /// 从事件 JSON 顶层提取 carrier（缺失或解析失败返回 None）
    pub fn from_json(event_json: &serde_json::Value) -> Option<Self> {
        event_json
            .get(AOP_CONTEXT_CARRIER_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// 还原为主 context（storage 由全局 storage 兜底）
    pub fn into_context(self) -> RequestContext {
        RequestContext::builder()
            .log_id(self.log_id)
            .try_user_id(self.user_id)
            .try_username(self.username)
            .try_organization_id(self.organization_id)
            .try_caller_organization_id(self.caller_organization_id)
            .try_user_role(self.user_role)
            .caller_type(self.caller_type)
            .try_agent_id(self.agent_id)
            .try_task_id(self.task_id)
            .try_project_id(self.project_id)
            .try_model_provider_id(self.model_provider_id)
            .try_model_name(self.model_name)
            .build()
    }
}

/// 格式化时间戳为 YYYYMMDDHHmmss
pub fn format_timestamp(secs: u64) -> String {
    // 将 Unix 时间戳转换为格式化字符串
    let days = secs / 86400;
    let remaining = secs % 86400;
    let hours = remaining / 3600;
    let minutes = (remaining % 3600) / 60;
    let seconds = remaining % 60;

    // 简化：直接用纳秒构造
    // 更准确的方式是使用 chrono，但为了减少依赖，我们手动计算
    // 从 1970-01-01 开始计算
    let total_days = days as i64;

    // 基准日期 1970-01-01
    let mut year = 1970;
    let mut month = 1;
    let mut day = 1;

    // 加上天数
    let mut d = total_days;
    while d >= 365 {
        let leap = if is_leap_year(year) { 366 } else { 365 };
        if d >= leap {
            d -= leap;
            year += 1;
        } else {
            break;
        }
    }

    let days_in_months = if is_leap_year(year) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };

    for (i, &dim) in days_in_months.iter().enumerate() {
        if d < dim {
            month = i + 1;
            day = d + 1;
            break;
        }
        d -= dim;
    }

    format!(
        "{}{:02}{:02}{:02}{:02}{:02}",
        year, month, day, hours, minutes, seconds
    )
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// 生成简单随机数
fn rand_simple() -> u32 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hash, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};
    let state = RandomState::new();
    let mut hasher = state.build_hasher();
    SystemTime::now().hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    let time2 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u32;
    time2.wrapping_add(hasher.finish() as u32)
}

// ==================== 上下文增强 ====================

/// 上下文增强 trait
///
/// 实体自己声明如何把字段注入到 RequestContextBuilder。
/// 字段映射规则集中在实体定义处，调用方通过 `enrich_ctx!` 宏串联。
///
/// 【覆盖规则】
/// - 实体字段有值（Some）时，覆盖 builder 中已有的值
/// - 实体字段为 None 时，跳过，保留 builder 中已有值
///
/// 符合树形扩散模型：越靠近数据层的信息优先级越高。
///
/// 【设计约束】
/// 上下文只存简单信息（ID、名称等），业务实体通过方法参数显式传递。
/// RequestContext 永远不依赖 models 模块，避免循环引用。
pub trait EnrichContext {
    /// 将实体字段注入 builder，返回新的 builder
    fn enrich(&self, builder: RequestContextBuilder) -> RequestContextBuilder;
}

/// 上下文增强宏
///
/// 接受一个 ctx 和多个实体，依次调用每个实体的 `enrich` 方法，
/// 最后生成新的 RequestContext。
///
/// 【用法】
/// ```text
/// let new_ctx = enrich_ctx!(&ctx, &agent, &project, &task);
/// ```
///
/// 等价于：
/// ```text
/// let mut builder = ctx.to_builder();
/// builder = agent.enrich(builder);
/// builder = project.enrich(builder);
/// builder = task.enrich(builder);
/// let new_ctx = builder.build();
/// ```
#[macro_export]
macro_rules! enrich_ctx {
    ($ctx:expr, $($entity:expr),* $(,)?) => {{
        use $crate::pkg::request_context::EnrichContext;
        let mut builder = ($ctx).to_builder();
        $(
            builder = ($entity).enrich(builder);
        )*
        builder.build()
    }};
}

#[cfg(test)]
mod caller_org_tests {
    use super::*;
    use common::constants::http_header;

    /// R3：JWT 中间件注入的 X-Caller-Organization-Id 应进入 RequestContext
    #[tokio::test]
    async fn test_from_headers_reads_caller_organization_id() {
        crate::pkg::storage::test_support::init_for_test().await;
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http_header::CALLER_ORGANIZATION_ID,
            http::HeaderValue::from_static("org-caller-1"),
        );
        headers.insert(
            http_header::ORGANIZATION_ID,
            http::HeaderValue::from_static("org-target-1"),
        );

        let ctx = RequestContext::from_headers(&headers);
        assert_eq!(ctx.organization_id(), Some(&"org-target-1".to_string()));
        assert_eq!(
            ctx.caller_organization_id(),
            Some(&"org-caller-1".to_string())
        );
    }

    /// R3：未注入 header（存量请求/系统路径）时回退 organization_id，不为 None
    #[tokio::test]
    async fn test_caller_organization_id_falls_back() {
        crate::pkg::storage::test_support::init_for_test().await;
        let ctx = RequestContext::builder()
            .organization_id("org-home-1")
            .build();
        assert_eq!(
            ctx.caller_organization_id(),
            Some(&"org-home-1".to_string())
        );

        let ctx_empty = RequestContext::new_system();
        assert_eq!(ctx_empty.caller_organization_id(), None);
    }

    /// carrier 只承载「链路级」字段：`log_id` 往返保持，`tool_call_id` **不得**被传播。
    ///
    /// 回归护栏：`tool_call_id` 若随事件流转，下游消费者与其唤醒的 Agent 会继承生产者
    /// 那一次的 id，表现为「一条链路上所有工具调用共用一个 call_id」——工具调用记录页
    /// 会出现多条记录跳同一条详情、列表展开串味，且 DAO 的业务幂等分支被误开。
    #[tokio::test]
    async fn test_carrier_does_not_propagate_tool_call_id() {
        crate::pkg::storage::test_support::init_for_test().await;
        let ctx = RequestContext::builder()
            .log_id("log-chain-1")
            .tool_call_id("call-per-execution-1")
            .build();
        assert_eq!(
            ctx.tool_call_id(),
            Some(&"call-per-execution-1".to_string())
        );

        let json = serde_json::to_value(ctx.to_carrier()).expect("carrier serialize");
        let event = serde_json::json!({ AOP_CONTEXT_CARRIER_KEY: json });
        let restored = ContextCarrier::from_json(&event)
            .expect("carrier present")
            .into_context();

        // 链路级字段照常串联
        assert_eq!(restored.log_id, "log-chain-1");
        // 单次调用级字段不得被继承（继承 = 下游再也换不掉这个 call_id）
        assert_eq!(restored.tool_call_id(), None);
    }

    /// R3：carrier 往返保持调用方组织字段（AOP 事件链路不丢）
    #[tokio::test]
    async fn test_carrier_roundtrip_preserves_caller_org() {
        crate::pkg::storage::test_support::init_for_test().await;
        let ctx = RequestContext::builder()
            .organization_id("org-target-1")
            .try_caller_organization_id(Some("org-caller-1"))
            .build();
        let json = serde_json::to_value(ctx.to_carrier()).expect("carrier serialize");
        // from_json 从事件 JSON 顶层的 context_carrier key 提取（模拟 AOP 事件包裹）
        let event = serde_json::json!({ AOP_CONTEXT_CARRIER_KEY: json });
        let restored = ContextCarrier::from_json(&event)
            .expect("carrier present")
            .into_context();
        assert_eq!(
            restored.caller_organization_id(),
            Some(&"org-caller-1".to_string())
        );
    }
}

#[cfg(test)]
mod sender_id_tests {
    use super::*;

    /// `builder().build()` 依赖全局 storage，测试需先初始化
    async fn init() {
        crate::pkg::storage::test_support::init_for_test().await;
    }

    /// 后台唤醒：caller_type=System 但执行者是被唤醒的 Agent
    /// （消费侧 rebuild_context 会写入 message.po.to_id）
    /// → 消息发送方取 agent_id，角色落 Agent，不能落成字面量 "system" / System 角色
    #[tokio::test]
    async fn message_sender_id_uses_agent_for_background_wakeup() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::System)
            .agent_id("agt-owner-1")
            .build();
        assert_eq!(ctx.message_sender_id(), "agt-owner-1");
        assert_eq!(ctx.message_sender_role(), MessageRole::Agent);
        // 对照组：审计字段用的 caller_id_or_system 仍按「系统触发」记录，行为不变
        assert_eq!(ctx.caller_id_or_system(), "system");
    }

    /// Agent 直接执行（HTTP / 工具直调）→ agent_id
    #[tokio::test]
    async fn message_sender_id_uses_agent_id_for_agent_caller() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::Agent)
            .agent_id("agt-2")
            .build();
        assert_eq!(ctx.message_sender_id(), "agt-2");
    }

    /// 前端直调（User 调用方，无 agent_id）→ user_id
    #[tokio::test]
    async fn message_sender_id_falls_back_to_user_id() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::User)
            .user_id("user-3")
            .build();
        assert_eq!(ctx.message_sender_id(), "user-3");
    }

    /// 确实无 Agent / 用户上下文（纯定时任务）才回退 "system"
    #[tokio::test]
    async fn message_sender_id_falls_back_to_system() {
        init().await;
        let ctx = RequestContext::new_system();
        assert_eq!(ctx.message_sender_id(), "system");
        assert_eq!(ctx.message_sender_role(), MessageRole::System);
    }

    /// User 直调（无 agent_id）→ 角色回退 caller_role()，落 User
    #[tokio::test]
    async fn message_sender_role_falls_back_to_caller_role() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::User)
            .user_id("user-3")
            .build();
        assert_eq!(ctx.message_sender_role(), MessageRole::User);
    }

    /// 回归：`caller_type=User` 却没带 `user_id` ⇒ ID 落 `system` 哨兵，角色必须
    /// 同步回 System，不能写出 `from_id=system + from_role=User` 的错位记录。
    #[tokio::test]
    async fn message_sender_role_matches_system_sentinel_when_user_id_missing() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::User)
            .build();
        assert_eq!(ctx.message_sender_id(), "system");
        assert_eq!(ctx.message_sender_role(), MessageRole::System);

        // Agent 调用方同样可能缺 ID：ID 落哨兵时角色也不能停在 Agent
        let ctx = RequestContext::builder()
            .caller_type(CallerType::Agent)
            .build();
        assert_eq!(ctx.message_sender_id(), "system");
        assert_eq!(ctx.message_sender_role(), MessageRole::System);
    }
}

#[cfg(test)]
mod base_env_tests {
    use super::*;

    /// `builder().build()` 依赖全局 storage，测试需先初始化
    async fn init() {
        crate::pkg::storage::test_support::init_for_test().await;
    }

    /// 全字段齐全时：9 个变量一个不少，且顺序/键名与契约一致
    #[tokio::test]
    async fn base_env_covers_all_identifier_fields() {
        init().await;
        let ctx = RequestContext::builder()
            .log_id("log-1".to_string())
            .caller_type(CallerType::Agent)
            .user_id("u1")
            .username("aman")
            .organization_id("org-1")
            .agent_id("a1")
            .project_id("p1")
            .task_id("t1")
            .tool_call_id("call-1")
            .build();
        let env = ctx.base_env();

        assert_eq!(
            env,
            vec![
                (ENV_LOG_ID, "log-1".to_string()),
                (ENV_CALLER_TYPE, "Agent".to_string()),
                (ENV_USER_ID, "u1".to_string()),
                (ENV_USERNAME, "aman".to_string()),
                (ENV_ORGANIZATION_ID, "org-1".to_string()),
                (ENV_AGENT_ID, "a1".to_string()),
                (ENV_PROJECT_ID, "p1".to_string()),
                (ENV_TASK_ID, "t1".to_string()),
                (ENV_TOOL_CALL_ID, "call-1".to_string()),
            ]
        );
    }

    /// 契约：`None` 与空白串都**不产出**该变量（不写空串，避免下游判据二义）
    #[tokio::test]
    async fn base_env_omits_none_and_blank_values() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::System)
            .project_id("   ")
            .task_id("")
            .build();
        let env = ctx.base_env();

        let keys: Vec<&str> = env.iter().map(|(key, _)| *key).collect();
        assert!(keys.contains(&ENV_LOG_ID), "log_id 恒有");
        assert!(keys.contains(&ENV_CALLER_TYPE), "caller_type 恒有");
        for absent in [
            ENV_USER_ID,
            ENV_USERNAME,
            ENV_ORGANIZATION_ID,
            ENV_AGENT_ID,
            ENV_PROJECT_ID,
            ENV_TASK_ID,
            ENV_TOOL_CALL_ID,
        ] {
            assert!(!keys.contains(&absent), "{absent} 不应产出（None / 空白）");
        }
        assert!(
            env.iter().all(|(_, value)| !value.trim().is_empty()),
            "任何值都不应为空白串"
        );
    }

    /// 值两端空白被裁剪（env 值进 shell 后不再有机会 trim）
    #[tokio::test]
    async fn base_env_trims_values() {
        init().await;
        let ctx = RequestContext::builder()
            .caller_type(CallerType::User)
            .project_id("  p1  ")
            .build();
        let env = ctx.base_env();
        let project = env
            .iter()
            .find(|(key, _)| *key == ENV_PROJECT_ID)
            .map(|(_, value)| value.as_str());
        assert_eq!(project, Some("p1"));
    }

    /// 对局变量是敏感运行态：随 to_builder 透传，但不进 carrier / base_env
    #[tokio::test]
    async fn match_vars_propagate_without_leaking_to_carrier_or_base_env() {
        init().await;
        let vars =
            std::collections::BTreeMap::from([("token".to_string(), "match-secret".to_string())]);
        let ctx = RequestContext::builder()
            .caller_type(CallerType::System)
            .match_vars(vars.clone())
            .build();
        assert_eq!(ctx.match_vars(), &vars);
        assert_eq!(ctx.to_builder().build().match_vars(), &vars);

        // Debug 输出必须脱敏 match_vars 值
        let debug = format!("{ctx:?}");
        assert!(
            !debug.contains("match-secret"),
            "Debug 泄露了对局变量: {debug}"
        );
        assert!(
            debug.contains("<redacted 1 keys>"),
            "Debug 应标记脱敏: {debug}"
        );
        let builder_debug = format!("{:?}", ctx.to_builder());
        assert!(
            !builder_debug.contains("match-secret"),
            "Builder Debug 泄露了对局变量: {builder_debug}"
        );

        let carrier_json = serde_json::to_value(ctx.to_carrier()).expect("carrier serialize");
        assert!(!carrier_json.to_string().contains("match-secret"));
        let restored = ContextCarrier::from_json(&serde_json::json!({
            AOP_CONTEXT_CARRIER_KEY: carrier_json
        }))
        .expect("carrier present")
        .into_context();
        assert!(restored.match_vars().is_empty());
        assert!(
            !ctx.base_env()
                .iter()
                .any(|(_, value)| value.contains("match-secret")),
            "对局变量不得进 base_env"
        );
    }

    /// 键名是公开契约：改名等于破坏 git hook / 脚本兼容，锁死字面值
    #[test]
    fn base_env_keys_are_stable_public_contract() {
        assert_eq!(ENV_LOG_ID, "AI_ORZ_LOG_ID");
        assert_eq!(ENV_CALLER_TYPE, "AI_ORZ_CALLER_TYPE");
        assert_eq!(ENV_USER_ID, "AI_ORZ_USER_ID");
        assert_eq!(ENV_USERNAME, "AI_ORZ_USERNAME");
        assert_eq!(ENV_ORGANIZATION_ID, "AI_ORZ_ORGANIZATION_ID");
        assert_eq!(ENV_AGENT_ID, "AI_ORZ_AGENT_ID");
        assert_eq!(ENV_PROJECT_ID, "AI_ORZ_PROJECT_ID");
        assert_eq!(ENV_TASK_ID, "AI_ORZ_TASK_ID");
        assert_eq!(ENV_TOOL_CALL_ID, "AI_ORZ_TOOL_CALL_ID");
    }
}
