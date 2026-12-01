//! 通用适配层：把规则集包成现有 `Policy` trait，承接旧调用方（think_loop / compaction 等）。
//!
//! ⚠️ 纯计算层，零 DAO/DB 依赖。取数规则由 [`FactProvider`] 注入：
//! - 默认 [`MetricsFactProvider`]：把整个 `Metrics` 投影成事实桶（调用方「给全部」）
//! - 自定义 provider：可补非 `Metrics` 事实源（用户取消标志、运行时服务等）
//!
//! 输出拍平规则：结构化决策 `A` 经 [`HitId`] 拍平成命中 id，接 `evaluate -> Vec<String>`。
//! 这是兼容形态——新代码应直接走 [`RuleSet::decide`] 拿结构化决策，别反向依赖本适配层。

use super::{Facts, HitId, Judgement, NoopJudgement, RuleOutput, RuleSet};
use crate::pkg::policy::Metrics;
use std::sync::{Arc, Mutex};

/// 事实提供者：把业务上下文（Metrics）投影成规则集事实桶。
///
/// 调用方把「拥有的全部参数」交给 provider，provider 决定如何投影；
/// 规则集只按 key 自取，双方不互相声明依赖（依赖翻转）。
pub trait FactProvider: Send + Sync {
    fn collect(&self, metrics: &Metrics) -> Facts;
}

/// 默认 provider：整个 `Metrics` 键值桶原样投影（含 `game.facts` 等复合值）。
pub struct MetricsFactProvider;

impl FactProvider for MetricsFactProvider {
    fn collect(&self, metrics: &Metrics) -> Facts {
        metrics.to_facts()
    }
}

/// 通用策略适配层：规则集 + 取数器 + 判定源 → `dyn Policy`。
///
/// 与旧 `RuleSetPolicy` 的区别：事实来源不再写死为单个 `game.facts` 键，
/// 而是由 [`FactProvider`] 决定，因此能承接任意 `Metrics`-based 旧调用方。
pub struct LegacyPolicyAdapter<A: RuleOutput + HitId> {
    id: String,
    name: String,
    condition_desc: String,
    facts_key: Option<String>,
    rule_set: Arc<RuleSet<A>>,
    judgement: Arc<dyn Judgement>,
    fact_provider: Arc<dyn FactProvider>,
    prefix_action_id: bool,
    init_facts: Facts,
    /// 蓝图来源标记（db / const / unknown），只进统计不改裁决
    source: &'static str,
    /// 最近一次 evaluate 的本帧读取留痕（`Policy::evaluate` 是 &self）
    last_reads: Mutex<Vec<String>>,
}

impl<A: RuleOutput + HitId> LegacyPolicyAdapter<A> {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        rule_set: impl Into<Arc<RuleSet<A>>>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            condition_desc: "规则集命中".to_string(),
            facts_key: None,
            rule_set: rule_set.into(),
            judgement: Arc::new(NoopJudgement),
            fact_provider: Arc::new(MetricsFactProvider),
            prefix_action_id: true,
            init_facts: Facts::new(),
            source: "unknown",
            last_reads: Mutex::new(Vec::new()),
        }
    }

    /// 注入判定源，让规则集 `Policy(id)` 条件复用现有策略集
    pub fn with_judgement(mut self, judgement: Arc<dyn Judgement>) -> Self {
        self.judgement = judgement;
        self
    }

    /// 注入取数器（覆盖默认全桶投影）
    pub fn with_fact_provider(mut self, provider: Arc<dyn FactProvider>) -> Self {
        self.fact_provider = provider;
        self
    }

    /// 仅从 `Metrics` 的某个复合键取事实（兼容旧 `game.facts` 用法）
    pub fn with_facts_key(mut self, key: impl Into<String>) -> Self {
        self.facts_key = Some(key.into());
        self
    }

    /// 命中 id 是否带策略名前缀。默认 true（`{id}:{action}`，兼容旧桥）；
    /// think_loop 等按裸策略 id 映射结果的场景应关掉。
    pub fn with_bare_action_id(mut self) -> Self {
        self.prefix_action_id = false;
        self
    }

    pub fn with_condition_desc(mut self, desc: impl Into<String>) -> Self {
        self.condition_desc = desc.into();
        self
    }

    /// 注入初始化事实（配置阈值等一次性参数，每次执行打底、运行时事实可覆盖）
    pub fn with_init_facts(mut self, init: Facts) -> Self {
        self.init_facts = init;
        self
    }

    /// 注入蓝图来源标记（db / const），供统计区分「改 DB 生效」与代码兜底
    pub fn with_source(mut self, source: &'static str) -> Self {
        self.source = source;
        self
    }

    /// 蓝图版本号（来自 DAL 的 PO version；代码常量版为 0）
    pub fn rule_set_version(&self) -> i64 {
        self.rule_set.version()
    }

    /// 最近一次 evaluate 实际读取的 fact key / policy id
    pub fn last_reads(&self) -> Vec<String> {
        self.last_reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 按照注入的取数规则收集事实
    fn collect_facts(&self, metrics: &Metrics) -> Facts {
        match &self.facts_key {
            Some(key) => metrics.get_as::<Facts>(key).unwrap_or_default(),
            None => self.fact_provider.collect(metrics),
        }
    }

    fn flat_hit(&self, action: &A) -> String {
        if self.prefix_action_id {
            format!("{}:{}", self.id, action.id())
        } else {
            action.id().to_string()
        }
    }
}

impl<A: RuleOutput + HitId> crate::pkg::policy::Policy for LegacyPolicyAdapter<A> {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn condition_desc(&self) -> &str {
        &self.condition_desc
    }

    fn source(&self) -> &'static str {
        self.source
    }

    fn rule_set_version(&self) -> i64 {
        self.rule_set.version()
    }

    fn reads(&self) -> Vec<String> {
        self.last_reads()
    }

    fn required_metrics(&self) -> Vec<String> {
        // pull 模型下降级为诊断：声明 provider 提示的 key（无则空）
        vec![]
    }

    fn evaluate(&self, metrics: &Metrics) -> Vec<String> {
        let runtime_facts = self.collect_facts(metrics);
        let (decision, reads) = self.rule_set.decide_with_reads(
            self.init_facts.clone(),
            runtime_facts,
            0.0,
            Arc::clone(&self.judgement),
        );
        *self
            .last_reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = reads;
        match decision {
            Some(action) => vec![self.flat_hit(&action)],
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod tests;
