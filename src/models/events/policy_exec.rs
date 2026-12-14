//! 策略执行事件：一次策略裁决 = 一条 AOP 事件。
//!
//! 事件承载「策略名 / 关键摘要 / 策略结果」三要素，既供可观测侧消费，
//! 也由 `PolicyExecStatsConsumer` 转成 `PolicyDecisionEvent` 落 DuckDB 统计表。
//! ⚠️ 未命中也发——统计要算命中率，只记命中会抬高分母。

use crate::pkg::aop::Event;
use crate::pkg::policy::{Metrics, Policy};
use common::enums::EventTopic;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyExecEvent {
    pub event_id: String,
    /// 策略 id（统计表按此分组算命中率）
    pub policy_name: String,
    /// 关键摘要：裁决现场的关键事实（轮次 / 耗时 / token / 连续错误）
    pub summary: String,
    /// 策略结果：命中 id；未命中为 "none"
    pub result: String,
    /// 是否命中（产出决策）
    pub hit: bool,
    /// 蓝图来源：db（配置中心）/ const（代码常量）/ unknown（非规则集策略）
    pub source: String,
    /// 蓝图版本号（DB PO version；非规则集策略为 0）
    pub rule_set_version: i64,
    /// 本帧实际读取的 fact key / policy id（JSON 数组）
    pub reads_json: String,
    pub created_at: i64,
}

impl PolicyExecEvent {
    pub fn new(
        policy_name: impl Into<String>,
        summary: impl Into<String>,
        result: impl Into<String>,
        hit: bool,
    ) -> Self {
        Self {
            event_id: common::id::TimeId::generate().to_string(),
            policy_name: policy_name.into(),
            summary: summary.into(),
            result: result.into(),
            hit,
            source: "unknown".to_string(),
            rule_set_version: 0,
            reads_json: "[]".to_string(),
            created_at: common::constants::utils::current_timestamp_ms(),
        }
    }

    /// 补齐规则集归因元数据（发布方从 `dyn Policy` 统一取，非规则集策略为默认值）
    pub fn with_meta(
        mut self,
        source: impl Into<String>,
        rule_set_version: i64,
        reads_json: impl Into<String>,
    ) -> Self {
        self.source = source.into();
        self.rule_set_version = rule_set_version;
        self.reads_json = reads_json.into();
        self
    }

    /// 从策略对象 + 裁决现场统一构造：所有入口（think_loop / summary_gate /
    /// message_route / compaction …）共用，保证事件字段齐全且口径一致。
    pub fn from_policy(
        policy: &dyn Policy,
        metrics: &Metrics,
        result: impl Into<String>,
        hit: bool,
    ) -> Self {
        let reads_json = serde_json::to_string(&policy.reads()).unwrap_or_else(|_| "[]".into());
        Self::new(policy.id(), summary_from_metrics(metrics), result, hit).with_meta(
            policy.source(),
            policy.rule_set_version(),
            reads_json,
        )
    }
}

/// 裁决现场关键事实摘要（只做诊断与统计归因，不参与裁决）。
/// 事实缺失按 0 处理，不阻塞事件发布。
pub fn summary_from_metrics(metrics: &Metrics) -> String {
    let facts = metrics.to_facts();
    let get = |key: &str| facts.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    format!(
        "round={}, elapsed={}s, tokens={}, errors={}",
        get("round_number"),
        get("elapsed_secs"),
        get("total_tokens"),
        get("llm_consecutive_errors")
    )
}

impl Event for PolicyExecEvent {
    fn kind(&self) -> EventTopic {
        EventTopic::PolicyExec
    }

    fn id(&self) -> &str {
        &self.event_id
    }

    fn order_key(&self) -> &str {
        &self.policy_name
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }
}
