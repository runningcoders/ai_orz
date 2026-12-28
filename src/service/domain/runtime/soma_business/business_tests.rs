use super::*;
use crate::models::message::{Message, MessagePo};
use crate::pkg::RequestContext;
use crate::pkg::storage::test_support::init_for_test;
use crate::service::domain::runtime::soma::{
    Delivery, Destination, Lane, RouteDecision, Router, Sensor, SignalSink, SomaRun, SomaSignal,
    SubmitOutcome,
};
use async_trait::async_trait;
use common::enums::{CallerType, MessageRole};
use common::error::Result;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn message(id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        from_id: "user-1".to_string(),
        to_id: "agent-1".to_string(),
        content: format!("content-{id}"),
        ..Default::default()
    })
}

#[test]
fn signal_declares_destination_delivery_and_correlation() {
    let msg = OrganismSignal::message(message("m1"));
    assert_eq!(msg.destination(), Destination::Auto);
    assert_eq!(msg.delivery(), Delivery::Latest);
    assert_eq!(msg.correlation(), None);

    let frame = OrganismSignal::reflex_frame(Vec::new());
    assert_eq!(frame.destination(), Destination::Auto);
    assert_eq!(frame.delivery(), Delivery::Latest);
    assert_eq!(frame.correlation(), None);

    let call = OrganismSignal::tool_call("c1", "search", serde_json::json!({"q": "x"}));
    assert_eq!(call.destination(), Destination::Tool);
    assert_eq!(call.delivery(), Delivery::Lossless);
    assert_eq!(call.correlation(), Some("c1"));

    let result = OrganismSignal::tool_result("c1", "ok", false);
    assert_eq!(result.destination(), Destination::Reply);
    assert_eq!(result.delivery(), Delivery::Lossless);
    assert_eq!(result.correlation(), Some("c1"));

    // 工具失败回执：仅 ToolCall 参与合成，回执为同关联的错误结果
    let failed = call.tool_failure("执行超时").expect("应合成失败回执");
    assert_eq!(failed.destination(), Destination::Reply);
    assert_eq!(failed.delivery(), Delivery::Lossless);
    assert_eq!(failed.correlation(), Some("c1"));
    assert!(matches!(
        failed,
        OrganismSignal::ToolResult { content, is_error: true, .. } if content == "Error: 执行超时"
    ));
    assert!(msg.tool_failure("x").is_none());
}

#[tokio::test]
async fn message_signal_binds_message_context_to_run() {
    let base = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let msg = Message::from_po(MessagePo {
        id: "m-ctx".to_string(),
        from_id: "user-9".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        project_id: Some("proj-1".to_string()),
        task_id: Some("task-1".to_string()),
        organization_id: Some("org-1".to_string()),
        root_user_id: "user-9".to_string(),
        ..Default::default()
    });
    let ctx = OrganismSignal::message(msg).run_context(&base);
    assert_eq!(ctx.agent_id().map(String::as_str), Some("agent-1"));
    assert_eq!(ctx.trigger_message_id().map(String::as_str), Some("m-ctx"));
    assert_eq!(ctx.project_id().map(String::as_str), Some("proj-1"));
    assert_eq!(ctx.task_id().map(String::as_str), Some("task-1"));
    assert_eq!(ctx.organization_id().map(String::as_str), Some("org-1"));
    assert_eq!(ctx.user_id().map(String::as_str), Some("user-9"));
    assert_eq!(ctx.caller_type(), CallerType::User);

    // 非消息信号沿用基准上下文
    let tool = OrganismSignal::tool_call("c1", "search", serde_json::json!({}));
    assert_eq!(tool.run_context(&base).user_id(), base.user_id());

    // 常驻基准上下文的上一轮运行字段不得泄漏到下一轮
    let stale = base
        .to_builder()
        .user_id("stale-user")
        .organization_id("stale-org")
        .project_id("stale-proj")
        .task_id("stale-task")
        .agent_id("stale-agent")
        .trigger_message_id("stale-msg")
        .build();
    let next = Message::from_po(MessagePo {
        id: "m-next".to_string(),
        from_id: "agent-2".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::Agent,
        ..Default::default()
    });
    let next_ctx = OrganismSignal::message(next).run_context(&stale);
    assert_eq!(next_ctx.user_id(), None);
    assert_eq!(next_ctx.organization_id(), None);
    assert_eq!(next_ctx.project_id(), None);
    assert_eq!(next_ctx.task_id(), None);
    assert_eq!(next_ctx.agent_id().map(String::as_str), Some("agent-1"));
    assert_eq!(
        next_ctx.trigger_message_id().map(String::as_str),
        Some("m-next")
    );

    // 显式携带上下文的消息信号原样采用（消费层补齐后的组织 / 归属用户 / 模型信息）
    let explicit = base
        .to_builder()
        .user_id("resolved-user")
        .organization_id("org-resolved")
        .trigger_message_id("m-explicit")
        .build();
    let passed =
        OrganismSignal::message_with_context(message("m-explicit"), explicit).run_context(&base);
    assert_eq!(passed.user_id().map(String::as_str), Some("resolved-user"));
    assert_eq!(
        passed.organization_id().map(String::as_str),
        Some("org-resolved")
    );
    assert_eq!(
        passed.trigger_message_id().map(String::as_str),
        Some("m-explicit")
    );
}

