//! LarkDalImpl 单元测试
//!
//! 覆盖凭证引用模型核心路径：
//! - `find_channel_by_lark_identity`：app_id + open_id 二维定位（跨应用隔离）
//! - `resolve_credentials_for_user`：渠道引用 ID → 凭证行 → 解密凭证 + 身份模式
//! - 监听生命周期无网络路径：无渠道引用时 ensure/release 均安全返回

use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
use crate::models::user::UserPo;
use crate::models::user_credential::UserCredentialPo;
use crate::pkg::RequestContext;
use crate::service::dal::lark::test_support::new_for_test_with_credential_dao;
use crate::service::dal::lark::{LarkCredentialDal, LarkListenerDal};
use common::enums::{ChannelStatus, ChannelType};
use common::models::{CredentialDetail, CredentialKind, CredentialVisibility};
use sqlx::SqlitePool;

/// 创建测试用户（凭证已独立建表，用户行不再携带凭证信息）
async fn seed_user(ctx: &RequestContext, user_id: &str) {
    let user = UserPo::new(
        user_id.to_string(),
        "org-1".to_string(),
        format!("{}-name", user_id),
        format!("{}-display", user_id),
        String::new(),
        String::new(),
        common::enums::UserRole::Member,
        "admin".to_string(),
    );
    crate::service::dao::user::dao()
        .insert(ctx.clone(), &user)
        .await
        .unwrap();
}

/// 创建携带 LarkApp 凭证的测试用户（明文直通兼容：解密路径对未加密值原样返回）
async fn seed_lark_user(ctx: &RequestContext, user_id: &str, app_id: &str, app_secret: &str) {
    seed_user(ctx, user_id).await;
    let po = UserCredentialPo::new(
        format!("cred-{}", user_id),
        "org-1".to_string(),
        user_id.to_string(),
        CredentialKind::LarkApp,
        format!("凭证-{}", user_id),
        CredentialDetail::LarkApp {
            app_id: app_id.to_string(),
            app_secret: app_secret.to_string(),
            encrypt_key: None,
            verification_token: None,
        },
        CredentialVisibility::Private,
        "admin".to_string(),
    );
    crate::service::dao::user_credential::dao()
        .insert(ctx.clone(), &po)
        .await
        .unwrap();
}

/// 创建飞书测试渠道（凭证仅存引用 ID，app_id/secret 在凭证表）
fn lark_channel(
    channel_id: &str,
    user_id: &str,
    credential_id: Option<&str>,
    open_id: Option<&str>,
) -> MessageChannel {
    lark_channel_with_agent(channel_id, user_id, None, credential_id, open_id)
}

/// 创建绑定指定 Agent 的飞书测试渠道（多 Agent 同群消息场景）
fn lark_channel_with_agent(
    channel_id: &str,
    user_id: &str,
    agent_id: Option<&str>,
    credential_id: Option<&str>,
    open_id: Option<&str>,
) -> MessageChannel {
    let po = MessageChannelPo::new(
        channel_id.to_string(),
        "org-1".to_string(),
        user_id.to_string(),
        agent_id.map(|s| s.to_string()),
        ChannelType::Lark,
        format!("lark-{}", channel_id),
        None,
        None,
        None,
        ChannelConfig {
            lark_credential_id: credential_id.map(|s| s.to_string()),
            lark_open_id: open_id.map(|s| s.to_string()),
            ..Default::default()
        },
        "admin".to_string(),
    );
    MessageChannel::from_po(po)
}

async fn init_env(pool: SqlitePool) -> RequestContext {
    // 统一业务层初始化（幂等）：message_channel DAL 及其依赖
    // （渠道 DAO + user/user_credential/project/message）一并就位
    crate::pkg::request_context_test_support::init_service_for_test();
    // 监听生命周期内部使用系统上下文（依赖全局 storage）
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::new_test_ctx("admin", pool)
}

