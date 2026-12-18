use std::sync::{Arc, Mutex};

use serde_json::json;

use super::engine::{
    MAX_ASK_TIMEOUT_MS, MIN_ASK_TIMEOUT_MS, ScriptError, ScriptProgram, ScriptRoute,
};
use super::memory::ScriptMemory;

fn memory() -> Arc<Mutex<ScriptMemory>> {
    Arc::new(Mutex::new(ScriptMemory::new("b1")))
}

fn run(source: &str, input: serde_json::Value) -> Result<super::engine::ScriptOutput, ScriptError> {
    ScriptProgram::compile(source)?.run(input, memory())
}

#[test]
fn act_route_returns_action_group() {
    let output = run(
        r#"
        fn decide(input) {
            #{ route: "act", actions: ["game_action_move.up", "game_action_interact"], reason: "冲" }
        }
        "#,
        json!({"signal": {"payload": {"x": 1}}}),
    )
    .expect("脚本应可执行");
    assert_eq!(output.route, ScriptRoute::Act);
    assert_eq!(
        output.action_keys(),
        vec!["game_action_move.up", "game_action_interact"]
    );
    assert_eq!(output.reason, "冲");
}

#[test]
fn actions_accept_objects_with_typed_args() {
    let output = run(
        r#"
        fn decide(input) {
            #{ route: "act", actions: [
                "game_action_move.up",
                #{ action: "game_action_interact", args: #{
                    room_id: 12345,
                    token: input.context["match"]["mid"],
                    flag: true,
                    nested: #{ x: 1.5, list: [1, 2] }
                } }
            ] }
        }
        "#,
        json!({"context": {"match": {"mid": "m-42"}}}),
    )
    .expect("动作对象项应可解析");
    assert_eq!(output.actions.len(), 2);
    assert_eq!(output.actions[0].action_key, "game_action_move.up");
    assert!(output.actions[0].args.is_none());
    assert_eq!(
        output.actions[1],
        super::engine::ScriptAction {
            action_key: "game_action_interact".to_string(),
            args: Some(json!({
                "room_id": 12345,
                "token": "m-42",
                "flag": true,
                "nested": {"x": 1.5, "list": [1, 2]}
            })),
        }
    );
}

#[test]
fn malformed_actions_and_args_are_rejected() {
    for source in [
        r#"fn decide(input) { #{ route: "act", actions: [ #{ action: "x", args: [1, 2] } ] } }"#,
        r#"fn decide(input) { #{ route: "act", actions: [ #{ args: #{} } ] } }"#,
        r#"fn decide(input) { #{ route: "act", actions: [ 42 ] } }"#,
        r#"fn decide(input) { #{ route: "act", actions: "x" } }"#,
    ] {
        let err = run(source, json!({})).expect_err("非法动作项必须报契约错误");
        assert!(matches!(err, ScriptError::Contract(_)), "{source} => {err}");
    }
}

#[test]
fn tactic_route_accepts_aliases_without_requiring_actions() {
    for alias in ["tactic", "ask_tactic", "tactic_brain"] {
        let output = run(
            &format!(
                r#"
                fn decide(input) {{
                    #{{ route: "{alias}", ask: "本回合走哪步", actions: ["game_action_wait"] }}
                }}
                "#
            ),
            json!({"signal": {"payload": {}}}),
        )
        .expect("tactic 是合法 route");
        assert_eq!(
            output.route,
            ScriptRoute::Tactic,
            "别名 {alias} 应解析到 tactic"
        );
    }
    assert_eq!(ScriptRoute::Tactic.as_str(), "tactic");
}

