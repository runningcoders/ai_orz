use super::*;

#[test]
fn timeout_error_carries_timeout_class_and_fields() {
    let e = timeout_error("agent-1", 30);
    assert_eq!(e.code, ErrorCode::ExternalCliTimeout);
    assert!(e.msg.contains("timed out after 30 seconds"));
    let field = e.field.as_ref().expect("timeout error should carry field");
    assert_eq!(field.get("timeout_secs").and_then(Value::as_u64), Some(30));
    assert_eq!(
        field.get("agent_id").and_then(Value::as_str),
        Some("agent-1")
    );
}

#[test]
fn non_zero_exit_error_carries_exit_code_and_stderr_snippet() {
    let e = non_zero_exit_error("agent-1", Some(3), "stdout line", "boom on stderr");
    assert_eq!(e.code, ErrorCode::ExternalCliNonZeroExit);
    assert!(e.msg.contains("exit_code=3"));
    assert!(e.msg.contains("boom on stderr"));
    let field = e.field.as_ref().expect("non-zero exit should carry field");
    assert_eq!(field.get("exit_code").and_then(Value::as_i64), Some(3));
    assert_eq!(
        field.get("stderr_snippet").and_then(Value::as_str),
        Some("boom on stderr")
    );
    assert_eq!(
        field.get("stdout_snippet").and_then(Value::as_str),
        Some("stdout line")
    );
    assert_eq!(
        field.get("category").and_then(Value::as_str),
        Some("external_cli_non_zero_exit")
    );
}

#[test]
fn non_zero_exit_without_exit_code_stays_non_zero_exit() {
    // 被信号杀死时 exit_code 为 None，仍须可判别为非零退出（不得退化成 Internal）
    let e = non_zero_exit_error("agent-1", None, "", "killed");
    assert_eq!(e.code, ErrorCode::ExternalCliNonZeroExit);
    let field = e.field.as_ref().expect("field");
    assert!(field.get("exit_code").is_some_and(Value::is_null));
}

#[test]
fn auth_signal_reclassifies_non_zero_exit_to_auth_or_quota() {
    let e = non_zero_exit_error(
        "agent-1",
        Some(1),
        "",
        "Error: Invalid API key provided. Please log in again.",
    );
    assert_eq!(e.code, ErrorCode::ExternalCliAuthOrQuota);
    // 分类换了，但 exit_code 与 stderr 摘要仍必须在（「有信息」不因细分而丢）
    let field = e.field.as_ref().expect("field");
    assert_eq!(field.get("exit_code").and_then(Value::as_i64), Some(1));
    assert!(
        field
            .get("stderr_snippet")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("Invalid API key"))
    );
}

#[test]
fn quota_signal_reclassifies_non_zero_exit_to_auth_or_quota() {
    let e = non_zero_exit_error("agent-1", Some(1), "", "HTTP 429 Too Many Requests");
    assert_eq!(e.code, ErrorCode::ExternalCliAuthOrQuota);

    let zh = non_zero_exit_error("agent-1", Some(1), "", "调用失败：额度不足，请充值");
    assert_eq!(zh.code, ErrorCode::ExternalCliAuthOrQuota);
}

#[test]
fn reported_error_defaults_to_reported_class() {
    let e = reported_error("something went wrong");
    assert_eq!(e.code, ErrorCode::ExternalCliReportedError);
    assert!(e.msg.contains("something went wrong"));
    let field = e.field.as_ref().expect("field");
    assert_eq!(
        field.get("error_snippet").and_then(Value::as_str),
        Some("something went wrong")
    );
}

#[test]
fn reported_error_with_auth_signal_is_auth_or_quota() {
    let e = reported_error("Invalid account credentials (authentication failed)");
    assert_eq!(e.code, ErrorCode::ExternalCliAuthOrQuota);
}

#[test]
fn reported_error_with_quota_signal_is_auth_or_quota() {
    let e = reported_error("You've hit your usage limit. Upgrade plan or retry later.");
    assert_eq!(e.code, ErrorCode::ExternalCliAuthOrQuota);
}

#[test]
fn no_output_error_carries_no_output_class_and_detail() {
    let e = no_output_error("stdout 为空");
    assert_eq!(e.code, ErrorCode::ExternalCliNoOutput);
    assert!(e.msg.contains("stdout 为空"));
    let field = e.field.as_ref().expect("field");
    assert_eq!(
        field.get("detail").and_then(Value::as_str),
        Some("stdout 为空")
    );
}

