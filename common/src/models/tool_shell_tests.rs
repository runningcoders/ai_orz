//! 工具壳公共契约单测：schema 组装 / 参数解析 / 命名与唯一性校验

use super::*;
use serde_json::json;

fn schema_with(city_required: bool) -> Value {
    if city_required {
        json!({
            "type": "object",
            "properties": {
                "city": {"type": "string"},
                "days": {"type": "number"}
            },
            "required": ["city"]
        })
    } else {
        json!({
            "type": "object",
            "properties": {
                "city": {"type": "string"}
            }
        })
    }
}

#[test]
fn compose_shell_schema_keeps_two_fields_and_no_oneof() {
    let schema = schema_with(true);
    let specs = [
        ShellActionSpec {
            name: "weather",
            description: "查天气",
            parameters_schema: Some(&schema),
        },
        ShellActionSpec {
            name: "forecast",
            description: "查预报",
            parameters_schema: None,
        },
    ];

    let composed = compose_shell_schema(&specs);
    let properties = composed.get("properties").unwrap().as_object().unwrap();

    // 只允许 action / arguments 两个字段，绝不出现 oneOf
    assert_eq!(properties.len(), 2);
    assert!(properties.contains_key(ACTION_KEY));
    assert!(properties.contains_key(ARGUMENTS_KEY));
    assert!(composed.to_string().find("oneOf").is_none());

    let action = properties.get(ACTION_KEY).unwrap();
    // 业务子命令在前，系统 help 固定追加在末尾
    assert_eq!(
        action.get("enum").unwrap(),
        &json!(["weather", "forecast", HELP_ACTION])
    );
    let description = action.get("description").unwrap().as_str().unwrap();
    assert!(description.contains("weather — 查天气"));
    assert!(description.contains("city(string,必填)"));
    assert!(description.contains("days(number)"));
    assert!(description.contains(HELP_ACTION));
    assert_eq!(composed.get("required").unwrap(), &json!([ACTION_KEY]));
}

#[test]
fn parse_shell_args_returns_action_and_object_arguments() {
    let (action, arguments) = parse_shell_args(&json!({
        "action": "weather",
        "arguments": {"city": "上海"}
    }))
    .unwrap();
    assert_eq!(action, "weather");
    assert_eq!(arguments, json!({"city": "上海"}));
}

#[test]
fn parse_shell_args_defaults_missing_arguments_to_empty_object() {
    for args in [
        json!({"action": "ping"}),
        json!({"action": "ping", "arguments": null}),
    ] {
        let (action, arguments) = parse_shell_args(&args).unwrap();
        assert_eq!(action, "ping");
        assert_eq!(arguments, json!({}));
    }
}

#[test]
fn parse_shell_args_rejects_flat_business_keys_instead_of_silent_empty_call() {
    // 平铺传参不得退化成无参调用（否则下游收到空参数却显示成功）
    let err = parse_shell_args(&json!({"action": "weather", "city": "上海"})).unwrap_err();
    assert!(err.contains("arguments"), "unexpected: {err}");
    assert!(err.contains("city"), "unexpected: {err}");

    // 出站注入的调用附注不属于业务参数，必须放行
    let (action, arguments) = parse_shell_args(&json!({
        "action": "ping",
        "internal_intent": "先探活"
    }))
    .unwrap();
    assert_eq!(action, "ping");
    assert_eq!(arguments, json!({}));
}

#[test]
fn parse_shell_args_rejects_missing_action_and_non_object() {
    assert!(parse_shell_args(&json!({})).is_err());
    assert!(parse_shell_args(&json!({"action": ""})).is_err());
    assert!(parse_shell_args(&json!({"action": 42})).is_err());
    assert!(parse_shell_args(&json!({"action": "x", "arguments": [1]})).is_err());
    assert!(parse_shell_args(&json!("not-an-object")).is_err());
}

#[test]
fn validate_action_specs_rejects_empty_duplicate_and_bad_names() {
    assert!(validate_action_specs(&[]).is_err());

    let duplicate = [
        ShellActionSpec {
            name: "same",
            description: "",
            parameters_schema: None,
        },
        ShellActionSpec {
            name: "same",
            description: "",
            parameters_schema: None,
        },
    ];
    assert!(validate_action_specs(&duplicate).is_err());

    for bad in ["", "has space", "中文", "a/b", HELP_ACTION, "HELP"] {
        let specs = [ShellActionSpec {
            name: bad,
            description: "",
            parameters_schema: None,
        }];
        assert!(validate_action_specs(&specs).is_err(), "应拒绝 {bad}");
    }
}

