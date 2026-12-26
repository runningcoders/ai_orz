//! Handler: PUT /api/v1/message-channels/{id}/conversations - Update conversation binding
//!
//! 更新某条外部会话绑定的项目归属 / 用户归属 / 群备注。归属校验：会话必须属于
//! `params.id` 渠道，渠道属于当前组织，且调用方对该渠道有管理权——
//! Agent 上下文必须是渠道绑定的 agent，人上下文必须是渠道 owner。

use crate::pkg::RequestContext;
use crate::service::domain::finance::domain;
use crate::service::domain::organization;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::UpdateMessageChannelConversationRequest;
use common::constants::sentinel::CLEAR_FIELD_SENTINEL;
use common::error::{Result, bail_err, err};

/// 更新外部会话绑定（项目归属 / 用户归属 / 群备注）
#[register_handler_tool(
    id = "update_message_channel_conversation",
    name = "Update Channel Conversation Binding",
    description = "Bind an external group conversation to a project and/or set its display name on a channel you can manage. Empty project_id unbinds; display_name updates the group note. Callable by the agent the channel is assigned to, or by the human owner of the channel, within the current organization. Only group conversations can be bound to a project. p2p conversations can be bound to a user (user_id); group conversations to a project.",
    params = "common::api::UpdateMessageChannelConversationRequest",
    tags = "messaging,project_management"
)]
#[generate_http_handler]
pub async fn update_message_channel_conversation(
    ctx: RequestContext,
    params: UpdateMessageChannelConversationRequest,
) -> Result<()> {
    let org_id = ctx
        .organization_id
        .clone()
        .ok_or_else(|| err!(InvalidRequest, "当前请求缺少组织上下文"))?;

    // 归属校验：渠道属于当前组织
    let channel = domain()
        .message_channel_manage()
        .get_message_channel(ctx.clone(), &params.id)
        .await?
        .ok_or_else(|| err!(NotFound, "MessageChannel {} not found", params.id))?;
    if channel.po.org_id != org_id {
        bail_err!(NotFound, "MessageChannel {} not found", params.id);
    }

    // 管理权判据分上下文：渠道是给 Agent 配的 bot，配给谁谁就能改它的会话绑定，
    // 不必要求渠道 owner 与当前人一致（否则 Agent 在他人会话里唤起的链路会被挡）。
    // - Agent 上下文：必须是这个渠道绑定的 agent；
    // - 人上下文（HTTP 前端）：仍要求渠道 owner。
    // 与 `mark_done`「提交权属于承接人」同构：工具面授权只说明会用工具，
    // 这里才是「这个渠道是不是你的」的资源级校验。
    if let Some(caller) = ctx.agent_id() {
        if channel.agent_id() != Some(caller.as_str()) {
            bail_err!(NotFound, "MessageChannel {} not found", params.id);
        }
    } else {
        let user_id = ctx.uid();
        if user_id.is_empty() || channel.po.user_id != user_id {
            bail_err!(NotFound, "MessageChannel {} not found", params.id);
        }
    }

    // 归属校验：会话记录必须属于该渠道（按 ID 直查，不受分页上限影响）
    let conversation = domain()
        .message_channel_manage()
        .find_conversation_by_id(ctx.clone(), &params.conversation_id)
        .await?
        .ok_or_else(|| {
            err!(
                NotFound,
                "Conversation {} not found",
                params.conversation_id
            )
        })?;
    if conversation.channel_id() != params.id {
        bail_err!(
            NotFound,
            "Conversation {} not found",
            params.conversation_id
        );
    }

    // project_id: None=不改；Some(__clear__ 或空串)=解绑；Some(id)=绑定
    let project_id = params.project_id.as_deref().map(|pid| {
        if pid.trim().is_empty() || pid == CLEAR_FIELD_SENTINEL {
            ""
        } else {
            pid
        }
    });
    // user_id: None=不改；Some(__clear__ 或空串)=解绑；Some(id)=绑定
    let user_id = params.user_id.as_deref().map(|uid| {
        if uid.trim().is_empty() || uid == CLEAR_FIELD_SENTINEL {
            ""
        } else {
            uid
        }
    });
    // 项目与用户互斥：同一个会话只能绑项目或绑用户，二选一
    if project_id.is_some_and(|pid| !pid.is_empty()) && user_id.is_some_and(|uid| !uid.is_empty()) {
        bail_err!(InvalidRequest, "同一个会话只能绑项目或绑用户，二选一");
    }
    // 项目语义是「群」：只有 group 类型的会话才能绑定项目。私聊（p2p）与
    // 存量未知类型（''）一律拒绝绑定——它们绑了也不会参与出站投影，从入口
    // 挡住避免「绑了却不生效」。解绑/仅改备注不受此限制（存量数据也要能清理）。
    if project_id.is_some_and(|pid| !pid.is_empty()) && conversation.chat_type() != "group" {
        bail_err!(
            InvalidRequest,
            "只有群会话可以绑定项目（当前会话类型：{}）",
            if conversation.chat_type().is_empty() {
                "未知"
            } else {
                conversation.chat_type()
            }
        );
    }
    // 用户语义是「私聊」：只有 p2p 类型的会话才能绑定用户。群会话与
    // 存量未知类型（''）一律拒绝绑定；解绑/仅改备注不受此限制。
    if user_id.is_some_and(|uid| !uid.is_empty()) && conversation.chat_type() != "p2p" {
        bail_err!(
            InvalidRequest,
            "只有私聊会话可以绑定用户（当前会话类型：{}）",
            if conversation.chat_type().is_empty() {
                "未知"
            } else {
                conversation.chat_type()
            }
        );
    }
    // 绑定的用户必须存在且属于当前组织（只在绑定分支校验；解绑不校验）
    if let Some(uid) = user_id.filter(|uid| !uid.is_empty()) {
        let user = organization::domain()
            .user_manage()
            .get_user_by_id(ctx.clone(), uid)
            .await?
            .ok_or_else(|| err!(NotFound, "User {} not found", uid))?;
        if user.organization_id != org_id {
            bail_err!(InvalidRequest, "用户 {} 不属于当前组织", uid);
        }
    }
    domain()
        .message_channel_manage()
        .update_conversation_binding(
            ctx,
            &params.conversation_id,
            project_id,
            user_id,
            params.display_name.as_deref(),
        )
        .await
}
