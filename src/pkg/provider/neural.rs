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
//!
//! **超时归属（空闲判定单点）**：stream 模式下「相邻 chunk 空闲」只在本文件
//! `consume_think_stream_with` 一处判定（`idle_timeout` 包住 `stream.next()`）。
//! 中枢层不做空闲判定 —— 它量的是「上层收到多少信号」，而 content / reasoning 均空
//! 的 tool_call arguments 分片不会产生信号（`emit_delta` 直接 drop），拿它计时会误杀。
//! non_stream 分支无空闲判定，唯一上限是 `send_chat_request` 的 HTTP 总时长
//! （`LLM_STREAM_TOTAL_TIMEOUT` = 600s）+ 控制端取消竞速。

use super::openai::{
    StreamAccumulator, StreamEnd, consume_think_stream_with, finish_think_result,
    parse_non_stream_response, send_chat_request, tool_call_ready,
};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::http::presets;
use crate::pkg::neuro::{
    NeuralControlRx, NeuralExecutor, NeuralFailure, NeuralSignal, NeuralSignalTx, SignalKind,
    TimeoutInfo, TimeoutSource, accept_start,
};
use common::enums::ModelAccessMode;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// 通过神经通路执行一轮 Chat Completions 模型调用
///
/// 不接上层业务：调用方自行创建中枢、订阅信号并驱动执行端。
/// 上层未发 `Start` 就取消（或控制端已关闭）时直接回填 `Failed(Cancelled)`。
/// 空闲阈值取协议层预设 [`presets::LLM_STREAM_IDLE_TIMEOUT`]。
pub async fn call_chat_completions_channel(
    ctx: RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    executor: NeuralExecutor,
) {
    call_chat_completions_channel_with_idle(
        ctx,
        client,
        provider,
        executor,
        presets::LLM_STREAM_IDLE_TIMEOUT,
    )
    .await;
}

/// 同 [`call_chat_completions_channel`]，但显式指定流空闲阈值（测试缩放用，生产不传）
pub(crate) async fn call_chat_completions_channel_with_idle(
    ctx: RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    executor: NeuralExecutor,
    idle_timeout: Duration,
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
    let (resp, access_mode, request_chars) = tokio::select! {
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

    // 最后一条已发出的非终态信号（超时现场用）：accept_start 已发 Started
    let mut last_signal = Some(SignalKind::Started);
    let end = match access_mode {
        ModelAccessMode::Stream => {
            let mut ready = HashSet::new();
            consume_think_stream_with(
                resp.bytes_stream(),
                idle_timeout,
                Some(&mut control_rx),
                &mut |acc, content, reasoning| {
                    if let Some(kind) =
                        on_think_chunk(&signal_tx, acc, content, reasoning, &mut ready)
                    {
                        last_signal = Some(kind);
                    }
                },
            )
            .await
        }
        // non_stream：无空闲判定（不按 idle 计时），兜底是 send_chat_request 的
        // HTTP 总时长 600s（LLM_STREAM_TOTAL_TIMEOUT）+ 下方控制端取消竞速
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
    finish_channel(
        &ctx,
        provider,
        &signal_tx,
        &mut control_rx,
        end,
        last_signal,
        request_chars,
    );
}

/// 逐 chunk 回填展示增量与已闭合的工具调用意图；返回本 chunk 实际发出的最后一种信号
fn on_think_chunk(
    sink: &NeuralSignalTx,
    acc: &StreamAccumulator,
    content: String,
    reasoning: String,
    ready: &mut HashSet<usize>,
) -> Option<SignalKind> {
    let mut last = None;
    if !content.is_empty() || !reasoning.is_empty() {
        sink.emit_delta(content, reasoning);
        last = Some(SignalKind::Delta);
    }
    // 无 index 的 tool_call delta 可能触发槽位重排，保守跳过提前发；
    // 终态 Completed 仍携带完整 tool_calls，不丢业务结果。
    if acc.saw_index_less_tool_call {
        return last;
    }
    for (&index, tc) in &acc.tool_calls {
        if ready.contains(&index) {
            continue;
        }
        let Some(call) = tool_call_ready(&tc.id, &tc.name, &tc.arguments) else {
            continue;
        };
        ready.insert(index);
        sink.emit_stage(NeuralSignal::ToolCallReady(call));
        last = Some(SignalKind::ToolCall);
    }
    last
}

/// 统一收尾：先关控制端，再回填恰好一个终态
fn finish_channel(
    ctx: &RequestContext,
    provider: &ModelProviderPo,
    signal_tx: &NeuralSignalTx,
    control_rx: &mut NeuralControlRx,
    end: StreamEnd,
    last_signal: Option<SignalKind>,
    request_chars: usize,
) {
    let signal = match end {
        StreamEnd::Done(acc) => {
            let result = finish_think_result(ctx, acc, Vec::new());
            crate::pkg::tokens::calibrate_from_response(request_chars, result.usage().input_tokens);
            NeuralSignal::Completed(result)
        }
        StreamEnd::Cancelled => NeuralSignal::Failed(NeuralFailure::Cancelled),
        StreamEnd::Timeout(idle) => {
            let info = TimeoutInfo {
                idle,
                source: TimeoutSource::Protocol,
                last_signal,
                provider_id: Some(provider.id.clone()),
                model: Some(provider.model_name.clone()),
            };
            log_warn!(
                ctx,
                "cortex_neural_timeout",
                "neural path idle timeout: source={}, idle_ms={}, last_signal={}, provider_id={}, model={}",
                info.source.as_str(),
                info.idle.as_millis(),
                info.last_signal.map(SignalKind::as_str).unwrap_or("无"),
                provider.id,
                provider.model_name
            );
            NeuralSignal::Failed(NeuralFailure::Timeout(info))
        }
        StreamEnd::Failed(e) => NeuralSignal::Failed(NeuralFailure::Error(Arc::new(e))),
    };
    control_rx.close();
    signal_tx.emit_terminal(signal);
}

#[cfg(test)]
#[path = "neural_tests.rs"]
mod tests;