#[tokio::test]
async fn router_sends_message_to_think_and_frames_to_reflex() {
    let router = OrganismRouter;
    let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let ctx_run = SomaRun::new("agent-1", "awaken", ctx);
    assert_eq!(
        router.route(&ctx_run, &OrganismSignal::message(message("m1"))),
        RouteDecision::Dispatch(Lane::Think)
    );
    assert_eq!(
        router.route(&ctx_run, &OrganismSignal::reflex_frame(Vec::new())),
        RouteDecision::Dispatch(Lane::Reflex)
    );
    // 机制直投信号误入路由时忽略，不误唤醒通路
    assert_eq!(
        router.route(
            &ctx_run,
            &OrganismSignal::tool_call("c1", "search", serde_json::json!({}))
        ),
        RouteDecision::Ignore
    );
}

struct OncePuller;

#[async_trait]
impl MessagePuller for OncePuller {
    async fn pull(&self, _run: &SomaRun) -> Result<Vec<Message>> {
        Ok(vec![message("m-pull")])
    }
}

async fn wait_until(mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if cond() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("等待条件超时");
}

#[tokio::test]
async fn message_sensor_forwards_pushed_and_pulled_messages() {
    init_for_test().await;
    let run = SomaRun::new("agent-1", "awaken", RequestContext::new_system());
    let (sensor, ingress) = MessageSensor::with_capacity(4);
    let sensor = sensor.with_puller(Arc::new(OncePuller), Duration::from_millis(10));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = SignalSink::new({
        let seen = seen.clone();
        move |signal: OrganismSignal| {
            if let OrganismSignal::Message { message, .. } = signal {
                seen.lock().unwrap().push(message.id().to_string());
            }
            SubmitOutcome::Woken(Lane::Think)
        }
    });
    let handle = tokio::spawn(async move { sensor.run(&run, sink).await });

    ingress.ingest(message("m-push")).await.expect("推送成功");
    wait_until(|| {
        let seen = seen.lock().unwrap();
        seen.iter().any(|id| id == "m-push") && seen.iter().any(|id| id == "m-pull")
    })
    .await;
    handle.abort();
    let _ = handle.await;
}

#[tokio::test]
async fn message_ingress_reports_full_and_closed() {
    let (sensor, ingress) = MessageSensor::with_capacity(1);
    ingress
        .try_ingest(message("m1"))
        .expect("容量 1 首条应入队");
    assert!(ingress.try_ingest(message("m2")).is_err(), "满时应返回错误");
    drop(sensor);
    assert!(
        ingress.try_ingest(message("m3")).is_err(),
        "传感器关闭后应返回错误"
    );
}
