//! Message DAO SQLite 单元测试

use crate::models::file::FileMeta;
use crate::models::message::{MessagePo, ToolCallMessage};
use crate::pkg::RequestContext;
use crate::service::dao::message::{self, MessageDao, MessageQuery};
use common::enums::{FileType, MessageRole, MessageStatus, MessageType};
use common::error::Result;
use sqlx::{Row, SqlitePool};
use std::sync::Arc;
use uuid::Uuid;

fn new_ctx(user_id: &str, pool: SqlitePool) -> RequestContext {
    crate::pkg::request_context_test_support::new_test_ctx(user_id, pool)
}

/// 初始化测试环境
fn init_test_env(pool: SqlitePool) -> (Arc<dyn MessageDao + Send + Sync>, RequestContext) {
    crate::service::dao::message::init();
    let message_dao = message::dao();
    let ctx = new_ctx("test-user", pool);
    (message_dao, ctx)
}

/// 创建测试 MessagePo
fn create_test_message(task_id: &str, from_id: &str, content: &str) -> MessagePo {
    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);
    MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id
        Some(task_id.to_string()),
        from_id.to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    )
}

/// 短词元（<3 字符）LIKE 兜底路径回归测试。
///
/// 此前 QueryBuilder 两段式拼接（push 含 `?` 文本 + push_bind 参数）产生悬空
/// `???` 占位符，SQLite 报 `near "?": syntax error`。
#[sqlx::test(migrations = "./migrations")]
async fn test_search_messages_short_keyword_like_fallback(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let msg = create_test_message("task-like-1", "user-like", "今天天气不错");
    message_dao.insert(ctx.clone(), &msg).await?;

    let results = message_dao
        .search_messages(
            ctx,
            crate::service::dao::message::MessageSearch {
                keyword: Some("天气".to_string()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0.content, "今天天气不错");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn test_insert_and_find_by_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    let msg = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "你好，这是一条测试消息".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg).await?;

    let found: Option<MessagePo> = message_dao.find_by_id(ctx.clone(), msg.id.as_str()).await?;
    assert!(found.is_some());
    let found = found.unwrap();
    assert_eq!(found.id, msg.id);
    assert_eq!(found.task_id, Some("task-001".to_string()));
    assert_eq!(found.task_id, Some("task-001".to_string()));
    assert_eq!(found.from_id, "user-001".to_string());
    assert_eq!(found.to_id, "".to_string());
    assert_eq!(found.from_role, MessageRole::User);
    assert_eq!(found.message_type, MessageType::Text);
    assert_eq!(found.content, "你好，这是一条测试消息".to_string());
    assert_eq!(found.created_by, "test-user".to_string());

    Ok(())
}

/// 测试按任务 ID 列表查询
#[sqlx::test(migrations = "./migrations")]
async fn test_list_by_task_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    // 插入第一条消息
    let msg0 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "你好，这是一条测试消息".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg0).await?;

    // 插入更多消息
    let msg1 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "第一条消息".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    let msg2 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "ai-agent-001".to_string(),
        "user-001".to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "第二条消息".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    let msg3 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None,                         // project_id (new parameter)
        Some("task-002".to_string()), // 不同任务
        "user-002".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "另一个任务的消息".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg1).await?;
    // 确保时间顺序
    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
    message_dao.insert(ctx.clone(), &msg2).await?;
    message_dao.insert(ctx.clone(), &msg3).await?;

    // 查询 task-001 的消息（已经有一条，总共 3 条）
    let list = message_dao
        .list_by_task_id(ctx.clone(), "task-001", None)
        .await?;
    assert_eq!(list.len(), 3);
    // 按 created_at 升序排列
    assert_eq!(list[0].content, "你好，这是一条测试消息".to_string());
    assert_eq!(list[1].content, "第一条消息".to_string());
    assert_eq!(list[2].content, "第二条消息".to_string());

    Ok(())
}

/// 测试分页查询
#[sqlx::test(migrations = "./migrations")]
async fn test_list_by_task_id_with_limit(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    // 插入三条消息
    for i in 0..3 {
        let msg = MessagePo::new(
            Uuid::now_v7().to_string(),
            None, // project_id (new parameter)
            Some("task-001".to_string()),
            "user-001".to_string(),
            "".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            format!("消息{}", i),
            None,
            empty_file_meta.clone(),
            None,
            None, // root_id
            None, // organization_id
            "test-user".to_string(),
        );
        message_dao.insert(ctx.clone(), &msg).await?;
        tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
    }

    let list = message_dao
        .list_by_task_id(ctx.clone(), "task-001", Some(2))
        .await?;
    assert_eq!(list.len(), 2);

    Ok(())
}

/// 测试按 from_id 查询
#[sqlx::test(migrations = "./migrations")]
async fn test_list_by_from_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    let msg1 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "用户发送".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    let msg2 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "ai-agent-001".to_string(),
        "user-001".to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "AI回复".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    let msg3 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-002".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "另一个任务".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg1).await?;
    message_dao.insert(ctx.clone(), &msg2).await?;
    message_dao.insert(ctx.clone(), &msg3).await?;

    let list = message_dao
        .list_by_from_id(ctx.clone(), "user-001", None)
        .await?;
    assert_eq!(list.len(), 2); // msg1 + msg3

    Ok(())
}

/// 测试按 to_id 查询
#[sqlx::test(migrations = "./migrations")]
async fn test_list_by_to_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    let msg1 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "用户发送给AI".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    let msg2 = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "ai-agent-001".to_string(),
        "user-001".to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "AI回复给用户".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg1).await?;
    message_dao.insert(ctx.clone(), &msg2).await?;

    let list = message_dao
        .list_by_to_id(ctx.clone(), "user-001", None)
        .await?;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "AI回复给用户".to_string());

    Ok(())
}