/// 注入凭证 DAO 的测试 DAL（凭证引用解析可用）
fn test_dal() -> std::sync::Arc<crate::service::dal::lark::LarkDalImpl> {
    new_for_test_with_credential_dao(
        crate::service::dal::message_channel::dal(),
        crate::service::dao::lark::dao(),
        crate::service::dao::user_credential::dao(),
        crate::service::dao::message::dao(),
    )
}

/// 二维定位：同一 open_id 挂在不同应用下互不串扰
#[sqlx::test]
async fn find_channel_by_lark_identity_routes_by_app_and_open_id(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-1", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-2", "cli_app_b", "secret-b").await;

    let channel_a = lark_channel(
        "lark-route-a",
        "user-1",
        Some("cred-user-1"),
        Some("ou_same"),
    );
    let channel_b = lark_channel(
        "lark-route-b",
        "user-2",
        Some("cred-user-2"),
        Some("ou_same"),
    );
    base_dal
        .create_channel(ctx.clone(), &channel_a)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &channel_b)
        .await
        .unwrap();

    // app_a + ou_same → channel_a
    let found = dal
        .find_channel_by_lark_identity(ctx.clone(), "cli_app_a", "ou_same")
        .await
        .unwrap();
    assert_eq!(
        found.as_ref().map(|c| c.po.id.as_str()),
        Some("lark-route-a")
    );

    // app_b + ou_same → channel_b（跨应用隔离）
    let found = dal
        .find_channel_by_lark_identity(ctx.clone(), "cli_app_b", "ou_same")
        .await
        .unwrap();
    assert_eq!(
        found.as_ref().map(|c| c.po.id.as_str()),
        Some("lark-route-b")
    );

    // 错误组合 → None
    let found = dal
        .find_channel_by_lark_identity(ctx.clone(), "cli_app_a", "ou_other")
        .await
        .unwrap();
    assert!(found.is_none());
}

/// 禁用渠道不参与二维定位（only_enabled 语义）
#[sqlx::test]
async fn find_channel_by_lark_identity_skips_disabled_channel(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-3", "cli_app_c", "secret-c").await;
    let channel = lark_channel(
        "lark-route-disabled",
        "user-3",
        Some("cred-user-3"),
        Some("ou_x"),
    );
    base_dal
        .create_channel(ctx.clone(), &channel)
        .await
        .unwrap();
    base_dal
        .set_channel_status(ctx.clone(), "lark-route-disabled", ChannelStatus::Disabled)
        .await
        .unwrap();

    let found = dal
        .find_channel_by_lark_identity(ctx.clone(), "cli_app_c", "ou_x")
        .await
        .unwrap();
    assert!(found.is_none());
}

/// 按用户解析凭证：渠道引用 → 凭证行解密凭证 + 身份模式；无渠道用户返回 None
#[sqlx::test]
async fn resolve_credentials_for_user_returns_enabled_channel_credentials(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-cred", "cli_app_cred", "plain-secret").await;
    let channel = lark_channel("lark-cred-1", "user-cred", Some("cred-user-cred"), None);
    base_dal
        .create_channel(ctx.clone(), &channel)
        .await
        .unwrap();

    // 渠道归属用户可解析凭证（secret 解密还原，身份模式缺省 auto）
    let user_ctx = RequestContext::builder()
        .user_id("user-cred")
        .storage(ctx.storage().clone())
        .build();
    let credentials = dal.resolve_credentials_for_user(&user_ctx).await.unwrap();
    let (cred, mode) = credentials.expect("bound user should resolve credentials");
    assert_eq!(cred.app_id, "cli_app_cred");
    assert_eq!(cred.app_secret, "plain-secret");
    assert_eq!(mode, "auto");

    // 未绑定用户返回 None（lark_cli 工具据此给出引导错误）
    let other_ctx = RequestContext::builder()
        .user_id("user-none")
        .storage(ctx.storage().clone())
        .build();
    let credentials = dal.resolve_credentials_for_user(&other_ctx).await.unwrap();
    assert!(credentials.is_none());
}

