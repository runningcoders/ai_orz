use super::game::{Direction, GameAction};
use super::*;
use serde::{Deserialize, Serialize};

const CHECK_RULES: &str = r#"{
    "Select": [
        {
            "Sequence": [
                { "Action": { "Check": "bomb_imminent" } },
                { "Action": { "Act": { "Move": "Left" } } }
            ]
        },
        { "Action": { "Act": "Wait" } }
    ]
}"#;

const CONDITION_RULES: &str = r#"{
    "Select": [
        {
            "Sequence": [
                { "Action": { "Check": { "fact": "rounds", "op": { "Gte": 365 } } } },
                { "Action": { "Act": "Wait" } }
            ]
        },
        { "Action": { "Act": { "Move": "Right" } } }
    ]
}"#;

const POLICY_RULES: &str = r#"{
    "Select": [
        {
            "Sequence": [
                { "Action": { "Policy": "threat_near" } },
                { "Action": { "Act": "Interact" } }
            ]
        },
        { "Action": { "Act": "Wait" } }
    ]
}"#;

fn facts(pairs: &[(&str, serde_json::Value)]) -> Facts {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

fn bool_facts(pairs: &[(&str, bool)]) -> Facts {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), serde_json::json!(value)))
        .collect()
}

fn noop() -> Arc<dyn Judgement> {
    Arc::new(NoopJudgement)
}

struct ThreatPolicy;

impl Policy for ThreatPolicy {
    fn id(&self) -> &str {
        "threat_near"
    }

    fn name(&self) -> &str {
        "威胁接近"
    }

    fn condition_desc(&self) -> &str {
        "threat == true"
    }

    fn required_metrics(&self) -> Vec<String> {
        vec!["threat".to_string()]
    }

    fn evaluate(&self, metrics: &Metrics) -> Vec<String> {
        if metrics.get_bool("threat").unwrap_or(false) {
            vec!["threat_near".to_string()]
        } else {
            Vec::new()
        }
    }
}

fn judgement() -> Arc<dyn Judgement> {
    Arc::new(PolicyJudgement::new(vec![Arc::new(ThreatPolicy)]))
}

#[test]
fn check_condition_then_action() {
    let rule_set = RuleSet::<GameAction>::from_json(CHECK_RULES).expect("规则集应能反序列化");
    let mut execution = rule_set.new_execution(Facts::new(), noop());

    assert_eq!(
        execution.tick(bool_facts(&[("bomb_imminent", true)]), 0.0),
        Some(GameAction::Move(Direction::Left))
    );
    // bonsai 结束后默认停住；执行器应自动复位，下一帧按新事实决策
    assert_eq!(
        execution.tick(bool_facts(&[("bomb_imminent", false)]), 0.0),
        Some(GameAction::Wait)
    );
}

#[test]
fn comparison_condition_supports_gte() {
    let rule_set = RuleSet::<GameAction>::from_json(CONDITION_RULES).expect("规则集应能反序列化");
    let mut execution = rule_set.new_execution(Facts::new(), noop());

    assert_eq!(
        execution.tick(facts(&[("rounds", serde_json::json!(400))]), 0.0),
        Some(GameAction::Wait)
    );
    assert_eq!(
        execution.tick(facts(&[("rounds", serde_json::json!(100))]), 0.0),
        Some(GameAction::Move(Direction::Right))
    );
}

#[test]
fn init_facts_are_merged_and_runtime_overrides() {
    let rule_set = RuleSet::<GameAction>::from_json(CONDITION_RULES).expect("规则集应能反序列化");
    // init 提供 rounds=400（命中）；runtime 不提供 → init 保留
    let init = facts(&[("rounds", serde_json::json!(400))]);
    let mut execution = rule_set.new_execution(init, noop());
    assert_eq!(execution.tick(Facts::new(), 0.0), Some(GameAction::Wait));

    // runtime 覆盖成 100 → 走另一分支
    assert_eq!(
        execution.tick(facts(&[("rounds", serde_json::json!(100))]), 0.0),
        Some(GameAction::Move(Direction::Right))
    );
}

#[test]
fn reads_track_actual_keys() {
    let rule_set = RuleSet::<GameAction>::from_json(CONDITION_RULES).expect("规则集应能反序列化");
    let mut execution = rule_set.new_execution(Facts::new(), noop());
    let _ = execution.tick(facts(&[("rounds", serde_json::json!(400))]), 0.0);
    assert!(execution.reads().contains(&"rounds".to_string()));
}

