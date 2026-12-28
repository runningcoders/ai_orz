//! 神经通路协议执行器：通过 [`NeuralExecutor`] 完成模型输入输出传输
//!
//! 上层创建 [`NeuralCenter`] 并订阅信号，把执行端交给本函数；
//! 本函数从通路读取 `Start`，发出一次 HTTP 请求，逐 SSE chunk 回填 `Delta` /
//! `ToolCallReady`，末尾回填 `Completed` 或 `Failed`。
//! 与 `call_chat_completions` 共用请求构建、SSE 解析、终止校验与结果装配，
//! 只有消费路径不同（一条实现，两种协议）。
//!
//! 取消覆盖整个调用生命周期：`Start` 之前的取消、等待响应头期间、流式读取期间
//! 与非流式解析期间都能及时中断，并回填 `Failed(Cancelled)`。

use super::openai::{
    StreamAccumulator, StreamEnd, consume_think_stream_with, finish_think_result,
    parse_non_stream_response, send_chat_request,
};
use crate::models::cortex_types::ToolCallRequest;
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::http::presets;
use crate::pkg::neuro::{
    NeuralControlRx, NeuralExecutor, NeuralFailure, NeuralSignal, NeuralSignalTx, accept_start,
};
use common::enums::ModelAccessMode;
use std::collections::HashSet;
use std::sync::Arc;

/// 通过神经通路执行一轮 Chat Completions 模型调用
///
/// 不接上层业务：调用方自行创建中枢、订阅信号并驱动执行端。
/// 上层未发 `Start` 就取消（或控制端已关闭）时直接回填 `Failed(Cancelled)`。
pub async fn call_chat_completions_channel(
    ctx: RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    executor: NeuralExecutor,
) {
    let Some((start, mut control_rx, signal_tx)) = accept_start(executor).await else {
        return;
    };

    // 等待响应头期间也要响应取消，否则首字节慢的模型会把取消挂到总超时
    let send = send_chat_request(
        &ctx,
        client,
        provider,
        &start.messages,
        &start.tools,
        &start.options,
    );
    tokio::pin!(send);
    let (resp, access_mode) = tokio::select! {
        biased;
        _ = control_rx.recv() => {
            signal_tx.emit_terminal(NeuralSignal::Failed(NeuralFailure::Cancelled));
            return;
        }
        result = &mut send => match result {
            Ok(value) => value,
            Err(e) => {
                signal_tx.emit_terminal(NeuralSignal::Failed(NeuralFailure::Error(Arc::new(e))));
                return;
            }
        },
    };

    let end = match access_mode {
        ModelAccessMode::Stream => {
            let mut ready = HashSet::new();
            consume_think_stream_with(
                resp.bytes_stream(),
                presets::LLM_STREAM_IDLE_TIMEOUT,
                Some(&mut control_rx),
                &mut |acc, content, reasoning| {
                    on_think_chunk(&signal_tx, acc, content, reasoning, &mut ready);
                },
            )
            .await
        }
        ModelAccessMode::NonStream => {
            let parse = parse_non_stream_response(resp);
            tokio::pin!(parse);
            tokio::select! {
                biased;
                _ = control_rx.recv() => StreamEnd::Cancelled,
                result = &mut parse => match result {
                    Ok(acc) => StreamEnd::Done(acc),
                    Err(e) => StreamEnd::Failed(e),
                },
            }
        }
    };
    finish_channel(&ctx, &signal_tx, &mut control_rx, end);
}

/// 逐 chunk 回填展示增量与已闭合的工具调用意图
fn on_think_chunk(
    sink: &NeuralSignalTx,
    acc: &StreamAccumulator,
    content: String,
    reasoning: String,
    ready: &mut HashSet<usize>,
) {
    sink.emit_delta(content, reasoning);
    // 无 index 的 tool_call delta 可能触发槽位重排，保守跳过提前发；
    // 终态 Completed 仍携带完整 tool_calls，不丢业务结果。
    if acc.saw_index_less_tool_call {
        return;
    }
    for (&index, tc) in &acc.tool_calls {
        if ready.contains(&index) || tc.id.is_empty() || tc.name.is_empty() {
            continue;
        }
        let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&tc.arguments) else {
            continue;
        };
        ready.insert(index);
        sink.emit_stage(NeuralSignal::ToolCallReady(ToolCallRequest {
            id: tc.id.clone(),
            name: tc.name.clone(),
            arguments,
        }));
    }
}

/// 统一收尾：先关控制端，再回填恰好一个终态
fn finish_channel(
    ctx: &RequestContext,
    signal_tx: &NeuralSignalTx,
    control_rx: &mut NeuralControlRx,
    end: StreamEnd,
) {
    let signal = match end {
        StreamEnd::Done(acc) => NeuralSignal::Completed(finish_think_result(ctx, acc, Vec::new())),
        StreamEnd::Cancelled => NeuralSignal::Failed(NeuralFailure::Cancelled),
        StreamEnd::Timeout => NeuralSignal::Failed(NeuralFailure::Timeout),
        StreamEnd::Failed(e) => NeuralSignal::Failed(NeuralFailure::Error(Arc::new(e))),
    };
    control_rx.close();
    signal_tx.emit_terminal(signal);
}

#[cfg(test)]
#[path = "neural_tests.rs"]
mod tests;
