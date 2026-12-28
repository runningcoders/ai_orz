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
        return Err(err!(
            Internal,
            "Agent {}: CLI command timed out after {} seconds",
            agent_id,
            invocation.timeout_secs
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.success {
        return Err(err!(
            Internal,
            "Agent {}: CLI command exited with status {:?}: stdout={}, stderr={}",
            agent_id,
            output.exit_code,
            stdout.trim(),
            stderr.trim()
        ));
    }
    Ok(stdout.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
