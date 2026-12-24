//! tests 单元测试（拆分自 lark.rs）
//!
//! 文件瘦身：原 365 行 → 193 行，测试体 173 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;

const P2P_TEXT_EVENT: &str = r#"{
    "schema": "2.0",
    "header": {
        "event_id": "evt_xxx",
        "event_type": "im.message.receive_v1",
        "create_time": "1700000000000",
        "token": "verify_token_xxx",
        "app_id": "cli_xxx",
        "tenant_key": "tenant_xxx"
    },
    "event": {
        "sender": {
            "sender_id": {
                "open_id": "ou_xxx",
                "user_id": "uid_xxx",
                "union_id": "un_xxx"
            },
            "sender_type": "open_id"
        },
        "message": {
            "message_id": "msg_xxx",
            "create_time": "1700000000000",
            "chat_id": "oc_xxx",
            "chat_type": "p2p",
            "message_type": "text",
            "content": "{\"text\":\"你好\"}"
        }
    }
}"#;

#[test]
fn test_parse_p2p_text_event() {
    let event: LarkMessageEvent = serde_json::from_str(P2P_TEXT_EVENT).unwrap();
    assert_eq!(event.header.event_id, "evt_xxx");
    assert_eq!(event.header.event_type, "im.message.receive_v1");
    assert!(event.is_p2p());
    assert!(event.is_text());
    assert_eq!(event.sender_open_id(), "ou_xxx");
    assert_eq!(event.parse_text(), Some("你好".to_string()));
}

/// 线上实测 payload：应用无 user_id/union_id 权限，飞书下发 `null`（非缺失字段）。
/// 修复前整帧反序列化失败 → 消息静默丢失且不 ACK（服务端持续重推）。
#[test]
fn test_parse_event_with_null_sender_ids() {
    const REAL_NULL_IDS_EVENT: &str = r#"{
        "schema": "2.0",
        "header": {
            "event_id": "962e93e8705d3b0925bc45a62ddcbac2",
            "token": "",
            "create_time": "1791015529231",
            "event_type": "im.message.receive_v1",
            "tenant_key": "2d5565227d0f175d",
            "app_id": "cli_a9402a7268781cb0"
        },
        "event": {
            "message": {
                "chat_id": "oc_eac2088b249e4578c6cd4c4d274a5a87",
                "chat_type": "p2p",
                "content": "{\"text\":\"测试连通性\"}",
                "create_time": "1791015528564",
                "message_id": "om_x100b633fe84b58a0b1faeb76e3bddf7",
                "message_type": "text",
                "update_time": "1791015528564"
            },
            "sender": {
                "sender_id": {
                    "open_id": "ou_a19c91734de4b79c38b618ae5d45c5fc",
                    "union_id": null,
                    "user_id": null
                },
                "sender_type": "user",
                "tenant_key": "2d5565227d0f175d"
            }
        }
    }"#;
    let event: LarkMessageEvent = serde_json::from_str(REAL_NULL_IDS_EVENT).unwrap();
    assert!(event.is_p2p());
    assert!(event.is_text());
    assert_eq!(event.parse_text(), Some("测试连通性".to_string()));
    assert_eq!(
        event.sender_open_id(),
        "ou_a19c91734de4b79c38b618ae5d45c5fc"
    );
    // null → 空串，不 panic 不丢帧
    assert_eq!(event.event.sender.sender_id.user_id, "");
    assert_eq!(event.event.sender.sender_id.union_id, "");
}

#[test]
fn test_group_message_is_not_p2p() {
    let raw = P2P_TEXT_EVENT.replace("\"p2p\"", "\"group\"");
    let event: LarkMessageEvent = serde_json::from_str(&raw).unwrap();
    assert!(!event.is_p2p());
    assert!(event.is_group());
    assert!(event.is_text());
}

/// 话题消息：携带 thread_id（omt_ 前缀），群聊形态，共享话题标识
#[test]
fn test_parse_group_thread_message() {
    const THREAD_EVENT: &str = r#"{
        "schema": "2.0",
        "header": {
            "event_id": "evt_thread",
            "event_type": "im.message.receive_v1",
            "create_time": "1700000000000",
            "token": "verify_token_xxx",
            "app_id": "cli_xxx",
            "tenant_key": "tenant_xxx"
        },
        "event": {
            "sender": {
                "sender_id": { "open_id": "ou_xxx" },
                "sender_type": "open_id"
            },
            "message": {
                "message_id": "om_xxx",
                "root_id": "om_root",
                "parent_id": "om_parent",
                "thread_id": "omt_xxx",
                "create_time": "1700000000000",
                "chat_id": "oc_xxx",
                "chat_type": "group",
                "message_type": "text",
                "content": "{\"text\":\"话题内回复\"}"
            }
        }
    }"#;
    let event: LarkMessageEvent = serde_json::from_str(THREAD_EVENT).unwrap();
    assert!(event.is_group());
    assert!(event.is_text());
    assert_eq!(event.event.message.thread_id.as_deref(), Some("omt_xxx"));
    assert_eq!(event.event.message.parent_id.as_deref(), Some("om_parent"));
    assert_eq!(event.parse_text(), Some("话题内回复".to_string()));
}

