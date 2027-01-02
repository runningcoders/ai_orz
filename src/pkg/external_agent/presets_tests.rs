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
    assert!(
        inv.args
            .iter()
            .any(|a| a.starts_with("请先读取以下任务书文件")),
        "oversized prompt must be replaced by a spill instruction：{:?}",
        inv.args
    );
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
fn workbuddy_code_uses_argv_prompt_and_minimal_permission() {
    let inv = workbuddy_code_invocation(&cli_config("codebuddy"), "任务书").unwrap();
    // 默认档 = 工作区可写：`-y`（全放行）已从前缀移除；`--sandbox` 已彻底删除
    // （它是「跑在容器/E2B 沙箱」开关且带可选参数，会吃掉紧随其后的 prompt → 挂死；
    //  2027-01-02 真机实测）。默认档改由 `--permission-mode auto` + `--tools` 白名单表达。
    assert_eq!(
        inv.args,
        vec![
            "-p",
            "--output-format",
            "text",
            "--permission-mode",
            "auto",
            "--tools",
            "Read,Glob,Grep,Write,Edit",
            "任务书",
            "--extra"
        ]
    );
    assert!(
        !inv.args.iter().any(|a| a == "-y"),
        "WorkBuddy 默认档不得产出 -y（放行类参数）"
    );
    assert!(
        !inv.args.iter().any(|a| a.contains("--sandbox")),
        "WorkBuddy 任何档位都不得出现 --sandbox（吃 prompt + 语义不是权限档）"
    );
    assert_eq!(inv.stdin, None);
}

#[test]
fn trae_uses_exec_with_skip_git_repo_check() {
    let inv = trae_invocation(&cli_config("traecli"), "任务书").unwrap();
    // 默认档 = 工作区可写：统一由 tier_args 产出 `-s workspace-write`
    assert_eq!(
        inv.args,
        vec![
            "exec",
            "--skip-git-repo-check",
            "-s",
            "workspace-write",
            "任务书",
            "--extra"
        ]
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
            permission_tier: Some(PermissionTier::FullAccess),
            output_format: Some("json".into()),
            add_dirs: Some(vec!["/tmp/a".into(), "/tmp/b".into()]),
            skip_git_repo_check: Some(true),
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
            "--dangerously-bypass-approvals-and-sandbox",
            "--json",
            "--add-dir",
            "/tmp/a",
            "--add-dir",
            "/tmp/b",
            "--skip-git-repo-check",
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
            permission_tier: Some(PermissionTier::FullAccess),
            output_format: Some("json".into()),
            max_turns: Some(10),
            max_budget_usd: Some(1.5),
            add_dirs: Some(vec!["/tmp/a".into()]),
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
            "--dangerously-skip-permissions",
            "--output-format",
            "json",
            "--max-turns",
            "10",
            "--max-budget-usd",
            "1.5",
            "--add-dir",
            "/tmp/a",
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
            permission_tier: Some(PermissionTier::WorkspaceWrite),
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
            "--output-format",
            "text",
            "--model",
            "claude-sonnet",
            "--permission-mode",
            "auto",
            "--tools",
            "Read,Glob,Grep,Write,Edit",
            "--max-turns",
            "20",
            // 没有 --max-budget-usd：CodeBuddy 无此选项（真机 `unknown option` → exit 1）
            // `--add-dir` 走等号形式：空格形式是变长参数会吃掉 prompt
            "--add-dir=/tmp/a",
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
            permission_tier: Some(PermissionTier::WorkspaceWrite),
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
            permission_tier: Some(PermissionTier::ReadOnly),
            ..Default::default()
        },
    );
    let inv = codex_invocation(&config, "任务书").unwrap();
    assert_eq!(inv.args, vec!["exec", "-", "-s", "read-only", "--extra"]);

    let mut config = cli_config("claude");
    with_options(
        &mut config,
        ExternalCliOptions {
            permission_tier: Some(PermissionTier::FullAccess),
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
            permission_tier: Some(PermissionTier::FullAccess),
            ..Default::default()
        },
    );
    let inv = workbuddy_code_invocation(&config, "任务书").unwrap();
    assert_eq!(inv.args.iter().filter(|a| a.as_str() == "-y").count(), 1);
}

