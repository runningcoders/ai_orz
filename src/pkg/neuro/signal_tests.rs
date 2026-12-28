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
