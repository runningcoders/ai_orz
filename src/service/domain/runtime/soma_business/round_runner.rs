//! 慢通路共享轮次内核：一次流式模型调用 + 轮次动作投影 + 工具调用消息回填
//!
//! 常规思考、沉睡沉淀、反射旁路大脑三条慢通路共用同一份轮次语义：
//! - 调 [`ThinkBrain::stream`]，流式增量经中枢 `ThinkDelta` 动作实时投出；
//! - 终态经 `ThinkRound` 动作投影（轨迹 / 运行态 / AOP 监控同口径）；
//! - 工具调用轮把推理项与助手消息回填到对话，再把工具调用清单交给会话，
//!   由会话通过中枢 `ToolPort` 派发并等待回执；
//! - 最终答复轮回填助手正文，由会话决定交付方式（回复 / 结果 / 归档）。

use crate::models::cortex_types::{
    ChatMessage, ModelCallOptions, ThinkResult, TokenUsage, ToolCallRequest, ToolDescriptor,
};
use crate::service::domain::runtime::soma::{CancelToken, RunContext, SomaRun};
use crate::service::domain::runtime::soma_business::{
    OrganismAction, OrganismSignal, ThinkBrain, ThinkError, ThinkRequest, ThinkStreamEvent,
};
use common::error::Result;

/// 一轮模型调用的走向
pub(crate) enum RoundTurn {
    /// 最终答复（正文已回填对话）
    Final { content: String },
    /// 需要派发的工具调用（助手消息已回填对话，等待会话派发并收集回执）
    ToolCalls { tool_calls: Vec<ToolCallRequest> },
    /// 被取消
    Cancelled,
    /// 模型调用失败
    Failed(String),
}

/// 一轮调用的结果 + 用量
pub(crate) struct RoundStep {
    pub turn: RoundTurn,
    /// 本轮输入 token（上下文溢出判定口径）
    pub input_tokens: u64,
    /// 本轮流式通道已「就绪即派」出去的工具调用（按 `id` 去重，供会话终态对账）
    ///
    /// 只有开启 `early_dispatch` 的通路（Think 会话）才可能非空；无就绪事件时恒为空。
    pub early_dispatched: Vec<ToolCallRequest>,
    /// 本轮失败是否属于「瞬时、可在同一轮内重试」分类（见 [`ThinkError`]）
    ///
    /// 仅 `Err(ThinkError::Transient(_))` 时为 `true`；`Cancelled` / `Failed` 恒 `false`。
    pub retryable: bool,
    /// 本轮流式通道是否已产生过**用户可见 / 已派出**的输出
    ///
    /// 判据两项，任一为真即 `true`：
    /// 1. 已回过非空正文增量（`saw_content_delta`）或 `ThinkDelta` 已投出；
    /// 2. 已「就绪即派」过工具调用（`early_dispatched` 非空）。
    ///
    /// **推理（reasoning）增量不计入**：它不进用户可见面（口器官只读 content、
    /// 投影只吸收 no-op、前端不消费），不构成幂等障碍；事故主形态（responses 流
    /// 先吐 `response.reasoning_summary_text.delta` 再中途 EOF）必须仍可重试。
    ///
    /// 重试门槛：`retryable && !streamed` —— 已吐字或已派工具后不重试，
    /// 避免重复投递可见文本 / 重复派同一 `tool_call_id`（判据 R3）。
    pub streamed: bool,
}

