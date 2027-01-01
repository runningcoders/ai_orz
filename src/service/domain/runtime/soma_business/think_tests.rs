use super::*;
use crate::models::cortex_types::{
    ReasoningItem, ThinkResult, TokenUsage, ToolCallRequest, ToolDescriptor,
};
use crate::service::domain::runtime::compaction::TurnChainMetrics;
use crate::service::domain::runtime::soma::{
    Effector, Lane, Observer, RunEnd, RunInbox, Soma, SomaEvent, SomaSystem, SubmitOutcome,
    ToolPort,
};
use crate::service::domain::runtime::soma_business::OrganismRouter;
use crate::service::domain::runtime::soma_business::abort::AbortKind;
use crate::service::domain::runtime::soma_business::compaction::{
    FORCED_REPLY_FALLBACK, TurnMemory,
};
use crate::service::domain::runtime::soma_business::test_support::*;
use crate::service::domain::runtime::soma_business::{ThinkError, ThinkRequest, ThinkStreamEvent};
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

async fn start_with_processor(
    processor: ThinkProcessor,
    tool_port: Option<Arc<dyn ToolPort<OrganismSignal>>>,
    effector: Arc<dyn Effector<OrganismAction>>,
) -> SomaSystem<OrganismSignal, OrganismAction> {
    let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(Lane::Think, Arc::new(processor))
        .effector(effector);
    if let Some(port) = tool_port {
        builder = builder.tool(port);
    }
    let soma = Arc::new(builder.build().expect("soma 应构建成功"));
    SomaSystem::start("agent-1", "awaken", test_ctx().await, soma).expect("实例应启动成功")
}

async fn start_with_observer(
    processor: ThinkProcessor,
    tool_port: Option<Arc<dyn ToolPort<OrganismSignal>>>,
    effector: Arc<dyn Effector<OrganismAction>>,
    observer: Arc<dyn Observer<OrganismSignal, OrganismAction>>,
) -> SomaSystem<OrganismSignal, OrganismAction> {
    let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(Lane::Think, Arc::new(processor))
        .effector(effector)
        .observer(observer);
    if let Some(port) = tool_port {
        builder = builder.tool(port);
    }
    let soma = Arc::new(builder.build().expect("soma 应构建成功"));
    SomaSystem::start("agent-1", "awaken", test_ctx().await, soma).expect("实例应启动成功")
}

/// 只记录 Run 终态的观察者替身（验「终止 ≠ Err」：终态应为 Completed）
struct EndObserver {
    ends: Arc<Mutex<Vec<RunEnd>>>,
}

impl Observer<OrganismSignal, OrganismAction> for EndObserver {
    fn name(&self) -> &str {
        "end-observer"
    }

    fn observe(&self, event: &SomaEvent<'_, OrganismSignal, OrganismAction>) {
        if let SomaEvent::RunFinished { end, .. } = event {
            self.ends.lock().unwrap().push(*end);
        }
    }
}

fn has_reply(actions: &Arc<Mutex<Vec<OrganismAction>>>) -> bool {
    summarize(actions)
        .iter()
        .any(|action| matches!(action, RecordedAction::Reply { .. }))
}

/// 记录压缩上下文注入次数的思考上下文替身
struct RecordingContext {
    opens: Arc<Mutex<Vec<Option<CompactedTurn>>>>,
}

#[async_trait]
impl ThinkContext for RecordingContext {
    fn tools(&self) -> Vec<ToolDescriptor> {
        TestContext::new().tools()
    }

    async fn open(
        &self,
        _run: &SomaRun,
        message: &Message,
        compacted: Option<&CompactedTurn>,
    ) -> Result<Vec<ChatMessage>> {
        self.opens.lock().unwrap().push(compacted.cloned());
        let mut messages = vec![
            ChatMessage::system("sys"),
            ChatMessage::user(format!("open:{}", message.content())),
        ];
        if let Some(compacted) = compacted {
            messages.insert(
                1,
                ChatMessage::system(format!(
                    "compacted:{}|past:{}",
                    compacted.summary,
                    compacted.past_memories.join(",")
                )),
            );
        }
        Ok(messages)
    }

