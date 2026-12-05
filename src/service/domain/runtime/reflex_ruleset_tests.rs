use super::load_artifact_ruleset;
use crate::models::reflex_artifact::ReflexArtifact;
use crate::models::reflex_ruleset_source::ReflexRulesetSource;
use crate::pkg::policy::rule_set::game::GameAction;
use crate::pkg::policy::rule_set::loader::expand_inline;
use serde_json::json;

fn artifact_with_tree(tree: serde_json::Value) -> ReflexArtifact {
    ReflexArtifact {
        ruleset: Some(ReflexRulesetSource {
            name: "bomberman-live".to_string(),
            tree,
        }),
        ..Default::default()
    }
}

#[test]
fn inline_tree_expands_without_three_tables() {
    // Act 是 GameAction 的 serde 枚举形状（不是 action_key 字符串）：
    // 带参 Move = {"Move":"Left"}，无参 = "Wait" / "Interact"。
    let tree = json!({"Select":[
        {"Sequence":[
            {"Check":{"fact":"kind","op":{"Eq":"bomb_near"}}},
            {"Act":{"Move":"Left"}}
        ]},
        {"Act":"Wait"}
    ]});
    let behavior =
        expand_inline::<GameAction>("bomberman-live", &tree).expect("内联树应可独立展开");
    assert!(matches!(behavior, bonsai_bt::Behavior::Select(_)));
    assert!(load_artifact_ruleset(&artifact_with_tree(tree)).is_some());
}

#[test]
fn inline_tree_rejects_ref_and_bad_nodes() {
    let with_ref = json!({"Select":[{"Ref":"builtin.guard_timeout"}]});
    assert!(expand_inline::<GameAction>("x", &with_ref).is_err());
    assert!(load_artifact_ruleset(&artifact_with_tree(with_ref)).is_none());

    let bad_node = json!({"Action": {"Act": "game_action_wait"}});
    assert!(expand_inline::<GameAction>("x", &bad_node).is_err());
}

#[test]
fn artifact_without_tree_falls_back() {
    assert!(load_artifact_ruleset(&ReflexArtifact::default()).is_none());
}

#[test]
fn act_payload_must_be_a_valid_game_action() {
    // action_key 字符串不是合法的 Act（那是给协议翻译用的输出，不是 GameAction serde）。
    let bad_act = json!({"Select":[{"Act":"game_action_wait"}]});
    assert!(load_artifact_ruleset(&artifact_with_tree(bad_act)).is_none());

    let good_act = json!({"Select":[{"Act":"Wait"}]});
    assert!(load_artifact_ruleset(&artifact_with_tree(good_act)).is_some());
}
