//! think_loop 退出裁决的「规则集版」实现。
//!
//! ⚠️ 本模块把 `build_policy_for_scene` 里的 8 个 OR 策略等价表达成一棵规则树，
//! 用 [`LegacyPolicyAdapter`] 接回旧 `Policy` 接口。生产优先从配置中心按名
//! (`think_exit`) 装载规则树；装载失败回退到代码常量 [`THINK_EXIT_RULES`]。
//!
//! 分层：规则树 JSON + 输出类型定义属 pkg 计算层的输入，本模块只做
//! 「组装」（经 DAL 取蓝图、注入 provider/judgement）——符合「组装在业务层、计算在 pkg」。

use crate::pkg::RequestContext;
use crate::pkg::policy::rule_set::{FactProvider, Facts, LegacyPolicyAdapter, RuleSet};
use crate::pkg::policy::{HitId, Judgement, Metrics, Policy};
use crate::service::dal::policy::RuleSetDal;
use common::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// 退出裁决的结构化输出：每个变体对应 think_loop 的一个退出 id。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ExitVerdict {
    UserCancel,
    FinalAnswer,
    ContextOverflow,
    MaxRounds,
    Timeout,
    NoProgress,
    TokenBudget,
    LlmErrorBudget,
}

impl HitId for ExitVerdict {
    fn id(&self) -> &'static str {
        match self {
            Self::UserCancel => "user_cancel",
            Self::FinalAnswer => "final_answer",
            Self::ContextOverflow => "context_overflow",
            Self::MaxRounds => "max_rounds",
            Self::Timeout => "timeout",
            Self::NoProgress => "no_progress",
            Self::TokenBudget => "token_budget",
            Self::LlmErrorBudget => "llm_error_budget",
        }
    }
}

/// 等价规则树（OR = Select，声明顺序即优先级，与 `build_policy_for_scene` 一致）。
///
/// 阈值类策略用 `GteField` 从黑板里的配置键取值（配置由调用方经 init facts 注入），
/// 而非写死阈值——这正是「调用方给全部、策略自己拉」的形态。
///
/// ⚠️ `threshold = 0` 禁用语义：老 `ThresholdPolicy` 是 `threshold>0 && value>=threshold`。
/// `GteField` 对缺失配置键恒 false（等价），但对「存在且为 0」会恒命中（无符号 >=0）。
/// 故每个阈值分支前置一条 `cfg.* Gte 1` 启用守卫，精确复刻禁用语义。
/// MaxRounds 无 0 禁用（max 来自 metrics，缺失默认 MAX），不加守卫。
/// NoProgress 用 `Policy(id)` 节点复用老策略（动态工具名无法静态枚举）。
pub const THINK_EXIT_RULES: &str = r#"{
    "Select": [
        { "Sequence": [
            { "Action": { "Check": "user_cancel" } },
            { "Action": { "Act": "UserCancel" } }
        ]},
        { "Sequence": [
            { "Action": { "Check": { "fact": "output_kind", "op": { "Eq": "final" } } } },
            { "Action": { "Act": "FinalAnswer" } }
        ]},
        { "Sequence": [
            { "Action": { "Check": { "fact": "cfg.context_overflow", "op": { "Gte": 1 } } } },
            { "Action": { "Check": { "fact": "context_tokens", "op": { "GteField": "cfg.context_overflow" } } } },
            { "Action": { "Act": "ContextOverflow" } }
        ]},
        { "Sequence": [
            { "Action": { "Check": { "fact": "round_number", "op": { "GteField": "max_rounds" } } } },
            { "Action": { "Act": "MaxRounds" } }
        ]},
        { "Sequence": [
            { "Action": { "Check": { "fact": "cfg.timeout_secs", "op": { "Gte": 1 } } } },
            { "Action": { "Check": { "fact": "elapsed_secs", "op": { "GteField": "cfg.timeout_secs" } } } },
            { "Action": { "Act": "Timeout" } }
        ]},
        { "Sequence": [
            { "Action": { "Policy": "no_progress" } },
            { "Action": { "Act": "NoProgress" } }
        ]},
        { "Sequence": [
            { "Action": { "Check": { "fact": "cfg.token_budget", "op": { "Gte": 1 } } } },
            { "Action": { "Check": { "fact": "total_tokens", "op": { "GteField": "cfg.token_budget" } } } },
            { "Action": { "Act": "TokenBudget" } }
        ]},
        { "Sequence": [
            { "Action": { "Check": { "fact": "cfg.llm_error_budget", "op": { "Gte": 1 } } } },
            { "Action": { "Check": { "fact": "llm_consecutive_errors", "op": { "GteField": "cfg.llm_error_budget" } } } },
            { "Action": { "Act": "LlmErrorBudget" } }
        ]}
    ]
}"#;

