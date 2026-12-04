use super::*;
use crate::pkg::reflex::ReflexDecisionSource;
use crate::pkg::reflex::decision::REFLECTION_CONFIDENCE_THRESHOLD;
use serde_json::json;

#[test]
fn signal_facts_pins_source_and_kind_then_flattens_payload() {
    let signal = SensorSignal::new("screen", "enemy_near", json!({ "hp": 12, "enemy": true }));
    let facts = signal_facts(&signal);
    assert_eq!(facts["source"], json!("screen"));
    assert_eq!(facts["kind"], json!("enemy_near"));
    assert_eq!(facts["hp"], json!(12));
    assert_eq!(facts["enemy"], json!(true));
}

#[test]
fn signal_facts_payload_can_override_fixed_keys() {
    let signal = SensorSignal::new("screen", "frame", json!({ "source": "manual" }));
    let facts = signal_facts(&signal);
    assert_eq!(facts["source"], json!("manual"));
}

#[test]
fn priority_gap_uses_branch_declaration_distance() {
    // 同分支序号（跨技能并列）→ 差距 0，需要小脑裁决
    assert_eq!(
        priority_gap(&[
            ("game_action_move.up".into(), 0),
            ("game_action_wait".into(), 0)
        ]),
        Some(0)
    );
    // 相邻分支 → 差距 1，仍属旗鼓相当
    assert_eq!(
        priority_gap(&[
            ("game_action_move.up".into(), 1),
            ("game_action_wait".into(), 2)
        ]),
        Some(1)
    );
    // 差距 5 → 规则集意见明确，可直返
    assert_eq!(
        priority_gap(&[
            ("game_action_move.up".into(), 0),
            ("game_action_wait".into(), 5)
        ]),
        Some(5)
    );
    assert_eq!(priority_gap(&[]), None);
    assert_eq!(priority_gap(&[("game_action_wait".into(), 0)]), None);
}

#[test]
fn all_action_options_cover_full_action_ir() {
    let options = all_action_options();
    assert_eq!(options.len(), all_actions().len());
    assert!(options.contains_key(GameAction::Wait.action_key()));
    assert!(options.contains_key(GameAction::Move(Direction::Left).action_key()));
    assert!(
        options
            .get(GameAction::Interact.action_key())
            .is_some_and(|text| !text.is_empty())
    );
}

#[test]
fn ruleset_decision_carries_ranked_candidates_without_reflection_flag() {
    let ranked = vec![
        ("game_action_move.up".to_string(), 0),
        ("game_action_wait".to_string(), 3),
    ];
    let decision = ReflexDecision::from_ruleset("game_action_move.up", ranked.clone());
    assert_eq!(decision.source, ReflexDecisionSource::Ruleset);
    assert_eq!(
        decision.candidates,
        vec!["game_action_move.up", "game_action_wait"]
    );
    assert_eq!(decision.ranked_candidates, ranked);
    assert!(!decision.needs_reflection);
    assert!(decision.confidence.is_none());
}

#[test]
fn cerebellum_marks_low_confidence_as_reflection_candidate() {
    let ranked = vec![("game_action_move.up".to_string(), 0)];
    let low = ReflexDecision::from_cerebellum(
        "game_action_move.up",
        ranked.clone(),
        0.3,
        BTreeMap::new(),
    );
    assert_eq!(low.source, ReflexDecisionSource::Cerebellum);
    assert!(low.needs_reflection, "低置信度应标记为待反思");

    let high = ReflexDecision::from_cerebellum(
        "game_action_move.up",
        ranked,
        REFLECTION_CONFIDENCE_THRESHOLD + 0.1,
        BTreeMap::new(),
    );
    assert!(!high.needs_reflection, "高置信度不应标记反思");
}

