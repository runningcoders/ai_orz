//! 事件模型单测：两家 JSON/JSONL 解析 + 未知行不报错 + 未知计数

use super::*;

#[test]
fn codebuddy_full_stream_parses_into_unified_events() {
    let stdout = concat!(
        r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"先想一下"}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"我来改这个文件"}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu1","name":"Edit","input":{"path":"a.rs"}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"ok","is_error":false}]}}"#,
        "\n",
        r#"{"type":"result","is_error":false,"result":"改完了","session_id":"s1","usage":{"input_tokens":10,"output_tokens":5}}"#,
    );
    let (events, tally) = parse_event_stream(CliEventFamily::CodeBuddy, stdout);
    assert_eq!(
        tally.count, 0,
        "合法流不应产生未知事件：{:?}",
        tally.samples
    );
    assert!(matches!(
        events[0],
        CliEvent::Lifecycle {
            phase: LifecyclePhase::SessionInit
        }
    ));
    assert!(matches!(&events[1], CliEvent::Thinking { text } if text == "先想一下"));
    assert!(matches!(&events[2], CliEvent::Text { text } if text == "我来改这个文件"));
    assert!(matches!(
        &events[3],
        CliEvent::ToolCall { id: Some(id), name, .. } if id == "tu1" && name == "Edit"
    ));
    assert!(matches!(
        &events[4],
        CliEvent::ToolResult { tool_use_id: Some(id), content, is_error } if id == "tu1" && content == "ok" && !is_error
    ));
    assert!(matches!(
        &events[5],
        CliEvent::Final { text, is_error: false, session_id: Some(s) } if text == "改完了" && s == "s1"
    ));
    assert!(matches!(
        &events[6],
        CliEvent::Usage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            ..
        }
    ));
}

#[test]
fn codebuddy_result_is_error_true_is_final_with_is_error_flag() {
    // 「is_error 不当成功」在事件模型里的口径：Final 原样带 is_error=true（由上层按失败处理）
    let line = r#"{"type":"result","is_error":true,"result":"Invalid API key"}"#;
    let events = parse_event_line(CliEventFamily::CodeBuddy, line);
    assert!(matches!(
        &events[0],
        CliEvent::Final { text, is_error: true, .. } if text == "Invalid API key"
    ));
}

#[test]
fn codebuddy_nested_tool_result_is_error_is_not_cli_failure() {
    let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_result","is_error":true,"content":"工具失败"}]}}"#;
    let events = parse_event_line(CliEventFamily::CodeBuddy, line);
    // assistant 侧的 tool_result 块不识别 → Unknown（不产生 Final，也不报错）
    assert!(events.iter().all(|e| !matches!(e, CliEvent::Final { .. })));
}

#[test]
fn trae_jsonl_stream_parses_into_unified_events() {
    let stdout = concat!(
        r#"{"type":"thread.started","thread_id":"t1"}"#,
        "\n",
        r#"{"type":"turn.started"}"#,
        "\n",
        r#"{"type":"item.completed","item":{"id":"i1","type":"reasoning","text":"思考中"}}"#,
        "\n",
        r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"最终交付"}}"#,
        "\n",
        r#"{"type":"item.completed","item":{"id":"i3","type":"command_execution","command":"ls","aggregated_output":"a.rs\n","exit_code":0}}"#,
        "\n",
        r#"{"type":"item.completed","item":{"id":"i4","type":"file_change","changes":[{"path":"a.rs"},{"path":"b.rs"}]}}"#,
        "\n",
        r#"{"type":"turn.completed","thread_id":"t1","last_agent_message":"最终交付","usage":{"input_tokens":3,"output_tokens":7,"total_tokens":10}}"#,
    );
    let (events, tally) = parse_event_stream(CliEventFamily::Trae, stdout);
    assert_eq!(
        tally.count, 0,
        "合法流不应产生未知事件：{:?}",
        tally.samples
    );
    assert!(matches!(
        events[0],
        CliEvent::Lifecycle {
            phase: LifecyclePhase::ThreadStarted
        }
    ));
    assert!(matches!(
        events[1],
        CliEvent::Lifecycle {
            phase: LifecyclePhase::TurnStarted
        }
    ));
    assert!(matches!(&events[2], CliEvent::Thinking { text } if text == "思考中"));
    assert!(matches!(&events[3], CliEvent::Text { text } if text == "最终交付"));
    assert!(matches!(
        &events[4],
        CliEvent::ToolCall { name, .. } if name == "command_execution"
    ));
    assert!(matches!(
        &events[5],
        CliEvent::ToolResult { content, is_error: false, .. } if content.contains("a.rs")
    ));
    assert!(
        matches!(&events[6], CliEvent::FileChange { paths } if paths == &vec!["a.rs".to_string(), "b.rs".to_string()])
    );
    assert!(matches!(
        &events[7],
        CliEvent::Lifecycle {
            phase: LifecyclePhase::TurnCompleted
        }
    ));
    assert!(matches!(
        &events[8],
        CliEvent::Final { text, is_error: false, session_id: Some(s) } if text == "最终交付" && s == "t1"
    ));
    assert!(matches!(
        &events[9],
        CliEvent::Usage {
            input_tokens: Some(3),
            output_tokens: Some(7),
            total_tokens: Some(10)
        }
    ));
}

