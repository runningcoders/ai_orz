//! Finance Domain 模块
//!
//! 财务领域模块，管理所有需要计费的外部能力配置与使用关系：
//! - ModelProvider - AI 模型提供商配置
//! - MessageChannel - 消息渠道配置
//! - ToolProvider - 外部工具提供商配置 + Agent 工具借用（绑定）关系

pub mod attachment;
pub mod identity_credential;
pub mod mcp_server;
pub mod mcp_tool;
pub mod message_channel;
pub mod model_provider;
pub mod tool_authorization;

// 授权建单命令为 pkg 授权门契约类型（pkg/authorization 定义，domain 复用）
pub use crate::pkg::authorization::CreateAuthorizationCmd;
pub mod tool_provider;

#[cfg(test)]
mod attachment_test;

#[cfg(test)]
mod model_provider_test;

#[cfg(test)]
mod message_channel_test;

#[cfg(test)]
mod mcp_server_test;

#[cfg(test)]
mod tool_provider_test;

#[cfg(test)]
mod tool_provider_readiness_test;

#[cfg(test)]
mod tool_authorization_test;

use crate::models::attachment::{
    Attachment, AttachmentDescriptionUpdate, AttachmentGetOptions, AttachmentTextContent,
    AttachmentUpload, TextAttachmentCreate, TextContentUpdate,
};
use crate::models::model_provider::ModelProvider;
use crate::pkg::RequestContext;
use crate::pkg::authorization::PendingAuthorization;
use crate::service::dal::attachment::AttachmentDal;
use crate::service::dal::brain::BrainDal;
use crate::service::dal::mcp_server::McpServerDal;
use crate::service::dal::mcp_tool::McpToolDal;
use crate::service::dal::message_channel::MessageChannelDal;
use crate::service::dal::model_provider::ModelProviderDal;
use crate::service::dal::tool::ToolDal;
use async_trait::async_trait;
use common::error::Result;
use common::models::{ModelCallStats, StatsFetchOptions, ToolStats};
use std::sync::{Arc, OnceLock};

// ==================== 单例管理 ====================

static FINANCE_DOMAIN: OnceLock<Arc<dyn FinanceDomain>> = OnceLock::new();

/// 获取 Finance Domain 单例
pub fn domain() -> Arc<dyn FinanceDomain> {
    FINANCE_DOMAIN.get().cloned().unwrap()
}

/// 第二阶段：异步注入本 Domain 的基础数据（幂等）。
///
/// 将 registry 中的内置工具（含双露 handler 工具）同步到 tools 表：
/// 新工具插入，存量记录按所有权分界刷新——代码所有权字段
/// （name/description/control_mode/parameters_schema/tags）以代码定义为准，
/// 运维所有权字段（config/status）保留现场设置，字段无变化时不写库。
/// 失败仅记录 warn 不阻塞启动（initialize_system 流程也会再次同步）。
pub async fn init_base_data() {
    let ctx = RequestContext::new_system();
    match domain()
        .tool_provider_manage()
        .sync_builtin_tools(ctx.clone())
        .await
    {
        Ok(inserted) => {
            sys_info!(
                "finance domain 基础数据初始化完成（内置工具同步，新增 {} 个）",
                inserted
            );
            // 同步成功后追加就绪自愈：这是「每次启动必经」的位置，且已持有
            // 系统 ctx（系统内部通道，天然不经过 admin handler 的字段禁改校验）。
            // 失败只 warn 不阻断启动——自愈是增强，不是启动前置条件。
            match domain()
                .tool_provider_manage()
                .reconcile_builtin_tool_readiness(ctx)
                .await
            {
                Ok(healed) if healed > 0 => {
                    sys_info!(
                        "内置工具就绪自愈完成（本次修复 {} 个工具的命令路径）",
                        healed
                    )
                }
                Ok(_) => sys_info!("内置工具就绪自愈完成（无需修复）"),
                Err(e) => sys_warn!("内置工具就绪自愈失败（不影响启动，候下次重试）: {}", e),
            }
        }
        Err(e) => sys_warn!("finance domain 基础数据初始化失败（内置工具同步）: {}", e),
    }
}

/// 创建新的 Finance Domain 实例（用于测试，每次测试创建独立实例保证隔离）
pub fn new(
    model_provider_dal: Arc<dyn ModelProviderDal>,
    message_channel_dal: Arc<dyn MessageChannelDal>,
    mcp_server_dal: Arc<dyn McpServerDal + Send + Sync>,
    mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
    tool_dal: Arc<dyn ToolDal>,
    brain_dal: Arc<dyn BrainDal>,
    attachment_dal: Arc<dyn AttachmentDal + Send + Sync>,
) -> Arc<dyn FinanceDomain> {
    let domain = FinanceDomainImpl::new(
        model_provider_dal,
        message_channel_dal,
        mcp_server_dal,
        mcp_tool_dal,
        tool_dal,
        brain_dal,
        attachment_dal,
    );
    Arc::new(domain)
}

