use crate::pkg::RequestContext;
use crate::pkg::storage::test_support::init_for_test;
use crate::service::domain::runtime::soma::*;
use async_trait::async_trait;
use common::error::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
enum TestSignal {
    Fast,
    Slow,
    Ignore,
    Escalate,
    Open,
    Await,
    UseTool,
    StartTwoTools,
    SameCorrelation,
    SelfFollowUp,
    OrderedActions,
    HoldCancel,
    ToolCall(String),
    ToolResult(String),
    ContextBound,
}

impl SomaSignal for TestSignal {
    fn destination(&self) -> Destination {
        match self {
            TestSignal::ToolCall(_) => Destination::Tool,
            TestSignal::ToolResult(_) => Destination::Reply,
            _ => Destination::Auto,
        }
    }

    fn correlation(&self) -> Option<&str> {
        match self {
            TestSignal::ToolCall(id) | TestSignal::ToolResult(id) => Some(id.as_str()),
            _ => None,
        }
    }

    fn tool_failure(&self, _reason: &str) -> Option<Self> {
        match self {
            TestSignal::ToolCall(id) => Some(TestSignal::ToolResult(id.clone())),
            _ => None,
        }
    }

    fn run_context(&self, base: &RequestContext) -> RequestContext {
        match self {
            TestSignal::ContextBound => base.to_builder().trigger_message_id("sig-ctx").build(),
            _ => base.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
enum TestAction {
    Reply(String),
}

#[derive(Default)]
struct Recorder {
    calls: Vec<(Lane, TestSignal)>,
    actions: Vec<TestAction>,
    runs: Vec<(String, String, String)>,
    cancelled: u32,
    /// 副作用与收尾的先后观测序列（验证动作冲刷先于 RunFinished）
    seq: Vec<&'static str>,
}

struct TestRouter;

impl Router<TestSignal> for TestRouter {
    fn route(&self, _run: &SomaRun, signal: &TestSignal) -> RouteDecision {
        match signal {
            TestSignal::Fast | TestSignal::Escalate | TestSignal::SelfFollowUp => {
                RouteDecision::Dispatch(Lane::Reflex)
            }
            TestSignal::Slow
            | TestSignal::Open
            | TestSignal::ContextBound
            | TestSignal::Await
            | TestSignal::UseTool
            | TestSignal::StartTwoTools
            | TestSignal::SameCorrelation
            | TestSignal::OrderedActions
            | TestSignal::HoldCancel
            | TestSignal::ToolCall(_)
            | TestSignal::ToolResult(_) => RouteDecision::Dispatch(Lane::Think),
            TestSignal::Ignore => RouteDecision::Ignore,
        }
    }
}

struct TestProcessor {
    lane: Lane,
    rec: Arc<Mutex<Recorder>>,
}

impl Processor<TestSignal, TestAction> for TestProcessor {
    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<TestSignal, TestAction>>> {
        Ok(Box::new(TestSession {
            lane: self.lane,
            rec: self.rec.clone(),
        }))
    }
}

struct TestSession {
    lane: Lane,
    rec: Arc<Mutex<Recorder>>,
}

#[async_trait]
impl Session<TestSignal, TestAction> for TestSession {
    async fn run(&mut self, cx: RunContext<TestSignal, TestAction>) -> Result<()> {
        loop {
            let Some(signal) = cx.inbox().recv().await else {
                break;
            };
            self.rec
                .lock()
                .unwrap()
                .calls
                .push((self.lane, signal.clone()));
            match (self.lane, &signal) {
                (Lane::Reflex, TestSignal::Fast) => {
                    cx.emit_action(TestAction::Reply("fast".into()))?;
                    break;
                }
                (Lane::Reflex, TestSignal::Escalate) => {
                    cx.emit_signal(TestSignal::Slow)?;
                    break;
                }
                (Lane::Think, TestSignal::Slow) => {
                    cx.emit_action(TestAction::Reply("slow".into()))?;
                    break;
                }
                (Lane::Think, TestSignal::ContextBound) => {
                    cx.emit_action(TestAction::Reply("bound".into()))?;
                    break;
                }
                (Lane::Think, TestSignal::Open) => {
                    let a = cx.inbox().recv().await;
                    let b = cx.inbox().recv().await;
                    cx.emit_action(TestAction::Reply(format!("batch:{a:?}+{b:?}")))?;
                    break;
                }
                (Lane::Think, TestSignal::Await) => {
                    let cancel = cx.cancel_token();
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            self.rec.lock().unwrap().cancelled += 1;
                        }
                        _ = cx.inbox().recv() => {}
                    }
                    break;
                }
                (Lane::Think, TestSignal::UseTool) => {
                    cx.emit_signal(TestSignal::ToolCall("c1".into()))?;
                    match cx.inbox().recv().await {
                        Some(TestSignal::ToolResult(id)) => {
                            cx.emit_action(TestAction::Reply(format!("tool:{id}")))?;
                        }
                        other => {
                            cx.emit_action(TestAction::Reply(format!("unexpected:{other:?}")))?;
                        }
                    }
                    break;
                }
                (Lane::Think, TestSignal::StartTwoTools) => {
                    cx.emit_signal(TestSignal::ToolCall("c1".into()))?;
                    cx.emit_signal(TestSignal::ToolCall("c2".into()))?;
                    cx.cancel_token().cancelled().await;
                    break;
                }
                (Lane::Reflex, TestSignal::SelfFollowUp) => {
                    let seen = self
                        .rec
                        .lock()
                        .unwrap()
                        .calls
                        .iter()
                        .filter(|(_, s)| matches!(s, TestSignal::SelfFollowUp))
                        .count();
                    if seen == 1 {
                        cx.emit_signal(TestSignal::SelfFollowUp)?;
                    } else {
                        cx.emit_action(TestAction::Reply("followed".into()))?;
                    }
                    break;
                }
                (Lane::Think, TestSignal::OrderedActions) => {
                    cx.emit_action(TestAction::Reply("slow:1".into()))?;
                    cx.emit_action(TestAction::Reply("2".into()))?;
                    cx.emit_action(TestAction::Reply("3".into()))?;
                    break;
                }
                (Lane::Think, TestSignal::SameCorrelation) => {
                    cx.emit_signal(TestSignal::ToolCall("dup".into()))?;
                    cx.emit_signal(TestSignal::ToolCall("dup".into()))?;
                    cx.cancel_token().cancelled().await;
                    break;
                }
                (Lane::Think, TestSignal::HoldCancel) => {
                    cx.cancel_token().cancelled().await;
                    self.rec.lock().unwrap().cancelled += 1;
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    break;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

struct EchoTool;

#[async_trait]
impl ToolPort<TestSignal> for EchoTool {
    fn name(&self) -> &str {
        "echo-tool"
    }

    fn supports(&self, call: &TestSignal) -> bool {
        matches!(call, TestSignal::ToolCall(_))
    }

    async fn execute(&self, _run: &SomaRun, call: TestSignal) -> Result<Option<TestSignal>> {
        match call {
            TestSignal::ToolCall(id) => Ok(Some(TestSignal::ToolResult(id))),
            _ => Ok(None),
        }
    }
}

struct RecordingEffector {
    rec: Arc<Mutex<Recorder>>,
}

#[async_trait]
impl Effector<TestAction> for RecordingEffector {
    fn supports(&self, action: &TestAction) -> bool {
        matches!(action, TestAction::Reply(_))
    }

    async fn execute(&self, run: &SomaRun, action: TestAction) -> Result<()> {
        if let TestAction::Reply(text) = &action
            && text.starts_with("slow:")
        {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let mut rec = self.rec.lock().unwrap();
        rec.seq.push("action_done");
        rec.actions.push(action);
        rec.runs
            .push((run.run_id.clone(), run.agent_id.clone(), run.scene.clone()));
        Ok(())
    }
}

/// 把 RunFinished 记入共享观测序列的观察者
struct SeqObserver {
    rec: Arc<Mutex<Recorder>>,
}

impl Observer<TestSignal, TestAction> for SeqObserver {
    fn observe(&self, event: &SomaEvent<'_, TestSignal, TestAction>) {
        if matches!(event, SomaEvent::RunFinished { .. }) {
            self.rec.lock().unwrap().seq.push("run_finished");
        }
    }
}

struct HangingTool;

#[async_trait]
impl ToolPort<TestSignal> for HangingTool {
    fn name(&self) -> &str {
        "hanging-tool"
    }

    fn supports(&self, call: &TestSignal) -> bool {
        matches!(call, TestSignal::ToolCall(_))
    }

    async fn execute(&self, _run: &SomaRun, _call: TestSignal) -> Result<Option<TestSignal>> {
        std::future::pending::<()>().await;
        Ok(None)
    }
}

struct FailingTool;

#[async_trait]
impl ToolPort<TestSignal> for FailingTool {
    fn name(&self) -> &str {
        "failing-tool"
    }

    fn supports(&self, call: &TestSignal) -> bool {
        matches!(call, TestSignal::ToolCall(_))
    }

    async fn execute(&self, _run: &SomaRun, _call: TestSignal) -> Result<Option<TestSignal>> {
        Err(common::error::Error::tool_call_failed("boom"))
    }
}

struct RecordingObserver {
    events: Arc<Mutex<Vec<String>>>,
}

impl Observer<TestSignal, TestAction> for RecordingObserver {
    fn name(&self) -> &str {
        "recording-observer"
    }

    fn observe(&self, event: &SomaEvent<'_, TestSignal, TestAction>) {
        let label = match event {
            SomaEvent::RunStarted { .. } => "run_started".to_string(),
            SomaEvent::RunFinished { end, .. } => format!("run_finished:{}", end.as_str()),
            SomaEvent::SignalDelivered { .. } => "signal_delivered".to_string(),
            SomaEvent::SignalIgnored { .. } => "signal_ignored".to_string(),
            SomaEvent::SignalRejected { .. } => "signal_rejected".to_string(),
            SomaEvent::SignalDropped { .. } => "signal_dropped".to_string(),
            SomaEvent::ToolDispatched { .. } => "tool_dispatched".to_string(),
            SomaEvent::ToolReplied { .. } => "tool_replied".to_string(),
            SomaEvent::ActionEmitted { .. } => "action_emitted".to_string(),
        };
        self.events.lock().unwrap().push(label);
    }
}

struct PanicObserver;

impl Observer<TestSignal, TestAction> for PanicObserver {
    fn observe(&self, _event: &SomaEvent<'_, TestSignal, TestAction>) {
        panic!("observer boom");
    }
}

struct RejectGuard;

impl Guard<TestSignal> for RejectGuard {
    fn name(&self) -> &str {
        "reject-all"
    }

    fn gate(&self, _run: &SomaRun, _signal: &TestSignal) -> GateDecision {
        GateDecision::Reject("busy".into())
    }
}

struct OnceSensor {
    signal: TestSignal,
}

#[async_trait]
impl Sensor<TestSignal> for OnceSensor {
    fn name(&self) -> &str {
        "once-sensor"
    }

    async fn run(&self, _run: &SomaRun, sink: SignalSink<TestSignal>) -> Result<()> {
        let _ = sink.submit(self.signal.clone());
        Ok(())
    }
}

async fn test_ctx() -> RequestContext {
    init_for_test().await;
    RequestContext::new_system()
}

fn build_soma(rec: Arc<Mutex<Recorder>>) -> Arc<Soma<TestSignal, TestAction>> {
    Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .tool(Arc::new(EchoTool))
            .effector(Arc::new(RecordingEffector { rec }))
            .build()
            .expect("soma 应构建成功"),
    )
}

async fn start_system(
    soma: Arc<Soma<TestSignal, TestAction>>,
) -> SomaSystem<TestSignal, TestAction> {
    SomaSystem::start("agent-1", "awaken", test_ctx().await, soma).expect("soma 实例应启动成功")
}

async fn wait_until(mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if cond() {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("等待条件超时");
}

#[tokio::test]
async fn submit_routes_fast_and_effector_receives_action() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    let outcome = sys.submit(TestSignal::Fast);
    assert_eq!(outcome, SubmitOutcome::Woken(Lane::Reflex));

    wait_until(|| rec.lock().unwrap().actions.len() == 1).await;
    let rec = rec.lock().unwrap();
    assert_eq!(rec.actions, vec![TestAction::Reply("fast".into())]);
    assert_eq!(rec.calls, vec![(Lane::Reflex, TestSignal::Fast)]);
    assert_eq!(rec.runs.len(), 1);
    assert_eq!(rec.runs[0].1, "agent-1");
    assert_eq!(rec.runs[0].2, "awaken");
    assert!(!rec.runs[0].0.is_empty());
    drop(rec);
    assert_eq!(sys.stats().woken, 1);
    sys.shutdown();
}

#[tokio::test]
async fn follow_up_signal_reenters_router_to_think_lane() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    let outcome = sys.submit(TestSignal::Escalate);
    assert_eq!(outcome, SubmitOutcome::Woken(Lane::Reflex));

    wait_until(|| rec.lock().unwrap().actions == vec![TestAction::Reply("slow".into())]).await;
    let rec = rec.lock().unwrap();
    assert_eq!(
        rec.calls,
        vec![
            (Lane::Reflex, TestSignal::Escalate),
            (Lane::Think, TestSignal::Slow)
        ]
    );
    drop(rec);
    assert_eq!(sys.stats().woken, 2);
    sys.shutdown();
}

#[tokio::test]
async fn router_ignore_skips_processor_and_effector() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(sys.submit(TestSignal::Ignore), SubmitOutcome::Ignored);
    tokio::task::yield_now().await;
    let rec = rec.lock().unwrap();
    assert!(rec.calls.is_empty());
    assert!(rec.actions.is_empty());
    drop(rec);
    assert_eq!(sys.stats().ignored, 1);
    sys.shutdown();
}

#[tokio::test]
async fn guard_reject_blocks_before_route_and_processor() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .guard(Arc::new(RejectGuard))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Fast),
        SubmitOutcome::Rejected("busy".into())
    );
    tokio::task::yield_now().await;
    let rec = rec.lock().unwrap();
    assert!(rec.calls.is_empty());
    assert!(rec.actions.is_empty());
    drop(rec);
    assert_eq!(sys.stats().rejected, 1);
    sys.shutdown();
}

#[tokio::test]
async fn missing_processor_is_dropped() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Dropped("未注册处理器")
    );
    assert_eq!(sys.stats().dropped, 1);
    sys.shutdown();
}

