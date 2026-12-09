//! shell_exec 拦截层（策略引擎的 shell 领域落地）
//!
//! 判定逻辑全部在策略配置中心的脚本里（`policy_sets.name='builtin.shell_policy.script'`）；
//! 本文件只负责：
//! - 把命令 / 路径 / 身份整理成事实桶；
//! - 预计算脚本沙箱算不了的量（正则与子命令扫描）；
//! - 把脚本输出翻译成 [`ShellPolicyVerdict`]。
//!
//! 设计要点：
//! - 拦截层只做「策略」，不做「内容修补」——内容修补走 git hooks 这类原生扩展点
//! - Scope 类判定是结构性判定（读路径与身份），不解析命令字符串
//! - 命令类判定（Regex/Subcommand）是粗粒度匹配：Confirm 是护栏不是安全边界，
//!   真正的安全边界是路径 scope + Manual 控制模式审批，嵌套绕过（`sh -c` 等）
//!   漏拦可接受，YAGNI 不做完整 shell argv 解析
//! - inject-env（`AI_ORZ_*` 基础身份）不是规则，是管线出口的固定步骤——取值统一由
//!   [`crate::pkg::request_context::RequestContext::base_env`] 产出
//! - 2026-11-07 决策：git push/reset/clean 的 Confirm 拦截放开（改 Audit 留痕），
//!   远端保护改由 GitHub 侧分支保护（PR-only）兜底；Deny / scope / 破坏性 fs 规则不变
//! - 脚本缺失 / 编译错误 → **fail-closed**（Deny），绝不静默放行

use crate::models::events::{PolicyExecEvent, summary_from_metrics};
use crate::pkg::policy::script_registry;
use crate::pkg::policy::{Metrics, PolicyAction};
use crate::pkg::tool_registry::tool_security::fs::{
    crosses_agent_workspace, crosses_user_boundary,
};
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;

/// Metrics 键约定（适配层 `evaluate` 统一填充）
pub mod keys {
    /// 原始命令串
    pub const COMMAND: &str = "shell.command";
    /// 解析后的绝对工作目录
    pub const WORKING_DIR: &str = "shell.working_dir";
    /// base_data_path
    pub const BASE_ROOT: &str = "shell.base_root";
    /// 附加路径白名单（ShellExecConfig.additional_allowed_paths）
    pub const ADDITIONAL_ALLOWED_PATHS: &str = "shell.additional_allowed_paths";
    /// 调用者用户身份（缺失 = 系统直调）
    pub const USER_ID: &str = "shell.user_id";
    /// 调用者 Agent 身份（缺失 = 用户/系统直调）
    pub const AGENT_ID: &str = "shell.agent_id";
}

/// 拦截脚本在策略配置中心的名字。
pub const SCRIPT_NAME: &str = crate::pkg::policy::builtin_scripts::SHELL_POLICY_SCRIPT_NAME;

/// 灾难级命令模式（格式化块设备 / 直写块设备）。
///
/// Rhai 沙箱没有 regex，模式匹配留在 Rust，结果以 bool 事实交给脚本裁决。
const CATASTROPHIC_PATTERNS: &[&str] = &[r"mkfs", r"dd\s+[^;&]*of=/dev/"];

/// 破坏性文件系统命令模式（rm 递归/强制删除宽泛目标）。
const DESTRUCTIVE_FS_PATTERNS: &[&str] =
    &[r"(^|[;&|]\s*)(sudo\s+)?rm\s+(-\w+\s+)*(--\s+)?(/|~|\*|\.\.?)(\s|$)"];

/// 规则静态元数据（授权层读取幂等性；判定逻辑全部在脚本里）。
#[derive(Debug, Clone, Copy)]
pub struct ShellRulePolicy {
    pub id: &'static str,
    /// 幂等性声明（§14.2 定案）：决定授权签发默认次数上限（非幂等=1 次）
    pub idempotent: bool,
}

static RULE_META: &[ShellRulePolicy] = &[
    ShellRulePolicy {
        id: "destructive_fs_catastrophic",
        idempotent: false,
    },
    ShellRulePolicy {
        id: "workspace_outside_allowed_paths",
        idempotent: false,
    },
    ShellRulePolicy {
        id: "workspace_identity_boundary",
        idempotent: false,
    },
    ShellRulePolicy {
        id: "destructive_fs",
        idempotent: false,
    },
    ShellRulePolicy {
        id: "git_mutating_ops_audit",
        idempotent: true,
    },
    ShellRulePolicy {
        id: "git_commit_audit",
        idempotent: true,
    },
];

fn compiled_patterns(
    patterns: &[&'static str],
    cell: &'static OnceLock<Vec<regex::Regex>>,
) -> &'static [regex::Regex] {
    cell.get_or_init(|| {
        patterns
            .iter()
            .map(|pattern| {
                regex::Regex::new(pattern)
                    .unwrap_or_else(|e| panic!("invalid shell policy regex {pattern:?}: {e}"))
            })
            .collect()
    })
}