    async fn render(&self, _run: &SomaRun, message: &Message) -> ChatMessage {
        ChatMessage::user(format!("more:{}", message.content()))
    }
}

/// 一次异常中断兜底存档的记录（kind 短标识, 原因, 用户原话, 轮次）
type AbortRecord = (&'static str, Option<String>, String, usize);

/// 收尾记忆端口替身：记录写入与查询，归档分流由 `archive` 开关决定
struct RecordingMemory {
    compacted: Mutex<Vec<String>>,
    quick: Mutex<Vec<(String, String)>>,
    past_queries: Mutex<Vec<Option<String>>>,
    aborts: Mutex<Vec<AbortRecord>>,
    archive: bool,
}

impl Default for RecordingMemory {
    fn default() -> Self {
        Self {
            compacted: Mutex::new(Vec::new()),
            quick: Mutex::new(Vec::new()),
            past_queries: Mutex::new(Vec::new()),
            aborts: Mutex::new(Vec::new()),
            archive: false,
        }
    }
}

#[async_trait]
impl TurnMemory for RecordingMemory {
    async fn save_compacted(
        &self,
        _run: &SomaRun,
        summary: &str,
        _trace_ids: &[String],
    ) -> Option<String> {
        self.compacted.lock().unwrap().push(summary.to_string());
        Some("mem-compact-1".to_string())
    }

    async fn save_quick_turn(
        &self,
        _run: &SomaRun,
        user_message: &str,
        reply: &str,
    ) -> Option<String> {
        self.quick
            .lock()
            .unwrap()
            .push((user_message.to_string(), reply.to_string()));
        Some("mem-quick-1".to_string())
    }

    async fn past_memories(&self, _run: &SomaRun, exclude_id: Option<&str>) -> Vec<String> {
        self.past_queries
            .lock()
            .unwrap()
            .push(exclude_id.map(str::to_string));
        vec!["更早记忆".to_string()]
    }

    async fn should_archive(&self, _run: &SomaRun, _chain: &TurnChainMetrics) -> bool {
        self.archive
    }

    async fn save_abort(
        &self,
        _run: &SomaRun,
        kind: AbortKind,
        reason: Option<&str>,
        user_message: &str,
        _messages: &[ChatMessage],
        rounds: usize,
    ) -> Option<String> {
        self.aborts.lock().unwrap().push((
            kind.as_str(),
            reason.map(str::to_string),
            user_message.to_string(),
            rounds,
        ));
        Some("mem-abort-1".to_string())
    }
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
async fn max_rounds_triggers_summary_forced_reply() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final(
            "<compacted_summary>阶段摘要</compacted_summary>\n\
             <user_reply>已完成一半，先停在这里</user_reply>"
                .into(),
        ),
    ]));
    let requests = brain.requests();
    let (tool, _calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(1);
    let sys = start_with_processor(processor, Some(Arc::new(tool)), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "轮次耗尽后应再跑一次总结压缩");
        assert!(matches!(
            requests[1].messages.last(),
            Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")
        ));
    }
    let replies: Vec<_> = summarize(&actions)
        .into_iter()
        .filter(|action| matches!(action, RecordedAction::Reply { .. }))
        .collect();
    assert_eq!(
        replies,
        vec![RecordedAction::Reply {
            to: "m1".into(),
            content: format!("{}{}", exhausted_final_notice(1), "已完成一半，先停在这里"),
        }]
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

#[tokio::test]
async fn forced_reply_falls_back_when_marker_missing() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final(
        "没有标记的总结正文".into(),
    )]));
    let (effector, actions) = RecordingEffector::new();
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(0);
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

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
            content: format!("{}{FORCED_REPLY_FALLBACK}", exhausted_final_notice(0)),
        }]
    );
    sys.shutdown();
}

