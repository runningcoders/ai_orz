use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use common::error::Result;

use super::{ReflexExecutor, ReflexSession, ReflexTick};
use crate::models::reflex_artifact::{ReflexPollSignalSpec, ReflexPollSpec};
use crate::pkg::reflex::DEFAULT_SIGNAL_CAPACITY;
use crate::pkg::reflex::bridge::ReflexPollHook;
use crate::pkg::reflex::signal::{ReflexSignalChannel, SensorSignal};

#[derive(Debug, Default)]
struct CountingExecutor {
    ticks: AtomicUsize,
    signals: AtomicUsize,
}

impl CountingExecutor {
    fn ticks(&self) -> usize {
        self.ticks.load(Ordering::SeqCst)
    }

    fn signals(&self) -> usize {
        self.signals.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ReflexExecutor for CountingExecutor {
    async fn execute(&self, tick: ReflexTick) -> Result<()> {
        self.ticks.fetch_add(1, Ordering::SeqCst);
        self.signals.fetch_add(tick.signals.len(), Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn sensor_signal_carries_open_contract() {
    let signal = SensorSignal::new("screen", "frame", serde_json::json!({"w": 800, "h": 600}));

    assert_eq!(signal.source, "screen");
    assert_eq!(signal.kind, "frame");
    assert_eq!(signal.payload["w"], 800);
    assert!(signal.at_ms > 0);
}

#[tokio::test]
async fn signal_channel_preserves_order_and_reports_closed_receiver() {
    let mut channel = ReflexSignalChannel::new();
    let tx = channel.sender();

    for i in 0..3 {
        assert!(
            tx.publish(SensorSignal::new("manual", "probe", serde_json::json!(i)))
                .await
        );
    }

    let queue = channel.take().expect("receiver exists before start");
    let drained = queue.drain(10);
    assert_eq!(drained.len(), 3, "一次 drain 取走全部已到帧");
    for (i, got) in drained.into_iter().enumerate() {
        assert_eq!(got.payload, serde_json::json!(i), "drain 保持时间正序");
    }

    channel.close();
    assert!(
        !tx.publish(SensorSignal::new(
            "manual",
            "probe",
            serde_json::Value::Null
        ))
        .await,
        "会话停止后生产者应拿到 false"
    );
}

#[tokio::test]
async fn queue_drops_oldest_when_full() {
    let mut channel = ReflexSignalChannel::new();
    let tx = channel.sender();
    // 容量外多投一帧：必须丢最旧，保住最新。
    for i in 0..(DEFAULT_SIGNAL_CAPACITY + 10) {
        assert!(tx.try_publish(SensorSignal::new("manual", "probe", serde_json::json!(i))));
    }
    let drained = channel.take().expect("receiver").drain(usize::MAX);
    assert_eq!(drained.len(), DEFAULT_SIGNAL_CAPACITY);
    let first = drained.first().expect("非空").payload.as_i64().unwrap();
    let last = drained.last().expect("非空").payload.as_i64().unwrap();
    assert_eq!(last, DEFAULT_SIGNAL_CAPACITY as i64 + 9, "最新帧必须保住");
    assert_eq!(first, 10, "被丢掉的应是最旧的 10 帧");
}

#[tokio::test]
async fn session_runs_ticks_delivers_signals_and_stops_cleanly() {
    let mut session = ReflexSession::with_interval("agent-1", Duration::from_millis(5));
    let executor = Arc::new(CountingExecutor::default());
    let tx = session.sender();

    assert!(session.start(executor.clone()));
    assert!(
        !session.start(executor.clone()),
        "不允许两个循环抢同一 receiver"
    );

    assert!(
        tx.publish(SensorSignal::new(
            "keyboard",
            "ArrowUp",
            serde_json::json!({"hold_ms": 80})
        ))
        .await
    );
    tokio::time::sleep(Duration::from_millis(40)).await;
    session.stop().await;
    assert!(session.needs_recovery(), "已停机的会话对监督者应报告需重建");

    assert!(executor.ticks() > 0, "tick 循环应实际跑过");
    assert!(executor.signals() > 0, "信号应被搬到 executor");

    let ticks_after_stop = executor.ticks();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(executor.ticks(), ticks_after_stop, "stop 后循环不得继续");

    assert!(
        !tx.publish(SensorSignal::new(
            "manual",
            "probe",
            serde_json::Value::Null
        ))
        .await,
        "会话停止后发送端应感知接收端已关闭"
    );
}

#[derive(Debug)]
struct PanicExecutor;

#[async_trait]
impl ReflexExecutor for PanicExecutor {
    async fn execute(&self, _tick: ReflexTick) -> Result<()> {
        panic!("boom-from-tick")
    }
}

#[tokio::test]
async fn panic_exit_records_reason_and_is_reported_once() {
    let mut session = ReflexSession::with_interval("agent-panic", Duration::from_millis(1_000));
    let tx = session.sender();
    // 队列空时 tick 会休眠到下一拍，所以先投一帧让首轮立即执行、当场 panic。
    assert!(
        tx.publish(SensorSignal::new("manual", "probe", serde_json::json!({})))
            .await
    );
    assert!(session.start(Arc::new(PanicExecutor)));

    for _ in 0..50 {
        if session.needs_recovery() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(session.needs_recovery(), "tick panic 后会话应报告需处理");
    assert!(session.should_report_exit(), "异常退出必须上报一次");
    assert!(
        !session.should_report_exit(),
        "监督者巡检不得重复写中断标记"
    );
    let reason = session.take_exit_reason();
    assert!(
        reason.contains("boom-from-tick"),
        "trace 要带上可追的异常原因，实际={reason}"
    );
    assert!(
        session.stop().await.is_none(),
        "已上报的 reason 不应被 stop 再消费一次"
    );
}

/// 回归：监督者每 500ms 对健康会话巡检一次，健康轮询不得消耗一次性上报标记。
///
/// 旧实现先 `swap(true)` 再判断是否真的退出，健康会话在首次巡检就把标记占掉，
/// 之后真正意外退出时 `should_report_exit` 恒为 false —— 中断 trace 永远不写。
#[test]
fn healthy_poll_does_not_consume_the_exit_report_latch() {
    let session = ReflexSession::with_interval("agent-latch", Duration::from_millis(1_000));
    assert!(!session.should_report_exit(), "健康会话不应上报");

    // 模拟 tick 内终态：异常原因已落库但尚未上报
    *session.exit.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(super::SessionExit::unexpected());
    assert!(
        session.should_report_exit(),
        "健康轮询过也不能吞掉真正的中断上报"
    );
    assert!(!session.should_report_exit(), "上报机会只有一次");
}

#[derive(Debug)]
struct FakePollHook {
    calls: Arc<AtomicUsize>,
    payload: Option<serde_json::Value>,
}

#[async_trait]
impl ReflexPollHook for FakePollHook {
    async fn poll(
        &self,
        _ctx: &crate::pkg::RequestContext,
        _agent_id: &str,
        _spec: &ReflexPollSpec,
    ) -> Option<SensorSignal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.payload
            .clone()
            .map(|payload| SensorSignal::new("game", "state", payload))
    }
}

fn poll_spec(enabled: bool) -> ReflexPollSpec {
    ReflexPollSpec {
        tool_name: "game_read_state".to_string(),
        args: serde_json::json!({"game_id": "chess"}),
        interval_ms: 500,
        signal: ReflexPollSignalSpec {
            source: "game".to_string(),
            kind: "state".to_string(),
            payload_pointer: None,
        },
        enabled,
    }
}

/// 产物热启用 poll 后，拉取信号经会话 channel 进入 tick；
/// 停机后 task 退出，不再拉。
#[tokio::test]
async fn poll_task_feeds_signals_and_stops_cleanly() {
    crate::pkg::storage::test_support::init_for_test().await;
    let mut session = ReflexSession::with_interval("agent-poll", Duration::from_millis(5));
    let calls = Arc::new(AtomicUsize::new(0));
    session.set_poll_hook(Arc::new(FakePollHook {
        calls: Arc::clone(&calls),
        payload: Some(serde_json::json!({"turn": 1})),
    }));
    session.update_poll_spec(Some(poll_spec(false)));
    let executor = Arc::new(CountingExecutor::default());
    assert!(session.start(executor.clone()));
    // 测试模拟已有策略产物的会话：门禁通过后才拉帧；enabled=false 仍由 poll_spec 拦住。
    session.set_strategy_ready(true);

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "产物未启用时不得拉取");

    // 改产物 → notify 立即唤醒，下一拍按新配置拉
    session.update_poll_spec(Some(poll_spec(true)));
    tokio::time::timeout(Duration::from_secs(2), async {
        while executor.signals() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("启用后拉取信号应进入会话 channel");
    assert!(calls.load(Ordering::SeqCst) >= 1);

    let before = calls.load(Ordering::SeqCst);
    session.stop().await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "停机后拉取 task 应退出"
    );
}

/// 拉取失败（hook 返回 None）不产信号，会话照常 tick。
#[tokio::test]
async fn poll_failure_produces_no_signal() {
    crate::pkg::storage::test_support::init_for_test().await;
    let mut session = ReflexSession::with_interval("agent-poll-fail", Duration::from_millis(5));
    let calls = Arc::new(AtomicUsize::new(0));
    session.set_poll_hook(Arc::new(FakePollHook {
        calls: Arc::clone(&calls),
        payload: None,
    }));
    session.update_poll_spec(Some(poll_spec(true)));
    let executor = Arc::new(CountingExecutor::default());
    assert!(session.start(executor.clone()));
    session.set_strategy_ready(true);

    tokio::time::timeout(Duration::from_secs(2), async {
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("应至少拉取一次");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(executor.signals(), 0, "拉取无载荷时不得产出信号");
    session.stop().await;
}

#[test]
fn trace_run_id_advances_with_strategy_round() {
    let session = ReflexSession::new("agent-1");
    let base = session.session_id().to_string();
    assert_eq!(
        session.trace_run_id(),
        format!("{}_1", base),
        "首个策略周期为 1"
    );

    let handle = session.strategy_round();
    handle.fetch_add(1, Ordering::Relaxed);
    assert_eq!(
        session.trace_run_id(),
        format!("{}_2", base),
        "大脑改完策略后换 run_id"
    );

    // 两个句柄指向同一计数：executor 与 session 观察到一致轮次
    assert_eq!(handle.load(Ordering::Relaxed), 2);
}
