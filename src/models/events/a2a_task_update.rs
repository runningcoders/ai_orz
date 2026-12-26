use common::api::a2a::A2aPart;

pub const A2A_TASK_ID_TAG_PREFIX: &str = "a2a_task_id:";
pub const A2A_SYNCED_MSG_COUNT_PREFIX: &str = "a2a_synced_msgs:";
pub const A2A_CONTEXT_ID_TAG_PREFIX: &str = "a2a_context_id:";

pub fn extract_a2a_task_id(tags: &[String]) -> Option<String> {
    tags.iter()
        .find(|t| t.starts_with(A2A_TASK_ID_TAG_PREFIX))
        .map(|t| t[A2A_TASK_ID_TAG_PREFIX.len()..].to_string())
}

pub fn make_a2a_task_tag(remote_task_id: &str) -> String {
    format!("{}{}", A2A_TASK_ID_TAG_PREFIX, remote_task_id)
}

pub fn get_synced_msg_count(tags: &[String]) -> usize {
    tags.iter()
        .find(|t| t.starts_with(A2A_SYNCED_MSG_COUNT_PREFIX))
        .and_then(|t| t[A2A_SYNCED_MSG_COUNT_PREFIX.len()..].parse::<usize>().ok())
        .unwrap_or(0)
}

pub fn make_synced_msg_tag(count: usize) -> String {
    format!("{}{}", A2A_SYNCED_MSG_COUNT_PREFIX, count)
}

pub fn extract_a2a_context_id(tags: &[String]) -> Option<String> {
    tags.iter()
        .find(|t| t.starts_with(A2A_CONTEXT_ID_TAG_PREFIX))
        .map(|t| t[A2A_CONTEXT_ID_TAG_PREFIX.len()..].to_string())
        .filter(|s| !s.is_empty())
}

pub fn make_a2a_context_tag(context_id: &str) -> String {
    format!("{}{}", A2A_CONTEXT_ID_TAG_PREFIX, context_id)
}

pub fn extract_text_from_parts(parts: &[A2aPart]) -> String {
    parts
        .iter()
        .filter_map(A2aPart::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// A2A 任务回投用户消息的 `reply_to_id` 锚点（取任务行的 `trigger_message_id`）。
///
/// 远端 Agent 的产出是**本地任务**的执行结果：任务行持久化的 `trigger_message_id`
/// 就是「这条任务诞生于哪条站内消息」，与任务完成 / 待验收通知的 reply 口径同源
/// （同源才继承，不跨源拼）。空串 = 无锚点（管理面直建 / 外部任务）⇒ 按头消息。
pub fn a2a_reply_anchor(trigger_message_id: &str) -> Option<&str> {
    (!trigger_message_id.is_empty()).then_some(trigger_message_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2a_reply_anchor_uses_task_trigger_message() {
        assert_eq!(
            a2a_reply_anchor("msg_trigger_1"),
            Some("msg_trigger_1"),
            "任务行有 trigger_message_id 时，回投消息必须锚回任务诞生的那条消息"
        );
    }

    #[test]
    fn a2a_reply_anchor_empty_trigger_is_head_message() {
        assert_eq!(
            a2a_reply_anchor(""),
            None,
            "空 trigger_message_id = 无来源，按头消息处理（不硬造锚点）"
        );
    }
}
