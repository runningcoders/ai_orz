//! tests 单元测试（拆分自 impl.rs）
//!
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use crate::models::events::lark::{
    LarkEventHeader, LarkEventMessage, LarkEventSender, LarkMentionId, LarkMentionIds,
    LarkMessageEventData, LarkSenderId,
};

fn mention(key: &str, open_id: &str, name: &str) -> LarkMention {
    LarkMention {
        key: key.to_string(),
        id: LarkMentionId::Object(LarkMentionIds {
            open_id: open_id.to_string(),
            ..Default::default()
        }),
        name: name.to_string(),
        tenant_key: String::new(),
    }
}

/// 构造最小入站事件（只填 mentions 判定所需字段）
fn message_event(chat_type: &str, mentions: Vec<LarkMention>) -> LarkMessageEvent {
    LarkMessageEvent {
        schema: String::new(),
        header: LarkEventHeader {
            event_id: "evt_1".to_string(),
            event_type: "im.message.receive_v1".to_string(),
            create_time: "0".to_string(),
            token: String::new(),
            app_id: "cli_1".to_string(),
            tenant_key: "tenant_1".to_string(),
        },
        event: LarkMessageEventData {
            sender: LarkEventSender {
                sender_id: LarkSenderId {
                    open_id: "ou_sender".to_string(),
                    user_id: String::new(),
                    union_id: String::new(),
                },
                sender_type: "user".to_string(),
            },
            message: LarkEventMessage {
                message_id: "om_1".to_string(),
                root_id: None,
                parent_id: None,
                thread_id: None,
                create_time: "0".to_string(),
                chat_id: "oc_1".to_string(),
                chat_type: chat_type.to_string(),
                message_type: "text".to_string(),
                content: String::new(),
                mentions,
                extra: None,
            },
        },
    }
}

/// @ 本应用机器人 → 映射为「指向 Agent」
#[test]
fn matches_bot_mention_when_bot_is_mentioned() {
    let bot = Some("ou_bot".to_string());
    let event = message_event("group", vec![mention("@_user_1", "ou_bot", "小助手")]);
    assert!(matches_bot_mention(&event, &bot));
}

/// @ 其他人 → 不算指向 Agent
#[test]
fn does_not_match_when_other_user_is_mentioned() {
    let bot = Some("ou_bot".to_string());
    let event = message_event("group", vec![mention("@_user_1", "ou_user", "同事")]);
    assert!(!matches_bot_mention(&event, &bot));
}

/// 未配置 bot open_id 时无法判定，按放行处理
#[test]
fn passes_when_bot_open_id_missing() {
    let event = message_event("group", Vec::new());
    assert!(matches_bot_mention(&event, &None));
    assert!(matches_bot_mention(&event, &Some(String::new())));
}

// ===== 消息链 task_id 继承 =====

/// 命中消息链 + 父消息带 task_id ⇒ 继承
#[test]
fn inherits_task_id_from_parent_in_chain() {
    assert_eq!(
        resolve_inherited_task_id(true, Some("task-42")),
        Some("task-42".to_string())
    );
}

/// 无消息链（普通消息）⇒ 即使传 task_id 也不猜
#[test]
fn no_task_id_without_message_chain() {
    assert_eq!(resolve_inherited_task_id(false, Some("task-42")), None);
    assert_eq!(resolve_inherited_task_id(false, None), None);
}

/// 有链但父消息无 task_id / 空串 ⇒ 不继承
#[test]
fn no_task_id_when_parent_has_none_or_empty() {
    assert_eq!(resolve_inherited_task_id(true, None), None);
    assert_eq!(resolve_inherited_task_id(true, Some("")), None);
}

// ===== 入站 from_id 三级（会话绑 user → 专属渠道 → 渠道归属者） =====

/// 会话绑 user 有值 + 专属渠道也有 → 取会话绑定的 user
#[test]
fn from_id_bound_user_wins_over_exclusive_channel() {
    assert_eq!(
        resolve_inbound_from_id(Some("user-bound"), Some("user-exclusive"), "user-owner"),
        "user-bound"
    );
}

/// 会话绑 user 为空 → 回退专属渠道（= 改造前第一档）
#[test]
fn from_id_falls_back_to_exclusive_channel() {
    assert_eq!(
        resolve_inbound_from_id(None, Some("user-exclusive"), "user-owner"),
        "user-exclusive"
    );
}

/// 会话绑 user 与专属渠道都为空 → 回退渠道归属者（未绑会话零变化）
#[test]
fn from_id_falls_back_to_channel_owner() {
    assert_eq!(
        resolve_inbound_from_id(None, None, "user-owner"),
        "user-owner"
    );
}

/// 空串按无值处理（三级任意一档为空串都不入选）
#[test]
fn from_id_treats_empty_string_as_none() {
    assert_eq!(
        resolve_inbound_from_id(Some(""), Some("user-exclusive"), "user-owner"),
        "user-exclusive"
    );
    assert_eq!(
        resolve_inbound_from_id(Some(""), Some(""), "user-owner"),
        "user-owner"
    );
    assert_eq!(
        resolve_inbound_from_id(None, Some(""), "user-owner"),
        "user-owner"
    );
}
