//! 声明式 Shell 工具运行时
//!
//! 与 HTTP 工具同构的「数据库注册 + 配置驱动」模式：`ToolPo.config` 存储
//! JSON 序列化的 [`ShellToolConfig`]，registry 把持久化元数据构造成可执行的
//! [`ShellCoreTool`]。给模型不熟的命令用——模型对着结构化参数 schema 传参，
//! 而不是猜 CLI flags。
//!
//! # 安全边界
//!
//! - **argv 逐项传递，不经 `sh -c`**：参数填充模板后作为独立 argv 项直接
//!   exec，空白/元字符无解释歧义，命令注入结构性不可能
//! - **program 固定**：可执行文件由配置期声明，模型只能在参数 schema 约束
//!   下填充 `{{args.x}}` 占位符，不能指定要跑什么程序
//! - **复用 shell 拦截层**：执行前将渲染后的命令行过 `shell_policy::evaluate`
//!   （scope/危险命令/审计），与 shell_exec 同一套策略管线
//! - **复用 `pkg/process::exec`**：wait_with_output 防管道死锁、超时必终止

use crate::models::tool::{CoreTool, ToolPo};
use crate::pkg::process::{self, ExecOptions};
use crate::pkg::request_context::RequestContext;
use crate::pkg::tool_registry::http::{render_string_template, validate_args_schema};
use crate::pkg::tool_registry::policy_authorization_fusion as fusion;
use crate::pkg::tool_registry::shell_env;
use crate::pkg::tool_registry::shell_policy::{self, ShellPolicyInput};
use anyhow::anyhow;
use async_trait::async_trait;
use common::err;
use common::error::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// 默认执行超时：60s（对齐 `pkg/process::DEFAULT_EXEC_TIMEOUT`）
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;
/// 硬上限执行超时：10 分钟（对齐 `pkg/process::MAX_EXEC_TIMEOUT`）
pub const MAX_TIMEOUT_MS: u64 = 600_000;
/// stdout/stderr 截断上限（字符）：保护上下文不被海量输出淹没
const OUTPUT_TRUNCATE_CHARS: usize = 100_000;

/// 全局配置未初始化时的 base_root 兜底（测试环境）
pub fn test_fallback_base_root() -> PathBuf {
    std::env::temp_dir().join("ai_orz_test_base")
}

/// `ShellToolConfig` 已下沉至 [`common::config::ShellToolConfig`]（前后端共享 SSOT），此处仅转发兼容。
pub use common::config::ShellToolConfig;

/// 可执行的声明式 Shell 工具
#[derive(Debug, Clone)]
pub struct ShellCoreTool {
    po: ToolPo,
    config: ShellToolConfig,
    /// check 写入的 Env 注入值（单次实例，D22；值不进 args / trace）
    credential_injections: HashMap<String, String>,
}

impl ShellCoreTool {
    /// Build a shell core tool from a persistent ToolPo.
    pub fn from_po(po: ToolPo) -> Result<Self> {
        let config: ShellToolConfig = serde_json::from_value(po.config.clone())
            .map_err(|e| anyhow!("invalid shell tool config for {}: {}", po.id, e))?;
        validate_config(&config)
            .map_err(|e| anyhow!("invalid shell tool config for {}: {}", po.id, e))?;
        Ok(Self {
            po,
            config,
            credential_injections: HashMap::new(),
        })
    }

    pub fn config(&self) -> &ShellToolConfig {
        &self.config
    }
}

#[async_trait]
impl CoreTool for ShellCoreTool {
    async fn call(&self, ctx: RequestContext, args: Value) -> Result<Value> {
        execute_shell_call(
            &ctx,
            &self.config,
            self.po.parameters_schema.as_ref(),
            args,
            &self.credential_injections,
        )
        .await
        .map_err(|e| err!(ToolExecutionFailed, e.to_string()))
    }

    fn po(&self) -> &ToolPo {
        &self.po
    }

    fn credential_requirements(&self) -> Vec<common::models::CredentialRequirement> {
        self.config.credential_requirements.clone()
    }

