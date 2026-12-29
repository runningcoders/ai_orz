use super::*;
use crate::models::message::{Message, MessagePo};
use common::enums::MessageRole;

fn user_msg(content: &str) -> Message {
    Message::from_po(MessagePo {
        id: "m1".to_string(),
        from_id: "user-9".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        content: content.to_string(),
        ..Default::default()
    })
}

#[test]
fn sentinel_discards_and_missing_policy_falls_back_to_peer() {
    let discard = resolve_auto_reply_route(&user_msg("NO_REPLY"), "agent-1", "NO_REPLY", None);
    assert!(
        matches!(discard, AutoReplyRoute::Discard { .. }),
        "{discard:?}"
    );

    let peer = resolve_auto_reply_route(&user_msg("hello"), "agent-1", "hello", None);
    assert_eq!(peer, AutoReplyRoute::Peer);
}

/// 端到端：本轮工具产出未写进 final 正文 → 落库前被补到末尾（旧链 append_missing_resource_refs 的等价物）
#[sqlx::test]
async fn reply_sender_backfills_produced_refs_into_persisted_reply(pool: sqlx::SqlitePool) {
    use crate::models::produced_resource::ProducedResource;
    use crate::service::dao::message::MessageQuery;

    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);

    let sender = RuntimeReplySender::new();
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    let to = Message::from_po(MessagePo {
        id: "m1".to_string(),
        from_id: "user-1".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        to_role: MessageRole::Agent,
        content: "hi".to_string(),
        root_user_id: "user-1".to_string(),
        ..Default::default()
    });
    let produced = vec![ProducedResource {
        scheme: "artifact",
        id: "art_1".to_string(),
        name: "报告".to_string(),
    }];

    sender
        .send(&run, &to, "done", &produced)
        .await
        .expect("投递不应报错");

    let sent = crate::service::dal::message::dal()
        .query(
            ctx.clone(),
            MessageQuery {
                reply_to_id: Some("m1".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("回查回复消息");
    assert_eq!(sent.len(), 1, "应落库一条回复");
    let content = sent[0].content();
    assert!(content.starts_with("done"), "{content}");
    assert!(
        content.contains("[报告](artifact:art_1)"),
        "漏写引用应被补上: {content}"
    );
}

/// 反例：正文已引用该产出 → 不重复补；非产出型（produced 空）→ 正文原样
#[sqlx::test]
async fn reply_sender_does_not_duplicate_or_touch_referenced_output(pool: sqlx::SqlitePool) {
    use crate::models::produced_resource::ProducedResource;
    use crate::service::dao::message::MessageQuery;

    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);

    let sender = RuntimeReplySender::new();
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    let to = Message::from_po(MessagePo {
        id: "m2".to_string(),
        from_id: "user-1".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        to_role: MessageRole::Agent,
        content: "hi".to_string(),
        root_user_id: "user-1".to_string(),
        ..Default::default()
    });
    let produced = vec![ProducedResource {
        scheme: "artifact",
        id: "art_2".to_string(),
        name: "报告".to_string(),
    }];
    let content = "已写 [报告](artifact:art_2)";

    sender
        .send(&run, &to, content, &produced)
        .await
        .expect("投递不应报错");

    let sent = crate::service::dal::message::dal()
        .query(
            ctx.clone(),
            MessageQuery {
                reply_to_id: Some("m2".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("回查回复消息");
    assert_eq!(sent.len(), 1);
    let got = sent[0].content();
    assert_eq!(got, content, "已引用不得重复补");
}
