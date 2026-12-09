use super::*;
use crate::pkg::policy::{Metrics, Policy};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Verdict {
    Cancel,
    Approve,
}

impl HitId for Verdict {
    fn id(&self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Approve => "approve",
        }
    }
}

/// 等价 think_loop 的规则集：OR = Select，按优先级短路。
/// cancel 为 bool 事实，转向用字符串字段比较。
const EXIT_RULES: &str = r#"{
    "Select": [
        {
            "Sequence": [
                { "Action": { "Check": "user_cancel" } },
                { "Action": { "Act": "Cancel" } }
            ]
        },
        {
            "Sequence": [
                { "Action": { "Check": { "fact": "output_kind", "op": { "Eq": "final" } } } },
                { "Action": { "Act": "Approve" } }
            ]
        }
    ]
}"#;

/// 自定义 provider：补 Metrics 之外的取消标志，演示非 Metrics 事实源注入。
struct AugmentedProvider {
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl FactProvider for AugmentedProvider {
    fn collect(&self, metrics: &Metrics) -> Facts {
        let mut facts = metrics.to_facts();
        facts.insert(
            "user_cancel".to_string(),
            serde_json::json!(self.cancel.load(std::sync::atomic::Ordering::Relaxed)),
        );
        facts
    }
}

#[test]
fn adapter_maps_structured_decision_to_bare_hit_id() {
    let rule_set = RuleSet::<Verdict>::from_json(EXIT_RULES).expect("规则集应能反序列化");
    let adapter = LegacyPolicyAdapter::new("exit", "退出裁决", rule_set).with_bare_action_id();

    let metrics = Metrics::new()
        .with("user_cancel", true)
        .with("output_kind", "final");
    assert_eq!(adapter.evaluate(&metrics), vec!["cancel"]);

    let metrics = Metrics::new()
        .with("user_cancel", false)
        .with("output_kind", "final");
    assert_eq!(adapter.evaluate(&metrics), vec!["approve"]);
}

#[test]
fn adapter_with_prefix_keeps_legacy_hit_id_shape() {
    let rule_set = RuleSet::<Verdict>::from_json(EXIT_RULES).expect("规则集应能反序列化");
    let adapter = LegacyPolicyAdapter::new("exit", "退出裁决", rule_set);
    let metrics = Metrics::new().with("user_cancel", true);
    assert_eq!(adapter.evaluate(&metrics), vec!["exit:cancel"]);
}

#[test]
fn custom_fact_provider_injects_non_metrics_source() {
    let rule_set = RuleSet::<Verdict>::from_json(EXIT_RULES).expect("规则集应能反序列化");
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let adapter = LegacyPolicyAdapter::new("exit", "退出裁决", rule_set)
        .with_bare_action_id()
        .with_fact_provider(Arc::new(AugmentedProvider {
            cancel: Arc::clone(&cancel),
        }));

    // Metrics 里没有 cancel 事实，全靠 provider 注入
    assert!(adapter.evaluate(&Metrics::new()).is_empty());
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(adapter.evaluate(&Metrics::new()), vec!["cancel"]);
}

#[test]
fn adapter_no_hit_when_no_condition_matches() {
    let rule_set = RuleSet::<Verdict>::from_json(EXIT_RULES).expect("规则集应能反序列化");
    let adapter = LegacyPolicyAdapter::new("exit", "退出裁决", rule_set).with_bare_action_id();
    let metrics = Metrics::new()
        .with("user_cancel", false)
        .with("output_kind", "thinking");
    assert!(adapter.evaluate(&metrics).is_empty());
}

#[test]
fn adapter_metadata_flows_into_policy_exec_event() {
    let rule_set = RuleSet::<Verdict>::from_json(EXIT_RULES)
        .expect("规则集应能反序列化")
        .with_version(9);
    let adapter = LegacyPolicyAdapter::new("exit", "退出裁决", rule_set)
        .with_bare_action_id()
        .with_source("db");

    let metrics = Metrics::new().with("user_cancel", true);
    let hits = adapter.evaluate(&metrics);
    assert_eq!(hits, vec!["cancel"]);
    assert_eq!(adapter.rule_set_version(), 9);
    assert_eq!(adapter.source(), "db");
    assert!(
        adapter.last_reads().iter().any(|key| key == "user_cancel"),
        "evaluate 后应记录本帧实际读取的 key"
    );

    let event = crate::models::events::PolicyExecEvent::from_policy(
        &adapter,
        &metrics,
        hits[0].clone(),
        true,
    );
    assert_eq!(event.policy_name, "exit");
    assert_eq!(event.source, "db");
    assert_eq!(event.rule_set_version, 9);
    assert!(event.reads_json.contains("user_cancel"));
    assert!(event.hit);
}
