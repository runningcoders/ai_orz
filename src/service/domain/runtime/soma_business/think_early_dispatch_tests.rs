//! 工具就绪早派发（C1~C7）：Think 会话 × `ThinkStreamEvent::ToolCallReady`
//!
//! 与 `think_tests.rs` 同级（同一个 `think_session` 模块的子模块），可直接访问
//! `ThinkSession` 私有字段与 `round_runner::run_round`。C5 / C2 的日志断言用
//! 仓内既有配方（`tracing::subscriber::with_default` + current_thread runtime 手搓
//! `block_on`，不碰进程全局 subscriber）。

use super::*;
use crate::models::cortex_types::{ThinkResult, TokenUsage, ToolCallRequest};
use crate::service::domain::runtime::soma::{
    Effector, Lane, Soma, SomaSystem, SubmitOutcome, ToolPort,
};
use crate::service::domain::runtime::soma_business::OrganismRouter;
use crate::service::domain::runtime::soma_business::test_support::*;
use crate::service::domain::runtime::soma_business::{ThinkError, ThinkRequest, ThinkStreamEvent};
use async_trait::async_trait;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

// ==================== 日志捕获（照 pkg/ws/binary_tests 配方） ====================

#[derive(Clone, Default)]
struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl CaptureWriter {
    fn text(&self) -> String {
        let buf = self.0.lock().expect("capture lock");
        String::from_utf8_lossy(buf.as_slice()).into_owned()
    }
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_subscriber(writer: CaptureWriter) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish()
}

/// 手搓 current-thread runtime：所有任务都在当前线程被 poll，thread-local subscriber
/// 才能抓到会话 / 中枢里的 warn（`#[tokio::test]` 的 future 可能落别的线程）
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime")
        .block_on(fut)
}

// ==================== 探针大脑 / 探针工具端口 ====================

/// 探针步骤
enum ProbeStep {
    /// 先逐条发 `ToolCallReady`（模拟 provider 层的就绪信号），可选等工具端口被
    /// 调用的通知（C1 时序证明），再返回终态 `terminal`
    ReadyThenToolCall {
        ready: Vec<ToolCallRequest>,
        terminal: Vec<ToolCallRequest>,
        wait_dispatch: bool,
    },
    /// 发 `ToolCallReady` 后返回 Final 终态（早派了但终态不认）
    ReadyThenFinal {
        ready: Vec<ToolCallRequest>,
        content: String,
        wait_dispatch: bool,
    },
    /// 不发就绪事件、直接回工具调用终态（C7 无就绪事件基线）
    ToolCall(Vec<ToolCallRequest>),
    /// 直接回最终答复
    Final(String),
}

struct ProbeBrain {
    steps: Mutex<VecDeque<ProbeStep>>,
    requests: Arc<Mutex<Vec<ThinkRequest>>>,
    dispatched: Arc<Notify>,
    /// C1：等在 stream 返回前就观测到了工具端口被调用
    early_seen: Arc<AtomicBool>,
    /// stream 返回时刻的标记（C7：工具是否在 stream 返回之后才被调用）
    stream_returned: Arc<AtomicBool>,
}