#[test]
fn snippet_truncates_and_leaves_short_text_intact() {
    assert_eq!(snippet("  hello  "), "hello");
    let long = "x".repeat(SNIPPET_MAX_CHARS + 20);
    let cut = snippet(&long);
    assert_eq!(cut.chars().count(), SNIPPET_MAX_CHARS + 1);
    assert!(cut.ends_with('…'));
}

#[test]
fn empty_snippets_render_readable_placeholder() {
    let e = non_zero_exit_error("agent-1", Some(2), "", "");
    assert!(e.msg.contains("stderr=(空)"));
    assert!(e.msg.contains("stdout=(空)"));
}

#[test]
fn auth_or_quota_heuristics_do_not_fire_on_plain_failures() {
    assert!(!is_auth_or_quota_signal(
        "compile error: expected token `;`"
    ));
    assert!(!is_auth_or_quota_signal(""));
    // 仅仅写了 401 数字、但没有 auth 语境的日志不应误归类
    assert!(!is_auth_or_quota_signal(
        "wrote 401 bytes to build/output.log"
    ));
}

#[test]
fn cli_usage_limit_wording_is_recognized_as_quota() {
    // Claude Code 的限额文案形如 "You've hit your limit · resets 5pm (UTC)"
    let e = reported_error("You've hit your limit · resets 5pm (UTC)");
    assert_eq!(e.code, ErrorCode::ExternalCliAuthOrQuota);

    let e2 = non_zero_exit_error("a", Some(1), "", "monthly quota exceeded");
    assert_eq!(e2.code, ErrorCode::ExternalCliAuthOrQuota);
}

#[test]
fn trae_real_sample_paywall_is_classified_as_auth_or_quota() {
    // 2027-01-02 Trae CLI 真机样本（账号无 CLI 会员权益），stderr 原文：
    // `2027-01-02T12:36:55.402678Z ERROR Trae chat error: 会员可使用 CLI 功能，请升级权益 (<redacted-url>) code=1005`
    let stderr = "2027-01-02T12:36:55.402678Z ERROR Trae chat error: 会员可使用 CLI 功能，请升级权益 (<redacted-url>) code=1005";
    // stdout 同一段的 JSONL 原文（自报 error 与 turn.failed 两条）
    let stdout = concat!(
        r#"{"type":"error","message":"会员可使用 CLI 功能，请升级权益 (https://www.trae.cn/pricing?utm_source=traecli&utm_content=login_blocked)"}"#,
        "\n",
        r#"{"type":"turn.failed","error":{"message":"会员可使用 CLI 功能，请升级权益 (https://www.trae.cn/pricing?utm_source=traecli&utm_content=login_blocked)"}}"#
    );

    let e = non_zero_exit_error("trae-1", Some(1), stdout, stderr);
    assert_eq!(
        e.code,
        ErrorCode::ExternalCliAuthOrQuota,
        "真机付费墙提示不许退化成 ExternalCliNonZeroExit"
    );
    assert!(e.msg.contains("鉴权或限额"));
    let field = e.field.as_ref().expect("field");
    assert_eq!(field.get("exit_code").and_then(Value::as_i64), Some(1));
    assert_eq!(
        field.get("category").and_then(Value::as_str),
        Some("external_cli_auth_or_quota")
    );
    assert!(
        field
            .get("stderr_snippet")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("请升级权益"))
    );
}

#[test]
fn trae_paywall_also_reclassifies_structured_reported_error() {
    // 同一句出现在结构化自报失败里（退出码 0 + is_error:true）时同样归鉴权或限额
    let e = reported_error("会员可使用 CLI 功能，请升级权益 (https://www.trae.cn/pricing)");
    assert_eq!(e.code, ErrorCode::ExternalCliAuthOrQuota);

    // 只命中 stdout 里的自报 error 行也能判出来（combined = stderr + "\n" + stdout）
    let e2 = non_zero_exit_error(
        "trae-1",
        Some(1),
        r#"{"type":"error","message":"会员可使用 CLI 功能，请升级权益"}"#,
        "no signal on stderr here",
    );
    assert_eq!(e2.code, ErrorCode::ExternalCliAuthOrQuota);
}
