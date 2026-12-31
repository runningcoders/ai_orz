use super::super::signal::{NeuralFailure, SignalKind};
use super::*;
use crate::models::cortex_types::{ModelCallOptions, ThinkResult, TokenUsage};
use std::time::Instant;

fn control_start() -> NeuralControl {
    NeuralControl::Start {
        messages: Vec::new(),
        tools: Vec::new(),
        options: ModelCallOptions::default(),
    }
}

fn final_result() -> ThinkResult {
    ThinkResult::Final {
        content: "done".into(),
        usage: TokenUsage::default(),
        reasoning_items: Vec::new(),
    }
}

#[tokio::test]
async fn start_and_signals_flow_in_order() {
    let (mut endpoint, mut executor) = NeuralPath::split();
    endpoint.send_control(control_start()).await.unwrap();
    assert!(matches!(
        executor.recv_control().await,
        Some(NeuralControl::Start { .. })
    ));

    executor.emit(NeuralSignal::Started { at: Instant::now() });
    executor.emit_delta("hi".into(), String::new());
    executor.emit(NeuralSignal::Completed(final_result()));

    assert_eq!(
        endpoint.recv_signal().await.unwrap().kind(),
        SignalKind::Started
    );
    assert_eq!(
        endpoint.recv_signal().await.unwrap().kind(),
        SignalKind::Delta
    );
    assert!(matches!(
        endpoint.recv_signal().await,
        Some(NeuralSignal::Completed(_))
    ));
    assert!(endpoint.recv_signal().await.is_none());
}

#[tokio::test]
async fn terminal_is_exactly_once_and_closes_control() {
    let (mut endpoint, mut executor) = NeuralPath::split();
    executor.emit(NeuralSignal::Completed(final_result()));
    // 终态后一切写入被忽略
    assert!(!executor.emit(NeuralSignal::Failed(NeuralFailure::Cancelled)));
    executor.emit_delta("late".into(), String::new());

    assert!(matches!(
        endpoint.recv_signal().await,
        Some(NeuralSignal::Completed(_))
    ));
    assert!(endpoint.cancel().await.is_err());
    assert!(endpoint.recv_signal().await.is_none());
}

#[tokio::test]
async fn deltas_are_coalesced_without_blocking_writer() {
    let (mut endpoint, mut executor) = NeuralPath::split();
    for i in 0..200 {
        executor.emit_delta(format!("{i},"), String::new());
    }
    executor.emit(NeuralSignal::Completed(final_result()));

    let Some(NeuralSignal::Delta { content, .. }) = endpoint.recv_signal().await else {
        panic!("期望合并 Delta");
    };
    let expected: String = (0..200).map(|i| format!("{i},")).collect();
    assert_eq!(content, expected);
    assert!(matches!(
        endpoint.recv_signal().await,
        Some(NeuralSignal::Completed(_))
    ));
}

#[tokio::test]
async fn stage_overflow_fuses_and_closes_endpoint() {
    let (mut endpoint, mut executor) = NeuralPath::split_with_capacity(1);
    executor.emit(NeuralSignal::Started { at: Instant::now() });
    // 第二个关键信号触发熔断（不阻塞、不拖累）
    executor.emit(NeuralSignal::Started { at: Instant::now() });
    executor.emit(NeuralSignal::Completed(final_result()));

    assert_eq!(
        endpoint.recv_signal().await.unwrap().kind(),
        SignalKind::Started
    );
    assert!(endpoint.recv_signal().await.is_none());
}

#[tokio::test]
async fn drop_endpoint_makes_control_recv_none() {
    let (endpoint, mut executor) = NeuralPath::split();
    drop(endpoint);
    assert!(executor.recv_control().await.is_none());
}
