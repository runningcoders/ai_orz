use super::*;
use crate::models::cortex_types::{ThinkResult, TokenUsage};
use std::time::Duration;

fn completed() -> ThinkResult {
    ThinkResult::Final {
        content: "ok".into(),
        usage: TokenUsage::default(),
        reasoning_items: Vec::new(),
    }
}

#[tokio::test]
async fn center_broadcasts_to_multiple_subscribers_and_returns_result() {
    let (mut center, mut executor) = NeuralCenter::new();
    let mut all_rx = center.subscribe(&[]);
    let mut tool_rx = center.subscribe(&[SignalKind::ToolCall]);
    let worker = tokio::spawn(async move {
        executor.emit(NeuralSignal::Delta {
            content: "hello".into(),
            reasoning_content: String::new(),
        });
        executor.emit(NeuralSignal::Completed(completed()));
    });
    let result = center.run().await.expect("completed");
    worker.await.unwrap();

    assert!(result.is_final());
    assert_eq!(all_rx.recv().await.unwrap().kind(), SignalKind::Delta);
    assert!(matches!(
        all_rx.recv().await,
        Some(NeuralSignal::Completed(_))
    ));
    assert!(tool_rx.recv().await.is_none());
}

#[tokio::test]
async fn cancel_propagates_through_executor_to_subscribers() {
    let (mut center, mut executor) = NeuralCenter::new();
    let mut rx = center.subscribe(&[]);
    let cancel_tx = center.control_sender();
    let runner = tokio::spawn(async move { center.run().await });
    let worker = tokio::spawn(async move {
        let Some(NeuralControl::Cancel) = executor.recv_control().await else {
            return;
        };
        executor.emit(NeuralSignal::Failed(NeuralFailure::Cancelled));
    });

    cancel_tx.send(NeuralControl::Cancel).await.unwrap();
    let result = runner.await.unwrap();
    worker.await.unwrap();
    assert!(matches!(result, Err(NeuralFailure::Cancelled)));
    assert!(matches!(
        rx.recv().await,
        Some(NeuralSignal::Failed(NeuralFailure::Cancelled))
    ));
}

/// 中枢不做空闲判定：长时间无信号（远超原 60s 档的示意量级）也不会被杀，
/// 只要执行端最终回填终态就正常收敛 —— 空闲判定已收归协议层单点（见 center.rs 模块注释）。
#[tokio::test]
async fn center_waits_without_idle_until_terminal() {
    let (mut center, mut executor) = NeuralCenter::new();
    let mut rx = center.subscribe(&[]);
    let worker = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        executor.emit(NeuralSignal::Completed(completed()));
    });
    let result = tokio::time::timeout(Duration::from_secs(2), center.run())
        .await
        .expect("中枢不应自行超时")
        .expect("应正常完成");
    worker.await.unwrap();
    assert!(result.is_final());
    assert!(matches!(rx.recv().await, Some(NeuralSignal::Completed(_))));
}

#[tokio::test]
async fn executor_early_close_broadcasts_truncated() {
    let (mut center, executor) = NeuralCenter::new();
    let mut rx = center.subscribe(&[]);
    drop(executor);
    let result = center.run().await;
    assert!(matches!(result, Err(NeuralFailure::Truncated(_))));
    assert!(matches!(
        rx.recv().await,
        Some(NeuralSignal::Failed(NeuralFailure::Truncated(_)))
    ));
}

#[tokio::test]
async fn slow_or_broken_subscriber_never_blocks_center_pump() {
    let (mut center, mut executor) = NeuralCenter::with_capacity(4);
    // 容量 1 的坏订阅者：第二个 Started 会触发其熔断，但绝不能阻塞中枢
    let mut fused = center.subscribe_with_capacity(&[], 1);
    let mut healthy = center.subscribe(&[]);

    executor.emit(NeuralSignal::Started {
        at: std::time::Instant::now(),
    });
    executor.emit(NeuralSignal::Started {
        at: std::time::Instant::now(),
    });
    executor.emit(NeuralSignal::Delta {
        content: "hi".into(),
        reasoning_content: String::new(),
    });
    executor.emit(NeuralSignal::Completed(completed()));

    // 订阅者完全不读也能完成；证明中枢不被慢订阅者反压
    let result = tokio::time::timeout(Duration::from_secs(1), center.run())
        .await
        .expect("中枢被慢订阅者拖住")
        .expect("应正常完成");
    assert!(result.is_final());

    assert!(fused.is_overflowed());
    assert_eq!(fused.try_recv().unwrap().kind(), SignalKind::Started);
    assert!(fused.try_recv().is_none());

    assert_eq!(healthy.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(healthy.try_recv().unwrap().kind(), SignalKind::Started);
    assert_eq!(healthy.try_recv().unwrap().kind(), SignalKind::Delta);
    assert_eq!(healthy.try_recv().unwrap().kind(), SignalKind::Completed);
}