// ==================== 权限档位映射完整性 ====================

/// 完整性测试：每个 CLI 家族 × 每个标准档位逐组断言
///
/// 参照 `every_tts_provider_maps_standard_voice_style`：漏配（空参数）即失败；
/// 且**只读档不得产出任何放行类参数**，防漏配退化成默认放行。
#[test]
fn every_cli_flavor_maps_every_permission_tier() {
    for &flavor in ALL_CLI_FLAVORS {
        for &tier in PermissionTier::ALL {
            let args = tier_args(flavor, tier);
            assert!(
                !args.is_empty(),
                "CLI 家族 {flavor:?} 的标准档位 {tier:?} 未映射出任何参数（漏配 = 默认放行）"
            );
            for arg in &args {
                assert!(
                    !arg.is_empty(),
                    "CLI 家族 {flavor:?} 的标准档位 {tier:?} 产出了空参数"
                );
            }
            if tier == PermissionTier::ReadOnly {
                for permissive in PERMISSIVE_ARGS {
                    assert!(
                        !args.iter().any(|a| a == permissive),
                        "只读档不得产出放行类参数：{flavor:?} → {args:?} 含 {permissive}"
                    );
                }
            }
        }
    }
    // 4 家族 × 3 档位 = 12 组，逐组已断言
    assert_eq!(ALL_CLI_FLAVORS.len() * PermissionTier::ALL.len(), 12);
}

/// 只读档在**真实 invocation** 里也不得出现放行类参数（不只映射函数层面）
#[test]
fn read_only_tier_never_yields_permissive_args_in_invocation() {
    for (flavor, build) in [
        (
            CliFlavor::Codex,
            codex_invocation as fn(&ExternalAgentConfig, &str) -> Result<CliInvocation>,
        ),
        (CliFlavor::Claude, claude_code_invocation),
        (CliFlavor::WorkBuddy, workbuddy_code_invocation),
        (CliFlavor::Trae, trae_invocation),
    ] {
        let mut config = cli_config("whatever");
        with_options(
            &mut config,
            ExternalCliOptions {
                permission_tier: Some(PermissionTier::ReadOnly),
                ..Default::default()
            },
        );
        let inv = build(&config, "任务书").unwrap();
        for permissive in PERMISSIVE_ARGS {
            assert!(
                !inv.args.iter().any(|a| a == permissive),
                "{flavor:?} 只读档产出了放行类参数 {permissive}：{:?}",
                inv.args
            );
        }
        assert!(
            inv.args
                .iter()
                .any(|a| a == "-s" || a == "--permission-mode"),
            "{flavor:?} 只读档必须显式声明只读权限：{:?}",
            inv.args
        );
    }
}

/// 完全放行档必须显式产出放行类参数（否则「完全放行」是静默失效）
#[test]
fn full_access_tier_yields_permissive_args_for_every_flavor() {
    for &flavor in ALL_CLI_FLAVORS {
        let args = tier_args(flavor, PermissionTier::FullAccess);
        let has_permissive = args.iter().any(|a| PERMISSIVE_ARGS.iter().any(|p| a == p));
        assert!(
            has_permissive,
            "CLI 家族 {flavor:?} 的完全放行档未产出任何放行类参数：{args:?}"
        );
    }
}

/// invocation 参数里是否出现 needle 这段连续窗口
fn contains_window(haystack: &[String], needle: &[String]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|w| w.iter().zip(needle).all(|(a, b)| a == b))
}