#[tokio::test]
async fn compaction_blocks_tool_calls_without_side_effects() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "comp-call".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final(
            "<compacted_summary>摘要</compacted_summary>\n\
             <user_reply>收尾完成</user_reply>"
                .into(),
        ),
    ]));
    let requests = brain.requests();
    let (tool, calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(0)
        .with_summary_max_rounds(2);
    let sys = start_with_processor(processor, Some(Arc::new(tool)), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    assert!(
        calls.lock().unwrap().is_empty(),
        "压缩 / 总结循环中的工具调用不得产生副作用"
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].messages.iter().any(|m| matches!(
        m,
        ChatMessage::Tool { tool_call_id, content }
            if tool_call_id == "comp-call" && content.contains("不可执行")
    )));
    drop(requests);
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m1".into(),
            content: format!("{}{}", exhausted_final_notice(0), "收尾完成"),
        }
    );
    sys.shutdown();
}

#[tokio::test]
async fn context_overflow_compacts_and_rebuilds_conversation() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCallWithUsage(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
            TokenUsage {
                input_tokens: 100,
                ..Default::default()
            },
        ),
        Step::Final("<compacted_summary>已完成工具查询</compacted_summary>".into()),
        Step::Final("overflow recovered".into()),
    ]));
    let requests = brain.requests();
    let (tool, calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let opens = Arc::new(Mutex::new(Vec::new()));
    let context = Arc::new(RecordingContext {
        opens: opens.clone(),
    });
    let memory = Arc::new(RecordingMemory::default());
    let processor = ThinkProcessor::new(context, brain, Default::default())
        .with_context_threshold(100)
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, Some(Arc::new(tool)), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    assert_eq!(calls.lock().unwrap().len(), 1, "主循环工具只执行一次");
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "一轮工具 + 一次压缩 + 重建后的最终轮");
        assert!(matches!(
            requests[1].messages.last(),
            Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")
        ));
        assert!(requests[2].messages.iter().any(|m| matches!(
            m,
            ChatMessage::System { content }
                if content.contains("compacted:已完成工具查询|past:更早记忆")
        )));
    }
    assert_eq!(
        memory.compacted.lock().unwrap().as_slice(),
        &["已完成工具查询".to_string()]
    );
    assert_eq!(
        memory.past_queries.lock().unwrap().as_slice(),
        &[Some("mem-compact-1".to_string())]
    );
    {
        let opens = opens.lock().unwrap();
        assert_eq!(opens.len(), 2);
        assert!(opens[0].is_none());
        assert_eq!(
            opens[1].as_ref().map(|c| c.summary.as_str()),
            Some("已完成工具查询")
        );
    }
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m1".into(),
            content: "overflow recovered".into(),
        }
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

#[tokio::test]
async fn normal_final_writes_quick_turn_memory_when_policy_misses() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("done".into())]));
    let requests = brain.requests();
    let (effector, actions) = RecordingEffector::new();
    let memory = Arc::new(RecordingMemory::default());
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !memory.quick.lock().unwrap().is_empty()).await;
    assert_eq!(
        memory.quick.lock().unwrap().as_slice(),
        &[("content-m1".to_string(), "done".to_string())]
    );
    assert!(memory.compacted.lock().unwrap().is_empty());
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(has_reply(&actions));
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

#[tokio::test]
async fn complex_turn_archives_via_turn_archive_compaction() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::Final("done".into()),
        Step::Final("<compacted_summary>归档摘要</compacted_summary>".into()),
    ]));
    let requests = brain.requests();
    let (effector, actions) = RecordingEffector::new();
    let memory = Arc::new(RecordingMemory {
        archive: true,
        ..Default::default()
    });
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !memory.compacted.lock().unwrap().is_empty()).await;
    assert_eq!(
        memory.compacted.lock().unwrap().as_slice(),
        &["归档摘要".to_string()]
    );
    assert!(memory.quick.lock().unwrap().is_empty());
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "正常最终轮 + 后台归档总结");
        assert!(matches!(
            requests[1].messages.last(),
            Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")
        ));
    }
    assert_eq!(
        summarize(&actions).last().unwrap(),
        &RecordedAction::Reply {
            to: "m1".into(),
            content: "done".into(),
        }
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

#[tokio::test]
async fn failed_round_writes_abort_memory_with_reason_and_user_message() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Fail("boom".into())]));
    let (effector, actions) = RecordingEffector::new();
    let memory = Arc::new(RecordingMemory::default());
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;
    assert!(summarize(&actions).is_empty(), "失败出口不得产出 Reply");
    {
        let aborts = memory.aborts.lock().unwrap();
        assert_eq!(aborts.len(), 1, "失败出口必须写一条兜底存档");
        assert_eq!(aborts[0].0, "error");
        assert_eq!(aborts[0].1.as_deref(), Some("思考失败: boom"));
        assert_eq!(aborts[0].2, "content-m1");
        assert_eq!(aborts[0].3, 0, "首轮即失败：轮次数 0");
    }
    assert!(
        memory.quick.lock().unwrap().is_empty() && memory.compacted.lock().unwrap().is_empty(),
        "失败出口不得写正常收尾记忆"
    );
    sys.shutdown();
}

