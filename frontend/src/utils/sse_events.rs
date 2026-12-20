//! 消息 SSE 事件的「新消息 vs 增量更新」分流
//!
//! `/messages/sse` 同时承载两类 payload（共用默认 `message` 事件）：
//! - 新消息：`MessageListItem` JSON，无 `sse_kind` 字段；
//! - 增量更新：`MessageUpdateEvent` JSON，`sse_kind = "message_update"`。
//!
//! 前端两个消费点（对话页 / 工作台信息流）在按 `MessageListItem` 解析**之前**先调用
//! [`try_handle_message_update`]：命中更新事件就递增对应 target 的 revision 并返回 true
//! （调用方直接 return），否则返回 false 走原新消息链。这样两个消费点只需各加一行，
//! 且不会把更新事件误当成一条 `content` 为空的怪消息上屏。

use crate::store::message_updates::{MessageUpdates, bump_message_update};
use common::api::SSE_KIND_MESSAGE_UPDATE;

/// 尝试把一条 SSE data 当作「增量更新事件」处理。
///
/// 返回 `true` = 已作为更新事件消费（调用方应跳过新消息解析）；`false` = 不是更新事件。
pub fn try_handle_message_update(data: &str, updates: MessageUpdates) -> bool {
    let Some(target_id) = parse_message_update_target(data) else {
        return false;
    };
    bump_message_update(updates, target_id);
    true
}

/// 纯函数：从 SSE data 解析出增量更新的 `target_id`，非更新事件返回 `None`。
///
/// 单独抽出是为了让判别逻辑可单测：`bump_message_update` 依赖 Dioxus runtime，
/// 直接测 `try_handle_message_update` 需要构造组件作用域，纯函数则无需。
fn parse_message_update_target(data: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(data).ok()?;
    let is_update = value
        .get("sse_kind")
        .and_then(|v| v.as_str())
        .is_some_and(|k| k == SSE_KIND_MESSAGE_UPDATE);
    if !is_update {
        return None;
    }
    let target_id = value.get("target_id")?.as_str()?;
    if target_id.trim().is_empty() {
        return None;
    }
    Some(target_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_update_target_accepts_only_exact_discriminator() {
        let update =
            r#"{"sse_kind":"message_update","target_id":"att_1","kind":"attachment_description"}"#;
        assert_eq!(
            parse_message_update_target(update).as_deref(),
            Some("att_1")
        );

        // 普通新消息（无 sse_kind）与错误判别值都不得误判为更新事件
        assert_eq!(
            parse_message_update_target(r#"{"message_id":"m1","content":"hi"}"#),
            None
        );
        assert_eq!(
            parse_message_update_target(r#"{"sse_kind":"something_else","target_id":"att_1"}"#),
            None
        );
        // 非 JSON 直接返回 None（不 panic）
        assert_eq!(parse_message_update_target("not json"), None);
    }

    #[test]
    fn parse_update_target_rejects_empty_or_non_string_target() {
        assert_eq!(
            parse_message_update_target(r#"{"sse_kind":"message_update"}"#),
            None
        );
        assert_eq!(
            parse_message_update_target(r#"{"sse_kind":"message_update","target_id":"  "}"#),
            None
        );
        assert_eq!(
            parse_message_update_target(r#"{"sse_kind":"message_update","target_id":123}"#),
            None
        );
    }
}