/// 执行一轮流式模型调用
///
/// `round` 是本 Run 内 0 基轮次编号（用于轮次投影）。若取消令牌已翻位，直接返回
/// [`RoundTurn::Cancelled`]；调用期间被取消同样归为取消，不再产出色块副作用之外的
/// 轮次动作。
///
/// `early_dispatch`：是否开启「工具调用就绪即派」——流式回调收到
/// [`ThinkStreamEvent::ToolCallReady`] 时立刻 `emit_signal(ToolCall)`（不等整轮
/// 模型调用返回）。**只给持有 `awaiting` 表并做终态对账的通路开启**（Think 会话）：
/// 其余慢通路（settle / reflex_brain）自有派发时机，开了会二次派发同一 `call_id`。
/// 关闭时行为与未引入该能力前逐字节一致。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_round(
    brain: &dyn ThinkBrain,
    options: &ModelCallOptions,
    tools: Vec<ToolDescriptor>,
    cx: &RunContext<OrganismSignal, OrganismAction>,
    run: &SomaRun,
    messages: &mut Vec<ChatMessage>,
    round: usize,
    cancel: &CancelToken,
    early_dispatch: bool,
) -> Result<RoundStep> {
    if cancel.is_cancelled() {
        return Ok(RoundStep {
            turn: RoundTurn::Cancelled,
            input_tokens: 0,
            early_dispatched: Vec::new(),
            retryable: false,
            streamed: false,
        });
    }
    let request = ThinkRequest {
        messages: messages.clone(),
        tools,
        options: options.clone(),
    };
    let reasoning_acc = std::sync::Mutex::new(String::new());
    // 本轮流式通道是否回过「正文」增量：终态正文兜底的唯一判据
    // （不看 provider / api_flavor——任何只发终态、不发增量的通道都要被兜住）
    let saw_content_delta = std::sync::atomic::AtomicBool::new(false);
    // 本轮已「就绪即派」出去的工具调用（按 id 去重）
    let early_acc = std::sync::Mutex::new(Vec::<ToolCallRequest>::new());
    let round_started = std::time::Instant::now();
    let result = {
        let on_event = |event: ThinkStreamEvent| match event {
            ThinkStreamEvent::Delta(delta) => {
                if !delta.reasoning.is_empty()
                    && let Ok(mut acc) = reasoning_acc.lock()
                {
                    acc.push_str(&delta.reasoning);
                }
                if !delta.content.is_empty() {
                    saw_content_delta.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let action = OrganismAction::ThinkDelta {
                    content: delta.content,
                    reasoning: delta.reasoning,
                };
                if let Err(e) = cx.emit_action(action) {
                    crate::log_warn!(&run.ctx, "soma.think", error = %e, "思考增量投递失败");
                }
            }
            ThinkStreamEvent::ToolCallReady(call) => {
                // 取消后不再派新调用（PR #50 口径：已派的不杀进程，未派的不再派）
                if !early_dispatch || cancel.is_cancelled() || call.id.is_empty() {
                    return;
                }
                let Ok(mut acc) = early_acc.lock() else {
                    return;
                };
                if acc.iter().any(|seen| seen.id == call.id) {
                    return;
                }
                let signal = OrganismSignal::tool_call(
                    call.id.clone(),
                    call.name.clone(),
                    call.arguments.clone(),
                );
                if let Err(e) = cx.emit_signal(signal) {
                    crate::log_warn!(
                        &run.ctx,
                        "soma.think",
                        call_id = %call.id,
                        tool = %call.name,
                        error = %e,
                        "工具调用就绪即派信号投递失败"
                    );
                    return;
                }
                acc.push(call);
            }
        };
        brain.stream(run, request, &on_event, cancel.clone()).await
    };
    let early_dispatched = match early_acc.into_inner() {
        Ok(calls) => calls,
        Err(poisoned) => poisoned.into_inner(),
    };
    let saw_content_delta = saw_content_delta.load(std::sync::atomic::Ordering::Relaxed);
    if cancel.is_cancelled() {
        return Ok(RoundStep {
            turn: RoundTurn::Cancelled,
            input_tokens: 0,
            early_dispatched,
            retryable: false,
            streamed: true,
        });
    }
    let streamed_reasoning = match reasoning_acc.into_inner() {
        Ok(text) => text,
        Err(poisoned) => poisoned.into_inner(),
    };
    let reasoning = match &result {
        Ok(result) => {
            let summaries = reasoning_summaries(result);
            if summaries.is_empty() {
                streamed_reasoning
            } else {
                summaries.join("\n")
            }
        }
        Err(_) => streamed_reasoning,
    };
    let thinking_intensity = options.thinking_intensity.map(|v| v.score());
    let duration_ms = round_started.elapsed().as_millis() as u64;
    // 本轮是否已产生用户可见 / 已派出输出：任一为真 ⇒ 不可重试（判据 R3；
    // 推理增量不入此判据——它不进用户可见面，见字段注释）
    let streamed = saw_content_delta || !early_dispatched.is_empty();
    let usage = match &result {
        Ok(ok) => ok.usage().clone(),
        Err(_) => TokenUsage::default(),
    };
    let input_tokens = usage.input_tokens;
    match result {
        Err(ThinkError::Cancelled) => Ok(RoundStep {
            turn: RoundTurn::Cancelled,
            input_tokens: 0,
            early_dispatched,
            retryable: false,
            streamed,
        }),
        Err(ThinkError::Failed(reason)) => Ok(RoundStep {
            turn: RoundTurn::Failed(reason),
            input_tokens: 0,
            early_dispatched,
            retryable: false,
            streamed,
        }),
        Err(ThinkError::Transient(reason)) => Ok(RoundStep {
            turn: RoundTurn::Failed(reason),
            input_tokens: 0,
            early_dispatched,
            retryable: true,
            streamed,
        }),
        Ok(ThinkResult::Final { content, .. }) => {
            // 终态正文兜底：本轮流式一条正文增量都没回过 ⇒ 把 Final 全文补成一条
            // ThinkDelta（在轮次投影 / VoiceSpeechEnd 之前），让语音下行口器官能切句
            // 合成。已有增量就不补（否则整段读两遍）；非语音 Run 不补（文本对话
            // ThinkDelta 行为不变）。
            emit_fallback_delta(cx, run, &content, saw_content_delta)?;
            emit_round(
                cx,
                round,
                reasoning,
                &content,
                thinking_intensity,
                0,
                usage,
                duration_ms,
            )?;
            push_assistant(messages, &content);
            Ok(RoundStep {
                turn: RoundTurn::Final { content },
                input_tokens,
                early_dispatched,
                retryable: false,
                streamed,
            })
        }
        Ok(ThinkResult::ToolCall {
            content,
            tool_calls,
            reasoning_items,
            ..
        }) => {
            let round_content = content.clone().unwrap_or_default();
            // 工具调用轮同判据：前导正文没流过增量也要补（与流式通道口径一致：
            // 正文一旦产生就会被语音念出来）；content 为空不补。
            emit_fallback_delta(cx, run, &round_content, saw_content_delta)?;
            let tool_call_count = tool_calls.len();
            emit_round(
                cx,
                round,
                reasoning,
                &round_content,
                thinking_intensity,
                tool_call_count,
                usage,
                duration_ms,
            )?;
            if tool_calls.is_empty() {
                push_assistant(messages, &round_content);
                return Ok(RoundStep {
                    turn: RoundTurn::Final {
                        content: round_content,
                    },
                    input_tokens,
                    early_dispatched,
                    retryable: false,
                    streamed,
                });
            }
            // Responses 协议：推理项必须原样回传下一轮，顺序在助手消息之前
            for item in reasoning_items {
                messages.push(ChatMessage::reasoning(item));
            }
            messages.push(ChatMessage::Assistant {
                content: content.filter(|c| !c.trim().is_empty()),
                tool_calls: Some(tool_calls.clone()),
            });
            Ok(RoundStep {
                turn: RoundTurn::ToolCalls { tool_calls },
                input_tokens,
                early_dispatched,
                retryable: false,
                streamed,
            })
        }
    }
}

/// 最终答复正文回填对话（空正文不落一条空助手消息）
fn push_assistant(messages: &mut Vec<ChatMessage>, content: &str) {
    if !content.trim().is_empty() {
        messages.push(ChatMessage::assistant(content));
    }
}

/// 终态正文兜底：语音 Run 在本轮没收到过任何正文增量 ⇒ 把终态正文补成一条
/// [`OrganismAction::ThinkDelta`]
///
/// 判据只有两项，**不含 provider / api_flavor 分支**：
/// 1. `run.voice_id.is_some()`（语音 Run 才补——文本对话的 ThinkDelta 行为不变）；
/// 2. `saw_content_delta == false`（本轮没见过非空 `content` 的增量——已流过就
///    不补，否则整段读两遍）。
///
/// 空正文（`trim()` 后为空）不补：没有可念的话，补一条空 delta 只会让口器官
/// 建一个空 turn。
fn emit_fallback_delta(
    cx: &RunContext<OrganismSignal, OrganismAction>,
    run: &SomaRun,
    content: &str,
    saw_content_delta: bool,
) -> Result<()> {
    if run.voice_id.is_none() || saw_content_delta || content.trim().is_empty() {
        return Ok(());
    }
    cx.emit_action(OrganismAction::ThinkDelta {
        content: content.to_string(),
        reasoning: String::new(),
    })
}

/// 发出一条轮次级思考输出动作（投影效应器据此发布 AOP 事件）
#[allow(clippy::too_many_arguments)]
fn emit_round(
    cx: &RunContext<OrganismSignal, OrganismAction>,
    round: usize,
    reasoning: String,
    content: &str,
    thinking_intensity: Option<u8>,
    tool_call_count: usize,
    usage: TokenUsage,
    duration_ms: u64,
) -> Result<()> {
    cx.emit_action(OrganismAction::ThinkRound {
        round,
        reasoning,
        content: content.to_string(),
        thinking_intensity,
        tool_call_count,
        usage,
        duration_ms,
    })
}

/// 提取模型返回的可读推理摘要（`encrypted_content` 绝不进入投影/轨迹）
fn reasoning_summaries(result: &ThinkResult) -> Vec<String> {
    result
        .reasoning_items()
        .iter()
        .flat_map(|item| item.summary.iter())
        .filter(|summary| !summary.is_empty())
        .cloned()
        .collect()
}