/// 初始化 Finance Domain（使用全局单例 DAO）
pub fn init() {
    let finance_domain = FinanceDomainImpl::new(
        crate::service::dal::model_provider::dal(),
        crate::service::dal::message_channel::dal(),
        crate::service::dal::mcp_server::dal(),
        crate::service::dal::mcp_tool::dal(),
        crate::service::dal::tool::dal(),
        crate::service::dal::brain::dal(),
        crate::service::dal::attachment::dal(),
    )
    .with_lark_channel_dal(crate::service::dal::lark::dal())
    .with_wechat_channel_dal(crate::service::dal::wechat::dal())
    .with_email_channel_dal(crate::service::dal::email::dal())
    .with_user_dal(crate::service::dal::user::dal());
    finance_domain
        .tool_authorization
        .wire_message_dal(crate::service::dal::message::dal());
    let _ = FINANCE_DOMAIN.set(Arc::new(finance_domain));
    // 装配授权门（init_shared_service 已在 FinanceDomainImpl::new 建共享实例；
    // 此处确保 gate 槽位安装完成，set-once 幂等）
    let gate: std::sync::Arc<dyn crate::pkg::authorization::authorization_gate::AuthorizationGate> =
        tool_authorization::init_shared_service();
    let _ = crate::pkg::authorization::authorization_gate::install_gate(gate);
}

// ==================== trait 定义 ====================

/// Finance Domain 总 trait
///
/// 聚合财务领域所有子功能 trait
pub trait FinanceDomain: Send + Sync {
    /// Model Provider 管理能力
    fn model_provider_manage(&self) -> &dyn ModelProviderManage;

    /// Message Channel 管理能力
    fn message_channel_manage(&self) -> &dyn MessageChannelManage;

    /// Tool Provider 管理能力（工具配置 + Agent 借用关系）
    fn tool_provider_manage(&self) -> &dyn ToolProviderManage;

    /// MCP Server 管理能力（外部 MCP Provider 配置）
    fn mcp_server_manage(&self) -> &dyn McpServerManage;

    /// MCP Tool 管理能力（从 MCP Provider 同步/管理工具）
    fn mcp_tool_manage(&self) -> &dyn McpToolManage;

    /// Attachment 管理能力（通用上传文件资产）
    fn attachment_manage(&self) -> &dyn AttachmentManage;

    /// 身份凭证管理能力（用户级凭证资产 + 飞书集成授权/绑定）
    fn identity_credential_manage(&self) -> &dyn IdentityCredentialManage;

    /// 工具授权管理能力（审批回路编排）
    fn tool_authorization_manage(&self) -> &dyn ToolAuthorizationManage;
}

/// 审批决策命令（UI 直批 / 聊天指令直批 / 聊天代呈共用入口）
#[derive(Debug, Clone, Default)]
pub struct AuthorizationDecisionCmd {
    /// 授权单 ID
    pub authorization_id: String,
    /// true=批准签发 / false=拒绝
    pub approve: bool,
    /// Scope 裁量：授权命令签名（None=沿用建单签名）
    pub scope_command_signature: Option<String>,
    /// Scope 裁量：前缀匹配（默认 false 精确）
    pub prefix_match: bool,
    /// Scope 裁量：次数上限（None=按规则幂等默认）
    pub max_uses: Option<u32>,
    /// Scope 裁量：有效期秒（None=默认 900）
    pub ttl_secs: Option<i64>,
    /// 证据类别（None=按 UI 直批处理）
    pub evidence_class: Option<common::api::EvidenceClassDto>,
    /// 证据消息 ID（聊天通道必携）
    pub evidence_message_id: Option<String>,
    /// 代呈 Agent（由调用侧从 ctx 注入，如 handler）
    pub mediator_agent_id: Option<String>,
}

/// 审批决策结果
#[derive(Debug, Clone)]
pub struct AuthorizationDecisionOutcome {
    /// 授权单 ID
    pub authorization_id: String,
    /// 决策后状态
    pub status: crate::pkg::authorization::AuthorizationStatus,
    /// 批准签发的授权 ID（拒绝为 None）
    pub grant_id: Option<String>,
}

/// 工具授权管理 trait
///
/// 审批回路业务编排：建单 / 决策 / 证据链校验 / 撤销 / 查询 / 放行计数。
/// 存储实现（内存授权存储）内聚本子域（§14.2 定案）；重启失效为有意安全默认。
#[async_trait]
pub trait ToolAuthorizationManage: Send + Sync {
    /// 创建待审批授权单（同签名 Pending 已存在时拒绝，防重复建单）
    async fn create_pending_authorization(
        &self,
        ctx: RequestContext,
        cmd: CreateAuthorizationCmd,
    ) -> Result<PendingAuthorization>;

    /// 审批决策（红线④：Agent ctx 结构性拒绝；证据链五要素校验）
    async fn decide_authorization(
        &self,
        ctx: RequestContext,
        cmd: AuthorizationDecisionCmd,
    ) -> Result<AuthorizationDecisionOutcome>;