/// 测试按消息链过滤（root_id / reply_to_id）
#[sqlx::test(migrations = "./migrations")]
async fn test_query_by_root_id_and_reply_to_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);
    let root_id = Uuid::now_v7().to_string();

    // 链头消息：root_id = 自身
    let head = MessagePo::new(
        root_id.clone(),
        None,
        None,
        "user-001".to_string(),
        "agent-001".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "链头消息".to_string(),
        None,
        empty_file_meta.clone(),
        None,
        Some(root_id.clone()),
        None,
        "test-user".to_string(),
    );
    // 链内回复消息：reply_to_id = 链头，root_id 继承
    let reply = MessagePo::new(
        Uuid::now_v7().to_string(),
        None,
        None,
        "agent-001".to_string(),
        "user-001".to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "链内回复".to_string(),
        None,
        empty_file_meta.clone(),
        Some(root_id.clone()),
        Some(root_id.clone()),
        None,
        "test-user".to_string(),
    );
    // 链外消息：独立 root
    let other = MessagePo::new(
        Uuid::now_v7().to_string(),
        None,
        None,
        "user-001".to_string(),
        "agent-001".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "链外消息".to_string(),
        None,
        empty_file_meta,
        None,
        None,
        None,
        "test-user".to_string(),
    );
    for msg in [&head, &reply, &other] {
        message_dao.insert(ctx.clone(), msg).await?;
    }

    // 按 root_id 拉整条链（排除链外消息）
    let chain = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                root_id: Some(root_id.clone()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(chain.len(), 2);

    // 按 reply_to_id 查直接回复
    let replies = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                reply_to_id: Some(root_id.clone()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].content, "链内回复".to_string());

    Ok(())
}

/// 测试外部渠道键回写与反查（跨渠道消息链）
#[sqlx::test(migrations = "./migrations")]
async fn test_set_and_find_external_key(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);
    let msg = MessagePo::new(
        Uuid::now_v7().to_string(),
        None,
        None,
        "agent-001".to_string(),
        "user-001".to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "出站消息".to_string(),
        None,
        empty_file_meta,
        None,
        None,
        None,
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg).await?;

    // 未留痕时反查为 None
    let miss = message_dao
        .find_id_by_external_key(ctx.clone(), "lark:om_not_exist")
        .await?;
    assert!(miss.is_none());

    // 出站推送成功后回写外部键，反查命中内部消息 ID
    message_dao
        .set_external_key(ctx.clone(), &msg.id, "lark:om_001")
        .await?;
    let hit = message_dao
        .find_id_by_external_key(ctx.clone(), "lark:om_001")
        .await?;
    assert_eq!(hit, Some(msg.id.clone()));

    // 同一消息重复推送（重试）后写为准
    message_dao
        .set_external_key(ctx.clone(), &msg.id, "lark:om_002")
        .await?;
    let latest = message_dao
        .find_id_by_external_key(ctx.clone(), "lark:om_002")
        .await?;
    assert_eq!(latest, Some(msg.id.clone()));

    Ok(())
}

/// 同一外部消息按接收者反查：同 external_key 不同 to_id 各命中自己的副本
/// （飞书群里同时 @ 多个 Agent 时，同一消息按接收者各落一份）。
#[sqlx::test(migrations = "./migrations")]
async fn test_find_external_key_scoped_by_recipient(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let make_msg = |id: &str, to_id: &str| {
        MessagePo::new(
            id.to_string(),
            None,
            None,
            "user-001".to_string(),
            to_id.to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            "群里同时 @ 两个 Agent".to_string(),
            None,
            FileMeta::new("".to_string(), "".to_string(), 0),
            None,
            None,
            None,
            "test-user".to_string(),
        )
    };
    let msg_a = make_msg("msg-copy-a", "agent-1");
    let msg_b = make_msg("msg-copy-b", "agent-2");
    message_dao.insert(ctx.clone(), &msg_a).await?;
    message_dao.insert(ctx.clone(), &msg_b).await?;
    message_dao
        .set_external_key(ctx.clone(), &msg_a.id, "lark:om_multi")
        .await?;
    message_dao
        .set_external_key(ctx.clone(), &msg_b.id, "lark:om_multi")
        .await?;

    // 每个接收者只命中自己的副本，互不串号
    assert_eq!(
        message_dao
            .find_id_by_external_key_for_recipient(ctx.clone(), "lark:om_multi", "agent-1")
            .await?,
        Some(msg_a.id.clone())
    );
    assert_eq!(
        message_dao
            .find_id_by_external_key_for_recipient(ctx.clone(), "lark:om_multi", "agent-2")
            .await?,
        Some(msg_b.id.clone())
    );
    // 未投递过的接收者未命中
    assert_eq!(
        message_dao
            .find_id_by_external_key_for_recipient(ctx.clone(), "lark:om_multi", "agent-3")
            .await?,
        None
    );

    Ok(())
}

/// 测试话题键随消息落库并可按 ID 读回（飞书话题贯通）
#[sqlx::test(migrations = "./migrations")]
async fn test_insert_and_find_thread_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);
    let mut msg = MessagePo::new(
        Uuid::now_v7().to_string(),
        None,
        None,
        "user-001".to_string(),
        "agent-001".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "话题内消息".to_string(),
        None,
        empty_file_meta,
        None,
        None,
        None,
        "test-user".to_string(),
    );
    msg.thread_id = Some("omt_001".to_string());
    message_dao.insert(ctx.clone(), &msg).await?;

    let found = message_dao.find_by_id(ctx.clone(), &msg.id).await?;
    assert_eq!(found.and_then(|m| m.thread_id), Some("omt_001".to_string()));

    // 非话题消息 thread_id 缺省为 None
    let plain = MessagePo::new(
        Uuid::now_v7().to_string(),
        None,
        None,
        "user-001".to_string(),
        "agent-001".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "普通消息".to_string(),
        None,
        FileMeta::new("".to_string(), "".to_string(), 0),
        None,
        None,
        None,
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &plain).await?;
    let found_plain = message_dao.find_by_id(ctx.clone(), &plain.id).await?;
    assert_eq!(found_plain.and_then(|m| m.thread_id), None);

    Ok(())
}

/// 测试统计任务消息数量
#[sqlx::test(migrations = "./migrations")]
async fn test_count_by_task_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    // task-001: 3 条消息
    for _ in 0..3 {
        let msg = MessagePo::new(
            Uuid::now_v7().to_string(),
            None, // project_id (new parameter)
            Some("task-001".to_string()),
            "user-001".to_string(),
            "".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            "test".to_string(),
            None,
            empty_file_meta.clone(),
            None,
            None, // root_id
            None, // organization_id
            "test-user".to_string(),
        );
        message_dao.insert(ctx.clone(), &msg).await?;
    }
    // task-002: 1 条消息
    let msg = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-002".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "test".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg).await?;

    let count = message_dao
        .count_by_task_id(ctx.clone(), "task-001")
        .await?;
    assert_eq!(count, 3);
    let count = message_dao
        .count_by_task_id(ctx.clone(), "task-002")
        .await?;
    assert_eq!(count, 1);
    let count = message_dao
        .count_by_task_id(ctx.clone(), "task-not-exists")
        .await?;
    assert_eq!(count, 0);

    Ok(())
}

