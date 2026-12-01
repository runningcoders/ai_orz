use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use common::error::Result;

use super::{ReflexExecutor, ReflexSession, ReflexTick};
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

    let mut rx = channel.rx.take().expect("receiver exists before start");
    for i in 0..3 {
        let got = rx.recv().await.expect("signal in channel");
        assert_eq!(got.payload, serde_json::json!(i));
    }

    drop(rx);
    drop(channel);
    assert!(
        !tx.publish(SensorSignal::new(
            "manual",
            "probe",
            serde_json::Value::Null
        ))
        .await
    );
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