#[test]
fn trae_turn_failed_is_failure_event() {
    let line = r#"{"type":"turn.failed","error":{"message":"rate limit exceeded"}}"#;
    let events = parse_event_line(CliEventFamily::Trae, line);
    assert!(matches!(
        &events[0],
        CliEvent::Failed { message } if message.contains("rate limit")
    ));
}

#[test]
fn unknown_lines_are_tallied_not_errored() {
    let stdout = concat!(
        "not json at all\n",
        r#"{"type":"brand.new.event","x":1}"#,
        "\n",
        r#"{"no_type_field":true}"#,
        "\n",
        r#"{"type":"item.completed","item":{"type":"mystery_item"}}"#,
    );
    let (events, tally) = parse_event_stream(CliEventFamily::Trae, stdout);
    assert_eq!(tally.count, 4, "所有未知行都应计入指标");
    assert_eq!(events.len(), 4);
    assert!(events.iter().all(|e| matches!(e, CliEvent::Unknown { .. })));
    assert!(tally.samples.contains(&"<invalid-json>".to_string()));
    assert!(tally.samples.contains(&"brand.new.event".to_string()));
    assert!(tally.samples.iter().any(|s| s == "item:mystery_item"));
}

#[test]
fn unknown_sample_is_capped_and_deduped() {
    let mut tally = UnknownEventTally::default();
    for _ in 0..20 {
        tally.record("dup");
    }
    for i in 0..20 {
        tally.record(&format!("t{i}"));
    }
    assert_eq!(tally.count, 40, "次数全记");
    assert_eq!(tally.samples.len(), UNKNOWN_SAMPLE_CAP, "样本封顶");
    assert_eq!(
        tally.samples.iter().filter(|s| *s == "dup").count(),
        1,
        "样本去重"
    );
}

#[test]
fn blank_lines_produce_nothing() {
    assert!(parse_event_line(CliEventFamily::Trae, "   ").is_empty());
    let (events, tally) = parse_event_stream(CliEventFamily::CodeBuddy, "\n\n  \n");
    assert!(events.is_empty());
    assert_eq!(tally.count, 0);
}

