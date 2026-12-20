//! Finance 域 API - 模型提供商、工具、附件、MCP 服务器、消息渠道

use common::api::{
    AttachmentDetail, AttachmentSearchResult, AuthorizationDecisionRequest,
    AuthorizationDecisionResponse, AuthorizationDetailDto, AuthorizationQueryRequest,
    CallModelRequest, CallModelResponse, CreateMcpServerRequest, CreateMcpServerResponse,
    CreateModelProviderRequest, CreateModelProviderResponse, CreateTextAttachmentRequest,
    CreateToolRequest, CreateToolResponse, DebugCallToolRequest, DebugCallToolResponse,
    GetModelProviderRequest, GetModelProviderResponse, GetToolRequest, GetToolResponse,
    ListMcpServersResponse, ListModelProvidersResponse, ListToolsRequest, MessageChannelListItem,
    ModelCapabilityMatrixResponse, PagedResult, QueryToolCallEntriesRequest,
    QueryToolCallEntriesResponse, RevokeAuthorizationRequest, SearchAttachmentsRequest,
    SearchToolsRequest, SwitchEmbeddingProviderRequest, SwitchEmbeddingProviderResponse,
    SyncMcpToolsResponse, TestConnectionResponse, TestMessageChannelConnectionResponse,
    ToolListItem, ToolQueryRequest, UpdateAttachmentContentRequest, UpdateMcpServerRequest,
    UpdateMcpServerResponse, UpdateMcpServerStatusRequest, UpdateMessageChannelStatusRequest,
    UpdateModelProviderRequest, UpdateModelProviderResponse, UpdateToolRequest, UpdateToolResponse,
    UpdateToolStatusRequest,
};
use std::collections::BTreeMap;
use web_sys::FormData;

use super::{
    ApiError, api_delete, api_get, api_get_or_default, api_post, api_post_multipart, api_put,
    api_put_empty,
};

// ===== 模型提供商 =====

pub async fn list_model_providers() -> Result<ListModelProvidersResponse, ApiError> {
    api_get_or_default("/api/v1/finance/model-providers").await
}

/// 能力矩阵：每个厂商当前有协议实现的能力集合
///
/// 创建表单「先选提供商 → 再选能力」的唯一过滤依据；后端由各能力分发表派生，
/// 前端不自建厂商-能力映射（两套表必然漂移）。
pub async fn get_model_capability_matrix() -> Result<ModelCapabilityMatrixResponse, ApiError> {
    api_get_or_default("/api/v1/finance/model-providers/capabilities").await
}

pub async fn get_model_provider(
    req: GetModelProviderRequest,
) -> Result<GetModelProviderResponse, ApiError> {
    let qs = super::build_query_string(&[
        (
            "with_model_call_stats",
            req.with_model_call_stats.map(|v| v.to_string()),
        ),
        (
            "stats_start_time",
            req.stats_start_time.map(|v| v.to_string()),
        ),
        ("stats_end_time", req.stats_end_time.map(|v| v.to_string())),
        ("stats_interval", req.stats_interval.clone()),
    ]);
    api_get(&format!("/api/v1/finance/model-providers/{}{}", req.id, qs)).await
}

pub async fn create_model_provider(
    req: CreateModelProviderRequest,
) -> Result<CreateModelProviderResponse, ApiError> {
    api_post("/api/v1/finance/model-providers", &req).await
}

pub async fn update_model_provider(
    req: UpdateModelProviderRequest,
) -> Result<UpdateModelProviderResponse, ApiError> {
    api_put(&format!("/api/v1/finance/model-providers/{}", req.id), &req).await
}

/// 启用/禁用模型提供商
/// 启用 Embedding Provider 时可能返回 409（需切换），前端可通过 ApiError.error_code 检测
pub async fn toggle_model_provider(id: &str, status: i32) -> Result<(), ApiError> {
    // 统一到 UpdateModelProviderRequest 单一 DTO（与 PUT /model-providers/{id} handler 一致），
    // 移除冗余的 UpdateModelProviderStatusRequest，避免同一路由出现两份 request DTO 漂移。
    let req = UpdateModelProviderRequest {
        id: id.to_string(),
        status: Some(status),
        ..Default::default()
    };
    api_put_empty(&format!("/api/v1/finance/model-providers/{}", id), &req).await
}

pub async fn delete_model_provider(id: &str) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/finance/model-providers/{}", id)).await
}

/// 连通性测试：用默认 prompt（"Hello!"）探活
///
/// body 为空即可——`id` 由 URL path 提供（`source = "path"` 字段不必在 body 里
/// 冗余复述），`prompt` 留空则服务端回落到默认值。
pub async fn test_model_provider_connection(id: &str) -> Result<TestConnectionResponse, ApiError> {
    let body = serde_json::json!({});
    api_post(
        &format!("/api/v1/finance/model-providers/{}/test", id),
        &body,
    )
    .await
}

