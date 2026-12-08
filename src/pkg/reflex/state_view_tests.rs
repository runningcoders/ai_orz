use serde_json::{Value, json};

use super::{project_state, state_fingerprint};
use crate::pkg::adapter::game::GameProtocol;

fn protocol(value: Value) -> GameProtocol {
    serde_json::from_value(value).expect("协议声明应可解析")
}

#[test]
fn render_within_keeps_whole_lines_and_marks_dropped_fields() {
    let proto = protocol(json!({
        "game_id": "grid",
        "state": {
            "fields": [
                {"name":"a","path":"/a"},
                {"name":"b","path":"/b"},
                {"name":"c","path":"/c"}
            ]
        }
    }));
    let view = project_state(&json!({"a":1,"b":2,"c":3}), Some(&proto));
    let rendered = view.render_within(1);
    assert!(rendered.starts_with("- a: 1"));
    assert!(rendered.contains("另有 2 个声明字段未展示"));
}

#[test]
fn oversized_field_is_truncated_with_marker() {
    let proto = protocol(json!({
        "game_id": "grid",
        "state": {
            "fields": [{"name":"board","path":"/board"}]
        }
    }));
    let view = project_state(&json!({"board": "字".repeat(5000)}), Some(&proto));
    assert!(view.lines[0].contains("字段过长已截断"));
}

#[test]
fn no_declaration_returns_empty_view() {
    let payload = json!({"stdout": "{\"status\":\"playing\"}"});
    let view = project_state(&payload, None);
    assert!(!view.declared);
    assert!(view.is_empty());
    assert!(view.facts.is_empty());
}

#[test]
fn projects_declared_fields_from_shell_stdout() {
    let proto = protocol(json!({
        "game_id": "grid",
        "state": {
            "root_pointer": "/stdout",
            "fields": [
                {"name":"status","path":"/status","label":"对局状态","semantic":"playing/won/lost"},
                {"name":"player","path":"/player","label":"我在哪儿","semantic":"当前所在格"},
                {"name":"path_distance","path":"/path_distance"},
                {"name":"missing","path":"/not_there"},
                {"name":"empty","path":"/empty"}
            ]
        }
    }));
    let stdout = json!({
        "status": "playing",
        "player": {"x": 1, "y": 2},
        "path_distance": 31,
        "empty": null
    });
    let payload = json!({"success": true, "stdout": stdout.to_string()});
    let view = project_state(&payload, Some(&proto));

    assert!(view.declared);
    assert_eq!(view.lines.len(), 3);
    assert_eq!(
        view.lines[0],
        "- 对局状态(status): playing — playing/won/lost"
    );
    assert_eq!(
        view.lines[1],
        "- 我在哪儿(player): {\"x\":1,\"y\":2} — 当前所在格"
    );
    assert_eq!(view.lines[2], "- path_distance: 31");
    assert_eq!(view.facts["status"], json!("playing"));
    assert_eq!(view.facts["player"], json!({"x": 1, "y": 2}));
    assert_eq!(view.facts["path_distance"], json!(31));
    assert!(!view.facts.contains_key("missing"));
    assert!(!view.facts.contains_key("empty"));
}

#[test]
fn bare_json_state_without_root_pointer() {
    let proto = protocol(json!({
        "game_id": "board",
        "state": {
            "fields": [
                {"name":"phase","path":"/phase","semantic":"当前阶段"}
            ]
        }
    }));
    let view = project_state(&json!({"phase": "loading"}), Some(&proto));
    assert_eq!(view.lines, vec!["- phase: loading — 当前阶段"]);
    assert_eq!(view.facts["phase"], json!("loading"));
}

#[test]
fn missing_root_pointer_marks_declared_but_empty() {
    let proto = protocol(json!({
        "game_id": "x",
        "state": {"root_pointer": "/stdout", "fields": [{"name":"a","path":"/a"}]}
    }));
    let view = project_state(&json!({"body": {"a": 1}}), Some(&proto));
    assert!(view.declared);
    assert!(view.is_empty());
}

#[test]
fn malformed_field_paths_are_skipped() {
    let proto = protocol(json!({
        "game_id": "x",
        "state": {
            "fields": [
                {"name":"bad","path":"a"},
                {"name":"good","path":"/a"}
            ]
        }
    }));
    let view = project_state(&json!({"a": 1}), Some(&proto));
    assert_eq!(view.lines, vec!["- good: 1"]);
    assert_eq!(view.facts.len(), 1);
}

#[test]
fn volatile_fields_stay_in_facts_but_not_in_fingerprint_template() {
    let proto = protocol(json!({
        "game_id": "grid",
        "state": {
            "root_pointer": "/stdout",
            "fields": [
                {"name":"player_x","path":"/player_x"},
                {"name":"step","path":"/step","volatile":true},
                {"name":"status","path":"/status"}
            ]
        }
    }));
    let stdout = json!({"player_x": 3, "step": 9, "status": "playing"}).to_string();
    let view = project_state(&json!({"stdout": stdout}), Some(&proto));

    assert_eq!(view.facts["step"], json!(9), "易变字段仍进规则集事实");
    assert_eq!(view.lines.len(), 3, "易变字段仍进小脑 state");
    assert!(
        !view.fingerprint_facts.contains_key("step"),
        "易变字段不进指纹模板"
    );
    assert_eq!(view.fingerprint(), "player_x=3|status=playing");
}

#[test]
fn state_fingerprint_takes_rules_and_json_directly() {
    // 协议配套的提取器：给规则 + JSON 直接出指纹，不依赖 SensorSignal。
    let proto = protocol(json!({
        "game_id": "board",
        "state": {
            "fields": [
                {"name":"goal","path":"/goal"},
                {"name":"frame","path":"/frame","volatile":true}
            ]
        }
    }));
    assert_eq!(
        state_fingerprint(&json!({"goal": "A1", "frame": 0}), &proto),
        "goal=A1"
    );
    assert_eq!(
        state_fingerprint(&json!({"goal": "A1", "frame": 42}), &proto),
        "goal=A1",
        "同一态势不同计数器 ⇒ 同一指纹"
    );
    assert_eq!(
        state_fingerprint(&json!({"goal": "B2", "frame": 43}), &proto),
        "goal=B2"
    );
}
