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
    text_event_json_in_chat(app_id, open_id, message_id, parent_id, "oc_multi", "p2p")
}

/// 可指定会话 ID / 类型的入站事件构造（群聊绑定后用 group 覆盖默认 p2p）
fn text_event_json_in_chat(
    app_id: &str,
    open_id: &str,
    message_id: &str,
    parent_id: Option<&str>,
    chat_id: &str,
    chat_type: &str,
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
                    "chat_id": "{chat_id}",
                    "chat_type": "{chat_type}",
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

/// 兜底渠道定位：只取通用渠道（未配 lark_open_id），按 app_id 隔离，跳过关闭监听的渠道；
/// 只有专属渠道的 app 不返回兜底，避免绕过专属渠道门禁
#[sqlx::test]
async fn find_channel_by_app_id_returns_only_general_channel(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-owner", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-alice", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-other", "cli_app_b", "secret-b").await;
    seed_lark_user(&ctx, "user-solo", "cli_app_c", "secret-c").await;

    let mut personal = lark_channel_with_agent(
        "lark-personal",
        "user-alice",
        Some("agent-alice"),
        Some("cred-user-alice"),
        Some("ou_alice"),
    );
    personal.po.config_json.0.lark_listen_inbound = Some(true);
    let mut general = lark_channel_with_agent(
        "lark-general",
        "user-owner",
        Some("agent-general"),
        Some("cred-user-owner"),
        None,
    );
    general.po.config_json.0.lark_listen_inbound = Some(true);
    let mut disabled_listen = lark_channel_with_agent(
        "lark-no-listen",
        "user-owner",
        Some("agent-no-listen"),
        Some("cred-user-owner"),
        None,
    );
    disabled_listen.po.config_json.0.lark_listen_inbound = Some(false);
    let other_app = lark_channel_with_agent(
        "lark-other-app",
        "user-other",
        Some("agent-other"),
        Some("cred-user-other"),
        None,
    );
    let personal_only = lark_channel_with_agent(
        "lark-personal-only",
        "user-solo",
        Some("agent-solo"),
        Some("cred-user-solo"),
        Some("ou_solo"),
    );
    for channel in [personal, general, disabled_listen, other_app, personal_only] {
        base_dal
            .create_channel(ctx.clone(), &channel)
            .await
            .unwrap();
    }

    let found = dal
        .find_channel_by_app_id(ctx.clone(), "cli_app_a")
        .await
        .unwrap()
        .expect("同 app 应有兜底渠道");
    assert_eq!(found.id(), "lark-general");

    let found = dal
        .find_channel_by_app_id(ctx.clone(), "cli_app_b")
        .await
        .unwrap()
        .expect("其他 app 应有兜底渠道");
    assert_eq!(found.id(), "lark-other-app");

    assert!(
        dal.find_channel_by_app_id(ctx.clone(), "cli_app_c")
            .await
            .unwrap()
            .is_none(),
        "只有专属渠道的 app 不应提供兜底"
    );
    assert!(
        dal.find_channel_by_app_id(ctx.clone(), "cli_app_missing")
            .await
            .unwrap()
            .is_none()
    );
}

/// 身份归属与专属门禁：专属渠道只服务绑定的 open_id；通用渠道按 sender open_id
/// 匹配身份，未匹配则回退渠道归属者；会话路由仍按会话绑定优先。
#[sqlx::test]
async fn adapt_lark_identity_matches_sender_then_falls_back_to_channel_owner(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-owner", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-alice", "cli_app_a", "secret-a").await;

    let general = lark_channel_with_agent(
        "lark-general",
        "user-owner",
        Some("agent-general"),
        Some("cred-user-owner"),
        None,
    );
    let personal = lark_channel_with_agent(
        "lark-personal",
        "user-alice",
        Some("agent-alice"),
        Some("cred-user-alice"),
        Some("ou_alice"),
    );
    base_dal
        .create_channel(ctx.clone(), &general)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &personal)
        .await
        .unwrap();

    // 1) 专属用户 alice 发言：命中 (app_id, ou_alice) → from_id=user-alice，路由 agent-alice
    let event_alice: crate::models::events::lark::LarkMessageEvent = serde_json::from_str(
        &text_event_json_in_chat("cli_app_a", "ou_alice", "om_1", None, "oc_room", "p2p"),
    )
    .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event_alice)
        .await
        .unwrap()
        .expect("专属用户消息应放行");
    assert_eq!(adapted.from_id, "user-alice");
    assert_eq!(adapted.to_agent_id.as_deref(), Some("agent-alice"));

    // 2) 非绑定者在已绑定到专属渠道的会话发言：被 open_id 门禁拒绝，不能借用 alice 身份
    let event_unknown: crate::models::events::lark::LarkMessageEvent = serde_json::from_str(
        &text_event_json_in_chat("cli_app_a", "ou_unknown", "om_2", None, "oc_room", "p2p"),
    )
    .unwrap();
    assert!(
        dal.adapt_lark(ctx.clone(), "cli_app_a", &event_unknown)
            .await
            .unwrap()
            .is_none()
    );

    // 3) 未绑定用户在全新会话发言：走同 app 的通用渠道，身份为渠道归属者
    let event_new: crate::models::events::lark::LarkMessageEvent = serde_json::from_str(
        &text_event_json_in_chat("cli_app_a", "ou_unknown", "om_3", None, "oc_new", "p2p"),
    )
    .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event_new)
        .await
        .unwrap()
        .expect("通用渠道应放行未绑定发送者");
    assert_eq!(adapted.from_id, "user-owner");
    assert_eq!(adapted.to_agent_id.as_deref(), Some("agent-general"));

    // 4) 已绑定通用渠道后，未绑定发送者沿用该渠道，身份仍回退渠道归属者
    let event_general: crate::models::events::lark::LarkMessageEvent = serde_json::from_str(
        &text_event_json_in_chat("cli_app_a", "ou_unknown", "om_4", None, "oc_new", "p2p"),
    )
    .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event_general)
        .await
        .unwrap()
        .expect("通用渠道内未绑定发送者应放行");
    assert_eq!(adapted.from_id, "user-owner");
    assert_eq!(adapted.to_agent_id.as_deref(), Some("agent-general"));

    // 5) 有专属渠道的用户在通用渠道发言：身份按 sender open_id 精确匹配
    let event_alice_general: crate::models::events::lark::LarkMessageEvent = serde_json::from_str(
        &text_event_json_in_chat("cli_app_a", "ou_alice", "om_5", None, "oc_new", "p2p"),
    )
    .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event_alice_general)
        .await
        .unwrap()
        .expect("专属用户消息应放行");
    assert_eq!(adapted.from_id, "user-alice");
    assert_eq!(adapted.to_agent_id.as_deref(), Some("agent-general"));
}

