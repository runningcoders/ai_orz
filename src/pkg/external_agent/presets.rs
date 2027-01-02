//! 各下游 CLI 的协议参数拼装（纯函数）
//!
//! 外部 Agent 的「协议」本质是：把统一任务书 + [`ExternalCliOptions`] 翻译成
//! 下游的 argv / stdin / env，再把下游 stdout 翻译成交付文本。全部为纯函数，
//! 可无子进程单测。
//!
//! 默认实现 = 通用 stdin→stdout 纯文本；各厂商只 override 差异方法。

use super::cli::CliInvocation;
use crate::models::agent::ExternalAgentConfig;
use common::api::ExternalCliOptions;
use common::enums::PermissionTier;
use common::error::{Result, err};
use serde_json::Value;

/// 通用 CLI：stdin 传 prompt，args 原样，stdout 纯文本即结果
pub fn default_invocation(config: &ExternalAgentConfig, prompt: &str) -> Result<CliInvocation> {
    let ExternalAgentConfig::Cli {
        command,
        args,
        work_dir,
        env,
        timeout_secs,
        prompt_template: _,
        options: _,
    } = config
    else {
        return Err(err!(InvalidRequest, "expected CLI external config"));
    };
    // prompt_template 统一由 ExternalPromptBuilder 应用；协议层只做 argv/stdin 翻译
    Ok(CliInvocation {
        program: command.clone(),
        args: args.clone(),
        stdin: Some(prompt.to_string()),
        work_dir: work_dir.clone(),
        env: env.clone(),
        timeout_secs: *timeout_secs,
        prompt_file: None,
    })
}

/// 构造 argv-prompt 型调用（WorkBuddy / Trae 等把任务书放命令行参数）
///
/// 任务书超过单条 argv 安全上限时落盘为文件，argv 只传「先读取该文件」的短指令，
/// 避免 `E2BIG`；完整任务书与绝对路径索引仍留在文件里，派单结束后由 `run_cli` 清理。
pub fn argv_invocation(
    config: &ExternalAgentConfig,
    prompt: &str,
    prefix_args: &[String],
) -> Result<CliInvocation> {
    let base = default_invocation(config, prompt)?;
    let (prompt_arg, prompt_file) = if prompt.len() > MAX_ARGV_PROMPT_BYTES {
        let path = spill_argv_prompt(prompt, &base.work_dir)?;
        let arg = format!(
            "请先读取以下任务书文件并按其中全部要求执行（文件内含完整任务要求与绝对路径）：{}",
            path.display()
        );
        (arg, Some(path))
    } else {
        (prompt.to_string(), None)
    };
    let mut args = prefix_args.to_vec();
    args.push(prompt_arg);
    args.extend(base.args);
    Ok(CliInvocation {
        args,
        stdin: None,
        prompt_file,
        ..base
    })
}

/// 单条 argv 的安全上限（保守取 64KB，避开 Linux MAX_ARG_STRLEN=128KB / macOS ARG_MAX）
const MAX_ARGV_PROMPT_BYTES: usize = 64 * 1024;

/// 把过长任务书落盘，返回临时文件路径（由调用方包装为短 argv 指令）
fn spill_argv_prompt(prompt: &str, work_dir: &str) -> Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let file_name = format!(
        "ai_orz_external_prompt_{}_{}.txt",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let mut path = std::path::PathBuf::from(work_dir);
    if path.as_os_str().is_empty() || std::fs::create_dir_all(&path).is_err() {
        path = std::env::temp_dir();
    }
    let path = path.join(file_name);
    std::fs::write(&path, prompt).map_err(|e| {
        err!(
            Internal,
            "failed to spill oversized prompt to {}: {}",
            path.display(),
            e
        )
    })?;
    Ok(path)
}

/// 把任意字符串编码为 TOML 基本字符串（防 `-c` 参数注入；拒绝控制字符）
fn toml_string_value(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for c in raw.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => return None,
            c => out.push(c),
        }
    }
    out.push('"');
    Some(out)
}