#[test]
fn policy_condition_reuses_existing_strategy_set() {
    let rule_set = RuleSet::<GameAction>::from_json(POLICY_RULES).expect("规则集应能反序列化");
    let mut execution = rule_set.new_execution(Facts::new(), judgement());

    assert_eq!(
        execution.tick(bool_facts(&[("threat", true)]), 0.0),
        Some(GameAction::Interact)
    );
    assert_eq!(
        execution.tick(bool_facts(&[("threat", false)]), 0.0),
        Some(GameAction::Wait)
    );
}

#[test]
fn policy_condition_without_judgement_fails_closed() {
    let rule_set = RuleSet::<GameAction>::from_json(POLICY_RULES).expect("规则集应能反序列化");
    let mut execution = rule_set.new_execution(Facts::new(), noop());

    assert_eq!(
        execution.tick(bool_facts(&[("threat", true)]), 0.0),
        Some(GameAction::Wait)
    );
}

#[test]
fn policy_bridge_maps_action_id() {
    let rule_set = RuleSet::<GameAction>::from_json(POLICY_RULES).expect("规则集应能反序列化");
    let policy = RuleSetPolicy::new("bomberman:reflex", "炸弹人反射手册", rule_set)
        .with_judgement(judgement());
    let metrics = Metrics::new().with(KEY_FACTS, serde_json::json!({ "threat": true }));

    assert_eq!(policy.required_metrics(), vec![KEY_FACTS]);
    assert_eq!(
        policy.evaluate(&metrics),
        vec!["bomberman:reflex:game_action_interact"]
    );
    assert!(policy.evaluate(&Metrics::new()).is_empty());
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum TextAction {
    Approve,
    Reject,
}

// RuleOutput 由 blanket impl 覆盖；只有兼容桥才需要 HitId
impl HitId for TextAction {
    fn id(&self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
        }
    }
}

#[test]
fn rule_set_is_generic_over_output_type() {
    let rule_set = RuleSet::<TextAction>::from_json(r#"{"Action":{"Act":"Approve"}}"#)
        .expect("规则集应能反序列化");
    assert_eq!(
        rule_set.decide(Facts::new(), 0.0, noop()),
        Some(TextAction::Approve)
    );
}

#[test]
fn bool_is_a_valid_output_without_hit_id() {
    // bool 不实现 HitId，但仍是合法输出（最简判定结果）
    let rule_set =
        RuleSet::<bool>::from_json(r#"{"Action":{"Act":true}}"#).expect("规则集应能反序列化");
    assert_eq!(rule_set.decide(Facts::new(), 0.0, noop()), Some(true));
}

#[test]
fn decide_with_reads_keeps_decision_and_exposes_frame_reads() {
    let rule_set = RuleSet::<TextAction>::from_json(
        r#"{"Sequence":[
            {"Action":{"Check":{"fact":"score","op":{"GteField":"threshold"}}}},
            {"Action":{"Act":"Approve"}}
        ]}"#,
    )
    .expect("规则集应能反序列化");

    let init = || {
        let mut facts = Facts::new();
        facts.insert("threshold".into(), serde_json::json!(5));
        facts
    };
    let runtime = || {
        let mut facts = Facts::new();
        facts.insert("score".into(), serde_json::json!(7));
        facts
    };

    // 决策与 decide_with_init 完全一致
    assert_eq!(
        rule_set.decide_with_reads(init(), runtime(), 0.0, noop()).0,
        rule_set.decide_with_init(init(), runtime(), 0.0, noop())
    );
    // GteField 两侧 key 都留痕（阈值来自 init，值来自 runtime）
    let (decision, reads) = rule_set.decide_with_reads(init(), runtime(), 0.0, noop());
    assert_eq!(decision, Some(TextAction::Approve));
    assert!(reads.iter().any(|key| key == "score"));
    assert!(reads.iter().any(|key| key == "threshold"));
}

#[test]
fn decide_all_collects_every_matching_branch_in_declaration_order() {
    let rule_set = RuleSet::<GameAction>::from_json(CHECK_RULES).expect("规则集应能反序列化");
    let mut facts = Facts::new();
    facts.insert("bomb_imminent".into(), serde_json::json!(true));

    // decide 短路：只返回第一个命中的分支
    assert_eq!(
        rule_set.decide(facts.clone(), 0.0, noop()),
        Some(GameAction::Move(Direction::Left))
    );

    // decide_all 不短路：两条都命中，priority 保留声明位置 0 / 1
    let hits = rule_set.decide_all(Facts::new(), facts, 0.0, noop());
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].priority, 0);
    assert_eq!(hits[0].action, GameAction::Move(Direction::Left));
    assert_eq!(hits[1].priority, 1);
    assert_eq!(hits[1].action, GameAction::Wait);
}