// ==================== 机器人进群建档（bind_bot_added_conversation） ====================

/// 桩 LarkDao：只有 get_chat_name 返回预设值，其余 11 个方法 unimplemented!()
///
/// 必须用桩：真实 LarkDaoHttpImpl::get_chat_name 会真发 HTTPS 到 open.feishu.cn，
/// 测试不许依赖外网 / 超时。
struct StubLarkDao {
    chat_name: Option<String>,
}

#[async_trait::async_trait]
impl crate::service::dao::lark::LarkDao for StubLarkDao {
    async fn push(
        &self,
        _ctx: RequestContext,
        _message: &crate::models::message::Message,
        _channel: &MessageChannel,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
        _reply: Option<&crate::service::dao::lark::LarkReply>,
        _attachments: &[crate::models::outbound_media::OutboundAttachment],
    ) -> common::error::Result<Option<String>> {
        unimplemented!()
    }

    async fn add_reaction(
        &self,
        _ctx: RequestContext,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
        _message_id: &str,
        _emoji_type: &str,
    ) -> common::error::Result<()> {
        unimplemented!()
    }

    async fn get_bot_open_id(
        &self,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
    ) -> common::error::Result<Option<String>> {
        unimplemented!()
    }

    async fn get_chat_name(
        &self,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
        _chat_id: &str,
    ) -> common::error::Result<Option<String>> {
        Ok(self.chat_name.clone())
    }

    async fn download_image_resource(
        &self,
        _ctx: RequestContext,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
        _message_id: &str,
        _file_key: &str,
    ) -> common::error::Result<crate::service::dao::lark::LarkImageResource> {
        unimplemented!()
    }

    async fn download_audio_resource(
        &self,
        _ctx: RequestContext,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
        _message_id: &str,
        _file_key: &str,
    ) -> common::error::Result<crate::service::dao::lark::LarkImageResource> {
        unimplemented!()
    }

