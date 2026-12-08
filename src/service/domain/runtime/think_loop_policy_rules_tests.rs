use super::*;
use crate::pkg::policy::Metrics;
use crate::pkg::policy::PolicyJudgement;
use crate::pkg::policy::builtin::{
    ConsecutiveLlmErrorsPolicy, ContextOverflowPolicy, FinalAnswerPolicy, MaxRoundsPolicy,
    NoProgressPolicy, TimeoutPolicy, TokenBudgetPolicy, UserCancelPolicy,
};
use crate::pkg::policy::builtin_scripts::THINK_EXIT_SCRIPT;
use crate::pkg::policy::policy_set;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

fn exit_program() -> Arc<ScriptProgram> {
    Arc::new(ScriptProgram::compile(THINK_EXIT_SCRIPT).expect("seed 退出脚本必须可编译"))
}

/// 一组对齐参数：老策略构造参数 + 脚本 init facts 同源。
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

/// 老策略组（参数来自 Params），仅用于脚本版影子对照。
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

/// 脚本侧 init facts（与 Params 同源）。
fn script_init_facts(p: &Params) -> Facts {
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

/// `no_progress` 注入源：注入真实 NoProgressPolicy。
fn script_judgement(p: &Params) -> Arc<dyn Judgement> {
    Arc::new(PolicyJudgement::new(vec![Arc::new(NoProgressPolicy::new(
        p.tool_limits.clone(),
    ))]))
}

fn script_policy(p: &Params, cancel: Arc<AtomicBool>) -> Box<dyn Policy> {
    build_script_exit_policy(
        exit_program(),
        script_init_facts(p),
        cancel,
        script_judgement(p),
    )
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

/// 影子断言：脚本版与老策略组在同一 Metrics 下的首个命中 id 一致。
fn assert_shadow_with(params: Params, metrics: &Metrics, cancel: Arc<AtomicBool>) {
    let old = legacy_policy(&params, Arc::clone(&cancel));
    let new = script_policy(&params, cancel);
    let old_first = old.evaluate(metrics).into_iter().next();
    let new_first = new.evaluate(metrics).into_iter().next();
    assert_eq!(old_first, new_first, "脚本与老策略命中 id 应一致");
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
    // 配置键全部缺失 → 脚本里的 cfg() 取 0 → 阈值分支不命中。
    let metrics = base_metrics()
        .with("context_tokens", 99999u64)
        .with("total_tokens", 99999u64);
    let cancel = Arc::new(AtomicBool::new(false));
    let new = build_script_exit_policy(
        exit_program(),
        Facts::new(),
        cancel,
        script_judgement(&active_params()),
    );
    assert_eq!(
        new.evaluate(&metrics).into_iter().next(),
        None,
        "配置键缺失时脚本应全部禁用"
    );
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
fn exit_script_compiles() {
    assert!(
        ScriptProgram::compile(THINK_EXIT_SCRIPT).is_ok(),
        "seed 退出策略脚本必须可编译"
    );
}
