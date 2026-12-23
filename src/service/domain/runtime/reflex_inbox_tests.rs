//! Reflex 增量收件箱的 DB 级回归测试
//!
//! 覆盖：status 不限（Processed 也能拉到）、来源不限、游标严格推进（含同毫秒 tie-break）、
//! 上下文隔离（只放行显式匹配专注绑定的 project/task，未声明/别的上下文都挡住）。

use super::*;
use crate::models::file::FileMeta;
use crate::models::message::Message;
use crate::pkg::reflex::stream::GuidanceStream;
use common::enums::{MessageStatus, MessageType};
use sqlx::SqlitePool;

fn init(pool: SqlitePool) -> crate::pkg::RequestContext {
    let _ = crate::config::init();
    crate::service::dao::init_all();
    crate::service::dal::init_all();
    crate::service::dal::user::init();
    crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
}

fn make_msg(
    id: &str,
    created_at: i64,
    content: &str,
    from_id: &str,
    project_id: Option<&str>,
    task_id: Option<&str>,
    status: MessageStatus,
) -> Message {
    let mut msg = Message::new_with_context(
        id.to_string(),
        project_id.map(str::to_string),
        task_id.map(str::to_string),
        from_id.to_string(),
        "test-agent".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "test-user".to_string(),
    );
    msg.po.created_at = created_at;
    msg.po.updated_at = created_at;
    msg.po.status = status;
    msg
}

async fn save(ctx: &crate::pkg::RequestContext, msg: &Message) {
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), msg)
        .await
        .expect("save message");
}

/// 已完成（Processed）的消息不再拉取；未消费的照常拉到 + 游标推进
#[sqlx::test]
async fn drain_skips_completed_messages(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();

    let first = make_msg(
        &format!("{tag}-first"),
        1000,
        "首条指导",
        "test-user",
        None,
        None,
        MessageStatus::Pending,
    );
    save(&ctx, &first).await;

    // 一条已完成、两条未消费：只有未消费的应进入本轮旁路
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-done"),
            1001,
            "已完成",
            "test-user",
            None,
            None,
            MessageStatus::Processed,
        ),
    )
    .await;
    for (id, at, content) in [("m1", 1002, "补充一"), ("m2", 1003, "补充二")] {
        save(
            &ctx,
            &make_msg(
                &format!("{tag}-{id}"),
                at,
                content,
                "test-user",
                None,
                None,
                MessageStatus::Pending,
            ),
        )
        .await;
    }

    let stream = std::sync::Arc::new(GuidanceStream::new());
    let inbox = ReflexInbox::new(&first.po, "", "", &stream);
    inbox.seed_cursor(&first.po);

    let batch = inbox.drain(&ctx).await.expect("drain");
    let contents: Vec<&str> = batch.iter().map(|g| g.content.as_str()).collect();
    assert_eq!(contents, vec!["补充一", "补充二"], "首条与已完成的不应注入");
    assert_eq!(batch[0].numbered_text(0), "（补充输入 #1）\n补充一");
    assert_eq!(stream.cursor().0, 1003, "游标推进到最后一条");
}

/// 队列整队取空 + messages 表增量兜底：落库项按 id 补正文、两路按 id 去重。
/// 只取 inline 会让落库项残留队列被 worker 逐条起新轮。
#[sqlx::test]
async fn drain_consumes_whole_queue_with_db_backfill_and_dedup(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let first = make_msg(
        &format!("{tag}-first"),
        1000,
        "首条落库指导",
        "test-user",
        None,
        None,
        MessageStatus::Pending,
    );
    save(&ctx, &first).await;

    let stream = std::sync::Arc::new(GuidanceStream::new());
    stream.push(crate::pkg::reflex::stream::GuidanceItem::inline(
        "策略卡住：请改规则树",
        "",
        "",
    ));
    // 落库项在队列里，但正文从 messages 表按 message_id 补
    stream.push(crate::pkg::reflex::stream::GuidanceItem::from_message(
        first.po.id.clone(),
        "",
        "",
    ));
    stream.push(crate::pkg::reflex::stream::GuidanceItem::inline(
        "退出复盘",
        "",
        "",
    ));

    let inbox = ReflexInbox::for_internal("test-agent", "", "", &stream);
    let batch = inbox.drain(&ctx).await.expect("drain");
    let contents: Vec<&str> = batch.iter().map(|g| g.content.as_str()).collect();
    assert_eq!(
        contents,
        vec!["策略卡住：请改规则树", "首条落库指导", "退出复盘"],
        "队列整队取空：内联 + 落库按入队序注入，落库正文由表补齐"
    );
    assert_eq!(
        contents.iter().filter(|c| **c == "首条落库指导").count(),
        1,
        "队列落库项与表增量指向同一消息，只注入一次"
    );
    assert!(!stream.has_pending(), "队列取空，worker 不再逐条起新轮");
    assert!(
        inbox.drain(&ctx).await.expect("drain again").is_empty(),
        "本轮消费后不应重复注入"
    );
}