    async fn test_connection(
        &self,
        _ctx: RequestContext,
        _credentials: &crate::service::dao::lark::LarkAppCredentials,
    ) -> common::error::Result<()> {
        unimplemented!()
    }

    async fn start_event_listener(
        &self,
        _credentials: crate::service::dao::lark::LarkAppCredentials,
    ) -> common::error::Result<()> {
        unimplemented!()
    }

    async fn stop_event_listener(&self, _app_id: &str) -> common::error::Result<()> {
        unimplemented!()
    }

    async fn stop_all_event_listeners(&self) -> common::error::Result<()> {
        unimplemented!()
    }

    async fn is_listening(&self, _app_id: &str) -> bool {
        unimplemented!()
    }

    async fn listener_stats(&self) -> common::api::LarkWsMetrics {
        unimplemented!()
    }
}

/// 用桩 LarkDao 构造 dal（其余依赖走真实测试库上的单例，数据随 sqlx::test 隔离）
fn stub_dal(chat_name: Option<&str>) -> std::sync::Arc<crate::service::dal::lark::LarkDalImpl> {
    crate::service::dal::lark::new_with_credential_dao(
        crate::service::dal::message_channel::dal(),
        std::sync::Arc::new(StubLarkDao {
            chat_name: chat_name.map(str::to_string),
        }),
        crate::service::dao::user_credential::dao(),
        crate::service::dao::message::dao(),
    )
}

/// T1 入群事件 → 群会话记录出现：选通用渠道（专属渠道不参与），群名走桩、project_id 留空
#[sqlx::test]
async fn bind_bot_added_conversation_creates_group_conversation(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("入群测试群"));

    seed_lark_user(&ctx, "user-bot", "cli_app_bot", "secret-bot").await;
    let mut general = lark_channel("lark-general-bot", "user-bot", Some("cred-user-bot"), None);
    general.po.config_json.0.lark_listen_inbound = Some(true);
    let mut personal = lark_channel(
        "lark-personal-bot",
        "user-bot",
        Some("cred-user-bot"),
        Some("ou_someone"),
    );
    personal.po.config_json.0.lark_listen_inbound = Some(true);
    base_dal
        .create_channel(ctx.clone(), &general)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &personal)
        .await
        .unwrap();

    let created = dal
        .bind_bot_added_conversation(ctx.clone(), "cli_app_bot", "tenant_x", "oc_group_1")
        .await
        .unwrap();
    assert!(created, "入群事件应新建群会话记录");

    let binding = crate::service::dao::message_channel_conversation::new()
        .find_binding(
            ctx.clone(),
            ChannelType::Lark,
            "cli_app_bot",
            "tenant_x",
            "oc_group_1",
        )
        .await
        .unwrap()
        .expect("入群事件应落一条群会话记录");
    assert_eq!(binding.channel_id, "lark-general-bot");
    assert_eq!(binding.chat_type, "group");
    assert_eq!(binding.display_name.as_deref(), Some("入群测试群"));
    assert!(binding.project_id.is_none());
}

/// T2 找不到渠道 / 开关关 → 不留记录：只有专属渠道、lark_listen_inbound=false、未知 app
#[sqlx::test]
async fn bind_bot_added_conversation_skips_without_available_channel(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("入群测试群"));

    seed_lark_user(&ctx, "user-personal", "cli_app_personal", "secret-p").await;
    seed_lark_user(&ctx, "user-off", "cli_app_off", "secret-o").await;

    let personal = lark_channel(
        "lark-personal-only",
        "user-personal",
        Some("cred-user-personal"),
        Some("ou_only"),
    );
    base_dal
        .create_channel(ctx.clone(), &personal)
        .await
        .unwrap();
    let mut off = lark_channel("lark-listen-off", "user-off", Some("cred-user-off"), None);
    off.po.config_json.0.lark_listen_inbound = Some(false);
    base_dal.create_channel(ctx.clone(), &off).await.unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    for (app_id, chat_id) in [
        ("cli_app_personal", "oc_group_personal"),
        ("cli_app_off", "oc_group_off"),
        ("cli_app_unknown", "oc_group_unknown"),
    ] {
        let created = dal
            .bind_bot_added_conversation(ctx.clone(), app_id, "tenant_x", chat_id)
            .await
            .unwrap();
        assert!(!created, "app {app_id} 不应建档");
        let binding = conv_dao
            .find_binding(ctx.clone(), ChannelType::Lark, app_id, "tenant_x", chat_id)
            .await
            .unwrap();
        assert!(binding.is_none(), "app {app_id} 不应留下会话记录");
    }

    // 空 chat_id → Ok(false)，不落库
    let created = dal
        .bind_bot_added_conversation(ctx.clone(), "cli_app_personal", "tenant_x", "   ")
        .await
        .unwrap();
    assert!(!created);
}

