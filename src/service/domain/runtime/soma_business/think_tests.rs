use super::*;
use crate::models::cortex_types::{ReasoningItem, ToolCallRequest};
use crate::service::domain::runtime::soma::{
    Effector, Lane, Soma, SomaSystem, SubmitOutcome, ToolPort,
};
use crate::service::domain::runtime::soma_business::OrganismRouter;
use crate::service::domain::runtime::soma_business::test_support::*;
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;

async fn start_system(
    brain: Arc<dyn ThinkBrain>,
    tool_port: Option<Arc<dyn ToolPort<OrganismSignal>>>,
    effector: Arc<dyn Effector<OrganismAction>>,
) -> SomaSystem<OrganismSignal, OrganismAction> {
    let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(
            Lane::Think,
            Arc::new(ThinkProcessor::new(
                Arc::new(TestContext::new()),
                brain,
                Default::default(),
            )),
        )
        .effector(effector);
    if let Some(port) = tool_port {
        builder = builder.tool(port);
    }
    let soma = Arc::new(builder.build().expect("soma 应构建成功"));
    SomaSystem::start("agent-1", "awaken", test_ctx().await, soma).expect("实例应启动成功")
}

fn has_reply(actions: &Arc<Mutex<Vec<OrganismAction>>>) -> bool {
    summarize(actions)
        .iter()
        .any(|action| matches!(action, RecordedAction::Reply { .. }))
}

#[tokio::test]
async fn final_round_streams_deltas_and_replies_to_trigger_message() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("hello".into())]));
    let requests = brain.requests();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    assert_eq!(
        summarize(&actions),
        vec![
            RecordedAction::Delta {
                content: "do".into(),
                reasoning: "think".into(),
            },
            RecordedAction::Delta {
                content: "ne".into(),
                reasoning: String::new(),
            },
            RecordedAction::Round {
                round: 0,
                reasoning: "think".into(),
                content: "hello".into(),
            },
            RecordedAction::Reply {
                to: "m1".into(),
                content: "hello".into(),
            },
        ]
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].messages.len(), 2);
        assert_eq!(requests[0].tools.len(), 1);
    }
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

#[tokio::test]
async fn tool_calls_are_dispatched_and_results_fed_back_into_next_round() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({"q": "x"}),
            }],
            Some("let me check".into()),
        ),
        Step::Final("done".into()),
    ]));
    let requests = brain.requests();
    let (tool, calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, Some(Arc::new(tool)), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[("c1".to_string(), "echo".to_string())]
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let second = &requests[1].messages;
        assert_eq!(second.len(), 4);
        assert!(
            matches!(second.last(), Some(ChatMessage::Tool { tool_call_id, content }) if tool_call_id == "c1" && content == "echo:echo")
        );
        assert!(matches!(
            &second[2],
            ChatMessage::Assistant { content: Some(c), tool_calls: Some(calls) }
                if c == "let me check" && calls.len() == 1 && calls[0].id == "c1"
        ));
    }
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m1".into(),
            content: "done".into(),
        }
    );
    sys.shutdown();
}

#[tokio::test]
async fn reasoning_items_are_echoed_to_next_round_and_summaries_projected() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCallWithReasoning(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            Some("checking".into()),
            vec![ReasoningItem {
                id: Some("rs_1".into()),
                summary: vec!["plan".into(), "step".into()],
                encrypted_content: None,
            }],
        ),
        Step::Final("done".into()),
    ]));
    let requests = brain.requests();
    let (tool, _calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, Some(Arc::new(tool)), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let second = &requests[1].messages;
        assert_eq!(second.len(), 5);
        assert!(matches!(
            &second[2],
            ChatMessage::Reasoning { item } if item.id.as_deref() == Some("rs_1")
        ));
        assert!(matches!(&second[3], ChatMessage::Assistant { .. }));
        assert!(matches!(
            &second[4],
            ChatMessage::Tool { tool_call_id, .. } if tool_call_id == "c1"
        ));
    }
    // 轮次投影优先使用模型返回的可读摘要（无摘要轮次回退流式推理增量）
    let rounds: Vec<_> = summarize(&actions)
        .into_iter()
        .filter(|action| matches!(action, RecordedAction::Round { .. }))
        .collect();
    assert_eq!(
        rounds,
        vec![
            RecordedAction::Round {
                round: 0,
                reasoning: "plan\nstep".into(),
                content: "checking".into(),
            },
            RecordedAction::Round {
                round: 1,
                reasoning: "think".into(),
                content: "done".into(),
            },
        ]
    );
    sys.shutdown();
}