fn catastrophic_patterns() -> &'static [regex::Regex] {
    static REGEXES: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    compiled_patterns(CATASTROPHIC_PATTERNS, &REGEXES)
}

fn destructive_fs_patterns() -> &'static [regex::Regex] {
    static REGEXES: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    compiled_patterns(DESTRUCTIVE_FS_PATTERNS, &REGEXES)
}

fn matches_any(patterns: &[regex::Regex], command: &str) -> bool {
    patterns.iter().any(|pattern| pattern.is_match(command))
}

/// 子命令粗粒度匹配：语句级扫描 bin 名，命中后向后扫描至首个 flag 或语句边界
fn subcommand_matches(command: &str, bin: &str, subs: &[&str]) -> bool {
    let tokens: Vec<&str> = command
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '"' || c == '\''))
        .collect();
    for (i, tok) in tokens.iter().enumerate() {
        let name = tok
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(tok)
            .trim_end_matches(".exe");
        if name != bin {
            continue;
        }
        for next in &tokens[i + 1..] {
            if next.starts_with('-') || *next == "&&" || *next == ";" || *next == "||" {
                break;
            }
            if subs.contains(next) {
                return true;
            }
        }
    }
    false
}

/// 适配层输入（shell_exec 从 ctx/config 解析后填充）
#[derive(Clone, Copy)]
pub struct ShellPolicyInput<'a> {
    /// 原始命令串
    pub command: &'a str,
    /// 解析后的绝对工作目录
    pub working_dir: &'a Path,
    /// base_data_path
    pub base_root: &'a str,
    /// 附加路径白名单
    pub additional_allowed_paths: &'a [String],
    /// 调用者用户身份
    pub user_id: Option<&'a str>,
    /// 调用者 Agent 身份
    pub agent_id: Option<&'a str>,
}

/// 管线裁决结果
#[derive(Debug)]
pub struct ShellPolicyVerdict {
    /// 阻断动作（Deny/Confirm）：命中即短路，不执行命令
    pub blocking: Option<PolicyAction>,
    /// 阻断命中的规则 id（授权白名单按 rule_id 判定；None=未阻断）
    pub blocking_rule: Option<String>,
    /// 放行场景下命中的审计规则（rule_id, reason）
    pub audits: Vec<(String, String)>,
}

/// 输入 → 事件留痕用的 Metrics（与脚本事实桶同源，保证口径一致）
fn metrics_of(input: ShellPolicyInput<'_>) -> Metrics {
    let mut metrics = Metrics::new()
        .with(keys::COMMAND, input.command)
        .with(
            keys::WORKING_DIR,
            input.working_dir.to_string_lossy().into_owned(),
        )
        .with(keys::BASE_ROOT, input.base_root)
        .with(
            keys::ADDITIONAL_ALLOWED_PATHS,
            input.additional_allowed_paths.to_vec(),
        );
    if let Some(uid) = input.user_id {
        metrics = metrics.with(keys::USER_ID, uid);
    }
    if let Some(aid) = input.agent_id {
        metrics = metrics.with(keys::AGENT_ID, aid);
    }
    metrics
}

/// 输入 → 脚本事实桶。
///
/// 正则 / 子命令扫描 / 路径边界都在 Rust 预计算成 bool：脚本只做优先级裁决，
/// 这样「哪条判据更优先 / 命中后怎么处置」可以完全由配置中心改。
fn facts_of(input: ShellPolicyInput<'_>) -> Value {
    let working_dir = input.working_dir;
    let base_root = Path::new(input.base_root);
    let outside_allowed = !working_dir.starts_with(base_root)
        && !input
            .additional_allowed_paths
            .iter()
            .any(|allowed| working_dir.starts_with(allowed.as_str()));
    let identity_boundary = crosses_user_boundary(base_root, working_dir, input.user_id)
        || crosses_agent_workspace(base_root, working_dir, input.agent_id);
    let command = input.command;
    serde_json::json!({
        keys::COMMAND: command,
        "shell.catastrophic": matches_any(catastrophic_patterns(), command),
        "shell.outside_allowed": outside_allowed,
        "shell.identity_boundary": identity_boundary,
        "shell.destructive_fs": matches_any(destructive_fs_patterns(), command),
        "shell.git_mutating": subcommand_matches(command, "git", &["push", "reset", "clean"]),
        "shell.git_commit": subcommand_matches(command, "git", &["commit"]),
    })
}

struct VerdictParts {
    action: String,
    rule: String,
    reason: String,
    audits: Vec<(String, String)>,
}

fn parse_verdict(value: &Value) -> VerdictParts {
    let action = value
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let rule = value
        .get("rule")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let audits = value
        .get("audits")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let rule = item.get("rule").and_then(Value::as_str)?.to_string();
                    let reason = item
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    Some((rule, reason))
                })
                .collect()
        })
        .unwrap_or_default();
    VerdictParts {
        action,
        rule,
        reason,
        audits,
    }
}

fn action_of(kind: &str, reason: String) -> Option<PolicyAction> {
    match kind {
        "deny" => Some(PolicyAction::Deny(reason)),
        "confirm" => Some(PolicyAction::Confirm(reason)),
        "audit" => Some(PolicyAction::Audit(reason)),
        _ => None,
    }
}

