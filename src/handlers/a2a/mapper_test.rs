//! mapper 单元测试

use super::mapper::*;
use common::api::a2a::{A2aMessage, A2aMessageRole, A2aPart, A2aTaskState};
use common::enums::{MessageRole, MessageType, ProjectStatus};

use crate::models::file::FileMeta;
use crate::models::message::Message;

#[test]
fn project_status_deleted_maps_to_failed() {
    let state = project_status_to_a2a_state(ProjectStatus::Deleted);
    assert!(matches!(state, A2aTaskState::Failed));
}

#[test]
fn project_status_in_progress_maps_to_working() {
    let state = project_status_to_a2a_state(ProjectStatus::InProgress);
    assert!(matches!(state, A2aTaskState::Working));
}

#[test]
fn project_status_completed_maps_to_completed() {
    let state = project_status_to_a2a_state(ProjectStatus::Completed);
    assert!(matches!(state, A2aTaskState::Completed));
}

#[test]
fn project_status_archived_maps_to_canceled() {
    let state = project_status_to_a2a_state(ProjectStatus::Archived);
    assert!(matches!(state, A2aTaskState::Canceled));
}

fn make_a2a_message(parts: Vec<A2aPart>) -> A2aMessage {
    A2aMessage {
        message_id: "msg-1".to_string(),
        role: A2aMessageRole::User,
        parts,
        context_id: None,
        task_id: None,
        metadata: None,
        extensions: vec![],
        reference_task_ids: vec![],
    }
}

#[test]
fn extract_text_from_single_text_part() {
    let msg = make_a2a_message(vec![A2aPart::text("你好")]);
    assert_eq!(extract_text_from_a2a_message(&msg), "你好");
}

#[test]
fn extract_text_from_multiple_text_parts() {
    let msg = make_a2a_message(vec![A2aPart::text("第一行"), A2aPart::text("第二行")]);
    assert_eq!(extract_text_from_a2a_message(&msg), "第一行\n第二行");
}

#[test]
fn extract_text_ignores_non_text_parts() {
    let msg = make_a2a_message(vec![
        A2aPart::text("文本"),
        A2aPart::data(serde_json::json!({"key": "value"})),
    ]);
    assert_eq!(extract_text_from_a2a_message(&msg), "文本");
}

/// 构造测试用 Message（使用 new_with_context 构造函数）
fn make_test_message(from_role: MessageRole, content: &str) -> Message {
    Message::new_with_context(
        format!("msg-{}", uuid::Uuid::now_v7()),
        None,                     // project_id
        None,                     // task_id
        "test-user".to_string(),  // from_id
        "test-agent".to_string(), // to_id
        from_role,                // from_role
        MessageRole::Agent,       // to_role
        MessageType::Text,        // message_type
        content.to_string(),      // content
        None,                     // file_type
        FileMeta::default(),      // file_meta
        None,                     // reply_to_id
        None,                     // root_id
        None,                     // organization_id
        "test-user".to_string(),  // created_by
    )
}

#[test]
fn user_message_maps_to_user_role() {
    let msg = make_test_message(MessageRole::User, "用户消息");
    let a2a_msg = message_to_a2a(&msg, "task-1");
    assert_eq!(a2a_msg.role, A2aMessageRole::User);
    assert_eq!(a2a_msg.task_id, Some("task-1".to_string()));
}

#[test]
fn agent_message_maps_to_agent_role() {
    let msg = make_test_message(MessageRole::Agent, "Agent 回复");
    let a2a_msg = message_to_a2a(&msg, "task-1");
    assert_eq!(a2a_msg.role, A2aMessageRole::Agent);
}

#[test]
fn build_a2a_task_assembles_correctly() {
    let messages = vec![
        make_test_message(MessageRole::User, "问题"),
        make_test_message(MessageRole::Agent, "回答"),
    ];
    let task = build_a2a_task(
        "project-1",
        ProjectStatus::Completed,
        &messages,
        &[],
        Some("context-1".to_string()),
    );
    assert_eq!(task.id, "project-1");
    assert_eq!(task.context_id, Some("context-1".to_string()));
    assert!(matches!(task.status.state, A2aTaskState::Completed));
    assert_eq!(task.history.len(), 2);
    assert_eq!(task.history[0].role, A2aMessageRole::User);
    assert_eq!(task.history[1].role, A2aMessageRole::Agent);
}