fn invocation_for(flavor: CliFlavor, options: ExternalCliOptions) -> CliInvocation {
    let mut config = cli_config("whatever");
    with_options(&mut config, options);
    match flavor {
        CliFlavor::Codex => codex_invocation(&config, "任务书").unwrap(),
        CliFlavor::Claude => claude_code_invocation(&config, "任务书").unwrap(),
        CliFlavor::WorkBuddy => workbuddy_code_invocation(&config, "任务书").unwrap(),
        CliFlavor::Trae => trae_invocation(&config, "任务书").unwrap(),
    }
}

/// 未指定档位 = 工作区可写（默认档，不是放行）；显式档位原样生效
#[test]
fn unspecified_tier_defaults_to_workspace_write() {
    assert_eq!(DEFAULT_PERMISSION_TIER, PermissionTier::WorkspaceWrite);
    for &flavor in ALL_CLI_FLAVORS {
        let inv = invocation_for(flavor, ExternalCliOptions::default());
        assert!(
            contains_window(
                &inv.args,
                &tier_args(flavor, PermissionTier::WorkspaceWrite)
            ),
            "{flavor:?} 未指定档位应产出默认档 workspace_write：{:?}",
            inv.args
        );
        for permissive in PERMISSIVE_ARGS {
            assert!(
                !inv.args.iter().any(|a| a == permissive),
                "{flavor:?} 默认档不得产出放行类参数 {permissive}：{:?}",
                inv.args
            );
        }
        for &tier in PermissionTier::ALL {
            let inv = invocation_for(
                flavor,
                ExternalCliOptions {
                    permission_tier: Some(tier),
                    ..Default::default()
                },
            );
            assert!(
                contains_window(&inv.args, &tier_args(flavor, tier)),
                "{flavor:?} 显式档位 {tier:?} 未被翻译进 argv：{:?}",
                inv.args
            );
        }
    }
}

/// 契约里没有厂商权限字段了：发旧字段既不能反序列化进契约，也不能放大权限
///
/// serde 默认忽略未知键（前端旧版本发来的键不会 400），但它们**进不了**
/// `ExternalCliOptions` 的字段集与 JSON Schema，因此不可能影响档位。
#[test]
fn vendor_permission_fields_are_gone_from_contract_and_cannot_widen_tier() {
    let json = r#"{
        "permission_mode": "bypassPermissions",
        "sandbox": "workspace-write",
        "approval_policy": "never",
        "dangerously_skip_permissions": true
    }"#;
    let options: ExternalCliOptions = serde_json::from_str(json).unwrap();
    assert_eq!(options.permission_tier, None);
    // 旧字段一个都进不来 → 档位仍落默认 WorkspaceWrite，绝不会被放大成 FullAccess
    for &flavor in ALL_CLI_FLAVORS {
        let inv = invocation_for(flavor, options.clone());
        assert!(
            contains_window(
                &inv.args,
                &tier_args(flavor, PermissionTier::WorkspaceWrite)
            ),
            "{flavor:?} 带旧字段的请求必须仍走默认档：{:?}",
            inv.args
        );
        for permissive in PERMISSIVE_ARGS {
            assert!(
                !inv.args.iter().any(|a| a == permissive),
                "{flavor:?} 旧字段把档位放大成了放行参数 {permissive}：{:?}",
                inv.args
            );
        }
    }

    // 契约字段集：只有 permission_tier，四个旧字段名不得再出现
    let schema = serde_json::to_value(schemars::schema_for!(ExternalCliOptions)).unwrap();
    let field_names: Vec<String> = schema
        .get("properties")
        .and_then(|p| p.as_object())
        .expect("JSON Schema 必须有 properties")
        .keys()
        .cloned()
        .collect();
    assert!(field_names.contains(&"permission_tier".to_string()));
    for removed in [
        "permission_mode",
        "sandbox",
        "approval_policy",
        "dangerously_skip_permissions",
    ] {
        assert!(
            !field_names.contains(&removed.to_string()),
            "旧权限字段 {removed} 仍在契约里（应连注释一起删除）"
        );
    }
    // 序列化也不得吐出旧字段名
    let serialized = serde_json::to_string(&options).unwrap();
    for removed in [
        "permission_mode",
        "sandbox",
        "approval_policy",
        "dangerously_skip_permissions",
    ] {
        assert!(!serialized.contains(removed));
    }
}

