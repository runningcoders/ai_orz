//! 外置 CLI 失败分类与错误构造（本模块唯一构造点）
//!
//! # 分类载体
//!
//! 失败分类的载体是 `common::error::ErrorCode`（`external_cli_*` 族）：
//! 调用方按**错误码**判别类别，**不必解析 `msg` 文本**；`msg` 与
//! `ErrorField` 只负责把线索带出来（「有信息」）。
//!
//! | 分类 | ErrorCode | 何时产出 |
//! |---|---|---|
//! | 超时 | `ExternalCliTimeout` | `ExecOutput.timed_out`（进程被终止） |
//! | 鉴权或限额 | `ExternalCliAuthOrQuota` | 非零退出 / 结构化自报失败，且诊断文本命中鉴权或限额信号 |
//! | 无输出 | `ExternalCliNoOutput` | CLI 正常退出但没有产出任何交付文本 |
//! | 非零退出 | `ExternalCliNonZeroExit` | 非零退出码（且未命中更具体分类） |
//! | 结构化自报失败 | `ExternalCliReportedError` | 结构化输出带 `is_error: true`（且未命中更具体分类） |
//!
//! 「鉴权或限额」是**二次细分**：`is_auth_or_quota_signal` 只在已经是失败之后把
//! 失败归到更具体的码上，不承担「是成功还是失败」的判定（那由退出码与
//! `is_error` 决定）。这样文本嗅探失灵时最坏退化成「非零退出 / 自报失败」，
//! 不会把失败误判成成功。
//!
//! # 字段约定
//!
//! - 非零退出：`agent_id` / `exit_code` / `stderr_snippet` / `stdout_snippet`
//! - 结构化自报失败：`error_snippet`
//! - 无输出：`detail`（哪一环没拿到文本）
//! - 超时：`agent_id` / `timeout_secs`
//!
//! 摘要一律 [`SNIPPET_MAX_CHARS`] 字符封顶（`snippet` 截断），防超长 stderr 撑爆错误体。

use common::error::{Error, ErrorCode, ErrorField};
use serde_json::Value;

/// 诊断摘要的字符上限（与音频协议层的 `SNIPPET_MAX_CHARS` 同量级）
pub const SNIPPET_MAX_CHARS: usize = 500;

/// 鉴权类信号（ASCII 小写匹配）
const AUTH_SIGNALS: &[&str] = &[
    "invalid api key",
    "invalid_api_key",
    "api key",
    "unauthorized",
    "authentication",
    "auth failed",
    "not logged in",
    "login required",
    "please log in",
    "invalid token",
    "invalid_token",
    "http 401",
    "http 403",
];

/// 限额类信号（ASCII 小写匹配）
const QUOTA_SIGNALS: &[&str] = &[
    "rate limit",
    "rate_limit",
    "quota",
    "credit balance",
    "usage limit",
    "too many requests",
    "over budget",
    "billing",
    "http 429",
    "hit your limit",
    "limit reached",
    "quota exceeded",
    "out of credits",
    "session limit",
];

/// 鉴权 / 限额的中文信号（`to_ascii_lowercase` 不改动中文，直接子串匹配）
///
/// 末两条取 2027-01-02 Trae CLI 真机样本原文（账号无 CLI 会员权益）：
/// `会员可使用 CLI 功能，请升级权益 (https://www.trae.cn/pricing...)`。
/// 没加更短的「会员」「权益」单字词——只在带「会员可使用 / 升级权益」语境时命中，
/// 避免把普通文案（如「权益说明」）误归成鉴权或限额。
const AUTH_QUOTA_SIGNALS_ZH: &[&str] = &[
    "鉴权失败",
    "未登录",
    "额度不足",
    "超出配额",
    "频率超限",
    "会员可使用",
    "升级权益",
];

/// 把诊断文本截断为摘要（去首尾空白 + 字符数封顶）
pub fn snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= SNIPPET_MAX_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(SNIPPET_MAX_CHARS).collect();
    out.push('…');
    out
}

/// 诊断文本是否命中「鉴权或限额」信号（二次细分的启发式）
///
/// 只在「已经是失败」之后用于把失败归到更具体的码；不是成败判据。
pub fn is_auth_or_quota_signal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    AUTH_SIGNALS
        .iter()
        .chain(QUOTA_SIGNALS)
        .any(|signal| lower.contains(signal))
        || AUTH_QUOTA_SIGNALS_ZH
            .iter()
            .any(|signal| text.contains(signal))
}

