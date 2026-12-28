use super::*;
use crate::pkg::RequestContext;
use crate::pkg::aop::{ConsumeMode, Consumer, Subscription};
use crate::service::domain::runtime::soma_business::test_support::test_ctx;
use async_trait::async_trait;
use common::enums::EventTopic;
use common::error::Result;
use std::sync::{Arc, Mutex, OnceLock};

static CAPTURED: OnceLock<Arc<Mutex<Vec<serde_json::Value>>>> = OnceLock::new();

struct ThinkOutputCapture;

#[async_trait]
impl Consumer for ThinkOutputCapture {
    fn name(&self) -> &str {
        "soma_think_output_capture_test"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![Subscription::new(EventTopic::AgentThinkOutput)]
    }

    fn consume_mode(&self) -> ConsumeMode {
        ConsumeMode::Sync
    }

    async fn on_event(&self, _ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        if event.get("agent_id").and_then(|v| v.as_str()) == Some("agent-projection") {
            CAPTURED
                .get()
                .expect("捕获容器已初始化")
                .lock()
                .unwrap()
                .push(event);
        }
        Ok(())
    }
}

#[tokio::test]
async fn think_round_publishes_round_level_output_event() {
    let captured = CAPTURED.get_or_init(|| Arc::new(Mutex::new(Vec::new())));
    captured.lock().unwrap().clear();
    let _ = crate::pkg::aop::registry().register_consumer(Arc::new(ThinkOutputCapture));

    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-projection", "awaken", ctx);
    let effector = ThinkOutputEffector::new();
    effector
        .execute(
            &run,
            OrganismAction::ThinkRound {
                round: 2,
                reasoning: "r".to_string(),
                content: "c".to_string(),
                thinking_intensity: Some(60),
                tool_call_count: 0,
                usage: crate::models::cortex_types::TokenUsage {
                    input_tokens: 120,
                    output_tokens: 30,
                    ..Default::default()
                },
                duration_ms: 45,
            },
        )
        .await
        .expect("投影不应失败");
    // 流式增量当前没有对应 AOP 协议：吸收但不发布，也不报错
    effector
        .execute(
            &run,
            OrganismAction::ThinkDelta {
                content: "x".to_string(),
                reasoning: String::new(),
            },
        )
        .await
        .expect("增量吸收不应失败");

    let events = captured.lock().unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["agent_id"], "agent-projection");
    assert_eq!(event["scene"], "awaken");
    assert_eq!(event["graph_id"], "soma");
    assert_eq!(event["run_id"], run.run_id.as_str());
    assert_eq!(event["round"], 2);
    assert_eq!(event["reasoning"], "r");
    assert_eq!(event["content"], "c");
    assert_eq!(event["thinking_intensity"], 60);
}

struct ThinkRoundStatsCapture;

#[async_trait]
impl Consumer for ThinkRoundStatsCapture {
    fn name(&self) -> &str {
        "soma_think_round_stats_capture_test"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![Subscription::new(EventTopic::AgentThinkRound)]
    }

    fn consume_mode(&self) -> ConsumeMode {
        ConsumeMode::Sync
    }

    async fn on_event(&self, _ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        if event.get("agent_id").and_then(|v| v.as_str()) == Some("agent-round-stats") {
            ROUND_STATS
                .get_or_init(|| Arc::new(Mutex::new(Vec::new())))
                .lock()
                .unwrap()
                .push(event);
        }
        Ok(())
    }
}

static ROUND_STATS: OnceLock<Arc<Mutex<Vec<serde_json::Value>>>> = OnceLock::new();

#[tokio::test]
async fn think_round_publishes_stats_event_with_usage_and_context() {
    let captured = ROUND_STATS.get_or_init(|| Arc::new(Mutex::new(Vec::new())));
    captured.lock().unwrap().clear();
    let _ = crate::pkg::aop::registry().register_consumer(Arc::new(ThinkRoundStatsCapture));

    let mut ctx = test_ctx().await;
    ctx = ctx.to_builder().project_id("project-1").build();
    let run = SomaRun::new("agent-round-stats", "awaken", ctx);
    let effector = ThinkOutputEffector::new();
    effector
        .execute(
            &run,
            OrganismAction::ThinkRound {
                round: 0,
                reasoning: String::new(),
                content: "tool round".to_string(),
                thinking_intensity: Some(50),
                tool_call_count: 2,
                usage: crate::models::cortex_types::TokenUsage {
                    input_tokens: 200,
                    output_tokens: 40,
                    ..Default::default()
                },
                duration_ms: 33,
            },
        )
        .await
        .expect("轮次统计投影不应失败");

    let events = captured.lock().unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["trace_id"], run.run_id.as_str());
    assert_eq!(event["scene"], "awaken");
    assert_eq!(event["round_number"], 0);
    assert_eq!(event["duration_ms"], 33);
    assert_eq!(event["has_tool_calls"], true);
    assert_eq!(event["tool_call_count"], 2);
    assert_eq!(event["tokens_input"], 200);
    assert_eq!(event["tokens_output"], 40);
    assert_eq!(event["project_id"], "project-1");
}
