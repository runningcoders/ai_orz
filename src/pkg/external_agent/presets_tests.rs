use super::*;

fn cli_config(command: &str) -> ExternalAgentConfig {
    ExternalAgentConfig::Cli {
        command: command.to_string(),
        args: vec!["--extra".to_string()],
        work_dir: "/tmp".to_string(),
        env: vec![("K".to_string(), "V".to_string())],
        timeout_secs: 120,
        prompt_template: None,
        options: Default::default(),
    }
}

#[test]
fn default_invocation_passes_prompt_via_stdin() {
    let inv = default_invocation(&cli_config("aider"), "任务书").unwrap();
    assert_eq!(inv.program, "aider");
    assert_eq!(inv.args, vec!["--extra"]);
    assert_eq!(inv.stdin.as_deref(), Some("任务书"));
    assert_eq!(inv.timeout_secs, 120);
}

#[test]
fn prompt_template_is_not_applied_twice_in_protocol_layer() {
    let mut config = cli_config("aider");
    if let ExternalAgentConfig::Cli {
        prompt_template, ..
    } = &mut config
    {
        *prompt_template = Some("【任务】{prompt}".to_string());
    }
    let inv = default_invocation(&config, "写代码").unwrap();
    // 模板由 ExternalPromptBuilder 统一应用，协议层只做 argv/stdin 翻译
    assert_eq!(inv.stdin.as_deref(), Some("写代码"));
}

#[test]
fn oversized_argv_prompt_spills_to_file() {
    let prompt = "x".repeat(MAX_ARGV_PROMPT_BYTES + 100);
    let inv = workbuddy_code_invocation(&cli_config("codebuddy"), &prompt).unwrap();
    let arg = &inv.args[4];
    assert!(arg.starts_with("请先读取以下任务书文件"));
    let path = inv
        .prompt_file
        .as_ref()
        .expect("oversized prompt should spill");
    assert_eq!(std::fs::read_to_string(path).unwrap(), prompt);
    let _ = std::fs::remove_file(path);
}

#[test]
fn codex_uses_exec_dash_with_default_write_permission() {
    let inv = codex_invocation(&cli_config("codex"), "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec!["exec", "-", "-s", "workspace-write", "--extra"]
    );
    assert_eq!(inv.stdin.as_deref(), Some("任务书"));
}

#[test]
fn claude_code_uses_text_output_with_default_write_permission() {
    let inv = claude_code_invocation(&cli_config("claude"), "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec![
            "-p",
            "--output-format",
            "text",
            "--permission-mode",
            "acceptEdits",
            "--extra"
        ]
    );
    assert_eq!(inv.stdin.as_deref(), Some("任务书"));
}

#[test]
fn workbuddy_code_uses_argv_prompt_and_skip_permissions() {
    let inv = workbuddy_code_invocation(&cli_config("codebuddy"), "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec!["-p", "-y", "--output-format", "text", "任务书", "--extra"]
    );
    assert_eq!(inv.stdin, None);
}

#[test]
fn trae_uses_exec_with_skip_git_repo_check() {
    let inv = trae_invocation(&cli_config("traecli"), "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec!["exec", "--skip-git-repo-check", "任务书", "--extra"]
    );
    assert_eq!(inv.stdin, None);
}

fn with_options(config: &mut ExternalAgentConfig, options: ExternalCliOptions) {
    if let ExternalAgentConfig::Cli { options: slot, .. } = config {
        **slot = options;
    }
}

#[test]
fn codex_options_mapped_to_exec_flags() {
    let mut config = cli_config("codex");
    with_options(
        &mut config,
        ExternalCliOptions {
            model: Some("gpt-5".into()),
            reasoning_effort: Some("high".into()),
            sandbox: Some("workspace-write".into()),
            approval_policy: Some("never".into()),
            output_format: Some("json".into()),
            add_dirs: Some(vec!["/tmp/a".into(), "/tmp/b".into()]),
            skip_git_repo_check: Some(true),
            dangerously_skip_permissions: Some(true),
            ..Default::default()
        },
    );
    let inv = codex_invocation(&config, "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec![
            "exec",
            "-",
            "-m",
            "gpt-5",
            "-c",
            "model_reasoning_effort=\"high\"",
            "-s",
            "workspace-write",
            "-a",
            "never",
            "--json",
            "--add-dir",
            "/tmp/a",
            "--add-dir",
            "/tmp/b",
            "--skip-git-repo-check",
            "--dangerously-bypass-approvals-and-sandbox",
            "--extra",
        ]
    );
    assert_eq!(inv.stdin.as_deref(), Some("任务书"));
}

#[test]
fn claude_options_mapped_to_print_flags() {
    let mut config = cli_config("claude");
    with_options(
        &mut config,
        ExternalCliOptions {
            model: Some("opus".into()),
            reasoning_effort: Some("high".into()),
            permission_mode: Some("dontAsk".into()),
            output_format: Some("json".into()),
            max_turns: Some(10),
            max_budget_usd: Some(1.5),
            add_dirs: Some(vec!["/tmp/a".into()]),
            dangerously_skip_permissions: Some(true),
            ..Default::default()
        },
    );
    let inv = claude_code_invocation(&config, "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec![
            "-p",
            "--model",
            "opus",
            "--effort",
            "high",
            "--permission-mode",
            "dontAsk",
            "--output-format",
            "json",
            "--max-turns",
            "10",
            "--max-budget-usd",
            "1.5",
            "--add-dir",
            "/tmp/a",
            "--dangerously-skip-permissions",
            "--extra",
        ]
    );
    assert_eq!(inv.stdin.as_deref(), Some("任务书"));
}

