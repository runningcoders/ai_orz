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
