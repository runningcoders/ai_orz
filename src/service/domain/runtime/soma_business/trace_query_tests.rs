use super::*;
use serde_json::json;

fn write_lines(base: &Path, agent_id: &str, file: &str, rows: &[Value]) {
    let dir = base.join("agents").join(agent_id).join("soma_trace");
    fs::create_dir_all(&dir).unwrap();
    let body = rows
        .iter()
        .map(|row| serde_json::to_string(row).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(dir.join(file), body).unwrap();
}

fn sample_rows() -> Vec<Value> {
    vec![
        json!({
            "ts": 1000, "kind": "soma_event", "event": "run_started",
            "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken", "lane": "think",
            "project_id": "p1", "task_id": "t1",
        }),
        json!({
            "ts": 1100, "event": "action_emitted",
            "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken",
            "action": {
                "type": "think_round", "round": 0,
                "reasoning": "先读文件再回答", "content": "我查一下",
                "thinking_intensity": 60, "tool_call_count": 1,
                "usage": {"input_tokens": 100, "output_tokens": 20, "cached_tokens": 5, "reasoning_tokens": 8, "total_tokens": 120},
                "duration_ms": 40,
            },
        }),
        json!({
            "ts": 1150, "event": "tool_dispatched", "correlation": "call-1",
            "agent_id": "agent-a", "run_id": "run-1",
            "call": {"type": "tool_call", "call_id": "call-1", "tool_name": "fs_read", "arguments": {"path": "README.md"}},
        }),
        json!({
            "ts": 1200, "event": "tool_replied", "correlation": "call-1",
            "agent_id": "agent-a", "run_id": "run-1",
            "result": {"type": "tool_result", "call_id": "call-1", "content": "ok", "is_error": false},
        }),
        json!({
            "ts": 1300, "event": "action_emitted",
            "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken",
            "action": {
                "type": "think_round", "round": 1,
                "reasoning": "可以直接回答", "content": "答案在这里",
                "thinking_intensity": 60, "tool_call_count": 0,
                "usage": {"input_tokens": 150, "output_tokens": 30, "cached_tokens": 0, "reasoning_tokens": 0, "total_tokens": 180},
                "duration_ms": 55,
            },
        }),
        json!({
            "ts": 1310, "event": "action_emitted",
            "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken",
            "action": {"type": "reply", "message_id": "m1", "content": "答案在这里"},
        }),
        json!({
            "ts": 1400, "event": "run_finished",
            "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken", "lane": "think",
            "end": "completed",
        }),
    ]
}

#[test]
fn aggregates_rounds_tools_and_finish_into_one_run() {
    let dir = tempfile::tempdir().unwrap();
    write_lines(dir.path(), "agent-a", "20261229.jsonl", &sample_rows());

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    assert_eq!(page.total, 1);
    let item = &page.items[0];
    assert_eq!(item.run_id, "run-1");
    assert_eq!(item.scene, "awaken");
    assert_eq!(item.lane.as_deref(), Some("think"));
    assert_eq!(item.project_id.as_deref(), Some("p1"));
    assert_eq!(item.task_id.as_deref(), Some("t1"));
    assert!(item.finished);
    assert_eq!(item.end.as_deref(), Some("completed"));
    assert_eq!(item.started_at, 1000);
    assert_eq!(item.duration_ms, Some(400));
    assert_eq!(item.final_reply.as_deref(), Some("答案在这里"));

    assert_eq!(item.rounds.len(), 2);
    let first = &item.rounds[0];
    assert_eq!(first.round, 1, "对外轮次为 1-based");
    assert_eq!(first.reasoning, "先读文件再回答");
    assert_eq!(first.assistant_text.as_deref(), Some("我查一下"));
    assert_eq!(first.input_tokens, 100);
    assert_eq!(first.output_tokens, 20);
    assert_eq!(first.cached_tokens, 5);
    assert_eq!(first.reasoning_tokens, 8);
    assert_eq!(first.duration_ms, 40);
    assert_eq!(first.thinking_intensity.map(|i| i.score()), Some(60));

    assert_eq!(first.tool_calls.len(), 1);
    let tool = &first.tool_calls[0];
    assert_eq!(tool.call_id.as_deref(), Some("call-1"));
    assert_eq!(tool.name, "fs_read");
    assert!(tool.arguments.contains("README.md"));
    assert_eq!(tool.result.as_deref(), Some("ok"));
    assert_eq!(tool.status, "ok");

    let second = &item.rounds[1];
    assert_eq!(second.round, 2);
    assert_eq!(second.assistant_text.as_deref(), Some("答案在这里"));
    assert!(second.tool_calls.is_empty());
}

#[test]
fn running_run_is_marked_unfinished_with_pending_tool() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample_rows();
    let running: Vec<Value> = rows
        .into_iter()
        .filter(|row| {
            row.get("event").and_then(Value::as_str) != Some("run_finished")
                && row
                    .get("action")
                    .and_then(|a| a.get("type"))
                    .and_then(Value::as_str)
                    != Some("reply")
        })
        .filter(|row| row.get("event").and_then(Value::as_str) != Some("tool_replied"))
        .collect();
    write_lines(dir.path(), "agent-a", "20261229.jsonl", &running);

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    let item = &page.items[0];
    assert!(!item.finished);
    assert_eq!(item.end, None);
    assert_eq!(item.duration_ms, None);
    let tool = &item.rounds[0].tool_calls[0];
    assert_eq!(tool.status, "pending");
    assert_eq!(tool.result, None);
}

