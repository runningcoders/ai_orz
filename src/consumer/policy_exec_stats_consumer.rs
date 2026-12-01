//! 策略执行统计 consumer（AOP sync）
//!
//! 订阅 `policy.exec`，转成 `PolicyDecisionEvent` 写入 DuckDB 的
//! `policy_decision_events` 表。表与注册都已在 `pkg::stats::policy_decision`
//! 就绪，本 consumer 只做「事件 → 统计事件」的投影。
//!
//! 字段全部来自事件：`source` / `rule_set_version` / `reads_json` 由发布方
//! 从 `dyn Policy` 统一取（规则集适配层提供真实值，其他策略默认 unknown/0/[]），
//! 不用静态 `collect_reads` 冒充本帧留痕。`timestamp` 取事件产生时刻。
//! 打点失败只忽略，不改变事件消费结果（统计不阻塞业务）。

use async_trait::async_trait;

use crate::models::events::PolicyExecEvent;
use crate::pkg::RequestContext;
use crate::pkg::aop::{ConsumeMode, Consumer, Subscription};
use crate::pkg::stats::PolicyDecisionEvent;
use common::enums::EventTopic;
use common::error::Result;

pub struct PolicyExecStatsConsumer;

impl PolicyExecStatsConsumer {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PolicyExecStatsConsumer {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Consumer for PolicyExecStatsConsumer {
    fn name(&self) -> &str {
        "policy_exec_stats"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![Subscription::new(EventTopic::PolicyExec)]
    }

    fn consume_mode(&self) -> ConsumeMode {
        ConsumeMode::Sync
    }

    async fn on_event(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        let event: PolicyExecEvent = serde_json::from_value(event).map_err(|e| {
            common::error::Error::internal(format!("failed to deserialize PolicyExecEvent: {e}"))
        })?;

        let stats_event = PolicyDecisionEvent {
            timestamp: event.created_at,
            policy_name: event.policy_name,
            rule_set_version: event.rule_set_version,
            action_id: event.hit.then_some(event.result),
            hit: if event.hit { "true" } else { "false" }.to_string(),
            source: event.source,
            summary: event.summary,
            reads_json: event.reads_json,
            feedback: "pending".to_string(),
            domain: Some("runtime".to_string()),
            decision_count: 1,
        };
        let _ = crate::pkg::stats::record_event!(ctx, stats_event);

        Ok(())
    }
}
