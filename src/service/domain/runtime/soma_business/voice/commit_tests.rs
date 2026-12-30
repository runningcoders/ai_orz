//! 语音提交点（`VoiceTurn` 动作 → `MessageDao::insert` 两条 `Processed`）的用例
//!
//! 覆盖 C3 / C5 的落库侧判据：
//! - 一次发言写 user（turn 全文）+ assistant 两条，**两条都是 `Processed`**；
//! - 链形状：user `root_id = 自身`；assistant `reply_to_id = user.id`、`root_id = user.id`；
//! - 身份字段：`from_id` / `to_id` / `from_role` / `to_role` / `root_user_id` /
//!   `organization_id` / `project_id` / `task_id` / `created_by = "voice"`；
//! - 无 `user_id` / 空 transcript → 不落库（不制造半成品消息）；
//! - 工具产出漏写引用 → 正文末尾补 `[名称](artifact:...)`；
//! - `VoiceTurnEffector::supports` 只吃 `VoiceTurn` 动作。

use super::*;
use crate::models::produced_resource::ProducedResource;
use crate::service::dao::message::{MessageQuery, dao};
use common::enums::MessageRole;

fn voice_turn(transcript: &str, reply: &str) -> OrganismAction {
    OrganismAction::VoiceTurn {
        voice_id: "call-1".to_string(),
        seq: 2,
        transcript: transcript.to_string(),
        reply: reply.to_string(),
        produced: Vec::new(),
    }
}

async fn setup(pool: sqlx::SqlitePool) -> RequestContext {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    crate::pkg::request_context_test_support::new_test_ctx("user-1", pool)
}