#[test]
fn single_json_object_also_parses_as_one_line_stream() {
    // 单对象 JSON（非 JSONL）也能被逐行解析器吃下
    let events = parse_event_line(CliEventFamily::Trae, r#"{"result":" 已完成 ","meta":{}}"#);
    assert!(matches!(&events[0], CliEvent::Unknown { .. }));
}

#[test]
fn protocol_maps_to_event_family_only_for_phase1_vendors() {
    use common::enums::ExternalAgentProtocol as P;
    assert_eq!(
        CliEventFamily::from_protocol(P::WorkBuddyCodeCli),
        Some(CliEventFamily::CodeBuddy)
    );
    assert_eq!(
        CliEventFamily::from_protocol(P::TraeCli),
        Some(CliEventFamily::Trae)
    );
    for p in [P::GenericCli, P::CodexCli, P::ClaudeCodeCli, P::A2a] {
        assert_eq!(CliEventFamily::from_protocol(p), None, "{p:?} 本期不做");
    }
}

#[test]
fn trae_todo_list_item_is_known_and_not_tallied_as_unknown() {
    // todo_list 是 traex schema 里已知的 item 类型：本模型不承载载荷，但不算未知
    let line = r#"{"type":"item.completed","item":{"id":"i9","type":"todo_list","items":[]}}"#;
    let events = parse_event_line(CliEventFamily::Trae, line);
    assert!(events.is_empty());
    let (_events, tally) = parse_event_stream(CliEventFamily::Trae, line);
    assert_eq!(tally.count, 0);
}

#[test]
fn trae_model_reroute_item_is_known_and_not_tallied_as_unknown() {
    // 2027-01-02 真机样本原文（Auto 模型被平台改道）：
    // `{"type":"item.completed","item":{"id":"item_0","type":"model_reroute",
    //   "from_model":"Auto","to_model":"Doubao-Seed-2.1-Turbo__dev",
    //   "message":"model rerouted: Auto -> Doubao-Seed-2.1-Turbo__dev"}}`
    let line = r#"{"type":"item.completed","item":{"id":"item_0","type":"model_reroute","from_model":"Auto","to_model":"Doubao-Seed-2.1-Turbo__dev","message":"model rerouted: Auto -> Doubao-Seed-2.1-Turbo__dev"}}"#;
    let events = parse_event_line(CliEventFamily::Trae, line);
    assert!(events.is_empty(), "model_reroute 属已知跳过，不产出事件");
    let (_events, tally) = parse_event_stream(CliEventFamily::Trae, line);
    assert_eq!(tally.count, 0, "model_reroute 不得计入未知事件");
}

#[test]
fn trae_real_failure_sample_has_no_unknown_events() {
    // 2027-01-02 真机失败样本整段 stdout 原文（JSONL）
    let stdout = concat!(
        r#"{"type":"thread.started","thread_id":"01a2d667-2886-7142-84fb-d0b28a27cd04"}"#,
        "\n",
        r#"{"type":"turn.started"}"#,
        "\n",
        r#"{"type":"item.completed","item":{"id":"item_0","type":"model_reroute","from_model":"Auto","to_model":"Doubao-Seed-2.1-Turbo__dev","message":"model rerouted: Auto -> Doubao-Seed-2.1-Turbo__dev"}}"#,
        "\n",
        r#"{"type":"error","message":"会员可使用 CLI 功能，请升级权益 (https://www.trae.cn/pricing?utm_source=traecli&utm_content=login_blocked)"}"#,
        "\n",
        r#"{"type":"item.completed","item":{"id":"item_1","type":"error","message":"Automatic continuation of background results is paused after this turn failed. Resolve the error, then send a message to continue."}}"#,
        "\n",
        r#"{"type":"turn.failed","error":{"message":"会员可使用 CLI 功能，请升级权益 (https://www.trae.cn/pricing?utm_source=traecli&utm_content=login_blocked)"}}"#
    );
    let (events, tally) = parse_event_stream(CliEventFamily::Trae, stdout);
    assert_eq!(tally.count, 0, "整段真机样本不应有任何未知事件");
    assert!(tally.samples.is_empty());
    // 失败语义仍要带出来（两处：顶层 error 与 item error）
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CliEvent::Failed { message } if message.contains("请升级权益")))
    );
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, CliEvent::Unknown { .. })),
        "真机样本不得落 Unknown"
    );
}