#[tokio::test]
async fn cancel_during_round_writes_abort_memory_as_cancelled() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::WaitCancel]));
    let entered = brain.entered();
    let (effector, actions) = RecordingEffector::new();
    let memory = Arc::new(RecordingMemory::default());
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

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
    {
        let aborts = memory.aborts.lock().unwrap();
        assert_eq!(aborts.len(), 1, "取消出口必须写一条兜底存档");
        assert_eq!(aborts[0].0, "cancelled");
        assert_eq!(aborts[0].1, None, "取消无错误原因");
        assert_eq!(aborts[0].2, "content-m1");
    }
    sys.shutdown();
}

#[tokio::test]
async fn normal_final_writes_no_abort_memory() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("done".into())]));
    let (effector, actions) = RecordingEffector::new();
    let memory = Arc::new(RecordingMemory::default());
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    assert!(
        memory.aborts.lock().unwrap().is_empty(),
        "正常收尾不得写兜底存档"
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// 回投「带 produced 的 ToolResult」的工具端口替身（模拟 create_* 工具）
struct ProducingToolPort {
    produced: Vec<crate::models::produced_resource::ProducedResource>,
}

#[async_trait]
impl ToolPort<OrganismSignal> for ProducingToolPort {
    fn name(&self) -> &str {
        "producing-tool-port"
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
        Ok(Some(OrganismSignal::tool_result_with_produced(
            call_id,
            "{\"id\":\"art_1\"}",
            false,
            self.produced.clone(),
        )))
    }
}

/// 本 Run 内工具产出的附件 / 产物沿 ToolResult → Reply 动作一路累积（回填原料不丢）
#[tokio::test]
async fn tool_produced_resources_are_carried_into_reply_action() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final("done".into()),
    ]));
    let tool = Arc::new(ProducingToolPort {
        produced: vec![crate::models::produced_resource::ProducedResource {
            scheme: "artifact",
            id: "art_1".into(),
            name: "报告".into(),
        }],
    });
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, Some(tool), Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    let produced: Vec<_> = actions
        .lock()
        .unwrap()
        .iter()
        .filter_map(|action| match action {
            OrganismAction::Reply { produced, .. } => Some(produced.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(produced.len(), 1);
    assert_eq!(produced[0].len(), 1, "Reply 应带上本轮工具产出");
    assert_eq!(produced[0][0].scheme, "artifact");
    assert_eq!(produced[0][0].id, "art_1");
    assert_eq!(produced[0][0].name, "报告");

    // 反例：无工具调用（或工具无产出）时 Reply.produced 为空
    let brain2 = Arc::new(ScriptBrain::new(vec![Step::Final("plain".into())]));
    let (effector2, actions2) = RecordingEffector::new();
    let sys2 = start_system(brain2, None, Arc::new(effector2)).await;
    assert_eq!(
        sys2.submit(OrganismSignal::message(message("m2"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions2)).await;
    let produced2: Vec<_> = actions2
        .lock()
        .unwrap()
        .iter()
        .filter_map(|action| match action {
            OrganismAction::Reply { produced, .. } => Some(produced.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(produced2.len(), 1);
    assert!(produced2[0].is_empty(), "无产出时 Reply.produced 应为空");
    sys.shutdown();
    sys2.shutdown();
}

/// 轮次耗尽 → 总结产出带「已达最大轮次上限」标注的 final，Run 终态为 Completed（非 Err）
#[tokio::test]
async fn exhausted_run_completes_with_max_rounds_notice() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final(
            "<compacted_summary>阶段摘要</compacted_summary>\n\
             <user_reply>已完成一半，先停在这里</user_reply>"
                .into(),
        ),
    ]));
    let (tool, _calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let ends = Arc::new(Mutex::new(Vec::new()));
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(1);
    let sys = start_with_observer(
        processor,
        Some(Arc::new(tool)),
        Arc::new(effector),
        Arc::new(EndObserver { ends: ends.clone() }),
    )
    .await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;
    let replies: Vec<_> = summarize(&actions)
        .into_iter()
        .filter(|action| matches!(action, RecordedAction::Reply { .. }))
        .collect();
    assert_eq!(replies.len(), 1);
    let RecordedAction::Reply { to, content } = &replies[0] else {
        unreachable!();
    };
    assert_eq!(to, "m1");
    assert!(
        content.starts_with("已达最大思考轮次上限（1 轮），这是当前执行的阶段性总结。"),
        "轮次耗尽的 final 必须显式标注上限与阶段性总结，实际：{content}"
    );
    assert!(content.ends_with("已完成一半，先停在这里"));
    wait_until(|| !ends.lock().unwrap().is_empty()).await;
    assert_eq!(*ends.lock().unwrap(), vec![RunEnd::Completed]);
    sys.shutdown();
}

/// 总结循环失败（模型调用报错 → 空正文）→ 走 FORCED_REPLY_FALLBACK 且同样带标注并真的发出
#[tokio::test]
async fn exhausted_summary_failure_falls_back_with_notice() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Fail("summary boom".into())]));
    let (effector, actions) = RecordingEffector::new();
    let ends = Arc::new(Mutex::new(Vec::new()));
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(0);
    let sys = start_with_observer(
        processor,
        None,
        Arc::new(effector),
        Arc::new(EndObserver { ends: ends.clone() }),
    )
    .await;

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
            content: format!("{}{FORCED_REPLY_FALLBACK}", exhausted_final_notice(0)),
        }]
    );
    wait_until(|| !ends.lock().unwrap().is_empty()).await;
    assert_eq!(*ends.lock().unwrap(), vec![RunEnd::Completed]);
    sys.shutdown();
}