#[test]
fn workbuddy_options_mapped_to_env_and_flags() {
    let mut config = cli_config("codebuddy");
    with_options(
        &mut config,
        ExternalCliOptions {
            model: Some("claude-sonnet".into()),
            reasoning_effort: Some("medium".into()),
            permission_mode: Some("acceptEdits".into()),
            sandbox: Some("on".into()),
            max_turns: Some(20),
            max_budget_usd: Some(2.0),
            add_dirs: Some(vec!["/tmp/a".into()]),
            ..Default::default()
        },
    );
    let inv = workbuddy_code_invocation(&config, "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec![
            "-p",
            "-y",
            "--output-format",
            "text",
            "--model",
            "claude-sonnet",
            "--permission-mode",
            "acceptEdits",
            "--sandbox",
            "--max-turns",
            "20",
            "--max-budget-usd",
            "2",
            "--add-dir",
            "/tmp/a",
            "任务书",
            "--extra",
        ]
    );
    assert!(
        inv.env
            .contains(&("CODEBUDDY_CODE_EFFORT_LEVEL".into(), "medium".into()))
    );
}

#[test]
fn trae_options_mapped_to_exec_flags() {
    let mut config = cli_config("traecli");
    with_options(
        &mut config,
        ExternalCliOptions {
            model: Some("gpt-5".into()),
            reasoning_effort: Some("high".into()),
            sandbox: Some("workspace-write".into()),
            approval_policy: Some("never".into()),
            output_format: Some("json".into()),
            ..Default::default()
        },
    );
    let inv = trae_invocation(&config, "任务书").unwrap();
    assert_eq!(
        inv.args,
        vec![
            "exec",
            "--skip-git-repo-check",
            "-m",
            "gpt-5",
            "-c",
            "model_reasoning_effort=\"high\"",
            "-s",
            "workspace-write",
            "--json",
            "任务书",
            "--extra",
        ]
    );
}

#[test]
fn parse_trae_json_extracts_result() {
    assert_eq!(
        parse_trae_json_output(r#"{"result":" 已完成 ","meta":{}}"#).unwrap(),
        "已完成"
    );
    assert_eq!(
        parse_trae_json_output(r#"{"content":"答案"}"#).unwrap(),
        "答案"
    );
    assert!(parse_trae_json_output(r#"{"ok":true}"#).is_err());
    assert!(parse_trae_json_output("not json").is_err());
}

#[test]
fn parse_structured_output_extracts_jsonl_agent_message() {
    let stdout = concat!(
        "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"第一步\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"最终交付\"}}\n",
        "{\"type\":\"turn.completed\"}\n"
    );
    assert_eq!(parse_structured_output(stdout).unwrap(), "最终交付");
}

#[test]
fn parse_cli_output_respects_output_format() {
    let mut config = cli_config("claude");
    let text_stdout = "纯文本交付";
    assert_eq!(
        parse_cli_output(text_stdout, &config).unwrap(),
        "纯文本交付"
    );
    with_options(
        &mut config,
        ExternalCliOptions {
            output_format: Some("json".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        parse_cli_output(r#"{"result":"结构化交付","session_id":"s1"}"#, &config).unwrap(),
        "结构化交付"
    );
}

#[test]
fn codex_reasoning_effort_is_escaped_as_toml_string() {
    let mut config = cli_config("codex");
    with_options(
        &mut config,
        ExternalCliOptions {
            reasoning_effort: Some(r#"hi"gh\level"#.into()),
            ..Default::default()
        },
    );
    let inv = codex_invocation(&config, "任务书").unwrap();
    assert!(
        inv.args
            .contains(&r#"model_reasoning_effort="hi\"gh\\level""#.to_string())
    );
    assert_eq!(toml_string_value("bad\nvalue"), None);
}

#[test]
fn default_write_permission_yields_to_explicit_options() {
    let mut config = cli_config("codex");
    with_options(
        &mut config,
        ExternalCliOptions {
            sandbox: Some("read-only".into()),
            ..Default::default()
        },
    );
    let inv = codex_invocation(&config, "任务书").unwrap();
    assert_eq!(inv.args, vec!["exec", "-", "-s", "read-only", "--extra"]);

    let mut config = cli_config("claude");
    with_options(
        &mut config,
        ExternalCliOptions {
            dangerously_skip_permissions: Some(true),
            ..Default::default()
        },
    );
    let inv = claude_code_invocation(&config, "任务书").unwrap();
    assert!(!inv.args.contains(&"--permission-mode".to_string()));
    assert!(
        inv.args
            .contains(&"--dangerously-skip-permissions".to_string())
    );
}

#[test]
fn workbuddy_does_not_duplicate_y_flag() {
    let mut config = cli_config("codebuddy");
    with_options(
        &mut config,
        ExternalCliOptions {
            dangerously_skip_permissions: Some(true),
            ..Default::default()
        },
    );
    let inv = workbuddy_code_invocation(&config, "任务书").unwrap();
    assert_eq!(inv.args.iter().filter(|a| a.as_str() == "-y").count(), 1);
}