pub async fn call_model_provider(req: CallModelRequest) -> Result<CallModelResponse, ApiError> {
    // 用 DTO 完整拼接 body（含 id + prompt），前后端同一结构体避免序列化不匹配
    api_post(
        &format!("/api/v1/finance/model-providers/{}/call", req.id),
        &req,
    )
    .await
}

/// 切换 Embedding Provider（需用户确认）
/// 返回 ApiError 以便前端检测 409 embedding_provider_switch_required 错误
pub async fn switch_embedding_provider(
    req: SwitchEmbeddingProviderRequest,
) -> Result<SwitchEmbeddingProviderResponse, ApiError> {
    api_post(
        &format!("/api/v1/finance/model-providers/{}/switch", req.id),
        &req,
    )
    .await
}

// ===== 工具管理 =====

pub async fn list_tools(req: ListToolsRequest) -> Result<PagedResult<ToolListItem>, ApiError> {
    let url = super::build_pagination_url("/api/v1/finance/tools", &req.pagination);
    api_get(&url).await
}

pub async fn query_tools(req: &ToolQueryRequest) -> Result<PagedResult<ToolListItem>, ApiError> {
    api_post("/api/v1/finance/tools/query", req).await
}

pub async fn search_tools(req: &SearchToolsRequest) -> Result<PagedResult<ToolListItem>, ApiError> {
    api_post("/api/v1/finance/tools/search", req).await
}

pub async fn get_tool(req: GetToolRequest) -> Result<GetToolResponse, ApiError> {
    let qs = super::build_query_string(&[
        ("with_stats", req.with_stats.map(|v| v.to_string())),
        (
            "stats_time_start",
            req.stats_time_start.map(|v| v.to_string()),
        ),
        ("stats_time_end", req.stats_time_end.map(|v| v.to_string())),
    ]);
    api_get(&format!("/api/v1/finance/tools/{}{}", req.id, qs)).await
}

#[allow(dead_code)]
pub async fn create_tool(req: CreateToolRequest) -> Result<CreateToolResponse, ApiError> {
    api_post("/api/v1/finance/tools", &req).await
}

pub async fn update_tool(req: UpdateToolRequest) -> Result<UpdateToolResponse, ApiError> {
    api_put(&format!("/api/v1/finance/tools/{}", req.id), &req).await
}

pub async fn update_tool_status(req: UpdateToolStatusRequest) -> Result<(), ApiError> {
    // 用 DTO 完整拼接 body（含 id + status），前后端同一结构体避免序列化不匹配
    api_put_empty(&format!("/api/v1/finance/tools/{}/status", req.id), &req).await
}

pub async fn delete_tool(id: &str) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/finance/tools/{}", id)).await
}

/// 工具调试调用（管理员专用）
///
/// 在工具详情页直接调用工具进行调试，返回执行结果 + tool_call_id。
/// 需 Admin 及以上权限。
pub async fn debug_call_tool(req: DebugCallToolRequest) -> Result<DebugCallToolResponse, ApiError> {
    // 用 DTO 完整拼接 body（含 id + args），前后端同一结构体避免序列化不匹配
    api_post(
        &format!("/api/v1/finance/tools/{}/debug-call", req.id),
        &req,
    )
    .await
}

// ===== 消息渠道 =====

/// 列出消息渠道。
///
/// 后端 `list_message_channels` 返回的是标准分页信封 `PagedResult<MessageChannelListItem>`
///（`{items, total}`），与 `list_agents` / `list_projects` 等分页接口一致。
/// 此前这里用的是孤立的 `ListMessageChannelsResponse`（字段名为 `channels`），
/// 该 DTO 后端从未使用，导致反序列化报 `missing field 'channels'`。
pub async fn list_message_channels() -> Result<PagedResult<MessageChannelListItem>, ApiError> {
    api_get("/api/v1/finance/message-channels").await
}

pub async fn create_message_channel(
    req: common::api::CreateMessageChannelRequest,
) -> Result<common::api::CreateMessageChannelResponse, ApiError> {
    api_post("/api/v1/finance/message-channels", &req).await
}

pub async fn update_message_channel(
    req: common::api::UpdateMessageChannelRequest,
) -> Result<common::api::UpdateMessageChannelResponse, ApiError> {
    api_put(
        &format!("/api/v1/finance/message-channels/{}", req.id),
        &req,
    )
    .await
}