/// reply_target 为空（尚无任何消息进入会话）时不 panic、不发动作，仍 Ok
#[tokio::test]
async fn exhausted_without_reply_target_does_not_panic() {
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let inbox: RunInbox<OrganismSignal> = RunInbox::new(4, 4);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<
        crate::service::domain::runtime::soma::context::RunOutput<OrganismSignal, OrganismAction>,
    >();
    let cx = RunContext::new(
        run.clone(),
        inbox,
        CancelToken::new(),
        out_tx,
        Arc::new(|_| false),
    );
    let mut session = ThinkSession {
        context: Arc::new(TestContext::new()),
        brain: Arc::new(ScriptBrain::new(vec![Step::Final(
            "没标记的总结正文".into(),
        )])),
        options: Default::default(),
        max_rounds: 0,
        context_threshold: 0,
        context_char_threshold: 0,
        summary_max_rounds: 1,
        turn_memory: None,
        messages: Vec::new(),
        opened: false,
        reply_target: None,
        anchor: None,
        supplemental: Vec::new(),
        awaiting: HashSet::new(),
        pending: Vec::new(),
        rounds: 0,
        last_input_tokens: 0,
        overflow_compactions: 0,
        compacted: None,
        produced: Vec::new(),
        voice_turn: None,
        voice_pending: None,
    };
    let result = session.finish_exhausted(&cx, &run).await;
    assert!(result.is_ok(), "无 reply_target 也应 Ok，不 panic");
    assert!(
        out_rx.try_recv().is_err(),
        "reply_target 为空时不应发出任何动作"
    );
}

// ==================== T9：语音 turn（一次发言 = 一条消息） ====================

