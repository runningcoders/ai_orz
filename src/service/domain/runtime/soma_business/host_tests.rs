use super::*;
use crate::models::agent::AgentPo;
use crate::models::message::{Message, MessagePo};
use crate::service::domain::runtime::soma::{RunEnd, SomaEvent, SomaRun};
use crate::service::domain::runtime::soma_business::signal::message_run_context;
use crate::service::domain::runtime::soma_business::test_support::test_ctx;
use common::enums::{AgentKind, MessageRole};

fn bare_agent() -> Agent {
    let mut po = AgentPo::new(
        "宿主测试 Agent".to_string(),
        vec!["worker".to_string()],
        String::new(),
        Vec::new(),
        String::new(),
        String::new(),
        "admin".to_string(),
    );
    po.id = "agent-host".to_string();
    po.kind = AgentKind::Local;
    Agent::from_po(po)
}

fn fake_message(id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        content: "hi".to_string(),
        from_role: MessageRole::User,
        from_id: "u1".to_string(),
        to_id: "agent-host".to_string(),
        to_role: MessageRole::Agent,
        ..Default::default()
    })
}

#[test]
fn fingerprint_changes_with_agent_config() {
    let mut agent = bare_agent();
    let base = fingerprint_of(&agent);
    assert_eq!(base, fingerprint_of(&agent));
    agent.po.updated_at += 1;
    assert_ne!(base, fingerprint_of(&agent));
}

#[tokio::test]
async fn completion_observer_sends_report_to_trigger_waiter() {
    let waiters: Waiters = Arc::new(Mutex::new(HashMap::new()));
    let observer = RunCompletionObserver {
        waiters: waiters.clone(),
    };
    let message = fake_message("m-wait");
    let ctx = message_run_context(&test_ctx().await, &message);
    let run = SomaRun::new("agent-host", "awaken", ctx);
    let (tx, rx) = oneshot::channel();
    waiters.lock().unwrap().insert("m-wait".to_string(), tx);

    observer.observe(&SomaEvent::RunFinished {
        lane: Lane::Think,
        run: &run,
        end: RunEnd::Failed,
        error: Some("思考失败: boom"),
    });

    let report = rx.await.expect("应收到运行报告");
    assert_eq!(report.run_id, run.run_id);
    assert_eq!(report.end, RunEnd::Failed);
    assert_eq!(report.error.as_deref(), Some("思考失败: boom"));
    assert!(waiters.lock().unwrap().is_empty());

    // 已取走的等待者不会收到第二个事件
    observer.observe(&SomaEvent::RunFinished {
        lane: Lane::Think,
        run: &run,
        end: RunEnd::Completed,
        error: None,
    });
    assert!(waiters.lock().unwrap().is_empty());
}