pub async fn update_message_channel_status(
    req: UpdateMessageChannelStatusRequest,
) -> Result<(), ApiError> {
    // 用 DTO 完整拼接 body（含 id + status），前后端同一结构体避免序列化不匹配
    api_put_empty(
        &format!("/api/v1/finance/message-channels/{}/status", req.id),
        &req,
    )
    .await
}

pub async fn delete_message_channel(id: &str) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/finance/message-channels/{}", id)).await
}

pub async fn test_message_channel(
    id: &str,
) -> Result<TestMessageChannelConnectionResponse, ApiError> {
    let body = serde_json::json!({});
    api_post(
        &format!("/api/v1/finance/message-channels/{}/test", id),
        &body,
    )
    .await
}

// ===== MCP 服务器 =====

pub async fn list_mcp_servers() -> Result<ListMcpServersResponse, ApiError> {
    api_get_or_default("/api/v1/finance/mcp-servers").await
}

pub async fn create_mcp_server(
    req: CreateMcpServerRequest,
) -> Result<CreateMcpServerResponse, ApiError> {
    api_post("/api/v1/finance/mcp-servers", &req).await
}

pub async fn update_mcp_server(
    req: UpdateMcpServerRequest,
) -> Result<UpdateMcpServerResponse, ApiError> {
    api_put(&format!("/api/v1/finance/mcp-servers/{}", req.id), &req).await
}

pub async fn update_mcp_server_status(req: UpdateMcpServerStatusRequest) -> Result<(), ApiError> {
    // 用 DTO 完整拼接 body（含 id + status），前后端同一结构体避免序列化不匹配
    api_put_empty(
        &format!("/api/v1/finance/mcp-servers/{}/status", req.id),
        &req,
    )
    .await
}

pub async fn delete_mcp_server(id: &str) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/finance/mcp-servers/{}", id)).await
}

/// 同步远端 MCP 工具到该 server 的工具壳。
///
/// `aliases`（远端工具名 → 本地子命令名）只在上一次返回 `conflicts` 后回传，用于消解
/// 命名冲突；有冲突时后端整批不写库，响应里的 `conflicts` 交给别名弹窗收集。
pub async fn sync_mcp_tools(
    id: &str,
    aliases: &BTreeMap<String, String>,
) -> Result<SyncMcpToolsResponse, ApiError> {
    let body = serde_json::json!({ "aliases": aliases });
    api_post(
        &format!("/api/v1/finance/mcp-servers/{}/tools/sync", id),
        &body,
    )
    .await
}

// ===== 附件管理 =====

pub async fn list_attachments() -> Result<Vec<AttachmentDetail>, ApiError> {
    // 后端按项目分页约定返回 PagedResult（data:{items,total}），
    // 这里解析整页信封后只取 items，保持页面侧 Vec<AttachmentDetail> 契约不变。
    let page: PagedResult<AttachmentDetail> = api_get("/api/v1/finance/attachments").await?;
    Ok(page.items)
}

/// 混合搜索附件（FTS5 + 向量语义），返回带命中信息的分页结果。
pub async fn search_attachments(
    req: &SearchAttachmentsRequest,
) -> Result<PagedResult<AttachmentSearchResult>, ApiError> {
    api_post("/api/v1/finance/attachments/search", req).await
}

pub async fn create_text_attachment(
    req: CreateTextAttachmentRequest,
) -> Result<AttachmentDetail, ApiError> {
    api_post("/api/v1/finance/attachments/text", &req).await
}

/// 上传文件附件（multipart/form-data）
/// 需要传入已经构造好的 FormData（含 `file` 字段和 `purpose` 字段）
pub async fn upload_attachment(form: FormData) -> Result<AttachmentDetail, ApiError> {
    api_post_multipart("/api/v1/finance/attachments/upload", form).await
}

pub async fn get_attachment(id: &str) -> Result<AttachmentDetail, ApiError> {
    api_get(&format!("/api/v1/finance/attachments/{}", id)).await
}

pub async fn delete_attachment(id: &str) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/finance/attachments/{}", id)).await
}

// ===== Attachment 内容 =====

/// 获取附件内容（仅 text 类型附件可获取）
pub async fn get_attachment_content(
    id: &str,
) -> Result<common::api::AttachmentContentResponse, ApiError> {
    api_get(&format!("/api/v1/finance/attachments/{}/content", id)).await
}

/// 更新文本附件内容
pub async fn update_attachment_content(
    req: UpdateAttachmentContentRequest,
) -> Result<common::api::AttachmentContentResponse, ApiError> {
    api_put(
        &format!("/api/v1/finance/attachments/{}/content", req.id),
        &req,
    )
    .await
}

// ===== MCP Server 详情 =====

