//! Organization-related API request/response DTOs - shared between backend and frontend

use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Agent 入职相关的组织级配置
///
/// 语义是「本组织要求每个 Agent 都会这些」——与 Agent 自身的角色/能力无关，
/// 由组织统一指定，在 `PendingOnboard → Onboarded` 这条边上落地。
///
/// 工具包与技能包分开维护：二者落点不同（工具包写 `installed_tags`，
/// 技能包写 `installed_skill_packs` 并真正建技能副本）。
/// 「同名双重身份」的包（如 `project_management`）需要两边都配。
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct AgentOnboardConfig {
    /// 组织要求入职时安装的工具包 tags
    #[serde(default)]
    pub required_tool_packs: Vec<String>,
    /// 组织要求入职时安装的技能包 tags
    #[serde(default)]
    pub required_skill_packs: Vec<String>,
}

/// 组织级可扩展配置
///
/// 以 JSON 形式存放在 `organizations.config` 列中，承载组织维度的开关类配置。
/// 后续新增组织级配置项，只需在此结构体中追加字段（并带合理默认值），
/// 无需改动数据库表结构。所有 DAL 通过 DAO 读取整个 `OrganizationConfig` 后取自己所需的字段。
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct OrganizationConfig {
    /// 是否对普通消息构建向量索引。
    ///
    /// 默认 `false`：绝大多数普通消息的语义向量价值有限，且内容在消息/任务/项目中均有冗余，
    /// 故默认不构建，避免无意义的 Embedding 开销。确有语义检索需求时由超级管理员开启。
    #[serde(default)]
    pub enable_message_vector: bool,

    /// Agent 入职相关配置（组织要求的工具包/技能包）
    #[serde(default)]
    pub agent_onboard: AgentOnboardConfig,
}

/// 系统初始化请求 - 创建第一个组织和超级管理员
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct InitializeSystemRequest {
    /// 组织名称
    pub organization_name: String,
    /// 超级管理员用户名
    pub admin_username: String,
    /// 超级管理员密码（明文传输，服务端唯一哈希点）
    pub admin_password: String,
    /// 组织描述（可选）
    pub description: Option<String>,
    /// 超级管理员显示名称（可选）
    pub admin_display_name: Option<String>,
    /// 超级管理员邮箱（可选）
    pub admin_email: Option<String>,
    /// 对话模型配置（用于 Agent 思考和对话，可选 — 不传时跳过，创建 Agent 前需在模型管理中补配）
    #[serde(default)]
    pub chat_model: Option<ModelProviderInitConfig>,
    /// 决策模型配置（小脑快判断，可选 — 不传时跳过，相关性判断等能力降级）
    #[serde(default)]
    pub decision_model: Option<ModelProviderInitConfig>,
    /// 向量模型配置（用于 Embedding 向量化，可选 — 不传时跳过向量索引）
    #[serde(default)]
    pub embedding_model: Option<ModelProviderInitConfig>,
}

/// 模型 Provider 初始化配置（系统初始化时使用）
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ModelProviderInitConfig {
    /// Provider 名称（如 "OpenAI"、"DeepSeek"）
    pub name: String,
    /// 服务商类型（0=OpenAI, 1=DeepSeek, 2=Qwen, 3=Doubao, 4=Ollama, 5=Custom, 6=FastEmbed）
    pub provider_type: i32,
    /// 模型名称（如 "gpt-4o"、"text-embedding-3-small"）
    pub model_name: String,
    /// API Key（明文，后端存储时会加密）
    pub api_key: String,
    /// 模型服务根地址（**必填**，`FastEmbed` 纯本地嵌入除外）
    ///
    /// 不同付费渠道/代理网关的域名不同，后端不内置任何默认域名兜底。
    pub base_url: Option<String>,
    /// 描述（可选）
    pub description: Option<String>,
    /// 上下文窗口长度（模型支持的最大 token 数）
    ///
    /// **对话 / 决策模型必填**：压缩触发阈值与各小脑场景的上下文预算都以它为基准；
    /// 缺失时上下文裁剪退化（压缩阈值恒为 0、场景预算无法按模型容量分配）。
    /// 向量模型（Embedding）同样有 token 输入上限，可填但非必填——留空由服务端兜底。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<i32>,
    /// 推荐上下文长度（**对话 / 决策模型必填**，且不得大于最大上下文长度）
    ///
    /// 各场景按它裁剪上下文，必须与模型实际能力匹配；Embedding 可省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_context_length: Option<i32>,
}

/// 检查系统初始化状态请求（无参数）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct CheckInitializedRequest {}

/// 系统初始化响应（最终结果，进度查询完成时返回）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InitializeSystemResponse {
    /// 组织 ID
    pub organization_id: String,
    /// 超级管理员用户 ID
    pub user_id: String,
    /// 对话模型 Provider ID（None 表示初始化时未配置对话模型）
    pub chat_provider_id: Option<String>,
    /// 决策模型 Provider ID（None 表示未配置决策模型）
    pub decision_provider_id: Option<String>,
    /// 向量模型 Provider ID（None 表示未创建向量模型）
    pub embedding_provider_id: Option<String>,
    /// 预设前台 Agent ID（无条件创建；chat_provider 存在则已绑定，否则需在模型管理中补配后绑定）
    pub reception_agent_id: Option<String>,
}

