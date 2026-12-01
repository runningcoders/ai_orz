use super::*;
use crate::pkg::policy::PolicyJudgement;
use crate::pkg::policy::builtin::{
    ConsecutiveLlmErrorsPolicy, ContextOverflowPolicy, FinalAnswerPolicy, MaxRoundsPolicy,
    NoProgressPolicy, TimeoutPolicy, TokenBudgetPolicy, UserCancelPolicy,
};
use crate::pkg::policy::policy_set;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

/// 一组对齐参数：老策略构造参数 + 规则集 init facts 同源。
#[derive(Clone)]
struct Params {
    context_overflow: u64,
    max_rounds: usize,
    timeout_secs: u64,
    tool_limits: HashMap<String, usize>,
    token_budget: u64,
    llm_budget: u64,
}

fn active_params() -> Params {
    Params {
        context_overflow: 500,
        max_rounds: 5,
        timeout_secs: 100,
        tool_limits: HashMap::new(),
        token_budget: 1000,
        llm_budget: 3,
    }
}

/// 老策略组（参数来自 Params）。
fn legacy_policy(p: &Params, cancel: Arc<AtomicBool>) -> Box<dyn Policy> {
    policy_set! {
        OR {
            UserCancelPolicy(cancel),
            FinalAnswerPolicy(),
            ContextOverflowPolicy(p.context_overflow),
            MaxRoundsPolicy(p.max_rounds),
            TimeoutPolicy(p.timeout_secs),
            NoProgressPolicy(p.tool_limits.clone()),
            TokenBudgetPolicy(p.token_budget),
            ConsecutiveLlmErrorsPolicy(p.llm_budget),
        }
    }
}

/// 规则集侧 init facts（与 Params 同源）。
fn rule_init_facts(p: &Params) -> Facts {
    let mut facts = Facts::new();
    facts.insert(
        "cfg.context_overflow".into(),
        serde_json::json!(p.context_overflow),
    );
    facts.insert("cfg.timeout_secs".into(), serde_json::json!(p.timeout_secs));
    facts.insert("cfg.token_budget".into(), serde_json::json!(p.token_budget));
    facts.insert(
        "cfg.llm_error_budget".into(),
        serde_json::json!(p.llm_budget),
    );
    facts
}

/// 规则集判定源：注入真实 NoProgressPolicy，让 `Policy("no_progress")` 复用它。
fn rule_judgement(p: &Params) -> Arc<dyn Judgement> {
    Arc::new(PolicyJudgement::new(vec![Arc::new(NoProgressPolicy::new(
        p.tool_limits.clone(),
    ))]))
}

fn base_metrics() -> Metrics {
    Metrics::new()
        .with("round_number", 1u64)
        .with("max_rounds", 5u64)
        .with("elapsed_secs", 10u64)
        .with("total_tokens", 100u64)
        .with("context_tokens", 100u64)
        .with("llm_consecutive_errors", 0u64)
        .with("output_kind", "thinking")
}

/// 影子断言：两组策略在同一 Metrics 下的首个命中 id 一致。
/// Select 短路首条 = `policy_set!` 声明顺序首个命中。
fn assert_shadow_with(params: Params, metrics: &Metrics, cancel: Arc<AtomicBool>) {
    let old = legacy_policy(&params, Arc::clone(&cancel));
    let new = build_rule_exit_policy(rule_init_facts(&params), cancel, rule_judgement(&params));
    let old_first = old.evaluate(metrics).into_iter().next();
    let new_first = new.evaluate(metrics).into_iter().next();
    assert_eq!(old_first, new_first, "影子对比命中 id 应一致");
}

fn assert_shadow(metrics: &Metrics, cancel: Arc<AtomicBool>) {
    assert_shadow_with(active_params(), metrics, cancel);
}

#[test]
fn shadow_no_hit_under_normal_thinking() {
    assert_shadow(&base_metrics(), Arc::new(AtomicBool::new(false)));
}