#[tokio::test]
async fn action_without_effector_is_dropped_without_crash() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Fast),
        SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| sys.stats().actions_dropped == 1).await;
    assert!(rec.lock().unwrap().actions.is_empty());
    sys.shutdown();
}

#[tokio::test]
async fn active_run_receives_signals_through_inbox() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::Open),
        SubmitOutcome::Woken(Lane::Think)
    );
    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Delivered(Lane::Think)
    );
    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Delivered(Lane::Think)
    );

    wait_until(|| rec.lock().unwrap().actions.len() == 1).await;
    let rec = rec.lock().unwrap();
    assert!(matches!(
        &rec.actions[0],
        TestAction::Reply(text) if text == "batch:Some(Slow)+Some(Slow)"
    ));
    drop(rec);
    assert_eq!(sys.stats().delivered, 2);
    sys.shutdown();
}

#[tokio::test]
async fn tool_call_round_trips_through_tool_port_back_to_session() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::UseTool),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 1).await;
    let rec = rec.lock().unwrap();
    assert_eq!(rec.actions, vec![TestAction::Reply("tool:c1".into())]);
    assert!(rec.calls.contains(&(Lane::Think, TestSignal::UseTool)));
    drop(rec);
    let stats = sys.stats();
    assert_eq!(stats.tools, 1);
    assert_eq!(stats.replies, 1);
    sys.shutdown();
}