#[async_trait]
impl ThinkBrain for ProbeBrain {
    async fn stream(
        &self,
        _run: &SomaRun,
        request: ThinkRequest,
        on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        _cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        self.requests.lock().unwrap().push(request);
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ProbeStep::Final("done".into()));
        match step {
            ProbeStep::ReadyThenToolCall {
                ready,
                terminal,
                wait_dispatch,
            } => {
                for call in &ready {
                    on_event(ThinkStreamEvent::ToolCallReady(call.clone()));
                }
                if wait_dispatch {
                    // 等工具端口真的被调用（= 早派发生）再返回终态；超时即早派未发生
                    let seen =
                        tokio::time::timeout(Duration::from_secs(2), self.dispatched.notified())
                            .await
                            .is_ok();
                    self.early_seen.store(seen, Ordering::SeqCst);
                }
                self.stream_returned.store(true, Ordering::SeqCst);
                Ok(tool_call_result(terminal))
            }
            ProbeStep::ReadyThenFinal {
                ready,
                content,
                wait_dispatch,
            } => {
                for call in &ready {
                    on_event(ThinkStreamEvent::ToolCallReady(call.clone()));
                }
                if wait_dispatch {
                    let _ =
                        tokio::time::timeout(Duration::from_secs(2), self.dispatched.notified())
                            .await;
                }
                self.stream_returned.store(true, Ordering::SeqCst);
                Ok(ThinkResult::Final {
                    content,
                    usage: TokenUsage::default(),
                    reasoning_items: Vec::new(),
                })
            }
            ProbeStep::ToolCall(calls) => {
                self.stream_returned.store(true, Ordering::SeqCst);
                Ok(tool_call_result(calls))
            }
            ProbeStep::Final(content) => {
                self.stream_returned.store(true, Ordering::SeqCst);
                Ok(ThinkResult::Final {
                    content,
                    usage: TokenUsage::default(),
                    reasoning_items: Vec::new(),
                })
            }
        }
    }
}

fn tool_call_result(tool_calls: Vec<ToolCallRequest>) -> ThinkResult {
    ThinkResult::ToolCall {
        content: None,
        tool_calls,
        usage: TokenUsage::default(),
        reasoning_items: Vec::new(),
    }
}

fn tool_call(id: &str, name: &str, arguments: serde_json::Value) -> ToolCallRequest {
    ToolCallRequest {
        id: id.into(),
        name: name.into(),
        arguments,
    }
}

/// 记录每次工具调用的探针端口：回 `echo:<tool_name>` 回执
struct ProbeToolPort {
    calls: Arc<Mutex<Vec<ToolCallRequest>>>,
    dispatched: Arc<Notify>,
    stream_returned: Arc<AtomicBool>,
    /// 每次工具被调用时 stream 是否已返回（C7 用）
    invoked_after_stream_return: Arc<Mutex<Vec<bool>>>,
}

#[async_trait]
impl ToolPort<OrganismSignal> for ProbeToolPort {
    fn name(&self) -> &str {
        "probe-tool-port"
    }

    fn supports(&self, call: &OrganismSignal) -> bool {
        matches!(call, OrganismSignal::ToolCall { .. })
    }

    async fn execute(
        &self,
        _run: &SomaRun,
        call: OrganismSignal,
    ) -> Result<Option<OrganismSignal>> {
        let OrganismSignal::ToolCall {
            call_id,
            tool_name,
            arguments,
        } = call
        else {
            return Ok(None);
        };
        self.calls.lock().unwrap().push(ToolCallRequest {
            id: call_id.clone(),
            name: tool_name.clone(),
            arguments,
        });
        self.invoked_after_stream_return
            .lock()
            .unwrap()
            .push(self.stream_returned.load(Ordering::SeqCst));
        self.dispatched.notify_one();
        Ok(Some(OrganismSignal::tool_result(
            call_id,
            format!("echo:{tool_name}"),
            false,
        )))
    }
}

struct Handles {
    requests: Arc<Mutex<Vec<ThinkRequest>>>,
    early_seen: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<ToolCallRequest>>>,
    invoked_after_stream_return: Arc<Mutex<Vec<bool>>>,
}

fn build_harness(
    steps: Vec<ProbeStep>,
) -> (
    Arc<dyn ThinkBrain>,
    Arc<dyn ToolPort<OrganismSignal>>,
    Handles,
) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let dispatched = Arc::new(Notify::new());
    let early_seen = Arc::new(AtomicBool::new(false));
    let stream_returned = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let invoked = Arc::new(Mutex::new(Vec::new()));
    let brain = Arc::new(ProbeBrain {
        steps: Mutex::new(steps.into()),
        requests: requests.clone(),
        dispatched: dispatched.clone(),
        early_seen: early_seen.clone(),
        stream_returned: stream_returned.clone(),
    });
    let port = Arc::new(ProbeToolPort {
        calls: calls.clone(),
        dispatched,
        stream_returned,
        invoked_after_stream_return: invoked.clone(),
    });
    (
        brain,
        port,
        Handles {
            requests,
            early_seen,
            calls,
            invoked_after_stream_return: invoked,
        },
    )
}

