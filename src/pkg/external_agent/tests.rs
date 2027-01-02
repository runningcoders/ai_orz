use super::*;
use common::enums::ExternalAgentProtocol;

fn cli_config(command: &str) -> ExternalAgentConfig {
    ExternalAgentConfig::Cli {
        command: command.to_string(),
        args: vec![],
        work_dir: "/tmp".to_string(),
        env: vec![],
        timeout_secs: 10,
        prompt_template: None,
        options: Default::default(),
    }
}

#[test]
fn factory_maps_all_protocols() {
    let cases = [
        (ExternalAgentProtocol::GenericCli, "generic_cli"),
        (ExternalAgentProtocol::CodexCli, "codex_cli"),
        (ExternalAgentProtocol::ClaudeCodeCli, "claude_code_cli"),
        (
            ExternalAgentProtocol::WorkBuddyCodeCli,
            "workbuddy_code_cli",
        ),
        (ExternalAgentProtocol::TraeCli, "trae_cli"),
        (ExternalAgentProtocol::A2a, "a2a"),
    ];
    for (protocol, tag) in cases {
        assert_eq!(external_agent_provider(protocol).protocol_tag(), tag);
    }
}

#[tokio::test]
async fn generic_cli_dispatch_returns_stdout_text() {
    let client = reqwest::Client::new();
    let output = external_agent_provider(ExternalAgentProtocol::GenericCli)
        .dispatch(&client, "test-agent", "任务书", &cli_config("cat"))
        .await
        .unwrap();
    assert_eq!(output, "任务书");
}

/// 端到端：CLI 退出码 0 但结构化输出 is_error:true → dispatch 返回失败错误
#[tokio::test]
async fn dispatch_surfaces_structured_is_error_as_failure() {
    let mut config = cli_config("sh");
    if let ExternalAgentConfig::Cli { args, options, .. } = &mut config {
        *args = vec![
            "-c".to_string(),
            r#"echo '{"type":"result","is_error":true,"result":"Invalid API key"}'"#.to_string(),
        ];
        options.output_format = Some("json".into());
    }
    let client = reqwest::Client::new();
    // 走 GenericCli：args 原样透传，才能用 sh -c 模拟「退出码 0 + is_error:true」
    let err = external_agent_provider(ExternalAgentProtocol::GenericCli)
        .dispatch(&client, "test-agent", "任务书", &config)
        .await
        .expect_err("is_error=true must not be treated as delivery");
    assert_eq!(
        err.code,
        common::error::ErrorCode::ExternalCliAuthOrQuota,
        "is_error 必须按失败返回，且分类可供调用方判别"
    );
}

#[test]
fn provider_build_invocation_uses_vendor_protocol() {
    let inv = external_agent_provider(ExternalAgentProtocol::WorkBuddyCodeCli)
        .build_invocation(&cli_config("codebuddy"), "外部任务书")
        .unwrap();
    assert_eq!(inv.stdin, None);
    assert!(inv.args.contains(&"外部任务书".to_string()));
    // 默认档不再写死 -y（全放行）：走最小权限路径（--permission-mode auto + --tools 白名单）
    assert!(!inv.args.contains(&"-y".to_string()));
    assert!(
        !inv.args.iter().any(|a| a.contains("--sandbox")),
        "WorkBuddy 不得出现 --sandbox（吃 prompt + 语义不是权限档）"
    );
    assert!(inv.args.contains(&"auto".to_string()));
    assert!(inv.args.contains(&"--tools".to_string()));
    // prompt 必须在 argv 尾部（变长参数若在它之后会把它吃掉）
    assert_eq!(inv.args.last().map(String::as_str), Some("外部任务书"));
}
