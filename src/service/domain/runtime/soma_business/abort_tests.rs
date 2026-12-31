use super::*;

fn snapshot_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage::system("sys"),
        ChatMessage::user("帮我查一下今天的发布记录"),
        ChatMessage::Tool {
            tool_call_id: "c1".into(),
            content: "{}".into(),
        },
        ChatMessage::assistant("已经查到两条发布记录"),
    ]
}

/// 正例：失败出口的摘要必须把「用户原话 / 原因 / 进度 / 最后输出」四段都写上
#[test]
fn error_summary_carries_user_message_reason_progress_and_last_output() {
    let messages = snapshot_messages();
    let summary = build_abort_summary(
        AbortKind::Error,
        Some("upstream 429"),
        "帮我查一下今天的发布记录",
        &messages,
        2,
        None,
    );

    assert!(summary.contains("【中断的任务】"), "{summary}");
    assert!(summary.contains("帮我查一下今天的发布记录"), "{summary}");
    assert!(summary.contains("upstream 429"), "{summary}");
    assert!(summary.contains("2 轮思考 / 1 次工具调用"), "{summary}");
    assert!(summary.contains("已经查到两条发布记录"), "{summary}");
    assert!(summary.contains("## 中断前模型的最后输出"), "{summary}");
    assert!(summary.contains("尚未得到回复"), "{summary}");
    // 系统人设是每轮重拼的样板，不进快照
    assert!(!summary.contains("[system]"), "{summary}");
}

/// 反例：取消是「人让停的」不是故障 —— 措辞必须与失败的摘要区分开
#[test]
fn cancelled_summary_is_worded_as_user_cancel_not_error() {
    let summary = build_abort_summary(AbortKind::Cancelled, None, "hi", &[], 0, None);

    assert!(summary.contains("【被取消的任务】"), "{summary}");
    assert!(summary.contains("用户"), "{summary}");
    assert!(summary.contains("尚未产生任何有效轮次"), "{summary}");
    assert!(!summary.contains("【中断的任务】"), "{summary}");
    // 无助手输出时不得冒出一个空的「最后输出」区块
    assert!(!summary.contains("## 中断前模型的最后输出"), "{summary}");
}

/// 正例：有容量时按份额截断；反例：空原因 / 空消息仍产出可读摘要
#[test]
fn empty_reason_and_empty_user_message_still_render_readable_summary() {
    let summary = build_abort_summary(AbortKind::Error, Some("   "), "  ", &[], 1, Some(200_000));

    assert!(summary.contains("（未知错误）"), "{summary}");
    assert!(summary.contains("（空消息）"), "{summary}");
    assert!(summary.contains("1 轮思考 / 0 次工具调用"), "{summary}");
}

/// 正例：预算极小时也不能丢用户原话（剪到标注但保留段落结构；摘要仍可读）
#[test]
fn tiny_capacity_still_keeps_user_message_section() {
    let user = "请".repeat(500);
    let summary = build_abort_summary(AbortKind::Error, Some("boom"), &user, &[], 0, Some(64));

    assert!(summary.contains("## 用户原始消息"), "{summary}");
    assert!(summary.contains("已截断"), "{summary}");
    assert!(summary.contains("## 后续注意"), "{summary}");
    // 截断后的摘要必须有界：不能原样带着 500 字进预算
    assert!(
        summary.chars().count() < 500 + 200,
        "{}",
        summary.chars().count()
    );
}

/// 反例：上限为 Some 时快照不会长过「摘要段预算 + 标注」（防止无上限撑爆上下文）
#[test]
fn snapshot_lines_are_bounded_by_the_summary_share() {
    let mut messages = vec![ChatMessage::user("起点")];
    for i in 0..200 {
        messages.push(ChatMessage::assistant(format!("第 {i} 轮回复")));
    }
    let summary = build_abort_summary(
        AbortKind::Error,
        Some("boom"),
        "起点",
        &messages,
        200,
        Some(200_000),
    );

    // 200K 容量的摘要份额 = 12_000 token
    let budget = text_budget::tokens_of(Some(200_000), text_budget::share::ABORT_SUMMARY_BP)
        .expect("容量已配置");
    let body = summary
        .split("## 已完成进度")
        .nth(1)
        .and_then(|rest| rest.split("## 中断前模型的最后输出").next())
        .unwrap_or("");
    assert!(
        estimate_tokens(body) <= budget + 1,
        "快照段 {} token 超出预算 {budget}",
        estimate_tokens(body)
    );
}

/// 正例：有进展的失败摘要说明「做了多少、已记入记忆」，可重试时附重试提示
#[test]
fn error_brief_reports_progress_and_retry_hint_only_when_retryable() {
    let retryable = abort_brief(AbortKind::Error, 2, 3, true);
    assert!(
        retryable.contains("已完成 2 轮思考、3 次工具调用"),
        "{retryable}"
    );
    assert!(retryable.contains("已记入记忆"), "{retryable}");
    assert!(
        retryable.contains("稍后重试时可从中断处继续"),
        "{retryable}"
    );

    let fatal = abort_brief(AbortKind::Error, 2, 3, false);
    assert!(fatal.contains("已完成 2 轮思考、3 次工具调用"), "{fatal}");
    assert!(
        !fatal.contains("重试"),
        "不可重试的错误不得给出重试暗示：{fatal}"
    );
}

/// 反例：零进展的失败不得说「已完成 N 轮」；取消措辞不得与失败混用
#[test]
fn zero_progress_brief_does_not_claim_any_completed_work() {
    let error = abort_brief(AbortKind::Error, 0, 0, true);
    assert!(error.contains("尚未产生有效进展"), "{error}");
    assert!(!error.contains("已完成"), "{error}");

    let cancelled = abort_brief(AbortKind::Cancelled, 0, 0, false);
    assert!(cancelled.contains("取消"), "{cancelled}");

    let cancelled_progress = abort_brief(AbortKind::Cancelled, 1, 0, false);
    assert!(
        cancelled_progress.contains("已完成 1 轮思考"),
        "{cancelled_progress}"
    );
    assert!(!cancelled_progress.contains("重试"), "{cancelled_progress}");
}