/// 测试删除消息（软删除，Recalled 状态）
#[sqlx::test(migrations = "./migrations")]
async fn test_delete_message(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    let msg_to_delete = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-delete".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "要删除的消息".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg_to_delete).await?;

    // 删除前能找到
    let found = message_dao
        .find_by_id(ctx.clone(), msg_to_delete.id.as_str())
        .await?;
    assert!(found.is_some());

    // 删除（软删除，status 设为 0）
    let result = message_dao
        .delete(ctx.clone(), msg_to_delete.id.as_str())
        .await;
    assert!(result.is_ok());

    // 删除后找不到（已过滤）
    let found = message_dao
        .find_by_id(ctx.clone(), msg_to_delete.id.as_str())
        .await?;
    assert!(found.is_none());

    Ok(())
}

/// 测试批量删除任务下所有消息（软删除）
#[sqlx::test(migrations = "./migrations")]
async fn test_delete_by_task_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    // 插入 3 条消息到 task-001
    for i in 0..3 {
        let msg = MessagePo::new(
            Uuid::now_v7().to_string(),
            None, // project_id (new parameter)
            Some("task-001".to_string()),
            "user-001".to_string(),
            "".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            format!("消息{}", i),
            None,
            empty_file_meta.clone(),
            None,
            None, // root_id
            None, // organization_id
            "test-user".to_string(),
        );
        message_dao.insert(ctx.clone(), &msg).await?;
    }

    // 删除前计数 3
    let count = message_dao
        .count_by_task_id(ctx.clone(), "task-001")
        .await?;
    assert_eq!(count, 3);

    // 批量软删除
    let result = message_dao.delete_by_task_id(ctx.clone(), "task-001").await;
    assert!(result.is_ok());

    // 删除后计数 0（全部已撤回，过滤掉）
    let count = message_dao
        .count_by_task_id(ctx.clone(), "task-001")
        .await?;
    assert_eq!(count, 0);

    Ok(())
}

/// 测试更新消息状态
#[sqlx::test(migrations = "./migrations")]
async fn test_update_status(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    let msg = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "测试消息".to_string(),
        None,
        empty_file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &msg).await?;

    // 更新状态为 Processed
    let result = message_dao
        .update_status(ctx.clone(), msg.id.as_str(), MessageStatus::Processed)
        .await;
    assert!(result.is_ok());

    let found = message_dao
        .find_by_id(ctx.clone(), msg.id.as_str())
        .await?
        .unwrap();
    assert_eq!(found.status, MessageStatus::Processed);

    Ok(())
}

/// 批量状态更新：一条 SQL 覆盖多个 ID，空集合直接返回 0
#[sqlx::test(migrations = "./migrations")]
async fn test_update_status_batch(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let mut ids = Vec::new();
    for content in ["批量消息 1", "批量消息 2"] {
        let msg = MessagePo::new(
            Uuid::now_v7().to_string(),
            None,
            Some("task-batch".to_string()),
            "user-001".to_string(),
            "".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            content.to_string(),
            None,
            FileMeta::new("".to_string(), "".to_string(), 0),
            None,
            None,
            None,
            "test-user".to_string(),
        );
        message_dao.insert(ctx.clone(), &msg).await?;
        ids.push(msg.id);
    }

    let updated = message_dao
        .update_status_batch(ctx.clone(), &ids, MessageStatus::Processed)
        .await?;
    assert_eq!(updated, 2);

    for id in &ids {
        let found = message_dao.find_by_id(ctx.clone(), id).await?.unwrap();
        assert_eq!(found.status, MessageStatus::Processed);
    }

    // 空集合不产生 SQL，直接返回 0
    assert_eq!(
        message_dao
            .update_status_batch(ctx.clone(), &[], MessageStatus::Processed)
            .await?,
        0
    );

    Ok(())
}

/// thread_id 兼容过滤：只排除「两端都有且不等」，NULL 一律放行
#[sqlx::test(migrations = "./migrations")]
async fn test_query_thread_id_compatible_veto(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    for (index, thread_id) in [Some("t1"), Some("t2"), None].iter().enumerate() {
        let mut msg = MessagePo::new(
            Uuid::now_v7().to_string(),
            None,
            None,
            "user-001".to_string(),
            "".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            format!("线程消息 {index}"),
            None,
            FileMeta::new("".to_string(), "".to_string(), 0),
            None,
            None,
            None,
            "test-user".to_string(),
        );
        msg.thread_id = thread_id.map(str::to_string);
        message_dao.insert(ctx.clone(), &msg).await?;
    }

    let rows = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                thread_id_compatible: Some("t1".to_string()),
                ..Default::default()
            },
        )
        .await?;

    assert_eq!(rows.len(), 2, "应保留同线程与无线程消息");
    assert!(
        rows.iter()
            .all(|m| m.thread_id.as_deref() == Some("t1") || m.thread_id.is_none()),
        "异线程消息必须被 SQL 排除"
    );

    Ok(())
}

/// 测试图片消息带元数据
#[sqlx::test(migrations = "./migrations")]
async fn test_image_message_with_metadata(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 图片消息，content 存文件路径，file_meta 存宽高等信息
    let file_meta = FileMeta::new(
        "20260410/abc123.png".to_string(),
        "image/png".to_string(),
        1024000,
    );

    let msg_image = MessagePo::new(
        Uuid::now_v7().to_string(),
        None, // project_id (new parameter)
        Some("task-001".to_string()),
        "user-001".to_string(),
        "".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Image,
        "20260410/abc123.png".to_string(),
        Some(FileType::Image),
        file_meta,
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );

    message_dao.insert(ctx.clone(), &msg_image).await?;
    let found = message_dao
        .find_by_id(ctx.clone(), msg_image.id.as_str())
        .await?
        .unwrap();

    assert_eq!(found.message_type, MessageType::Image);
    assert_eq!(found.content, "20260410/abc123.png".to_string());
    assert_eq!(found.file_type, Some(FileType::Image));
    assert_eq!(found.file_meta.0.file_path, "20260410/abc123.png");
    assert_eq!(found.file_meta.0.mime_type, "image/png");
    assert_eq!(found.file_meta.0.file_size, 1024000);

    Ok(())
}

