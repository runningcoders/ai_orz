//! 取消唤醒后的消息终态：`MessageStatus::Cancelled`（T3）
//!
//! 锁住三件事：
//! 1. 用户取消唤幕后，触发消息 + 本轮吸收的补充消息**一起**落 `Cancelled`（不再保持 Pending）；
//! 2. 正常唤醒结束仍落 `Processed`（取消分支没把正常路径带歪）；
//! 3. 消费入口的终态守卫把 `Cancelled` 当终态：重复投递跳过唤醒（否则「取消」会被重投
//!    变成「过一会儿照样跑」）。
//!
//! ⚠️ 断言的是**判别值通道**（`to_i32()` = 5），不是 serde 变体名 —— 两条通道别写混。

use super::*;
use crate::models::file::FileMeta;
use crate::models::message::{Message, MessagePo};

/// 造一条「已落库的 Pending 消息」，返回 (ctx, message_id)
async fn seed_pending_message(ctx: &RequestContext, tag: &str) -> String {
    let id = format!("msg-cancel-status-{tag}");
    let po = MessagePo::new(
        id.clone(),
        None,
        None,
        "user-1".to_string(),
        "agent-1".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "帮我停一下".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "user-1".to_string(),
    );
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &Message::from_po(po))
        .await
        .expect("保存测试消息");
    id
}

async fn raw_status(ctx: &RequestContext, id: &str) -> MessageStatus {
    crate::service::dal::message::dal()
        .find_by_id_with_recalled(ctx.clone(), id)
        .await
        .expect("读消息")
        .expect("消息应存在")
        .po
        .status
}

/// 取消的唤醒：触发消息 + 吸收的补充消息一起落 `Cancelled`（判别值 5），不再保持 Pending
#[sqlx::test]
async fn cancelled_wake_commits_both_anchor_and_injected_as_cancelled(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();

    let anchor = seed_pending_message(&ctx, "anchor-cancelled").await;
    let injected = seed_pending_message(&ctx, "injected-cancelled").await;

    consumer
        .commit_wake_outcome(&ctx, &anchor, true, std::slice::from_ref(&injected))
        .await;

    assert_eq!(
        raw_status(&ctx, &anchor).await,
        MessageStatus::Cancelled,
        "触发消息必须落 Cancelled（不再保持 Pending）"
    );
    assert_eq!(
        raw_status(&ctx, &injected).await,
        MessageStatus::Cancelled,
        "本轮吸收的补充消息必须一并落 Cancelled"
    );
    // 判别值通道：5，且不是 1（Pending）
    assert_eq!(MessageStatus::Cancelled.to_i32(), 5);
    assert_ne!(
        MessageStatus::Cancelled.to_i32(),
        MessageStatus::Pending.to_i32()
    );
}

/// 正常唤醒：两条路径共用同一次 update_status_batch，正常跑完仍落 `Processed`
#[sqlx::test]
async fn completed_wake_still_commits_processed(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();

    let anchor = seed_pending_message(&ctx, "anchor-done").await;

    consumer
        .commit_wake_outcome(&ctx, &anchor, false, &[])
        .await;

    assert_eq!(raw_status(&ctx, &anchor).await, MessageStatus::Processed);
}

/// 消费入口终态守卫：`Cancelled` 的消息被重投时不再唤醒（Ok 直接返回、状态不动）
#[sqlx::test]
async fn cancelled_message_is_skipped_on_redelivery(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();

    let id = seed_pending_message(&ctx, "guard").await;
    crate::service::dal::message::dal()
        .update_status(ctx.clone(), &id, MessageStatus::Cancelled)
        .await
        .expect("置 Cancelled");

    let event = serde_json::json!({
        "kind": "message.created",
        "message_id": id,
        "project_id": null,
        "task_id": null,
        "from_id": "user-1",
        "from_role": 0,
        "to_id": "agent-1",
        "to_role": 1,
        "message_type": 0,
        "content": "帮我停一下",
        "created_at": 0
    });
    let result = consumer.on_event(ctx.clone(), event).await;
    assert!(
        result.is_ok(),
        "终态守卫应 Ok 跳过，而不是上抛触发 nack 重投"
    );
    assert_eq!(
        raw_status(&ctx, &id).await,
        MessageStatus::Cancelled,
        "守卫不得改动终态"
    );
}