/// 下游 CLI 家族：同一家族的选项翻译口径一致
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliFlavor {
    Codex,
    Claude,
    WorkBuddy,
    Trae,
}

/// 全部 CLI 家族（完整性测试遍历用；新增家族时此处必须同步）
pub const ALL_CLI_FLAVORS: &[CliFlavor] = &[
    CliFlavor::Codex,
    CliFlavor::Claude,
    CliFlavor::WorkBuddy,
    CliFlavor::Trae,
];

/// 「放行类」参数身份集合（完整性测试断言只读档不得出现任一；防漏配变成默认放行）
pub const PERMISSIVE_ARGS: &[&str] = &[
    "-y",
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "bypassPermissions",
    "danger-full-access",
];

/// 解析生效权限档位（双轨读的收口）
///
/// 规则（文档化）：
/// 1. `permission_tier` 有值 → 直接使用（新写入路径）；
/// 2. 否则从旧四字段推断：
///    a. `dangerously_skip_permissions == true` → `FullAccess`（最高危信号优先）；
///    b. `permission_mode == "bypassPermissions"` → `FullAccess`；
///    c. `sandbox == "read-only"` 或 `permission_mode == "plan"` → `ReadOnly`；
///    d. 其余（含旧默认 Codex `workspace-write` / Claude `acceptEdits`）→ `WorkspaceWrite`。
///    `approval_policy` 只影响审批节奏、不改变可写范围，不参与档位推断。
///
/// ⚠️ 行为变更：旧四字段**不再原样透传**到 argv，统一映射为档位后由
/// [`tier_args`] 产出参数（单轨写）；`approval_policy` 因此不再透传 `-a`。
pub fn effective_tier(options: &ExternalCliOptions) -> PermissionTier {
    if let Some(tier) = options.permission_tier {
        return tier;
    }
    if options.dangerously_skip_permissions == Some(true)
        || non_empty(options.permission_mode.as_deref()) == Some("bypassPermissions")
    {
        return PermissionTier::FullAccess;
    }
    if non_empty(options.sandbox.as_deref()) == Some("read-only")
        || non_empty(options.permission_mode.as_deref()) == Some("plan")
    {
        return PermissionTier::ReadOnly;
    }
    PermissionTier::WorkspaceWrite
}

/// 把平台标准权限档位翻译为某家 CLI 的权限参数（纯函数，无兜底臂）
///
/// 新增档位 / 新增 CLI 家族时编译器强制在此补映射；测试
/// `every_cli_flavor_maps_every_permission_tier` 逐组核对防漏配。
/// 通用 CLI（`GenericCli`）不认识厂商参数，走 `default_invocation` 原样透传 args，
/// 不在此表内。
pub fn tier_args(flavor: CliFlavor, tier: PermissionTier) -> Vec<String> {
    let args: &[&str] = match (flavor, tier) {
        (CliFlavor::Codex, PermissionTier::ReadOnly) => &["-s", "read-only"],
        (CliFlavor::Codex, PermissionTier::WorkspaceWrite) => &["-s", "workspace-write"],
        (CliFlavor::Codex, PermissionTier::FullAccess) => {
            &["--dangerously-bypass-approvals-and-sandbox"]
        }
        (CliFlavor::Claude, PermissionTier::ReadOnly) => &["--permission-mode", "plan"],
        (CliFlavor::Claude, PermissionTier::WorkspaceWrite) => {
            &["--permission-mode", "acceptEdits"]
        }
        (CliFlavor::Claude, PermissionTier::FullAccess) => &["--dangerously-skip-permissions"],
        (CliFlavor::WorkBuddy, PermissionTier::ReadOnly) => {
            &["--permission-mode", "plan", "--sandbox"]
        }
        (CliFlavor::WorkBuddy, PermissionTier::WorkspaceWrite) => &["--sandbox"],
        (CliFlavor::WorkBuddy, PermissionTier::FullAccess) => &["-y"],
        (CliFlavor::Trae, PermissionTier::ReadOnly) => &["-s", "read-only"],
        (CliFlavor::Trae, PermissionTier::WorkspaceWrite) => &["-s", "workspace-write"],
        // Trae 未实测：`-s` 取值沿用 Codex 同形，待真机验证后修正
        (CliFlavor::Trae, PermissionTier::FullAccess) => &["-s", "danger-full-access"],
    };
    args.iter().map(|s| (*s).to_string()).collect()
}

