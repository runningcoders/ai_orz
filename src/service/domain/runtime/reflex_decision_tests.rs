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
fn ordinary_frames_are_sampled_by_session_round() {
    assert!(!sample_ordinary(1));
    assert!(!sample_ordinary(REFLEX_SUMMARY_EVERY - 1));
    assert!(sample_ordinary(REFLEX_SUMMARY_EVERY));
    assert!(sample_ordinary(REFLEX_SUMMARY_EVERY * 3));
    // 宿主构造收尾上下文时 round=0 表示「无决策」，不能写出第 0 轮摘要
    assert!(!sample_ordinary(0));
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
