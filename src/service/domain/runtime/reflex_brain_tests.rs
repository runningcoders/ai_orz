//! 反射协议附件读取护栏。
//!
//! 回归根因（2026-12-06）：`load_game_protocols` 曾用 `Skill::file_content()` 读
//! `game.protocol.json`，但 DAO 扫盘只预读主文件 `skill.md` 的 content，附件
//! content 恒为 None ⇒ 静默跳过 ⇒ 发布出 `bindings={}` 的空协议 ⇒ 规则命中
//! 移动也翻译不出工具调用，游戏永远只能走兜底 Wait。修复是按 `abs_path` 读盘，
//! 这里固化「content=None 的附件仍可读到全文」这一契约。

use super::read_skill_attachment_text;
use crate::models::skill::{GAME_PROTOCOL_FILE, SkillFile};

fn attachment(filename: &str, abs_path: std::path::PathBuf, content: Option<&str>) -> SkillFile {
    SkillFile {
        filename: filename.to_string(),
        file_size: 0,
        content: content.map(str::to_string),
        abs_path,
        is_main: false,
        executable: false,
    }
}

#[tokio::test]
async fn protocol_attachment_reads_from_abs_path_when_content_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(GAME_PROTOCOL_FILE);
    let protocol = r#"{"game_id":"grid","version":1,"bindings":{"game_action_move.up":[{"target":"tool:grid","args":{"op":"act:up"}}]}}"#;
    std::fs::write(&path, protocol).unwrap();

    // 模拟 DAO 扫盘结果：附件 content=None（只有主文件才预读），abs_path 指向磁盘。
    let files = vec![attachment(GAME_PROTOCOL_FILE, path, None)];
    let text = read_skill_attachment_text(&files, GAME_PROTOCOL_FILE)
        .await
        .expect("附件应按 abs_path 读到全文");
    assert_eq!(text.trim(), protocol, "content=None 不该让协议丢失");
}

#[tokio::test]
async fn protocol_attachment_missing_is_reported() {
    let files = vec![attachment(
        "skill.md",
        std::path::PathBuf::from("/tmp/skill.md"),
        None,
    )];
    let err = read_skill_attachment_text(&files, GAME_PROTOCOL_FILE)
        .await
        .expect_err("缺少协议附件应显式报错而不是静默返回空");
    assert!(
        err.contains(GAME_PROTOCOL_FILE),
        "错误应指出缺失的附件名: {err}"
    );
}

#[test]
fn final_recipient_prefers_source_then_owner() {
    use super::FinalRecipient;
    use crate::service::domain::runtime::reflex_guidance::ReflexReplyTarget;
    use common::enums::{MessageRole, MessageType};

    let user = ReflexReplyTarget {
        from_id: "user-1".to_string(),
        from_role: MessageRole::User,
        message_type: MessageType::Text,
        reply_to_id: "msg-1".to_string(),
    };
    assert_eq!(
        FinalRecipient::from_target(&user),
        FinalRecipient::User {
            id: "user-1".to_string(),
            reply_to_id: Some("msg-1".to_string()),
        },
        "有来源且是用户 → 只发给 from"
    );

    let agent = ReflexReplyTarget {
        from_id: "agent-2".to_string(),
        from_role: MessageRole::Agent,
        message_type: MessageType::Text,
        reply_to_id: "msg-2".to_string(),
    };
    assert_eq!(
        FinalRecipient::from_target(&agent),
        FinalRecipient::Agent {
            id: "agent-2".to_string(),
            reply_to_id: "msg-2".to_string(),
        },
        "有来源且是 Agent → 回给该 Agent"
    );

    let system = ReflexReplyTarget {
        from_id: "system".to_string(),
        from_role: MessageRole::System,
        message_type: MessageType::Text,
        reply_to_id: String::new(),
    };
    assert_eq!(
        FinalRecipient::from_target(&system),
        FinalRecipient::None,
        "系统来源不回发"
    );
}

#[test]
fn internal_final_recipient_falls_back_to_request_user() {
    use super::{FinalRecipient, internal_final_recipient};

    assert_eq!(
        internal_final_recipient(Some("task-owner".into()), Some("ctx-user")),
        Some(FinalRecipient::User {
            id: "task-owner".into(),
            reply_to_id: None,
        }),
        "有任务 owner 时优先回 owner"
    );
    assert_eq!(
        internal_final_recipient(None, Some("ctx-user")),
        Some(FinalRecipient::User {
            id: "ctx-user".into(),
            reply_to_id: None,
        }),
        "默认对话无 task → 用发起请求上下文的 user_id 兜底"
    );
    assert_eq!(
        internal_final_recipient(Some("  ".into()), Some("ctx-user")),
        Some(FinalRecipient::User {
            id: "ctx-user".into(),
            reply_to_id: None,
        }),
        "owner 查到空白也算无归属，继续兜底"
    );
    assert_eq!(
        internal_final_recipient(None, None),
        None,
        "两侧都无归属才真的跳过回写"
    );
}
