use super::*;
use crate::models::cortex_types::{ThinkResult, TokenUsage};
use std::time::Instant;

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

#[tokio::test]
async fn dispatch_by_kind_and_all() {
    let mut router = NeuralRouter::new();
    let mut rx_delta = router.subscribe(&[SignalKind::Delta]);
    let mut rx_all = router.subscribe(&[]);
    assert_eq!(router.subscriber_count(), 2);

    router.dispatch(delta("x"));
    router.dispatch(NeuralSignal::Started { at: Instant::now() });
    router.dispatch(completed());
    assert_eq!(router.subscriber_count(), 0);

    assert_eq!(rx_delta.recv().await.unwrap().kind(), SignalKind::Delta);
    assert!(rx_delta.recv().await.is_none());
    assert_eq!(rx_all.recv().await.unwrap().kind(), SignalKind::Delta);
    assert_eq!(rx_all.recv().await.unwrap().kind(), SignalKind::Started);
    assert!(matches!(
        rx_all.recv().await,
        Some(NeuralSignal::Completed(_))
    ));
    assert!(rx_all.recv().await.is_none());
}

#[test]
fn slow_subscriber_never_blocks_dispatch_and_keeps_all_content() {
    let mut router = NeuralRouter::new();
    // 故意不读：分发必须同步返回，不能被慢订阅者拖住
    let mut slow = router.subscribe(&[]);
    let mut fast = router.subscribe(&[]);

    for i in 0..5000 {
        router.dispatch(delta(&format!("{i},")));
    }
    router.dispatch(NeuralSignal::Started { at: Instant::now() });
    router.dispatch(completed());

    // fast 立刻能读到压缩后的增量与关键信号
    match fast.try_recv() {
        Some(NeuralSignal::Delta { content, .. }) => {
            let expected: String = (0..5000).map(|i| format!("{i},")).collect();
            assert_eq!(content, expected);
        }
        other => panic!("期望合并 Delta，实际 {other:?}"),
    }
    assert_eq!(fast.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(fast.try_recv().unwrap().kind(), SignalKind::Completed);

    // slow 迟到再读：内容同样完整（合并无损），顺序一致
    match slow.try_recv() {
        Some(NeuralSignal::Delta { content, .. }) => {
            let expected: String = (0..5000).map(|i| format!("{i},")).collect();
            assert_eq!(content, expected);
        }
        other => panic!("期望合并 Delta，实际 {other:?}"),
    }
    assert_eq!(slow.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(slow.try_recv().unwrap().kind(), SignalKind::Completed);
}

#[test]
fn closed_subscriber_is_cleaned_without_affecting_others() {
    let mut router = NeuralRouter::new();
    let dead = router.subscribe(&[]);
    let mut live = router.subscribe(&[]);
    drop(dead);

    router.dispatch(completed());
    assert_eq!(router.subscriber_count(), 0);
    assert!(matches!(live.try_recv(), Some(NeuralSignal::Completed(_))));
}

#[test]
fn overflowing_subscriber_is_fused_and_isolated() {
    let mut router = NeuralRouter::new();
    let mut bad = router.subscribe_with_capacity(&[], 1);
    let mut good = router.subscribe(&[]);

    router.dispatch(NeuralSignal::Started { at: Instant::now() });
    router.dispatch(NeuralSignal::Started { at: Instant::now() });
    router.dispatch(completed());

    assert!(bad.is_overflowed());
    assert_eq!(bad.try_recv().unwrap().kind(), SignalKind::Started);
    assert!(bad.try_recv().is_none());

    assert!(!good.is_overflowed());
    assert_eq!(good.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(good.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(good.try_recv().unwrap().kind(), SignalKind::Completed);
}