#[test]
fn decision_fallback_prefers_first_candidate_or_safe_wait() {
    let ranked = vec![
        ("game_action_move.up".to_string(), 0),
        ("game_action_wait".to_string(), 2),
    ];
    let fallback = ReflexDecision::fallback(&ranked).unwrap();
    assert_eq!(fallback.action_key, "game_action_move.up");
    assert_eq!(fallback.source, ReflexDecisionSource::Fallback);
    assert!(fallback.needs_reflection, "降级本身就是待复盘场景");
    assert!(ReflexDecision::fallback(&[]).is_none());
}

#[test]
fn fallback_decision_keeps_first_candidate_or_waits() {
    let ranked = vec![
        ("game_action_move.up".to_string(), 0),
        ("game_action_wait".to_string(), 2),
    ];
    let decided = fallback_decision(&ranked);
    assert_eq!(decided.action_key, "game_action_move.up");
    assert_eq!(decided.source, ReflexDecisionSource::Fallback);
    assert!(decided.needs_reflection);

    let empty = fallback_decision(&[]);
    assert_eq!(empty.action_key, GameAction::Wait.action_key());
}

#[test]
fn track_change_advances_baseline_and_attaches_result() {
    let detector = Arc::new(crate::pkg::reflex::ReflexChangeDetector::new());
    let trace = ReflexTraceContext {
        session_id: "s".to_string(),
        round: 1,
        hit_stats: Arc::new(crate::pkg::reflex::ReflexHitStats::new()),
        sample_due: false,
        change_detector: detector.clone(),
    };
    let signal = SensorSignal::new("screen", "frame", json!({}));

    let first = track_change(&trace, &signal, fallback_decision(&[]));
    assert!(!first.change.is_change(), "首帧只立基线");

    // kind 未变、动作未变 → 无变化
    let second = track_change(&trace, &signal, fallback_decision(&[]));
    assert!(!second.change.is_change());

    // kind 突变 → 变化帧
    let event = SensorSignal::new("screen", "enemy_near", json!({}));
    let third = track_change(&trace, &event, fallback_decision(&[]));
    assert!(third.change.kind_changed);
    assert!(!third.change.action_changed);
    assert_eq!(third.change.reason(), "kind");

    // 动作切换 → 变化帧（kind 保持）
    let ranked = vec![("game_action_move.up".to_string(), 0)];
    let fourth = track_change(&trace, &event, fallback_decision(&ranked));
    assert!(fourth.change.action_changed);
    assert!(!fourth.change.kind_changed);
    assert_eq!(fourth.change.reason(), "action");
}

/// 决策 → 工具调用翻译：只有 tool: 步骤产出调用，args 透传给工具；
/// 按键步骤与未声明动作都返回空（IDL 是白名单，不猜工具）。
#[test]
fn resolve_action_tool_calls_reads_idl_bindings() {
    use crate::pkg::adapter::game::{GameInput, GameProtocol, registry};

    let game_id = "tool-backend-test";
    let protocol = GameProtocol {
        game_id: game_id.to_string(),
        version: 1,
        bindings: [(
            "game_action_move.up".to_string(),
            vec![
                GameInput::tool("game_move", json!({"direction": "up"})),
                GameInput {
                    target: "ArrowUp".to_string(),
                    hold_ms: 0,
                    args: None,
                },
            ],
        )]
        .into_iter()
        .collect(),
    };
    registry()
        .upsert(crate::pkg::adapter::game::CompiledGameProtocol::compile(protocol).unwrap())
        .unwrap();

    assert_eq!(
        resolve_action_tool_calls(game_id, "game_action_move.up"),
        vec![("game_move".to_string(), json!({"direction": "up"}))],
        "按键步骤应被过滤，只留工具调用"
    );
    assert!(
        resolve_action_tool_calls(game_id, "game_action_wait").is_empty(),
        "未声明动作不猜工具"
    );
    assert!(
        resolve_action_tool_calls("unknown-game", "game_action_move.up").is_empty(),
        "未注册游戏不猜工具"
    );
}
