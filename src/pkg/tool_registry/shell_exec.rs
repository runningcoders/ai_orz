//! Builtin shell_exec tool implementation
//!
//! Execute shell commands asynchronously, support short commands sync wait,
//! long commands background running with output logging.

use crate::config::get;
use crate::models::tool::{CoreTool, ToolPo};
use crate::pkg::git_workspace;
use crate::pkg::paths;
use crate::pkg::process::{self, ProcessEntry, ProcessStatus};
use crate::pkg::request_context::RequestContext;
use crate::pkg::tool_registry::policy_authorization_fusion::{
    ConfirmOutcome, blocking_response, confirm_with_authorization,
};
use crate::pkg::tool_registry::shell_env;
use crate::pkg::tool_registry::shell_policy::{self, ShellPolicyInput};
use anyhow::anyhow;
use common::config::HomeMode;
use common::enums::{ControlMode, ToolProtocol};
use common::error::Result;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use tokio::fs::{OpenOptions, create_dir_all};
use tokio::process::Command;

/// `ShellExecConfig` 已下沉至 [`common::config::ShellExecConfig`]（前后端共享 SSOT），
/// 此处仅转发兼容，旧引用点（如 `shell_tests.rs` 的 `shell_exec::ShellExecConfig`）仍可解析。
pub use common::config::ShellExecConfig;

/// `shell_exec` tool parameters.
#[derive(Debug, Deserialize)]
pub struct ShellExecParams {
    /// Shell command to execute.
    pub command: String,
    /// Working directory for command execution.
    /// If not specified, uses default from config or base_data_path.
    pub working_dir: Option<String>,
    /// Timeout in milliseconds (overrides default).
    pub timeout_ms: Option<u64>,
    /// Maximum output size in bytes (overrides default).
    pub max_output_size_bytes: Option<u64>,
    /// Run in background (don't wait for completion).
    /// For long-running processes. PID will be stored in tool call metadata.
    pub background: Option<bool>,
    /// Action on sync timeout: "detach" (default, hand process back to caller,
    /// inspect via shell_status / stop via shell_kill) or "kill" (terminate immediately).
    pub timeout_action: Option<String>,
    /// Additional environment variables to set for the command.
    pub env: Option<HashMap<String, String>>,
}

/// Factory for creating shell_exec builtin tool.
#[derive(Debug, Clone, Default)]
pub struct ShellExecToolFactory;