#[tokio::test]
async fn tool_call_without_supporting_port_gets_failure_receipt() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::UseTool),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 1).await;
    assert_eq!(
        rec.lock().unwrap().actions,
        vec![TestAction::Reply("tool:c1".into())]
    );
    let stats = sys.stats();
    assert_eq!(stats.tools, 0);
    assert_eq!(stats.dropped, 1);
    assert_eq!(stats.replies, 1);
    sys.shutdown();
}

#[tokio::test]
async fn failing_tool_port_returns_failure_receipt_and_releases_call() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .tool(Arc::new(FailingTool))
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    // 同一 correlation 连续两轮都必须可派发（登记表在失败回执后已清理）
    for round in 1..=2usize {
        assert_eq!(
            sys.submit(TestSignal::UseTool),
            SubmitOutcome::Woken(Lane::Think)
        );
        wait_until(|| rec.lock().unwrap().actions.len() == round).await;
        assert_eq!(
            rec.lock().unwrap().actions.last(),
            Some(&TestAction::Reply("tool:c1".into()))
        );
        wait_until(|| !sys.is_active(Lane::Think)).await;
    }
    let stats = sys.stats();
    assert_eq!(stats.tools, 2);
    assert_eq!(stats.replies, 2);
    sys.shutdown();
}