/// T3 重投幂等 + 不覆盖既有绑定：第二次 Ok(false)、count == 1、id 不变；既有活绑定保持原渠道
#[sqlx::test]
async fn bind_bot_added_conversation_is_idempotent_and_never_overwrites(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("入群测试群"));

    seed_lark_user(&ctx, "user-bot", "cli_app_bot", "secret-bot").await;
    let mut general = lark_channel("lark-general-bot", "user-bot", Some("cred-user-bot"), None);
    general.po.config_json.0.lark_listen_inbound = Some(true);
    let other = lark_channel(
        "lark-other-bound",
        "user-bot",
        Some("cred-user-bot"),
        Some("ou_owner"),
    );
    base_dal
        .create_channel(ctx.clone(), &general)
        .await
        .unwrap();
    base_dal.create_channel(ctx.clone(), &other).await.unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();

    // 首次：建档
    assert!(
        dal.bind_bot_added_conversation(ctx.clone(), "cli_app_bot", "tenant_x", "oc_group_idem")
            .await
            .unwrap()
    );
    let first = conv_dao
        .find_binding(
            ctx.clone(),
            ChannelType::Lark,
            "cli_app_bot",
            "tenant_x",
            "oc_group_idem",
        )
        .await
        .unwrap()
        .expect("首绑应有记录");
    assert_eq!(first.channel_id, "lark-general-bot");

    // 同参数重投 → Ok(false)，id 不变，该渠道只有 1 条绑定
    assert!(
        !dal.bind_bot_added_conversation(ctx.clone(), "cli_app_bot", "tenant_x", "oc_group_idem")
            .await
            .unwrap()
    );
    let second = conv_dao
        .find_binding(
            ctx.clone(),
            ChannelType::Lark,
            "cli_app_bot",
            "tenant_x",
            "oc_group_idem",
        )
        .await
        .unwrap()
        .expect("重投后记录仍在");
    assert_eq!(second.id, first.id);
    assert_eq!(
        conv_dao
            .count_by_channel(ctx.clone(), "lark-general-bot")
            .await
            .unwrap(),
        1
    );

    // 既有活绑定指向另一渠道：入群事件不覆盖
    let now = chrono::Utc::now().timestamp_millis();
    let existing = crate::models::message_channel_conversation::MessageChannelConversationPo {
        id: common::new_id!(MessageChannelConversation),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_app_bot".to_string(),
        external_tenant_key: "tenant_x".to_string(),
        external_chat_id: "oc_group_bound".to_string(),
        channel_id: "lark-other-bound".to_string(),
        project_id: None,
        chat_type: "group".to_string(),
        display_name: Some("已绑群".to_string()),
        user_id: None,
        created_at: now,
        updated_at: now,
    };
    conv_dao.upsert(ctx.clone(), &existing).await.unwrap();
    assert!(
        !dal.bind_bot_added_conversation(ctx.clone(), "cli_app_bot", "tenant_x", "oc_group_bound")
            .await
            .unwrap()
    );
    let kept = conv_dao
        .find_binding(
            ctx.clone(),
            ChannelType::Lark,
            "cli_app_bot",
            "tenant_x",
            "oc_group_bound",
        )
        .await
        .unwrap()
        .expect("既有绑定仍在");
    assert_eq!(kept.channel_id, "lark-other-bound");
}

// ==================== 跨渠道「群 ↔ 项目」读时派生（入站 L3） ====================

/// 会话绑定 PO 构造（跨渠道派生测试用：同 chat 多条绑定各配不同 app 过唯一索引）
fn cross_channel_binding(
    id: &str,
    app_id: &str,
    tenant_key: &str,
    chat_id: &str,
    channel_id: &str,
    project_id: Option<&str>,
    updated_at: i64,
) -> crate::models::message_channel_conversation::MessageChannelConversationPo {
    crate::models::message_channel_conversation::MessageChannelConversationPo {
        id: id.to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: app_id.to_string(),
        external_tenant_key: tenant_key.to_string(),
        external_chat_id: chat_id.to_string(),
        channel_id: channel_id.to_string(),
        project_id: project_id.map(str::to_string),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at,
    }
}