#[test]
fn shadow_user_cancel_has_top_priority() {
    let cancel = Arc::new(AtomicBool::new(true));
    let metrics = base_metrics().with("output_kind", "final");
    assert_shadow(&metrics, cancel);
}

#[test]
fn shadow_final_answer_hit() {
    let metrics = base_metrics().with("output_kind", "final");
    assert_shadow(&metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn shadow_context_overflow_hit() {
    let metrics = base_metrics().with("context_tokens", 600u64);
    assert_shadow(&metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn shadow_max_rounds_hit() {
    let metrics = base_metrics()
        .with("round_number", 5u64)
        .with("output_kind", "final");
    assert_shadow(&metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn shadow_timeout_hit() {
    let metrics = base_metrics().with("elapsed_secs", 120u64);
    assert_shadow(&metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn shadow_token_budget_hit() {
    let metrics = base_metrics().with("total_tokens", 1200u64);
    assert_shadow(&metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn shadow_llm_error_budget_hit() {
    let metrics = base_metrics().with("llm_consecutive_errors", 3u64);
    assert_shadow(&metrics, Arc::new(AtomicBool::new(false)));
}

// ===== 禁用语义（threshold=0）=====

#[test]
fn disabled_context_overflow_does_not_false_hit() {
    let mut p = active_params();
    p.context_overflow = 0;
    // context_tokens 远超 0，但配置为 0 应禁用（等价老 ThresholdPolicy）
    let metrics = base_metrics().with("context_tokens", 99999u64);
    assert_shadow_with(p, &metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn disabled_timeout_does_not_false_hit() {
    let mut p = active_params();
    p.timeout_secs = 0;
    let metrics = base_metrics().with("elapsed_secs", 99999u64);
    assert_shadow_with(p, &metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn disabled_token_budget_does_not_false_hit() {
    let mut p = active_params();
    p.token_budget = 0;
    let metrics = base_metrics().with("total_tokens", 99999u64);
    assert_shadow_with(p, &metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn disabled_llm_budget_does_not_false_hit() {
    let mut p = active_params();
    p.llm_budget = 0;
    let metrics = base_metrics().with("llm_consecutive_errors", 99999u64);
    assert_shadow_with(p, &metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn missing_config_key_is_disabled() {
    // 配置键全部缺失 → Gte 守卫对 None 恒 false → 不命中（等价老策略 threshold=0）
    let metrics = base_metrics()
        .with("context_tokens", 99999u64)
        .with("total_tokens", 99999u64);
    let cancel = Arc::new(AtomicBool::new(false));
    let old = legacy_policy(&active_params(), Arc::clone(&cancel));
    // 规则集侧：init facts 不放任何 cfg 键，但仍保留 max_rounds（来自 metrics）
    let new = build_rule_exit_policy(Facts::new(), cancel, rule_judgement(&active_params()));
    let old_first = old.evaluate(&metrics).into_iter().next();
    let new_first = new.evaluate(&metrics).into_iter().next();
    // 老策略有启用阈值会命中 context_overflow；此处只验证「缺 cfg 键时规则集不误命中」
    assert_ne!(old_first, Some("final_answer".to_string()));
    assert_eq!(new_first, None, "配置键缺失时规则集应全部禁用");
}

// ===== NoProgress 真实判定源复用 =====

#[test]
fn no_progress_reuses_real_policy_via_judgement() {
    let mut p = active_params();
    p.tool_limits.insert("search_memory".into(), 3);
    let metrics = base_metrics().with("tool_calls.search_memory", 5u64);
    assert_shadow_with(p, &metrics, Arc::new(AtomicBool::new(false)));
}

#[test]
fn rule_ruleset_deserializes() {
    let rs = RuleSet::<ExitVerdict>::from_json(THINK_EXIT_RULES);
    assert!(rs.is_ok(), "规则集 JSON 必须可反序列化");
}
