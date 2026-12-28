use super::*;
use crate::models::message::{Message, MessagePo};
use common::enums::{MessageRole, MessageType};

fn msg(id: &str, role: MessageRole, from_id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        from_id: from_id.to_string(),
        to_id: "agent-1".to_string(),
        from_role: role,
        ..Default::default()
    })
}

#[test]
fn profile_user_prefers_sender_for_user_and_root_for_agents() {
    assert_eq!(
        resolve_profile_user_id(MessageRole::User, "user-9", Some("root-1")),
        Some("user-9".to_string())
    );
    assert_eq!(
        resolve_profile_user_id(MessageRole::Agent, "agent-a", Some("root-1")),
        Some("root-1".to_string())
    );
    assert_eq!(
        resolve_profile_user_id(MessageRole::System, "cron", None),
        None
    );
}

#[test]
fn owner_user_falls_back_to_sender_only_for_user_messages() {
    let mut user_msg = msg("m1", MessageRole::User, "user-9");
    assert_eq!(resolve_owner_user_id(&user_msg), Some("user-9".to_string()));
    user_msg.po.root_user_id = "root-1".to_string();
    assert_eq!(resolve_owner_user_id(&user_msg), Some("root-1".to_string()));
    let agent_msg = msg("m2", MessageRole::Agent, "agent-a");
    assert_eq!(resolve_owner_user_id(&agent_msg), None);
}

#[test]
fn novelty_marks_tool_results_and_new_participants() {
    let mut seen = HashSet::new();
    let mut text = msg("m1", MessageRole::Agent, "agent-a");
    text.po.message_type = MessageType::Text;
    assert_eq!(classify_chain_novelty(&text, &mut seen), Novelty::None);

    let mut second = msg("m2", MessageRole::Agent, "agent-b");
    second.po.message_type = MessageType::Text;
    assert_eq!(classify_chain_novelty(&second, &mut seen), Novelty::None);

    let mut third = msg("m3", MessageRole::Agent, "agent-c");
    third.po.message_type = MessageType::Text;
    assert_eq!(
        classify_chain_novelty(&third, &mut seen),
        Novelty::NewParticipant
    );

    let mut tool_result = msg("m4", MessageRole::Agent, "agent-a");
    tool_result.po.message_type = MessageType::ToolCallResult;
    assert_eq!(
        classify_chain_novelty(&tool_result, &mut seen),
        Novelty::ToolResult
    );

    let mut task_completed = msg("m5", MessageRole::Agent, "agent-a");
    task_completed.po.message_type = MessageType::TaskCompleted;
    assert_eq!(
        classify_chain_novelty(&task_completed, &mut seen),
        Novelty::None
    );
}

#[test]
fn chain_boundary_is_agent_notify() {
    let mut notify = msg("m1", MessageRole::Agent, "agent-a");
    notify.po.message_type = MessageType::AgentNotify;
    assert!(is_chain_boundary(&notify));
    assert!(!is_chain_boundary(&msg(
        "m2",
        MessageRole::Agent,
        "agent-a"
    )));
    assert_eq!(chain_type_label(MessageType::AgentNotify), "知会");
}