#[tokio::test]
async fn routed_signals_without_origin_or_correlation_are_dropped() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::ToolCall("x".into())),
        SubmitOutcome::Dropped("工具调用缺少发起 Run")
    );
    assert_eq!(
        sys.submit(TestSignal::ToolResult("missing".into())),
        SubmitOutcome::Dropped("回投关联不存在")
    );
    assert_eq!(sys.stats().dropped, 2);
    sys.shutdown();
}

#[tokio::test]
async fn cancel_token_wakes_active_session() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::Await),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| {
        rec.lock()
            .unwrap()
            .calls
            .contains(&(Lane::Think, TestSignal::Await))
    })
    .await;

    assert!(sys.cancel(Lane::Think));
    wait_until(|| rec.lock().unwrap().cancelled == 1).await;
    wait_until(|| !sys.is_active(Lane::Think) && sys.stats().runs_finished >= 1).await;
    assert!(!sys.cancel(Lane::Reflex));
    sys.shutdown();
}

#[tokio::test]
async fn sensor_submits_signal_on_start() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .sensor(Arc::new(OnceSensor {
                signal: TestSignal::Fast,
            }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    wait_until(|| rec.lock().unwrap().actions == vec![TestAction::Reply("fast".into())]).await;
    assert!(sys.stats().woken >= 1);
    sys.shutdown();
}

#[tokio::test]
async fn shutdown_rejects_new_signals() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::Await),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| {
        rec.lock()
            .unwrap()
            .calls
            .contains(&(Lane::Think, TestSignal::Await))
    })
    .await;

    sys.shutdown();
    assert_eq!(
        sys.submit(TestSignal::Fast),
        SubmitOutcome::Dropped("系统已关闭")
    );
    assert!(!sys.is_active(Lane::Think));
    // shutdown 幂等，drop 不再 panic
    sys.shutdown();
}