/// 初始化任务状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InitStatus {
    /// 排队中
    Pending,
    /// 执行中
    Running,
    /// 已完成
    Completed,
    /// 失败
    Failed,
}

/// 初始化进度查询请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetInitProgressRequest {
    /// 异步任务 ID
    #[param(source = "query")]
    pub task_id: String,
}

/// 初始化进度响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InitProgressResponse {
    /// 异步任务 ID
    pub task_id: String,
    /// 任务状态
    pub status: InitStatus,
    /// 当前步骤序号（从 1 开始）
    pub current_step: usize,
    /// 总步骤数
    pub total_steps: usize,
    /// 当前步骤描述
    pub step_message: String,
    /// 开始时间戳（秒）
    pub started_at: i64,
    /// 结束时间戳（秒，None 表示未结束）
    pub finished_at: Option<i64>,
    /// 错误信息（Failed 时有值）
    pub error: Option<String>,
    /// 初始化结果（Completed 时有值）
    pub result: Option<InitializeSystemResponse>,
}

/// 检查初始化状态响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CheckInitializedResponse {
    /// 系统是否已初始化（至少有一个组织）
    pub initialized: bool,
}

/// 组织列表项（用于登录页选择）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OrganizationListItem {
    /// 组织 ID
    pub organization_id: String,
    /// 组织名称
    pub name: String,
    /// 组织描述（可选）
    pub description: Option<String>,
    /// 组织范围（0=Local 本机组织，1=Remote 其他设备组织）
    pub scope: i32,
}

/// 列出所有组织响应（登录页选择用）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ListOrganizationsResponse {
    /// 组织列表
    pub data: Vec<OrganizationListItem>,
    /// 总数
    pub total: u64,
}

/// 组织基础信息响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OrganizationInfoResponse {
    /// 组织 ID
    pub organization_id: String,
    /// 组织名称
    pub name: String,
    /// 组织描述（可选）
    pub description: Option<String>,
    /// 外部访问 Base URL（可选）
    pub base_url: Option<String>,
    /// 组织状态（1: 活跃, 0: 非活跃）
    pub status: i32,
    /// 创建时间戳
    pub created_at: i64,
    /// 组织级配置（开关类，由超级管理员维护）
    #[serde(default)]
    pub config: OrganizationConfig,
}

/// 获取当前组织信息请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetCurrentOrganizationRequest {}

/// 获取当前组织信息响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GetCurrentOrganizationResponse {
    /// 组织信息数据
    pub data: OrganizationInfoResponse,
}

/// 更新当前组织信息请求
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct UpdateCurrentOrganizationRequest {
    /// 新组织名称（None 表示不修改）
    pub name: Option<String>,
    /// 新组织描述（None 表示不修改）
    pub description: Option<String>,
    /// 新外部访问 Base URL（None 表示不修改）
    pub base_url: Option<String>,
    /// 组织级配置（仅超级管理员可修改；None 表示不修改）
    #[serde(default)]
    pub config: Option<OrganizationConfig>,
}

/// 更新当前组织信息响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UpdateCurrentOrganizationResponse {
    /// 更新后的组织信息
    pub data: OrganizationInfoResponse,
}

/// 获取当前组织邀请码请求（管理员）
///
/// 无参数：组织从未签发邀请码时懒生成并持久化（首次查看即签发）。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetInviteCodeRequest {}

/// 重新生成（轮换）当前组织邀请码请求（管理员）
///
/// 无参数 body：旧码立即失效，注册页凭旧码无法再加入本组织。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct RegenerateInviteCodeRequest {}

/// 组织邀请码响应
///
/// 邀请码是组织级凭证（非一次性 token）：用户在登录页注册表单输入后
/// 可自助注册为本组织普通成员（Member）。管理员可随时轮换。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InviteCodeResponse {
    /// 当前有效邀请码（24 字符，去易混淆字符，全大写）
    pub invite_code: String,
}

/// 获取组织信息请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetOrganizationRequest {
    /// Organization ID
    #[param(source = "path")]
    pub organization_id: String,
}

/// 获取组织信息响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GetOrganizationResponse {
    /// 组织信息数据
    pub data: OrganizationInfoResponse,
}

/// 更新组织信息请求（管理员更新任意组织）
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct UpdateOrganizationRequest {
    /// Organization ID
    #[param(source = "path")]
    pub organization_id: String,
    /// 新组织名称（None 表示不修改）
    pub name: Option<String>,
    /// 新组织描述（None 表示不修改）
    pub description: Option<String>,
    /// 新外部访问 Base URL（None 表示不修改）
    pub base_url: Option<String>,
    /// 新组织状态（None 表示不修改）
    pub status: Option<i32>,
    /// 组织级配置（仅超级管理员可修改；None 表示不修改）
    pub config: Option<OrganizationConfig>,
}

/// 更新组织信息响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UpdateOrganizationResponse {
    /// 更新后的组织信息
    pub data: OrganizationInfoResponse,
}

/// 删除组织请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct DeleteOrganizationRequest {
    /// Organization ID
    #[param(source = "path")]
    pub organization_id: String,
}

/// 删除组织响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeleteOrganizationResponse {
    /// 是否删除成功
    pub success: bool,
}

/// 列出所有组织请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct ListOrganizationsRequest {}
