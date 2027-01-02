//! 外部 Agent CLI 执行原语
//!
//! 把「一次派单」翻译成子进程调用：stdin 写任务书（可选）、stdout 读交付结果。
//! 仅依赖 `pkg::process` 与 `common::error`，不含任何业务语义。

use common::error::{Result, err};

/// 一次 CLI 派单的完整调用参数
#[derive(Debug, Clone)]
pub struct CliInvocation {
    /// 可执行程序
    pub program: String,
    /// 参数列表（逐项传递，不经 shell 解析）
    pub args: Vec<String>,
    /// 写入 stdin 后立即关闭；None 表示不接管 stdin
    pub stdin: Option<String>,
    /// 工作目录（绝对路径）
    pub work_dir: String,
    /// 附加环境变量
    pub env: Vec<(String, String)>,
    /// 超时（秒）
    pub timeout_secs: u64,
    /// 超长 argv 任务书落盘路径（派单结束后清理，避免完整上下文长期滞留）
    pub prompt_file: Option<std::path::PathBuf>,
}

/// 执行 CLI 派单，返回 stdout（已 trim）
pub async fn run_cli(agent_id: &str, invocation: &CliInvocation) -> Result<String> {
    let mut options =
        crate::pkg::process::ExecOptions::new(invocation.program.clone(), invocation.args.clone())
            .current_dir(&invocation.work_dir)
            .timeout(std::time::Duration::from_secs(invocation.timeout_secs));
    for (key, value) in &invocation.env {
        options = options.env(key, value);
    }
    if let Some(prompt) = &invocation.stdin {
        options = options.stdin(prompt.as_bytes().to_vec());
    }

    let output = crate::pkg::process::exec(&options).await;
    // 无论成败都清理临时任务书，且在任何 `?` 早退前执行
    if let Some(path) = &invocation.prompt_file {
        let _ = std::fs::remove_file(path);
    }
    let output = output.map_err(|e| {
        err!(
            Internal,
            "Agent {}: failed to spawn CLI command '{}': {}",
            agent_id,
            invocation.program,
            e
        )
    })?;

    if output.timed_out {
        // 超时分类由 failure 模块统一构造（ErrorCode::ExternalCliTimeout）；
        // 「超时保已产出输出」不在此处（归 pkg/process 流式原语那一单）。
        return Err(super::failure::timeout_error(
            agent_id,
            invocation.timeout_secs,
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.success {
        // 非零退出：带 exit_code 与 stderr 摘要的结构化错误，分类按诊断文本
        // 二次细分（鉴权/限额 → ExternalCliAuthOrQuota，否则 NonZeroExit）。
        return Err(super::failure::non_zero_exit_error(
            agent_id,
            output.exit_code,
            &stdout,
            &stderr,
        ));
    }
    Ok(stdout.trim().to_string())
}

/// 流式执行 CLI 派单（逐行回调；超时 / 取消时终止进程组并保留已产出的行）
///
/// 与 [`run_cli`] 的分工：`run_cli` 是老路径（等退出取整段 stdout，不动）；
/// 本函数是新路径的第一层薄封装，把 [`CliInvocation`] 翻成流式执行选项，
/// 事件解析仍留在调用方（[`super::events`] 负责）。
/// 返回的 [`StreamOutcome`] 里 `lines` 与回调收到的完全一致。
pub async fn run_cli_streaming<F>(
    agent_id: &str,
    invocation: &CliInvocation,
    cancel: Option<crate::pkg::process::CancelSignal>,
    on_line: F,
) -> Result<crate::pkg::process::StreamOutcome>
where
    F: FnMut(&crate::pkg::process::StreamLine),
{
    let mut options =
        crate::pkg::process::ExecOptions::new(invocation.program.clone(), invocation.args.clone())
            .current_dir(&invocation.work_dir)
            .timeout(std::time::Duration::from_secs(invocation.timeout_secs));
    for (key, value) in &invocation.env {
        options = options.env(key, value);
    }
    if let Some(prompt) = &invocation.stdin {
        options = options.stdin(prompt.as_bytes().to_vec());
    }

    let outcome = crate::pkg::process::exec_streaming(&options, cancel, on_line).await;
    // 无论成败都清理临时任务书，且在任何 `?` 早退前执行
    if let Some(path) = &invocation.prompt_file {
        let _ = std::fs::remove_file(path);
    }
    outcome.map_err(|e| {
        err!(
            Internal,
            "Agent {}: failed to spawn CLI command '{}': {}",
            agent_id,
            invocation.program,
            e
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::error::ErrorCode;
    use serde_json::Value;

    #[tokio::test]
    async fn test_run_cli_stdin_prompt() {
        let result = run_cli(
            "test",
            &CliInvocation {
                program: "cat".to_string(),
                args: vec![],
                stdin: Some("hello from stdin".to_string()),
                work_dir: "/tmp".to_string(),
                env: vec![],
                timeout_secs: 10,
                prompt_file: None,
            },
        )
        .await;
        assert_eq!(result.unwrap(), "hello from stdin");
    }

    #[tokio::test]
    async fn test_run_cli_non_zero_exit() {
        let result = run_cli(
            "test",
            &CliInvocation {
                program: "sh".to_string(),
                args: vec!["-c".to_string(), "echo boom >&2; exit 1".to_string()],
                stdin: None,
                work_dir: "/tmp".to_string(),
                env: vec![],
                timeout_secs: 10,
                prompt_file: None,
            },
        )
        .await;
        assert!(format!("{}", result.unwrap_err()).contains("boom"));
    }

    #[tokio::test]
    async fn test_run_cli_cleans_spilled_prompt_file() {
        let path = std::env::temp_dir().join(format!(
            "ai_orz_prompt_cleanup_test_{}.txt",
            std::process::id()
        ));
        std::fs::write(&path, "完整任务书").unwrap();
        let result = run_cli(
            "test",
            &CliInvocation {
                program: "sh".to_string(),
                args: vec!["-c".into(), "exit 0".into()],
                stdin: None,
                work_dir: "/tmp".to_string(),
                env: vec![],
                timeout_secs: 10,
                prompt_file: Some(path.clone()),
            },
        )
        .await;
        assert!(result.is_ok());
        assert!(!path.exists());
    }

    fn sh_invocation(script: &str, timeout_secs: u64) -> CliInvocation {
        CliInvocation {
            program: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            stdin: None,
            work_dir: "/tmp".to_string(),
            env: vec![],
            timeout_secs,
            prompt_file: None,
        }
    }

    #[tokio::test]
    async fn non_zero_exit_is_classified_with_exit_code_and_stderr_snippet() {
        let err = run_cli("test", &sh_invocation("echo boom >&2; exit 3", 10))
            .await
            .expect_err("non-zero exit must be an error");
        assert_eq!(err.code, ErrorCode::ExternalCliNonZeroExit);
        let field = err.field.as_ref().expect("non-zero exit must carry field");
        assert_eq!(field.get("exit_code").and_then(Value::as_i64), Some(3));
        assert_eq!(
            field.get("stderr_snippet").and_then(Value::as_str),
            Some("boom")
        );
        assert!(err.msg.contains("exit_code=3"));
    }

    #[tokio::test]
    async fn auth_or_quota_failure_is_classified_distinctly() {
        let err = run_cli(
            "test",
            &sh_invocation("echo 'Invalid API key provided' >&2; exit 1", 10),
        )
        .await
        .expect_err("auth failure must be an error");
        assert_eq!(err.code, ErrorCode::ExternalCliAuthOrQuota);
        // 细分不代表丢信息：exit_code 仍在
        let field = err.field.as_ref().expect("field");
        assert_eq!(field.get("exit_code").and_then(Value::as_i64), Some(1));
    }

    #[tokio::test]
    async fn timeout_is_classified_as_timeout() {
        let err = run_cli("test", &sh_invocation("sleep 5", 1))
            .await
            .expect_err("timeout must be an error");
        assert_eq!(err.code, ErrorCode::ExternalCliTimeout);
        let field = err.field.as_ref().expect("timeout must carry field");
        assert_eq!(field.get("timeout_secs").and_then(Value::as_u64), Some(1));
    }

    #[tokio::test]
    async fn streaming_path_yields_lines_and_cleans_prompt_file() {
        let path = std::env::temp_dir().join(format!(
            "ai_orz_prompt_cleanup_stream_test_{}.txt",
            std::process::id()
        ));
        std::fs::write(&path, "任务书").unwrap();
        let mut inv = sh_invocation("echo first; echo second; echo boom >&2", 10);
        inv.prompt_file = Some(path.clone());
        let mut seen: Vec<String> = Vec::new();
        let out = run_cli_streaming("test", &inv, None, |line| seen.push(line.text.clone()))
            .await
            .expect("stream should spawn");
        assert!(out.success);
        assert_eq!(seen, vec!["first", "second", "boom"]);
        assert!(!path.exists(), "流式路径也要清理临时任务书");
    }

    /// 流式路径超时：保留已产出行（「超时保输出」在 CLI 层的落点）
    #[tokio::test]
    async fn streaming_timeout_keeps_produced_lines() {
        let inv = sh_invocation("echo partial; sleep 30", 1);
        let out = run_cli_streaming("test", &inv, None, |_| {})
            .await
            .expect("stream should spawn");
        assert!(out.timed_out);
        assert!(out.lines.iter().any(|l| l.text == "partial"));
    }
}