    /// 撤销授权单（即时生效；终态不可撤销）
    async fn revoke_authorization(
        &self,
        ctx: RequestContext,
        authorization_id: &str,
        reason: Option<String>,
    ) -> Result<AuthorizationDecisionOutcome>;

    /// 授权单查询列表
    async fn list_authorizations(
        &self,
        ctx: RequestContext,
        query: common::api::AuthorizationQueryRequest,
    ) -> Result<Vec<common::api::AuthorizationDetailDto>>;

    /// 放行计数消耗（拦截侧授权放行时调用；次数用尽授权单闭环 Consumed，返回 None）
    async fn consume_grant(
        &self,
        ctx: RequestContext,
        authorization_id: &str,
    ) -> Result<Option<crate::pkg::authorization::AuthorizationGrant>>;

    /// 拦截侧有效授权查取（agent×tool 维度，供裁决融合）
    async fn active_grants_for(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        tool_id: &str,
    ) -> Result<Vec<crate::pkg::authorization::AuthorizationGrant>>;
}

/// Model Provider 管理 trait
///
/// 定义 Model Provider 相关的业务接口
#[async_trait]
pub trait ModelProviderManage: Send + Sync {
    /// 创建 Model Provider
    async fn create_model_provider(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()>;

    /// 获取 Model Provider
    async fn get_model_provider(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<ModelProvider>>;

    /// 获取 Model Provider（带附带信息选项）
    async fn get_model_provider_with_options(
        &self,
        ctx: RequestContext,
        id: &str,
        options: crate::service::dal::model_provider::ModelProviderFetchOptions,
    ) -> Result<Option<ModelProvider>>;

    /// 通用综合查询
    async fn query(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::model_provider::ModelProviderQuery,
    ) -> Result<common::api::PagedResult<ModelProvider>>;

    /// 列出所有 Model Provider
    async fn list_model_providers(&self, ctx: RequestContext) -> Result<Vec<ModelProvider>>;

    /// 更新 Model Provider
    async fn update_model_provider(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()>;

    /// 删除 Model Provider
    async fn delete_model_provider(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()>;

    /// 测试 Model Provider 连接
    async fn test_connection(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
        prompt: &str,
    ) -> Result<String>;

    /// 切换 Embedding Provider（原子操作：禁用旧 → 启用新）
    ///
    /// 返回旧 Provider（如果存在）。调用方负责后续异步重建索引。
    async fn switch_embedding_provider(
        &self,
        ctx: RequestContext,
        new_provider_id: &str,
    ) -> Result<Option<ModelProvider>>;

    /// 查询组织级分钟级模型调用时序（工作台顶栏 Token QPS 曲线）
    ///
    /// 组织隔离由 `ctx.organization_id` 决定；`minutes` 会被 clamp 到 `[1, 1440]`。
    async fn model_call_time_series(
        &self,
        ctx: RequestContext,
        minutes: u32,
    ) -> Result<Vec<common::models::TimeSeriesPoint>>;

    /// 按触发用户查询模型调用统计（用户详情页看板用）
    ///
    /// 口径为「打点命中」：仅统计埋点 `user_id` 与目标一致的调用。
    async fn get_model_call_stats_for_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        options: StatsFetchOptions,
    ) -> Result<ModelCallStats>;
}

/// Message Channel 管理 trait
///
/// 定义 Message Channel 相关的业务接口
#[async_trait]
pub trait MessageChannelManage: Send + Sync {
    /// 创建 Message Channel
    async fn create_message_channel(
        &self,
        ctx: RequestContext,
        channel: &crate::models::message_channel::MessageChannel,
    ) -> Result<()>;

    /// 获取 Message Channel
    async fn get_message_channel(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<crate::models::message_channel::MessageChannel>>;

    /// 通用综合查询
    async fn query_channels(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::message_channel::MessageChannelQuery,
    ) -> Result<common::api::PagedResult<crate::models::message_channel::MessageChannel>>;

    /// 列出所有 Message Channel
    async fn list_message_channels(
        &self,
        ctx: RequestContext,
    ) -> Result<Vec<crate::models::message_channel::MessageChannel>>;

    /// 分页查询渠道绑定的外部会话
    async fn list_channel_conversations(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        pagination: common::api::PaginationParams,
    ) -> Result<
        common::api::PagedResult<
            crate::models::message_channel_conversation::MessageChannelConversation,
        >,
    >;

    /// 按 ID 查询单条会话（更新绑定前的归属校验）
    async fn find_conversation_by_id(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<crate::models::message_channel_conversation::MessageChannelConversation>>;

    /// 更新会话绑定（项目归属 / 用户归属 / 群备注）
    async fn update_conversation_binding(
        &self,
        ctx: RequestContext,
        conversation_id: &str,
        project_id: Option<&str>,
        user_id: Option<&str>,
        display_name: Option<&str>,
    ) -> Result<()>;

    /// 更新 Message Channel
    async fn update_message_channel(
        &self,
        ctx: RequestContext,
        channel: &crate::models::message_channel::MessageChannel,
    ) -> Result<()>;

    /// 删除 Message Channel
    async fn delete_message_channel(
        &self,
        ctx: RequestContext,
        channel: &crate::models::message_channel::MessageChannel,
    ) -> Result<()>;

    /// 测试 Message Channel 连通性
    async fn test_message_channel(
        &self,
        ctx: RequestContext,
        channel: &crate::models::message_channel::MessageChannel,
    ) -> Result<()>;

    /// 按凭证引用解析飞书应用机器人 open_id（渠道配置自动回填，尽力而为）
    ///
    /// 凭证缺失 / 类型不匹配 / 上游调用失败均返回 `None`，不阻断渠道创建/更新。
    async fn resolve_lark_bot_open_id(
        &self,
        ctx: RequestContext,
        credential_id: &str,
    ) -> Result<Option<String>>;

    /// 飞书信道 WS 连接监控快照（health metrics 聚合用；未接入时返回空快照）
    async fn lark_ws_metrics(&self) -> common::api::LarkWsMetrics;

    /// 微信渠道长轮询监控快照（health metrics 聚合用；未接入时返回空快照）
    async fn wechat_poll_metrics(&self) -> common::api::WechatPollMetrics;
}

/// 创建凭证命令（detail 为明文，Domain 内规范化 + 校验 + 加密落库）
#[derive(Debug, Clone)]
pub struct CreateCredentialCmd {
    /// 用户自命名
    pub name: String,
    /// 明文凭证详情（类型由变体决定）
    pub detail: common::models::CredentialDetail,
    /// 平台标识：generic 类 kind（GenericToken/OAuth/UserPassword）必填，
    /// 专用 kind（LarkApp/GithubToken）为 None；最终落库到 user_credentials.platform。
    pub platform: Option<String>,
}

/// 更新凭证命令（patch 为明文；None 字段保持不变）
#[derive(Debug, Clone)]
pub struct UpdateCredentialCmd {
    /// 目标凭证 ID
    pub credential_id: String,
    /// 新名称（None/空白不变）
    pub name: Option<String>,
    /// 详情补丁（`Unchanged` 表示不动 detail）
    pub patch: common::models::CredentialDetailPatch,
}

/// 身份凭证管理 trait
///
/// 用户身份凭证是驱动下游关键环节（渠道建联、lark_cli 工具身份）的资产，
/// 归属 finance domain 统一管理，便于统一审计；
/// 存储为独立表 user_credentials（一凭证一行），含统一凭证 CRUD +
/// 默认凭证（作用域由凭据 visibility 派生）+ 飞书集成授权/绑定（经 Domain 包装 pkg）。
#[async_trait]
pub trait IdentityCredentialManage: Send + Sync {
    /// 读取用户身份凭证列表（用户不存在返回 None，无凭证返回空列表）
    async fn get_identity_credentials(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<Option<Vec<crate::models::user_credential::UserCredential>>>;

    // ==================== 统一凭证 CRUD（封顶 5 个，不随类型增长） ====================

    /// 创建凭证（类型由 cmd.detail 变体决定；敏感字段加密落库），返回凭证唯一 ID
    async fn create_credential(
        &self,
        ctx: RequestContext,
        user_id: &str,
        cmd: CreateCredentialCmd,
    ) -> Result<String>;

    /// 更新凭证（name/detail 按补丁语义；类型不匹配报错）
    ///
    /// 类型分发联动（失败仅告警）：
    /// - LarkApp：清该用户 HOME 的 lark-cli config + WS 监听移交
    ///   （secret 轮换强制断连重建）
    async fn update_credential(
        &self,
        ctx: RequestContext,
        user_id: &str,
        cmd: UpdateCredentialCmd,
    ) -> Result<()>;

    /// 删除凭证
    ///
    /// 类型分发前置检查：LarkApp 被渠道引用报 Conflict；
    /// 类型分发后置联动：GithubToken 删除的是生效凭证时清 HOME 登录态。
    async fn delete_credential(
        &self,
        ctx: RequestContext,
        user_id: &str,
        credential_id: &str,
    ) -> Result<()>;

    /// 设置默认凭证（作用域由 (kind, platform) 二元组 + visibility 共同决定：
    /// private=个人默认 / public=组织默认；generic 类 kind 按 platform 再细分槽位）
    ///
    /// None/空白表示取消该用户该 (kind, platform) 下个人默认（幂等）；Some 校验凭证存在、
    /// 归属该用户且类型匹配。权限门控：private 默认仅所有者本人可设，
    /// public 默认需 org 管理权限（Admin+）。
    async fn set_default_credential(
        &self,
        ctx: RequestContext,
        user_id: &str,
        kind: common::models::CredentialKind,
        platform: Option<&str>,
        credential_id: Option<&str>,
    ) -> Result<()>;

    /// GitHub 集成状态聚合（凭证快照 + gh 登录态实测）
    async fn github_integration_status(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<common::api::GithubIntegrationStatusResponse>;

    /// 通用 API Token 集成状态聚合（按 platform 维度返回该用户绑定的凭证快照）
    async fn generic_token_status(
        &self,
        ctx: RequestContext,
        user_id: &str,
        platform: &str,
    ) -> Result<common::api::GenericTokenIntegrationStatusResponse>;

    /// 邮箱机器人集成状态聚合（platform = 邮箱提供商过滤，空串返回全部提供商的凭证快照）
    async fn email_bot_status(
        &self,
        ctx: RequestContext,
        user_id: &str,
        platform: &str,
    ) -> Result<common::api::EmailIntegrationStatusResponse>;

    // ==================== 飞书集成授权/绑定（handler 禁直调 pkg，经 Domain 包装） ====================

    /// 发起飞书用户授权 device flow（返回设备码 + 验证 URL）
    ///
    /// 授权目标 APP 唯一由后端库内默认凭证决定（无默认则最新一条），与当前
    /// `.lark-cli/config.json` 的 appId 比对后按默认 APP 校准。
    async fn lark_auth_start(
        &self,
        ctx: RequestContext,
        user_id: &str,
        domains: &[String],
    ) -> Result<crate::pkg::lark_integration::DeviceLoginStart>;

    /// 完成飞书用户授权 device flow
    async fn lark_auth_complete(
        &self,
        ctx: RequestContext,
        user_id: &str,
        device_code: &str,
    ) -> Result<crate::pkg::lark_integration::LarkAuthOutcome>;

    /// 查询飞书用户授权现状
    async fn lark_auth_status(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<crate::pkg::lark_integration::LarkAuthStatus>;

    /// 取消飞书用户授权（清本机登录态）
    async fn lark_auth_logout(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<crate::pkg::lark_integration::LarkAuthOutcome>;

    /// 发起飞书应用自动绑定会话（返回 session_id + 验证 URL）
    async fn lark_bind_start(&self, ctx: RequestContext, user_id: &str)
    -> Result<(String, String)>;

    /// 查询飞书应用绑定会话状态（会话不存在/非本人返回 None）
    async fn lark_bind_status(
        &self,
        ctx: RequestContext,
        user_id: &str,
        session_id: &str,
    ) -> Result<Option<crate::pkg::lark_integration::BindSessionSnapshot>>;

    /// 取消飞书应用绑定会话
    async fn lark_bind_cancel(
        &self,
        ctx: RequestContext,
        user_id: &str,
        session_id: &str,
    ) -> Result<bool>;

    // ==================== 微信 iLink 扫码登录（handler 禁直调 pkg，经 Domain 包装） ====================

    /// 获取 iLink 登录二维码
    ///
    /// 会带上该用户**已持有的 iLink bot token**（`local_token_list`，最新在前、最多 10 个）：
    /// 服务端据此判断"该 bot 是否已绑过本客户端"，是 `binded_redirect` 能出现的前提。
    async fn wechat_login_qrcode(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<crate::pkg::wechat_ilink::IlinkQrCode>;

    /// 轮询 iLink 二维码状态；confirmed 时自动 upsert 该用户的 `wechat_ilink` 凭据
    /// （默认凭据已存在则整组轮换，否则创建并设为默认）；
    /// `binded_redirect` 视为幂等成功——**不写库、不新建凭据**
    async fn wechat_login_poll(
        &self,
        ctx: RequestContext,
        user_id: &str,
        qrcode: &str,
        verify_code: Option<&str>,
        redirect_host: Option<&str>,
    ) -> Result<WechatLoginPollOutcome>;

    /// 微信集成状态聚合（当前用户已绑定的 iLink 凭证快照）
    async fn wechat_integration_status(
        &self,
        ctx: RequestContext,
        user_id: &str,
    ) -> Result<common::api::WechatIntegrationStatusResponse>;
}

/// 微信 iLink 扫码轮询结果
#[derive(Debug, Clone)]
pub struct WechatLoginPollOutcome {
    /// 二维码状态（官方 8 态）
    pub status: crate::pkg::wechat_ilink::IlinkQrStatusKind,
    /// 应切换到的接入点裸主机名（仅 `scaned_but_redirect`；调用方下次轮询回传）
    pub redirect_host: Option<String>,
    /// true = 该 bot 早已绑过本客户端（仅 `binded_redirect`）：
    /// 幂等成功，未写库、无新凭据
    pub already_bound: bool,
    /// 确认后的凭据 ID（仅 confirmed 时存在）
    pub credential_id: Option<String>,
    /// iLink bot 标识（仅 confirmed 时存在）
    pub bot_id: Option<String>,
    /// 扫码者标识（仅 confirmed；登录响应未返回时为 None）
    pub user_id: Option<String>,
    /// 本次绑定 / 轮换时间（epoch 毫秒；仅 confirmed）
    pub bound_at: Option<i64>,
    /// true = 该用户已有 iLink 凭据并完成整组轮换；false = 新建（仅 confirmed 有意义）
    pub rotated: bool,
}

/// Attachment 管理 trait
///
/// 定义通用上传文件资产相关的业务接口。
#[async_trait]
pub trait AttachmentManage: Send + Sync {
    /// 创建上传文件资产。
    async fn create_attachment(
        &self,
        ctx: RequestContext,
        upload: AttachmentUpload,
    ) -> Result<Attachment>;

    /// 创建小型 UTF-8 文本 Attachment。
    async fn create_text_attachment(
        &self,
        ctx: RequestContext,
        create: TextAttachmentCreate,
    ) -> Result<Attachment>;

    /// 获取上传文件资产。
    async fn get_attachment(
        &self,
        ctx: RequestContext,
        id: &str,
        options: AttachmentGetOptions,
    ) -> Result<Option<Attachment>>;

    /// 读取 Attachment UTF-8 文本内容。
    async fn get_attachment_text_content(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<AttachmentTextContent>>;

    /// 全量替换 Attachment UTF-8 文本内容。
    async fn update_attachment_text_content(
        &self,
        ctx: RequestContext,
        id: &str,
        update: TextContentUpdate,
    ) -> Result<Option<AttachmentTextContent>>;

    /// 查询上传文件资产。
    async fn query_attachments(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::attachment::AttachmentQuery,
    ) -> Result<common::api::PagedResult<Attachment>>;

    /// 混合搜索附件（FTS5 关键词 + 向量语义）。
    async fn search_attachments(
        &self,
        ctx: RequestContext,
        search: crate::service::dao::attachment::AttachmentSearch,
    ) -> Result<common::api::PagedResult<Attachment>>;

    /// 删除上传文件资产。
    async fn delete_attachment(&self, ctx: RequestContext, id: &str) -> Result<()>;

    /// 写入附件摘要元信息（覆盖旧值；关键词索引自动同步）。
    async fn describe_attachment(
        &self,
        ctx: RequestContext,
        id: &str,
        update: AttachmentDescriptionUpdate,
    ) -> Result<Attachment>;
}

/// MCP Server 管理 trait
///
/// 定义 MCP Server Provider 配置相关的业务接口
#[async_trait]
pub trait McpServerManage: Send + Sync {
    /// 创建 MCP Server
    async fn create_mcp_server(
        &self,
        ctx: RequestContext,
        server: &crate::models::mcp_server::McpServer,
    ) -> Result<()>;

    /// 获取 MCP Server
    async fn get_mcp_server(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<crate::models::mcp_server::McpServer>>;

    /// 通用综合查询
    async fn query_mcp_servers(
        &self,
        ctx: RequestContext,
        query: crate::models::mcp_server::McpServerQuery,
    ) -> Result<common::api::PagedResult<crate::models::mcp_server::McpServer>>;

    /// 列出所有 MCP Server
    async fn list_mcp_servers(
        &self,
        ctx: RequestContext,
    ) -> Result<Vec<crate::models::mcp_server::McpServer>>;

    /// 列出全部 MCP Server（**原始连接配置，不做管理面脱敏**）
    ///
    /// 唯一用途：seed 快照导出。跨机器迁移必须带走真实 URL（管理面那份被替换成
    /// `[REDACTED]` 的配置导过去会连不通）；凭据本体在用户凭证库，不在此列。
    /// 管理面展示一律走 `list_mcp_servers` / `query_mcp_servers`（脱敏版）。
    async fn list_mcp_servers_for_export(
        &self,
        ctx: RequestContext,
    ) -> Result<Vec<crate::models::mcp_server::McpServer>>;

    /// 更新 MCP Server
    async fn update_mcp_server(
        &self,
        ctx: RequestContext,
        server: &crate::models::mcp_server::McpServer,
    ) -> Result<()>;

    /// 更新 MCP Server 状态
    async fn update_mcp_server_status(
        &self,
        ctx: RequestContext,
        id: &str,
        status: crate::models::mcp_server::McpServerStatus,
    ) -> Result<()>;

    /// 删除 MCP Server
    async fn delete_mcp_server(&self, ctx: RequestContext, id: &str) -> Result<()>;
}

/// MCP Tool 管理 trait
///
/// 定义 MCP Server 暴露工具的同步与查询接口。
#[async_trait]
pub trait McpToolManage: Send + Sync {
    /// 从指定 MCP Server 同步远端 tools/list 到本地 Tool 记录。
    ///
    /// `aliases`（远端名 → 本地子命令名）用于消解命名冲突：有冲突时不写库，
    /// 返回冲突清单；带别名重放即完成同步。
    async fn sync_mcp_tools(
        &self,
        ctx: RequestContext,
        server_id: &str,
        aliases: &std::collections::BTreeMap<String, String>,
    ) -> Result<common::api::SyncMcpToolsResponse>;

    /// 查询指定 MCP Server 绑定的本地 MCP Tool 记录。
    async fn list_mcp_tools_by_server(
        &self,
        ctx: RequestContext,
        params: common::api::ListMcpToolsByServerRequest,
    ) -> Result<common::api::PagedResult<crate::models::tool::Tool>>;
}

/// Tool Provider 管理 trait
///
/// 定义 Tool Provider 相关的业务接口
#[async_trait]
pub trait ToolProviderManage: Send + Sync {
    /// 创建 Tool
    async fn create_tool(
        &self,
        ctx: RequestContext,
        tool: &crate::models::tool::Tool,
    ) -> Result<()>;

    /// 获取 Tool
    async fn get_tool(
        &self,
        ctx: RequestContext,
        tool_id: &str,
    ) -> Result<Option<crate::models::tool::Tool>>;

    /// 获取 Tool（带附带信息选项）
    async fn get_tool_with_options(
        &self,
        ctx: RequestContext,
        tool_id: &str,
        options: crate::service::dal::tool::ToolFetchOptions,
    ) -> Result<Option<crate::models::tool::Tool>>;

    /// 通用综合查询
    async fn query_tools(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::tool::ToolQuery,
    ) -> Result<common::api::PagedResult<crate::models::tool::Tool>>;

    /// 列出所有 Tool
    async fn list_tools(&self, ctx: RequestContext) -> Result<Vec<crate::models::tool::Tool>>;

    /// 列出所有启用工具的 distinct tags
    async fn list_tool_tags(&self, ctx: RequestContext) -> Result<Vec<String>>;

    /// 同步内置工具到 DB（将 builtin tools registry 中的工具写入 DB）
    /// 用于系统首次初始化时，让 DB 的 tools 表包含所有内置工具
    async fn sync_builtin_tools(&self, ctx: RequestContext) -> Result<usize>;

    /// 内置工具就绪自愈（**平台侧唯一修复器**）：检测 CLI 型内置工具的就绪状态，
    /// 对「命令不可解析但能被发现」的工具按护栏自动修正 `config.command`
    ///
    /// # 职责分工（通用底座 vs 平台策略）
    ///
    /// - 机制多态交给工具自己：`BuiltinToolFactory::probe_readiness`（怎么检测）
    ///   与 `propose_self_heal`（怎么自愈）——新增 CLI 型工具零平台改动；
    /// - 策略统一收敛在本方法：**允许修什么 / 何时修 / 怎么留痕**。
    ///
    /// # 六条 AND 闸门（任一不满足即跳过）
    ///
    /// 1. 工具存在且 `protocol == Builtin`；
    /// 2. `status == Enabled`（禁用工具不动）；
    /// 3. `probe_readiness` 为 `NotReady` 且 `reason == "cli_not_installed"`
    ///    （只修「找不到命令」这一类，其它未就绪原因不擅自处理）；
    /// 4. `propose_self_heal` 返回可用提议；
    /// 5. 差异集**严格等于 `{config.command}`** 且新值与现值不同（幂等）；
    /// 6. 7 天内无同类修复留痕（去重）且本次批量不超过 20 个。
    ///
    /// # 护栏
    ///
    /// - 只写 `config.command` 单字段，其它 config 键原样保留；
    /// - 每次修复写一条 `tool_call_trace`（含 `old_command` → 一键回滚依据）；
    /// - 修复后立刻失效就绪缓存，让新判定生产可见；
    /// - **不代装、不 curl | bash、不改 PATH 环境、不实跑 CLI**（`--version`
    ///   类实跑属显式授权事项，永不进自动链路）。
    ///
    /// 返回本次实际修复的工具数。日志器未就绪时整体跳过（无法留痕即不放行写）。
    async fn reconcile_builtin_tool_readiness(&self, ctx: RequestContext) -> Result<usize>;

    /// 更新 Tool
    async fn update_tool(
        &self,
        ctx: RequestContext,
        tool: &crate::models::tool::Tool,
    ) -> Result<()>;

    /// 删除 Tool
    async fn delete_tool(
        &self,
        ctx: RequestContext,
        tool: &crate::models::tool::Tool,
    ) -> Result<()>;

    /// ===== 工具借用（绑定）管理 =====
    /// Agent 借用工具（绑定）
    async fn bind_tool_to_agent(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        tool_id: &str,
    ) -> Result<()>;

    /// Agent 归还工具（解绑）
    async fn unbind_tool_from_agent(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        tool_id: &str,
    ) -> Result<()>;

    /// 获取 Agent 借用的所有工具 ID
    async fn get_agent_bound_tool_ids(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<Vec<String>>;

    /// 获取 Agent 借用的所有工具
    async fn list_agent_tools(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<Vec<crate::models::tool::Tool>>;

    /// 搜索工具（向量 + 关键词混合搜索）
    ///
    /// Agent 思考时选择工具用
    async fn search_tools(
        &self,
        ctx: RequestContext,
        params: crate::service::dao::tool::ToolSearch,
    ) -> Result<common::api::PagedResult<crate::models::tool::Tool>>;

    // ==================== 统计查询 ====================

    /// 查询组织级工具调用汇总（工作台顶栏运行时读数用）
    ///
    /// 与 `ModelProviderManage::model_call_time_series` 同一形态：不按工具收窄，
    /// 组织隔离由 `ctx.organization_id` 决定；`minutes` 会被 clamp 到 `[1, 1440]`。
    async fn tool_call_stats(&self, ctx: RequestContext, minutes: u32) -> Result<ToolStats>;
}

// ==================== 实现 ====================

/// Finance Domain 实现
///
/// 聚合所有财务子功能实现
pub(crate) struct FinanceDomainImpl {
    pub model_provider_dal: Arc<dyn ModelProviderDal>,
    pub message_channel_dal: Arc<dyn MessageChannelDal>,
    pub mcp_server_dal: Arc<dyn McpServerDal + Send + Sync>,
    pub mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
    pub tool_dal: Arc<dyn ToolDal>,
    pub brain_dal: Arc<dyn BrainDal>,
    pub attachment_dal: Arc<dyn AttachmentDal + Send + Sync>,
    /// 飞书 DAL 总 trait（凭据 + 监听两面：渠道生命周期联动 WS 监听、
    /// 凭证变更/删除联动用；测试实例可为 None）
    pub lark_channel_dal: Option<Arc<dyn crate::service::dal::lark::LarkDal>>,
    /// 微信 DAL 总 trait（iLink 长轮询生命周期 + 凭证变更/删除联动；测试实例可为 None）
    pub wechat_channel_dal: Option<Arc<dyn crate::service::dal::wechat::WechatDal>>,
    /// 邮件 DAL 总 trait（IMAP 轮询生命周期 + 凭证变更/删除联动；测试实例可为 None）
    pub email_channel_dal: Option<Arc<dyn crate::service::dal::email::EmailDal>>,
    /// 用户 DAL（身份凭证资产读写；测试实例可为 None）
    pub user_dal: Option<Arc<dyn crate::service::dal::user::UserDal + Send + Sync>>,
    /// 工具授权编排（内存授权存储内聚于该服务；§14.2 存储落点 domain 定案；
    /// Arc 与 AuthorizationGate 装配共享同一实例）
    pub tool_authorization: Arc<tool_authorization::AuthorizationService>,
}

impl FinanceDomainImpl {
    /// 创建 Domain 实例
    pub fn new(
        model_provider_dal: Arc<dyn ModelProviderDal>,
        message_channel_dal: Arc<dyn MessageChannelDal>,
        mcp_server_dal: Arc<dyn McpServerDal + Send + Sync>,
        mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
        tool_dal: Arc<dyn ToolDal>,
        brain_dal: Arc<dyn BrainDal>,
        attachment_dal: Arc<dyn AttachmentDal + Send + Sync>,
    ) -> Self {
        Self {
            model_provider_dal,
            message_channel_dal,
            mcp_server_dal,
            mcp_tool_dal,
            tool_dal,
            brain_dal,
            attachment_dal,
            lark_channel_dal: None,
            wechat_channel_dal: None,
            email_channel_dal: None,
            user_dal: None,
            tool_authorization: tool_authorization::init_shared_service(),
        }
    }

    /// 注入飞书 DAL（渠道生命周期联动 + 凭证变更联动）
    pub fn with_lark_channel_dal(
        mut self,
        lark_channel_dal: Arc<dyn crate::service::dal::lark::LarkDal>,
    ) -> Self {
        self.lark_channel_dal = Some(lark_channel_dal);
        self
    }

    /// 注入微信 DAL（iLink 长轮询生命周期 + 凭证变更/删除联动）
    pub fn with_wechat_channel_dal(
        mut self,
        wechat_channel_dal: Arc<dyn crate::service::dal::wechat::WechatDal>,
    ) -> Self {
        self.wechat_channel_dal = Some(wechat_channel_dal);
        self
    }

    /// 注入邮件 DAL（IMAP 轮询生命周期 + 凭证变更/删除联动）
    pub fn with_email_channel_dal(
        mut self,
        email_channel_dal: Arc<dyn crate::service::dal::email::EmailDal>,
    ) -> Self {
        self.email_channel_dal = Some(email_channel_dal);
        self
    }

    /// 注入用户 DAL（身份凭证资产读写）
    pub fn with_user_dal(
        mut self,
        user_dal: Arc<dyn crate::service::dal::user::UserDal + Send + Sync>,
    ) -> Self {
        self.user_dal = Some(user_dal);
        self
    }
}

impl FinanceDomain for FinanceDomainImpl {
    fn model_provider_manage(&self) -> &dyn ModelProviderManage {
        self
    }

    fn message_channel_manage(&self) -> &dyn MessageChannelManage {
        self
    }

    fn tool_provider_manage(&self) -> &dyn ToolProviderManage {
        self
    }

    fn mcp_server_manage(&self) -> &dyn McpServerManage {
        self
    }

    fn mcp_tool_manage(&self) -> &dyn McpToolManage {
        self
    }

    fn attachment_manage(&self) -> &dyn AttachmentManage {
        self
    }

    fn identity_credential_manage(&self) -> &dyn IdentityCredentialManage {
        self
    }

    fn tool_authorization_manage(&self) -> &dyn ToolAuthorizationManage {
        self.tool_authorization.as_ref()
    }
}