    fn check(&mut self, resolved: &[crate::pkg::credential::ResolvedRequirement]) -> Result<()> {
        let mut injections = HashMap::with_capacity(resolved.len());
        for item in resolved {
            match &item.requirement.binding {
                // Shell 唯一合法注入点（配置期 validate_requirements 已限定，此处防御兜底）
                common::models::CredentialBinding::Env { name } => {
                    injections.insert(name.clone(), item.value.clone());
                }
                _ => {
                    return Err(err!(InvalidRequest, "Shell 工具仅支持环境变量凭据注入点"));
                }
            }
        }
        self.credential_injections = injections;
        Ok(())
    }
}

/// Create an executable shell tool from ToolPo.
pub fn create_tool(po: ToolPo) -> Result<Box<dyn CoreTool>> {
    Ok(Box::new(ShellCoreTool::from_po(po)?))
}

/// Validate a shell ToolPo without constructing the executable runtime.
///
/// Management APIs call this before persisting shell tool configs so invalid
/// definitions are rejected at configuration time, not only at runtime.
pub fn validate_tool_po_config(po: &ToolPo) -> Result<()> {
    let config: ShellToolConfig = serde_json::from_value(po.config.clone())
        .map_err(|e| anyhow!("invalid shell tool config for {}: {}", po.id, e))?;
    validate_config(&config)
}

async fn execute_shell_call(
    ctx: &RequestContext,
    config: &ShellToolConfig,
    parameters_schema: Option<&Value>,
    args: Value,
    credential_injections: &HashMap<String, String>,
) -> Result<Value> {
    validate_args_schema(parameters_schema, &args)?;

    // 模板渲染：占位符填充进 argv 项（逐项传递，无 shell 解释）
    let mut argv = Vec::with_capacity(config.args_template.len());
    for template in &config.args_template {
        argv.push(render_string_template(template, &args)?);
    }

    // 复用 shell 拦截层：scope/危险命令/审计与 shell_exec 同一套策略管线
    // （try_get 兜底：测试环境可能未初始化全局配置）
    let base_root = crate::config::try_get()
        .map(|cfg| cfg.base_data_path())
        .unwrap_or_else(|| std::env::temp_dir().join(".ai_orz"));
    let working_dir = config
        .working_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&base_root));
    let command = format!("{} {}", config.program, argv.join(" "));
    let policy_input = ShellPolicyInput {
        command: &command,
        working_dir: &working_dir,
        base_root: &base_root.to_string_lossy(),
        additional_allowed_paths: &[],
        user_id: ctx.user_id.as_deref(),
        agent_id: ctx.agent_id.as_deref(),
    };
    let verdict = shell_policy::evaluate(policy_input);
    // Shell 拦截策略执行留痕：与 shell_exec 同口径，命中 / 未命中都发。
    crate::pkg::aop::publish(ctx, shell_policy::exec_event(policy_input)).await;
    if let Some(blocking) = verdict.blocking {
        let reason = blocking.reason();
        match blocking {
            // 红线①：Deny 结构性不可解锁
            crate::pkg::policy::PolicyAction::Deny(_) => {
                return Ok(fusion::blocking_response(reason, None));
            }
            // 红线②：Confirm 经授权门层级推导
            crate::pkg::policy::PolicyAction::Confirm(_) => {
                let gate = crate::pkg::authorization::authorization_gate::gate();
                let command_text = format!("{} {}", config.program, argv.join(" "));
                let sig = crate::pkg::authorization::command_signature(&command_text);
                match fusion::confirm_with_authorization(
                    ctx,
                    gate,
                    verdict.blocking_rule.as_deref().unwrap_or("unknown"),
                    reason.to_string(),
                    &sig,
                )
                .await
                {
                    Ok(fusion::ConfirmOutcome::Released(release)) => {
                        crate::log_info!(
                            ctx,
                            "shell_tool",
                            authorization_id = release.authorization_id,
                            grant_id = release.grant_id,
                            "授权放行（Confirm 降级 Audit）"
                        );
                        // 放行 → 继续执行
                    }
                    Ok(fusion::ConfirmOutcome::Pending {
                        pending_id, reason, ..
                    }) => {
                        return Ok(fusion::blocking_response(&reason, Some(&pending_id)));
                    }
                    Err(e) => {
                        return Ok(fusion::blocking_response(&e.to_string(), None));
                    }
                }
            }
            other => {
                let reason = other.reason();
                return Ok(fusion::blocking_response(reason, None));
            }
        }
    }
    for (rule_id, reason) in verdict.audits {
        crate::log_info!(
            ctx,
            "shell_tool",
            tool_id = ctx.agent_id.as_deref().unwrap_or("-"),
            policy = rule_id,
            reason = reason,
            "声明式 shell 工具执行审计"
        );
    }

    let timeout_ms = config.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    // working_dir 不存在时先创建（对齐 shell_exec 行为；current_dir 缺失时
    // spawn 会报 ENOENT 且被误归因到 binary not found）
    if let Err(e) = tokio::fs::create_dir_all(&working_dir).await {
        return Err(anyhow!("create working_dir '{}' failed: {e}", working_dir.display()).into());
    }
    // 统一环境变量出口：PATH 补全（服务进程 PATH 常缺 node/cargo 等目录）
    // + 身份变量注入（与 shell_exec 一致，供 git commit-msg hook 读取）
    // 凭据值 / 对局变量只经 extra_env 进子进程 env，绝不进 args / trace（设计红线 2）；
    // shell_env::resolve 是三条子进程链路的唯一合法出口，不自行拼装 env。
    let mut extra_env = credential_injections.clone();
    for (name, template) in &config.env_injections {
        let value = common::config::render_injection_template(template, ctx.match_vars(), &args)
            .map_err(|msg| anyhow!("env injection {name}: {msg}"))?;
        extra_env.insert(name.clone(), value);
    }
    // 平台基础身份（与 shell_exec 同源：ctx 摊平，末位注入不可绕）
    let base_env = ctx.base_env();
    let env = shell_env::resolve(&shell_env::ShellEnvRequest {
        extra_env: Some(&extra_env),
        base_env: &base_env,
        ..Default::default()
    });
    let output = process::exec(
        &ExecOptions::new(&config.program, argv)
            .timeout(Duration::from_millis(timeout_ms))
            .current_dir(&working_dir)
            .envs(env.into_iter().collect()),
    )
    .await?;

    Ok(json!({
        "success": output.success,
        "exit_code": output.exit_code,
        "stdout": truncate_lossy(&output.stdout),
        "stderr": truncate_lossy(&output.stderr),
        "timed_out": output.timed_out,
    }))
}