/// 组一个 group 文本入站事件（tenant_key 固定 tenant_multi，与 text_event_json_in_chat 一致）
fn group_text_event(
    app_id: &str,
    chat_id: &str,
    message_id: &str,
) -> crate::models::events::lark::LarkMessageEvent {
    serde_json::from_str(&text_event_json_in_chat(
        app_id,
        "ou_sender",
        message_id,
        None,
        chat_id,
        "group",
    ))
    .unwrap()
}

/// T1 入站 L3：本渠道无 project，同群同租户其它渠道绑定唯一 project P → 采信 P
#[sqlx::test]
async fn adapt_lark_cross_channel_unique_project_adopted(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("跨渠道测试群"));

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    base_dal
        .create_channel(
            ctx.clone(),
            &lark_channel("lark-a", "user-a", Some("cred-user-a"), None),
        )
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &lark_channel("lark-b", "user-a", None, None))
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    // 本渠道绑定（无 project）：本群消息经它入站 → 走 L3
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-local",
                "cli_app_a",
                "tenant_multi",
                "oc_cross_1",
                "lark-a",
                None,
                10,
            ),
        )
        .await
        .unwrap();
    // 同群同租户、其它渠道的绑定：带 project P
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-other",
                "cli_app_b",
                "tenant_multi",
                "oc_cross_1",
                "lark-b",
                Some("proj-P"),
                20,
            ),
        )
        .await
        .unwrap();

    let event = group_text_event("cli_app_a", "oc_cross_1", "om_cross_1");
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event)
        .await
        .unwrap()
        .expect("跨渠道唯一 project 场景应放行");
    assert_eq!(
        adapted.project_id.as_deref(),
        Some("proj-P"),
        "同群同租户其它渠道的唯一 project 应被采信"
    );
}

/// T2 入站 L3：同群两个不同 project → 歧义不填
#[sqlx::test]
async fn adapt_lark_cross_channel_ambiguous_project_not_filled(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("跨渠道歧义群"));

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    for (channel_id, cred) in [
        ("lark-a", Some("cred-user-a")),
        ("lark-b", None),
        ("lark-c", None),
    ] {
        base_dal
            .create_channel(ctx.clone(), &lark_channel(channel_id, "user-a", cred, None))
            .await
            .unwrap();
    }

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-local",
                "cli_app_a",
                "tenant_multi",
                "oc_cross_2",
                "lark-a",
                None,
                10,
            ),
        )
        .await
        .unwrap();
    for (id, app, channel_id, project) in [
        ("conv-p1", "cli_app_b", "lark-b", "proj-P1"),
        ("conv-p2", "cli_app_c", "lark-c", "proj-P2"),
    ] {
        conv_dao
            .upsert(
                ctx.clone(),
                &cross_channel_binding(
                    id,
                    app,
                    "tenant_multi",
                    "oc_cross_2",
                    channel_id,
                    Some(project),
                    20,
                ),
            )
            .await
            .unwrap();
    }

    let event = group_text_event("cli_app_a", "oc_cross_2", "om_cross_2");
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event)
        .await
        .unwrap()
        .expect("歧义场景仍应放行入站");
    assert_eq!(adapted.project_id, None, "两个不同 project 应歧义不填");
}

/// T3 入站 L3：无其它绑定 / 其它绑定都不带 project → 不填
#[sqlx::test]
async fn adapt_lark_cross_channel_zero_project_not_filled(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("跨渠道空项目群"));

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    base_dal
        .create_channel(
            ctx.clone(),
            &lark_channel("lark-a", "user-a", Some("cred-user-a"), None),
        )
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &lark_channel("lark-b", "user-a", None, None))
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    for (id, app, channel_id) in [
        ("conv-local", "cli_app_a", "lark-a"),
        ("conv-other", "cli_app_b", "lark-b"),
    ] {
        conv_dao
            .upsert(
                ctx.clone(),
                &cross_channel_binding(id, app, "tenant_multi", "oc_cross_3", channel_id, None, 10),
            )
            .await
            .unwrap();
    }

    let event = group_text_event("cli_app_a", "oc_cross_3", "om_cross_3");
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event)
        .await
        .unwrap()
        .expect("无 project 场景仍应放行入站");
    assert_eq!(adapted.project_id, None, "没有任何 project 时不应填");
}

