use common::enums::EventTopic;

use super::ReflexHost;
use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::pkg::RequestContext;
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

#[test]
fn dropped_event_keeps_only_diagnostic_payload() {
    let signal = SensorSignal::new(
        "user",
        "message_guidance",
        serde_json::json!({
            "message_id": "msg-1",
            "content": "现在开始玩原神",
        }),
    );
    let event = ReflexOutputEvent::dropped("agent-1", &signal, "no_session");

    assert_eq!(event.output_kind, "signal_dropped");
    assert_eq!(event.kind(), EventTopic::AgentReflexOutput);
    assert_eq!(event.payload["reason"], "no_session");
    assert_eq!(event.payload["message_id"], "msg-1");
    assert!(
        event.payload.get("content").is_none(),
        "丢弃事件不得回传正文"
    );
}

#[tokio::test]
async fn route_input_without_session_is_a_no_error_drop() {
    // `RequestContext::new_system()` 内部取全局 Storage（AOP 测试同一约定）
    crate::pkg::storage::test_support::init_for_test().await;
    let host = ReflexHost::new();
    let signal = SensorSignal::new("game", "frame", serde_json::json!({"w": 1}));
    let event = serde_json::to_value(ReflexInputEvent::new("agent-1", signal)).unwrap();

    // 无会话时按快通道语义丢弃：不重建、不报错（output sink 未绑定，跳过事件上报）
    assert!(
        host.route_input(RequestContext::new_system(), event)
            .await
            .is_ok()
    );
    assert!(
        host.ensure_started("agent-1"),
        "丢弃事件不应顺手创建 session"
    );
    host.stop("agent-1").await;
}