/// 群消息 @ 提及：对象形态与字符串形态的 id 都要能解析
///
/// 标准形态携带 open_id/union_id/user_id（无权限时为 null）；
/// 简化形态直接给 open_id 字符串。两种都必须在同一帧内正常反序列化。
#[test]
fn test_parse_mentions_object_and_plain_id() {
    const MENTION_EVENT: &str = r#"{
        "schema": "2.0",
        "header": {
            "event_id": "evt_mention",
            "event_type": "im.message.receive_v1",
            "create_time": "1700000000000",
            "app_id": "cli_xxx"
        },
        "event": {
            "sender": {
                "sender_id": { "open_id": "ou_sender" },
                "sender_type": "open_id"
            },
            "message": {
                "message_id": "om_mention",
                "create_time": "1700000000000",
                "chat_id": "oc_group",
                "chat_type": "group",
                "message_type": "text",
                "content": "{\"text\":\"@_user_1 请 @_user_2 看一下\"}",
                "mentions": [
                    {
                        "key": "@_user_1",
                        "id": {
                            "open_id": "ou_bot_a",
                            "union_id": "on_bot_a",
                            "user_id": "uid_bot_a"
                        },
                        "name": "小助手",
                        "tenant_key": "tenant_xxx"
                    },
                    {
                        "key": "@_user_2",
                        "id": "ou_bot_b",
                        "name": "另一个机器人"
                    },
                    {
                        "key": "@_user_3",
                        "id": {
                            "open_id": "ou_bot_c",
                            "union_id": null,
                            "user_id": null
                        },
                        "name": "无权限机器人"
                    }
                ]
            }
        }
    }"#;
    let event: LarkMessageEvent = serde_json::from_str(MENTION_EVENT).unwrap();
    let mentions = &event.event.message.mentions;
    assert_eq!(mentions.len(), 3);

    assert_eq!(mentions[0].key, "@_user_1");
    assert_eq!(mentions[0].id.open_id(), "ou_bot_a");
    assert_eq!(mentions[0].id.union_id(), Some("on_bot_a"));
    assert_eq!(mentions[0].id.user_id(), Some("uid_bot_a"));
    assert_eq!(mentions[0].name, "小助手");

    assert_eq!(mentions[1].id.open_id(), "ou_bot_b");
    assert_eq!(mentions[1].id.union_id(), None);
    assert_eq!(mentions[1].id.user_id(), None);

    // null 字段按空串处理，不整帧失败
    assert_eq!(mentions[2].id.open_id(), "ou_bot_c");
    assert_eq!(mentions[2].id.union_id(), None);
}

#[test]
fn test_non_text_event_parse_text_returns_none() {
    let raw = P2P_TEXT_EVENT
        .replace("\"text\"", "\"image\"")
        .replace("{\"text\":\"你好\"}", "{}");
    let event: LarkMessageEvent = serde_json::from_str(&raw).unwrap();
    assert!(!event.is_text());
    assert_eq!(event.parse_text(), None);
}

/// AOP 信封：序列化回环 + Event 语义（kind/id/order_key/created_at）
#[test]
fn test_lark_inbound_event_roundtrip() {
    use crate::pkg::aop::Event;
    let inner: LarkMessageEvent = serde_json::from_str(P2P_TEXT_EVENT).unwrap();
    let aop_event = LarkInboundEvent::new("cli_app", inner);
    assert_eq!(
        aop_event.kind(),
        common::enums::EventTopic::LarkInboundMessage
    );
    // AOP 去重键带 app_id 前缀：不同应用收到同一 event_id 时互不吞事件
    assert_eq!(aop_event.id(), "cli_app:evt_xxx");
    assert_eq!(aop_event.order_key(), "cli_app");
    assert_eq!(aop_event.created_at(), 1700000000000);

    // Value 往返（AOP 队列以 serde_json::Value 传输）
    let value = serde_json::to_value(&aop_event).unwrap();
    let back: LarkInboundEvent = serde_json::from_value(value).unwrap();
    assert_eq!(back.app_id, "cli_app");
    assert_eq!(back.id(), "cli_app:evt_xxx");
    assert_eq!(back.event.header.event_id, "evt_xxx");
    assert_eq!(back.event.parse_text(), Some("你好".to_string()));
}

