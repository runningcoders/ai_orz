use super::*;
use crate::models::cortex_types::{ChatMessage, ModelCallOptions, TokenUsage, ToolDescriptor};
use crate::pkg::neuro::{SignalKind, TimeoutInfo, TimeoutSource, accept_start};
use crate::service::domain::runtime::soma::CancelToken;
use crate::service::domain::runtime::soma_business::test_support::test_ctx;
use async_trait::async_trait;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;

enum Reply {
    Final(String),
    WaitCancel,
    Timeout,
}

type SeenStart = Arc<Mutex<Option<(Vec<ChatMessage>, Vec<ToolDescriptor>)>>>;

struct FakeChannel {
    reply: Reply,
    started: Arc<Notify>,
    seen: SeenStart,
}

#[async_trait]
impl BrainChannel for FakeChannel {
    async fn think_channel(&self, _ctx: RequestContext, executor: NeuralExecutor) {
        let Some((start, mut control_rx, signal_tx)) = accept_start(executor).await else {
            return;
        };
        *self.seen.lock().unwrap() = Some((start.messages.clone(), start.tools.clone()));
        match &self.reply {
            Reply::Final(content) => {
                signal_tx.emit_delta("do".into(), "think".into());
                signal_tx.emit_delta("ne".into(), String::new());
                signal_tx.emit_terminal(NeuralSignal::Completed(ThinkResult::Final {
                    content: content.clone(),
                    usage: TokenUsage::default(),
                    reasoning_items: Vec::new(),
                }));
            }
            Reply::WaitCancel => {
                self.started.notify_one();
                let _ = control_rx.recv().await;
                signal_tx.emit_terminal(NeuralSignal::Failed(NeuralFailure::Cancelled));
            }
            Reply::Timeout => {
                signal_tx.emit_terminal(NeuralSignal::Failed(NeuralFailure::Timeout(
                    TimeoutInfo {
                        idle: Duration::from_millis(120_000),
                        source: TimeoutSource::Protocol,
                        last_signal: Some(SignalKind::Delta),
                        provider_id: Some("prov_1".into()),
                        model: Some("gpt-4o".into()),
                    },
                )));
            }
        }
    }
}

fn request() -> ThinkRequest {
    ThinkRequest {
        messages: vec![ChatMessage::system("s"), ChatMessage::user("u")],
        tools: vec![ToolDescriptor {
            name: "t".into(),
            description: "d".into(),
            parameters: serde_json::json!({}),
        }],
        options: ModelCallOptions::default(),
    }
}

#[tokio::test]
async fn stream_forwards_deltas_and_returns_completed_result() {
    let channel = Arc::new(FakeChannel {
        reply: Reply::Final("hello".into()),
        started: Arc::new(Notify::new()),
        seen: Arc::new(Mutex::new(None)),
    });
    let seen = channel.seen.clone();
    let brain = NeuralBrain::new(channel);
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let deltas = Arc::new(Mutex::new(Vec::new()));
    let collect = {
        let deltas = deltas.clone();
        move |delta: ThinkDelta| deltas.lock().unwrap().push(delta)
    };
    let result = brain
        .stream(&run, request(), &collect, CancelToken::new())
        .await
        .expect("应返回终态结果");
    assert!(matches!(result, ThinkResult::Final { ref content, .. } if content == "hello"));
    // 相邻增量在订阅邮箱内合并且不丢字
    assert_eq!(
        deltas.lock().unwrap().as_slice(),
        &[ThinkDelta {
            content: "done".into(),
            reasoning: "think".into(),
        }]
    );
    let (messages, tools) = seen.lock().unwrap().clone().expect("信道应收到 Start");
    assert_eq!(messages.len(), 2);
    assert_eq!(tools.len(), 1);
}

#[tokio::test]
async fn cancel_sends_cancel_control_and_maps_to_cancelled() {
    let started = Arc::new(Notify::new());
    let channel = Arc::new(FakeChannel {
        reply: Reply::WaitCancel,
        started: started.clone(),
        seen: Arc::new(Mutex::new(None)),
    });
    let brain = Arc::new(NeuralBrain::new(channel));
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let cancel = CancelToken::new();
    let cancel_for_call = cancel.clone();
    let noop = |_: ThinkDelta| {};
    let handle =
        tokio::spawn(async move { brain.stream(&run, request(), &noop, cancel_for_call).await });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("信道未开始");
    cancel.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("等待取消收敛超时")
        .expect("任务异常");
    assert!(matches!(outcome, Err(ThinkError::Cancelled)));
}

#[tokio::test]
async fn failed_terminal_maps_to_failed_error() {
    let channel = Arc::new(FakeChannel {
        reply: Reply::Timeout,
        started: Arc::new(Notify::new()),
        seen: Arc::new(Mutex::new(None)),
    });
    let brain = NeuralBrain::new(channel);
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let noop = |_: ThinkDelta| {};
    let result = brain
        .stream(&run, request(), &noop, CancelToken::new())
        .await;
    assert!(matches!(result, Err(ThinkError::Failed(reason)) if reason.contains("超时")));
}