/// 按协议把 [`ExternalCliOptions`] 翻译成 argv / env
///
/// 集中在一处映射，避免四家 CLI 各写一遍；用户显式配置的 `env` 优先级最高。
/// 外包必须能写入任务目录交付产物：Codex / Claude 未显式配置写权限时补最小权限。
/// Trae 仅透传已验证的 `-m` / `-c` / `-s` / `--json` / `--skip-git-repo-check`。
fn push_cli_options(
    flavor: CliFlavor,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
    options: &ExternalCliOptions,
) {
    let mut set_env = |key: &str, value: &str| {
        if !env.iter().any(|(k, _)| k == key) {
            env.push((key.to_string(), value.to_string()));
        }
    };

    if let Some(model) = non_empty(options.model.as_deref()) {
        match flavor {
            CliFlavor::Codex | CliFlavor::Trae => {
                args.push("-m".into());
                args.push(model.to_string());
            }
            CliFlavor::Claude | CliFlavor::WorkBuddy => {
                args.push("--model".into());
                args.push(model.to_string());
            }
        }
    }

    if let Some(effort) = non_empty(options.reasoning_effort.as_deref()) {
        match flavor {
            // Codex / Trae 的 -c 按 TOML 解析（直接 argv，不经 shell），字符串值需合法引号
            CliFlavor::Codex | CliFlavor::Trae => {
                if let Some(value) = toml_string_value(effort) {
                    args.push("-c".into());
                    args.push(format!("model_reasoning_effort={value}"));
                }
            }
            CliFlavor::Claude => {
                args.push("--effort".into());
                args.push(effort.to_string());
            }
            CliFlavor::WorkBuddy => set_env("CODEBUDDY_CODE_EFFORT_LEVEL", effort),
        }
    }

    // 权限参数统一由标准档位映射产出（单轨写）：旧四字段只用于推断档位，
    // 不再原样透传——防「旧字段绕过档位把只读配置放大成放行」。
    args.extend(tier_args(flavor, effective_tier(options)));

    if let Some(format) = non_empty(options.output_format.as_deref()) {
        match flavor {
            CliFlavor::Codex | CliFlavor::Trae => {
                if format != "text" {
                    args.push("--json".into());
                }
            }
            CliFlavor::Claude | CliFlavor::WorkBuddy => {
                args.push("--output-format".into());
                args.push(format.to_string());
            }
        }
    }

    if let Some(max_turns) = options.max_turns
        && matches!(flavor, CliFlavor::Claude | CliFlavor::WorkBuddy)
    {
        args.push("--max-turns".into());
        args.push(max_turns.to_string());
    }

    if let Some(budget) = options.max_budget_usd
        && matches!(flavor, CliFlavor::Claude | CliFlavor::WorkBuddy)
    {
        args.push("--max-budget-usd".into());
        args.push(budget.to_string());
    }

    if matches!(
        flavor,
        CliFlavor::Codex | CliFlavor::Claude | CliFlavor::WorkBuddy
    ) {
        for dir in options
            .add_dirs
            .iter()
            .flatten()
            .filter_map(|s| non_empty(Some(s)))
        {
            args.push("--add-dir".into());
            args.push(dir.to_string());
        }
    }

    if options.skip_git_repo_check == Some(true)
        && matches!(flavor, CliFlavor::Codex | CliFlavor::Trae)
    {
        args.push("--skip-git-repo-check".into());
    }
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

/// 取 CLI 归一化选项（非 CLI 配置返回默认值）
fn cli_options(config: &ExternalAgentConfig) -> ExternalCliOptions {
    match config {
        ExternalAgentConfig::Cli { options, .. } => (**options).clone(),
        ExternalAgentConfig::Remote { .. } => ExternalCliOptions::default(),
    }
}

/// 取某家 CLI 的选项参数与环境变量
fn collect_options(
    flavor: CliFlavor,
    config: &ExternalAgentConfig,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut args = Vec::new();
    let mut env = Vec::new();
    push_cli_options(flavor, &mut args, &mut env, &cli_options(config));
    (args, env)
}

/// Codex CLI：`codex exec -` + stdin 任务书
pub fn codex_invocation(config: &ExternalAgentConfig, prompt: &str) -> Result<CliInvocation> {
    let mut base = default_invocation(config, prompt)?;
    let (opt_args, opt_env) = collect_options(CliFlavor::Codex, config);
    base.env.extend(opt_env);
    let mut args = vec!["exec".to_string(), "-".to_string()];
    args.extend(opt_args);
    args.extend(std::mem::take(&mut base.args));
    Ok(CliInvocation { args, ..base })
}

/// Claude Code CLI：`claude -p --output-format text` + stdin 任务书
pub fn claude_code_invocation(config: &ExternalAgentConfig, prompt: &str) -> Result<CliInvocation> {
    let mut base = default_invocation(config, prompt)?;
    let (opt_args, opt_env) = collect_options(CliFlavor::Claude, config);
    base.env.extend(opt_env);
    let mut args = vec!["-p".to_string()];
    if cli_options(config).output_format.is_none() {
        args.extend(["--output-format".to_string(), "text".to_string()]);
    }
    args.extend(opt_args);
    args.extend(std::mem::take(&mut base.args));
    Ok(CliInvocation { args, ..base })
}

/// WorkBuddy Code CLI：`codebuddy -p --output-format text <prompt>`
///
/// `-p` 非交互，prompt 走 argv；stdin 不接管，避免下游把管道内容当成附加上下文。
/// `-y`（全放行）不再写死在前缀里，只在 `PermissionTier::FullAccess` 时由
/// [`tier_args`] 产出——默认档走最小权限（工作区可写），不再全放行。
pub fn workbuddy_code_invocation(
    config: &ExternalAgentConfig,
    prompt: &str,
) -> Result<CliInvocation> {
    let mut prefix = vec!["-p".to_string()];
    if cli_options(config).output_format.is_none() {
        prefix.extend(["--output-format".to_string(), "text".to_string()]);
    }
    let (opt_args, opt_env) = collect_options(CliFlavor::WorkBuddy, config);
    prefix.extend(opt_args);
    let mut inv = argv_invocation(config, prompt, &prefix)?;
    inv.env.extend(opt_env);
    Ok(inv)
}

/// Trae CLI：`traecli exec --skip-git-repo-check <prompt>`
pub fn trae_invocation(config: &ExternalAgentConfig, prompt: &str) -> Result<CliInvocation> {
    let mut prefix = vec!["exec".to_string(), "--skip-git-repo-check".to_string()];
    let (opt_args, opt_env) = collect_options(CliFlavor::Trae, config);
    prefix.extend(opt_args);
    let mut inv = argv_invocation(config, prompt, &prefix)?;
    inv.env.extend(opt_env);
    Ok(inv)
}

/// 按输出格式解析下游 stdout
///
/// `text` 原样去首尾空白；`json` / `stream-json` 提取最终交付文本
/// （兼容 Claude/CodeBuddy 单对象、以及 Codex/Trae 的 JSONL 事件流）。
///
/// 失败分类（调用方按 [`common::error::ErrorCode`] 判别，不必解析文本）：
/// - 结构化输出顶层 `is_error: true` → [`ErrorCode::ExternalCliReportedError`]
///   （诊断文本命中鉴权/限额信号时归 [`ErrorCode::ExternalCliAuthOrQuota`]）——
///   **错误文本不会被当成交付结果回给调用方**；
/// - 正常退出但没有可交付文本（空 stdout / 结构化流里找不到结果）→
///   [`ErrorCode::ExternalCliNoOutput`]。
pub fn parse_cli_output(stdout: &str, config: &ExternalAgentConfig) -> Result<String> {
    let trimmed = stdout.trim();
    let format = cli_options(config)
        .output_format
        .unwrap_or_else(|| "text".to_string());
    if format == "text" || format.is_empty() {
        if trimmed.is_empty() {
            return Err(super::failure::no_output_error(
                "CLI 正常退出但 stdout 为空（output_format=text）",
            ));
        }
        return Ok(trimmed.to_string());
    }
    parse_structured_output(trimmed)
}

/// 结构化输出是否自报失败（顶层 `is_error == true`）
///
/// 只认**顶层** `is_error`：Claude `stream-json` 里 `tool_result` 事件的内容块
/// 也带 `is_error`（工具执行失败是正常对话的一部分，不是 CLI 本身失败），
/// 嵌在 `message.content[]` 里而非顶层，不会被误判。
fn is_error_payload(value: &Value) -> bool {
    value.get("is_error").and_then(Value::as_bool) == Some(true)
}

/// 从自报失败的对象里取可读的诊断文本（找不到已知键时退化为对象序列化摘要）
fn reported_error_detail(value: &Value) -> String {
    for key in ["result", "error", "message", "content", "output", "text"] {
        if let Some(text) = value.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
    }
    value.to_string()
}

/// 从 JSON 或 JSONL 事件流中提取最终文本
///
/// 先判 `is_error`（失败自报优先于文本提取）：不论同一份输出里有没有文本，
/// 只要出现过自报失败就按失败返回，不把错误文本当成交付。
fn parse_structured_output(stdout: &str) -> Result<String> {
    if let Ok(value) = serde_json::from_str::<Value>(stdout) {
        if is_error_payload(&value) {
            return Err(super::failure::reported_error(&reported_error_detail(
                &value,
            )));
        }
        if let Some(text) = extract_final_text(&value) {
            return Ok(text);
        }
    }
    let mut last: Option<String> = None;
    let mut reported: Option<String> = None;
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if is_error_payload(&value) {
                reported = Some(reported_error_detail(&value));
                continue;
            }
            if let Some(text) = extract_final_text(&value) {
                last = Some(text);
            }
        }
    }
    if let Some(detail) = reported {
        return Err(super::failure::reported_error(&detail));
    }
    last.ok_or_else(|| {
        super::failure::no_output_error(&format!(
            "结构化输出中未找到交付文本（stdout 摘要：{}）",
            super::failure::snippet(stdout)
        ))
    })
}

/// 从单个 JSON 对象/事件中抽取交付文本
fn extract_final_text(value: &Value) -> Option<String> {
    for key in ["result", "content", "output", "text"] {
        if let Some(text) = value.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.trim().to_string());
        }
    }
    // Codex / Trae JSONL：item.completed 的 agent_message 事件
    if let Some(item) = value.get("item") {
        let is_message = item
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "agent_message");
        if is_message
            && let Some(text) = item.get("text").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.trim().to_string());
        }
    }
    None
}

/// 从 Trae `--json` 输出中提取最终文本（兼容单 JSON 与 JSONL 事件流）
pub fn parse_trae_json_output(stdout: &str) -> Result<String> {
    parse_structured_output(stdout.trim())
}

#[cfg(test)]
#[path = "presets_tests.rs"]
mod tests;