impl crate::pkg::tool_registry::BuiltinToolFactory for ShellExecToolFactory {
    fn create_po(&self) -> ToolPo {
        let mut po = ToolPo {
            id: "shell_exec".to_string(),
            name: "Execute Shell Command".to_string(),
            description: concat!(
                "Execute shell commands in a sandboxed environment. ",
                "Supports both short synchronous execution and long asynchronous background processes. ",
                "Output larger than the configured limit is stored as a log attachment, only summary returned. ",
                "**Default working directory**: when omitted, commands run in the calling agent's workspace ",
                "(users/{user_id}/agents/{agent_id}/work), with HOME set to the user's isolated home directory ",
                "(so git/gh and other CLIs reuse your own configuration). ",
                "Working directories outside the allowed scope are never executed — the tool returns require_confirmation; for another user's or agent's workspace stop and ask the user for explicit confirmation first. ",
                "Each call requires user approval (manual control mode). ",
                "The child process inherits the service process environment (the shell is non-interactive, so rc files are NOT sourced). ",
                "If a command is reported as not found, it is outside the service PATH: use an absolute path, or pass PATH explicitly via the env parameter."
            ).to_string(),
            protocol: ToolProtocol::Builtin,
            control_mode: ControlMode::Manual,
            parameters_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute. Uses system shell (/bin/sh on Unix, cmd.exe on Windows)."
                    },
                    "working_dir": {
                        "type": "string",
                        "description": "Optional: working directory for execution, relative to the base data root. Default: the calling agent's workspace (users/{user_id}/agents/{agent_id}/work)."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "description": "Optional: timeout in milliseconds. Default: 300000 (5 minutes)."
                    },
                    "max_output_size_bytes": {
                        "type": "integer",
                        "description": "Optional: maximum output size before truncation. Default: 10485760 (10MB)."
                    },
                    "background": {
                        "type": "boolean",
                        "description": "Optional: run in background without waiting for completion. Default: false."
                    },
                    "timeout_action": {
                        "type": "string",
                        "enum": ["detach", "kill"],
                        "description": "Optional: what to do on sync timeout. 'detach' (default) keeps the process running and returns its pid for later shell_status/shell_kill management; 'kill' terminates it immediately."
                    },
                    "env": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional: additional environment variables to set."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            })),
            config: serde_json::json!(ShellExecConfig::default()),
            tags: serde_json::to_string(&vec!["shell".to_string()]).unwrap_or_default(),
            ..Default::default()
        };
        po.fill_defaults_for_builtin();
        po
    }

    fn create(&self, po: ToolPo) -> Box<dyn CoreTool> {
        Box::new(ShellExecCoreTool::new(po))
    }

    /// 出厂默认注入策略（**机制对所有工具成立，本轮只给 shell_exec 装配**）
    ///
    /// 4 条 `agent_info` 需求：`git_name` → `GIT_AUTHOR_NAME` / `GIT_COMMITTER_NAME`，
    /// `email` → `GIT_AUTHOR_EMAIL` / `GIT_COMMITTER_EMAIL`。值由运行时从 `agents`
    /// 表派生（`pkg/identity_dataset`），**不落库、不可绑定**——它是「从上下文取某
    /// 字段注入到某处」的声明，复用凭据注入结构承载，走同一条
    /// `credential_requirements` → resolve → check → env 通道。
    ///
    /// 三态语义（AMan 2026-11-08 拍板）：
    /// - **键缺失** → 回落本默认（新装 / 从未配置即生效）；
    /// - **`[]`（用户删空）** → 零注入，**不自动补回**（尊重用户；前端提供
    ///   「恢复初始设置」按钮让用户主动改回，留作下一笔）；
    /// - **解析失败** → 按空声明处理（不回落默认，防脏数据复活出厂身份）。
    fn credential_requirements(&self) -> Vec<common::models::CredentialRequirement> {
        default_credential_requirements()
    }
}

/// 出厂默认注入策略：Agent 身份四元组（`git_name` / `email` 各两条注入点）
///
/// 为什么是 4 条而不是 2 条：`CredentialRequirement` 是「一条需求 = 一个取值 →
/// 一个注入点」的扁平结构，`binding` 只有一个 `name`。显式 4 条让「用户删掉
/// 其中一条」变得可行（例如只覆盖 committer 邮箱），比引入「一对多 binding」简单。
fn default_credential_requirements() -> Vec<common::models::CredentialRequirement> {
    let requirement = |field: &str, env: &str| common::models::CredentialRequirement {
        kind: common::models::CredentialKind::AgentInfo,
        platform: None,
        field: Some(field.to_string()),
        enhancer: None,
        binding: common::models::CredentialBinding::Env {
            name: env.to_string(),
        },
    };
    vec![
        requirement("git_name", "GIT_AUTHOR_NAME"),
        requirement("git_name", "GIT_COMMITTER_NAME"),
        requirement("email", "GIT_AUTHOR_EMAIL"),
        requirement("email", "GIT_COMMITTER_EMAIL"),
    ]
}

/// Core implementation of shell_exec tool.
#[derive(Debug, Clone)]
pub struct ShellExecCoreTool {
    po: ToolPo,
    config: ShellExecConfig,
    /// L2 注入：`credential_requirements` 的 Env 值（per-call 实例字段，D22）
    credential_injections: HashMap<String, String>,
}