fn utterance_signal(
    ctx: &crate::pkg::RequestContext,
    voice_id: &str,
    seq: u64,
    text: &str,
) -> OrganismSignal {
    OrganismSignal::utterance(
        voice_id,
        seq,
        crate::service::domain::runtime::soma_business::signal::UtteranceContent::Text(
            text.to_string(),
        ),
        Some(Arc::new(ctx.clone())),
    )
}

fn voice_turns(actions: &Arc<Mutex<Vec<OrganismAction>>>) -> Vec<RecordedAction> {
    summarize(actions)
        .into_iter()
        .filter(|action| matches!(action, RecordedAction::VoiceTurn { .. }))
        .collect()
}

/// C3：一次发言 = 一条消息 —— Utterance → Final 产出 `VoiceTurn` 动作（不走 `Reply`）
#[tokio::test]
async fn voice_utterance_commits_single_voice_turn_without_reply() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("语音回复".into())]));
    let requests = brain.requests();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "你好")),
        SubmitOutcome::Woken(Lane::Think),
        "Utterance 唤醒 Think Run"
    );
    wait_until(|| !voice_turns(&actions).is_empty()).await;
    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "你好".into(),
            reply: "语音回复".into(),
        }],
        "语音 turn 提交 = 一条 VoiceTurn 动作（user 全文 + assistant）"
    );
    assert!(
        !has_reply(&actions),
        "语音 turn 不得走 Reply（那会落 Pending 消息，违反 C3）"
    );
    assert_eq!(requests.lock().unwrap().len(), 1, "一次发言只跑一轮大脑");
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// C3：大脑回应前追加的段不新开 turn —— 替换 transcript 为全文，最终只提交一条
#[tokio::test]
async fn utterance_before_reply_replaces_transcript_and_keeps_single_turn() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final("语音回复".into()),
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

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "第一段")),
        SubmitOutcome::Woken(Lane::Think)
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("工具未开始执行");
    // 回应前追加：第二个 Utterance 带着耳侧拼好的全文进来
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 2, "第一段第二段")),
        SubmitOutcome::Delivered(Lane::Think)
    );
    release.notify_one();
    wait_until(|| !voice_turns(&actions).is_empty()).await;

    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "第一段第二段".into(),
            reply: "语音回复".into(),
        }],
        "追加段只替换 turn 全文，不新开 turn、不重复拼接"
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1].messages.iter().any(|m| matches!(
                m,
                ChatMessage::User { content } if content == "第一段第二段"
            )),
            "下一轮模型看到的 user 文本已是全文（替换而不是追加）"
        );
    }
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// C4：语音 barge-in 取消当前 Think Run —— 不写「异常中断」短期记忆；新 Run 看到全文
#[tokio::test]
async fn voice_barge_in_cancels_without_abort_memory_and_new_run_sees_full_transcript() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::WaitCancel,
        Step::Final("新回复".into()),
    ]));
    let entered = brain.entered();
    let requests = brain.requests();
    let (effector, actions) = RecordingEffector::new();
    let memory = Arc::new(RecordingMemory::default());
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "请帮我")),
        SubmitOutcome::Woken(Lane::Think)
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("未进入大脑调用");
    // 耳侧 barge-in：先跨 lane 取消当前 Think Run，再把「全文」重投为新 Utterance
    assert!(sys.cancel(Lane::Think), "取消当前 Think Run");
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 2, "请帮我查天气")),
        SubmitOutcome::Woken(Lane::Think),
        "已取消的槽位不再接收投递 ⇒ 唤醒新 Run"
    );
    wait_until(|| !voice_turns(&actions).is_empty()).await;

    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "请帮我查天气".into(),
            reply: "新回复".into(),
        }],
        "只有新 Run 提交，被取消的旧 Run 不产出 VoiceTurn"
    );
    assert!(
        memory.aborts.lock().unwrap().is_empty(),
        "语音 barge-in 是正常会话语义：不得写「异常中断」短期记忆"
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            matches!(
                requests[1].messages.last(),
                Some(ChatMessage::User { content }) if content == "open:请帮我查天气"
            ),
            "新 Run 看到的 user 文本是全文（耳侧拼接后重投）"
        );
    }
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// C10：本 Run 已有非语音对话时到达的语音段 ⇒ hold pending 槽，Run 结束时重投唤醒新 Run
#[tokio::test]
async fn utterance_during_non_voice_run_is_held_then_replayed_after_run() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
        ),
        Step::Final("文字回复".into()),
        Step::Final("语音回复".into()),
    ]));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let tool = Arc::new(GatedTool {
        entered: entered.clone(),
        release: release.clone(),
    });
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, Some(tool), Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("工具未开始执行");
    // 文字对话在跑时来了一条语音段：不并入消息 turn、也不丢 —— 进 pending 槽
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "语音段")),
        SubmitOutcome::Delivered(Lane::Think)
    );
    release.notify_one();
    wait_until(|| !voice_turns(&actions).is_empty()).await;

    let summary = summarize(&actions);
    assert_eq!(
        summary
            .iter()
            .filter(|action| matches!(action, RecordedAction::Reply { .. }))
            .count(),
        1,
        "非语音对话照常 Reply 收尾"
    );
    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "语音段".into(),
            reply: "语音回复".into(),
        }],
        "被 hold 的语音段在 Run 结束后重投 → 新 Run 提交 VoiceTurn（不丢段）"
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// 第一次调用等放行再 Final；之后直接 Final（验证「Final 后 inbox 残留 Utterance」被重投）
struct GatedFinalBrain {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    requests: Arc<Mutex<Vec<ThinkRequest>>>,
    calls: std::sync::atomic::AtomicUsize,
    replies: Mutex<Vec<String>>,
}