#[tokio::test]
async fn lossless_reply_rejects_when_full_instead_of_overwriting() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .tool(Arc::new(HangingTool))
            .inbox_capacity(4)
            .lossless_capacity(1)
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::StartTwoTools),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sys.stats().tools == 2).await;
    // 会话堵着不消费收件箱：第一条结果占满无损队列，第二条被拒绝而不是覆盖
    assert_eq!(
        sys.submit(TestSignal::ToolResult("c1".into())),
        SubmitOutcome::Replied
    );
    assert_eq!(
        sys.submit(TestSignal::ToolResult("c2".into())),
        SubmitOutcome::Dropped("无损收件箱已满")
    );
    let stats = sys.stats();
    assert_eq!(stats.replies, 1);
    assert_eq!(stats.inbox_rejected, 1);
    assert_eq!(stats.inbox_overflow, 0);
    assert!(sys.cancel(Lane::Think));
    sys.shutdown();
}

#[tokio::test]
async fn observer_sees_lifecycle_tool_and_action_events() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .tool(Arc::new(EchoTool))
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .observer(Arc::new(RecordingObserver {
                events: events.clone(),
            }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::UseTool),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.starts_with("run_finished"))
            && rec.lock().unwrap().actions.len() == 1
    })
    .await;
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "run_started",
            "tool_dispatched",
            "tool_replied",
            "action_emitted",
            "run_finished:completed",
        ]
    );
    sys.shutdown();
}

#[tokio::test]
async fn panicking_observer_is_isolated_and_does_not_break_dispatch() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .observer(Arc::new(PanicObserver))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Fast),
        SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| rec.lock().unwrap().actions == vec![TestAction::Reply("fast".into())]).await;
    assert_eq!(sys.stats().woken, 1);
    sys.shutdown();
}