async fn start_system(
    brain: Arc<dyn ThinkBrain>,
    port: Arc<dyn ToolPort<OrganismSignal>>,
    effector: Arc<dyn Effector<OrganismAction>>,
) -> SomaSystem<OrganismSignal, OrganismAction> {
    let soma = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(
            Lane::Think,
            Arc::new(ThinkProcessor::new(
                Arc::new(TestContext::new()),
                brain,
                Default::default(),
            )),
        )
        .tool(port)
        .effector(effector)
        .build()
        .expect("soma 应构建成功");
    SomaSystem::start("agent-1", "awaken", test_ctx().await, Arc::new(soma))
        .expect("实例应启动成功")
}

fn has_reply(actions: &Arc<Mutex<Vec<OrganismAction>>>) -> bool {
    summarize(actions)
        .iter()
        .any(|action| matches!(action, RecordedAction::Reply { .. }))
}

// ==================== C1：就绪即派（时序断言，不是数量） ====================

#[tokio::test]
async fn c1_tool_call_ready_dispatches_before_stream_returns() {
    let (brain, port, handles) = build_harness(vec![
        ProbeStep::ReadyThenToolCall {
            ready: vec![tool_call("c1", "echo", json!({"q": "x"}))],
            terminal: vec![tool_call("c1", "echo", json!({"q": "x"}))],
            wait_dispatch: true,
        },
        ProbeStep::Final("done".into()),
    ]);
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, port, Arc::new(effector)).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_until(|| has_reply(&actions)).await;

    assert!(
        handles.early_seen.load(Ordering::SeqCst),
        "C1：stream 返回之前必须已派发工具调用（探针在 stream 内部等到了工具端口被调用的通知）"
    );
    assert_eq!(
        handles.calls.lock().unwrap().len(),
        1,
        "终态重复带同一 id ⇒ 只派一次（C3）"
    );
    let requests = handles.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "工具回执后应有第二轮 Final");
    let second = &requests[1].messages;
    assert!(
        matches!(second.last(), Some(ChatMessage::Tool { tool_call_id, content }) if tool_call_id == "c1" && content == "echo:echo"),
        "C2：早派 id 的回执必须被会话正确吸收进 messages：{second:?}"
    );
    drop(requests);
    sys.shutdown();
}

// ==================== C2：早到回执被吸收，无「未在等待中」warn ====================

#[test]
fn c2_early_result_absorbed_without_unknown_tool_warn() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());
    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let (brain, port, handles) = build_harness(vec![
                ProbeStep::ReadyThenToolCall {
                    ready: vec![tool_call("c1", "echo", json!({}))],
                    terminal: vec![tool_call("c1", "echo", json!({}))],
                    wait_dispatch: true,
                },
                ProbeStep::Final("done".into()),
            ]);
            let (effector, actions) = RecordingEffector::new();
            let sys = start_system(brain, port, Arc::new(effector)).await;
            assert_eq!(
                sys.submit(OrganismSignal::message(message("m1"))),
                SubmitOutcome::Woken(Lane::Think)
            );
            wait_until(|| has_reply(&actions)).await;
            assert!(handles.early_seen.load(Ordering::SeqCst));

            {
                let requests = handles.requests.lock().unwrap();
                let second = &requests[1].messages;
                assert!(
                    matches!(second.last(), Some(ChatMessage::Tool { tool_call_id, .. }) if tool_call_id == "c1"),
                    "早派 id 的回执必须进 messages：{second:?}"
                );
            }
            sys.shutdown();
            wait_until(|| !sys.is_active(Lane::Think)).await;

            let text = writer.text();
            assert!(
                !text.contains("未在等待中的工具结果"),
                "早派 id 的回执被当作「未在等待中」丢掉（会 white-run 工具）：\n{text}"
            );
        })
    });
}

