use std::sync::{Arc, Mutex};

use serde_json::json;

use super::engine::{ScriptError, ScriptProgram, ScriptRoute};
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
        output.actions,
        vec!["game_action_move.up", "game_action_interact"]
    );
    assert_eq!(output.reason, "冲");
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
fn brain_route_carries_hint_and_reason() {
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
    assert_eq!(output.hint, "血量 1，所有动作都试过");
    assert_eq!(output.scene, "s1");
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