/// T4 入站 L3：同 chat_id 的异租户 / 异组织 / 停用渠道绑定都不被借用
#[sqlx::test]
async fn adapt_lark_cross_channel_other_tenant_not_borrowed(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("跨渠道隔离群"));

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    base_dal
        .create_channel(
            ctx.clone(),
            &lark_channel("lark-a", "user-a", Some("cred-user-a"), None),
        )
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &lark_channel("lark-b", "user-a", None, None))
        .await
        .unwrap();
    // 异组织渠道（org-2）
    let mut org_other = lark_channel("lark-org-other", "user-a", None, None);
    org_other.po.org_id = "org-2".to_string();
    base_dal
        .create_channel(ctx.clone(), &org_other)
        .await
        .unwrap();
    // 停用渠道
    base_dal
        .create_channel(
            ctx.clone(),
            &lark_channel("lark-disabled", "user-a", None, None),
        )
        .await
        .unwrap();
    base_dal
        .set_channel_status(ctx.clone(), "lark-disabled", ChannelStatus::Disabled)
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    // (chat_id, 其它绑定的 id / app / tenant / channel)：三张 chat 各测一个隔离维度
    for (chat_id, other_id, other_app, other_tenant, other_channel) in [
        (
            "oc_cross_t_tenant",
            "conv-other-tenant",
            "cli_other_t",
            "tenant_other",
            "lark-b",
        ),
        (
            "oc_cross_t_org",
            "conv-other-org",
            "cli_other_o",
            "tenant_multi",
            "lark-org-other",
        ),
        (
            "oc_cross_t_disabled",
            "conv-other-disabled",
            "cli_other_d",
            "tenant_multi",
            "lark-disabled",
        ),
    ] {
        conv_dao
            .upsert(
                ctx.clone(),
                &cross_channel_binding(
                    &format!("local-{chat_id}"),
                    "cli_app_a",
                    "tenant_multi",
                    chat_id,
                    "lark-a",
                    None,
                    10,
                ),
            )
            .await
            .unwrap();
        conv_dao
            .upsert(
                ctx.clone(),
                &cross_channel_binding(
                    other_id,
                    other_app,
                    other_tenant,
                    chat_id,
                    other_channel,
                    Some("proj-leak"),
                    20,
                ),
            )
            .await
            .unwrap();

        let event = group_text_event("cli_app_a", chat_id, &format!("om_{chat_id}"));
        let adapted = dal
            .adapt_lark(ctx.clone(), "cli_app_a", &event)
            .await
            .unwrap()
            .expect("隔离场景仍应放行入站");
        assert_eq!(
            adapted.project_id, None,
            "异租户 / 异组织 / 停用渠道的绑定不应被采信: chat={chat_id}"
        );
    }
}

/// T5 入站 L1/L2 优先：本渠道绑定 P1 时即使跨渠道有 P2 → P1；
/// 本渠道 scope_project 有值时 → scope 胜（L2 优先，不再查 L3）
#[sqlx::test]
async fn adapt_lark_local_binding_beats_cross_channel(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = stub_dal(Some("跨渠道优先群"));

    seed_lark_user(&ctx, "user-a", "cli_app_a", "secret-a").await;
    base_dal
        .create_channel(
            ctx.clone(),
            &lark_channel("lark-a", "user-a", Some("cred-user-a"), None),
        )
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &lark_channel("lark-b", "user-a", None, None))
        .await
        .unwrap();
    let mut scope_channel = lark_channel("lark-scope", "user-a", None, None);
    scope_channel.po.scope_project = Some("proj-scope".to_string());
    base_dal
        .create_channel(ctx.clone(), &scope_channel)
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    // 场景 1：本渠道绑定 P1 + 跨渠道 P2 → P1
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-local-1",
                "cli_app_a",
                "tenant_multi",
                "oc_local_1",
                "lark-a",
                Some("proj-P1"),
                10,
            ),
        )
        .await
        .unwrap();
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-other-1",
                "cli_other_1",
                "tenant_multi",
                "oc_local_1",
                "lark-b",
                Some("proj-P2"),
                20,
            ),
        )
        .await
        .unwrap();
    let adapted = dal
        .adapt_lark(
            ctx.clone(),
            "cli_app_a",
            &group_text_event("cli_app_a", "oc_local_1", "om_local_1"),
        )
        .await
        .unwrap()
        .expect("应放行");
    assert_eq!(
        adapted.project_id.as_deref(),
        Some("proj-P1"),
        "L1 本渠道绑定应优先于跨渠道 P2"
    );

    // 场景 2：本渠道（scope_project 有值）绑定无 project + 跨渠道 P2 → scope 胜
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-local-2",
                "cli_app_a",
                "tenant_multi",
                "oc_local_2",
                "lark-scope",
                None,
                10,
            ),
        )
        .await
        .unwrap();
    conv_dao
        .upsert(
            ctx.clone(),
            &cross_channel_binding(
                "conv-other-2",
                "cli_other_2",
                "tenant_multi",
                "oc_local_2",
                "lark-b",
                Some("proj-P2"),
                20,
            ),
        )
        .await
        .unwrap();
    let adapted = dal
        .adapt_lark(
            ctx.clone(),
            "cli_app_a",
            &group_text_event("cli_app_a", "oc_local_2", "om_local_2"),
        )
        .await
        .unwrap()
        .expect("应放行");
    assert_eq!(
        adapted.project_id.as_deref(),
        Some("proj-scope"),
        "L2 渠道 scope_project 应优先于跨渠道派生"
    );
}

