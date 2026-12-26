//! 外部会话绑定 DAO SQLite 单元测试

use crate::models::message_channel_conversation::MessageChannelConversationPo;
use crate::pkg::RequestContext;
use crate::service::dao::message_channel_conversation::{self, MessageChannelConversationDao};
use common::enums::ChannelType;
use sqlx::SqlitePool;
use std::sync::Arc;

const TENANT: &str = "tenant_a";

fn new_ctx(pool: SqlitePool) -> RequestContext {
    crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
}

fn init_test_env(
    pool: SqlitePool,
) -> (
    Arc<dyn MessageChannelConversationDao + Send + Sync>,
    RequestContext,
) {
    message_channel_conversation::init();
    (message_channel_conversation::dao(), new_ctx(pool))
}

fn binding(
    id: &str,
    app_id: &str,
    tenant_key: &str,
    chat_id: &str,
    channel_id: &str,
) -> MessageChannelConversationPo {
    MessageChannelConversationPo {
        id: id.to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: app_id.to_string(),
        external_tenant_key: tenant_key.to_string(),
        external_chat_id: chat_id.to_string(),
        channel_id: channel_id.to_string(),
        project_id: None,
        chat_type: String::new(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    }
}

/// 首次写入后可按会话查到渠道
#[sqlx::test]
async fn test_upsert_then_find(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    dao.upsert(
        ctx.clone(),
        &binding("b1", "cli_app", TENANT, "oc_chat", "channel_1"),
    )
    .await
    .unwrap();

    let found = dao
        .find_channel_id(ctx.clone(), ChannelType::Lark, "cli_app", TENANT, "oc_chat")
        .await
        .unwrap();
    assert_eq!(found.as_deref(), Some("channel_1"));
}

/// 同一会话再次 upsert 覆盖渠道（会话改绑）
#[sqlx::test]
async fn test_upsert_overwrites_channel(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    dao.upsert(
        ctx.clone(),
        &binding("b1", "cli_app", TENANT, "oc_chat", "channel_1"),
    )
    .await
    .unwrap();
    dao.upsert(
        ctx.clone(),
        &binding("b2", "cli_app", TENANT, "oc_chat", "channel_2"),
    )
    .await
    .unwrap();

    let found = dao
        .find_channel_id(ctx.clone(), ChannelType::Lark, "cli_app", TENANT, "oc_chat")
        .await
        .unwrap();
    assert_eq!(found.as_deref(), Some("channel_2"));
}

/// 同一 chat_id 在不同应用 / 租户下互不影响
#[sqlx::test]
async fn test_app_and_tenant_isolation(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    dao.upsert(
        ctx.clone(),
        &binding("b1", "app_a", TENANT, "oc_chat", "channel_a"),
    )
    .await
    .unwrap();
    dao.upsert(
        ctx.clone(),
        &binding("b2", "app_b", TENANT, "oc_chat", "channel_b"),
    )
    .await
    .unwrap();
    dao.upsert(
        ctx.clone(),
        &binding("b3", "app_a", "tenant_b", "oc_chat", "channel_c"),
    )
    .await
    .unwrap();

    let found_a = dao
        .find_channel_id(ctx.clone(), ChannelType::Lark, "app_a", TENANT, "oc_chat")
        .await
        .unwrap();
    let found_b = dao
        .find_channel_id(ctx.clone(), ChannelType::Lark, "app_b", TENANT, "oc_chat")
        .await
        .unwrap();
    let found_c = dao
        .find_channel_id(
            ctx.clone(),
            ChannelType::Lark,
            "app_a",
            "tenant_b",
            "oc_chat",
        )
        .await
        .unwrap();
    assert_eq!(found_a.as_deref(), Some("channel_a"));
    assert_eq!(found_b.as_deref(), Some("channel_b"));
    assert_eq!(found_c.as_deref(), Some("channel_c"));
}

/// 未绑定会话返回 None
#[sqlx::test]
async fn test_find_missing_returns_none(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    let found = dao
        .find_channel_id(
            ctx.clone(),
            ChannelType::Lark,
            "cli_app",
            TENANT,
            "oc_missing",
        )
        .await
        .unwrap();
    assert!(found.is_none());
}

/// 按渠道分页查询 + 总数统计（只返回该渠道的会话，按绑定时间倒序）
#[sqlx::test]
async fn test_query_by_channel_paginates(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    for (idx, chat) in ["oc_1", "oc_2", "oc_3"].iter().enumerate() {
        let mut b = binding("b_old", "cli_app", TENANT, chat, "channel_1");
        b.id = format!("b{}", idx);
        b.created_at = idx as i64;
        dao.upsert(ctx.clone(), &b).await.unwrap();
    }
    // 其他渠道的会话不应混入
    dao.upsert(
        ctx.clone(),
        &binding("b_other", "cli_app", TENANT, "oc_other", "channel_2"),
    )
    .await
    .unwrap();

    let first = dao
        .query_by_channel(ctx.clone(), "channel_1", 2, 0)
        .await
        .unwrap();
    assert_eq!(first.len(), 2);
    // 倒序：oc_3（created_at=2）在前
    assert_eq!(first[0].external_chat_id, "oc_3");
    assert_eq!(first[1].external_chat_id, "oc_2");

    let second = dao
        .query_by_channel(ctx.clone(), "channel_1", 2, 2)
        .await
        .unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].external_chat_id, "oc_1");

    assert_eq!(
        dao.count_by_channel(ctx.clone(), "channel_1")
            .await
            .unwrap(),
        3
    );
    assert_eq!(dao.count_by_channel(ctx, "channel_2").await.unwrap(), 1);
}