struct GatedTool {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl ToolPort<OrganismSignal> for GatedTool {
    fn name(&self) -> &str {
        "gated-tool"
    }

    fn supports(&self, call: &OrganismSignal) -> bool {
        matches!(call, OrganismSignal::ToolCall { .. })
    }

    async fn execute(
        &self,
        _run: &SomaRun,
        call: OrganismSignal,
    ) -> Result<Option<OrganismSignal>> {
        let OrganismSignal::ToolCall { call_id, .. } = call else {
            return Ok(None);
        };
        self.entered.notify_one();
        self.release.notified().await;
        Ok(Some(OrganismSignal::tool_result(call_id, "ok", false)))
    }
}

#[tokio::test]
async fn message_arriving_while_waiting_tool_result_is_appended_and_becomes_reply_target() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final("answer".into()),
    ]));
    let requests = brain.requests();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let tool = Arc::new(GatedTool {
        entered: entered.clone(),
        release: release.clone(),
    });
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, Some(tool), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("工具未开始执行");
    // 思考期间又来一条消息：进活跃 Run 收件箱（不唤醒新 Run）
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m2"))),
        SubmitOutcome::Delivered(Lane::Think)
    );
    release.notify_one();
    wait_until(|| has_reply(&actions)).await;
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let second = &requests[1].messages;
        assert_eq!(second.len(), 5);
        // tool_calls 的 assistant 后必须紧跟对应 tool 结果，补充消息排在回执之后
        assert!(matches!(
            &second[2],
            ChatMessage::Assistant { tool_calls: Some(calls), .. } if calls.len() == 1
        ));
        assert!(matches!(
            &second[3],
            ChatMessage::Tool { tool_call_id, content } if tool_call_id == "c1" && content == "ok"
        ));
        assert!(matches!(
            &second[4],
            ChatMessage::User { content } if content == "more:content-m2"
        ));
    }
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m2".into(),
            content: "answer".into(),
        }
    );
    assert_eq!(sys.stats().woken, 1);
    sys.shutdown();
}

#[tokio::test]
async fn missing_tool_port_returns_error_result_and_allows_next_round() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final("recovered".into()),
    ]));
    let requests = brain.requests();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(matches!(
            requests[1].messages.last(),
            Some(ChatMessage::Tool { tool_call_id, content })
                if tool_call_id == "c1" && content.starts_with("Error: ")
        ));
    }
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m1".into(),
            content: "recovered".into(),
        }
    );
    sys.shutdown();
}

#[tokio::test]
async fn cancel_during_round_ends_run_as_cancelled_without_reply() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::WaitCancel]));
    let entered = brain.entered();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("未进入大脑调用");
    assert!(sys.cancel(Lane::Think));
    wait_until(|| !sys.is_active(Lane::Think) && sys.stats().runs_finished == 1).await;
    assert!(summarize(&actions).is_empty());
    sys.shutdown();
}

#[tokio::test]
async fn failed_brain_round_ends_without_reply() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Fail("boom".into())]));
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;
    assert!(summarize(&actions).is_empty());
    sys.shutdown();
}

#[tokio::test]
async fn empty_final_still_emits_reply_action_for_settlement() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final(String::new())]));
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    let replies: Vec<_> = summarize(&actions)
        .into_iter()
        .filter(|action| matches!(action, RecordedAction::Reply { .. }))
        .collect();
    assert_eq!(
        replies,
        vec![RecordedAction::Reply {
            to: "m1".into(),
            content: String::new(),
        }]
    );
    sys.shutdown();
}

#[tokio::test]
async fn strips_further_rounds_after_max_rounds_limit() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final("never".into()),
    ]));
    let requests = brain.requests();
    let (tool, _calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(1);
    let soma = Arc::new(
        Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(OrganismRouter))
            .processor(Lane::Think, Arc::new(processor))
            .tool(Arc::new(tool))
            .effector(Arc::new(effector))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys =
        SomaSystem::start("agent-1", "awaken", test_ctx().await, soma).expect("实例应启动成功");

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(
        !summarize(&actions)
            .iter()
            .any(|action| matches!(action, RecordedAction::Reply { .. })),
        "达到轮次上限后不应再产出答复"
    );
    sys.shutdown();
}