/// 测试按状态列表查询（用于事件总线恢复）
#[sqlx::test(migrations = "./migrations")]
async fn test_list_by_status(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let empty_file_meta = FileMeta::new("".to_string(), "".to_string(), 0);

    // 插入不同状态的消息
    let mut ids = Vec::new();
    for (status, _) in [
        (MessageStatus::Pending, "pending"),
        (MessageStatus::Processing, "processing"),
        (MessageStatus::Processed, "processed"),
    ] {
        let msg = MessagePo::new(
            Uuid::now_v7().to_string(),
            None, // project_id (new parameter)
            Some("task-001".to_string()),
            "user-001".to_string(),
            "".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            "test".to_string(),
            None,
            empty_file_meta.clone(),
            None,
            None, // root_id
            None, // organization_id
            "test-user".to_string(),
        );
        message_dao.insert(ctx.clone(), &msg).await?;
        // 更新状态
        message_dao
            .update_status(ctx.clone(), msg.id.as_str(), status)
            .await?;
        ids.push(msg.id);
    }

    // 查询 Pending + Processing
    let list = message_dao
        .list_by_status(
            ctx.clone(),
            vec![MessageStatus::Pending, MessageStatus::Processing],
            None,
        )
        .await?;
    // 应该找到 2 条
    assert_eq!(list.len(), 2);

    Ok(())
}
/// 测试创建工具调用请求消息
#[sqlx::test(migrations = "./migrations")]
async fn test_create_tool_call_request(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 创建工具调用请求
    let args = serde_json::json!({
        "query": "搜索关键词",
        "limit": 10
    });

    let req = ToolCallMessage::new_request(
        "test-request-001".to_string(),
        "tool-search-web".to_string(),
        "Search Web".to_string(),
        Some("project-001".to_string()),
        Some("task-001".to_string()),
        "agent-001".to_string(),      // from_id (发起调用的 Agent)
        "executor-agent".to_string(), // to_id (执行工具的 Agent)
        None,
        args.clone(),
    );

    let message = message_dao
        .create_tool_call_request(ctx.clone(), req)
        .await?;

    // 查询验证
    let found = message_dao
        .find_by_id(ctx.clone(), message.id.as_str())
        .await?;
    assert!(found.is_some());
    let found = found.unwrap();

    // 验证字段
    assert_eq!(found.project_id, Some("project-001".to_string()));
    assert_eq!(found.task_id, Some("task-001".to_string()));
    assert_eq!(found.from_id, "agent-001".to_string());
    assert_eq!(found.to_id, "executor-agent".to_string());
    assert_eq!(found.from_role, MessageRole::Agent);
    assert_eq!(found.message_type, MessageType::ToolCallRequest);
    assert_eq!(found.status, MessageStatus::Pending); // 默认 Pending

    // 验证 content 反序列化后得到正确的 ToolCallMessage
    let parsed: ToolCallMessage = serde_json::from_str(&found.content)?;
    assert_eq!(parsed.args, Some(args));
    assert_eq!(parsed.tool_id, "tool-search-web");
    assert_eq!(parsed.tool_name, "Search Web");
    assert_eq!(parsed.project_id, Some("project-001".to_string()));
    assert_eq!(parsed.task_id, Some("task-001".to_string()));

    Ok(())
}

/// 测试创建工具调用结果消息
#[sqlx::test(migrations = "./migrations")]
async fn test_create_tool_call_result(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 1. 先创建一个工具调用请求（结果需要关联它）
    let args = serde_json::json!({"query": "test"});

    let request_msg = ToolCallMessage::new_request(
        "test-request-001".to_string(),
        "tool-search".to_string(),
        "Search".to_string(),
        Some("project-001".to_string()),
        Some("task-001".to_string()),
        "agent-001".to_string(),
        "executor-agent".to_string(),
        None,
        args,
    );

    let _request = message_dao
        .create_tool_call_request(ctx.clone(), request_msg.clone())
        .await?;

    // 2. 创建工具调用成功结果
    let result_data = serde_json::json!([
        {"title": "Result 1", "url": "https://example.com"},
        {"title": "Result 2", "url": "https://example.org"},
    ]);

    // 从原始请求创建成功结果，自动继承上下文
    let result_msg = request_msg.new_success_result(result_data.clone(), None);

    let result_msg = message_dao
        .create_tool_call_result(ctx.clone(), result_msg)
        .await?;

    // 3. 查询验证
    let found = message_dao
        .find_by_id(ctx.clone(), result_msg.id.as_str())
        .await?;
    assert!(found.is_some());
    let found = found.unwrap();

    assert_eq!(found.project_id, Some("project-001".to_string()));
    assert_eq!(found.task_id, Some("task-001".to_string()));
    assert_eq!(found.from_id, "executor-agent".to_string());
    assert_eq!(found.to_id, "agent-001".to_string());
    assert_eq!(found.from_role, MessageRole::System);
    assert_eq!(found.message_type, MessageType::ToolCallResult);

    // 解析 content 验证结构
    let parsed: ToolCallMessage = serde_json::from_str(&found.content)?;

    assert_eq!(parsed.request_id, "test-request-001");
    assert_eq!(parsed.tool_id, "tool-search".to_string());
    assert_eq!(parsed.is_success, Some(true));
    assert_eq!(parsed.result, Some(result_data));

    Ok(())
}

