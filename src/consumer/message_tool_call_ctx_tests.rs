//! `tool_call_request_ctx` 的 trigger 锚点单测。
//!
//! Manual（ToolCallRequest→handle_system_message）这条路径没有 rebuild_context，
//! ContextCarrier 也不携带 trigger，必须显式锚到请求自身。

use super::*;
use crate::models::file::FileMeta;
use crate::models::message::{Message, MessagePo};

/// Manual 工具调用路径的 ctx 必须带 trigger 锚点（= 本条 ToolCallRequest 自身）
///
/// 这条路径由 `handle_system_message` 进来、没有 `rebuild_context`，而
/// `ContextCarrier` 不携带 trigger ⇒ 基底 `ctx.trigger_message_id()` 恒为 None。
/// 不补锚点的话，manual 执行期间衍生出的消息（request_tool_call 里的嵌套调用）
/// 就挂不回这条请求所在的链。
#[tokio::test]
async fn tool_call_request_ctx_anchors_trigger_to_itself() {
    let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("lazy pool");
    let base = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    assert!(
        base.trigger_message_id().is_none(),
        "前提：这条路径的基底 ctx 不带 trigger"
    );

    let tool_call = ToolCallMessage::new_request(
        "req-1".to_string(),
        "tool-mcp-weather".to_string(),
        "weather_lookup".to_string(),
        Some("project-1".to_string()),
        Some("task-1".to_string()),
        "agent-requester".to_string(),
        "system".to_string(),
        None,
        Value::Null,
    );
    let message = Message::from_po(MessagePo::new(
        "msg-tool-call-1".to_string(),
        Some("project-1".to_string()),
        Some("task-1".to_string()),
        "agent-requester".to_string(),
        "system".to_string(),
        MessageRole::Agent,
        MessageRole::System,
        MessageType::ToolCallRequest,
        "{}".to_string(),
        None,
        FileMeta::default(),
        None,
        Some("root-1".to_string()),
        None,
        "agent-requester".to_string(),
    ));

    let ctx = tool_call_request_ctx(&base, &message, &tool_call);
    assert_eq!(
        ctx.trigger_message_id().map(String::as_str),
        Some("msg-tool-call-1"),
        "trigger 必须锚到这条 ToolCallRequest 自身"
    );
    assert_eq!(ctx.agent_id().map(String::as_str), Some("agent-requester"));
    assert_eq!(ctx.caller_role(), MessageRole::Agent);
    assert_eq!(ctx.project_id().map(String::as_str), Some("project-1"));
    assert_eq!(ctx.task_id().map(String::as_str), Some("task-1"));
}