/// 引用悬空（凭证 ID 在凭证表中不存在）时解析返回 None 而非报错
#[sqlx::test]
async fn resolve_credentials_for_user_returns_none_for_dangling_ref(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    // 用户存在但渠道引用了不存在的凭证 ID
    seed_lark_user(&ctx, "user-dangle", "cli_app_d", "secret-d").await;
    let channel = lark_channel("lark-dangle", "user-dangle", Some("cred-missing"), None);
    base_dal
        .create_channel(ctx.clone(), &channel)
        .await
        .unwrap();

    let user_ctx = RequestContext::builder()
        .user_id("user-dangle")
        .storage(ctx.storage().clone())
        .build();
    let credentials = dal.resolve_credentials_for_user(&user_ctx).await.unwrap();
    assert!(credentials.is_none());
}

/// 监听生命周期无网络路径：无渠道引用时 ensure/release 均安全返回
#[sqlx::test]
async fn listener_lifecycle_is_safe_without_channel_reference(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let dal = test_dal();
    let _ = ctx;

    // 该 app 无任何渠道引用 → ensure 不建连、release 幂等
    dal.ensure_listener_for("cli_app_ghost").await.unwrap();
    assert!(
        !crate::service::dao::lark::dao()
            .is_listening("cli_app_ghost")
            .await
    );
    dal.release_listener_if_unused("cli_app_ghost")
        .await
        .unwrap();
}

/// 构造一条纯文本入站事件（私聊形态，避免群名查询走网络；去重与 chat_type 无关）
fn text_event_json(
    app_id: &str,
    open_id: &str,
    message_id: &str,
    parent_id: Option<&str>,
) -> String {
    let parent_field = parent_id
        .map(|id| format!(r#""parent_id": "{id}","#))
        .unwrap_or_default();
    format!(
        r#"{{
            "schema": "2.0",
            "header": {{
                "event_id": "evt_multi",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000000000",
                "app_id": "{app_id}",
                "tenant_key": "tenant_multi"
            }},
            "event": {{
                "sender": {{
                    "sender_id": {{"open_id": "{open_id}"}},
                    "sender_type": "open_id"
                }},
                "message": {{
                    "message_id": "{message_id}",
                    {parent_field}
                    "create_time": "1700000000000",
                    "chat_id": "oc_multi",
                    "chat_type": "p2p",
                    "message_type": "text",
                    "content": "{{\"text\":\"@_user_1 帮忙看下\"}}"
                }}
            }}
        }}"#
    )
}

/// 多接收者幂等：同一条外部消息（同 message_id）对不同应用/不同绑定 Agent 互不去重；
/// 已投递过的接收者仍按 (external_key, agent_id) 跳过。
#[sqlx::test]
async fn adapt_lark_dedup_is_scoped_by_bound_agent(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-b", "cli_app_b", "secret-b").await;
    let channel_a = lark_channel_with_agent(
        "lark-multi-a",
        "user-a",
        Some("agent-a"),
        Some("cred-user-a"),
        Some("ou_a"),
    );
    let channel_b = lark_channel_with_agent(
        "lark-multi-b",
        "user-b",
        Some("agent-b"),
        Some("cred-user-b"),
        Some("ou_b"),
    );
    base_dal
        .create_channel(ctx.clone(), &channel_a)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &channel_b)
        .await
        .unwrap();

    // 已存在 agent-a 的副本（external_key 相同、to_id=agent-a）
    let existing = crate::models::message::MessagePo::new(
        "msg-copy-agent-a".to_string(),
        None,
        None,
        "user-a".to_string(),
        "agent-a".to_string(),
        common::enums::MessageRole::User,
        common::enums::MessageRole::Agent,
        common::enums::MessageType::Text,
        "@_user_1 帮忙看下".to_string(),
        None,
        crate::models::file::FileMeta::new("".to_string(), "".to_string(), 0),
        None,
        None,
        None,
        "test-user".to_string(),
    );
    crate::service::dao::message::dao()
        .insert(ctx.clone(), &existing)
        .await
        .unwrap();
    crate::service::dao::message::dao()
        .set_external_key(ctx.clone(), &existing.id, "lark:om_multi_1")
        .await
        .unwrap();

    // 同一 message_id 再次到达 app_a（绑定 agent-a）：命中该接收者的副本 → 跳过
    let event_a: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json("cli_app_a", "ou_a", "om_multi_1", None)).unwrap();
    let adapted_a = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event_a)
        .await
        .unwrap();
    assert!(adapted_a.is_none(), "已投递过的接收者应被去重跳过");

    // 同一 message_id 到达 app_b（绑定 agent-b）：接收者不同 → 放行并保留同一 external_key
    let event_b: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json("cli_app_b", "ou_b", "om_multi_1", None)).unwrap();
    let adapted_b = dal
        .adapt_lark(ctx.clone(), "cli_app_b", &event_b)
        .await
        .unwrap()
        .expect("不同接收者不应被去重");
    assert_eq!(adapted_b.to_agent_id.as_deref(), Some("agent-b"));
    assert_eq!(
        adapted_b.external.external_key.as_deref(),
        Some("lark:om_multi_1")
    );
}