#[test]
fn suggested_alias_is_always_a_valid_action_name() {
    // 远端名带点/斜杠/空格：非法字符就地替换，保留可读形态
    assert_eq!(suggest_action_alias("evernote.search"), "evernote_search");
    assert_eq!(suggest_action_alias("a/b c"), "a_b_c");
    // 与系统保留子命令同名（大小写不敏感）：追加后缀让位
    assert_eq!(suggest_action_alias("help"), "help_tool");
    assert_eq!(suggest_action_alias("HELP"), "HELP_tool");
    // 纯符号 / 空白：退化成可读兜底名，而不是一串下划线
    assert_eq!(suggest_action_alias("***"), "action");
    assert_eq!(suggest_action_alias("   "), "action");

    // 超长截断到上限，且每条建议都能通过命名校验
    let long = "x".repeat(ACTION_NAME_MAX_LEN + 20);
    let suggested = suggest_action_alias(&long);
    assert_eq!(suggested.chars().count(), ACTION_NAME_MAX_LEN);
    for remote in ["evernote.search", "help", "***", "a/b c", long.as_str()] {
        assert!(
            validate_action_name(&suggest_action_alias(remote)).is_ok(),
            "建议别名必须合法：{remote}"
        );
    }
}

#[test]
fn usage_guidance_tells_simple_calls_and_help_entry() {
    let guidance = shell_usage_guidance(7);
    assert!(guidance.contains("共 7 个"), "unexpected: {guidance}");
    assert!(guidance.contains(ACTION_KEY), "unexpected: {guidance}");
    assert!(guidance.contains(ARGUMENTS_KEY), "unexpected: {guidance}");
    assert!(guidance.contains(HELP_ACTION), "unexpected: {guidance}");
    // 引导只提数量与入口，不重复列子命令名（摘要在 action 参数描述里）
    assert!(!guidance.contains("weather"), "unexpected: {guidance}");
}

#[test]
fn help_renders_directory_and_action_detail() {
    let schema = schema_with(true);
    let specs = [
        ShellActionSpec {
            name: "weather",
            description: "查天气",
            parameters_schema: Some(&schema),
        },
        ShellActionSpec {
            name: "ping",
            description: "探活",
            parameters_schema: None,
        },
    ];

    // 目录：列出子命令 + 参数摘要，并给出 help 用法
    let directory = render_shell_help(&specs, None).unwrap();
    assert_eq!(directory["action_count"], 2);
    assert_eq!(directory["truncated"], false);
    assert_eq!(directory["actions"][0]["action"], "weather");
    assert!(
        directory["actions"][0]["parameters"]
            .as_str()
            .unwrap()
            .contains("city(string,必填)")
    );
    assert_eq!(directory["usage"]["action"], HELP_ACTION);

    // 指定子命令：返回完整 schema（含嵌套字段，这正是摘要无法承载的部分）
    let detail = render_shell_help(&specs, Some("weather")).unwrap();
    assert_eq!(detail["action"], "weather");
    assert_eq!(
        detail["parameters_schema"]["properties"]["city"]["type"],
        "string"
    );

    // 未知目标：给出有效取值
    let err = render_shell_help(&specs, Some("nope")).unwrap_err();
    assert!(err.contains("weather"), "unexpected: {err}");
    assert!(err.contains(HELP_ACTION), "unexpected: {err}");

    // 查询 help 自身：不报错，返回用法
    let self_help = render_shell_help(&specs, Some(HELP_ACTION)).unwrap();
    assert_eq!(self_help["action"], HELP_ACTION);
}

#[test]
fn help_directory_is_truncated_beyond_limit() {
    let schemas: Vec<Value> = (0..(HELP_DIRECTORY_LIMIT + 3))
        .map(|_| json!({"type": "object", "properties": {}}))
        .collect();
    let names: Vec<String> = (0..schemas.len()).map(|i| format!("action_{i}")).collect();
    let specs: Vec<ShellActionSpec<'_>> = names
        .iter()
        .zip(schemas.iter())
        .map(|(name, schema)| ShellActionSpec {
            name,
            description: "",
            parameters_schema: Some(schema),
        })
        .collect();

    let directory = render_shell_help(&specs, None).unwrap();
    assert_eq!(directory["truncated"], true);
    assert_eq!(directory["action_count"], HELP_DIRECTORY_LIMIT + 3);
    // 目录条数封顶，末条是截断说明
    assert_eq!(
        directory["actions"].as_array().unwrap().len(),
        HELP_DIRECTORY_LIMIT + 1
    );
    assert!(
        directory["actions"][HELP_DIRECTORY_LIMIT]["note"]
            .as_str()
            .unwrap()
            .contains("仅显示前")
    );
}

#[test]
fn validate_action_specs_checks_per_action_schema() {
    // 非法 schema（顶层非 object）应被同一道网关拦住
    let invalid = json!({"type": "string"});
    let specs = [ShellActionSpec {
        name: "bad",
        description: "",
        parameters_schema: Some(&invalid),
    }];
    assert!(validate_action_specs(&specs).is_err());
}

#[test]
fn unknown_action_message_lists_available_actions() {
    let message = unknown_action_message("nope", &["a", "b"]);
    assert!(message.contains("nope"));
    assert!(message.contains("a, b"));

    let empty = unknown_action_message("nope", &[]);
    assert!(empty.contains("尚未同步任何子命令"));
}