/// 核心不变量：入站 upsert 不得抹掉用户绑定的 project_id / display_name
#[sqlx::test]
async fn test_upsert_preserves_user_binding(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    let mut b = binding("b1", "cli_app", TENANT, "oc_chat", "channel_1");
    b.chat_type = "group".to_string();
    b.display_name = Some("群里同步的群名".to_string());
    dao.upsert(ctx.clone(), &b).await.unwrap();

    // 用户绑定到项目 + 改备注
    dao.set_project(ctx.clone(), "b1", Some("proj-x"))
        .await
        .unwrap();
    dao.set_display_name(ctx.clone(), "b1", "我改的备注")
        .await
        .unwrap();

    // 后续入站消息再次 upsert（模拟新群名），绑定与备注都不应被覆盖
    let mut refresh = binding("b2", "cli_app", TENANT, "oc_chat", "channel_1");
    refresh.chat_type = "group".to_string();
    refresh.display_name = Some("后来同步的新群名".to_string());
    dao.upsert(ctx.clone(), &refresh).await.unwrap();

    let found = dao.find_by_id(ctx.clone(), "b1").await.unwrap().unwrap();
    assert_eq!(found.project_id.as_deref(), Some("proj-x"));
    assert_eq!(found.display_name.as_deref(), Some("我改的备注"));
    assert_eq!(found.channel_id, "channel_1");
}

/// 核心不变量（user 版）：入站 upsert 不得抹掉用户绑定的 user_id
#[sqlx::test]
async fn test_upsert_does_not_overwrite_user_id(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    let mut b = binding("b1", "cli_app", TENANT, "oc_p2p", "channel_1");
    b.chat_type = "p2p".to_string();
    dao.upsert(ctx.clone(), &b).await.unwrap();

    // 用户把这条 p2p 会话绑定到某系统用户（显式配置）
    dao.set_user(ctx.clone(), "b1", Some("user-1"))
        .await
        .unwrap();

    // 后续入站消息再次 upsert（模拟入站刷新，user_id 为 None）：绑定不应被覆盖
    let mut refresh = binding("b2", "cli_app", TENANT, "oc_p2p", "channel_1");
    refresh.chat_type = "p2p".to_string();
    refresh.user_id = Some("someone-else".to_string());
    dao.upsert(ctx.clone(), &refresh).await.unwrap();

    let found = dao.find_by_id(ctx.clone(), "b1").await.unwrap().unwrap();
    assert_eq!(
        found.user_id.as_deref(),
        Some("user-1"),
        "入站 upsert 不得覆盖用户绑定的 user_id"
    );
}

