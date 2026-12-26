//! update_message_channel_conversation handler 测试：user_id 三态 + p2p-only + 互斥 + 同 org 校验
//!
//! 覆盖：
//! - p2p 会话可绑定用户（Some(id) → 落库）
//! - `None` = 不改；`__clear__` / 空串 = 解绑
//! - group 会话拒绝绑用户（文案对称）
//! - project_id 与 user_id 同给 → 互斥拒绝
//! - user 不存在 → NotFound；user 跨 org → InvalidRequest
//! - list_message_channel_conversations 的 Item 暴露 user_id

use common::api::{
    ListMessageChannelConversationsRequest, UpdateMessageChannelConversationRequest,
};
use common::constants::sentinel::CLEAR_FIELD_SENTINEL;
use common::enums::{ChannelType, UserRole};
use common::error::ErrorCode;
use sqlx::SqlitePool;

use crate::models::message_channel::{ChannelConfig, MessageChannelPo};
use crate::models::message_channel_conversation::MessageChannelConversationPo;
use crate::models::user::UserPo;
use crate::service::dao::message_channel;
use crate::service::dao::message_channel_conversation;
use crate::service::dao::user;

use super::list_message_channel_conversations::list_message_channel_conversations;
use super::update_message_channel_conversation::update_message_channel_conversation;

fn init_test_singletons() {
    crate::pkg::request_context_test_support::init_service_for_test();
}

/// 构造带组织上下文的测试 ctx（handler 强制校验 org_id + 渠道 owner）
fn test_ctx(pool: SqlitePool) -> crate::pkg::RequestContext {
    let storage = crate::pkg::storage::test_support::create_test_storage(pool);
    crate::pkg::RequestContext::builder()
        .user_id("editor".to_string())
        .organization_id("org-1".to_string())
        .storage(storage)
        .build()
}