// ==================== C3：终态重复带同一 id ⇒ 只派一次 ====================

#[tokio::test]
async fn c3_terminal_repeating_early_id_dispatches_only_once() {
    let (brain, port, handles) = build_harness(vec![
        ProbeStep::ReadyThenToolCall {
            ready: vec![
                tool_call("c1", "echo", json!({"n": 1})),
                tool_call("c2", "echo", json!({"n": 2})),
            ],
            terminal: vec![
                tool_call("c1", "echo", json!({"n": 1})),
                tool_call("c2", "echo", json!({"n": 2})),
            ],
            wait_dispatch: false,
        },
        ProbeStep::Final("done".into()),
    ]);
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, port, Arc::new(effector)).await;
    sys.submit(OrganismSignal::message(message("m1")));
    wait_until(|| has_reply(&actions)).await;
    let calls = handles.calls.lock().unwrap();
    assert_eq!(calls.len(), 2, "两个 id 各派一次（不因终态重复而重复派）");
    assert_eq!(calls[0].id, "c1");
    assert_eq!(calls[1].id, "c2");
    drop(calls);
    sys.shutdown();
}

// ==================== C4：终态有、早派无的 id ⇒ 补派 ====================

#[tokio::test]
async fn c4_terminal_only_id_is_dispatched_as_backfill() {
    let (brain, port, handles) = build_harness(vec![
        ProbeStep::ReadyThenToolCall {
            ready: vec![tool_call("c1", "echo", json!({"n": 1}))],
            terminal: vec![
                tool_call("c1", "echo", json!({"n": 1})),
                tool_call("c2", "echo", json!({"n": 2})),
            ],
            wait_dispatch: false,
        },
        ProbeStep::Final("done".into()),
    ]);
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, port, Arc::new(effector)).await;
    sys.submit(OrganismSignal::message(message("m1")));
    wait_until(|| has_reply(&actions)).await;
    let calls = handles.calls.lock().unwrap();
    assert_eq!(calls.len(), 2, "早派 c1 + 终态补派 c2");
    assert_eq!((calls[0].id.as_str(), calls[1].id.as_str()), ("c1", "c2"));
    drop(calls);
    sys.shutdown();
}

// ==================== C5：流里闭合的 arguments 与终态不一致 ⇒ 终态为准 + warn ====================

#[test]
fn c5_terminal_arguments_win_with_warn() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());
    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let (brain, port, handles) = build_harness(vec![
                ProbeStep::ReadyThenToolCall {
                    ready: vec![tool_call("c1", "echo", json!({"v": "old"}))],
                    terminal: vec![tool_call("c1", "echo", json!({"v": "new"}))],
                    wait_dispatch: false,
                },
                ProbeStep::Final("done".into()),
            ]);
            let (effector, actions) = RecordingEffector::new();
            let sys = start_system(brain, port, Arc::new(effector)).await;
            sys.submit(OrganismSignal::message(message("m1")));
            wait_until(|| has_reply(&actions)).await;

            {
                let calls = handles.calls.lock().unwrap();
                assert_eq!(calls.len(), 1, "同一 id 不重派（只派一次）");
                assert_eq!(
                    calls[0].arguments,
                    json!({"v": "old"}),
                    "已按流式闭合参数拉跑的那次撤不回（如实留痕）"
                );
            }
            {
                let requests = handles.requests.lock().unwrap();
                let second = &requests[1].messages;
                let assistant = second
                    .iter()
                    .find(|m| matches!(m, ChatMessage::Assistant { tool_calls: Some(calls), .. } if calls.iter().any(|c| c.id == "c1")))
                    .expect("下一轮必须有 assistant(tool_calls) 回填");
                match assistant {
                    ChatMessage::Assistant {
                        tool_calls: Some(calls),
                        ..
                    } => assert_eq!(
                        calls[0].arguments,
                        json!({"v": "new"}),
                        "终态参数是唯一权威（下一轮模型看到的即终态）"
                    ),
                    _ => unreachable!(),
                }
            }
            sys.shutdown();
            wait_until(|| !sys.is_active(Lane::Think)).await;

            let text = writer.text();
            assert!(
                text.contains("流式早派的工具调用参数与终态不一致，以终态为准"),
                "参数不一致必须 warn 留痕，实际日志：\n{text}"
            );
        })
    });
}