/// set_user：绑定 / 解绑（None 与空串都归一化为 NULL）
#[sqlx::test]
async fn test_set_user_bind_and_unbind(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    dao.upsert(
        ctx.clone(),
        &binding("b1", "cli_app", TENANT, "oc_p2p", "channel_1"),
    )
    .await
    .unwrap();

    // 绑定
    dao.set_user(ctx.clone(), "b1", Some("user-1"))
        .await
        .unwrap();
    let found = dao.find_by_id(ctx.clone(), "b1").await.unwrap().unwrap();
    assert_eq!(found.user_id.as_deref(), Some("user-1"));

    // None 解绑 → NULL
    dao.set_user(ctx.clone(), "b1", None).await.unwrap();
    let found = dao.find_by_id(ctx.clone(), "b1").await.unwrap().unwrap();
    assert_eq!(found.user_id, None, "set_user(None) 应解绑为 NULL");

    // 空串同样归一化为 NULL
    dao.set_user(ctx.clone(), "b1", Some("user-1"))
        .await
        .unwrap();
    dao.set_user(ctx.clone(), "b1", Some("")).await.unwrap();
    let found = dao.find_by_id(ctx.clone(), "b1").await.unwrap().unwrap();
    assert_eq!(found.user_id, None, "set_user(Some(\"\")) 应解绑为 NULL");
}

/// user_id 在 query_by_channel / find_binding / query_by_chat_id 三处 SELECT 都可见
#[sqlx::test]
async fn test_user_id_visible_in_selects(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    seed_channel(
        &ctx,
        "ch-p2p",
        "org-1",
        ChannelType::Lark,
        common::enums::ChannelStatus::Active,
    )
    .await;

    let mut b = binding("b1", "cli_app", TENANT, "oc_p2p", "ch-p2p");
    b.chat_type = "p2p".to_string();
    dao.upsert(ctx.clone(), &b).await.unwrap();
    dao.set_user(ctx.clone(), "b1", Some("user-1"))
        .await
        .unwrap();

    // 1) query_by_channel
    let rows = dao
        .query_by_channel(ctx.clone(), "ch-p2p", 10, 0)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].user_id.as_deref(), Some("user-1"));

    // 2) find_binding
    let bound = dao
        .find_binding(ctx.clone(), ChannelType::Lark, "cli_app", TENANT, "oc_p2p")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bound.user_id.as_deref(), Some("user-1"));

    // 3) query_by_chat_id（JOIN message_channels，需 Active 渠道）
    let found = dao
        .query_by_chat_id(ctx.clone(), "oc_p2p", None, None, None)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].user_id.as_deref(), Some("user-1"));
}

/// 解绑：set_project 传 None 归一化为 NULL
#[sqlx::test]
async fn test_set_project_unbind(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    dao.upsert(
        ctx.clone(),
        &binding("b1", "cli_app", TENANT, "oc_chat", "channel_1"),
    )
    .await
    .unwrap();
    dao.set_project(ctx.clone(), "b1", Some("proj-x"))
        .await
        .unwrap();
    dao.set_project(ctx.clone(), "b1", None).await.unwrap();

    let found = dao.find_by_id(ctx, "b1").await.unwrap().unwrap();
    assert_eq!(found.project_id, None);
}

/// 存量空类型自愈：空值回填为真，已配置值不被覆盖
#[sqlx::test]
async fn test_set_chat_type_if_empty(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    dao.upsert(
        ctx.clone(),
        &binding("b1", "cli_app", TENANT, "oc_chat1", "channel_1"),
    )
    .await
    .unwrap();
    let mut b2 = binding("b2", "cli_app", TENANT, "oc_chat2", "channel_1");
    b2.chat_type = "p2p".to_string();
    dao.upsert(ctx.clone(), &b2).await.unwrap();

    // 空值回填为 group
    dao.set_chat_type_if_empty(ctx.clone(), "b1", "group")
        .await
        .unwrap();
    // 已有 p2p 不被 group 覆盖
    dao.set_chat_type_if_empty(ctx.clone(), "b2", "group")
        .await
        .unwrap();

    assert_eq!(
        dao.find_by_id(ctx.clone(), "b1")
            .await
            .unwrap()
            .unwrap()
            .chat_type,
        "group"
    );
    assert_eq!(
        dao.find_by_id(ctx, "b2").await.unwrap().unwrap().chat_type,
        "p2p"
    );
}

// ==================== query_by_chat_id 维度隔离（JOIN message_channels） ====================