async fn fetch(by_id: &str, ctx: &RequestContext) -> crate::models::message::MessagePo {
    let mut rows = dao()
        .query(
            ctx.clone(),
            MessageQuery {
                id: Some(by_id.to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("回查消息");
    assert_eq!(rows.len(), 1, "按 id 应恰查到一条消息: {by_id}");
    rows.remove(0)
}

/// 一次发言 = 两条消息（user 全文 + assistant），**两条直接 Processed**
#[sqlx::test]
async fn voice_turn_commit_writes_user_and_assistant_as_processed(pool: sqlx::SqlitePool) {
    let ctx = setup(pool).await;
    let ctx = ctx
        .to_builder()
        .project_id("proj-1")
        .task_id("task-1")
        .organization_id("org-1")
        .build();
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    let committer = RuntimeVoiceTurnCommitter::new();

    let record = committer
        .commit(&run, &voice_turn("你好，帮我查一下", "查到了，是 42"))
        .await
        .expect("提交不应报错")
        .expect("VoiceTurn 动作应产出记录");

    assert_eq!(record.voice_id, "call-1");
    assert_eq!(record.transcript, "你好，帮我查一下");
    assert_eq!(record.reply, "查到了，是 42");
    let assistant_id = record
        .assistant_message_id
        .clone()
        .expect("应落 assistant 一条");

    let user = fetch(&record.user_message_id, &ctx).await;
    assert_eq!(user.status, MessageStatus::Processed, "user 直接 Processed");
    assert_eq!(user.from_id, "user-1");
    assert_eq!(user.to_id, "agent-1");
    assert_eq!(user.from_role, MessageRole::User);
    assert_eq!(user.to_role, MessageRole::Agent);
    assert_eq!(
        user.content, "你好，帮我查一下",
        "user 承载 turn 全文（段拼接后）"
    );
    assert_eq!(
        user.root_id.as_deref(),
        Some(record.user_message_id.as_str()),
        "新链首条 root_id = 自身 id"
    );
    assert_eq!(user.reply_to_id, None);
    assert_eq!(user.root_user_id, "user-1");
    assert_eq!(user.organization_id.as_deref(), Some("org-1"));
    assert_eq!(user.project_id.as_deref(), Some("proj-1"));
    assert_eq!(user.task_id.as_deref(), Some("task-1"));
    assert_eq!(user.created_by, "voice");

    let assistant = fetch(&assistant_id, &ctx).await;
    assert_eq!(
        assistant.status,
        MessageStatus::Processed,
        "assistant 直接 Processed（不进 Pending 队列）"
    );
    assert_eq!(assistant.from_id, "agent-1");
    assert_eq!(assistant.to_id, "user-1");
    assert_eq!(assistant.from_role, MessageRole::Agent);
    assert_eq!(assistant.to_role, MessageRole::User);
    assert_eq!(assistant.content, "查到了，是 42");
    assert_eq!(
        assistant.reply_to_id.as_deref(),
        Some(record.user_message_id.as_str()),
        "assistant reply_to 指向 user 那条"
    );
    assert_eq!(
        assistant.root_id.as_deref(),
        Some(record.user_message_id.as_str()),
        "assistant 与 user 同链"
    );
    assert_eq!(assistant.root_user_id, "user-1");
    assert_eq!(assistant.project_id.as_deref(), Some("proj-1"));
    assert_eq!(assistant.task_id.as_deref(), Some("task-1"));
    assert_eq!(assistant.created_by, "voice");
}

/// 无 `user_id` 的上下文不落库（说话人身份不能编）
#[sqlx::test]
async fn voice_turn_commit_skips_without_user_id(pool: sqlx::SqlitePool) {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    // 只有 storage、没有 user_id 的上下文
    let storage = crate::pkg::storage::test_support::create_test_storage(pool);
    let ctx = RequestContext::builder()
        .agent_id("agent-1")
        .storage(storage)
        .build();
    assert_eq!(ctx.user_id(), None, "前置：上下文确实没有 user_id");
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());

    let record = RuntimeVoiceTurnCommitter::new()
        .commit(&run, &voice_turn("说了点什么", "答了点什么"))
        .await
        .expect("不应报错");
    assert!(record.is_none(), "没有 user_id 时不落库；得到 {record:?}");

    let all = dao()
        .query(ctx.clone(), MessageQuery::default())
        .await
        .expect("回查消息");
    assert!(all.is_empty(), "一条都不落；实测 {} 条", all.len());
}

/// 空 transcript 不落库（不制造半成品 turn）
#[sqlx::test]
async fn voice_turn_commit_skips_empty_transcript(pool: sqlx::SqlitePool) {
    let ctx = setup(pool).await;
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());

    let record = RuntimeVoiceTurnCommitter::new()
        .commit(&run, &voice_turn("   ", "答复正文"))
        .await
        .expect("不应报错");
    assert!(record.is_none(), "空 transcript 不落库；得到 {record:?}");

    let all = dao()
        .query(ctx.clone(), MessageQuery::default())
        .await
        .expect("回查消息");
    assert!(all.is_empty(), "一条都不落；实测 {} 条", all.len());
}

/// 工具产出漏写引用 → 落库前把 `[名称](artifact:...)` 补到 assistant 正文末尾
#[sqlx::test]
async fn voice_turn_commit_backfills_produced_refs(pool: sqlx::SqlitePool) {
    let ctx = setup(pool).await;
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    let action = OrganismAction::VoiceTurn {
        voice_id: "call-1".to_string(),
        seq: 1,
        transcript: "给我出一份报告".to_string(),
        reply: "报告做好了".to_string(),
        produced: vec![ProducedResource {
            scheme: "artifact",
            id: "art_1".to_string(),
            name: "报告".to_string(),
        }],
    };

    let record = RuntimeVoiceTurnCommitter::new()
        .commit(&run, &action)
        .await
        .expect("提交不应报错")
        .expect("应产出记录");
    let assistant_id = record
        .assistant_message_id
        .clone()
        .expect("应落 assistant 一条");
    let assistant = fetch(&assistant_id, &ctx).await;
    assert!(
        assistant.content.contains("[报告](artifact:art_1)"),
        "漏写引用应被补上: {}",
        assistant.content
    );
    assert_eq!(
        assistant.content, record.reply,
        "记录里的 reply 与落库正文一致"
    );
}

/// 空答复 → 只落 user 一条（assistant 缺席，不写空消息）
#[sqlx::test]
async fn voice_turn_commit_without_reply_only_writes_user(pool: sqlx::SqlitePool) {
    let ctx = setup(pool).await;
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());

    let record = RuntimeVoiceTurnCommitter::new()
        .commit(&run, &voice_turn("只有用户说话", ""))
        .await
        .expect("提交不应报错")
        .expect("应产出记录");
    assert!(
        record.assistant_message_id.is_none(),
        "空答复不落 assistant"
    );

    let all = dao()
        .query(ctx.clone(), MessageQuery::default())
        .await
        .expect("回查消息");
    assert_eq!(all.len(), 1, "只有 user 一条");
    assert_eq!(all[0].status, MessageStatus::Processed);
}

/// 非 `VoiceTurn` 动作：提交器返回 `None`（不误落任何消息）
#[sqlx::test]
async fn voice_turn_committer_ignores_other_actions(pool: sqlx::SqlitePool) {
    let ctx = setup(pool).await;
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    let other = OrganismAction::ThinkDelta {
        content: "x".to_string(),
        reasoning: String::new(),
    };
    let record = RuntimeVoiceTurnCommitter::new()
        .commit(&run, &other)
        .await
        .expect("不应报错");
    assert!(record.is_none());
}

/// 效应器只吃 `VoiceTurn`（与 `ReplyEffector` / `ThinkOutputEffector` 的职责不重叠）
#[test]
fn voice_turn_effector_supports_only_voice_turn() {
    let effector = VoiceTurnEffector::new(Arc::new(RuntimeVoiceTurnCommitter::new()));
    assert!(effector.supports(&voice_turn("x", "y")));
    assert!(!effector.supports(&OrganismAction::ThinkDelta {
        content: String::new(),
        reasoning: String::new(),
    }));
    assert_eq!(effector.name(), "voice-turn-effector");
}