// ==================== 入站 from_id 三级（会话绑 user → 专属渠道 → 渠道归属者） ====================

/// 组一条带 user_id 的会话绑定（「会话绑 user」场景；chat_type 固定 p2p）
fn user_bound_binding(
    id: &str,
    app_id: &str,
    tenant_key: &str,
    chat_id: &str,
    channel_id: &str,
    user_id: Option<&str>,
) -> crate::models::message_channel_conversation::MessageChannelConversationPo {
    crate::models::message_channel_conversation::MessageChannelConversationPo {
        id: id.to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: app_id.to_string(),
        external_tenant_key: tenant_key.to_string(),
        external_chat_id: chat_id.to_string(),
        channel_id: channel_id.to_string(),
        project_id: None,
        chat_type: "p2p".to_string(),
        display_name: None,
        user_id: user_id.map(str::to_string),
        created_at: 1,
        updated_at: 10,
    }
}

/// 绑了 user 的会话优先：会话绑定 user_id 有值 + 发送者另有专属渠道 → from_id 取绑定 user
#[sqlx::test]
async fn adapt_lark_from_id_bound_user_wins_over_exclusive_channel(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-owner", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-alice", "cli_app_a", "secret-a").await;

    let general = lark_channel_with_agent(
        "lark-general",
        "user-owner",
        Some("agent-general"),
        Some("cred-user-owner"),
        None,
    );
    let personal = lark_channel_with_agent(
        "lark-personal",
        "user-alice",
        Some("agent-alice"),
        Some("cred-user-alice"),
        Some("ou_alice"),
    );
    base_dal
        .create_channel(ctx.clone(), &general)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &personal)
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    conv_dao
        .upsert(
            ctx.clone(),
            &user_bound_binding(
                "conv-bound-1",
                "cli_app_a",
                "tenant_multi",
                "oc_p2p_bound_1",
                "lark-general",
                Some("user-bound"),
            ),
        )
        .await
        .unwrap();

    let event: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json_in_chat(
            "cli_app_a",
            "ou_alice",
            "om_bound_1",
            None,
            "oc_p2p_bound_1",
            "p2p",
        ))
        .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event)
        .await
        .unwrap()
        .expect("绑了 user 的会话应放行");
    assert_eq!(
        adapted.from_id, "user-bound",
        "会话绑 user 应优先于专属渠道"
    );
    assert_eq!(
        adapted.to_agent_id.as_deref(),
        Some("agent-general"),
        "路由仍按会话绑定的渠道"
    );
    assert_eq!(adapted.from_role, common::enums::MessageRole::User);
}

/// 会话未绑 user → 回退专属渠道（= 改造前第一档）
#[sqlx::test]
async fn adapt_lark_from_id_falls_back_to_exclusive_channel(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-owner", "cli_app_a", "secret-a").await;
    seed_lark_user(&ctx, "user-alice", "cli_app_a", "secret-a").await;

    let general = lark_channel_with_agent(
        "lark-general",
        "user-owner",
        Some("agent-general"),
        Some("cred-user-owner"),
        None,
    );
    let personal = lark_channel_with_agent(
        "lark-personal",
        "user-alice",
        Some("agent-alice"),
        Some("cred-user-alice"),
        Some("ou_alice"),
    );
    base_dal
        .create_channel(ctx.clone(), &general)
        .await
        .unwrap();
    base_dal
        .create_channel(ctx.clone(), &personal)
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    conv_dao
        .upsert(
            ctx.clone(),
            &user_bound_binding(
                "conv-unbound-2",
                "cli_app_a",
                "tenant_multi",
                "oc_p2p_2",
                "lark-general",
                None,
            ),
        )
        .await
        .unwrap();

    let event: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json_in_chat(
            "cli_app_a",
            "ou_alice",
            "om_bound_2",
            None,
            "oc_p2p_2",
            "p2p",
        ))
        .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event)
        .await
        .unwrap()
        .expect("专属用户消息应放行");
    assert_eq!(
        adapted.from_id, "user-alice",
        "会话未绑 user 时应回退专属渠道 user_id"
    );
}