/// 再次 drain 幂等：游标之后的都拉过，不应重复
#[sqlx::test]
async fn drain_is_idempotent_across_rounds(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let first = make_msg(
        &format!("{tag}-first"),
        1000,
        "首条",
        "test-user",
        None,
        None,
        MessageStatus::Pending,
    );
    save(&ctx, &first).await;
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-m1"),
            1001,
            "只有一条补充",
            "test-user",
            None,
            None,
            MessageStatus::Pending,
        ),
    )
    .await;

    let stream = std::sync::Arc::new(GuidanceStream::new());
    let inbox = ReflexInbox::new(&first.po, "", "", &stream);
    inbox.seed_cursor(&first.po);

    assert_eq!(inbox.drain(&ctx).await.expect("drain").len(), 1);
    assert!(
        inbox.drain(&ctx).await.expect("drain").is_empty(),
        "第二轮不应重复"
    );
}

/// 上下文隔离：只放行显式匹配专注上下文的指导；别的 project/task、
/// 以及未声明上下文（NULL）的消息都不进专注会话（留在常规通路）
#[sqlx::test]
async fn drain_filters_foreign_and_unspecified_context(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let first = make_msg(
        &format!("{tag}-first"),
        1000,
        "首条",
        "test-user",
        Some("proj-A"),
        Some("task-A"),
        MessageStatus::Pending,
    );
    save(&ctx, &first).await;

    // 不同来源 + 同上下文：放行
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-agent"),
            1001,
            "同上下文 Agent 指导",
            "other-agent",
            Some("proj-A"),
            Some("task-A"),
            MessageStatus::Pending,
        ),
    )
    .await;
    // 别的 project：挡住
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-other-proj"),
            1002,
            "别的 project",
            "test-user",
            Some("proj-B"),
            Some("task-A"),
            MessageStatus::Pending,
        ),
    )
    .await;
    // 同 project 别的 task：挡住
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-other-task"),
            1003,
            "别的 task",
            "test-user",
            Some("proj-A"),
            Some("task-B"),
            MessageStatus::Pending,
        ),
    )
    .await;
    // 未声明上下文（NULL）：不再由绑定兜底，留在常规通路 → 挡住
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-loose"),
            1004,
            "游离消息",
            "test-user",
            None,
            None,
            MessageStatus::Pending,
        ),
    )
    .await;

    let stream = std::sync::Arc::new(GuidanceStream::new());
    let inbox = ReflexInbox::new(&first.po, "proj-A", "task-A", &stream);
    inbox.seed_cursor(&first.po);
    let batch = inbox.drain(&ctx).await.expect("drain");
    let contents: Vec<&str> = batch.iter().map(|g| g.content.as_str()).collect();
    assert_eq!(contents, vec!["同上下文 Agent 指导"]);
}

/// 回归：被上下文隔离挡下的陈旧消息不能把游标卡死，导致后续同会话消息饥饿。
///
/// 旧实现只推进到「过滤后的最后一条」，当一批别的 project 的消息持续占据
/// 单次查询窗口（超过 `REFLEX_DRAIN_LIMIT`）时，游标永远推不过去，之后本会话的
/// 新指导会被这批陈旧行永久挡在窗口外。
#[sqlx::test]
async fn drain_advances_cursor_past_filtered_foreign_messages(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let first = make_msg(
        &format!("{tag}-first"),
        1000,
        "首条",
        "test-user",
        Some("proj-A"),
        Some("task-A"),
        MessageStatus::Pending,
    );
    save(&ctx, &first).await;

    // 超过单次上限（32）的陈旧异上下文消息
    for i in 0..40 {
        save(
            &ctx,
            &make_msg(
                &format!("{tag}-foreign-{i:02}"),
                2000 + i,
                "别的 project",
                "test-user",
                Some("proj-B"),
                Some("task-B"),
                MessageStatus::Pending,
            ),
        )
        .await;
    }
    // 本会话新指导：必须能在若干轮 drain 内被带到
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-target"),
            3000,
            "本会话新指导",
            "test-user",
            Some("proj-A"),
            Some("task-A"),
            MessageStatus::Pending,
        ),
    )
    .await;

    let stream = std::sync::Arc::new(GuidanceStream::new());
    let inbox = ReflexInbox::new(&first.po, "proj-A", "task-A", &stream);
    inbox.seed_cursor(&first.po);

    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.extend(
            inbox
                .drain(&ctx)
                .await
                .expect("drain")
                .into_iter()
                .map(|g| g.content),
        );
    }
    assert_eq!(seen, vec!["本会话新指导"], "游标应越过被过滤的陈旧消息");
}

/// 同毫秒 tie-break：id 更大的才进
#[sqlx::test]
async fn drain_uses_id_tiebreak(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let first = make_msg(
        &format!("{tag}-a"),
        1000,
        "首条",
        "test-user",
        None,
        None,
        MessageStatus::Pending,
    );
    save(&ctx, &first).await;
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-0"),
            1000,
            "不应进",
            "test-user",
            None,
            None,
            MessageStatus::Pending,
        ),
    )
    .await;
    save(
        &ctx,
        &make_msg(
            &format!("{tag}-z"),
            1000,
            "应进",
            "test-user",
            None,
            None,
            MessageStatus::Pending,
        ),
    )
    .await;

    let stream = std::sync::Arc::new(GuidanceStream::new());
    let inbox = ReflexInbox::new(&first.po, "", "", &stream);
    inbox.seed_cursor(&first.po);
    let batch = inbox.drain(&ctx).await.expect("drain");
    let contents: Vec<&str> = batch.iter().map(|g| g.content.as_str()).collect();
    assert_eq!(contents, vec!["应进"]);
}