/// 测试创建工具调用结果消息（失败情况）
#[sqlx::test(migrations = "./migrations")]
async fn test_create_tool_call_result_failed(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 先创建请求
    let args = serde_json::json!({"path": "/nonexistent"});

    let request_msg = ToolCallMessage::new_request(
        "test-request-002".to_string(),
        "tool-read-file".to_string(),
        "Read File".to_string(),
        None, // project_id
        Some("task-001".to_string()),
        "agent-001".to_string(),
        "executor-agent".to_string(),
        None,
        args,
    );

    let _request = message_dao
        .create_tool_call_request(ctx.clone(), request_msg.clone())
        .await?;

    // 创建失败结果
    let error_result = serde_json::json!({
        "error": "File not found",
        "error_code": "ENOENT"
    });

    // 从原始请求创建失败结果，自动继承上下文
    let result_msg =
        request_msg.new_error_result_with_data(error_result, "File not found".to_string());

    let result_msg = message_dao
        .create_tool_call_result(ctx.clone(), result_msg)
        .await?;

    let found = message_dao
        .find_by_id(ctx.clone(), result_msg.id.as_str())
        .await?;
    let found = found.unwrap();
    // 解析 content 验证结构
    let parsed: ToolCallMessage = serde_json::from_str(&found.content)?;

    assert_eq!(parsed.request_id, "test-request-002");
    assert_eq!(parsed.is_success, Some(false));

    Ok(())
}

/// 测试按 project_id 查询消息列表
#[sqlx::test(migrations = "./migrations")]
async fn test_list_by_project_id(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 创建多条消息分属不同项目
    // project-1: 3 条消息
    let id1 = Uuid::now_v7().to_string();
    let m1 = MessagePo::new(
        id1,
        Some("project-1".to_string()),
        Some("task-1".to_string()),
        "user-1".to_string(),
        "agent-1".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "Hello project 1".to_string(),
        None,
        FileMeta::default(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &m1).await?;

    let id2 = Uuid::now_v7().to_string();
    let m2 = MessagePo::new(
        id2,
        Some("project-1".to_string()),
        Some("task-1".to_string()),
        "agent-1".to_string(),
        "user-1".to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "Reply to project 1".to_string(),
        None,
        FileMeta::default(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &m2).await?;

    let id3 = Uuid::now_v7().to_string();
    let m3 = MessagePo::new(
        id3,
        Some("project-1".to_string()),
        Some("task-2".to_string()),
        "user-1".to_string(),
        "agent-1".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "Second message in project 1".to_string(),
        None,
        FileMeta::default(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &m3).await?;

    // project-2: 1 条消息
    let id4 = Uuid::now_v7().to_string();
    let m4 = MessagePo::new(
        id4,
        Some("project-2".to_string()),
        Some("task-3".to_string()),
        "user-2".to_string(),
        "agent-2".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "Hello project 2".to_string(),
        None,
        FileMeta::default(),
        None,
        None, // root_id
        None, // organization_id
        "test-user".to_string(),
    );
    message_dao.insert(ctx.clone(), &m4).await?;

    // 查询 project-1 应该返回 3 条
    let list = message_dao
        .list_by_project_id(ctx.clone(), "project-1", None)
        .await?;
    assert_eq!(list.len(), 3);
    // 按创建时间正序排列，最早的在最前面
    assert_eq!(list[0].content, "Hello project 1");
    assert_eq!(list[1].content, "Reply to project 1");
    assert_eq!(list[2].content, "Second message in project 1");

    // 验证所有消息都属于正确的 project_id
    for msg in &list {
        assert_eq!(msg.project_id, Some("project-1".to_string()));
    }

    // 查询 project-2 应该返回 1 条
    let list = message_dao
        .list_by_project_id(ctx.clone(), "project-2", None)
        .await?;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "Hello project 2");

    // 查询 project-3 应该返回空
    let list = message_dao
        .list_by_project_id(ctx.clone(), "project-3", None)
        .await?;
    assert!(list.is_empty());

    // 测试 limit 限制
    let list = message_dao
        .list_by_project_id(ctx.clone(), "project-1", Some(2))
        .await?;
    assert_eq!(list.len(), 2);

    Ok(())
}

// ==================== FTS5 触发器同步测试 ====================
// 注意：trigram 分词器对 CJK 字符基于三字符子串匹配，MATCH 搜索使用英文关键词验证。
// 中文内容同步通过直接 SELECT FTS 表验证。
// 注意：Message DAO 的 delete() 是软删除（UPDATE status），不会触发 AFTER DELETE 触发器。
// UPDATE/DELETE 触发器测试使用原始 SQL 直接操作主表。

/// 测试 messages AFTER INSERT 触发器同步到 messages_fts
#[sqlx::test]
async fn test_message_fts5_trigger_insert_sync(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool.clone());

    let msg = create_test_message(
        "task-fts-ins",
        "user-fts",
        "Rust ownership system memory safety",
    );

    message_dao.insert(ctx, &msg).await?;

    // 1. FTS 表应该有 1 条记录
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "INSERT 后 FTS 表应有 1 条记录");

    // 2. 直接查询 FTS 表验证内容同步
    let row = sqlx::query("SELECT rowid, content FROM messages_fts")
        .fetch_one(&pool)
        .await
        .unwrap();
    let content: String = row.get("content");
    let rowid: i64 = row.get("rowid");
    assert!(content.contains("Rust"));
    assert!(content.contains("memory safety"));
    assert!(rowid > 0);

    // 3. 通过 content MATCH 搜索英文关键词
    let match_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE content MATCH ?")
            .bind("rust")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(match_count, 1, "content MATCH rust 应命中");

    let match_count2: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE content MATCH ?")
            .bind("ownership")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(match_count2, 1, "content MATCH ownership 应命中");

    Ok(())
}

/// 测试 messages AFTER UPDATE 触发器同步到 messages_fts（先删旧条目再插新条目）
#[sqlx::test]
async fn test_message_fts5_trigger_update_sync(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool.clone());

    let msg = create_test_message(
        "task-fts-upd",
        "user-fts",
        "Rust programming language guide",
    );
    let msg_id = msg.id.clone();
    message_dao.insert(ctx, &msg).await?;

    // 确认初始 FTS 已有 1 条记录，且 rust 可搜到
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, 1);

    // 用原始 SQL 更新 content：Rust -> Python（AFTER UPDATE 触发器先删旧 FTS 条目再插新条目）
    // Message DAO 没有 update content 的方法，直接用 SQL
    sqlx::query("UPDATE messages SET content = ? WHERE id = ?")
        .bind("Python programming language guide")
        .bind(&msg_id)
        .execute(&pool)
        .await
        .unwrap();

    // FTS 表仍应只有 1 条记录（update 触发器先删后插，不是新增）
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "UPDATE 后 FTS 表仍应只有 1 条记录");

    // 新关键词 python 应能搜到
    let new_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE content MATCH ?")
            .bind("python")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(new_count, 1, "更新后应能搜到新关键词 python");

    // 旧关键词 rust 应搜不到（旧 FTS 条目已被触发器删除）
    let old_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE content MATCH ?")
            .bind("rust")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_count, 0, "更新后旧关键词 rust 应已从 FTS 移除");

    Ok(())
}