impl ShellExecCoreTool {
    fn new(po: ToolPo) -> Self {
        let config = if po.config.is_null() {
            ShellExecConfig::default()
        } else {
            serde_json::from_value(po.config.clone()).unwrap_or_default()
        };
        Self {
            po,
            config,
            credential_injections: HashMap::new(),
        }
    }

    /// Resolve absolute working directory path.
    ///
    /// 未指定时按调用身份选择默认工作区（见 `paths::default_workspace`）：
    /// Agent 为用户执行任务时落在 `users/{uid}/agents/{aid}/work`。
    fn resolve_working_dir(
        &self,
        ctx: &RequestContext,
        working_dir: Option<&str>,
    ) -> std::path::PathBuf {
        let base_path = get().base_data_path();
        match working_dir {
            Some(path) if std::path::Path::new(path).is_absolute() => {
                std::path::PathBuf::from(path)
            }
            Some(path) => std::path::Path::new(&base_path).join(path),
            None => paths::default_workspace(
                &base_path,
                ctx.user_id.as_deref(),
                ctx.agent_id.as_deref(),
            ),
        }
    }
}

/// Filter inherited environment variables based on allow list.
///
/// 实现已迁至 [`shell_env::filter_inherited_environment`]（三条起子进程的链路共用），
/// 此处保留转发以兼容既有调用点。
pub fn filter_inherited_environment(allowed: &[String]) -> HashMap<String, String> {
    shell_env::filter_inherited_environment(allowed)
}

/// Merge extra environment variables into base environment.
///
/// 实现已迁至 [`shell_env::merge_extra_environment`]，此处保留转发。
pub fn merge_extra_environment(
    base: HashMap<String, String>,
    extra: &Value,
) -> HashMap<String, String> {
    shell_env::merge_extra_environment(base, extra)
}

#[async_trait::async_trait]
impl CoreTool for ShellExecCoreTool {
    /// 注入生命周期（D22 create → check → call）：只消费 `Env` 注入点。
    ///
    /// Builtin 作用域现同时允许 `Internal` 与 `Env`（`binding_allowed`），
    /// 本工具只认 `Env`——`Internal` 是其它内置工具的实例字段形态。
    fn check(&mut self, resolved: &[crate::pkg::credential::ResolvedRequirement]) -> Result<()> {
        let mut injections = HashMap::with_capacity(resolved.len());
        for item in resolved {
            match &item.requirement.binding {
                common::models::CredentialBinding::Env { name } => {
                    injections.insert(name.clone(), item.value.clone());
                }
                _ => {
                    return Err(common::error::Error::new(
                        common::error::ErrorCode::InvalidRequest,
                        "shell_exec 仅支持环境变量（env）注入点",
                    ));
                }
            }
        }
        self.credential_injections = injections;
        Ok(())
    }

