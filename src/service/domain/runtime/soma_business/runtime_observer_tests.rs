use super::*;
use crate::models::cortex_types::TokenUsage;
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::ThinkStatus;
use crate::service::domain::runtime::soma::SomaRun;
use common::enums::ThinkingScene;
use serde_json::json;

fn usage(input: u64, output: u64) -> TokenUsage {
    TokenUsage {
        input_tokens: input,
        output_tokens: output,
        ..Default::default()
    }
}

#[test]
fn runtime_snapshot_tracks_rounds_and_in_flight_tools() {
    let agent_id = format!("agent-runtime-observer-{}", common::id::TimeId::generate());
    let observer = ThinkRuntimeObserver::new(10, 100_000);
    let run = SomaRun::new(agent_id.clone(), "awaken", RequestContext::new_system());

    observer.observe(&SomaEvent::RunStarted {
        lane: Lane::Think,
        run: &run,
    });
    let snap = AgentRuntimeStateManager::global()
        .get_think_runtime_snapshot(&agent_id)
        .expect("RunStarted 应登记思考运行态");
    assert_eq!(snap.round, 0);

    // 轮次动作：累计 token / 工具数并上报快照
    observer.observe(&SomaEvent::ActionEmitted {
        run: &run,
        action: &OrganismAction::ThinkRound {
            round: 0,
            reasoning: "r".to_string(),
            content: "c".to_string(),
            thinking_intensity: None,
            tool_call_count: 2,
            usage: usage(30, 5),
            duration_ms: 12,
        },
    });
    let snap = AgentRuntimeStateManager::global()
        .get_think_runtime_snapshot(&agent_id)
        .expect("运行态仍在");
    assert_eq!(snap.round, 1);
    assert_eq!(snap.max_rounds, 10);
    assert_eq!(snap.tokens_input, 30);
    assert_eq!(snap.tokens_output, 5);
    assert_eq!(snap.tool_call_count, 2);
    assert_eq!(snap.scene, ThinkingScene::Awaken);

    // 工具派发 / 回执：维护在飞行动槽
    let call = OrganismSignal::tool_call("call-1", "shell", json!({ "cmd": "ls" }));
    observer.observe(&SomaEvent::ToolDispatched {
        run: &run,
        call: &call,
        correlation: "call-1",
    });
    let runtime = AgentRuntimeStateManager::global()
        .get(&agent_id)
        .and_then(|info| info.think_runtime)
        .expect("运行态仍登记");
    let in_flight = runtime.in_flight().expect("派发后应有在飞行动");
    assert_eq!(in_flight.call_id, "call-1");
    assert_eq!(in_flight.tool_name, "shell");

    let reply = OrganismSignal::ToolResult {
        call_id: "call-1".to_string(),
        content: "ok".to_string(),
        is_error: false,
        produced: Vec::new(),
    };
    observer.observe(&SomaEvent::ToolReplied {
        run: &run,
        lane: Lane::Think,
        result: &reply,
        correlation: "call-1",
    });
    assert!(runtime.in_flight().is_none(), "回执后应清空在飞行动");

    // Run 完成：快照标记结束
    observer.observe(&SomaEvent::RunFinished {
        lane: Lane::Think,
        run: &run,
        end: RunEnd::Completed,
        error: None,
    });
    let snap = AgentRuntimeStateManager::global()
        .get_think_runtime_snapshot(&agent_id)
        .expect("运行态仍在");
    assert_eq!(snap.status, ThinkStatus::Finished);
    AgentRuntimeStateManager::global().remove(&agent_id);
}

#[test]
fn cancelled_run_marks_runtime_cancelled() {
    let agent_id = format!("agent-runtime-cancel-{}", common::id::TimeId::generate());
    let observer = ThinkRuntimeObserver::new(5, 0);
    let run = SomaRun::new(agent_id.clone(), "awaken", RequestContext::new_system());
    observer.observe(&SomaEvent::RunStarted {
        lane: Lane::Think,
        run: &run,
    });
    observer.observe(&SomaEvent::RunFinished {
        lane: Lane::Think,
        run: &run,
        end: RunEnd::Cancelled,
        error: None,
    });
    let snap = AgentRuntimeStateManager::global()
        .get_think_runtime_snapshot(&agent_id)
        .expect("运行态仍在");
    assert_eq!(snap.status, ThinkStatus::Cancelled);
    AgentRuntimeStateManager::global().remove(&agent_id);
}

#[test]
fn reflex_lane_events_do_not_register_think_runtime() {
    let agent_id = format!("agent-runtime-reflex-{}", common::id::TimeId::generate());
    let observer = ThinkRuntimeObserver::new(5, 0);
    let run = SomaRun::new(agent_id.clone(), "reflex", RequestContext::new_system());
    observer.observe(&SomaEvent::RunStarted {
        lane: Lane::Reflex,
        run: &run,
    });
    assert!(
        AgentRuntimeStateManager::global()
            .get_think_runtime_snapshot(&agent_id)
            .is_none(),
        "反射通路不登记慢思考运行态"
    );
}