/// 话题链跨 Agent 共享（已确认口径）：用户回复 A 的消息但 @ 了 B 时，B 按
/// (external_key, agent-b) 无副本 → 回退全局外部键命中 A 的副本，R 挂到 M1 下
/// 并沿链继承 task_id（同一话题属同一任务）。
#[sqlx::test]
async fn adapt_lark_reply_links_shared_thread_chain_across_agents(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-b", "cli_app_b", "secret-b").await;
    let channel_a = lark_channel_with_agent(
        "lark-share-a",
        "user-a",
        Some("agent-a"),
        Some("cred-user-a"),
        Some("ou_a"),
    );
    let channel_b = lark_channel_with_agent(
        "lark-share-b",
        "user-b",
        Some("agent-b"),
        Some("cred-user-b"),
        Some("ou_b"),
    );
    base_dal
        .create_channel(ctx.clone(), &channel_a)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &channel_b)
        .await
        .unwrap();

    // M1 只投递给 A（to_id=agent-a），挂在 task-a 下
    let parent = crate::models::message::MessagePo::new(
        "msg-parent-agent-a".to_string(),
        None,
        Some("task-a".to_string()),
        "user-a".to_string(),
        "agent-a".to_string(),
        common::enums::MessageRole::User,
        common::enums::MessageRole::Agent,
        common::enums::MessageType::Text,
        "@_user_1 M1 正文".to_string(),
        None,
        crate::models::file::FileMeta::new("".to_string(), "".to_string(), 0),
        None,
        None,
        None,
        "test-user".to_string(),
    );
    crate::service::dao::message::dao()
        .insert(ctx.clone(), &parent)
        .await
        .unwrap();
    crate::service::dao::message::dao()
        .set_external_key(ctx.clone(), &parent.id, "lark:om_parent")
        .await
        .unwrap();

    // B 收到 R：回复 M1 并 @B（parent_id 指向 M1 的外部 message_id）
    let event_b: crate::models::events::lark::LarkMessageEvent = serde_json::from_str(
        &text_event_json("cli_app_b", "ou_b", "om_reply_b", Some("om_parent")),
    )
    .unwrap();
    let adapted_b = dal
        .adapt_lark(ctx.clone(), "cli_app_b", &event_b)
        .await
        .unwrap()
        .expect("回复消息应放行");
    assert_eq!(adapted_b.to_agent_id.as_deref(), Some("agent-b"));
    assert_eq!(adapted_b.reply_to_id.as_deref(), Some(parent.id.as_str()));
    assert_eq!(adapted_b.task_id.as_deref(), Some("task-a"));
}