#[async_trait]
impl ThinkBrain for GatedFinalBrain {
    async fn stream(
        &self,
        _run: &SomaRun,
        request: ThinkRequest,
        _on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        _cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        self.requests.lock().unwrap().push(request);
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        let content = self
            .replies
            .lock()
            .unwrap()
            .get(call)
            .cloned()
            .unwrap_or_else(|| format!("reply{call}"));
        Ok(ThinkResult::Final {
            content,
            usage: TokenUsage::default(),
            reasoning_items: Vec::new(),
        })
    }
}

/// C4 竞态：语音 Final 后直接 `return Completed`（跳过轮后 try_recv）——
/// 残留在 inbox 里的新 Utterance 由 RunDriver 的 `inbox_after.drain()` 重投唤醒新 Run
#[tokio::test]
async fn utterance_left_in_inbox_after_voice_final_is_replayed_as_new_run() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let brain = Arc::new(GatedFinalBrain {
        entered: entered.clone(),
        release: release.clone(),
        requests: Arc::new(Mutex::new(Vec::new())),
        calls: std::sync::atomic::AtomicUsize::new(0),
        replies: Mutex::new(vec!["第一答".into(), "第二答".into()]),
    });
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "第一段")),
        SubmitOutcome::Woken(Lane::Think)
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("未进入大脑调用");
    // Final 还没发出之前新 Utterance 入箱：本 Run 不会再看 inbox（语音 Final 后直接收尾）
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 2, "第一段第二段")),
        SubmitOutcome::Delivered(Lane::Think)
    );
    release.notify_one();
    wait_until(|| voice_turns(&actions).len() == 2).await;

    assert_eq!(
        voice_turns(&actions),
        vec![
            RecordedAction::VoiceTurn {
                voice_id: "voice-1".into(),
                transcript: "第一段".into(),
                reply: "第一答".into(),
            },
            RecordedAction::VoiceTurn {
                voice_id: "voice-1".into(),
                transcript: "第一段第二段".into(),
                reply: "第二答".into(),
            },
        ],
        "inbox 残留的 Utterance 被 RunDriver 重投成新 Run，新 Run 看到全文"
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

// ==================== F3：终态正文兜底（只发终态、不发增量的通道） ====================

/// F3 / B4：大脑只回终态、一条增量都不推 → 语音 Run 仍把终态正文补成 `ThinkDelta`
/// （且补在 `VoiceSpeechEnd` 之前，口器官才收得到）
#[tokio::test]
async fn silent_channel_voice_run_emits_delta_before_speech_end() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::FinalSilent(
        "终态正文直接念。".into(),
    )]));
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, None, Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "你好")),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !voice_turns(&actions).is_empty()).await;

    let recorded = summarize(&actions);
    let delta_at = recorded
        .iter()
        .position(|action| {
            matches!(
                action,
                RecordedAction::Delta { content, reasoning }
                    if content == "终态正文直接念。" && reasoning.is_empty()
            )
        })
        .expect("终态正文必须补成一条 ThinkDelta");
    let end_at = recorded
        .iter()
        .position(|action| matches!(action, RecordedAction::VoiceSpeechEnd { .. }))
        .expect("语音 Run 必须发 VoiceSpeechEnd");
    assert!(
        delta_at < end_at,
        "兜底 ThinkDelta 必须在 VoiceSpeechEnd 之前（口器官靠它建 turn）：{recorded:?}"
    );
    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "你好".into(),
            reply: "终态正文直接念。".into(),
        }]
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// F3：轮次耗尽的总结走 `run_compact_loop`（空回调、从不产增量）→ 语音 Run 的
/// 总结正文仍要经 `ThinkDelta` 抵达口器官（否则最后一句只有文字、没有声音）
#[tokio::test]
async fn exhausted_voice_run_speaks_summary_through_delta() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final(
        "<compacted_summary>阶段摘要</compacted_summary>\n\
         <user_reply>先停在这里</user_reply>"
            .into(),
    )]));
    let (effector, actions) = RecordingEffector::new();
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_max_rounds(0);
    let sys = start_with_processor(processor, None, Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "你好")),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !voice_turns(&actions).is_empty()).await;

    let expected_reply = format!("{}先停在这里", exhausted_final_notice(0));
    let recorded = summarize(&actions);
    let delta_at = recorded
        .iter()
        .position(|action| {
            matches!(
                action,
                RecordedAction::Delta { content, .. } if content == &expected_reply
            )
        })
        .expect("轮次耗尽的总结正文必须补成一条 ThinkDelta");
    let end_at = recorded
        .iter()
        .position(|action| matches!(action, RecordedAction::VoiceSpeechEnd { .. }))
        .expect("语音 Run 必须发 VoiceSpeechEnd");
    assert!(
        delta_at < end_at,
        "总结兜底 ThinkDelta 必须在 VoiceSpeechEnd 之前：{recorded:?}"
    );
    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "你好".into(),
            reply: expected_reply,
        }]
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