/// 测试 messages AFTER DELETE 触发器同步到 messages_fts
#[sqlx::test]
async fn test_message_fts5_trigger_delete_sync(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool.clone());

    let msg = create_test_message("task-fts-del", "user-fts", "Rust deletable message content");
    let msg_id = msg.id.clone();
    message_dao.insert(ctx, &msg).await?;

    // 确认 FTS 已有 1 条记录
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, 1);

    // 硬删除（注意：DAO 的 delete() 是软删除=UPDATE status，不会触发 AFTER DELETE）
    // 这里用原始 SQL 触发 AFTER DELETE 触发器
    sqlx::query("DELETE FROM messages WHERE id = ?")
        .bind(&msg_id)
        .execute(&pool)
        .await
        .unwrap();

    // FTS 表中对应记录应已被触发器删除
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after, 0, "硬删除后 FTS 表应为空");

    // MATCH 搜索应搜不到
    let search: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE content MATCH ?")
        .bind("rust")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(search, 0, "删除后 MATCH 搜索应无结果");

    Ok(())
}

/// 默认会话哨兵值：只返回 `project_id IS NULL` 的消息，`None` 仍表示「不过滤」
///
/// 这是「`None` 既表示不过滤、又被前端当作默认对话」这一语义重载的回归测试：
/// 哨兵必须能被 DAO 翻译成 `IS NULL`，且绝不能退化成等值匹配 `'__default__'`。
#[sqlx::test(migrations = "./migrations")]
async fn test_default_conversation_sentinel_project_filter(pool: SqlitePool) -> Result<()> {
    use common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID;

    let (message_dao, ctx) = init_test_env(pool);

    let make = |project_id: Option<&str>, content: &str| {
        MessagePo::new(
            Uuid::now_v7().to_string(),
            project_id.map(|s| s.to_string()),
            None,
            "user-1".to_string(),
            "agent-1".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            content.to_string(),
            None,
            FileMeta::default(),
            None,
            None, // root_id
            None, // organization_id
            "test-user".to_string(),
        )
    };

    // 默认会话 2 条（project_id = NULL）+ 项目会话 1 条
    message_dao
        .insert(ctx.clone(), &make(None, "default 1"))
        .await?;
    message_dao
        .insert(ctx.clone(), &make(None, "default 2"))
        .await?;
    message_dao
        .insert(
            ctx.clone(),
            &make(Some("0192f3a1-7c4e-7000-8a2b-0d1e2f3a4b5c"), "in project"),
        )
        .await?;

    // 哨兵 → 只要默认会话
    let only_default = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                project_id: Some(DEFAULT_CONVERSATION_PROJECT_ID.to_string()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        only_default.len(),
        2,
        "哨兵应只返回 project_id IS NULL 的消息"
    );
    assert!(
        only_default.iter().all(|m| m.project_id.is_none()),
        "哨兵结果中不应出现带 project_id 的消息"
    );

    // count 走同一套过滤条件，也必须一致
    let count = message_dao
        .count(
            ctx.clone(),
            MessageQuery {
                project_id: Some(DEFAULT_CONVERSATION_PROJECT_ID.to_string()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(count, 2, "count 也必须翻译成 IS NULL");

    // None → 不过滤，全部 3 条
    let all = message_dao
        .query(ctx.clone(), MessageQuery::default())
        .await?;
    assert_eq!(all.len(), 3, "None 表示不过滤，应返回全部消息");

    Ok(())
}

/// 时间窗口（`created_after` / `created_before`）必须在 SQL 层过滤。
///
/// 回归点：此前这两个游标只在 handler 内存里筛，于是只能「超量取 `limit + 100` 条再筛」——
/// `limit` 因此失真（返回条数远大于 `limit`），且被筛掉的行数超过缓冲量时会静默截断。
#[sqlx::test(migrations = "./migrations")]
async fn test_query_time_window_pushes_down_to_sql(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 5 条消息，created_at = 1000..1004
    for i in 0..5i64 {
        let mut msg = create_test_message("task-time-1", "user-time", &format!("msg-{i}"));
        msg.created_at = 1000 + i;
        msg.updated_at = 1000 + i;
        message_dao.insert(ctx.clone(), &msg).await?;
    }

    // 轮询：after=1001 + ASC + limit=2 → 恰好 2 条（limit 精确生效，不是 limit + 100）
    let polled = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                created_after: Some(1001),
                order_by: Some("created_at ASC".to_string()),
                limit: Some(2),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        polled.len(),
        2,
        "limit 必须精确生效（旧实现会返回 limit + 100 条）"
    );
    assert_eq!(polled[0].created_at, 1002);
    assert_eq!(polled[1].created_at, 1003);

    // 翻旧页：before=1003 + DESC + limit=2 → 离游标最近的旧页，而不是最老的两条
    let prev_page = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                created_before: Some(1003),
                order_by: Some("created_at DESC".to_string()),
                limit: Some(2),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(prev_page.len(), 2);
    assert_eq!(prev_page[0].created_at, 1002);
    assert_eq!(prev_page[1].created_at, 1001);

    // 两端都是开区间
    let window = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                created_after: Some(1000),
                created_before: Some(1004),
                order_by: Some("created_at ASC".to_string()),
                ..Default::default()
            },
        )
        .await?;
    let stamps: Vec<i64> = window.iter().map(|m| m.created_at).collect();
    assert_eq!(stamps, vec![1001, 1002, 1003], "两端都是开区间（排他）");

    // count 与 query 同口径
    let count = message_dao
        .count(
            ctx.clone(),
            MessageQuery {
                created_after: Some(1001),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(count, 3);

    Ok(())
}

/// 回归：长历史下轮询（`after_timestamp`）必须仍能拉到新消息。
///
/// 旧实现在 `after` 分支用 `ORDER BY created_at ASC` + 无 SQL 时间过滤 ⇒
/// 实际取的是**全表最老的 `limit + 100`(=110) 条**。历史超过 110 条时，这批全都
/// 早于游标，内存过滤后为空 ⇒ **轮询永远拉不到新消息**，且前端 `incoming.is_empty()`
/// 直接静默返回，不报错。
#[sqlx::test(migrations = "./migrations")]
async fn test_poll_after_cursor_survives_long_history(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    // 150 条历史（> 旧的 110 条缓冲），created_at = 1_000_000..1_000_149
    for i in 0..150i64 {
        let mut msg = create_test_message("task-poll-1", "user-poll", &format!("history-{i}"));
        msg.created_at = 1_000_000 + i;
        msg.updated_at = 1_000_000 + i;
        message_dao.insert(ctx.clone(), &msg).await?;
    }

    // 游标指向最新一条 → 没有更新的消息
    let empty = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                created_after: Some(1_000_149),
                order_by: Some("created_at ASC".to_string()),
                limit: Some(20),
                ..Default::default()
            },
        )
        .await?;
    assert!(empty.is_empty(), "游标已在最新一条，不应再返回消息");

    // 游标指向中段 → 取到紧随其后的 20 条，而不是全表最老的一批（旧的静默 bug）
    let page = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                created_after: Some(1_000_099),
                order_by: Some("created_at ASC".to_string()),
                limit: Some(20),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(page.len(), 20);
    assert_eq!(page[0].created_at, 1_000_100);
    assert_eq!(page[19].created_at, 1_000_119);

    Ok(())
}

