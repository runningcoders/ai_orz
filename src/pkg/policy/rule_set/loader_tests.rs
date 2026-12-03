use super::*;
use crate::pkg::policy::rule_set::{CheckSpec, Comparison, Condition, RuleNode};
use bonsai_bt::Behavior;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum TestAction {
    Go,
    Stop,
}

fn snapshot(set_json: &str, frags: &[(&str, &str)], defs: &[(&str, CheckSpec)]) -> ConfigSnapshot {
    ConfigSnapshot {
        definitions: defs
            .iter()
            .map(|(name, check)| DefinitionConfig {
                name: (*name).to_string(),
                check: check.clone(),
            })
            .collect(),
        fragments: frags
            .iter()
            .map(|(name, json)| TreeConfig {
                name: (*name).to_string(),
                tree_json: (*json).to_string(),
            })
            .collect(),
        sets: vec![TreeConfig {
            name: "root".to_string(),
            tree_json: set_json.to_string(),
        }],
    }
}

fn eq_check(fact: &str, value: serde_json::Value) -> CheckSpec {
    CheckSpec::Condition(Condition {
        fact: fact.to_string(),
        op: Comparison::Eq(value),
    })
}

#[test]
fn expand_resolves_fragment_ref_to_subtree() {
    let snap = snapshot(
        r#"{"Sequence":[{"Ref":"guard"},{"Act":"Go"}]}"#,
        &[("guard", r#"{"Check":"ready"}"#)],
        &[],
    );
    let tree = expand::<TestAction>("root", &snap).expect("展开应成功");
    match tree {
        Behavior::Sequence(children) => {
            assert_eq!(children.len(), 2);
            assert!(matches!(
                children[0],
                Behavior::Action(RuleNode::Check(CheckSpec::Key(ref k))) if k == "ready"
            ));
            assert!(matches!(
                children[1],
                Behavior::Action(RuleNode::Act(TestAction::Go))
            ));
        }
        _ => panic!("应是 Sequence"),
    }
}

#[test]
fn expand_resolves_definition_ref_to_check() {
    let snap = snapshot(
        r#"{"Ref":"rounds_gte_365"}"#,
        &[],
        &[(
            "rounds_gte_365",
            CheckSpec::Condition(Condition {
                fact: "rounds".to_string(),
                op: Comparison::Gte(serde_json::json!(365)),
            }),
        )],
    );
    let tree = expand::<TestAction>("root", &snap).expect("展开应成功");
    assert!(matches!(
        tree,
        Behavior::Action(RuleNode::Check(CheckSpec::Condition(ref c)))
            if c.fact == "rounds" && c.op == Comparison::Gte(serde_json::json!(365))
    ));
}

#[test]
fn expand_detects_cycle() {
    let snap = snapshot(
        r#"{"Ref":"a"}"#,
        &[("a", r#"{"Ref":"b"}"#), ("b", r#"{"Ref":"a"}"#)],
        &[],
    );
    let err = expand::<TestAction>("root", &snap).expect_err("应检测到循环");
    assert!(matches!(err, ExpandError::Cycle { .. }), "实际：{err}");
}

#[test]
fn expand_reports_missing_ref() {
    let snap = snapshot(r#"{"Ref":"ghost"}"#, &[], &[]);
    let err = expand::<TestAction>("root", &snap).expect_err("应报缺失引用");
    assert!(matches!(err, ExpandError::MissingRef { .. }));
}

#[test]
fn expand_rejects_multi_key_node_object() {
    // 多键节点语义歧义：旧实现遍历全部键、后写覆盖前写，配置写错不报错。
    let snap = snapshot(
        r#"{"Sequence":[{"Act":"Go"}],"Select":[{"Act":"Stop"}]}"#,
        &[],
        &[],
    );
    let err = expand::<TestAction>("root", &snap).expect_err("多键节点应报错");
    assert!(
        matches!(err, ExpandError::InvalidJson { ref reason, .. } if reason.contains("恰好一个键")),
        "实际：{err}"
    );
}

#[test]
fn expand_rejects_duplicate_name_across_tables() {
    let snap = snapshot(
        r#"{"Act":"Go"}"#,
        &[("dup", r#"{"Check":"x"}"#)],
        &[("dup", eq_check("x", serde_json::json!(1)))],
    );
    let err = expand::<TestAction>("root", &snap).expect_err("应报重名");
    assert!(matches!(err, ExpandError::DuplicateName(ref n) if n == "dup"));
}

#[test]
fn collect_reads_scans_all_conditions() {
    let snap = snapshot(
        r#"{"Sequence":[{"Ref":"guard"},{"Policy":"threat"},{"Act":"Go"}]}"#,
        &[("guard", r#"{"Check":{"fact":"rounds","op":{"Gte":365}}}"#)],
        &[],
    );
    let tree = expand::<TestAction>("root", &snap).expect("展开应成功");
    let reads = collect_reads(&tree);
    assert!(
        reads.contains(&"rounds".to_string()),
        "应含 rounds，实际 {reads:?}"
    );
    assert!(
        reads.contains(&"threat".to_string()),
        "应含 policy id，实际 {reads:?}"
    );
}