/// 图片消息：content 只携带 `image_key`，无文本
const P2P_IMAGE_EVENT: &str = r#"{
    "schema": "2.0",
    "header": {
        "event_id": "evt_img",
        "event_type": "im.message.receive_v1",
        "create_time": "1700000000000",
        "app_id": "cli_xxx"
    },
    "event": {
        "sender": {"sender_id": {"open_id": "ou_xxx"}, "sender_type": "open_id"},
        "message": {
            "message_id": "msg_img",
            "create_time": "1700000000000",
            "chat_id": "oc_xxx",
            "chat_type": "p2p",
            "message_type": "image",
            "content": "{\"image_key\":\"img_v3_xxx\"}"
        }
    }
}"#;

#[test]
fn test_parse_image_event() {
    let event: LarkMessageEvent = serde_json::from_str(P2P_IMAGE_EVENT).unwrap();
    assert!(event.is_image());
    assert!(!event.is_text());
    assert_eq!(event.parse_image_key(), Some("img_v3_xxx".to_string()));
    assert_eq!(event.parse_text(), None);
}

/// 非图片消息不得误判为图片，`image_key` 也不应解析出值
#[test]
fn test_text_event_is_not_image() {
    let event: LarkMessageEvent = serde_json::from_str(P2P_TEXT_EVENT).unwrap();
    assert!(!event.is_image());
    assert_eq!(event.parse_image_key(), None);
}

/// 富文本（图文混排）：语言包形态（zh_cn）+ 标题 + text/a/at/img 混合
const P2P_POST_EVENT: &str = r#"{
    "schema": "2.0",
    "header": {
        "event_id": "evt_post",
        "event_type": "im.message.receive_v1",
        "create_time": "1700000000000",
        "app_id": "cli_xxx"
    },
    "event": {
        "sender": {"sender_id": {"open_id": "ou_xxx"}, "sender_type": "open_id"},
        "message": {
            "message_id": "msg_post",
            "create_time": "1700000000000",
            "chat_id": "oc_xxx",
            "chat_type": "p2p",
            "message_type": "post",
            "content": "{\"zh_cn\":{\"title\":\"周报\",\"content\":[[{\"tag\":\"text\",\"text\":\"本周完成\"},{\"tag\":\"at\",\"user_name\":\"张三\",\"user_id\":\"ou_1\"},{\"tag\":\"text\",\"text\":\"的评审\"}],[{\"tag\":\"a\",\"text\":\"需求文档\",\"href\":\"https://example.com/doc\"}],[{\"tag\":\"img\",\"image_key\":\"img_v3_a\"},{\"tag\":\"img\",\"image_key\":\"img_v3_b\"}],[{\"tag\":\"img\",\"image_key\":\"img_v3_a\"}]]}}"
        }
    }
}"#;

#[test]
fn test_parse_post_event_locale_wrapped() {
    let event: LarkMessageEvent = serde_json::from_str(P2P_POST_EVENT).unwrap();
    assert!(event.is_post());
    assert!(!event.is_text());
    assert!(!event.is_image());

    let parsed = event.parse_post().unwrap();
    assert_eq!(parsed.text, "周报\n本周完成@张三的评审\n需求文档");
    // 图片按出现顺序收集并去重；纯图片段落不产生空行
    assert_eq!(parsed.image_keys, vec!["img_v3_a", "img_v3_b"]);
}

/// 富文本：content 直挂（无语言包）+ 无标题 + 纯图片段落
#[test]
fn test_parse_post_event_flat_content() {
    let raw = P2P_POST_EVENT.replace(
        "\"content\": \"{\\\"zh_cn\\\":{\\\"title\\\":\\\"周报\\\",\\\"content\\\":[[{\\\"tag\\\":\\\"text\\\",\\\"text\\\":\\\"本周完成\\\"},{\\\"tag\\\":\\\"at\\\",\\\"user_name\\\":\\\"张三\\\",\\\"user_id\\\":\\\"ou_1\\\"},{\\\"tag\\\":\\\"text\\\",\\\"text\\\":\\\"的评审\\\"}],[{\\\"tag\\\":\\\"a\\\",\\\"text\\\":\\\"需求文档\\\",\\\"href\\\":\\\"https://example.com/doc\\\"}],[{\\\"tag\\\":\\\"img\\\",\\\"image_key\\\":\\\"img_v3_a\\\"},{\\\"tag\\\":\\\"img\\\",\\\"image_key\\\":\\\"img_v3_b\\\"}],[{\\\"tag\\\":\\\"img\\\",\\\"image_key\\\":\\\"img_v3_a\\\"}]]}}\"",
        "\"content\": \"{\\\"title\\\":\\\"\\\",\\\"content\\\":[[{\\\"tag\\\":\\\"img\\\",\\\"image_key\\\":\\\"img_v3_c\\\"}]]}\"",
    );
    let event: LarkMessageEvent = serde_json::from_str(&raw).unwrap();
    let parsed = event.parse_post().unwrap();
    assert_eq!(parsed.text, "");
    assert_eq!(parsed.image_keys, vec!["img_v3_c"]);
}

