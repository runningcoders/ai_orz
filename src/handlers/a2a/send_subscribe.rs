//! SendStreamingMessage (A2A v1.0) — SSE 流式提交任务
//!
//! 流程：
//! 1. JWT 提取 user_id
//! 2. 创建 project + message（同 SendMessage）
//! 3. 订阅用户的 SSE channel（复用现有 message_push 机制）
//! 4. 返回 SSE 流：每个事件为 JSON-RPC 响应，result 为 StreamResponse（含 task 快照）
//!
//! 关键：复用现有 SSE 基础设施（message_push_dal），A2A 客户端和前端页面共享同一个
//! 用户级 broadcast channel。

use axum::Extension;
use axum::response::sse::{Event, Sse};
use futures_util::{Stream, StreamExt};
use std::convert::Infallible;
use std::pin::Pin;
use tokio_stream::wrappers::BroadcastStream;

use common::api::AgentMatchCriteria;
use common::api::a2a::{A2aSendMessageParams, JsonRpcResponse, StreamResponse, error_codes};
use common::constants::agent_roles::ROLE_A2A_GATEWAY;
use common::error::Result;
use serde_json::json;

use crate::handlers::a2a::mapper::{build_a2a_task, extract_text_from_a2a_message};
use crate::models::events::make_a2a_context_tag;
use crate::pkg::RequestContext;
use crate::pkg::http::sse::{CleanupStream, keep_alive, ping_event};
use crate::service::dal::message_push::SsePushPayload;
use crate::service::domain::message;
use crate::service::domain::project::domain as project_domain;

type SseStream = Pin<Box<dyn Stream<Item = std::result::Result<Event, Infallible>> + Send>>;

/// SSE 错误事件：规范每行 `data:` 是完整 JSON-RPC 响应
fn sse_error(msg: &str) -> Event {
    Event::default().data(
        serde_json::to_string(&JsonRpcResponse::error(
            json!(1),
            error_codes::INTERNAL_ERROR,
            msg.to_string(),
        ))
        .unwrap_or_default(),
    )
}

/// 处理 SendStreamingMessage 请求（SSE 流式响应）
pub async fn handle_send_subscribe(
    Extension(ctx): Extension<RequestContext>,
    axum::Json(params): axum::Json<A2aSendMessageParams>,
) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    let user_id = ctx.uid().to_string();
    if user_id.is_empty() {
        let stream: SseStream = Box::pin(futures_util::stream::once(async {
            Ok(sse_error("A2A 请求缺少用户上下文"))
        }));
        return Sse::new(stream).keep_alive(keep_alive());
    }

    let (project_id, context_id) = match do_create_project_and_message(ctx.clone(), params).await {
        Ok((pid, cid)) => (pid, cid),
        Err(e) => {
            let stream: SseStream = Box::pin(futures_util::stream::once(async move {
                Ok(sse_error(&format!("创建任务失败: {}", e)))
            }));
            return Sse::new(stream).keep_alive(keep_alive());
        }
    };

    let subscribe_result = match message::domain()
        .delivery()
        .subscribe_sse(ctx.clone(), &user_id)
        .await
    {
        Ok(sr) => sr,
        Err(e) => {
            let stream: SseStream = Box::pin(futures_util::stream::once(async move {
                Ok(sse_error(&format!("订阅消息流失败: {}", e)))
            }));
            return Sse::new(stream).keep_alive(keep_alive());
        }
    };

    let connection_id = subscribe_result.connection_id.clone();
    let rx = subscribe_result.receiver;

    let ctx_clone = ctx.clone();
    let project_id_clone = project_id.clone();
    let context_id_clone = context_id.clone();

    let stream = BroadcastStream::new(rx).then(move |msg| {
        let ctx = ctx_clone.clone();
        let project_id = project_id_clone.clone();
        let context_id = context_id_clone.clone();
        async move {
            match msg {
                Ok(data) => {
                    let payload: SsePushPayload = match serde_json::from_str(&data) {
                        Ok(p) => p,
                        Err(_) => return Ok(sse_error("无效的消息格式")),
                    };

                    if payload.project_id.as_deref() != Some(project_id.as_str()) {
                        return Ok(ping_event());
                    }

                    match build_task_event(ctx, &project_id, &context_id).await {
                        Ok(task_json) => Ok(Event::default().data(task_json)),
                        Err(e) => Ok(sse_error(&format!("{}", e))),
                    }
                }
                Err(_) => Ok(ping_event()),
            }
        }
    });

    let ctx_cleanup = ctx.clone();
    let conn_id_cleanup = connection_id.clone();
    let stream: SseStream = Box::pin(CleanupStream::new(Box::pin(stream), move || {
        let ctx = ctx_cleanup;
        let conn_id = conn_id_cleanup;
        tokio::spawn(async move {
            let _ = message::domain()
                .delivery()
                .unsubscribe_sse(ctx, &conn_id)
                .await;
        });
    }));

    Sse::new(stream).keep_alive(keep_alive())
}

async fn do_create_project_and_message(
    ctx: RequestContext,
    params: A2aSendMessageParams,
) -> Result<(String, String)> {
    let user_id = ctx.uid();
    // v1.0：服务端分配 contextId（客户端可建议），持久化到 tags 供后续事件还原
    let context_id = params
        .message
        .context_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());

    let agent = crate::service::domain::hr::domain()
        .resolve_agent(ctx.clone(), AgentMatchCriteria::by_role(ROLE_A2A_GATEWAY))
        .await?
        .ok_or_else(|| common::error::Error::not_found("无可用前台 Agent"))?;
    let agent_id = agent.po.id.clone();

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
            project_name,
            format!("A2A 协议任务（context: {:?}）", context_id),
            0,
            tags,
            Some(agent_id.clone()),
            user_id.clone(),
            user_id.clone(),
        )
        .await?;

    let project_id = project.po.id.clone();

    let cmd = message::SendToAgentCommand {
        from_id: &user_id,
        from_role: common::enums::MessageRole::User,
        to_agent_id: &agent_id,
        content: &content_text,
        project_id: Some(&project_id),
        task_id: None,
        reply_to_id: None,
        external: Default::default(),
        attachment_ids: None,
        message_type: common::enums::MessageType::Text,
    };
    let _message = message::domain()
        .delivery()
        .send_to_agent(ctx.clone(), cmd)
        .await?;

    Ok((project_id, context_id))
}

async fn build_task_event(
    ctx: RequestContext,
    project_id: &str,
    context_id: &str,
) -> Result<String> {
    let project = project_domain()
        .project_manage()
        .get(ctx.clone(), project_id)
        .await?
        .ok_or_else(|| common::error::Error::not_found("Project"))?;

    let messages = message::domain()
        .management()
        .list_by_project_id(ctx.clone(), project_id)
        .await?;

    let task = build_a2a_task(
        project_id,
        project.po.status,
        &messages,
        &[],
        Some(context_id.to_string()),
    );
    let stream_response = StreamResponse {
        task: Some(task),
        message: None,
        status_update: None,
        artifact_update: None,
    };
    let rpc =
        JsonRpcResponse::success(serde_json::json!(1), serde_json::to_value(stream_response)?);
    Ok(serde_json::to_string(&rpc)?)
}