async fn insert_webhook_channel(ctx: crate::pkg::RequestContext, id: &str) {
    let po = MessageChannelPo::new(
        id.to_string(),
        "org-1".to_string(),
        "editor".to_string(),
        None,
        ChannelType::Webhook,
        "测试渠道".to_string(),
        Some("https://example.com/hook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        "editor".to_string(),
    );
    message_channel::new()
        .insert(ctx, &po)
        .await
        .expect("channel should be inserted");
}

async fn insert_conversation(
    ctx: crate::pkg::RequestContext,
    id: &str,
    channel_id: &str,
    chat_type: &str,
    user_id: Option<&str>,
) {
    let po = MessageChannelConversationPo {
        id: id.to_string(),
        channel_type: ChannelType::Webhook,
        external_app_id: "app-1".to_string(),
        external_tenant_key: "tenant-1".to_string(),
        external_chat_id: format!("chat-{id}"),
        channel_id: channel_id.to_string(),
        project_id: None,
        chat_type: chat_type.to_string(),
        display_name: None,
        user_id: user_id.map(str::to_string),
        created_at: 1,
        updated_at: 1,
    };
    message_channel_conversation::dao()
        .upsert(ctx, &po)
        .await
        .expect("conversation should be inserted");
}

async fn insert_user(ctx: crate::pkg::RequestContext, id: &str, org_id: &str) {
    let po = UserPo::new(
        id.to_string(),
        org_id.to_string(),
        format!("{id}-name"),
        format!("{id}-display"),
        String::new(),
        String::new(),
        UserRole::Member,
        "admin".to_string(),
    );
    user::dao()
        .insert(ctx, &po)
        .await
        .expect("user should be inserted");
}

async fn persisted_user_id(ctx: crate::pkg::RequestContext, id: &str) -> Option<String> {
    message_channel_conversation::dao()
        .find_by_id(ctx, id)
        .await
        .expect("conversation lookup should succeed")
        .expect("conversation should exist")
        .user_id
}

fn bind_request(
    id: &str,
    conversation_id: &str,
    user_id: Option<&str>,
) -> UpdateMessageChannelConversationRequest {
    UpdateMessageChannelConversationRequest {
        id: id.to_string(),
        conversation_id: conversation_id.to_string(),
        user_id: user_id.map(str::to_string),
        ..Default::default()
    }
}

/// p2p 会话可绑定同组织用户
#[sqlx::test(migrations = "./migrations")]
async fn update_conversation_binds_user_on_p2p(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-p2p").await;
    insert_conversation(ctx.clone(), "conv-p2p", "ch-p2p", "p2p", None).await;
    insert_user(ctx.clone(), "u-1", "org-1").await;

    update_message_channel_conversation(
        ctx.clone(),
        bind_request("ch-p2p", "conv-p2p", Some("u-1")),
    )
    .await
    .expect("p2p conversation should bind user");

    assert_eq!(
        persisted_user_id(ctx.clone(), "conv-p2p").await.as_deref(),
        Some("u-1")
    );
}

/// user_id 三态：None=不改（只改备注）；__clear__ 与空串都=解绑
#[sqlx::test(migrations = "./migrations")]
async fn update_conversation_user_tristate(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-tri").await;
    insert_conversation(ctx.clone(), "conv-tri", "ch-tri", "p2p", Some("u-1")).await;
    insert_user(ctx.clone(), "u-1", "org-1").await;

    // None = 不改
    update_message_channel_conversation(
        ctx.clone(),
        UpdateMessageChannelConversationRequest {
            id: "ch-tri".to_string(),
            conversation_id: "conv-tri".to_string(),
            display_name: Some("新备注".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("no-op user_id update should succeed");
    assert_eq!(
        persisted_user_id(ctx.clone(), "conv-tri").await.as_deref(),
        Some("u-1")
    );

    // __clear__ = 解绑
    update_message_channel_conversation(
        ctx.clone(),
        bind_request("ch-tri", "conv-tri", Some(CLEAR_FIELD_SENTINEL)),
    )
    .await
    .expect("clear sentinel should unbind");
    assert_eq!(persisted_user_id(ctx.clone(), "conv-tri").await, None);

    // 空串 = 解绑（先重新绑定）
    update_message_channel_conversation(
        ctx.clone(),
        bind_request("ch-tri", "conv-tri", Some("u-1")),
    )
    .await
    .expect("rebind should succeed");
    update_message_channel_conversation(ctx.clone(), bind_request("ch-tri", "conv-tri", Some("")))
        .await
        .expect("empty string should unbind");
    assert_eq!(persisted_user_id(ctx.clone(), "conv-tri").await, None);
}

/// group 会话不可绑定用户（文案对称）
#[sqlx::test(migrations = "./migrations")]
async fn update_conversation_rejects_user_on_group(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-grp").await;
    insert_conversation(ctx.clone(), "conv-grp", "ch-grp", "group", None).await;

    let e = update_message_channel_conversation(
        ctx.clone(),
        bind_request("ch-grp", "conv-grp", Some("u-1")),
    )
    .await
    .expect_err("group conversation must reject user binding");
    assert_eq!(e.code, ErrorCode::InvalidRequest);
    assert!(
        e.msg.contains("只有私聊会话可以绑定用户") && e.msg.contains("group"),
        "msg={}",
        e.msg
    );
    assert_eq!(persisted_user_id(ctx.clone(), "conv-grp").await, None);
}

/// project_id 与 user_id 同给 → 互斥拒绝
#[sqlx::test(migrations = "./migrations")]
async fn update_conversation_rejects_project_and_user_together(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-both").await;
    insert_conversation(ctx.clone(), "conv-both", "ch-both", "p2p", None).await;
    insert_user(ctx.clone(), "u-1", "org-1").await;

    let e = update_message_channel_conversation(
        ctx.clone(),
        UpdateMessageChannelConversationRequest {
            id: "ch-both".to_string(),
            conversation_id: "conv-both".to_string(),
            project_id: Some("proj-x".to_string()),
            user_id: Some("u-1".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect_err("project + user together must be rejected");
    assert_eq!(e.code, ErrorCode::InvalidRequest);
    assert!(e.msg.contains("二选一"), "msg={}", e.msg);
    assert_eq!(persisted_user_id(ctx.clone(), "conv-both").await, None);
}

/// 绑定的用户不存在 → NotFound
#[sqlx::test(migrations = "./migrations")]
async fn update_conversation_rejects_unknown_user(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-ghost").await;
    insert_conversation(ctx.clone(), "conv-ghost", "ch-ghost", "p2p", None).await;

    let e = update_message_channel_conversation(
        ctx.clone(),
        bind_request("ch-ghost", "conv-ghost", Some("ghost")),
    )
    .await
    .expect_err("unknown user must be rejected");
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(e.msg.contains("User ghost not found"), "msg={}", e.msg);
}

/// 绑定的用户属于其它组织 → InvalidRequest
#[sqlx::test(migrations = "./migrations")]
async fn update_conversation_rejects_user_from_other_org(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-org").await;
    insert_conversation(ctx.clone(), "conv-org", "ch-org", "p2p", None).await;
    insert_user(ctx.clone(), "u-other", "org-2").await;

    let e = update_message_channel_conversation(
        ctx.clone(),
        bind_request("ch-org", "conv-org", Some("u-other")),
    )
    .await
    .expect_err("cross-org user must be rejected");
    assert_eq!(e.code, ErrorCode::InvalidRequest);
    assert!(e.msg.contains("不属于当前组织"), "msg={}", e.msg);
}

/// 列表 DTO 暴露 user_id
#[sqlx::test(migrations = "./migrations")]
async fn list_conversations_exposes_user_id(pool: SqlitePool) {
    init_test_singletons();
    let ctx = test_ctx(pool);
    insert_webhook_channel(ctx.clone(), "ch-list").await;
    insert_conversation(ctx.clone(), "conv-list", "ch-list", "p2p", Some("u-1")).await;

    let page = list_message_channel_conversations(
        ctx.clone(),
        ListMessageChannelConversationsRequest {
            id: "ch-list".to_string(),
            limit: None,
            offset: None,
        },
    )
    .await
    .expect("list should succeed");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].user_id.as_deref(), Some("u-1"));
}