#[tokio::test]
async fn trace_observer_writes_new_event_schema() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let dir = tempfile::tempdir().expect("临时目录");
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .observer(Arc::new(SomaTraceObserver::new(dir.path())))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Fast),
        SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 1 && sys.stats().runs_finished >= 1).await;

    let trace_dir = dir.path().join("agents").join("agent-1").join("soma_trace");
    let files: Vec<_> = std::fs::read_dir(&trace_dir)
        .expect("轨迹目录应存在")
        .filter_map(|entry| entry.ok())
        .collect();
    assert_eq!(files.len(), 1);
    let content = std::fs::read_to_string(files[0].path()).expect("读取轨迹文件");
    let rows: Vec<serde_json::Value> = content
        .lines()
        .map(|line| serde_json::from_str(line).expect("轨迹行应为合法 JSON"))
        .collect();
    let names: Vec<&str> = rows
        .iter()
        .filter_map(|row| row["event"].as_str())
        .collect();
    assert!(names.contains(&"run_started"));
    assert!(names.contains(&"action_emitted"));
    assert!(names.contains(&"run_finished"));
    let started = rows
        .iter()
        .find(|row| row["event"] == "run_started")
        .expect("应有 run_started");
    let run_id = started["run_id"].as_str().expect("run_id");
    assert!(!run_id.is_empty());
    assert_eq!(started["agent_id"], "agent-1");
    let finished = rows
        .iter()
        .find(|row| row["event"] == "run_finished")
        .expect("应有 run_finished");
    assert_eq!(finished["run_id"], run_id);
    assert_eq!(finished["end"], "completed");
    let action = rows
        .iter()
        .find(|row| row["event"] == "action_emitted")
        .expect("应有 action_emitted");
    assert_eq!(action["action"]["Reply"], "fast");
    sys.shutdown();
}

#[tokio::test]
async fn follow_up_emitted_before_session_return_wakes_new_run() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Reflex,
                Arc::new(TestProcessor {
                    lane: Lane::Reflex,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::SelfFollowUp),
        SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| {
        rec.lock().unwrap().actions == vec![TestAction::Reply("followed".into())]
            && sys.stats().runs_finished >= 2
    })
    .await;
    assert_eq!(sys.stats().woken, 2);
    sys.shutdown();
}

#[tokio::test]
async fn actions_from_same_run_execute_in_emit_order() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::OrderedActions),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 3).await;
    assert_eq!(
        rec.lock().unwrap().actions,
        vec![
            TestAction::Reply("slow:1".into()),
            TestAction::Reply("2".into()),
            TestAction::Reply("3".into()),
        ]
    );
    sys.shutdown();
}

#[tokio::test]
async fn duplicate_active_tool_correlation_is_rejected_not_overwritten() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .tool(Arc::new(HangingTool))
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::SameCorrelation),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| sys.stats().dropped >= 1 && sys.stats().tools == 1).await;
    let stats = sys.stats();
    assert_eq!(stats.tools, 1);
    assert_eq!(stats.dropped, 1);
    assert!(sys.cancel(Lane::Think));
    wait_until(|| !sys.is_active(Lane::Think)).await;
    sys.shutdown();
}

#[tokio::test]
async fn signal_after_cancel_wakes_new_run_before_old_finishes() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    assert_eq!(
        sys.submit(TestSignal::HoldCancel),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| {
        rec.lock()
            .unwrap()
            .calls
            .contains(&(Lane::Think, TestSignal::HoldCancel))
    })
    .await;
    assert!(sys.cancel(Lane::Think));
    wait_until(|| rec.lock().unwrap().cancelled == 1).await;
    // 旧 Run 仍在取消收尾窗口：新信号应唤醒新 Run，而不是投进旧收件箱
    assert_eq!(
        sys.submit(TestSignal::OrderedActions),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 3).await;
    wait_until(|| sys.stats().runs_finished >= 2).await;
    assert_eq!(sys.stats().woken, 2);
    sys.shutdown();
}

#[tokio::test]
async fn cloned_handle_shares_instance_and_sink_lives_while_clone_alive() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let sys = start_system(build_soma(rec.clone())).await;

    let clone = sys.clone();
    let sink = clone.sink();
    drop(sys);
    assert_eq!(
        sink.submit(TestSignal::Fast),
        SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 1).await;
    drop(clone);
    assert_eq!(
        sink.submit(TestSignal::Fast),
        SubmitOutcome::Dropped("系统已关闭")
    );
}