/// 取消标志 provider：把 `AtomicBool` 投影成 `user_cancel` 事实，
/// 其余 Metrics 键值原样透传。演示「非 Metrics 事实源」的可插拔注入。
pub struct CancelFactProvider {
    cancel_flag: Arc<AtomicBool>,
}

impl CancelFactProvider {
    pub fn new(cancel_flag: Arc<AtomicBool>) -> Self {
        Self { cancel_flag }
    }
}

impl FactProvider for CancelFactProvider {
    fn collect(&self, metrics: &Metrics) -> Facts {
        let mut facts = metrics.to_facts();
        facts.insert(
            "user_cancel".to_string(),
            serde_json::json!(self.cancel_flag.load(Ordering::Relaxed)),
        );
        facts
    }
}

/// 规则集 DAL 单例：持有 DAO 与按名缓存的蓝图，跨 run 复用。
///
/// ⚠️ 不是 run 级总线：按「规则名」缓存只读蓝图，与任何 run_id 无关——
/// 符合「注册表由调用方持有、禁 static HashMap<run_id, _>」的约束。
static EXIT_RULE_SET_DAL: OnceLock<RuleSetDal<ExitVerdict>> = OnceLock::new();

/// 按名从配置中心装载 `think_exit` 规则集。
///
/// DAL 未命中才查库 + 展开，命中直接返回缓存蓝图；TTL 内改 DB 即改行为。
/// 调用方负责在装载失败时回退到代码常量，不在此处吞错。
pub(crate) async fn load_exit_rule_set(ctx: RequestContext) -> Result<Arc<RuleSet<ExitVerdict>>> {
    let dal = EXIT_RULE_SET_DAL
        .get_or_init(|| RuleSetDal::new(crate::service::dao::policy::sqlite::dao()));
    dal.get(ctx, "think_exit")
        .await?
        .ok_or_else(|| Error::internal("配置中心未注册策略集 think_exit"))
}

/// 把规则集蓝图组装成旧 `Policy` 接口（产出裸命中 id，接 `map_triggered_to_result`）。
///
/// 代码常量版与 DB 版共用此组装，唯一差别是蓝图来源。
/// - `init_facts`：配置阈值（`cfg.*`），由调用方从 agent 配置解析后注入
/// - `judgement`：让 `Policy("no_progress")` 复用老 NoProgressPolicy
fn assemble_exit_policy(
    rule_set: Arc<RuleSet<ExitVerdict>>,
    init_facts: Facts,
    cancel_flag: Arc<AtomicBool>,
    judgement: Arc<dyn Judgement>,
    source: &'static str,
) -> Box<dyn Policy> {
    Box::new(
        LegacyPolicyAdapter::new("think_exit_rules", "思考退出裁决（规则集）", rule_set)
            .with_bare_action_id()
            .with_condition_desc("规则集版 think_loop 退出裁决")
            .with_fact_provider(Arc::new(CancelFactProvider::new(cancel_flag)))
            .with_judgement(judgement)
            .with_init_facts(init_facts)
            .with_source(source),
    )
}

/// 代码常量版：DB 装载失败时的 fallback，也供影子测试做等价对照。
pub(crate) fn build_rule_exit_policy(
    init_facts: Facts,
    cancel_flag: Arc<AtomicBool>,
    judgement: Arc<dyn Judgement>,
) -> Box<dyn Policy> {
    let rule_set =
        RuleSet::<ExitVerdict>::from_json(THINK_EXIT_RULES).expect("内置退出规则集必须是合法 JSON");
    assemble_exit_policy(
        Arc::new(rule_set),
        init_facts,
        cancel_flag,
        judgement,
        "const",
    )
}

/// DB 版：`rule_set` 由调用方从配置中心按名加载后传入。
pub(crate) fn build_rule_exit_policy_from(
    rule_set: Arc<RuleSet<ExitVerdict>>,
    init_facts: Facts,
    cancel_flag: Arc<AtomicBool>,
    judgement: Arc<dyn Judgement>,
) -> Box<dyn Policy> {
    assemble_exit_policy(rule_set, init_facts, cancel_flag, judgement, "db")
}

#[cfg(test)]
#[path = "think_loop_policy_rules_tests.rs"]
mod tests;
