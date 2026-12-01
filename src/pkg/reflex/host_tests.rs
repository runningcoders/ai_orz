use common::enums::EventTopic;

use super::ReflexHost;
use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::pkg::aop::Event;
use crate::pkg::reflex::SensorSignal;

#[test]
fn reflex_events_bind_to_distinct_topics() {
    let signal = SensorSignal::new("screen", "frame", serde_json::json!({"w": 1}));
    let input = ReflexInputEvent::new("agent-1", signal.clone());
    let output = ReflexOutputEvent::observed("agent-1", &signal);

    assert_eq!(input.kind(), EventTopic::AgentReflexInput);
    assert_eq!(output.kind(), EventTopic::AgentReflexOutput);
    assert_eq!(input.order_key(), "agent-1");
    assert_eq!(output.order_key(), "agent-1");
    // 输出只带摘要，不回传整帧 body
    assert!(output.payload.get("w").is_none());
}

#[tokio::test]
async fn host_start_stop_is_idempotent() {
    let host = ReflexHost::new();

    assert!(host.ensure_started("agent-1"));
    assert!(!host.ensure_started("agent-1"), "重复启动不得再开一个循环");

    assert!(host.stop("agent-1").await);
    assert!(!host.stop("agent-1").await, "重复停机是幂等 no-op");
}