/// 新字段可反序列化，且线缆编码为 snake_case
#[test]
fn permission_tier_deserializes_from_snake_case_wire_code() {
    let options: ExternalCliOptions =
        serde_json::from_str(r#"{"permission_tier": "workspace_write"}"#).unwrap();
    assert_eq!(
        options.permission_tier,
        Some(PermissionTier::WorkspaceWrite)
    );
    let options: ExternalCliOptions =
        serde_json::from_str(r#"{"permission_tier": "read_only"}"#).unwrap();
    assert_eq!(options.permission_tier, Some(PermissionTier::ReadOnly));
}

/// 未设 permission_tier 时序列化不输出该键（缺省即默认档 WorkspaceWrite）
#[test]
fn permission_tier_is_skipped_when_none() {
    let options = ExternalCliOptions::default();
    let json = serde_json::to_string(&options).unwrap();
    assert!(!json.contains("permission_tier"));
    let options = ExternalCliOptions {
        permission_tier: Some(PermissionTier::ReadOnly),
        ..Default::default()
    };
    let json = serde_json::to_string(&options).unwrap();
    assert!(json.contains("\"permission_tier\":\"read_only\""));
}

/// WorkBuddy 前缀不再写死 `-y`：默认档走最小权限路径
#[test]
fn workbuddy_prefix_has_no_hardcoded_y() {
    let inv = workbuddy_code_invocation(&cli_config("codebuddy"), "任务书").unwrap();
    assert_eq!(inv.args.iter().filter(|a| a.as_str() == "-y").count(), 0);
    // 完全放行档才产出 -y，且恰好一条
    let mut config = cli_config("codebuddy");
    with_options(
        &mut config,
        ExternalCliOptions {
            permission_tier: Some(PermissionTier::FullAccess),
            ..Default::default()
        },
    );
    let inv = workbuddy_code_invocation(&config, "任务书").unwrap();
    assert_eq!(inv.args.iter().filter(|a| a.as_str() == "-y").count(), 1);
}

// ==================== 失败可见：is_error + 无输出分类 ====================

/// Claude 单对象结果带 `is_error: true` → 按失败处理，**不得**把错误文本当交付结果
#[test]
fn structured_output_is_error_true_is_failure_not_delivery() {
    let err = parse_structured_output(
        r#"{"type":"result","subtype":"error","is_error":true,"result":"Invalid API key · Please run /login"}"#,
    )
    .expect_err("is_error=true must fail");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliAuthOrQuota);
    let field = err
        .field
        .as_ref()
        .expect("reported failure must carry field");
    assert!(
        field
            .get("error_snippet")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains("Invalid API key"))
    );
}

/// 不命中鉴权/限额的 is_error 归「结构化自报失败」类，同样是失败
#[test]
fn structured_output_is_error_without_auth_signal_is_reported_error() {
    let err = parse_structured_output(
        r#"{"type":"result","is_error":true,"result":"Error: tool execution aborted"}"#,
    )
    .expect_err("is_error=true must fail");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliReportedError);
}

/// is_error:false 的正常结果照旧交付
#[test]
fn structured_output_is_error_false_still_delivers() {
    assert_eq!(
        parse_structured_output(r#"{"type":"result","is_error":false,"result":"交付文本"}"#)
            .unwrap(),
        "交付文本"
    );
}

/// JSONL 事件流：中间/末尾出现 is_error:true 即按失败处理
#[test]
fn structured_jsonl_is_error_true_is_failure() {
    let stdout = concat!(
        "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"先说了一句\"}}\n",
        "{\"type\":\"result\",\"is_error\":true,\"result\":\"You've hit your usage limit\"}\n"
    );
    let err = parse_structured_output(stdout).expect_err("jsonl is_error must fail");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliAuthOrQuota);
}