#[test]
fn filters_by_agent_project_and_without_project() {
    let dir = tempfile::tempdir().unwrap();
    write_lines(dir.path(), "agent-a", "20261229.jsonl", &sample_rows());
    write_lines(
        dir.path(),
        "agent-b",
        "20261229.jsonl",
        &[
            json!({"ts": 2000, "event": "run_started", "agent_id": "agent-b", "run_id": "run-2", "scene": "awaken"}),
            json!({"ts": 2100, "event": "run_finished", "agent_id": "agent-b", "run_id": "run-2", "scene": "awaken", "end": "cancelled"}),
        ],
    );

    let by_agent = query_at(
        dir.path(),
        &SomaTraceQuery {
            agent_id: Some("agent-a".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(by_agent.total, 1);
    assert_eq!(by_agent.items[0].run_id, "run-1");

    let by_ids = query_at(
        dir.path(),
        &SomaTraceQuery {
            agent_ids: Some(vec!["agent-b".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(by_ids.total, 1);
    assert_eq!(by_ids.items[0].run_id, "run-2");
    assert_eq!(by_ids.items[0].end.as_deref(), Some("cancelled"));

    let by_project = query_at(
        dir.path(),
        &SomaTraceQuery {
            project_id: Some("p1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(by_project.total, 1);
    assert_eq!(by_project.items[0].run_id, "run-1");

    let without_project = query_at(
        dir.path(),
        &SomaTraceQuery {
            without_project: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(without_project.total, 1);
    assert_eq!(without_project.items[0].run_id, "run-2");
}

#[test]
fn paginates_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows = Vec::new();
    for i in 0..3 {
        let run_id = format!("run-{i}");
        rows.push(json!({"ts": 1000 + i * 100, "event": "run_started", "agent_id": "agent-a", "run_id": run_id, "scene": "awaken"}));
        rows.push(json!({"ts": 1050 + i * 100, "event": "run_finished", "agent_id": "agent-a", "run_id": run_id, "scene": "awaken", "end": "completed"}));
    }
    write_lines(dir.path(), "agent-a", "20261229.jsonl", &rows);

    let page = query_at(
        dir.path(),
        &SomaTraceQuery {
            pagination: PaginationParams {
                limit: Some(2),
                offset: Some(1),
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].run_id, "run-1");
    assert_eq!(page.items[1].run_id, "run-0");
}

#[test]
fn missing_base_returns_empty_page() {
    let page = query_at(
        Path::new("/nonexistent-soma-trace-path"),
        &SomaTraceQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 0);
    assert!(page.items.is_empty());
}

/// 单工具调用的最小 run 行集：把 `arguments` 原样塞进 `tool_dispatched`
fn single_tool_run(arguments: Value) -> Vec<Value> {
    vec![
        json!({
            "ts": 1000, "event": "run_started", "agent_id": "agent-a",
            "run_id": "run-i", "scene": "awaken",
        }),
        json!({
            "ts": 1100, "event": "action_emitted", "agent_id": "agent-a",
            "run_id": "run-i", "scene": "awaken",
            "action": {"type": "think_round", "round": 0, "reasoning": "", "content": "", "duration_ms": 1},
        }),
        json!({
            "ts": 1150, "event": "tool_dispatched", "correlation": "call-i",
            "agent_id": "agent-a", "run_id": "run-i",
            "call": {"type": "tool_call", "call_id": "call-i", "tool_name": "fs_read", "arguments": arguments},
        }),
    ]
}

#[test]
fn tool_intent_is_read_and_stripped_from_object_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let rows = single_tool_run(json!({
        "path": "README.md",
        "internal_intent": "我先读一下 README 再回答",
    }));
    // 自证：被测原始 arguments 真含 internal_intent 键（否则下面断言是空测）
    assert_eq!(
        rows[2]["call"]["arguments"]["internal_intent"].as_str(),
        Some("我先读一下 README 再回答")
    );
    write_lines(dir.path(), "agent-a", "20261229.jsonl", &rows);

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    let tool = &page.items[0].rounds[0].tool_calls[0];
    assert_eq!(tool.intent.as_deref(), Some("我先读一下 README 再回答"));
    assert!(
        !tool.arguments.contains("internal_intent"),
        "入参预览不得再出现 internal_intent 键：{}",
        tool.arguments
    );
    assert!(
        tool.arguments.contains("README.md"),
        "业务字段必须保留：{}",
        tool.arguments
    );
    let parsed: Value = serde_json::from_str(&tool.arguments).expect("剥键后应仍是合法 JSON");
    assert_eq!(
        parsed.get("path").and_then(Value::as_str),
        Some("README.md")
    );
    assert!(parsed.get("internal_intent").is_none());
}

#[test]
fn tool_without_intent_keeps_none_and_business_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let rows = single_tool_run(json!({"path": "README.md"}));
    // 自证：被测数据确实没有 intent 键
    assert!(
        rows[2]["call"]["arguments"]
            .get("internal_intent")
            .is_none()
    );
    write_lines(dir.path(), "agent-a", "20261229.jsonl", &rows);

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    let tool = &page.items[0].rounds[0].tool_calls[0];
    assert_eq!(tool.intent, None, "无 intent 时应为 None 而非报错");
    assert!(
        tool.arguments.contains("README.md"),
        "无 intent 时入参仍应保留业务字段：{}",
        tool.arguments
    );
}

#[test]
fn tool_intent_is_read_and_stripped_from_string_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let raw = r#"{"path":"README.md","internal_intent":"我去看下 README 的内容"}"#;
    assert!(
        raw.contains("internal_intent"),
        "自证：原始文本含 intent 键"
    );
    write_lines(
        dir.path(),
        "agent-a",
        "20261229.jsonl",
        &single_tool_run(Value::String(raw.to_string())),
    );

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    let tool = &page.items[0].rounds[0].tool_calls[0];
    assert_eq!(tool.intent.as_deref(), Some("我去看下 README 的内容"));
    assert!(
        !tool.arguments.contains("internal_intent"),
        "JSON 文本形态的入参也须剥掉 intent 键：{}",
        tool.arguments
    );
    assert!(tool.arguments.contains("README.md"));
}

#[test]
fn malformed_string_arguments_degrade_to_raw_without_panic() {
    let dir = tempfile::tempdir().unwrap();
    let raw = "internal_intent 不是合法 JSON {";
    write_lines(
        dir.path(),
        "agent-a",
        "20261229.jsonl",
        &single_tool_run(Value::String(raw.to_string())),
    );

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    let tool = &page.items[0].rounds[0].tool_calls[0];
    assert_eq!(tool.intent, None, "解析失败不得误读 intent");
    assert_eq!(tool.arguments, raw, "解析失败应退化保留原文");
}

/// A5 回归：同名 Run 的事件被大小分片切开后，必须仍聚合正确。
///
/// 字典序 `files.sort()` 会把 `20270101-002.jsonl` 排到 `20270101.jsonl` **之前**
/// （`'-'` 0x2D < `'.'` 0x2E），而 `RunAcc::apply` 依赖「行序即事件序」——读乱后
/// 轮次会被倒序、`run_started` 也可能晚于 `run_finished`。这里把同一 Run 的事件
/// 切到两个分片里（首片 run_started + 第 1 轮，次片第 2 轮 + run_finished），
/// 断言聚合结果与「同一文件里按序写」完全一致。
#[test]
fn aggregates_same_run_across_shards_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample_rows();
    // 切点：首片只放 run_started + 第一轮（2 条），其余进 -002
    let (head, tail) = rows.split_at(2);

    write_lines(dir.path(), "agent-a", "20270101.jsonl", head);
    write_lines(dir.path(), "agent-a", "20270101-002.jsonl", tail);

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    assert_eq!(page.total, 1, "同一 run_id 跨分片必须合并成一条");
    let item = &page.items[0];
    assert_eq!(item.run_id, "run-1");
    assert_eq!(item.started_at, 1000, "run_started 必须从首片读到");
    assert!(item.finished, "run_finished 在次片，仍应判定为已结束");
    assert_eq!(item.end.as_deref(), Some("completed"));
    assert_eq!(item.duration_ms, Some(400));

    // 轮次顺序必须按事件序（字典序会让次片的第 2 轮跑到前面）
    assert_eq!(item.rounds.len(), 2, "两片各 1 轮，必须都聚合进来");
    assert_eq!(
        item.rounds[0].round, 1,
        "首轮必须来自首片（字典序会把 -002 排前面导致读乱）"
    );
    assert_eq!(item.rounds[0].assistant_text.as_deref(), Some("我查一下"));
    assert_eq!(item.rounds[0].tool_calls.len(), 1, "工具调用挂到第 1 轮");
    assert_eq!(item.rounds[1].round, 2, "次轮的轮次号必须接在后面");
    assert_eq!(item.rounds[1].assistant_text.as_deref(), Some("答案在这里"));
    // 与「同一文件按序写」的既有基线完全一致（rounds 的内容不因分片漂移）
    assert_eq!(item.final_reply.as_deref(), Some("答案在这里"));
}

/// A5 回归：多天 + 多分片混在一起时，排序键必须是 (日期, 分片序号)，
/// 而不是字典序（`-002` 不能跑到同一天主文件前面，也不能跑到别的天前面）。
#[test]
fn sharded_files_are_scanned_by_date_then_shard_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let date_only = json!({
        "ts": 3000, "kind": "soma_event", "event": "run_started",
        "agent_id": "agent-a", "run_id": "run-2", "scene": "awaken", "lane": "think",
    });
    write_lines(
        dir.path(),
        "agent-a",
        "20261231.jsonl",
        std::slice::from_ref(&date_only),
    );
    let day1_head = json!({
        "ts": 1000, "kind": "soma_event", "event": "run_started",
        "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken", "lane": "think",
    });
    let day1_tail = json!({
        "ts": 1400, "kind": "soma_event", "event": "run_finished",
        "agent_id": "agent-a", "run_id": "run-1", "scene": "awaken", "lane": "think",
        "end": "completed",
    });
    write_lines(dir.path(), "agent-a", "20270101.jsonl", &[day1_head]);
    write_lines(dir.path(), "agent-a", "20270101-002.jsonl", &[day1_tail]);

    let page = query_at(dir.path(), &SomaTraceQuery::default()).unwrap();
    assert_eq!(page.total, 2, "两个 run：一个跨分片、一个单文件");
    // 结果按 started_at 倒序（最新在前）：run-1(1000) 早于 run-2(3000)
    let ids: Vec<&str> = page.items.iter().map(|i| i.run_id.as_str()).collect();
    assert_eq!(ids, vec!["run-2", "run-1"]);
    let run1 = &page.items[1];
    assert!(
        run1.finished,
        "run-1 的 run_finished 在 -002 分片里，必须聚合到"
    );
    assert_eq!(run1.duration_ms, Some(400));
}

/// 排序键本身（纯单元）：字典序会把 `-002` 排到主文件前，本函数必须纠正。
#[test]
fn sort_key_puts_main_file_before_its_shards() {
    let mut files = vec![
        PathBuf::from("/t/20270101-002.jsonl"),
        PathBuf::from("/t/20270101.jsonl"),
        PathBuf::from("/t/20261231.jsonl"),
        PathBuf::from("/t/20270101-010.jsonl"),
        PathBuf::from("/t/20270101-003.jsonl"),
    ];
    sort_trace_files(&mut files);
    let names: Vec<String> = files
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "20261231.jsonl",
            "20270101.jsonl",
            "20270101-002.jsonl",
            "20270101-003.jsonl",
            "20270101-010.jsonl",
        ],
        "必须按 (日期, 分片序号) 排序，且数字序号按数值比较（010 在 003 之后）"
    );
}
