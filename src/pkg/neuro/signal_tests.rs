use super::*;
use crate::models::cortex_types::TokenUsage;

fn final_result() -> ThinkResult {
    ThinkResult::Final {
        content: "ok".to_string(),
        usage: TokenUsage::default(),
        reasoning_items: Vec::new(),
    }
}

#[test]
fn signal_kind_and_terminal_flags() {
    assert_eq!(
        NeuralSignal::Started { at: Instant::now() }.kind(),
        SignalKind::Started
    );
    assert_eq!(
        NeuralSignal::Delta {
            content: "a".into(),
            reasoning_content: String::new(),
        }
        .kind(),
        SignalKind::Delta
    );
    assert_eq!(
        NeuralSignal::ToolCallReady(ToolCallRequest {
            id: "c1".into(),
            name: "tool".into(),
            arguments: serde_json::json!({}),
        })
        .kind(),
        SignalKind::ToolCall
    );
    let done = NeuralSignal::Completed(final_result());
    assert_eq!(done.kind(), SignalKind::Completed);
    assert!(done.is_terminal());
    assert!(!done.is_droppable());
    let failed = NeuralSignal::Failed(NeuralFailure::Cancelled);
    assert_eq!(failed.kind(), SignalKind::Failed);
    assert!(failed.is_terminal());
    assert!(NeuralFailure::Cancelled.to_string().contains("取消"));
}

#[test]
fn delta_is_droppable_but_stage_events_are_not() {
    let delta = NeuralSignal::Delta {
        content: "x".into(),
        reasoning_content: String::new(),
    };
    assert!(delta.is_droppable());
    assert!(!SignalKind::Delta.is_terminal());
    assert!(SignalKind::Completed.is_terminal());
    assert!(SignalKind::Failed.is_terminal());
}

#[test]
fn timeout_display_keeps_keyword_and_carries_scene() {
    use std::time::Duration;

    let info = TimeoutInfo {
        idle: Duration::from_millis(120_000),
        source: TimeoutSource::Protocol,
        last_signal: Some(SignalKind::Delta),
        provider_id: Some("prov_1".into()),
        model: Some("gpt-4o".into()),
    };
    let failure = NeuralFailure::Timeout(info);
    let display = failure.to_string();
    // 用户可见文案必须仍含「神经通路超时」关键词
    assert!(display.contains("神经通路超时"), "display: {display}");
    assert!(display.contains("协议层"), "display: {display}");
    assert!(display.contains("120000ms"), "display: {display}");
    assert!(display.contains("Delta"), "display: {display}");
    assert!(display.contains("prov_1"), "display: {display}");
    assert!(display.contains("gpt-4o"), "display: {display}");

    // 未知字段降级为占位而非 panic
    let sparse = TimeoutInfo {
        idle: Duration::from_millis(1),
        source: TimeoutSource::Center,
        last_signal: None,
        provider_id: None,
        model: None,
    };
    let text = NeuralFailure::Timeout(sparse).to_string();
    assert!(text.contains("中枢侧"), "text: {text}");
    assert!(text.contains("最后信号：无"), "text: {text}");
    assert!(text.contains("未知"), "text: {text}");
}

#[test]
fn signal_kind_as_str_is_stable() {
    assert_eq!(SignalKind::Started.as_str(), "Started");
    assert_eq!(SignalKind::Delta.as_str(), "Delta");
    assert_eq!(SignalKind::ToolCall.as_str(), "ToolCall");
    assert_eq!(SignalKind::Completed.as_str(), "Completed");
    assert_eq!(SignalKind::Failed.as_str(), "Failed");
}
