use super::*;
use crate::models::cortex_types::ToolCallRequest;
use crate::service::domain::runtime::soma::Lane;
use crate::service::domain::runtime::soma_business::test_support::*;
use serde_json::json;

#[tokio::test]
async fn assembled_organism_handles_message_tool_roundtrip_and_replies() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({"q": 1}),
            }],
            Some("checking".into()),
        ),
        Step::Final("final answer".into()),
    ]));
    let requests = brain.requests();
    let (tool, calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let organism = OrganismAssembler::new(Arc::new(TestContext::new()), brain)
        .tool_port(Arc::new(tool))
        .effector(Arc::new(effector))
        .message_capacity(8)
        .build()
        .expect("装配应成功");
    let sys = organism
        .start("agent-1", "awaken", test_ctx().await)
        .expect("实例应启动成功");
    let ingress = organism.ingress();

    ingress.ingest(message("m1")).await.expect("投递消息");

    wait_until(|| {
        summarize(&actions)
            .iter()
            .any(|action| matches!(action, RecordedAction::Reply { .. }))
    })
    .await;
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(requests.lock().unwrap().len(), 2);
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m1".into(),
            content: "final answer".into(),
        }
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    let stats = sys.stats();
    assert_eq!(stats.woken, 1);
    assert_eq!(stats.tools, 1);
    assert_eq!(stats.replies, 1);
    sys.shutdown();
}

#[tokio::test]
async fn organism_can_only_be_started_once() {
    let brain = Arc::new(ScriptBrain::new(Vec::new()));
    let organism = OrganismAssembler::new(Arc::new(TestContext::new()), brain)
        .build()
        .expect("装配应成功");
    let sys = organism
        .start("agent-1", "awaken", test_ctx().await)
        .expect("首次启动应成功");
    assert!(
        organism
            .start("agent-1", "awaken", test_ctx().await)
            .is_err()
    );
    sys.shutdown();
}