pub async fn get_mcp_server(id: &str) -> Result<common::api::GetMcpServerResponse, ApiError> {
    api_get(&format!("/api/v1/finance/mcp-servers/{}", id)).await
}

// ===== Message Channel 详情 =====

pub async fn get_message_channel(
    id: &str,
) -> Result<common::api::GetMessageChannelResponse, ApiError> {
    api_get(&format!("/api/v1/finance/message-channels/{}", id)).await
}

/// 分页查询渠道绑定的外部会话（入站路由记录的私聊 / 群会话）
pub async fn list_message_channel_conversations(
    id: &str,
    limit: usize,
    offset: usize,
) -> Result<common::api::ListMessageChannelConversationsResponse, ApiError> {
    api_get(&format!(
        "/api/v1/finance/message-channels/{}/conversations?limit={}&offset={}",
        id, limit, offset
    ))
    .await
}

/// 更新外部会话绑定（把某群会话绑到项目 / 改群名备注）
pub async fn update_message_channel_conversation(
    req: common::api::UpdateMessageChannelConversationRequest,
) -> Result<(), ApiError> {
    api_put_empty(
        &format!("/api/v1/finance/message-channels/{}/conversations", req.id),
        &req,
    )
    .await
}

// ===== 工具调用记录 =====

pub async fn query_tool_call_entries(
    params: &QueryToolCallEntriesRequest,
) -> Result<QueryToolCallEntriesResponse, ApiError> {
    let qs = super::build_query_string(&[
        ("call_id", params.call_id.clone()),
        ("agent_id", params.agent_id.clone()),
        ("agent_ids", params.agent_ids.clone()),
        ("project_id", params.project_id.clone()),
        (
            "without_project",
            params.without_project.map(|v| v.to_string()),
        ),
        ("task_id", params.task_id.clone()),
        ("tool_id", params.tool_id.clone()),
        // 用 serde 序列化枚举，与后端 QueryToolCallEntriesRequest.status 的反序列化保持一致；
        // 不再用 Debug 字符串，避免枚举加 rename/变体带数据后静默失效。
        (
            "status",
            params.status.and_then(|s| {
                serde_json::to_string(&s)
                    .ok()
                    .map(|j| j.trim_matches('"').to_string())
            }),
        ),
        ("started_after", params.started_after.map(|v| v.to_string())),
        (
            "started_before",
            params.started_before.map(|v| v.to_string()),
        ),
        ("limit", params.limit.map(|v| v.to_string())),
        ("offset", params.offset.map(|v| v.to_string())),
    ]);
    api_get_or_default(&format!("/api/v1/finance/tool-call-entries{}", qs)).await
}

pub async fn get_tool_call_entry(
    call_id: &str,
) -> Result<common::api::GetToolCallEntryResponse, ApiError> {
    api_get(&format!("/api/v1/finance/tool-call-entries/{}", call_id)).await
}

// ===== 工具 Tags 聚合 =====

/// 列出所有启用工具的不重复 tag 列表
pub async fn list_tool_tags() -> Result<common::api::ListToolTagsResponse, ApiError> {
    api_get("/api/v1/finance/tools/tags").await
}

// ===== 工具授权审批（拦截建单 → 审批面决策）=====

/// 授权单列表（状态/申请人/工具过滤）。
///
/// 归属基准由后端按 ctx 强制注入（Agent ctx → 仅本人申请单；user ctx → 自己名下全量）。
/// `AuthorizationQueryRequest` 未标注 `#[param(source = "query")]`，后端生成的是
/// JSON body 形态 handler ⇒ 走 POST `/query`（而非 GET query string）。
pub async fn list_tool_authorizations(
    req: &AuthorizationQueryRequest,
) -> Result<Vec<AuthorizationDetailDto>, ApiError> {
    api_post("/api/v1/finance/tool-authorizations/query", req).await
}

/// 审批决策：Approve 签发受限授权（scope 可裁量）/ Reject 落档。
///
/// 平台直批通道要求 user ctx（Agent ctx 会被 domain 结构性拒绝）；
/// `scope` 省略即沿用建单签名的最窄授权（默认次数与 TTL 由后端按规则幂等性给）。
pub async fn decide_tool_authorization(
    req: &AuthorizationDecisionRequest,
) -> Result<AuthorizationDecisionResponse, ApiError> {
    api_post("/api/v1/finance/tool-authorizations/decide", req).await
}

/// 撤销授权单（Pending/Active → Revoked，即时生效；终态不可撤销）
pub async fn revoke_tool_authorization(
    req: &RevokeAuthorizationRequest,
) -> Result<AuthorizationDecisionResponse, ApiError> {
    api_post("/api/v1/finance/tool-authorizations/revoke", req).await
}
