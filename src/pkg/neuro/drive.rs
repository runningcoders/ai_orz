//! 聚合调用驱动助手：把「一次性请求 → 一次性结果」的旧协议桥接到神经通路
//!
//! 供暂不具备逐 chunk 流式能力的实现（Responses 兼容态、测试替身、视觉降级等）
//! 复用同一套契约：读取 `Start` → 回填 `Started` → 与取消信号竞速 → 回填终态。
//! 避免每处各写一遍、在 `Started` / `Cancel` 语义上出现漂移。

use super::NeuralExecutor;
use super::path::{NeuralControlRx, NeuralSignalTx};
use super::signal::{NeuralControl, NeuralFailure, NeuralSignal};
use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
use common::error::Result;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

/// [`NeuralControl::Start`] 的载荷
pub struct StartPayload {
    /// 完整多轮消息历史
    pub messages: Vec<ChatMessage>,
    /// 工具描述
    pub tools: Vec<ToolDescriptor>,
    /// 本次调用参数
    pub options: ModelCallOptions,
}

/// 等待并解构 `Start`；未发 `Start` 就取消/断开时回填 `Failed(Cancelled)` 并返回 `None`
pub async fn accept_start(
    executor: NeuralExecutor,
) -> Option<(StartPayload, NeuralControlRx, NeuralSignalTx)> {
    let (mut control_rx, signal_tx) = executor.into_parts();
    let control = control_rx.recv().await;
    let Some(NeuralControl::Start {
        messages,
        tools,
        options,
    }) = control
    else {
        signal_tx.emit_terminal(NeuralSignal::Failed(NeuralFailure::Cancelled));
        return None;
    };
    signal_tx.emit_stage(NeuralSignal::Started { at: Instant::now() });
    Some((
        StartPayload {
            messages,
            tools,
            options,
        },
        control_rx,
        signal_tx,
    ))
}

/// 聚合调用收尾：与取消信号竞速，结果映射为 `Completed` / `Failed(Error)`；
/// 上层取消时放弃在飞 future 并回填 `Failed(Cancelled)`
pub async fn complete_unary<F>(mut control_rx: NeuralControlRx, signal_tx: NeuralSignalTx, fut: F)
where
    F: Future<Output = Result<ThinkResult>>,
{
    tokio::pin!(fut);
    let signal = tokio::select! {
        biased;
        _ = control_rx.recv() => NeuralSignal::Failed(NeuralFailure::Cancelled),
        result = &mut fut => match result {
            Ok(result) => NeuralSignal::Completed(result),
            Err(e) => NeuralSignal::Failed(NeuralFailure::Error(Arc::new(e))),
        },
    };
    control_rx.close();
    signal_tx.emit_terminal(signal);
}