/// 嵌套在 message.content[] 里的 is_error（工具结果失败）不是 CLI 自报失败
#[test]
fn nested_tool_result_is_error_is_not_cli_failure() {
    let stdout = r#"{"type":"assistant","message":{"content":[{"type":"tool_result","is_error":true,"content":"工具失败"}]}}"#;
    let err = parse_structured_output(stdout).expect_err("no delivery text");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliNoOutput);
}

/// 正常退出但 stdout 为空（text 格式）→ 「无输出」分类
#[test]
fn empty_text_stdout_is_no_output_class() {
    let config = cli_config("claude");
    let err = parse_cli_output("   \n ", &config).expect_err("empty stdout must fail");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliNoOutput);
}

/// 结构化输出里找不到任何交付文本 → 「无输出」分类（不是 Internal）
#[test]
fn structured_output_without_text_is_no_output_class() {
    let err = parse_structured_output(r#"{"type":"thread.started"}"#).expect_err("no text");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliNoOutput);
}

/// Trae `--json` 入口同样按 is_error 判失败
#[test]
fn trae_json_is_error_true_is_failure() {
    let err = parse_trae_json_output(r#"{"is_error":true,"result":"quota exceeded"}"#)
        .expect_err("is_error must fail");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliAuthOrQuota);
}

// ==================== T6：CodeBuddy 真机校准（2027-01-02） ====================

/// WorkBuddy 三档**永不出现** `--sandbox`
///
/// 真机实测：`--sandbox [url]` 带可选参数，把紧随其后的 prompt 当 url 吃掉 →
/// 默认档直接挂死（45s 无输出）；且它的语义是「跑在 Docker/E2B 沙箱里」，
/// 根本不是权限档位。
#[test]
fn workbuddy_never_emits_sandbox_flag() {
    for &tier in PermissionTier::ALL {
        let args = tier_args(CliFlavor::WorkBuddy, tier);
        assert!(
            !args.iter().any(|a| a.contains("sandbox")),
            "WorkBuddy {tier:?} 档出现了 sandbox 类参数：{args:?}"
        );
        let inv = invocation_for(
            CliFlavor::WorkBuddy,
            ExternalCliOptions {
                permission_tier: Some(tier),
                ..Default::default()
            },
        );
        assert!(
            !inv.args.iter().any(|a| a.contains("sandbox")),
            "WorkBuddy {tier:?} 档 invocation 里出现了 sandbox 类参数：{:?}",
            inv.args
        );
    }
}

/// WorkBuddy ReadOnly / WorkspaceWrite 两档的 `--tools` 白名单是**闭合**的
///
/// 真机实测（codebuddy 2.193.0，`-p --output-format text`）：
/// - `--permission-mode auto --tools 'Read,Glob,Grep'` → 读通 / 写拒 / Bash 拒
/// - `--permission-mode auto --tools 'Read,Glob,Grep,Write,Edit'` → 读写通 / Bash 拒
/// - 而 `--permission-mode auto` **单用**实测放开读+写+Bash（等于全放开）
///
/// 由此：这两档的「不放行」完全依赖白名单裁剪——白名单一旦漏进 Write/Edit/Bash
/// （或 Bash 类），只读档会静默变成放行。本测试钉住这个守卫。
#[test]
fn workbuddy_read_only_tier_whitelist_is_closed() {
    let readonly = tier_args(CliFlavor::WorkBuddy, PermissionTier::ReadOnly);
    let readonly_tools = workbuddy_tools_whitelist(&readonly);
    assert!(
        !readonly_tools.is_empty(),
        "只读档必须声明 --tools 白名单：{readonly:?}"
    );
    for forbidden in [
        "Write",
        "Edit",
        "Bash",
        "PowerShell",
        "Agent",
        "NotebookEdit",
    ] {
        assert!(
            !readonly_tools.contains(&forbidden.to_string()),
            "只读档白名单不得含 {forbidden}：{readonly_tools:?}"
        );
    }
    assert!(
        readonly_tools.contains(&"Read".to_string()),
        "只读档白名单必须含 Read：{readonly_tools:?}"
    );
    // `--permission-mode auto` 在 CodeBuddy 里单用=全放开 ⇒ 必须配白名单一起出现
    assert!(
        readonly
            .windows(2)
            .any(|w| w[0] == "--permission-mode" && w[1] == "auto"),
        "只读档的权限模式必须显式是 auto：{readonly:?}"
    );

    let ww = tier_args(CliFlavor::WorkBuddy, PermissionTier::WorkspaceWrite);
    let ww_tools = workbuddy_tools_whitelist(&ww);
    assert!(
        ww_tools.contains(&"Write".to_string()),
        "工作区可写档必须有 Write：{ww:?}"
    );
    assert!(
        !ww_tools.contains(&"Bash".to_string()),
        "工作区可写档不得含 Bash（实测白名单裁剪到无 shell）：{ww:?}"
    );
}

/// 从 tier_args 里取 `--tools` 的值（逗号分隔 → 集合）
fn workbuddy_tools_whitelist(args: &[String]) -> Vec<String> {
    args.windows(2)
        .find(|w| w[0] == "--tools")
        .map(|w| w[1].split(',').map(str::to_string).collect())
        .unwrap_or_default()
}

/// WorkBuddy 不再发 `--max-budget-usd`：CodeBuddy 没有该选项（真机 exit 1）
/// Claude 保持原样仍发（既有断言 claude_options_mapped_to_print_flags 覆盖）
#[test]
fn workbuddy_never_emits_max_budget_usd_but_claude_keeps_it() {
    let options = ExternalCliOptions {
        max_budget_usd: Some(2.0),
        ..Default::default()
    };
    let wb = invocation_for(CliFlavor::WorkBuddy, options.clone());
    assert!(
        !wb.args.iter().any(|a| a == "--max-budget-usd"),
        "WorkBuddy 不得发 --max-budget-usd（CodeBuddy 无此选项）：{:?}",
        wb.args
    );
    let claude = invocation_for(CliFlavor::Claude, options);
    assert!(
        claude
            .args
            .windows(2)
            .any(|w| w[0] == "--max-budget-usd" && w[1] == "2"),
        "Claude 必须保留 --max-budget-usd：{:?}",
        claude.args
    );
}

/// WorkBuddy 的 `--add-dir` 走等号形式，且 prompt 仍在 argv 末尾
///
/// 真机实测：`--add-dir /tmp/cb_probe 'prompt'` 把 prompt 当目录吃掉
/// （输出 `/private/tmp/cb_probe/Reply with exactly: PONG not found`）；
/// `--add-dir=/tmp/cb_probe 'prompt'` 正常返回 PONG。
#[test]
fn workbuddy_add_dir_uses_equals_form_and_prompt_stays_last() {
    let mut config = cli_config("codebuddy");
    with_options(
        &mut config,
        ExternalCliOptions {
            add_dirs: Some(vec!["/tmp/a".into(), "/tmp/b".into()]),
            ..Default::default()
        },
    );
    let inv = workbuddy_code_invocation(&config, "任务书").unwrap();
    assert!(
        inv.args.iter().any(|a| a == "--add-dir=/tmp/a"),
        "缺 --add-dir=/tmp/a：{:?}",
        inv.args
    );
    assert!(
        inv.args.iter().any(|a| a == "--add-dir=/tmp/b"),
        "缺 --add-dir=/tmp/b：{:?}",
        inv.args
    );
    assert!(
        !inv.args.iter().any(|a| a == "--add-dir"),
        "不得再出现空格式 --add-dir（变长参数会吃 prompt）：{:?}",
        inv.args
    );
    // prompt 必须在 argv 最尾部：任何变长参数若排在它之后都会把它吃掉
    let prompt_pos = inv
        .args
        .iter()
        .position(|a| a == "任务书")
        .expect("prompt 必须在 argv 里");
    let extra_pos = inv
        .args
        .iter()
        .position(|a| a == "--extra")
        .expect("config args 仍在 argv 里");
    assert!(prompt_pos < extra_pos);
    // prompt 前面那个参数不能是「可能吃值」的裸 flag
    assert!(
        inv.args[..prompt_pos]
            .last()
            .is_some_and(|a| a.starts_with("--add-dir=") || !a.starts_with("--")),
        "prompt 紧前一个参数可疑（可能是变长 flag）：{:?}",
        inv.args
    );
}

/// CodeBuddy `--output-format json` 是 **pretty-printed 多行 JSON 数组**
///
/// 真机样本（173 行 / 15.5KB，顶层 `[ … ]`，5 个元素，末元素
/// `{"type":"result","subtype":"success","is_error":false,"result":"PONG",…}`）。
/// 旧实现只认「单对象 / 逐行 JSONL」：数组每一行都不是完整 JSON → 全部跳过 →
/// 误报 `ExternalCliNoOutput`。
#[test]
fn pretty_printed_json_array_output_is_parsed() {
    // 真机样本形状（缩进/字段裁剪，顶层结构与末元素 result 原样）
    let stdout = r#"[
  {
    "type": "message",
    "role": "user",
    "content": [
      {
        "type": "input_text",
        "text": "<system-reminder>...</system-reminder>"
      }
    ]
  },
  {
    "type": "file-history-snapshot",
    "messageId": "m1",
    "snapshot": {}
  },
  {
    "type": "reasoning",
    "content": [],
    "rawContent": [
      {
        "type": "reasoning_text",
        "text": "The user wants exactly PONG."
      }
    ]
  },
  {
    "type": "message",
    "role": "assistant",
    "content": [
      {
        "type": "output_text",
        "text": "PONG"
      }
    ]
  },
  {
    "type": "result",
    "subtype": "success",
    "is_error": false,
    "result": "PONG",
    "session_id": "01a2d689-9414-78d0-ba9e-1884e8891f75",
    "duration_ms": 2599,
    "num_turns": 3,
    "usage": {
      "input_tokens": 26049,
      "output_tokens": 17
    },
    "permission_denials": []
  }
]"#;
    assert_eq!(
        parse_structured_output(stdout).unwrap(),
        "PONG",
        "pretty JSON 数组里的 result.result 必须被取出（旧实现误报 ExternalCliNoOutput）"
    );
    // 同一份形状走 parse_cli_output（output_format=json）也要通
    let mut config = cli_config("codebuddy");
    with_options(
        &mut config,
        ExternalCliOptions {
            output_format: Some("json".into()),
            ..Default::default()
        },
    );
    assert_eq!(parse_cli_output(stdout, &config).unwrap(), "PONG");
}

/// json 数组里末元素 `is_error:true` → 按失败走，不把错误文本当交付
#[test]
fn pretty_printed_json_array_with_is_error_true_fails() {
    let stdout = r#"[
  {
    "type": "message",
    "role": "assistant",
    "content": [{"type": "output_text", "text": "partial"}]
  },
  {
    "type": "result",
    "subtype": "error",
    "is_error": true,
    "result": "Invalid API key · Please run /login"
  }
]"#;
    let err = parse_structured_output(stdout).expect_err("is_error=true must fail");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliAuthOrQuota);
}

/// json 数组里没有可交付文本 → 仍是 ExternalCliNoOutput（不改旧分类语义）
#[test]
fn pretty_printed_json_array_without_result_is_no_output() {
    let stdout = r#"[
  {
    "type": "file-history-snapshot",
    "snapshot": {}
  }
]"#;
    let err = parse_structured_output(stdout).expect_err("no delivery text");
    assert_eq!(err.code, common::error::ErrorCode::ExternalCliNoOutput);
}