/// 首条会话：收到信号后等外部放行即返回，不消费箱内后续信号
struct WaiterSession {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl Session<TestSignal, TestAction> for WaiterSession {
    async fn run(&mut self, cx: RunContext<TestSignal, TestAction>) -> Result<()> {
        let _ = cx.inbox().recv().await;
        self.entered.notify_one();
        self.release.notified().await;
        Ok(())
    }
}

/// 首次 open 产出 WaiterSession（制造「会话退出瞬间箱内仍有信号」），之后交回常规处理器
struct LeftoverProcessor {
    rec: Arc<Mutex<Recorder>>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    first: AtomicBool,
}

impl Processor<TestSignal, TestAction> for LeftoverProcessor {
    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<TestSignal, TestAction>>> {
        if self.first.swap(false, Ordering::SeqCst) {
            return Ok(Box::new(WaiterSession {
                entered: self.entered.clone(),
                release: self.release.clone(),
            }));
        }
        Ok(Box::new(TestSession {
            lane: Lane::Think,
            rec: self.rec.clone(),
        }))
    }
}

#[tokio::test]
async fn signal_queued_just_before_session_return_is_redelivered_not_lost() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(LeftoverProcessor {
                    rec: rec.clone(),
                    entered: entered.clone(),
                    release: release.clone(),
                    first: AtomicBool::new(true),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Woken(Lane::Think)
    );
    entered.notified().await;
    // 会话尚未返回：同通路第二条信号进的是活跃 Run 的收件箱
    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Delivered(Lane::Think)
    );
    release.notify_one();
    wait_until(|| {
        rec.lock().unwrap().actions == vec![TestAction::Reply("slow".into())]
            && sys.stats().woken == 2
    })
    .await;
    sys.shutdown();
}

#[tokio::test]
async fn run_finished_waits_for_actions_to_flush() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .observer(Arc::new(SeqObserver { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::OrderedActions),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| rec.lock().unwrap().seq.contains(&"run_finished")).await;
    let seq = rec.lock().unwrap().seq.clone();
    let last_action = seq.iter().rposition(|s| *s == "action_done").unwrap();
    let finished = seq.iter().position(|s| *s == "run_finished").unwrap();
    assert!(
        last_action < finished,
        "RunFinished 应等待动作冲刷完成，实际顺序: {seq:?}"
    );
    assert_eq!(rec.lock().unwrap().actions.len(), 3);
    sys.shutdown();
}

#[test]
fn build_validates_router_duplicate_lane_and_capacity() {
    let missing = Soma::<TestSignal, TestAction>::builder().build();
    assert!(missing.is_err());

    let rec = Arc::new(Mutex::new(Recorder::default()));
    let duplicate = Soma::<TestSignal, TestAction>::builder()
        .router(Arc::new(TestRouter))
        .processor(
            Lane::Reflex,
            Arc::new(TestProcessor {
                lane: Lane::Reflex,
                rec: rec.clone(),
            }),
        )
        .processor(
            Lane::Reflex,
            Arc::new(TestProcessor {
                lane: Lane::Reflex,
                rec: rec.clone(),
            }),
        )
        .build();
    assert!(duplicate.is_err());

    let zero_capacity = Soma::<TestSignal, TestAction>::builder()
        .router(Arc::new(TestRouter))
        .inbox_capacity(0)
        .build();
    assert!(zero_capacity.is_err());

    let zero_lossless = Soma::<TestSignal, TestAction>::builder()
        .router(Arc::new(TestRouter))
        .lossless_capacity(0)
        .build();
    assert!(zero_lossless.is_err());
}

#[test]
fn soma_and_system_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Soma<TestSignal, TestAction>>();
    assert_send_sync::<SomaSystem<TestSignal, TestAction>>();
}

struct ContextObserver {
    seen: Arc<Mutex<Vec<Option<String>>>>,
}

impl Observer<TestSignal, TestAction> for ContextObserver {
    fn observe(&self, event: &SomaEvent<'_, TestSignal, TestAction>) {
        if let SomaEvent::RunStarted { run, .. } = event {
            self.seen
                .lock()
                .unwrap()
                .push(run.ctx.trigger_message_id().cloned());
        }
    }
}