/// CodeBuddy `system` 有 3 个 subtype：只有 init 出 SessionInit，其余归已知跳过
///
/// 2027-01-02 真机实测（codebuddy 2.193.0，`--output-format stream-json`）一次调用
/// 吐 4~5 条 system（init 1 + status 1 + usage_update 2~3）。旧实现一条 system 就出
/// 一个 SessionInit，把「会话初始化」放大成 4~5 次。
#[test]
fn codebuddy_only_system_init_emits_session_init() {
    // 真机样本行（字段裁剪，subtype 原样）
    let init = r#"{"type":"system","subtype":"init","session_id":"01a2d68b-568c-7909-ba10-e8d18d79acf9","model":"hy4.1-flash","permissionMode":"default"}"#;
    let status = r#"{"type":"system","subtype":"status","status":null,"session_id":"01a2d68b-568c-7909-ba10-e8d18d79acf9"}"#;
    let usage = r#"{"type":"system","subtype":"usage_update","session_id":"01a2d68b-568c-7909-ba10-e8d18d79acf9"}"#;

    let init_events = parse_event_line(CliEventFamily::CodeBuddy, init);
    assert_eq!(init_events.len(), 1, "init 只出一条事件");
    assert!(matches!(
        init_events[0],
        CliEvent::Lifecycle {
            phase: LifecyclePhase::SessionInit
        }
    ));

    for line in [status, usage] {
        let events = parse_event_line(CliEventFamily::CodeBuddy, line);
        assert!(
            events.is_empty(),
            "status / usage_update 归已知跳过，不得产出事件：{events:?}"
        );
    }

    // 整段：只有 1 个 SessionInit，且未知计数为 0
    let stdout = format!("{init}\n{status}\n{usage}\n{}", init_events_placeholder());
    let (events, tally) = parse_event_stream(CliEventFamily::CodeBuddy, &stdout);
    assert_eq!(
        tally.count, 0,
        "system subtype 不应落 Unknown：{:?}",
        tally.samples
    );
    let session_inits = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                CliEvent::Lifecycle {
                    phase: LifecyclePhase::SessionInit
                }
            )
        })
        .count();
    assert_eq!(session_inits, 1, "一次调用只能有 1 个 SessionInit");
}

fn init_events_placeholder() -> &'static str {
    r#"{"type":"result","is_error":false,"result":"PONG"}"#
}

/// 全新的 system subtype 仍要能被看见（落 Unknown，不计成静默吞掉）
#[test]
fn codebuddy_unknown_system_subtype_is_tallied_as_unknown() {
    let line = r#"{"type":"system","subtype":"brand_new_thing"}"#;
    let events = parse_event_line(CliEventFamily::CodeBuddy, line);
    assert_eq!(events.len(), 1);
    assert!(
        matches!(&events[0], CliEvent::Unknown { raw_type } if raw_type == "system:brand_new_thing"),
        "未知 subtype 必须留痕：{events:?}"
    );
    let (_events, tally) = parse_event_stream(CliEventFamily::CodeBuddy, line);
    assert_eq!(tally.count, 1);
}

/// 缺 subtype 的 system 行 → 落 Unknown（不冒充 SessionInit）
#[test]
fn codebuddy_system_without_subtype_is_unknown() {
    let line = r#"{"type":"system"}"#;
    let events = parse_event_line(CliEventFamily::CodeBuddy, line);
    assert!(matches!(&events[0], CliEvent::Unknown { .. }), "{events:?}");
}

/// 真机 stream-json 整段（init / status / usage_update / assistant thinking / text /
/// usage_update / result）→ 只有 1 个 SessionInit、0 未知、Final 文本为 PONG
#[test]
fn codebuddy_real_stream_sample_has_single_session_init_and_no_unknown() {
    let stdout = concat!(
        r#"{"type":"system","subtype":"init","session_id":"s1","model":"hy4.1-flash"}"#,
        "\n",
        r#"{"type":"system","subtype":"status","status":null,"session_id":"s1"}"#,
        "\n",
        r#"{"type":"system","subtype":"usage_update","session_id":"s1"}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"The user wants exactly PONG."}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"PONG"}]}}"#,
        "\n",
        r#"{"type":"system","subtype":"usage_update","session_id":"s1"}"#,
        "\n",
        r#"{"type":"result","subtype":"success","is_error":false,"result":"PONG","session_id":"s1"}"#
    );
    let (events, tally) = parse_event_stream(CliEventFamily::CodeBuddy, stdout);
    assert_eq!(tally.count, 0, "真机流不应有未知事件：{:?}", tally.samples);
    let session_inits = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                CliEvent::Lifecycle {
                    phase: LifecyclePhase::SessionInit
                }
            )
        })
        .count();
    assert_eq!(session_inits, 1, "4 条 system 里只有 init 出 SessionInit");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CliEvent::Final { text, is_error: false, .. } if text == "PONG"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CliEvent::Thinking { text } if text.contains("PONG")))
    );
}