/// 会话未绑 user 且无专属渠道 → 回退渠道归属者（未绑会话逐字段零变化）
#[sqlx::test]
async fn adapt_lark_from_id_falls_back_to_channel_owner(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-owner", "cli_app_a", "secret-a").await;

    let general = lark_channel_with_agent(
        "lark-general",
        "user-owner",
        Some("agent-general"),
        Some("cred-user-owner"),
        None,
    );
    base_dal
        .create_channel(ctx.clone(), &general)
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    conv_dao
        .upsert(
            ctx.clone(),
            &user_bound_binding(
                "conv-unbound-3",
                "cli_app_a",
                "tenant_multi",
                "oc_p2p_3",
                "lark-general",
                None,
            ),
        )
        .await
        .unwrap();

    let event: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json_in_chat(
            "cli_app_a",
            "ou_unknown",
            "om_bound_3",
            None,
            "oc_p2p_3",
            "p2p",
        ))
        .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event)
        .await
        .unwrap()
        .expect("通用渠道应放行未绑定发送者");
    assert_eq!(
        adapted.from_id, "user-owner",
        "会话未绑 user 且无专属渠道时应回退渠道归属者"
    );
    assert_eq!(adapted.to_agent_id.as_deref(), Some("agent-general"));
}

/// 专属渠道门禁不受绑 user 影响：会话绑了 user，但发送者不是专属渠道绑定者 → 仍丢弃（Ok(None)）
#[sqlx::test]
async fn adapt_lark_exclusive_channel_gate_still_rejects_bound_user(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let base_dal = crate::service::dal::message_channel::dal();
    let dal = test_dal();

    seed_lark_user(&ctx, "user-alice", "cli_app_a", "secret-a").await;

    let personal = lark_channel_with_agent(
        "lark-personal",
        "user-alice",
        Some("agent-alice"),
        Some("cred-user-alice"),
        Some("ou_alice"),
    );
    base_dal
        .create_channel(ctx.clone(), &personal)
        .await
        .unwrap();

    let conv_dao = crate::service::dao::message_channel_conversation::new();
    conv_dao
        .upsert(
            ctx.clone(),
            &user_bound_binding(
                "conv-bound-4",
                "cli_app_a",
                "tenant_multi",
                "oc_p2p_4",
                "lark-personal",
                Some("user-bound"),
            ),
        )
        .await
        .unwrap();

    // 1) 非绑定发送者：门禁先拦（在 from_id 计算之前）→ 即使会话绑了 user 也丢弃
    let event_other: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json_in_chat(
            "cli_app_a",
            "ou_mallory",
            "om_bound_4a",
            None,
            "oc_p2p_4",
            "p2p",
        ))
        .unwrap();
    assert!(
        dal.adapt_lark(ctx.clone(), "cli_app_a", &event_other)
            .await
            .unwrap()
            .is_none(),
        "专属渠道门禁应丢弃非绑定发送者（绑 user 不能绕过）"
    );

    // 2) 绑定发送者：放行，且 from_id 取会话绑定的 user（绑 user 优先于专属渠道）
    let event_owner: crate::models::events::lark::LarkMessageEvent =
        serde_json::from_str(&text_event_json_in_chat(
            "cli_app_a",
            "ou_alice",
            "om_bound_4b",
            None,
            "oc_p2p_4",
            "p2p",
        ))
        .unwrap();
    let adapted = dal
        .adapt_lark(ctx.clone(), "cli_app_a", &event_owner)
        .await
        .unwrap()
        .expect("专属渠道绑定者应放行");
    assert_eq!(
        adapted.from_id, "user-bound",
        "绑 user 应优先于专属渠道的 user_id"
    );
}