/// 排除已判定 ID 后能拉到后续消息：收件箱分批拉取的核心保障。
/// 不排除时 limit 会被头部已判定的消息占满，新消息永远进不来。
#[sqlx::test(migrations = "./migrations")]
async fn test_query_exclude_ids_skips_judged(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let mut ids = Vec::new();
    for i in 0..12i64 {
        let mut msg = create_test_message("task-exclude-1", "user-exclude", &format!("msg-{i}"));
        msg.created_at = 2_000_000 + i;
        msg.updated_at = 2_000_000 + i;
        ids.push(msg.id.clone());
        message_dao.insert(ctx.clone(), &msg).await?;
    }

    // 排除前 10 条已判定的 → 应取到后 2 条，而不是被 limit 卡在头部
    let page = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                task_id: Some("task-exclude-1".to_string()),
                exclude_ids: ids[..10].to_vec(),
                order_by: Some("created_at ASC".to_string()),
                limit: Some(10),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(page.len(), 2, "排除已判定后应拉到后续新消息");
    assert_eq!(page[0].id, ids[10]);
    assert_eq!(page[1].id, ids[11]);

    // 空 exclude_ids 不过滤（向后兼容）
    let all = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                task_id: Some("task-exclude-1".to_string()),
                order_by: Some("created_at ASC".to_string()),
                limit: Some(10),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(all.len(), 10);

    Ok(())
}