/// 脚本声明的动作是否合法；`none` 是显式放行。
///
/// 非法动作说明脚本拼错或契约漂移——不能按 `None` 静默放行。
fn is_known_action(kind: &str) -> bool {
    matches!(kind, "deny" | "confirm" | "audit" | "none")
}

/// 策略不可用 / 输出非法时的统一 fail-closed 结果。
fn fail_closed(reason: String) -> ShellPolicyVerdict {
    ShellPolicyVerdict {
        blocking: Some(PolicyAction::Deny(reason)),
        blocking_rule: Some("policy_script_invalid".to_string()),
        audits: Vec::new(),
    }
}

/// 脚本不可用（缺失 / 未装载 / 运行报错）时的固定 fail-closed 结果。
fn unavailable_verdict() -> ShellPolicyVerdict {
    ShellPolicyVerdict {
        blocking: Some(PolicyAction::Deny(
            "shell policy script unavailable; command denied (fail-closed)".to_string(),
        )),
        blocking_rule: Some("policy_script_unavailable".to_string()),
        audits: Vec::new(),
    }
}

/// 把脚本输出翻译成裁决：非法 action 一律 fail-closed。
///
/// 单独抽成纯函数，方便在脚本注册表不可变的并行单测里直接覆盖非法输出路径。
fn translate_verdict(value: &Value) -> ShellPolicyVerdict {
    let parts = parse_verdict(value);
    if !is_known_action(&parts.action) {
        crate::sys_warn!(
            "shell 策略脚本返回非法 action {:?}，按 fail-closed 拒绝",
            parts.action
        );
        return fail_closed(format!(
            "shell policy script returned invalid action {:?}; command denied (fail-closed)",
            parts.action
        ));
    }
    let blocking = action_of(&parts.action, parts.reason).filter(PolicyAction::is_blocking);
    // 阻断必须可指认：脚本漏写 rule 时回退固定 id，不能让授权单拿到空字符串。
    let blocking_rule = blocking.as_ref().map(|_| {
        if parts.rule.is_empty() {
            "unknown".to_string()
        } else {
            parts.rule.clone()
        }
    });
    let audits = if blocking.is_some() {
        Vec::new()
    } else {
        parts.audits
    };
    ShellPolicyVerdict {
        blocking,
        blocking_rule,
        audits,
    }
}

/// 拦截层入口：构造事实桶 → 跑脚本 → 汇总阻断与审计
pub fn evaluate(input: ShellPolicyInput<'_>) -> ShellPolicyVerdict {
    match script_registry::evaluate(SCRIPT_NAME, facts_of(input)) {
        Ok(value) => translate_verdict(&value),
        Err(e) => {
            // 策略不可用按最保守方向处理：拒绝执行，绝不静默放行。
            crate::sys_warn!("shell 策略脚本不可用，按 fail-closed 拒绝：{}", e);
            unavailable_verdict()
        }
    }
}

/// Shell 拦截策略的执行留痕事件，供 async 调用方旁路发布。
/// 与 [`evaluate`] 读同一事实桶；命中 / 未命中都发。
pub fn exec_event(input: ShellPolicyInput<'_>) -> PolicyExecEvent {
    let metrics = metrics_of(input);
    match script_registry::evaluate(SCRIPT_NAME, facts_of(input)) {
        Ok(value) => {
            let parts = parse_verdict(&value);
            if !is_known_action(&parts.action) {
                crate::sys_warn!(
                    "shell 策略脚本返回非法 action {:?}（事件记录）",
                    parts.action
                );
                return PolicyExecEvent::new(
                    SCRIPT_NAME,
                    summary_from_metrics(&metrics),
                    "invalid",
                    true,
                )
                .with_meta("script", 0, "[]");
            }
            let blocking = action_of(&parts.action, parts.reason).filter(PolicyAction::is_blocking);
            let hit = blocking.is_some() || !parts.audits.is_empty();
            let result = if blocking.is_some() {
                if parts.rule.is_empty() {
                    "unknown".to_string()
                } else {
                    parts.rule
                }
            } else {
                parts
                    .audits
                    .first()
                    .map(|(rule, _)| rule.clone())
                    .unwrap_or_else(|| "none".to_string())
            };
            PolicyExecEvent::new(SCRIPT_NAME, summary_from_metrics(&metrics), result, hit)
                .with_meta("script", 0, "[]")
        }
        Err(e) => {
            crate::sys_warn!("shell 策略脚本不可用（事件记录）：{}", e);
            PolicyExecEvent::new(SCRIPT_NAME, summary_from_metrics(&metrics), "error", false)
                .with_meta("script", 0, "[]")
        }
    }
}

/// 按规则 id 查规则元数据（授权融合层取幂等属性等）
pub fn rule_def(id: &str) -> Option<&'static ShellRulePolicy> {
    RULE_META.iter().find(|rule| rule.id == id)
}

#[cfg(test)]
#[path = "shell_policy_tests.rs"]
mod tests;