    async fn call(&self, ctx: RequestContext, args: Value) -> Result<Value> {
        // Parse arguments
        let params: ShellExecParams = serde_json::from_value(args)
            .map_err(|e| anyhow!("Invalid arguments: {}", e))
            .map_err(common::error::Error::from)?;

        // Resolve working directory (default: caller-identity workspace)
        let working_dir = self.resolve_working_dir(&ctx, params.working_dir.as_deref());

        // 拦截层（policy pipeline）：scope 结构规则 + 命令规则统一裁决，
        // 阻断动作（Deny/Confirm）短路返回 require_confirmation，不执行命令
        let base_root = get().base_data_path();
        let base_root_str = base_root.to_string_lossy().into_owned();
        let policy_input = ShellPolicyInput {
            command: &params.command,
            working_dir: &working_dir,
            base_root: &base_root_str,
            additional_allowed_paths: self.config.additional_allowed_paths(),
            user_id: ctx.user_id.as_deref(),
            agent_id: ctx.agent_id.as_deref(),
        };
        let verdict = shell_policy::evaluate(policy_input);
        // Shell 拦截策略执行留痕：阻断 / 审计 / 未命中都发，统计口径与 think_loop 一致。
        crate::pkg::aop::publish(&ctx, shell_policy::exec_event(policy_input)).await;
        if let Some(action) = verdict.blocking {
            let reason = action.reason();
            match action {
                // 红线①：Deny 结构性不可解锁（授权策略物理上不进 Deny 分支）
                crate::pkg::policy::PolicyAction::Deny(_) => {
                    return Ok(blocking_response(reason, None));
                }
                // 红线②：Confirm 经授权门层级推导（Granted 降级 Audit 放行/未命中建单）
                crate::pkg::policy::PolicyAction::Confirm(_) => {
                    let gate = crate::pkg::authorization::authorization_gate::gate();
                    let sig = crate::pkg::authorization::command_signature(&params.command);
                    match confirm_with_authorization(
                        &ctx,
                        gate,
                        verdict.blocking_rule.as_deref().unwrap_or("unknown"),
                        reason.to_string(),
                        &sig,
                    )
                    .await
                    {
                        Ok(ConfirmOutcome::Released(release)) => {
                            crate::log_info!(
                                ctx,
                                "shell_exec",
                                authorization_id = release.authorization_id,
                                grant_id = release.grant_id,
                                "授权放行（Confirm 降级 Audit）"
                            );
                            // 放行 → 继续执行（落穿到下方执行段）
                        }
                        Ok(ConfirmOutcome::Pending {
                            pending_id, reason, ..
                        }) => {
                            return Ok(blocking_response(&reason, Some(&pending_id)));
                        }
                        Err(e) => {
                            // gate 异常保守短路（fail-closed）
                            return Ok(blocking_response(&e.to_string(), None));
                        }
                    }
                }
                // Audit 不可能出现在 blocking（is_blocking 过滤），兜底按现状处理
                other => {
                    let reason = other.reason();
                    return Ok(blocking_response(reason, None));
                }
            }
        }

        if !working_dir.exists() {
            create_dir_all(&working_dir).await?;
        }

        // 工作区惰性 git init（产物锚点基建，best-effort 不阻断执行）
        git_workspace::ensure_workspace_repo(
            Path::new(&base_root_str),
            &working_dir,
            ctx.user_id.as_deref(),
            ctx.agent_id.as_deref(),
        )
        .await;

        // Get effective timeout and max output
        let timeout_ms = params
            .timeout_ms
            .unwrap_or_else(|| self.config.default_timeout_ms());
        let max_output_bytes = params
            .max_output_size_bytes
            .unwrap_or_else(|| self.config.default_max_output_size_bytes());
        let timeout_action = params.timeout_action.as_deref().unwrap_or("detach");
        if timeout_action != "detach" && timeout_action != "kill" {
            return Ok(serde_json::json!({
                "success": false,
                "error": format!(
                    "Invalid timeout_action '{}' (expected 'detach' or 'kill')",
                    timeout_action
                )
            }));
        }

        // Prepare environment（统一出口：白名单 → extra → PATH 补全 → 身份变量）
        let path_additions = self.config.path_additions();
        // 平台基础身份（AI_ORZ_*）：ctx 摊平，末位注入不可绕
        let base_env = ctx.base_env();
        // L2 注入：credential_requirements 的 Env 值并入 extra_env
        // （Agent 级 git 身份四元组也走这条通道：出厂默认声明 agent_info → Env）；
        // 调用方 params.env 同名时显式传参优先（逐个覆盖，保持既有优先级）
        let mut extra_env = self.credential_injections.clone();
        if let Some(overrides) = params.env.as_ref() {
            for (key, value) in overrides {
                extra_env.insert(key.clone(), value.clone());
            }
        }
        let extra_env = if extra_env.is_empty() {
            None
        } else {
            Some(&extra_env)
        };
        let mut env = shell_env::resolve(&shell_env::ShellEnvRequest {
            allowed_env: self.config.allowed_env(),
            path_additions: Some(path_additions.as_slice()),
            extra_env,
            base_env: &base_env,
        });
        // 隔离 HOME + 声明工具链 → 工具链根目录经官方变量指回真实 HOME：
        // git/gh 走隔离身份的同时，cargo/nvm/pyenv 等仍能读真实 HOME 配置。
        // 仅在未走 env.HOME 逃生舱（params.env 未显式传 HOME）时注入；
        // or_insert 保证 params.env 显式传的同名变量优先。
        if !env.contains_key("HOME") && matches!(self.config.home_mode(), HomeMode::Isolated) {
            for (key, value) in shell_env::toolchain_env_injections(self.config.toolchain_envs()) {
                env.entry(key).or_insert(value);
            }
            // git over ssh：known_hosts 补齐（agent key 靠继承的 SSH_AUTH_SOCK，
            // 私钥文件/config 恒不注入，见 shell_env::git_ssh_command_injection 文档）
            if let Some(value) = shell_env::git_ssh_command_injection() {
                env.entry("GIT_SSH_COMMAND".to_string()).or_insert(value);
            }
        }

        // 审计：放行命中的审计规则（如 git commit = 产物锚点产生时刻）
        for (rule_id, reason) in &verdict.audits {
            log_info!(
                &ctx,
                "shell_policy_audit",
                rule = rule_id,
                reason = reason,
                "shell 命令命中审计规则"
            );
        }

        // 统一日志流式模型：日志文件名 {call_id}.log，与 ToolCallEntry 全链路关联
        // call_id 优先取 ToolCallDao::execute 注入值；直接调用（测试）回退 log_id
        let call_id = ctx
            .tool_call_id()
            .cloned()
            .unwrap_or_else(|| ctx.log_id.clone());
        // 按天分区子目录（YYYYMMDD，对齐 daily_jsonl 日期分区先例），清理单位为日期目录
        let day_dir = chrono::Local::now().format("%Y%m%d").to_string();
        let log_dir = paths::tool_logs_dir(&base_root, "shell_exec").join(&day_dir);
        if !log_dir.exists() {
            create_dir_all(&log_dir).await?;
        }
        let log_path = log_dir.join(format!("{}.log", call_id));

        // 统一执行模型：sync 与 background 都从 spawn 起把 stdout/stderr 重定向到日志文件
        let mut command = shell_command();
        command.arg(&params.command);
        command.current_dir(&working_dir);
        for (key, value) in &env {
            command.env(key, value);
        }
        // HOME 策略（ToolPo.config `home_mode`）：默认指向用户隔离 HOME（见
        // paths::user_home），让 git/gh 等子命令复用该用户的 CLI 配置与凭证；
        // `inherit` 时不注入，子进程继承服务进程 HOME（nvm / cargo / ssh 才可用）。
        // 调用方通过 env 参数显式传 HOME 时以其为准（隔离与兼容冲突时的逃生舱）
        let home = env.get("HOME").map(std::path::PathBuf::from).or_else(|| {
            shell_env::home_for(self.config.home_mode(), ctx.user_id.as_deref(), &base_root)
        });
        if let Some(home) = home {
            command.env("HOME", home);
        }
        let stdio_stdout = Stdio::from(
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&log_path)
                .await?
                .into_std()
                .await,
        );
        let stdio_stderr = Stdio::from(
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&log_path)
                .await?
                .into_std()
                .await,
        );
        command.stdout(stdio_stdout);
        command.stderr(stdio_stderr);

        let background = params.background.unwrap_or(false);

        // Spawn 进程
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Ok(serde_json::json!({
                    "success": false,
                    "call_id": call_id,
                    "error": format!("Failed to spawn command: {}", e),
                    "log_path": log_path.to_string_lossy(),
                }));
            }
        };
        let pid = child.id();

        // 注册到统一进程注册中心（sync/background 均注册），供 shell_status/shell_kill 管理
        if let Some(pid) = pid {
            process::registry().register(ProcessEntry {
                pid,
                tool_id: "shell_exec".to_string(),
                call_id: call_id.clone(),
                agent_id: ctx.agent_id().cloned(),
                project_id: ctx.project_id().cloned(),
                task_id: ctx.task_id().cloned(),
                command: params.command.clone(),
                working_dir: working_dir.to_string_lossy().to_string(),
                log_path: log_path.to_string_lossy().to_string(),
                background,
                started_at: common::constants::utils::current_timestamp_ms() as u64,
                status: ProcessStatus::Running,
                exit_code: None,
                finished_at: None,
            });
        }

        if background {
            // 后台模式：立即返回，Agent 可用 shell_status 轮询 / shell_kill 终止
            let pid_str = pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "<unknown>".to_string());
            return Ok(serde_json::json!({
                "success": true,
                "background": true,
                "call_id": call_id,
                "pid": pid,
                "log_path": log_path.to_string_lossy(),
                "message": format!(
                    "Command started in background with PID {}. Use shell_status/shell_kill to inspect or stop it. Output is logged to: {}",
                    pid_str,
                    log_path.to_string_lossy()
                )
            }));
        }

        // 同步模式：带超时等待
        let timeout = std::time::Duration::from_millis(timeout_ms);
        match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(status)) => {
                if let Some(pid) = pid {
                    process::registry().mark_exited(pid, status.code());
                }

                // 从日志文件读取输出做摘要（受 max_output_size_bytes 截断），全量留盘
                let output = tokio::fs::read(&log_path).await.unwrap_or_default();
                let truncated = output.len() as u64 > max_output_bytes;
                let output_for_message = if truncated {
                    &output[..max_output_bytes as usize]
                } else {
                    &output
                };
                let output_str = String::from_utf8_lossy(output_for_message);
                let summary = if truncated {
                    format!(
                        "{}\n\n... [truncated] full output saved to: {}",
                        output_str,
                        log_path.to_string_lossy()
                    )
                } else {
                    output_str.to_string()
                };

                Ok(serde_json::json!({
                    "success": status.success(),
                    "call_id": call_id,
                    "pid": pid,
                    "exit_code": status.code(),
                    "truncated": truncated,
                    "full_output_bytes": output.len(),
                    "log_path": log_path.to_string_lossy(),
                    "output": summary
                }))
            }
            Ok(Err(e)) => {
                let _ = child.kill().await;
                if let Some(pid) = pid {
                    process::registry().mark_exited(pid, None);
                }
                Ok(serde_json::json!({
                    "success": false,
                    "call_id": call_id,
                    "error": format!("Command execution failed: {}", e),
                    "pid": pid,
                    "log_path": log_path.to_string_lossy(),
                }))
            }
            Err(_) => {
                if timeout_action == "kill" {
                    // 显式 kill：超时立即终止
                    let _ = child.kill().await;
                    if let Some(pid) = pid {
                        process::registry().mark_exited(pid, None);
                    }
                    return Ok(serde_json::json!({
                        "success": false,
                        "status": "timeout",
                        "timeout": true,
                        "killed": true,
                        "timeout_ms": timeout_ms,
                        "call_id": call_id,
                        "pid": pid,
                        "log_path": log_path.to_string_lossy(),
                        "error": format!(
                            "Command timed out after {} ms and was killed",
                            timeout_ms
                        )
                    }));
                }
                // 默认 detach：超时不 kill，把进程交还调用方（shell_status 查询 / shell_kill 终止）
                Ok(serde_json::json!({
                    "success": false,
                    "status": "timeout",
                    "timeout": true,
                    "timeout_ms": timeout_ms,
                    "call_id": call_id,
                    "pid": pid,
                    "log_path": log_path.to_string_lossy(),
                    "message": "进程仍在运行，可用 shell_status 查询或 shell_kill 终止"
                }))
            }
        }
    }

    fn po(&self) -> &ToolPo {
        &self.po
    }
}

/// Get the appropriate shell command based on platform.
fn shell_command() -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/C");
        cmd
    } else {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c");
        cmd
    }
}
