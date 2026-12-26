//! `notify_message_source` / `notify_agent_failure` 的 `reply_to_id` 锚点单测。
//!
//! S3 口径 5：「知会、框架直发，如果当前场景有明确的上下文来源，就补齐」。
//! 这两个入口手里都握着**被处理的那条来源消息**（`message.po.id`），
//! 因此 `reply_to_id` 必须锚到它 —— 通知落回原话题链，而不是自成链根。

use super::*;
use crate::models::file::FileMeta;
use crate::models::message::{Message, MessagePo};
use crate::service::dao::message::MessageQuery;

const SOURCE_ID: &str = "msg_notify_source_anchor";
const SOURCE_ROOT: &str = "msg_notify_source_root";
const SOURCE_THREAD: &str = "omt_notify_source_thread";
const SOURCE_CHAT: &str = "oc_notify_source_chat";

/// 造一条「正在被处理 / 被唤醒」的来源消息：带一个更早的链根与话题 / 群
fn source_message(from_role: MessageRole, from_id: &str, to_id: &str) -> Message {
    let mut po = MessagePo::new(
        SOURCE_ID.to_string(),
        None,
        None,
        from_id.to_string(),
        to_id.to_string(),
        from_role,
        MessageRole::Agent,
        MessageType::Text,
        "来源消息".to_string(),
        None,
        FileMeta::default(),
        None,
        Some(SOURCE_ROOT.to_string()),
        None,
        from_id.to_string(),
    );
    po.thread_id = Some(SOURCE_THREAD.to_string());
    po.chat_id = Some(SOURCE_CHAT.to_string());
    Message::from_po(po)
}

/// 按 `reply_to_id = SOURCE_ID` 回查通知落库的结果
async fn replies_to_source(ctx: &RequestContext) -> Vec<Message> {
    crate::service::dal::message::dal()
        .query(
            ctx.clone(),
            MessageQuery {
                reply_to_id: Some(SOURCE_ID.to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("按 reply_to 查询通知消息")
}

/// User 分支（`send_to_user`）：reply_to 锚来源消息，root / 话题 / 群沿来源链继承
#[sqlx::test]
async fn notify_message_source_user_branch_attaches_reply_to_source_message(
    pool: sqlx::SqlitePool,
) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();
    let source = source_message(MessageRole::User, "user-1", "agent-1");
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &source)
        .await
        .expect("保存来源消息");

    consumer
        .notify_message_source(&ctx, &source, "agent-1", "Agent 已停止：达到唤醒上限")
        .await
        .expect("通知应投递成功");

    let replies = replies_to_source(&ctx).await;
    assert_eq!(replies.len(), 1, "User 分支应落一条通知消息");
    let sent = &replies[0];
    assert_eq!(
        sent.po.reply_to_id.as_deref(),
        Some(SOURCE_ID),
        "reply_to 必须锚到被处理的来源消息"
    );
    assert_eq!(
        sent.po.root_id.as_deref(),
        Some(SOURCE_ROOT),
        "root_id 必须沿来源消息的链"
    );
    assert_eq!(sent.po.thread_id.as_deref(), Some(SOURCE_THREAD));
    assert_eq!(sent.po.chat_id.as_deref(), Some(SOURCE_CHAT));
    assert_eq!(sent.po.to_id, "user-1");
}

/// Agent 分支（`send_to_agent` + AgentNotify）：同样锚来源消息，且消息类型保持知会
#[sqlx::test]
async fn notify_message_source_agent_branch_attaches_reply_to_source_message(
    pool: sqlx::SqlitePool,
) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();
    let source = source_message(MessageRole::Agent, "agent-1", "agent-2");
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &source)
        .await
        .expect("保存来源消息");

    consumer
        .notify_message_source(&ctx, &source, "agent-2", "Agent 已停止：达到唤醒上限")
        .await
        .expect("通知应投递成功");

    let replies = replies_to_source(&ctx).await;
    assert_eq!(replies.len(), 1, "Agent 分支应落一条知会消息");
    let sent = &replies[0];
    assert_eq!(
        sent.po.reply_to_id.as_deref(),
        Some(SOURCE_ID),
        "reply_to 必须锚到被处理的来源消息"
    );
    assert_eq!(
        sent.po.root_id.as_deref(),
        Some(SOURCE_ROOT),
        "root_id 必须沿来源消息的链"
    );
    assert_eq!(sent.po.message_type, MessageType::AgentNotify);
    assert_eq!(sent.po.to_id, "agent-1");
}

/// 模型错误失败通知：同样是来源消息的直接衍生，reply_to 锚来源消息
#[sqlx::test]
async fn notify_agent_failure_attaches_reply_to_source_message(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();
    let source = source_message(MessageRole::User, "user-1", "agent-1");
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &source)
        .await
        .expect("保存来源消息");

    let err = Error::internal("model call failed");
    consumer
        .notify_agent_failure(&ctx, &source, "agent-1", &err, None)
        .await
        .expect("失败通知应投递成功");

    let replies = replies_to_source(&ctx).await;
    assert_eq!(replies.len(), 1, "应落一条失败通知消息");
    let sent = &replies[0];
    assert_eq!(
        sent.po.reply_to_id.as_deref(),
        Some(SOURCE_ID),
        "reply_to 必须锚到被处理的来源消息"
    );
    assert_eq!(
        sent.po.root_id.as_deref(),
        Some(SOURCE_ROOT),
        "root_id 必须沿来源消息的链"
    );
    assert_eq!(sent.po.to_id, "user-1");
}