/// 造一条渠道行（query_by_chat_id 的 JOIN / org / status 过滤依赖 message_channels）
async fn seed_channel(
    ctx: &RequestContext,
    id: &str,
    org_id: &str,
    channel_type: ChannelType,
    status: common::enums::ChannelStatus,
) {
    use crate::models::message_channel::{ChannelConfig, MessageChannelPo};
    let mut po = MessageChannelPo::new(
        id.to_string(),
        org_id.to_string(),
        "user-dim".to_string(),
        None,
        channel_type,
        id.to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        "user-dim".to_string(),
    );
    po.status = status;
    crate::service::dao::message_channel::new()
        .insert(ctx.clone(), &po)
        .await
        .unwrap();
}

/// T10：同 chat_id 的绑定按 channel_type / tenant_key / org_id / 渠道 Active 四维隔离；
/// 四维全匹配的绑定才命中。
#[sqlx::test]
async fn test_query_by_chat_id_dimension_isolation(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);

    // 渠道：ch-match(org-1 Lark) / ch-wechat(org-1 Wechat) / ch-org2(org-2 Lark) / ch-disabled(org-1 Lark, 停用)
    seed_channel(
        &ctx,
        "ch-match",
        "org-1",
        ChannelType::Lark,
        common::enums::ChannelStatus::Active,
    )
    .await;
    seed_channel(
        &ctx,
        "ch-wechat",
        "org-1",
        ChannelType::Wechat,
        common::enums::ChannelStatus::Active,
    )
    .await;
    seed_channel(
        &ctx,
        "ch-org2",
        "org-2",
        ChannelType::Lark,
        common::enums::ChannelStatus::Active,
    )
    .await;
    seed_channel(
        &ctx,
        "ch-disabled",
        "org-1",
        ChannelType::Lark,
        common::enums::ChannelStatus::Disabled,
    )
    .await;

    let mut b_match = binding("b-match", "cli_a", TENANT, "oc_dim", "ch-match");
    b_match.project_id = Some("proj-dim".to_string());
    for b in [
        b_match,
        // 异租户（同 app / 同 chat / 同渠道）
        binding(
            "b-other-tenant",
            "cli_a",
            "tenant_other",
            "oc_dim",
            "ch-match",
        ),
        // 异 channel_type：Wechat 的会话绑定（同 app / tenant / chat）
        {
            let mut b = binding("b-other-type", "cli_a", TENANT, "oc_dim", "ch-wechat");
            b.channel_type = ChannelType::Wechat;
            b
        },
        // 异组织（绑定在 org-2 的渠道上）
        binding("b-other-org", "cli_a2", TENANT, "oc_dim", "ch-org2"),
        // 渠道停用
        binding("b-disabled", "cli_a3", TENANT, "oc_dim", "ch-disabled"),
    ] {
        dao.upsert(ctx.clone(), &b).await.unwrap();
    }

    // 四维全匹配（Lark + tenant_a + org-1）→ 只命中匹配行
    let hit = dao
        .query_by_chat_id(
            ctx.clone(),
            "oc_dim",
            Some(ChannelType::Lark),
            Some(TENANT),
            Some("org-1"),
        )
        .await
        .unwrap();
    let ids: Vec<&str> = hit.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids, vec!["b-match"], "四维全匹配应只命中匹配行: {ids:?}");

    // 不带维度（None）→ 恒滤 Active：停用渠道的绑定被 JOIN 过滤，其余全返回
    let all = dao
        .query_by_chat_id(ctx.clone(), "oc_dim", None, None, None)
        .await
        .unwrap();
    let mut ids: Vec<&str> = all.iter().map(|b| b.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["b-match", "b-other-org", "b-other-tenant", "b-other-type"],
        "None 维度不过滤，但停用渠道的绑定恒被排除"
    );
    assert!(
        all.iter().all(|b| b.id != "b-disabled"),
        "渠道停用的绑定不得出现在结果里"
    );

    // 只给 channel_type → 异类型/停用被排除，跨租户与跨组织仍可见
    let rows = dao
        .query_by_chat_id(ctx.clone(), "oc_dim", Some(ChannelType::Lark), None, None)
        .await
        .unwrap();
    let mut ids: Vec<&str> = rows.iter().map(|b| b.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["b-match", "b-other-org", "b-other-tenant"]);

    // 只给 tenant_key → 异租户/停用被排除
    let rows = dao
        .query_by_chat_id(ctx.clone(), "oc_dim", None, Some(TENANT), None)
        .await
        .unwrap();
    let mut ids: Vec<&str> = rows.iter().map(|b| b.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["b-match", "b-other-org", "b-other-type"]);

    // 只给 org_id → 异组织/停用被排除
    let rows = dao
        .query_by_chat_id(ctx.clone(), "oc_dim", None, None, Some("org-1"))
        .await
        .unwrap();
    let mut ids: Vec<&str> = rows.iter().map(|b| b.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["b-match", "b-other-tenant", "b-other-type"]);

    // 空 chat_id → 直接返回空，不做查询
    let empty = dao
        .query_by_chat_id(ctx.clone(), "   ", Some(ChannelType::Lark), None, None)
        .await
        .unwrap();
    assert!(empty.is_empty());
}