/// 默认会话按归属用户收窄：同组织其他人的无项目消息不应混入
///
/// `list_messages` 检测到 `__default__` 哨兵时注入 `root_user_id = ctx.uid()`；
/// 这里验证 SQL 下推确实生效（query / count 同口径），且不传该条件时不过滤
/// —— Agent 私聊按 agent 视角看全部消息，不能受归属用户影响。
#[sqlx::test(migrations = "./migrations")]
async fn test_default_conversation_filters_by_root_user_id(pool: SqlitePool) -> Result<()> {
    use common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID;

    let (message_dao, ctx) = init_test_env(pool);

    let make = |root_user_id: &str, from_id: &str, role: MessageRole, content: &str| {
        let mut po = MessagePo::new(
            Uuid::now_v7().to_string(),
            None, // 默认会话：project_id = NULL
            None,
            from_id.to_string(),
            "agent-1".to_string(),
            role,
            MessageRole::Agent,
            MessageType::Text,
            content.to_string(),
            None,
            FileMeta::default(),
            None,
            None, // root_id
            None, // organization_id
            "test-user".to_string(),
        );
        po.root_user_id = root_user_id.to_string();
        po
    };

    // user-1 的 3 条（我发的 / 发给我的 / Agent 间但归属我的）
    // + user-2 的 1 条 + 无归属系统消息 1 条
    for (root, from, role, content) in [
        ("user-1", "user-1", MessageRole::User, "mine"),
        ("user-1", "agent-1", MessageRole::Agent, "to-me"),
        (
            "user-1",
            "agent-2",
            MessageRole::Agent,
            "agent-chain-for-me",
        ),
        ("user-2", "user-2", MessageRole::User, "others"),
        ("", "system", MessageRole::System, "no-owner"),
    ] {
        message_dao
            .insert(ctx.clone(), &make(root, from, role, content))
            .await?;
    }

    let owned_query = MessageQuery {
        project_id: Some(DEFAULT_CONVERSATION_PROJECT_ID.to_string()),
        root_user_id: Some("user-1".to_string()),
        ..Default::default()
    };
    let mine = message_dao.query(ctx.clone(), owned_query.clone()).await?;
    assert_eq!(mine.len(), 3, "默认会话只返回归属当前用户的消息");
    assert!(
        mine.iter().all(|m| m.root_user_id == "user-1"),
        "其他用户 / 无归属的消息不应混入"
    );

    let count = message_dao.count(ctx.clone(), owned_query).await?;
    assert_eq!(count, 3, "count 必须与 query 同口径");

    // 不注入归属条件 → 不过滤（Agent 私聊 / 跨用户视图不受影响）
    let all = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                project_id: Some(DEFAULT_CONVERSATION_PROJECT_ID.to_string()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(all.len(), 5, "不传 root_user_id 时不应收窄");

    Ok(())
}

/// 双向参与者过滤：`from_id IN (...) AND to_id IN (...)`。
///
/// 回归点：工作台 1v1 私聊要在 SQL 层就收窄成「我↔目标 Agent」，
/// 把「别人→Agent」「Agent→别人」「Agent 间横向派发」挡在响应之外，
/// 而不是把全组织消息拉回前端再筛。
#[sqlx::test(migrations = "./migrations")]
async fn test_query_participants_bidirectional_filter(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let make = |from_id: &str, to_id: &str, from_role: MessageRole, content: &str| {
        MessagePo::new(
            Uuid::now_v7().to_string(),
            None,
            None,
            from_id.to_string(),
            to_id.to_string(),
            from_role,
            MessageRole::Agent,
            MessageType::Text,
            content.to_string(),
            None,
            FileMeta::default(),
            None,
            None,
            None,
            "test-user".to_string(),
        )
    };

    // 目标 1v1：u1 ↔ a1（2 条）
    message_dao
        .insert(
            ctx.clone(),
            &make("u1", "a1", MessageRole::User, "我→Agent"),
        )
        .await?;
    message_dao
        .insert(
            ctx.clone(),
            &make("a1", "u1", MessageRole::Agent, "Agent→我"),
        )
        .await?;
    // 干扰项：都不该进 1v1 流
    message_dao
        .insert(
            ctx.clone(),
            &make("u2", "a1", MessageRole::User, "别人→Agent"),
        )
        .await?;
    message_dao
        .insert(
            ctx.clone(),
            &make("a1", "u2", MessageRole::Agent, "Agent→别人"),
        )
        .await?;
    message_dao
        .insert(
            ctx.clone(),
            &make("a2", "a3", MessageRole::Agent, "Agent间横向"),
        )
        .await?;

    let participants = vec!["u1".to_string(), "a1".to_string()];

    let only_pair = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                participants: Some(participants.clone()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(only_pair.len(), 2, "只保留收发双方都在集合内的双向消息");
    assert!(
        only_pair
            .iter()
            .all(|m| (m.from_id == "u1" && m.to_id == "a1")
                || (m.from_id == "a1" && m.to_id == "u1")),
        "结果必须是严格双向对，不得混入旁人消息"
    );

    let count = message_dao
        .count(
            ctx.clone(),
            MessageQuery {
                participants: Some(participants),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(count, 2, "count 必须与 query 同口径");

    // 空 vec = 不过滤
    let all = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                participants: Some(vec![]),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(all.len(), 5, "空参与者列表不应收窄");

    Ok(())
}

/// `chain_root` 槽：`AND (root_id = ? OR id = ?)` 三态（单独 / 与 project Some(p) /
/// 与默认会话哨兵）
/// - `chain_root` 单独给出 ⇒ 只按链拉：同链成员（root_id = chain_root）与链根
///   自身（id = chain_root）都回来，异链接与无链消息不进；
/// - 与 `project_id` 同时给出 ⇒ 链内再按 project 过滤（AND 叠加）。
#[sqlx::test(migrations = "./migrations")]
async fn test_query_chain_root_slot(pool: SqlitePool) -> Result<()> {
    let (message_dao, ctx) = init_test_env(pool);

    let make = |project_id: Option<&str>, root_id: Option<&str>, content: &str| {
        MessagePo::new(
            Uuid::now_v7().to_string(),
            project_id.map(str::to_string),
            None,
            "u1".to_string(),
            "a1".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            content.to_string(),
            None,
            FileMeta::default(),
            None,
            root_id.map(str::to_string),
            None,
            "test-user".to_string(),
        )
    };

    // 链根消息自身（root_id 缺省）→ 以它的 id 作为 chain_root
    let chain_head = make(Some("p1"), None, "链根");
    let chain_root = chain_head.id.clone();
    // 同链成员：root_id 指向链根
    let chain_child = make(Some("p1"), Some(chain_root.as_str()), "同链");
    // 异链（root 指向别人）
    let other_chain = make(Some("p1"), Some("other-root"), "异链");
    // 同链但异 project
    let other_project = make(Some("p2"), Some(chain_root.as_str()), "异项目");
    let no_chain = make(None, None, "无链");

    for m in [
        &chain_head,
        &chain_child,
        &other_chain,
        &other_project,
        &no_chain,
    ] {
        message_dao.insert(ctx.clone(), m).await?;
    }

    // ① chain_root 单独：同链 + 链根自身（异链 / 无链不进）
    let only_chain = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                chain_root: Some(chain_root.clone()),
                ..Default::default()
            },
        )
        .await?;
    let ids: Vec<&str> = only_chain.iter().map(|m| m.id.as_str()).collect();
    assert!(
        ids.contains(&chain_head.id.as_str()) && ids.contains(&chain_child.id.as_str()),
        "链根自身（id = chain_root 或 root_id 为空）必须被 (root_id = ? OR id = ?) 带回来"
    );
    assert!(!ids.contains(&other_chain.id.as_str()), "异链不得进入");
    assert!(!ids.contains(&no_chain.id.as_str()), "无链消息不得进入");
    // 上面 chain_head 的 root_id 是 None（不是 chain_root），只能靠 id = chain_root 命中
    assert_eq!(
        ids.len(),
        3,
        "链根自身 + 同链成员 + 同链异项目（无 project 过滤）"
    );

    // ② chain_root + project_id：链内再按 project 过滤
    let with_project = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                chain_root: Some(chain_root.clone()),
                project_id: Some("p1".to_string()),
                ..Default::default()
            },
        )
        .await?;
    let ids: Vec<&str> = with_project.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "链内同 project 只剩链根与同链成员");
    assert!(ids.contains(&chain_head.id.as_str()));
    assert!(
        ids.contains(&chain_child.id.as_str()),
        "链内同 project 的同链成员必须被带回来"
    );
    assert!(
        !ids.contains(&other_project.id.as_str()),
        "同链但异 project 的候选必须被 project 过滤掉"
    );

    // ③ chain_root + 默认会话哨兵：project 侧翻 `IS NULL`，只回「同链且无 project」
    let chain_null_project = make(None, Some(chain_root.as_str()), "同链无项目");
    message_dao.insert(ctx.clone(), &chain_null_project).await?;
    let sentinel = common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID.to_string();
    let with_sentinel = message_dao
        .query(
            ctx.clone(),
            MessageQuery {
                chain_root: Some(chain_root.clone()),
                project_id: Some(sentinel),
                ..Default::default()
            },
        )
        .await?;
    let ids: Vec<&str> = with_sentinel.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![chain_null_project.id.as_str()],
        "哨兵与 chain_root 可共存：链内只有 project 为 NULL 的那条回来"
    );

    // ④ count 与 query 同口径
    let count = message_dao
        .count(
            ctx.clone(),
            MessageQuery {
                chain_root: Some(chain_root),
                project_id: Some("p1".to_string()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(count, 2, "count 必须与 query 同口径");

    Ok(())
}