/// 超时失败：CLI 进程在超时窗口内未退出，已被终止
pub fn timeout_error(agent_id: &str, timeout_secs: u64) -> Error {
    let mut field = ErrorField::new();
    field.insert("agent_id".into(), Value::String(agent_id.to_string()));
    field.insert("timeout_secs".into(), Value::from(timeout_secs));
    Error::new(
        ErrorCode::ExternalCliTimeout,
        format!("Agent {agent_id}: CLI command timed out after {timeout_secs} seconds"),
    )
    .with_field(field)
}

/// 非零退出失败：带 `exit_code` 与 `stderr` / `stdout` 摘要
///
/// 诊断文本命中鉴权或限额信号时归到 `ExternalCliAuthOrQuota`（更具体），
/// 否则归 `ExternalCliNonZeroExit`；两种分类都带 exit_code 与 stderr 摘要。
pub fn non_zero_exit_error(
    agent_id: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Error {
    let stderr_snippet = snippet(stderr);
    let stdout_snippet = snippet(stdout);
    let combined = format!("{stderr}\n{stdout}");
    let auth_or_quota = is_auth_or_quota_signal(&combined);
    let code = if auth_or_quota {
        ErrorCode::ExternalCliAuthOrQuota
    } else {
        ErrorCode::ExternalCliNonZeroExit
    };
    let category = if auth_or_quota {
        "鉴权或限额"
    } else {
        "非零退出"
    };
    let exit_label = exit_code.map_or_else(|| "None".to_string(), |c| c.to_string());
    let stderr_label = or_empty(&stderr_snippet);
    let stdout_label = or_empty(&stdout_snippet);

    let mut field = ErrorField::new();
    field.insert("agent_id".into(), Value::String(agent_id.to_string()));
    field.insert(
        "exit_code".into(),
        exit_code.map_or(Value::Null, Value::from),
    );
    field.insert(
        "stderr_snippet".into(),
        Value::String(stderr_snippet.clone()),
    );
    field.insert(
        "stdout_snippet".into(),
        Value::String(stdout_snippet.clone()),
    );
    field.insert(
        "category".into(),
        Value::String(code.code_str().to_string()),
    );
    Error::new(
        code,
        format!(
            "Agent {agent_id}: CLI 失败（{category}）：exit_code={exit_label}，stderr={stderr_label}，stdout={stdout_label}"
        ),
    )
    .with_field(field)
}

/// 结构化输出自报失败：CLI 退出码为 0，但 JSON 结果带 `is_error: true`
///
/// 错误文本命中鉴权或限额信号时归 `ExternalCliAuthOrQuota`，否则归
/// `ExternalCliReportedError`。无论哪个码，**都不会把这段错误文本当成交付结果**。
pub fn reported_error(detail: &str) -> Error {
    let error_snippet = snippet(detail);
    let auth_or_quota = is_auth_or_quota_signal(&error_snippet);
    let code = if auth_or_quota {
        ErrorCode::ExternalCliAuthOrQuota
    } else {
        ErrorCode::ExternalCliReportedError
    };
    let category = if auth_or_quota {
        "鉴权或限额"
    } else {
        "结构化输出自报失败（is_error=true）"
    };
    let detail_label = or_empty(&error_snippet);

    let mut field = ErrorField::new();
    field.insert("error_snippet".into(), Value::String(error_snippet.clone()));
    field.insert(
        "category".into(),
        Value::String(code.code_str().to_string()),
    );
    Error::new(code, format!("CLI 失败（{category}）：{detail_label}")).with_field(field)
}

/// 无输出失败：CLI 正常退出，但没有产出任何交付文本
pub fn no_output_error(detail: &str) -> Error {
    let mut field = ErrorField::new();
    field.insert("detail".into(), Value::String(detail.to_string()));
    Error::new(
        ErrorCode::ExternalCliNoOutput,
        format!("CLI 无交付输出：{detail}"),
    )
    .with_field(field)
}

/// 空摘要给一个可读占位，避免消息尾部出现 `stderr=` 这种半截话
fn or_empty(snippet: &str) -> String {
    if snippet.is_empty() {
        "(空)".to_string()
    } else {
        snippet.to_string()
    }
}

#[cfg(test)]
#[path = "failure_tests.rs"]
mod tests;