#[test]
fn build_input_exposes_batch_and_protocol_declaration() {
    use crate::models::reflex_artifact::ReflexArtifact;
    use crate::pkg::adapter::game::{
        GameBatchSpec, GameProtocol, GameStateField, GameStateProtocol,
    };
    use crate::pkg::reflex::signal::SensorSignal;

    let artifact = ReflexArtifact {
        game_id: "g".into(),
        match_vars: std::collections::BTreeMap::from([
            ("match_id".to_string(), "m-42".to_string()),
            ("token".to_string(), "tk-1".to_string()),
        ]),
        protocol: Some(GameProtocol {
            game_id: "g".into(),
            version: 3,
            state: Some(GameStateProtocol {
                root_pointer: Some("/stdout".into()),
                fields: vec![GameStateField {
                    name: "hp".into(),
                    path: "/hp".into(),
                    label: "血量".into(),
                    semantic: "越低越急".into(),
                    volatile: false,
                }],
            }),
            batch: Some(GameBatchSpec {
                tool: "batch_tool".into(),
                op_template: "act:batch:{actions}".into(),
                max_actions: 8,
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let signals = vec![
        SensorSignal {
            source: "game".into(),
            kind: "state".into(),
            payload: json!({"step": 1}),
            at_ms: 1,
        },
        SensorSignal {
            source: "game".into(),
            kind: "state".into(),
            payload: json!({"step": 2}),
            at_ms: 2,
        },
    ];

    let input = super::build_input(&signals, &artifact, "s1", 7, None);

    let frames = input["signals"].as_array().expect("批量帧数组");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["payload"]["step"], 1, "帧按到达顺序旧→新");
    assert_eq!(input["signal"]["payload"]["step"], 2, "signal 是最新帧别名");
    assert_eq!(input["context"]["batch_size"], 2);
    assert_eq!(input["context"]["protocol"]["version"], 3);
    assert_eq!(
        input["context"]["protocol"]["state"]["root_pointer"],
        "/stdout"
    );
    assert_eq!(
        input["context"]["protocol"]["state"]["fields"][0]["name"],
        "hp"
    );
    assert_eq!(input["context"]["protocol"]["batch"]["tool"], "batch_tool");
    assert_eq!(input["context"]["match"]["match_id"], "m-42");
    assert_eq!(input["context"]["match"]["token"], "tk-1");
    assert!(input["brain"].is_null(), "首轮 brain 为 null");
}

#[test]
fn memory_persists_between_frames() {
    let source = r#"
        fn decide(input) {
            let n = mem_incr("n", 1);
            #{ route: "act", actions: ["game_action_wait"], reason: n.to_string() }
        }
    "#;
    let memory = memory();
    let program = ScriptProgram::compile(source).unwrap();
    let first = program.run(json!({}), Arc::clone(&memory)).unwrap();
    let second = program.run(json!({}), Arc::clone(&memory)).unwrap();
    assert_eq!(first.reason, "1");
    assert_eq!(second.reason, "2");
    assert_eq!(
        memory.lock().unwrap().get("n").and_then(|v| v.as_i64()),
        Some(2)
    );
}

#[test]
fn brain_route_carries_ask_and_reason() {
    let output = run(
        r#"
        fn decide(input) {
            #{ route: "brain", brain_reason: "strategy", hint: "血量 1，所有动作都试过", scene: "s1" }
        }
        "#,
        json!({}),
    )
    .unwrap();
    assert_eq!(output.route, ScriptRoute::Brain);
    assert!(output.strategy_stuck);
    // `hint` 是 `ask` 的历史名字：老脚本不用改也能被读到。
    assert_eq!(output.ask, "血量 1，所有动作都试过");
    assert_eq!(output.scene, "s1");
}

#[test]
fn replay_input_carries_brain_answer_and_unit_on_first_pass() {
    // 文档示例依赖这两条：首轮 `input.brain` 是 unit，重放时是 `#{ pick }`。
    let source = r#"
        fn decide(input) {
            if input.brain == () {
                return #{ route: "cerebellum", ask: "q", actions: ["act"], scene: "s" };
            }
            #{ route: "act", actions: ["a"], reason: input.brain.pick }
        }
    "#;
    let program = ScriptProgram::compile(source).expect("编译");
    let mem = memory();
    let first = program
        .run(json!({ "brain": null }), Arc::clone(&mem))
        .expect("首轮");
    assert_eq!(first.route, ScriptRoute::Cerebellum);
    assert_eq!(first.ask, "q");
    assert_eq!(
        first.action_keys(),
        vec!["act".to_string()],
        "兜底动作随请求带出"
    );

    let second = program
        .run(
            json!({ "brain": { "pick": "left", "confidence": 0.9 } }),
            Arc::clone(&mem),
        )
        .expect("重放");
    assert_eq!(second.route, ScriptRoute::Act);
    assert_eq!(second.reason, "left", "结论要能被脚本读到");
}

#[test]
fn ask_timeout_is_clamped_to_sane_range() {
    let cases = [
        ("timeout_ms: 50", Some(MIN_ASK_TIMEOUT_MS)),
        ("timeout_ms: 900", Some(900)),
        ("timeout_ms: 60_000", Some(MAX_ASK_TIMEOUT_MS)),
        ("timeout_ms: 0", None),
    ];
    for (field, expected) in cases {
        let source = format!(
            r#"fn decide(input) {{ #{{ route: "cerebellum", actions: ["game_action_wait"], ask: "x", {field} }} }}"#
        );
        let output = run(&source, json!({})).unwrap();
        assert_eq!(output.timeout_ms, expected, "{field}");
    }
}

#[test]
fn malformed_output_is_rejected() {
    let err = run(r#"fn decide(input) { #{ route: "act" } }"#, json!({})).unwrap_err();
    assert!(matches!(err, ScriptError::Contract(_)), "{err}");

    let err = run(
        r#"fn decide(input) { #{ route: "teleport", actions: ["x"] } }"#,
        json!({}),
    )
    .unwrap_err();
    assert!(matches!(err, ScriptError::Contract(_)), "{err}");
}

#[test]
fn missing_decide_function_is_runtime_error() {
    let err = run(r#"fn other(input) { 1 }"#, json!({})).unwrap_err();
    assert!(matches!(err, ScriptError::Runtime(_)), "{err}");
}

#[test]
fn evaluation_limits_block_infinite_loops() {
    let err = run(
        r#"fn decide(input) { let x = 0; loop { x += 1; } }"#,
        json!({}),
    )
    .unwrap_err();
    assert!(matches!(err, ScriptError::Runtime(_)), "{err}");
}

/// 片段复用：片段编译成静态模块后，主脚本以 `命名空间::函数` 调用。
#[test]
fn shared_module_is_callable_from_script() {
    let module = super::compile_module("fn parse(x) { x + 1 }").expect("片段应可编译");
    let shared = vec![("frame_lib".to_string(), module)];
    let program = ScriptProgram::compile_with_shared(
        r#"
        fn decide(input) {
            #{ route: "act", actions: ["game_action_wait"], reason: frame_lib::parse(input.n).to_string() }
        }
        "#,
        &shared,
    )
    .expect("引用了已注册片段的脚本应可编译");

    let output = program.run(json!({"n": 7}), memory()).expect("应可执行");
    assert_eq!(output.reason, "8");
}

/// 引用了未注册的命名空间：rhai 不在编译期拒绝（它把 `ns::fn` 当运行时解析），
/// 所以在运行期以 Runtime 错误暴露，由调用方按「脚本失效」降级。
#[test]
fn unknown_namespace_fails_at_runtime() {
    let program = ScriptProgram::compile_with_shared(
        r#"fn decide(input) { #{ route: "act", actions: [missing_lib::f(1)] } }"#,
        &[],
    )
    .expect("rhai 不在编译期解析命名空间");
    let err = program.run(json!({}), memory()).unwrap_err();
    assert!(matches!(err, ScriptError::Runtime(_)), "{err}");
}

/// 片段可以用 `mem_*`：宿主函数在运行期引擎上全局注册，静态模块里的函数调用时
/// 按全局作用域解析。缓存 / 去重类公共库（`seen_before` 之类）依赖这一点。
#[test]
fn shared_module_can_call_host_memory() {
    let module = super::compile_module(
        r#"
        fn seen_before(key) {
            let hit = mem_exists(key);
            mem_set(key, 1);
            hit
        }
        "#,
    )
    .expect("片段应可编译");
    let shared = vec![("cache_lib".to_string(), module)];
    let program = ScriptProgram::compile_with_shared(
        r#"
        fn decide(input) {
            #{ route: "act", actions: ["game_action_wait"], reason: cache_lib::seen_before("k").to_string() }
        }
        "#,
        &shared,
    )
    .expect("脚本应可编译");

    let mem = memory();
    let first = program.run(json!({}), Arc::clone(&mem)).expect("首次执行");
    assert_eq!(first.reason, "false");
    let second = program
        .run(json!({}), Arc::clone(&mem))
        .expect("第二次执行");
    assert_eq!(second.reason, "true", "同一会话内应命中片段里的缓存");
}