// ==================== query_p2p_by_user（S5 出站定向） ====================

/// S5：按 user_id 查 p2p 会话绑定 —— 只取 p2p + 渠道 Active（JOIN），org 可选过滤，
/// 按 updated_at DESC, id DESC 排序。
#[sqlx::test]
async fn test_query_p2p_by_user_filters_and_orders(pool: SqlitePool) {
    let (dao, ctx) = init_test_env(pool);
    seed_channel(
        &ctx,
        "ch-p2p-on",
        "org-1",
        ChannelType::Lark,
        common::enums::ChannelStatus::Active,
    )
    .await;
    seed_channel(
        &ctx,
        "ch-p2p-off",
        "org-1",
        ChannelType::Lark,
        common::enums::ChannelStatus::Disabled,
    )
    .await;
    seed_channel(
        &ctx,
        "ch-p2p-org2",
        "org-2",
        ChannelType::Lark,
        common::enums::ChannelStatus::Active,
    )
    .await;

    // 1) 同用户两条 p2p（活跃渠道）：updated_at 10 / 20 → 倒序 20 在前
    for (id, chat, updated_at) in [("p2p-a", "oc_p2p_a", 10_i64), ("p2p-b", "oc_p2p_b", 20_i64)] {
        let mut b = binding(id, "cli_app", TENANT, chat, "ch-p2p-on");
        b.chat_type = "p2p".to_string();
        b.user_id = Some("user-p2p".to_string());
        b.updated_at = updated_at;
        dao.upsert(ctx.clone(), &b).await.unwrap();
    }
    // 2) 群会话（chat_type=group）即使 user_id 命中也不参与 p2p 定向
    let mut g = binding("grp-a", "cli_app", TENANT, "oc_grp_a", "ch-p2p-on");
    g.chat_type = "group".to_string();
    g.user_id = Some("user-p2p".to_string());
    g.updated_at = 30;
    dao.upsert(ctx.clone(), &g).await.unwrap();
    // 3) 渠道停用 → JOIN status = 1 过滤
    let mut off = binding("p2p-off", "cli_app", TENANT, "oc_p2p_off", "ch-p2p-off");
    off.chat_type = "p2p".to_string();
    off.user_id = Some("user-p2p".to_string());
    off.updated_at = 40;
    dao.upsert(ctx.clone(), &off).await.unwrap();
    // 4) 另一组织的渠道（org 过滤用）
    let mut org2 = binding("p2p-org2", "cli_app", TENANT, "oc_p2p_org2", "ch-p2p-org2");
    org2.chat_type = "p2p".to_string();
    org2.user_id = Some("user-p2p".to_string());
    org2.updated_at = 50;
    dao.upsert(ctx.clone(), &org2).await.unwrap();
    // 5) 别的用户
    let mut other = binding("p2p-other", "cli_app", TENANT, "oc_p2p_other", "ch-p2p-on");
    other.chat_type = "p2p".to_string();
    other.user_id = Some("user-other".to_string());
    other.updated_at = 60;
    dao.upsert(ctx.clone(), &other).await.unwrap();

    // 不给 org：p2p 且渠道活跃的都算（含 org-2），持续排序 updated_at DESC
    let rows = dao
        .query_p2p_by_user(ctx.clone(), "user-p2p", None)
        .await
        .unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["p2p-org2", "p2p-b", "p2p-a"],
        "群会话 / 停用渠道 / 别的用户都不参与，按 updated_at DESC 排序"
    );

    // 给 org：只留 org-2 的渠道
    let rows = dao
        .query_p2p_by_user(ctx.clone(), "user-p2p", Some("org-2"))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "p2p-org2");

    // 空 user → 直接空（不做查询）
    let empty = dao
        .query_p2p_by_user(ctx.clone(), "   ", None)
        .await
        .unwrap();
    assert!(empty.is_empty());
}
