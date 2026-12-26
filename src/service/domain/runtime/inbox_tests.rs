//! tests 单元测试（拆分自 inbox.rs）
//!
//! 文件瘦身：原 740 行 → 361 行，测试体 380 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use crate::models::file::FileMeta;
use common::enums::{FileType, MessageRole, MessageStatus, MessageType};
use sqlx::types::Json;

fn anchor(
    from_role: MessageRole,
    project_id: Option<&str>,
    task_id: Option<&str>,
    thread_id: Option<&str>,
    message_type: MessageType,
) -> InboxAnchor {
    InboxAnchor {
        agent_id: "agent-1".to_string(),
        from_id: "sender-1".to_string(),
        from_role,
        project_id: project_id.map(str::to_string),
        task_id: task_id.map(str::to_string),
        root_id: None,
        thread_id: thread_id.map(str::to_string),
        message_type,
        created_at: 1000,
        id: "msg-anchor".to_string(),
        content: "帮我看一下登录页为什么打不开".to_string(),
        organization_id: Some("org-1".to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn message(
    id: &str,
    created_at: i64,
    from_id: &str,
    from_role: MessageRole,
    project_id: Option<&str>,
    task_id: Option<&str>,
    thread_id: Option<&str>,
    message_type: MessageType,
    file_type: Option<FileType>,
    content: &str,
) -> Message {
    Message::from_po(crate::models::message::MessagePo {
        id: id.to_string(),
        project_id: project_id.map(str::to_string),
        task_id: task_id.map(str::to_string),
        from_id: from_id.to_string(),
        to_id: "agent-1".to_string(),
        from_role,
        to_role: MessageRole::Agent,
        message_type,
        file_type,
        status: MessageStatus::Pending,
        content: content.to_string(),
        file_meta: Json(FileMeta::default()),
        reply_to_id: None,
        root_id: None,
        external_key: None,
        thread_id: thread_id.map(str::to_string),
        chat_id: None,
        external_mentions: Json(Vec::new()),
        root_user_id: "user-1".to_string(),
        organization_id: Some("org-1".to_string()),
        created_by: "sender-1".to_string(),
        modified_by: "sender-1".to_string(),
        created_at,
        updated_at: created_at,
    })
}

fn default_cursor() -> InboxCursor {
    InboxCursor {
        created_at: 1000,
        id: "msg-anchor".to_string(),
    }
}
/// 把候选消息的 `root_id` 置为指定值（v2 同链判据用）
fn rooted(mut message: Message, root_id: &str) -> Message {
    message.po.root_id = Some(root_id.to_string());
    message
}

/// 把候选消息挂到默认锚点（id = `msg-anchor`）的同一条链上
fn in_anchor_chain(message: Message) -> Message {
    rooted(message, "msg-anchor")
}

/// 带 `root_id` 的锚点（v2 同链判据用）
fn anchor_with_root(
    project_id: Option<&str>,
    task_id: Option<&str>,
    root_id: Option<&str>,
    id: &str,
) -> InboxAnchor {
    let mut anchor = anchor(
        MessageRole::User,
        project_id,
        task_id,
        None,
        MessageType::Text,
    );
    anchor.root_id = root_id.map(str::to_string);
    anchor.id = id.to_string();
    anchor
}
#[test]
fn option_equality_covers_all_contexts() {
    // 默认对话：project/task 皆 None —— 只收「同链」的消息
    // （无链可依：root 缺省且 id 不是锚点自身 ⇒ 拒，v2 由「收」翻为「拒」）
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    assert!(!accepts(
        &a,
        &message(
            "m1",
            1001,
            "sender-1",
            MessageRole::User,
            None,
            None,
            None,
            MessageType::Text,
            None,
            "继续"
        )
    ));
    assert!(!accepts(
        &a,
        &message(
            "m2",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "串味"
        )
    ));

    // 有项目、未挂任务：同链 + 同 project 才收
    // —— m3 是「同 project 但不同链」：v2 由「收」翻为「拒」
    let b = anchor(MessageRole::User, Some("p1"), None, None, MessageType::Text);
    assert!(!accepts(
        &b,
        &message(
            "m3",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "ok"
        )
    ));
    assert!(!accepts(
        &b,
        &message(
            "m4",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            Some("t1"),
            None,
            MessageType::Text,
            None,
            "串任务"
        )
    ));

    // 对照正例：同链 + 同 project ⇒ 收
    let same_chain = rooted(
        message(
            "m5",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "同链补充",
        ),
        "msg-anchor",
    );
    assert!(accepts(&b, &same_chain));
}

#[test]
fn same_sender_any_role_can_merge() {
    for role in [MessageRole::User, MessageRole::Agent, MessageRole::System] {
        let a = anchor(role, None, None, None, MessageType::Text);
        let m = in_anchor_chain(message(
            "m1",
            1001,
            "sender-1",
            role,
            None,
            None,
            None,
            MessageType::Text,
            None,
            "补充",
        ));
        assert!(accepts(&a, &m), "同发送者同角色应允许合并: {role:?}");
    }
    // 发送角色不同即拒绝（即使 from_id 相同）
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    let m = message(
        "m1",
        1001,
        "sender-1",
        MessageRole::Agent,
        None,
        None,
        None,
        MessageType::Text,
        None,
        "不同角色",
    );
    assert!(!accepts(&a, &m));
}

#[test]
fn thread_id_is_veto_only() {
    let a = anchor(
        MessageRole::User,
        None,
        None,
        Some("thread-a"),
        MessageType::Text,
    );
    let same = in_anchor_chain(message(
        "m1",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        Some("thread-a"),
        MessageType::Text,
        None,
        "同话题",
    ));
    let other = in_anchor_chain(message(
        "m2",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        Some("thread-b"),
        MessageType::Text,
        None,
        "异话题",
    ));
    let missing = in_anchor_chain(message(
        "m3",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        None,
        "无话题",
    ));
    assert!(accepts(&a, &same));
    assert!(!accepts(&a, &other));
    assert!(accepts(&a, &missing), "任一端缺失不否决");
}

#[test]
fn whitelist_rejects_non_text_and_attachments() {
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    let tool_call = in_anchor_chain(message(
        "m1",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::ToolCallRequest,
        None,
        "tool",
    ));
    let attachment = in_anchor_chain(message(
        "m2",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        Some(FileType::Image),
        "pic",
    ));
    assert!(!accepts(&a, &tool_call));
    assert!(!accepts(&a, &attachment));
}

#[test]
fn cursor_uses_id_tie_break_and_limits() {
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    let cursor = default_cursor();
    // 与游标同毫秒但 ID 更小 → 不算新消息
    let stale = message(
        "msg-0",
        1000,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        None,
        "旧",
    );
    assert!(!is_after_cursor(&cursor, &stale));
    // ID 更大 → 算新消息
    let fresh = message(
        "msg-z",
        1000,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        None,
        "新",
    );
    assert!(is_after_cursor(&cursor, &fresh));

    let rows: Vec<Message> = (0..7)
        .map(|i| {
            in_anchor_chain(message(
                &format!("m{i}"),
                1001 + i,
                "sender-1",
                MessageRole::User,
                None,
                None,
                None,
                MessageType::Text,
                None,
                &"x".repeat(100),
            ))
        })
        .collect();
    let batch = take_batch(&a, &cursor, rows);
    // 不设条数硬上限：7 条合法候选全收（容量只由批末 token 预算兜住）
    assert_eq!(batch.len(), 7);
    assert_eq!(batch.last().unwrap().id, "m6");
}

#[test]
fn take_batch_keeps_every_accepted_message_without_item_budget_check() {
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    let cursor = default_cursor();
    let rows = vec![
        in_anchor_chain(message(
            "m1",
            1001,
            "sender-1",
            MessageRole::User,
            None,
            None,
            None,
            MessageType::Text,
            None,
            &"x".repeat(1500),
        )),
        // 超长条不再逐条判定预算：判定相关的消息整批放行
        in_anchor_chain(message(
            "m2",
            1002,
            "sender-1",
            MessageRole::User,
            None,
            None,
            None,
            MessageType::Text,
            None,
            &"y".repeat(2500),
        )),
        in_anchor_chain(message(
            "m3",
            1003,
            "sender-1",
            MessageRole::User,
            None,
            None,
            None,
            MessageType::Text,
            None,
            &"z".repeat(400),
        )),
    ];
    // 批次内不按条截断：三条全收，是否超阈值由 collect 在批末判断。
    let batch = take_batch(&a, &cursor, rows);
    let ids: Vec<&str> = batch.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["m1", "m2", "m3"],
        "批次内逐条跳过会让已判定的消息白判，必须整批放行"
    );
    assert_eq!(
        batch
            .iter()
            .map(|i| estimate_tokens(&i.content))
            .sum::<usize>(),
        1100
    );
}

/// 预算未配置 ⇒ 不裁（不猜兜底值）
#[test]
fn unknown_token_budget_keeps_every_message() {
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    let cursor = default_cursor();
    let rows = vec![in_anchor_chain(message(
        "big",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        None,
        &"x".repeat(100_000),
    ))];
    let batch = take_batch(&a, &cursor, rows);
    assert_eq!(batch.len(), 1, "不得因体量跳过");
}

/// 续跑标记只被 PrepareNode 消费一次，避免压缩回环误走追加路径
#[test]
fn resume_append_flag_is_one_shot() {
    let mut state = InboxState::new(anchor(
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
    ));
    assert!(!state.take_resume_append(), "默认不续跑");
    state.mark_resume_append();
    assert!(state.take_resume_append(), "置位后可取走");
    assert!(!state.take_resume_append(), "取走后立即失效");
}

/// 已判定 ID 去重累积：下批据此排除，重复登记不产生重复项
#[test]
fn judged_ids_accumulate_deduped() {
    let mut state = InboxState::new(anchor(
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
    ));
    assert!(state.judged_ids().is_empty());

    state.note_judged(&["m1".to_string(), "m2".to_string(), "m1".to_string()]);
    state.note_judged(&["m2".to_string(), "m3".to_string()]);

    let judged = state.judged_ids();
    assert_eq!(judged.len(), 3, "重复 ID 只记一次");
    assert!(judged.contains("m1"));
    assert!(judged.contains("m2"));
    assert!(judged.contains("m3"));

    // 已判定 ID 与是否被吸收无关：不吸收的候选同样要排除，避免下批重扫
    state.advance(&[]);
    assert_eq!(state.judged_ids().len(), 3, "空批不得清掉已判定记录");
}

/// Text 锚点允许 Mixed + 附件引用的候选（正文仍是同一话题的补充输入），
/// 但无附件的 Mixed / 旁路 file_type 图片仍必须拒绝。
#[test]
fn accepts_mixed_only_with_attachment_refs() {
    let a = anchor(MessageRole::User, None, None, None, MessageType::Text);
    let with_ref = in_anchor_chain(message(
        "m-mixed",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Mixed,
        None,
        "再看 [这张图](attachment:att-1)",
    ));
    let bare_mixed = in_anchor_chain(message(
        "m-bare",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Mixed,
        None,
        "另一种协议类型",
    ));
    assert!(accepts(&a, &with_ref));
    assert!(!accepts(&a, &bare_mixed));
}

/// 吸收批次携带的附件引用跨 pending_turn / revision 消费后仍留在收件箱状态里
#[test]
fn absorbed_attachment_ids_survive_text_consumption() {
    let mut state = InboxState::new(anchor(
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
    ));
    let batch = vec![
        InjectedMessage {
            id: "m1".to_string(),
            created_at: 1001,
            content: "图 1".to_string(),
            attachment_ids: vec!["att-1".to_string()],
        },
        InjectedMessage {
            id: "m2".to_string(),
            created_at: 1002,
            content: "图 2".to_string(),
            attachment_ids: vec!["att-1".to_string(), "att-2".to_string()],
        },
    ];
    state.advance(&batch);
    state.set_pending_turn(batch.clone());
    let _ = state.pending_turn_texts();
    state.clear_pending_turn();
    assert!(state.pending_turn_texts().is_empty());
    assert_eq!(
        state.absorbed_attachment_ids(),
        &["att-1".to_string(), "att-2".to_string()],
        "文本批已消费，但附件引用仍须供视觉装配使用"
    );
}

/// 预算总账：剩余值按「实际用量」扣减，None（无上限）扣减后仍是 None
#[test]
fn budget_ledger_spends_actual_usage_and_keeps_unlimited() {
    let mut state = InboxState::new(anchor(
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
    ));
    assert_eq!(state.remaining_inbox_tokens(), None, "默认无上限");
    state.spend_inbox_tokens(50);
    assert_eq!(
        state.remaining_inbox_tokens(),
        None,
        "无上限扣减后不得突变出上限"
    );

    state.set_remaining_inbox_tokens(Some(120));
    assert_eq!(state.remaining_inbox_tokens(), Some(120));
    state.spend_inbox_tokens(45);
    assert_eq!(state.remaining_inbox_tokens(), Some(75), "剩余 -= 实际用量");
    state.spend_inbox_tokens(100);
    assert_eq!(
        state.remaining_inbox_tokens(),
        Some(0),
        "下限截到 0，不溢出"
    );
    state.spend_inbox_tokens(1);
    assert_eq!(
        state.remaining_inbox_tokens(),
        Some(0),
        "归零后继续扣减不得再往下走"
    );
}

/// A-2：锚点有 task 时严格同 project 同 task —— 同链不豁免
#[test]
fn a2_task_context_stays_strict_and_chain_does_not_exempt() {
    let a = anchor(
        MessageRole::User,
        Some("p1"),
        Some("t1"),
        None,
        MessageType::Text,
    );
    // 同 project 同 task ⇒ 收
    let ok = message(
        "m-ok",
        1001,
        "sender-1",
        MessageRole::User,
        Some("p1"),
        Some("t1"),
        None,
        MessageType::Text,
        None,
        "同任务补充",
    );
    assert!(accepts(&a, &ok));

    // 同 project 但候选无 task ⇒ 拒
    let no_task = message(
        "m-no-task",
        1001,
        "sender-1",
        MessageRole::User,
        Some("p1"),
        None,
        None,
        MessageType::Text,
        None,
        "没挂任务",
    );
    assert!(!accepts(&a, &no_task));

    // 同 project 但不同 task ⇒ 拒
    let other_task = message(
        "m-t2",
        1001,
        "sender-1",
        MessageRole::User,
        Some("p1"),
        Some("t2"),
        None,
        MessageType::Text,
        None,
        "别的任务",
    );
    assert!(!accepts(&a, &other_task));

    // 同链（root 指向链根）但 task 不同 ⇒ 仍拒（同链不豁免）
    let same_chain_t2 = rooted(
        message(
            "m-chain-t2",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            Some("t2"),
            None,
            MessageType::Text,
            None,
            "同链别的任务",
        ),
        "chain-root-x",
    );
    let mut a_with_root = a.clone();
    a_with_root.root_id = Some("chain-root-x".to_string());
    assert!(!accepts(&a_with_root, &same_chain_t2));
}

/// A-1：无 task 有 project ⇒ 同链 + 同 project（同 project 异链不收）
#[test]
fn a1_no_task_project_requires_same_chain_and_same_project() {
    let a = anchor_with_root(Some("p1"), None, Some("r"), "msg-anchor");

    // 同链 + 同 project ⇒ 收
    let ok = rooted(
        message(
            "m1",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "同链同项目",
        ),
        "r",
    );
    assert!(accepts(&a, &ok));

    // 同 project 但无 root（不同链）⇒ 拒
    let no_root = message(
        "m2",
        1001,
        "sender-1",
        MessageRole::User,
        Some("p1"),
        None,
        None,
        MessageType::Text,
        None,
        "同项目却无链",
    );
    assert!(!accepts(&a, &no_root));

    // 同 project 但 root 是别人（不同链）⇒ 拒
    let other_root = rooted(
        message(
            "m3",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "同项目异链",
        ),
        "other",
    );
    assert!(!accepts(&a, &other_root));

    // 同链但 project 不同 ⇒ 拒
    let other_project = rooted(
        message(
            "m4",
            1001,
            "sender-1",
            MessageRole::User,
            Some("q"),
            None,
            None,
            MessageType::Text,
            None,
            "同链异项目",
        ),
        "r",
    );
    assert!(!accepts(&a, &other_project));

    // 同链 + 同 project，即使候选带 task ⇒ 收（不再要求候选 task 为空）
    let with_task = rooted(
        message(
            "m5",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            Some("t1"),
            None,
            MessageType::Text,
            None,
            "同链带任务",
        ),
        "r",
    );
    assert!(accepts(&a, &with_task));
}

/// A-3：两维皆空 ⇒ 同链 + 候选也必须没有 project_id
#[test]
fn a3_no_context_requires_same_chain_and_no_project() {
    let a = anchor_with_root(None, None, Some("r"), "msg-anchor");

    let same = rooted(
        message(
            "m1",
            1001,
            "sender-1",
            MessageRole::User,
            None,
            None,
            None,
            MessageType::Text,
            None,
            "同链",
        ),
        "r",
    );
    assert!(accepts(&a, &same));

    let other = rooted(
        message(
            "m2",
            1001,
            "sender-1",
            MessageRole::User,
            None,
            None,
            None,
            MessageType::Text,
            None,
            "异链",
        ),
        "other",
    );
    assert!(!accepts(&a, &other));

    let no_root = message(
        "m3",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        None,
        "无链",
    );
    assert!(!accepts(&a, &no_root));

    // 同链但带 project ⇒ 拒（project 是群隔离维度，A-3 不看 project 的口径已收紧）
    let other_project = rooted(
        message(
            "m4",
            1001,
            "sender-1",
            MessageRole::User,
            Some("q"),
            None,
            None,
            MessageType::Text,
            None,
            "同链异项目",
        ),
        "r",
    );
    assert!(!accepts(&a, &other_project));

    // 同链 + 无 project + 带 task ⇒ 收（task 不算群隔离）
    let with_task = rooted(
        message(
            "m5",
            1001,
            "sender-1",
            MessageRole::User,
            None,
            Some("t1"),
            None,
            MessageType::Text,
            None,
            "同链带任务",
        ),
        "r",
    );
    assert!(accepts(&a, &with_task));
}

/// B-1：chain_root 取 root（root 非自身）
#[test]
fn chain_root_resolves_to_root_when_present() {
    let a = anchor_with_root(Some("p1"), None, Some("r-root"), "msg-anchor");
    assert_eq!(chain_root(&a), "r-root");
}

/// B-2：root 缺省 ⇒ chain_root = anchor.id；候选 root 指向锚点自身即同链
#[test]
fn b2_missing_root_falls_back_to_anchor_self() {
    let a = anchor_with_root(Some("p1"), None, None, "msg-anchor");
    assert_eq!(chain_root(&a), "msg-anchor");

    // 候选 root 指向锚点 id ⇒ 收
    let child = rooted(
        message(
            "m1",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "追到锚点上",
        ),
        "msg-anchor",
    );
    assert!(accepts(&a, &child));

    // 候选 root 指向别人 ⇒ 拒
    let stranger = rooted(
        message(
            "m2",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "别的链",
        ),
        "someone-else",
    );
    assert!(!accepts(&a, &stranger));

    // from_id 不同 ⇒ 拒（同源门槛）
    let foreign = rooted(
        message(
            "m3",
            1001,
            "sender-2",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "另一个人",
        ),
        "msg-anchor",
    );
    assert!(!accepts(&a, &foreign));
}

/// B-2'：root_id == self ⇒ 与缺省等价（chain_root 仍是 anchor.id）
#[test]
fn b2prime_root_pointing_to_self_behaves_like_missing_root() {
    let a = anchor_with_root(Some("p1"), None, Some("msg-anchor"), "msg-anchor");
    assert_eq!(chain_root(&a), "msg-anchor");

    let child = rooted(
        message(
            "m1",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "追到锚点上",
        ),
        "msg-anchor",
    );
    assert!(accepts(&a, &child));

    let stranger = rooted(
        message(
            "m2",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "别的链",
        ),
        "someone-else",
    );
    assert!(!accepts(&a, &stranger));
}

/// B-3：三维皆空 ⇒ 拒（没有链可依）
#[test]
fn b3_all_contexts_missing_rejects() {
    let a = anchor_with_root(None, None, None, "msg-anchor");
    let no_chain = message(
        "m1",
        1001,
        "sender-1",
        MessageRole::User,
        None,
        None,
        None,
        MessageType::Text,
        None,
        "无链无上下文",
    );
    assert!(!accepts(&a, &no_chain));
}

/// 误收边界：from_id / to_id / thread 三门任一不符即拒
#[test]
fn misaccept_boundaries_from_to_thread() {
    let a = anchor_with_root(Some("p1"), None, Some("r"), "msg-anchor");

    let wrong_from = rooted(
        message(
            "m1",
            1001,
            "sender-2",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "另一个发送者",
        ),
        "r",
    );
    assert!(!accepts(&a, &wrong_from));

    // to_id 非本 agent（message() 的 to_id 固定 agent-1，此处手工改成别人）
    let mut wrong_to = rooted(
        message(
            "m2",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            None,
            MessageType::Text,
            None,
            "发给别人",
        ),
        "r",
    );
    wrong_to.po.to_id = "agent-2".to_string();
    assert!(!accepts(&a, &wrong_to));

    // thread 两端都有且不等 ⇒ 拒
    let mut a_thread = a.clone();
    a_thread.thread_id = Some("thread-a".to_string());
    let other_thread = rooted(
        message(
            "m3",
            1001,
            "sender-1",
            MessageRole::User,
            Some("p1"),
            None,
            Some("thread-b"),
            MessageType::Text,
            None,
            "别的线程",
        ),
        "r",
    );
    assert!(!accepts(&a_thread, &other_thread));
}
