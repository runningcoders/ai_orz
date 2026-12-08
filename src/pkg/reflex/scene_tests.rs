use serde_json::json;

use super::{scene_fingerprint, scene_fingerprint_with};
use crate::pkg::adapter::game::GameProtocol;
use crate::pkg::reflex::signal::SensorSignal;
use crate::pkg::reflex::state_view::project_state;

fn signal(kind: &str, payload: serde_json::Value) -> SensorSignal {
    SensorSignal::new("screen", kind, payload)
}

#[test]
fn same_situation_yields_same_fingerprint() {
    let a = signal(
        "frame",
        json!({"player_x": 3, "player_y": 5, "wall_left": 1}),
    );
    let b = signal(
        "frame",
        json!({"wall_left": 1, "player_y": 5, "player_x": 3}),
    );
    assert_eq!(scene_fingerprint(&a), scene_fingerprint(&b));
}

#[test]
fn changed_situation_changes_fingerprint() {
    let a = signal("frame", json!({"player_x": 3}));
    let b = signal("frame", json!({"player_x": 4}));
    assert_ne!(scene_fingerprint(&a), scene_fingerprint(&b));
}

#[test]
fn volatile_keys_are_excluded() {
    let a = signal(
        "frame",
        json!({"player_x": 3, "frame": 1, "tick_ms": 100, "at_ms": 999}),
    );
    let b = signal(
        "frame",
        json!({"player_x": 3, "frame": 999, "tick_ms": 7, "at_ms": 1}),
    );
    assert_eq!(scene_fingerprint(&a), scene_fingerprint(&b));
    assert!(!scene_fingerprint(&a).contains("frame="));
    assert!(!scene_fingerprint(&a).contains("tick_ms="));
}

#[test]
fn kind_is_part_of_fingerprint() {
    let a = signal("frame", json!({"x": 1}));
    let b = signal("enemy_near", json!({"x": 1}));
    assert_ne!(scene_fingerprint(&a), scene_fingerprint(&b));
}

#[test]
fn arrays_and_objects_are_flattened_to_scalars() {
    let a = signal(
        "state",
        json!({"grid": [[0, 1], [1, 0]], "nested": {"hp": 3}}),
    );
    let fp = scene_fingerprint(&a);
    assert!(fp.contains("grid[0][0]=0"), "{fp}");
    assert!(fp.contains("nested.hp=3"), "{fp}");
    let same = signal(
        "state",
        json!({"nested": {"hp": 3}, "grid": [[0, 1], [1, 0]]}),
    );
    assert_eq!(fp, scene_fingerprint(&same));
}

#[test]
fn images_and_long_text_are_excluded() {
    let a = signal(
        "frame",
        json!({"image": "data:image/png;base64,AAAA", "note": "x".repeat(200)}),
    );
    let fp = scene_fingerprint(&a);
    assert_eq!(fp, "frame");
}

#[test]
fn shell_stdout_is_not_guessed_without_declaration() {
    // 无协议声明时不猜 Shell 信封结构：stdout 是长字符串，不进通用摘要。
    // 要解析就在游戏协议 state.root_pointer 声明 "/stdout"。
    let a = signal(
        "state",
        json!({"exit_code": 0, "stdout": "{\"player_x\":3}"}),
    );
    let fp = scene_fingerprint(&a);
    assert_eq!(fp, "state", "不猜 stdout，指纹只剩 kind：{fp}");
    assert!(!fp.contains("player_x="), "{fp}");
    assert!(!fp.contains("stdout="), "{fp}");
}

#[test]
fn protocol_projection_uses_only_declared_fields() {
    let proto: GameProtocol = serde_json::from_value(json!({
        "game_id": "grid",
        "state": {
            "root_pointer": "/stdout",
            "fields": [{"name":"player_x","path":"/player_x","semantic":"当前 x"}]
        }
    }))
    .unwrap();
    let a = signal(
        "state",
        json!({"success": true, "stdout": "{\"player_x\":3,\"frame\":9}"}),
    );
    let b = signal(
        "state",
        json!({"success": false, "stdout": "{\"player_x\":3,\"frame\":77}"}),
    );
    let projected_a = project_state(&a.payload, Some(&proto));
    let projected_b = project_state(&b.payload, Some(&proto));
    let fp_a = scene_fingerprint_with(&a, Some(&projected_a));
    let fp_b = scene_fingerprint_with(&b, Some(&projected_b));
    assert_eq!(fp_a, fp_b);
    assert_eq!(fp_a, "state|player_x=3");
}

#[test]
fn declared_volatile_counter_does_not_change_fingerprint() {
    // P0 回归：样例协议把 step / frame 声明为字段，但标了 volatile。
    // 同一局面两帧只有 step 递增，指纹必须完全一致——否则去重 / 换招 /
    // 大脑介入三套计数会被每帧清零。
    let proto: GameProtocol = serde_json::from_value(json!({
        "game_id": "grid",
        "state": {
            "root_pointer": "/stdout",
            "fields": [
                {"name":"player_x","path":"/player_x"},
                {"name":"step","path":"/step","volatile":true},
                {"name":"frame","path":"/frame","volatile":true}
            ]
        }
    }))
    .unwrap();
    let fingerprint_at = |step: usize| {
        let signal = signal(
            "state",
            json!({"stdout": json!({"player_x": 3, "step": step, "frame": step}).to_string()}),
        );
        let projected = project_state(&signal.payload, Some(&proto));
        // volatile 字段仍进 facts / 小脑 state，只是不进指纹模板。
        assert_eq!(projected.facts["step"], json!(step));
        scene_fingerprint_with(&signal, Some(&projected))
    };
    assert_eq!(fingerprint_at(0), "state|player_x=3");
    assert_eq!(fingerprint_at(7), fingerprint_at(0));
}

#[test]
fn declared_but_missing_fields_stays_stable_instead_of_falling_back() {
    // P1 回归：声明存在但本帧没命中字段时，指纹固定为 kind，
    // 不回退通用扫描（否则协议配错时同一场景相邻帧会被判成两个场景）。
    let proto: GameProtocol = serde_json::from_value(json!({
        "game_id": "grid",
        "state": {"root_pointer": "/stdout", "fields": [{"name":"a","path":"/a"}]}
    }))
    .unwrap();
    let a = signal("state", json!({"stdout": "{}"}));
    let b = signal("state", json!({"stdout": "{\"noise\":1}"}));
    let fp_a = scene_fingerprint_with(&a, Some(&project_state(&a.payload, Some(&proto))));
    let fp_b = scene_fingerprint_with(&b, Some(&project_state(&b.payload, Some(&proto))));
    assert_eq!(fp_a, "state");
    assert_eq!(fp_b, fp_a);
}