// ==================== C7：无就绪事件 ⇒ 仍退化成整轮后才派 ====================

#[tokio::test]
async fn c7_without_ready_event_tool_dispatches_after_round_returns() {
    let (brain, port, handles) = build_harness(vec![
        ProbeStep::ToolCall(vec![tool_call("c1", "echo", json!({"q": "x"}))]),
        ProbeStep::Final("done".into()),
    ]);
    let (effector, actions) = RecordingEffector::new();
    let sys = start_system(brain, port, Arc::new(effector)).await;
    sys.submit(OrganismSignal::message(message("m1")));
    wait_until(|| has_reply(&actions)).await;
    assert_eq!(handles.calls.lock().unwrap().len(), 1);
    assert_eq!(
        handles
            .invoked_after_stream_return
            .lock()
            .unwrap()
            .as_slice(),
        &[true],
        "无就绪事件时，工具调用必须在 stream 返回之后才派（与今天一致）"
    );
    sys.shutdown();
}

// ==================== 边角：早派 id 不在终态 / 早派后 Final ====================

#[test]
fn early_dispatched_missing_from_terminal_warns_and_is_dropped() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());
    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let (brain, port, handles) = build_harness(vec![
                ProbeStep::ReadyThenToolCall {
                    ready: vec![tool_call("c1", "echo", json!({}))],
                    terminal: vec![tool_call("c2", "echo", json!({}))],
                    wait_dispatch: true,
                },
                ProbeStep::Final("done".into()),
            ]);
            let (effector, actions) = RecordingEffector::new();
            let sys = start_system(brain, port, Arc::new(effector)).await;
            sys.submit(OrganismSignal::message(message("m1")));
            wait_until(|| has_reply(&actions)).await;
            {
                let calls = handles.calls.lock().unwrap();
                assert_eq!(
                    calls.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                    vec!["c1", "c2"],
                    "早派 c1 + 终态补派 c2"
                );
            }
            sys.shutdown();
            wait_until(|| !sys.is_active(Lane::Think)).await;
            let text = writer.text();
            assert!(
                text.contains("流式早派的工具调用不在终态 tool_calls 中，以终态为准"),
                "早派 id 不在终态时须 warn 留痕：\n{text}"
            );
        })
    });
}

#[test]
fn ready_then_final_warns_and_does_not_keep_awaiting() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());
    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let (brain, port, handles) = build_harness(vec![ProbeStep::ReadyThenFinal {
                ready: vec![tool_call("c1", "echo", json!({}))],
                content: "done".into(),
                wait_dispatch: true,
            }]);
            let (effector, actions) = RecordingEffector::new();
            let sys = start_system(brain, port, Arc::new(effector)).await;
            sys.submit(OrganismSignal::message(message("m1")));
            wait_until(|| has_reply(&actions)).await;
            assert_eq!(handles.calls.lock().unwrap().len(), 1);
            sys.shutdown();
            wait_until(|| !sys.is_active(Lane::Think)).await;
            let text = writer.text();
            assert!(
                text.contains("流式早派的工具调用未被终态确认"),
                "早派后终态 Final 须 warn 留痕：\n{text}"
            );
        })
    });
}