fn truncate_lossy(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.chars().count() <= OUTPUT_TRUNCATE_CHARS {
        return text.into_owned();
    }
    let truncated: String = text.chars().take(OUTPUT_TRUNCATE_CHARS).collect();
    format!("{truncated}\n...[truncated]")
}

/// 构造期 + 调用前共用的配置校验
pub fn validate_config(config: &ShellToolConfig) -> Result<()> {
    let program = config.program.trim();
    if program.is_empty() {
        return Err(anyhow!("shell tool program is required").into());
    }
    if program.chars().any(|c| c.is_whitespace()) {
        return Err(anyhow!("shell tool program must not contain whitespace").into());
    }
    for template in &config.args_template {
        // 复用 HTTP 模板占位符校验（{{args.x}} 语法单一事实源）
        crate::pkg::tool_registry::http::validate_supported_placeholders(template)?;
    }
    if let Some(dir) = &config.working_dir {
        let path = PathBuf::from(dir);
        if !path.is_absolute() {
            return Err(anyhow!("shell tool working_dir must be an absolute path").into());
        }
    }
    let timeout_ms = config.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(anyhow!(
            "invalid shell timeout_ms: {} (must be 1..={})",
            timeout_ms,
            MAX_TIMEOUT_MS
        )
        .into());
    }
    // 配置期六规则（含 binding ↔ Shell scope）：本体在 common，前端预校验同源
    crate::pkg::credential::validate_requirements(
        &config.credential_requirements,
        common::models::CredentialRequirementScope::Shell,
    )?;
    // 对局变量环境注入：模板/敏感名 + 变量名 + AI_ORZ_ 保留前缀 + 凭据重名（common 单点）
    common::config::validate_shell_env_injections(config).map_err(|msg| anyhow!("{msg}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "shell_tool_tests.rs"]
mod tests;