#[test]
fn decide_all_keeps_priority_gap_when_early_branches_miss() {
    let rule_set = RuleSet::<GameAction>::from_json(CHECK_RULES).expect("规则集应能反序列化");
    // bomb_imminent=false：第 0 分支不命中，只有第 1 分支产出，priority 仍是 1
    let hits = rule_set.decide_all(Facts::new(), Facts::new(), 0.0, noop());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].priority, 1);
    assert_eq!(hits[0].action, GameAction::Wait);
}

#[test]
fn decide_all_treats_non_select_root_as_single_branch() {
    let rule_set = RuleSet::<GameAction>::from_json(r#"{"Action":{"Act":"Wait"}}"#)
        .expect("规则集应能反序列化");
    let hits = rule_set.decide_all(Facts::new(), Facts::new(), 0.0, noop());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].priority, 0);
    assert_eq!(hits[0].action, GameAction::Wait);
}

#[test]
fn action_group_emits_all_actions_in_order() {
    let rule_set = RuleSet::<GameAction>::from_json(
        r#"{"Action":{"Acts":[{"Move":"Right"},{"Move":"Right"},{"Move":"Up"}]}}"#,
    )
    .expect("动作组应能反序列化");
    let expected = vec![
        GameAction::Move(Direction::Right),
        GameAction::Move(Direction::Right),
        GameAction::Move(Direction::Up),
    ];
    assert_eq!(rule_set.decide_group(Facts::new(), 0.0, noop()), expected);
    // 单动作 API 仍取主动作，旧调用方无需改。
    assert_eq!(
        rule_set.decide(Facts::new(), 0.0, noop()),
        Some(GameAction::Move(Direction::Right))
    );
    let hits = rule_set.decide_all(Facts::new(), Facts::new(), 0.0, noop());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].action, GameAction::Move(Direction::Right));
    assert_eq!(hits[0].actions, expected);
}

#[test]
fn loader_expands_acts_and_rejects_empty_group() {
    let tree = serde_json::json!({
        "Acts": [{"Move": "Left"}, {"Move": "Left"}]
    });
    let behavior = loader::expand_inline::<GameAction>("demo", &tree).unwrap();
    let rule_set = RuleSet::new(behavior);
    assert_eq!(
        rule_set.decide_group(Facts::new(), 0.0, noop()),
        vec![
            GameAction::Move(Direction::Left),
            GameAction::Move(Direction::Left),
        ]
    );

    let empty = serde_json::json!({"Acts": []});
    assert!(loader::expand_inline::<GameAction>("demo", &empty).is_err());
}

/// 引导技能里的三层守护示例必须能被 loader 原样展开并产出元动作。
#[test]
fn loader_supports_history_guards_with_meta_actions() {
    let tree = serde_json::json!({
        "Select": [
            {"Sequence": [
                {"Check": {"fact": "hist_scene_cerebellum_n", "op": {"Gte": 3}}},
                {"Act": "AskBrain"}
            ]},
            {"Sequence": [
                {"Check": {"fact": "hist_oscillating", "op": {"Gte": 1}}},
                {"Act": "AskCerebellum"}
            ]},
            {"Act": "Wait"}
        ]
    });
    let behavior = loader::expand_inline::<GameAction>("guard-demo", &tree).unwrap();
    let rule_set = RuleSet::new(behavior);

    let mut stuck = Facts::new();
    stuck.insert("hist_scene_cerebellum_n".into(), serde_json::json!(3));
    assert_eq!(
        rule_set.decide_with_init(Facts::new(), stuck, 0.0, noop()),
        Some(GameAction::AskBrain)
    );

    let mut oscillating = Facts::new();
    oscillating.insert("hist_oscillating".into(), serde_json::json!(1));
    assert_eq!(
        rule_set.decide_with_init(Facts::new(), oscillating, 0.0, noop()),
        Some(GameAction::AskCerebellum)
    );

    assert_eq!(
        rule_set.decide_with_init(Facts::new(), Facts::new(), 0.0, noop()),
        Some(GameAction::Wait)
    );
}
