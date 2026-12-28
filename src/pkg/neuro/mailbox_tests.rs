use super::super::signal::SignalKind;
use super::*;
use crate::models::cortex_types::{ThinkResult, TokenUsage};
use std::time::Duration;

fn started() -> NeuralSignal {
    NeuralSignal::Started {
        at: std::time::Instant::now(),
    }
}

fn delta(text: &str) -> NeuralSignal {
    NeuralSignal::Delta {
        content: text.into(),
        reasoning_content: String::new(),
    }
}

fn completed() -> NeuralSignal {
    NeuralSignal::Completed(ThinkResult::Final {
        content: "ok".into(),
        usage: TokenUsage::default(),
        reasoning_items: Vec::new(),
    })
}

#[test]
fn deltas_coalesce_between_signals_and_keep_order() {
    let (sink, mut source) = channel(8);
    sink.push(delta("a"));
    sink.push(delta("b"));
    sink.push(started());
    sink.push(delta("c"));
    sink.push(delta("d"));
    sink.push(completed());

    match source.try_recv() {
        Some(NeuralSignal::Delta { content, .. }) => assert_eq!(content, "ab"),
        other => panic!("期望合并 Delta(ab)，实际 {other:?}"),
    }
    assert_eq!(source.try_recv().unwrap().kind(), SignalKind::Started);
    match source.try_recv() {
        Some(NeuralSignal::Delta { content, .. }) => assert_eq!(content, "cd"),
        other => panic!("期望合并 Delta(cd)，实际 {other:?}"),
    }
    assert_eq!(source.try_recv().unwrap().kind(), SignalKind::Completed);
    assert!(source.try_recv().is_none());
}

#[test]
fn sustained_delta_flood_never_loses_text() {
    let (sink, mut source) = channel(2);
    for i in 0..2000 {
        assert!(sink.push(delta(&format!("{i},"))));
    }
    // 2000 条合并为一条，内容完整
    let Some(NeuralSignal::Delta { content, .. }) = source.try_recv() else {
        panic!("期望 Delta");
    };
    let expected: String = (0..2000).map(|i| format!("{i},")).collect();
    assert_eq!(content, expected);
    assert_eq!(source.pending_entries(), 0);
}

#[test]
fn stage_overflow_fuses_only_the_slow_mailbox() {
    let (sink, mut source) = channel(2);
    assert!(sink.push(started()));
    assert!(sink.push(started()));
    // 第三个关键信号超出容量：熔断并拒绝
    assert!(!sink.push(started()));
    assert!(source.is_overflowed());
    assert_eq!(source.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(source.try_recv().unwrap().kind(), SignalKind::Started);
    assert!(source.try_recv().is_none());
    // 已关闭：后续包括终态都拒绝
    assert!(!sink.push(completed()));
}

#[test]
fn terminal_is_always_delivered_even_when_capacity_full() {
    let (sink, mut source) = channel(1);
    assert!(sink.push(started()));
    assert!(sink.push(completed()));
    assert!(!source.is_overflowed());
    assert_eq!(source.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(source.try_recv().unwrap().kind(), SignalKind::Completed);
    assert!(source.try_recv().is_none());
    // 终态恰好一次
    assert!(!sink.push(completed()));
    assert!(!sink.push(delta("late")));
}

#[test]
fn producer_drop_closes_after_drain() {
    let (sink, mut source) = channel(4);
    sink.push(delta("first"));
    drop(sink);
    match source.try_recv() {
        Some(NeuralSignal::Delta { content, .. }) => assert_eq!(content, "first"),
        other => panic!("期望 Delta，实际 {other:?}"),
    }
    assert!(source.try_recv().is_none());
}

#[test]
fn consumer_drop_makes_push_reject() {
    let (sink, source) = channel(4);
    drop(source);
    assert!(!sink.push(delta("ignored")));
}

#[tokio::test]
async fn recv_wakes_on_push() {
    let (sink, mut source) = channel(4);
    let waiter = tokio::spawn(async move { source.recv().await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    sink.push(delta("wake"));
    let signal = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("等待唤醒超时")
        .unwrap()
        .expect("收到信号");
    assert_eq!(signal.kind(), SignalKind::Delta);
}
