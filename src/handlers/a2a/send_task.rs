//! SendMessage (A2A v1.0) — 异步提交任务
//!
//! 异步流程（与飞书/前端聊天的唤醒链路完全一致）：
//! 1. JWT/联邦身份提取 user_id
//! 2. 调用 resolve_agent(ctx) 获取前台 Agent（agent 与 project 两个维度，不耦合）
//! 3. 创建 project（对应 A2A task），将 agent.id 作为 owner_agent_id 绑定
//! 4. 创建 message（from=user, to=agent）→ 自动入队 event_queue
//! 5. 立即返回 working 状态的 A2aTask（不等待 Agent 回复）
//!
//! 唤醒由 consumer 异步完成（复用现有链路）：
//! - consumer worker dequeue → handle_agent_message
//! - Agent 回复 message → 客户端通过 GetTask 轮询获取结果

use common::api::AgentMatchCriteria;
use common::api::a2a::{A2aSendMessageParams, A2aTask};
use common::constants::agent_roles::ROLE_A2A_GATEWAY;
use common::enums::{MessageType, ProjectStatus};
use common::error::{Result, bail_err};

use crate::handlers::a2a::mapper::{build_a2a_task, extract_text_from_a2a_message};
use crate::models::events::make_a2a_context_tag;
use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
use crate::pkg::RequestContext;
use crate::service::dal::message_channel;
use crate::service::domain::hr::domain as hr_domain;
use crate::service::domain::message::{self, SendToAgentCommand};
use crate::service::domain::project::domain as project_domain;

/// 处理 SendMessage 请求（异步提交）
pub async fn handle_send_task(
    ctx: RequestContext,
    params: A2aSendMessageParams,
) -> Result<A2aTask> {
    let user_id = ctx.uid();
    if user_id.is_empty() {
        bail_err!(InvalidRequest, "A2A 请求缺少用户上下文");
    }

    // v1.0：服务端分配 contextId（客户端可建议，缺省由本端生成），并持久化到 tags
    // 供 GetTask / 回调快照还原，保证多轮会话按 contextId 分组
    let context_id = params
        .message
        .context_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());

    // 1. handler 层显式查询前台 Agent（A2A 入口优先命中 a2a_gateway 系统角色）
    let agent = hr_domain()
        .resolve_agent(ctx.clone(), AgentMatchCriteria::by_role(ROLE_A2A_GATEWAY))
        .await?
        .ok_or_else(|| common::error::Error::not_found("无可用前台 Agent"))?;
    let agent_id = agent.po.id.clone();

    // 2. 创建 project（对应 A2A task），将 agent.id 作为 owner_agent_id 绑定
    let content_text = extract_text_from_a2a_message(&params.message);
    let project_name = match content_text.char_indices().nth(50) {
        Some((idx, _)) => format!("A2A: {}...", &content_text[..idx]),
        None => format!("A2A: {}", content_text),
    };
    let mut tags = vec!["a2a".to_string(), make_a2a_context_tag(&context_id)];
    if let Some(peer_org) = ctx.caller_organization_id() {
        tags.push(format!("federation:{}", peer_org));
    }

    let project = project_domain()
        .project_manage()
        .create(
            ctx.clone(),
            project_name.clone(),
            format!("A2A 协议任务（context: {:?}）", context_id),
            0,
            tags,
            Some(agent_id.clone()),
            user_id.clone(),
            user_id.clone(),
        )
        .await?;

    let project_id = project.po.id.clone();

    // 3. 创建 message（from=user, to=agent）→ 自动入队 event_queue
    let cmd = SendToAgentCommand {
        from_id: &user_id,
        from_role: common::enums::MessageRole::User,
        to_agent_id: &agent_id,
        content: &content_text,
        project_id: Some(&project_id),
        task_id: None,
        reply_to_id: None,
        external: Default::default(),
        attachment_ids: None,
        message_type: MessageType::Text,
    };
    let _message = message::domain()
        .delivery()
        .send_to_agent(ctx.clone(), cmd)
        .await?;

    // 4.5 推送通知配置（v1.0：configuration.taskPushNotificationConfig.url）
    let notification_url = params
        .configuration
        .as_ref()
        .and_then(|c| c.task_push_notification_config.as_ref())
        .map(|cfg| cfg.url.clone());
    if let Some(notification_url) = notification_url {
        let channel_po = MessageChannelPo::new(
            common::new_id!(MessageChannel),
            ctx.organization_id().unwrap_or(&"".to_string()).to_string(),
            user_id.clone(),
            None,
            common::enums::ChannelType::A2aCallback,
            format!("A2A Callback for {}", project_name),
            Some(notification_url),
            None,
            None,
            ChannelConfig::default(),
            user_id.clone(),
        );
        let mut channel = MessageChannel::from_po(channel_po);
        channel.po.scope_project = Some(project_id.clone());
        message_channel::dal()
            .create_channel(ctx.clone(), &channel)
            .await?;
    }

    // 5. 立即返回 working 状态的 A2aTask（客户端通过 GetTask 轮询直到终态）
    //    v1.0：history 应包含触发本次任务的 ROLE_USER 消息
    let messages = message::domain()
        .management()
        .list_by_project_id(ctx.clone(), &project_id)
        .await?;
    Ok(build_a2a_task(
        &project_id,
        ProjectStatus::InProgress,
        &messages,
        &[],
        Some(context_id),
    ))
}
