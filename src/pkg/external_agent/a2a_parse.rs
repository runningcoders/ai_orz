//! A2A v1.0 响应解析（Artifact 优先，兼容 ROLE_AGENT 历史消息）

use common::api::a2a::{A2aMessage, A2aMessageRole, A2aPart, A2aSendMessageResponse, A2aTask};
use serde_json::Value;

/// 从 A2A v1.0 Task 结果中提取文本内容
pub(crate) fn extract_text_from_task_result(result: &Value) -> Option<String> {
    let task: A2aTask = serde_json::from_value(result.clone()).ok()?;
    let mut texts: Vec<&str> = task
        .artifacts
        .iter()
        .flat_map(|a| a.parts.iter().filter_map(A2aPart::as_text))
        .collect();
    if texts.is_empty() {
        texts = task
            .history
            .iter()
            .filter(|m| m.role == A2aMessageRole::Agent)
            .flat_map(|m| m.parts.iter().filter_map(A2aPart::as_text))
            .collect();
    }
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// 从 SendMessage 的 result 提取文本与 Task（供后续 GetTask 轮询）
pub(crate) fn parse_send_message_result(result: &Value) -> (Option<String>, Option<A2aTask>) {
    if let Ok(resp) = serde_json::from_value::<A2aSendMessageResponse>(result.clone())
        && (resp.task.is_some() || resp.message.is_some())
    {
        if let Some(task) = resp.task {
            let text = serde_json::to_value(&task)
                .ok()
                .and_then(|v| extract_text_from_task_result(&v));
            return (text, Some(task));
        }
        if let Some(msg) = resp.message {
            let text = extract_text_from_message(&msg);
            return ((!text.is_empty()).then_some(text), None);
        }
    }
    if let Ok(task) = serde_json::from_value::<A2aTask>(result.clone()) {
        let text = serde_json::to_value(&task)
            .ok()
            .and_then(|v| extract_text_from_task_result(&v));
        return (text, Some(task));
    }
    if let Ok(msg) = serde_json::from_value::<A2aMessage>(result.clone()) {
        let text = extract_text_from_message(&msg);
        return ((!text.is_empty()).then_some(text), None);
    }
    (None, None)
}

pub(crate) fn extract_text_from_message(msg: &A2aMessage) -> String {
    msg.parts
        .iter()
        .filter_map(A2aPart::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}