#[tokio::test]
async fn woken_run_uses_signal_context_override() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(TestProcessor {
                    lane: Lane::Think,
                    rec: rec.clone(),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .observer(Arc::new(ContextObserver { seen: seen.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::ContextBound),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| rec.lock().unwrap().actions.len() == 1).await;
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[Some("sig-ctx".to_string())]
    );
    sys.shutdown();
}

/// 零消费会话：收到唤醒信号后一条都不消费、立刻返回。
///
/// 用来复现「任何不消费收件箱的 processor 都会被 re-submit 打成死循环」这一通用机理
/// （语音的 `IdleSession` 只是它的一个实例）。
struct ZeroConsumeSession;

#[async_trait]
impl Session<TestSignal, TestAction> for ZeroConsumeSession {
    async fn run(&mut self, _cx: RunContext<TestSignal, TestAction>) -> Result<()> {
        Ok(())
    }
}

struct ZeroConsumeProcessor;

impl Processor<TestSignal, TestAction> for ZeroConsumeProcessor {
    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<TestSignal, TestAction>>> {
        Ok(Box::new(ZeroConsumeSession))
    }
}

/// A2 通用防御：会话零消费即返回 → 中枢 re-submit 必须在有限步内被止损。
///
/// 断言四件事：① Run 数有界（不会无限增长）② `resubmit_aborted` 计数 +1
/// ③ `dropped` 计数有留痕 ④ 观察者收到 `signal_dropped`（不是静默吞）。
#[tokio::test]
async fn zero_consume_session_resubmit_is_bounded_and_logged() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(Lane::Think, Arc::new(ZeroConsumeProcessor))
            .observer(Arc::new(RecordingObserver {
                events: events.clone(),
            }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Woken(Lane::Think)
    );

    // 若有自激，woken 会一直涨；给足时间让它跑到止损点，再断言它停下了。
    wait_until(|| sys.stats().resubmit_aborted >= 1).await;
    let after_abort = sys.stats();
    assert!(
        after_abort.woken <= MAX_ZERO_CONSUME_RESUBMIT_STREAK as u64,
        "Run 数必须有界（连续零消费达阈值即丢弃）：woken={} 阈值={}",
        after_abort.woken,
        MAX_ZERO_CONSUME_RESUBMIT_STREAK
    );
    assert_eq!(after_abort.resubmit_aborted, 1, "止损计数应 +1");
    assert!(after_abort.dropped >= 1, "被丢弃的信号必须有 dropped 记账");

    // 观察者留痕（不是静默吞）
    let dropped_events = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| *e == "signal_dropped")
        .count();
    assert!(
        dropped_events >= 1,
        "必须有 signal_dropped 观察者事件留痕，实际：{:?}",
        events.lock().unwrap()
    );

    // 关键：止损之后不得再自己长起来
    tokio::time::sleep(Duration::from_millis(120)).await;
    let settled = sys.stats();
    assert_eq!(
        settled.woken, after_abort.woken,
        "止损后不应再唤醒新 Run（woken {} → {}）",
        after_abort.woken, settled.woken
    );
    assert_eq!(
        settled.resubmit_aborted, 1,
        "止损后不应再反复触发止损（否则说明仍在循环）"
    );
    sys.shutdown();
}

/// A2 反例守护：**正常**会话（消费了初始唤醒信号）哪怕在退出瞬间箱内还留着信号，
/// 也必须照常重投不丢 —— 止损只针对「零消费」，不得把既有契约打成静默丢信号。
#[tokio::test]
async fn consuming_session_never_trips_resubmit_abort() {
    let rec = Arc::new(Mutex::new(Recorder::default()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let soma = Arc::new(
        Soma::<TestSignal, TestAction>::builder()
            .router(Arc::new(TestRouter))
            .processor(
                Lane::Think,
                Arc::new(LeftoverProcessor {
                    rec: rec.clone(),
                    entered: entered.clone(),
                    release: release.clone(),
                    first: AtomicBool::new(true),
                }),
            )
            .effector(Arc::new(RecordingEffector { rec: rec.clone() }))
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = start_system(soma).await;

    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Woken(Lane::Think)
    );
    entered.notified().await;
    assert_eq!(
        sys.submit(TestSignal::Slow),
        SubmitOutcome::Delivered(Lane::Think)
    );
    release.notify_one();
    wait_until(|| {
        rec.lock().unwrap().actions == vec![TestAction::Reply("slow".into())]
            && sys.stats().woken == 2
    })
    .await;
    let stats = sys.stats();
    assert_eq!(stats.resubmit_aborted, 0, "正常会话不得触发止损");
    assert_eq!(stats.woken, 2, "退出瞬间箱内信号仍应重投并唤醒新 Run");
    sys.shutdown();
}