/// 非 post 消息不解析富文本；post 内容非法时返回 None（由适配层降级跳过）
#[test]
fn test_parse_post_only_for_post_type() {
    let text_event: LarkMessageEvent = serde_json::from_str(P2P_TEXT_EVENT).unwrap();
    assert!(!text_event.is_post());
    assert_eq!(text_event.parse_post(), None);

    let raw = P2P_POST_EVENT.replace("\"content\": \"{\\\"zh_cn\\\"", "\"content\": \"not-json");
    let broken: LarkMessageEvent = serde_json::from_str(&raw).unwrap();
    assert!(broken.is_post());
    assert_eq!(broken.parse_post(), None);
}

/// 语音消息：message_type=audio → is_audio()，file_key 从 content 解析
#[test]
fn test_parse_audio_key() {
    let raw = r#"{
        "schema": "2.0",
        "header": {
            "event_id": "evt_audio",
            "event_type": "im.message.receive_v1",
            "create_time": "1700000000000",
            "app_id": "cli_xxx"
        },
        "event": {
            "sender": {"sender_id": {"open_id": "ou_xxx"}, "sender_type": "open_id"},
            "message": {
                "message_id": "msg_audio",
                "create_time": "1700000000000",
                "chat_id": "oc_xxx",
                "chat_type": "p2p",
                "message_type": "audio",
                "content": "{\"file_key\":\"file_v3_audio_1\",\"duration\":3000}"
            }
        }
    }"#;
    let event: LarkMessageEvent = serde_json::from_str(raw).unwrap();
    assert!(event.is_audio());
    assert!(!event.is_image());
    assert_eq!(event.parse_audio_key().as_deref(), Some("file_v3_audio_1"));

    // 非语音消息不解析语音键
    let text_event: LarkMessageEvent = serde_json::from_str(P2P_TEXT_EVENT).unwrap();
    assert!(!text_event.is_audio());
    assert_eq!(text_event.parse_audio_key(), None);

    // file_key 空白 → None（由适配层降级跳过）
    let blank = raw.replace("file_v3_audio_1", "   ");
    let blank_event: LarkMessageEvent = serde_json::from_str(&blank).unwrap();
    assert_eq!(blank_event.parse_audio_key(), None);
}

/// 机器人进群事件：JSON → LarkBotAddedEvent → AOP 信封（id/kind/order_key/created_at）
#[test]
fn test_lark_bot_added_inbound_event_semantics() {
    use crate::pkg::aop::Event;
    const BOT_ADDED_EVENT: &str = r#"{
        "schema": "2.0",
        "header": {
            "event_id": "evt_bot_added",
            "event_type": "im.chat.member.bot.added_v1",
            "create_time": "1700000000123",
            "tenant_key": "tenant_xxx",
            "app_id": "cli_xxx"
        },
        "event": {
            "chat_id": "oc_group_1",
            "operator_id": {"open_id": "ou_op", "user_id": "uid", "union_id": "un"}
        }
    }"#;
    let inner: LarkBotAddedEvent = serde_json::from_str(BOT_ADDED_EVENT).unwrap();
    assert_eq!(inner.header.event_type, "im.chat.member.bot.added_v1");
    assert_eq!(inner.event.chat_id, "oc_group_1");
    assert_eq!(
        inner
            .event
            .operator_id
            .as_ref()
            .and_then(|v| v.get("open_id"))
            .and_then(serde_json::Value::as_str),
        Some("ou_op")
    );

    let aop_event = LarkBotAddedInboundEvent::new("cli_x", inner);
    assert_eq!(aop_event.kind(), common::enums::EventTopic::LarkBotAdded);
    assert_eq!(aop_event.id(), "cli_x:evt_bot_added");
    assert_eq!(aop_event.order_key(), "cli_x");
    assert_eq!(aop_event.created_at(), 1700000000123);

    // Value 往返（AOP 队列以 serde_json::Value 传输）
    let value = serde_json::to_value(&aop_event).unwrap();
    let back: LarkBotAddedInboundEvent = serde_json::from_value(value).unwrap();
    assert_eq!(back.id(), "cli_x:evt_bot_added");
    assert_eq!(back.event.event.chat_id, "oc_group_1");
}