/// F3：工具调用轮——前导正文（非空、且本轮没有任何增量）同样按兜底补一条
/// `ThinkDelta`，下一轮 Final 的终态正文也补（每轮独立判定 `saw_content_delta`）
#[tokio::test]
async fn silent_tool_call_round_content_emits_delta() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCall(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            Some("先查一下".into()),
        ),
        Step::FinalSilent("查好了。".into()),
    ]));
    let (tool, _calls) = EchoToolPort::new();
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, Some(Arc::new(tool)), Arc::new(effector)).await;

    let ctx = test_ctx().await;
    assert_eq!(
        sys.submit(utterance_signal(&ctx, "voice-1", 1, "帮我查")),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| !voice_turns(&actions).is_empty()).await;

    let deltas: Vec<String> = summarize(&actions)
        .into_iter()
        .filter_map(|action| match action {
            RecordedAction::Delta { content, .. } => Some(content),
            _ => None,
        })
        .collect();
    assert!(
        deltas.iter().any(|text| text == "先查一下"),
        "工具调用轮的前导正文也必须补成 ThinkDelta：{deltas:?}"
    );
    assert!(
        deltas.iter().any(|text| text == "查好了。"),
        "下一轮 Final 的终态正文同样要补：{deltas:?}"
    );
    assert_eq!(
        voice_turns(&actions),
        vec![RecordedAction::VoiceTurn {
            voice_id: "voice-1".into(),
            transcript: "帮我查".into(),
            reply: "查好了。".into(),
        }]
    );
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}
