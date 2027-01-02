//! OpenAI Responses API（`/v1/responses`）CortexDao 实现
//!
//! 与 Chat Completions 的差异**不在传输形态**（两者都支持 stream / non_stream，
//! 由 `config.access_mode` 独立控制），而在 wire 协议本身：
//! - 请求：`messages` → `input` **item 数组**；`tools` 由嵌套 `{function:{...}}`
//!   变为**扁平** `{type,name,description,parameters,strict}`。
//! - 响应：不再是 `choices[0].delta`，而是**语义事件流**
//!   （`response.output_text.delta` / `response.function_call_arguments.delta` /
//!   `response.completed` …）。
//! - 终态：没有 `finish_reason`，改由顶层 `status` + `incomplete_details.reason` 表达。
//!
//! ## 关键设计：终态读 envelope；神经通路逐条回填 Delta 与 ToolCallReady
//!
//! 聚合路径 [`call_responses`] **不逐 delta 累加**：流式只用于空闲超时检测，终态从
//! `response.completed` / `response.incomplete` / `response.failed` / `error` envelope
//! 的 `response.output` 数组解析。收益有三：
//! 1. 流式与非流式**共用同一条解析路径**，消除两份实现逐渐分歧的风险；
//! 2. 不依赖 delta 拼接产出的终态结果——拼接状态机只在早发信号那一侧使用，
//!    且闭合判据与 chat_completions 共用 [`super::openai::tool_call_ready`]；
//! 3. 终态缺失即显式失败，绝不返回半截结果。
//!
//! 神经通路 [`call_responses_channel`] 在此之上**逐条回填**两类非终态信号：
//! - `NeuralSignal::Delta`：`response.output_text.delta` → `content`，
//!   `response.reasoning_summary_text.delta` / `response.reasoning_text.delta` → `reasoning_content`；
//! - `NeuralSignal::ToolCallReady`：`response.output_item.added|done`（function_call item）
//!   起槽 + `response.function_call_arguments.delta|done` 累加，**参数一闭合（id/name 齐备且
//!   arguments 是合法 JSON）即发**——与 chat_completions 同一判据、同一信号、同一下游链路。
//!
//! 两者都**不进终态结果**（终态仍由 [`parse_response_object`] 从 envelope 装配，与聚合路径
//! 逐字段等价）；Delta 服务「边生成边消费正文」的上层（语音下行口器官、流式 UI），
//! ToolCallReady 服务「工具就绪即派」的早派发链路。
use super::openai::{
    AccumToolCall, CompletionTokensDetails, PromptTokensDetails, StreamAccumulator, Usage,
    finish_think_result, model_call_error, resolve_access_mode, resolve_base_url,
    resolve_intensity, transport_error, validate_provider_for_request,
};
use crate::models::cortex_types::{ChatMessage, ReasoningItem, ThinkResult, ToolDescriptor};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::http::presets;
use crate::pkg::neuro::{
    NeuralControl, NeuralControlRx, NeuralFailure, NeuralSignal, SignalKind, TimeoutInfo,
    TimeoutSource,
};
use common::enums::ModelAccessMode;
use common::error::{Error, ErrorCode, Result, err};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// 调用 Responses API 并组装 [`ThinkResult`]（聚合路径：只取终态 envelope）
pub async fn call_responses(
    ctx: RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    messages: &[ChatMessage],
    tools: &[ToolDescriptor],
    options: &crate::models::cortex_types::ModelCallOptions,
) -> Result<ThinkResult> {
    let (resp, access_mode, request_chars) =
        send_responses_request(&ctx, client, provider, messages, tools, options).await?;

    let response_obj = match access_mode {
        ModelAccessMode::Stream => {
            consume_responses_stream(resp.bytes_stream(), presets::LLM_STREAM_IDLE_TIMEOUT).await?
        }
        ModelAccessMode::NonStream => parse_responses_non_stream_response(resp).await?,
    };

    let result = parse_response_object(&ctx, response_obj)?;
    crate::pkg::tokens::calibrate_from_response(request_chars, result.usage().input_tokens);
    Ok(result)
}

/// 构建并发出 `/responses` 请求；聚合路径与神经通路共用，避免请求口径分叉
async fn send_responses_request(
    ctx: &RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    messages: &[ChatMessage],
    tools: &[ToolDescriptor],
    options: &crate::models::cortex_types::ModelCallOptions,
) -> Result<(reqwest::Response, ModelAccessMode, usize)> {
    validate_provider_for_request(provider)?;
    let base_url = resolve_base_url(provider)?;
    let url = format!("{}/responses", base_url);

    // 与 chat 侧同源：缺省/脏 config 兜底 stream，不中断推理
    let access_mode = resolve_access_mode(ctx, provider);
    let body = build_responses_body(provider, messages, tools, access_mode, options);

    log_debug!(
        ctx.clone(),
        "cortex_responses_request",
        "POST {} model={} messages={} tools={} bypass_system_proxy={}",
        url,
        provider.model_name,
        messages.len(),
        tools.len(),
        presets::model_no_proxy_enabled()
    );

    let request_chars = body.to_string().chars().count();
    let resp = client
        .post(&url)
        .bearer_auth(&provider.api_key)
        .timeout(presets::LLM_STREAM_TOTAL_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| transport_error("responses", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp
            .text()
            .await
            .unwrap_or_else(|_| "<no body>".to_string());
        return Err(model_call_error("responses", status, &text));
    }
    Ok((resp, access_mode, request_chars))
}

/// 非流式响应体 → 终态 [`ResponseObject`]（聚合与神经通路共用）
async fn parse_responses_non_stream_response(resp: reqwest::Response) -> Result<ResponseObject> {
    let text = resp
        .text()
        .await
        .map_err(|e| transport_error("responses body", e))?;
    serde_json::from_str::<ResponseObject>(&text)
        .map_err(|e| err!(Internal, "responses body parse failed: {e}"))
}

/// 神经通路入口：从执行端读 `Start`，**逐条回填 Delta**，终态仍从 envelope 装配
///
/// 与聚合路径 [`call_responses`] 共用请求构建（[`send_responses_request`]）与终态装配
/// （[`parse_response_object`]），唯一差别是消费路径：流式响应在等终态的同时把
/// `response.output_text.delta` / `response.reasoning_summary_text.delta` 逐条回填
/// `NeuralSignal::Delta`（不做 delta 累加——终态结果不依赖增量，二者不会出现两套口径）。
pub(crate) async fn call_responses_channel(
    ctx: RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    executor: crate::pkg::neuro::NeuralExecutor,
) {
    call_responses_channel_with_idle(
        ctx,
        client,
        provider,
        executor,
        presets::LLM_STREAM_IDLE_TIMEOUT,
    )
    .await;
}

/// 同 [`call_responses_channel`]，但显式指定流空闲阈值（测试缩放用，生产不传）
pub(crate) async fn call_responses_channel_with_idle(
    ctx: RequestContext,
    client: &reqwest::Client,
    provider: &ModelProviderPo,
    executor: crate::pkg::neuro::NeuralExecutor,
    idle_timeout: Duration,
) {
    let Some((start, mut control_rx, signal_tx)) = crate::pkg::neuro::accept_start(executor).await
    else {
        return;
    };

    // 等待响应头期间也要响应取消，否则首字节慢的模型会把取消挂到总超时
    let send = send_responses_request(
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
                signal_tx.emit_terminal(NeuralSignal::Failed(NeuralFailure::Error(
                    std::sync::Arc::new(e),
                )));
                return;
            }
        },
    };

    // 最后一条已发出的非终态信号（超时现场用）：accept_start 已发 Started
    let mut last_signal = Some(SignalKind::Started);
    let end = match access_mode {
        ModelAccessMode::Stream => {
            consume_responses_stream_with(
                resp.bytes_stream(),
                idle_timeout,
                Some(&mut control_rx),
                &mut |event| match event {
                    ResponsesStreamEvent::Delta { content, reasoning } => {
                        if content.is_empty() && reasoning.is_empty() {
                            return;
                        }
                        signal_tx.emit_delta(content, reasoning);
                        last_signal = Some(SignalKind::Delta);
                    }
                    ResponsesStreamEvent::ToolCallReady(call) => {
                        signal_tx.emit_stage(NeuralSignal::ToolCallReady(call));
                        last_signal = Some(SignalKind::ToolCall);
                    }
                },
            )
            .await
        }
        // non_stream：无空闲判定（协议层没有流可读），兜底是 HTTP 总时长 600s
        // （LLM_STREAM_TOTAL_TIMEOUT）+ 下方控制端取消竞速
        ModelAccessMode::NonStream => {
            let parse = parse_responses_non_stream_response(resp);
            tokio::pin!(parse);
            tokio::select! {
                biased;
                _ = control_rx.recv() => ResponsesStreamEnd::Cancelled,
                result = &mut parse => match result {
                    Ok(obj) => ResponsesStreamEnd::Done(obj),
                    Err(e) => ResponsesStreamEnd::Failed(e),
                },
            }
        }
    };
    finish_responses_channel(
        &ctx,
        provider,
        &signal_tx,
        &mut control_rx,
        end,
        last_signal,
        request_chars,
    );
}

/// 神经通路收尾：先关控制端，再回填恰好一个终态（与 `neural::finish_channel` 同口径）
fn finish_responses_channel(
    ctx: &RequestContext,
    provider: &ModelProviderPo,
    signal_tx: &crate::pkg::neuro::NeuralSignalTx,
    control_rx: &mut crate::pkg::neuro::NeuralControlRx,
    end: ResponsesStreamEnd,
    last_signal: Option<SignalKind>,
    request_chars: usize,
) {
    let signal = match end {
        ResponsesStreamEnd::Done(obj) => match parse_response_object(ctx, obj) {
            Ok(result) => {
                crate::pkg::tokens::calibrate_from_response(
                    request_chars,
                    result.usage().input_tokens,
                );
                NeuralSignal::Completed(result)
            }
            Err(e) => NeuralSignal::Failed(NeuralFailure::Error(std::sync::Arc::new(e))),
        },
        ResponsesStreamEnd::Cancelled => NeuralSignal::Failed(NeuralFailure::Cancelled),
        ResponsesStreamEnd::Timeout(idle) => {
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
        ResponsesStreamEnd::Failed(e) => {
            NeuralSignal::Failed(NeuralFailure::Error(std::sync::Arc::new(e)))
        }
    };
    control_rx.close();
    signal_tx.emit_terminal(signal);
}

/// 构建 Responses API 请求体
fn build_responses_body(
    provider: &ModelProviderPo,
    messages: &[ChatMessage],
    tools: &[ToolDescriptor],
    access_mode: ModelAccessMode,
    options: &crate::models::cortex_types::ModelCallOptions,
) -> Value {
    let mut body = json!({
        "model": provider.model_name,
        "input": messages_to_input(messages),
        // 显式关闭服务端留存：默认会留存请求 payload，与平台脱敏的
        // 「主路径受控 / 不可逆旁路需豁免」分层原则冲突。
        //
        // 代价：`store=false` 时部分实现不再返回 reasoning 的 `encrypted_content`，
        // 回传退化为仅带 id + summary（见 [`parse_response_object`]）。
        "store": false,
    });
    // 思考强度：Provider 未配置视为能力开关关闭，整条链路不下发；
    // 配置后以调用方 override 优先，否则回退 provider 基准分数。
    // 平台 0–100 分在此按下游完整六档（minimal/low/medium/high/xhigh/max）转换为 wire 值。
    if let Some(intensity) = resolve_intensity(provider, options.thinking_intensity) {
        // effort 控制思考预算；summary 显式索取**可读思考摘要**。
        // 不传 summary 时，Responses 只回 reasoning_tokens（模型确实思考了），
        // 但 reasoning item 里没有可读文本，前端「思考结果」只能为空。
        body["reasoning"] = json!({
            "effort": intensity.to_reasoning_effort_wire(),
            "summary": "auto",
        });
    }
    if access_mode == ModelAccessMode::Stream {
        body["stream"] = json!(true);
    }
    if !tools.is_empty() {
        body["tools"] = json!(
            tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                        // 第一版恒 false：MCP 同步进来的 inputSchema 是不可信输入，
                        // strict 校验会挑刺并 400；关掉只是少一层校验，不影响调用。
                        "strict": false,
                    })
                })
                .collect::<Vec<_>>()
        );
    }
    body
}

/// `ChatMessage` 数组 → Responses 的 `input` item 数组
///
/// 与 chat 协议的 `messages_to_json` 是**一对平级实现**，不是它的变体：
/// 这里一条 `Assistant` 会展开成 1 个 message item + N 个 function_call item。
fn messages_to_input(messages: &[ChatMessage]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for m in messages {
        match m {
            // 系统消息留在 input 内而**不用顶层 `instructions`**：系统消息可能有多条
            // （人设 / 技能方法论 / 核心规则），合并会丢结构。
            ChatMessage::System { content } => out.push(json!({
                "type": "message",
                "role": "system",
                "content": [{"type": "input_text", "text": content}],
            })),
            ChatMessage::User { content } => out.push(json!({
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": content}],
            })),
            ChatMessage::UserMultimodal { text, images } => {
                let mut parts = vec![json!({"type": "input_text", "text": text})];
                for img in images {
                    parts.push(json!({
                        "type": "input_image",
                        "image_url": format!("data:{};base64,{}", img.mime_type, img.data_base64),
                    }));
                }
                out.push(json!({"type": "message", "role": "user", "content": parts}));
            }
            // 一条变多条：Responses 的 input 是**扁平 item 流**，没有嵌套 tool_calls 字段
            ChatMessage::Assistant {
                content,
                tool_calls,
            } => {
                // 空 content 不产出 message item（空 content 数组会被部分实现拒收）
                if let Some(c) = content.as_ref().filter(|c| !c.is_empty()) {
                    out.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": c}],
                    }));
                }
                for tc in tool_calls.iter().flatten() {
                    out.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        "arguments": tc.arguments.to_string(),
                    }));
                }
            }
            ChatMessage::Tool {
                tool_call_id,
                content,
            } => out.push(json!({
                "type": "function_call_output",
                "call_id": tool_call_id,
                "output": content,
            })),
            // 上一轮的推理项原样回传（部分推理模型强制要求，否则 400）
            ChatMessage::Reasoning { item } => out.push(reasoning_item_to_json(item)),
        }
    }
    out
}

/// reasoning item 序列化为 Responses 的 input item
///
/// ⚠️ `summary` **恒输出**（空时为 `[]`），不得因空而省略 key：部分网关
/// （modelhub 实测）会把「字段缺失」规范化成 `summary: null` 再校验，
/// 报 400 `Invalid type for 'input[N].summary': expected an array of
/// objects, but got null instead`。触发场景：`store=false` 时无
/// `encrypted_content`、模型本轮未吐 summary 文本 ⇒ 上轮 reasoning item
/// 回传时 summary 为空数组，是最常见的常态路径。
fn reasoning_item_to_json(item: &ReasoningItem) -> Value {
    let mut v = json!({"type": "reasoning"});
    if let Some(id) = &item.id {
        v["id"] = json!(id);
    }
    v["summary"] = json!(
        item.summary
            .iter()
            .map(|s| json!({"type": "summary_text", "text": s}))
            .collect::<Vec<_>>()
    );
    if let Some(enc) = &item.encrypted_content {
        v["encrypted_content"] = json!(enc);
    }
    v
}

// ==================== 响应结构 ====================

/// Responses 响应对象（非流式响应体，或终态事件里的 `response` 字段）
#[derive(Debug, Deserialize)]
struct ResponseObject {
    /// `completed` / `incomplete` / `failed` / `cancelled`
    status: Option<String>,
    #[serde(default)]
    output: Vec<OutputItem>,
    usage: Option<ResponsesUsage>,
    incomplete_details: Option<IncompleteDetails>,
    error: Option<ResponsesError>,
}

/// output item：用**宽松结构**而非 `#[serde(tag = "type")]` 枚举。
///
/// Responses 可能输出我们未声明的 item 类型（web_search_call / file_search_call /
/// code_interpreter_call / image_generation_call …）。tagged 枚举遇到未知 type 会
/// 直接反序列化失败，把「模型用了个内置工具」升级成「整轮解析失败」。这里全部字段
/// 取 Option，未知 item 自然落空被忽略。
#[derive(Debug, Deserialize)]
struct OutputItem {
    #[serde(rename = "type")]
    kind: Option<String>,
    /// message：content part 数组
    content: Option<Vec<ContentPart>>,
    /// function_call
    call_id: Option<String>,
    name: Option<String>,
    arguments: Option<String>,
    /// reasoning
    id: Option<String>,
    summary: Option<Vec<SummaryPart>>,
    encrypted_content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ContentPart {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SummaryPart {
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponsesUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
    input_tokens_details: Option<InputTokensDetails>,
    output_tokens_details: Option<OutputTokensDetails>,
}

#[derive(Debug, Deserialize)]
struct InputTokensDetails {
    cached_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct OutputTokensDetails {
    reasoning_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct IncompleteDetails {
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponsesError {
    code: Option<String>,
    message: Option<String>,
}

/// 把终态响应对象组装为 [`ThinkResult`]
///
/// 两条访问模式（流式 / 非流式）在此汇合，保证只有一份终态判定与工具解析实现。
fn parse_response_object(ctx: &RequestContext, obj: ResponseObject) -> Result<ThinkResult> {
    // 终态判定：Responses **没有 finish_reason**，改由 status 承担。
    // 与 chat 侧同源口径——截断/过滤一律显式失败，绝不静默返回半截结果。
    match obj.status.as_deref() {
        Some("completed") => {}
        Some("incomplete") => {
            let reason = obj
                .incomplete_details
                .as_ref()
                .and_then(|d| d.reason.clone())
                .unwrap_or_else(|| "unknown".to_string());
            return Err(err!(
                Internal,
                "responses incomplete (output truncated): reason={reason} output_items={}",
                obj.output.len()
            ));
        }
        Some("failed") => {
            let (code, message) = error_fields(obj.error.as_ref());
            return Err(responses_error("responses failed", &code, &message));
        }
        other => {
            return Err(err!(
                Internal,
                "responses missing or unknown status: `{}` (expected completed/incomplete/failed)",
                other.unwrap_or("<none>")
            ));
        }
    }

    let mut content = String::new();
    let mut saw_content = false;
    let mut tool_calls: BTreeMap<usize, AccumToolCall> = BTreeMap::new();
    let mut reasoning_items: Vec<ReasoningItem> = Vec::new();

    for item in &obj.output {
        match item.kind.as_deref() {
            Some("message") => {
                for part in item.content.iter().flatten() {
                    if part.kind.as_deref() != Some("output_text") {
                        continue;
                    }
                    if let Some(t) = &part.text {
                        saw_content = true;
                        content.push_str(t);
                    }
                }
            }
            // **没有 finish_reason 可用**：chat 侧靠标志位判断「本轮是否要调工具」，
            // Responses 只能扫描 output 数组里有没有 function_call item。
            // 这里一旦漏判，表现是「模型要求调工具但被当成 Final 直接返回」——
            // 不报错、工具不执行，属静默退化，故单独强调。
            Some("function_call") => {
                let idx = tool_calls.len();
                tool_calls.insert(
                    idx,
                    AccumToolCall {
                        id: item.call_id.clone().unwrap_or_default(),
                        name: item.name.clone().unwrap_or_default(),
                        arguments: item.arguments.clone().unwrap_or_default(),
                    },
                );
            }
            Some("reasoning") => {
                reasoning_items.push(ReasoningItem {
                    id: item.id.clone(),
                    summary: item
                        .summary
                        .iter()
                        .flatten()
                        .filter_map(|s| s.text.clone())
                        .collect(),
                    encrypted_content: item.encrypted_content.clone(),
                });
            }
            _ => {}
        }
    }

    // 复用 chat 侧的聚合结构与组装函数：两条协议的「有 tool_calls → ToolCall
    // 否则 Final」判定、参数解析与失败留痕只有一份实现。
    let acc = StreamAccumulator {
        content,
        saw_content,
        // Responses 的推理文本已在 reasoning_items.summary 里，无需再合成
        reasoning_content: String::new(),
        saw_done: true,
        finish_reason: None,
        saw_index_less_tool_call: false,
        tool_calls,
        usage: obj.usage.as_ref().map(responses_usage_to_usage),
    };
    Ok(finish_think_result(ctx, acc, reasoning_items))
}

fn error_fields(e: Option<&ResponsesError>) -> (String, String) {
    match e {
        Some(e) => (
            e.code.clone().unwrap_or_else(|| "-".to_string()),
            e.message.clone().unwrap_or_else(|| "-".to_string()),
        ),
        None => ("-".to_string(), "-".to_string()),
    }
}

/// 把 Responses 协议层的错误信息分类为具体错误码
///
/// 覆盖三条路径：流内 `error` 事件、流内 `response.failed`、非流式
/// `status:"failed"`（三者此前一律 `err!(Internal, ...)`）。
///
/// ⚠️ 与 HTTP 层 [`model_call_error`] 同口径：**限流必须落到 `ModelRateLimited`**。
/// 退化为 `Internal` 的后果远不止文案不对——`is_model_error()` 不认 `Internal`，
/// AOP 消费者会按普通故障 nack 重投（见 `src/consumer/message.rs`），在上游限流
/// 期间反复重试等于火上浇油，且不会通知用户；而 HTTP 429 路径却是「不重试 +
/// 告知用户」。同一故障两种行为，正是此处要消除的分歧。
fn responses_error(kind: &str, code: &str, message: &str) -> Error {
    if is_rate_limited(code, message) {
        return Error::new(
            ErrorCode::ModelRateLimited,
            format!("{kind} rate limited: code={code} message={message}"),
        );
    }
    err!(Internal, "{kind}: code={code} message={message}")
}

/// 判断 Responses 错误是否为限流
///
/// `code` 是上游**机器生成的枚举**（非模型自由文本），优先按封闭词表全等匹配；
/// 仅在上游不返回 code（此处缺省为 `-`）时才回退到 message 特征串（小写包含）。
fn is_rate_limited(code: &str, message: &str) -> bool {
    const RATE_LIMIT_CODES: [&str; 5] = [
        "rate_limit",
        "rate_limit_exceeded",
        "rate_limited",
        "rate-limit",
        "too_many_requests",
    ];
    let code = code.trim().to_ascii_lowercase();
    if RATE_LIMIT_CODES.contains(&code.as_str()) {
        return true;
    }
    let msg = message.to_ascii_lowercase();
    msg.contains("rate limit") || msg.contains("rate_limit") || msg.contains("too many requests")
}

/// Responses 的 usage 折算为内部 [`Usage`]（字段命名对齐 Chat Completions），
/// 从而共用 `finish_think_result` 里那条 `TokenUsage` 归并路径。
fn responses_usage_to_usage(u: &ResponsesUsage) -> Usage {
    Usage {
        prompt_tokens: u.input_tokens,
        completion_tokens: u.output_tokens,
        total_tokens: u.total_tokens,
        prompt_tokens_details: u
            .input_tokens_details
            .as_ref()
            .map(|d| PromptTokensDetails {
                cached_tokens: d.cached_tokens,
            }),
        completion_tokens_details: u.output_tokens_details.as_ref().map(|d| {
            CompletionTokensDetails {
                reasoning_tokens: d.reasoning_tokens,
            }
        }),
    }
}

// ==================== 流式事件消费 ====================

/// 单条 SSE 行的解析结果
enum ResponsesSse {
    /// 非语义事件（created / in_progress / reasoning_summary_part.* /
    /// 非 function_call 的 output_item.*）——忽略
    Ignore,
    /// 正文 / 推理摘要增量（只供神经通路回填 `NeuralSignal::Delta`，不进终态结果）
    Delta {
        /// 助手正文增量（`response.output_text.delta`）
        content: String,
        /// 推理摘要增量（`response.reasoning_summary_text.delta` /
        /// `response.reasoning_text.delta`）
        reasoning: String,
    },
    /// function_call 项事件（只供神经通路回填 `NeuralSignal::ToolCallReady`，不进终态结果）；
    /// 槽位累加与闭合判据在消费侧 [`ResponsesToolCalls`] 里统一做
    ToolCall(ResponsesToolEvent),
    /// 终态事件，携带响应对象
    Terminal(ResponseObject),
    /// 失败终态，携带**已分类**的错误（限流 → `ModelRateLimited`，否则 `Internal`）
    ///
    /// 直接带 [`Error`] 而非格式化字符串：分类逻辑收口在 [`responses_error`]，
    /// 消费侧无条件 `Err(e)`，杜绝「同一故障在不同路径得到不同错误码」。
    Failed(Error),
}

/// Responses 流里的一条 function_call 事件（解析后的 wire 形状）
///
/// Responses 的 function_call item **没有 chat_completions 的 `index` 语义**：
/// 槽位身份是 `item.id`（`fc_xxx`），事件里走 `item_id`；`output_index` 是它在
/// output 数组里的位置，作为 `item_id` 缺失时的归并兜底。`call_id`（`call_xxx`）
/// 才是最终进 `ToolCallRequest.id` 的那个（与终态 `OutputItem.call_id` 同源）。
enum ResponsesToolEvent {
    /// `response.output_item.added` / `response.output_item.done`（仅 function_call item）
    Item {
        item_id: Option<String>,
        output_index: Option<u64>,
        call_id: Option<String>,
        name: Option<String>,
        /// done 事件带整段定稿的 arguments（added 通常为空串）
        arguments: Option<String>,
    },
    /// `response.function_call_arguments.delta`：arguments 分片
    ArgumentsDelta {
        item_id: Option<String>,
        output_index: Option<u64>,
        delta: String,
    },
    /// `response.function_call_arguments.done`：arguments 定稿（整段覆盖分片）
    ArgumentsDone {
        item_id: Option<String>,
        output_index: Option<u64>,
        arguments: String,
    },
}

/// 神经通路消费侧拿到的语义事件（与 `neural.rs` 的 `on_think_chunk` 同层）
pub(crate) enum ResponsesStreamEvent {
    /// 正文 / 推理摘要增量
    Delta { content: String, reasoning: String },
    /// 某个 function_call 的参数已闭合（`ToolCallRequest` 已按唯一判据校验）
    ToolCallReady(crate::models::cortex_types::ToolCallRequest),
}

/// function_call 槽位累加器：按 `item_id`（优先）/ `output_index`（兜底）归并
///
/// **闭合判据不在这里**：每次吸收后调 [`super::openai::tool_call_ready`]（与
/// chat_completions 同一处实现）。一个槽位只发一次（`ready` 闸门），后续分片
/// 不再重发。事件缺 `item_id` 也缺 `output_index` 时无法归并 → 丢弃该事件，
/// 由终态 envelope 兜底（不丢业务结果）。
#[derive(Default)]
struct ResponsesToolCalls {
    slots: Vec<ResponsesToolSlot>,
}

struct ResponsesToolSlot {
    item_id: Option<String>,
    output_index: Option<u64>,
    call_id: String,
    name: String,
    arguments: String,
    /// 已发过 ToolCallReady（每槽只发一次）
    ready: bool,
}

impl ResponsesToolSlot {
    /// 该事件是否落在本槽：`item_id` 优先，缺了退回 `output_index`
    fn accepts(&self, item_id: Option<&str>, output_index: Option<u64>) -> bool {
        if let Some(item_id) = item_id {
            return self.item_id.as_deref() == Some(item_id);
        }
        if let Some(output_index) = output_index {
            return self.output_index == Some(output_index);
        }
        false
    }

    /// 补全槽位身份：先到的事件可能只带 `output_index`，后到的事件再补 `item_id`
    fn fill_identity(&mut self, item_id: Option<&str>, output_index: Option<u64>) {
        if self.item_id.is_none() {
            self.item_id = item_id.map(str::to_string);
        }
        if self.output_index.is_none() {
            self.output_index = output_index;
        }
    }

    /// 吸收字段后，若参数已闭合且此前未发过 → 返回该 `ToolCallRequest`
    fn try_ready(&mut self) -> Option<crate::models::cortex_types::ToolCallRequest> {
        if self.ready {
            return None;
        }
        let call = super::openai::tool_call_ready(&self.call_id, &self.name, &self.arguments)?;
        self.ready = true;
        Some(call)
    }
}

impl ResponsesToolCalls {
    fn absorb(
        &mut self,
        event: ResponsesToolEvent,
    ) -> Option<crate::models::cortex_types::ToolCallRequest> {
        match event {
            ResponsesToolEvent::Item {
                item_id,
                output_index,
                call_id,
                name,
                arguments,
            } => {
                let slot = self.slot_mut(item_id.as_deref(), output_index)?;
                if let Some(call_id) = call_id.filter(|s| !s.is_empty()) {
                    slot.call_id = call_id;
                }
                if let Some(name) = name.filter(|s| !s.is_empty()) {
                    slot.name = name;
                }
                // 空串不覆盖：某些 provider 的 added/done 会带空 arguments
                if let Some(arguments) = arguments.filter(|s| !s.is_empty()) {
                    slot.arguments = arguments;
                }
                slot.try_ready()
            }
            ResponsesToolEvent::ArgumentsDelta {
                item_id,
                output_index,
                delta,
            } => {
                let slot = self.slot_mut(item_id.as_deref(), output_index)?;
                slot.arguments.push_str(&delta);
                slot.try_ready()
            }
            ResponsesToolEvent::ArgumentsDone {
                item_id,
                output_index,
                arguments,
            } => {
                let slot = self.slot_mut(item_id.as_deref(), output_index)?;
                if !arguments.is_empty() {
                    slot.arguments = arguments;
                }
                slot.try_ready()
            }
        }
    }

    fn slot_mut(
        &mut self,
        item_id: Option<&str>,
        output_index: Option<u64>,
    ) -> Option<&mut ResponsesToolSlot> {
        if item_id.is_none() && output_index.is_none() {
            return None;
        }
        let pos = match self
            .slots
            .iter()
            .position(|slot| slot.accepts(item_id, output_index))
        {
            Some(pos) => pos,
            None => {
                self.slots.push(ResponsesToolSlot {
                    item_id: item_id.map(str::to_string),
                    output_index,
                    call_id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                    ready: false,
                });
                self.slots.len() - 1
            }
        };
        let slot = &mut self.slots[pos];
        slot.fill_identity(item_id, output_index);
        Some(slot)
    }
}

/// 带取消与增量的 SSE 消费结果（神经通路用；聚合路径见 [`consume_responses_stream`]）
enum ResponsesStreamEnd {
    /// 收到终态 envelope
    Done(ResponseObject),
    /// 上层发来 `Cancel`（或控制端已关闭）
    Cancelled,
    /// 相邻 chunk 空闲超时（携带实测空闲时长）
    Timeout(Duration),
    /// 协议 / 传输失败
    Failed(Error),
}

/// 消费 Responses 事件流，**只取终态 envelope**（聚合路径，见模块级注释）
async fn consume_responses_stream<S, B>(stream: S, idle_timeout: Duration) -> Result<ResponseObject>
where
    S: Stream<Item = reqwest::Result<B>>,
    B: AsRef<[u8]>,
{
    match consume_responses_stream_with(stream, idle_timeout, None, &mut |_| {}).await {
        ResponsesStreamEnd::Done(obj) => Ok(obj),
        ResponsesStreamEnd::Cancelled => Err(err!(Conflict, "神经通路已取消")),
        ResponsesStreamEnd::Timeout(idle) => Err(err!(
            Internal,
            "responses stream idle timeout: no data for {idle_timeout:?} (measured idle {idle:?})"
        )),
        ResponsesStreamEnd::Failed(e) => Err(e),
    }
}

/// 带取消监听与语义事件回调的 SSE 消费（神经通路协议入口）
///
/// 与 [`openai::consume_think_stream_with`] 同形：`idle_timeout` 包住 `stream.next()`
/// （相邻 chunk 间隔），任何字节到达都会续命；`cancel_rx` 有值时可被 `Cancel` 打断。
/// `on_event` 对每条语义事件回调一次：正文 / 推理增量原样转交（**不做跨 chunk 拼接**，
/// 拼接/合并由上层邮箱完成）；function_call 参数一闭合即按 `NeuralSignal::ToolCallReady`
/// 同口径产出（闭合判据是 [`super::openai::tool_call_ready`]，与 chat_completions 同一处）。
async fn consume_responses_stream_with<S, B>(
    stream: S,
    idle_timeout: Duration,
    mut cancel_rx: Option<&mut NeuralControlRx>,
    on_event: &mut impl FnMut(ResponsesStreamEvent),
) -> ResponsesStreamEnd
where
    S: Stream<Item = reqwest::Result<B>>,
    B: AsRef<[u8]>,
{
    let mut stream = Box::pin(stream);
    let mut buf: Vec<u8> = Vec::new();
    // function_call 槽位累加器（按 item_id / output_index 归并，与 chat 的 index 无关）
    let mut tool_calls = ResponsesToolCalls::default();
    // 最后一次收到字节的时刻：空闲判定看的是「流有没有在动」
    let mut last_activity = std::time::Instant::now();
    loop {
        let chunk = tokio::select! {
            biased;
            control = async {
                match cancel_rx.as_deref_mut() {
                    Some(rx) => NeuralControlRx::recv(rx).await,
                    None => std::future::pending().await,
                }
            } => {
                if matches!(control, Some(NeuralControl::Cancel) | None) {
                    return ResponsesStreamEnd::Cancelled;
                }
                continue;
            }
            next = tokio::time::timeout(idle_timeout, stream.next()) => match next {
                Ok(None) => break,
                Err(_) => return ResponsesStreamEnd::Timeout(last_activity.elapsed()),
                Ok(Some(item)) => match item {
                    Ok(item) => item,
                    Err(e) => {
                        return ResponsesStreamEnd::Failed(transport_error("responses stream", e));
                    }
                },
            }
        };
        last_activity = std::time::Instant::now();
        buf.extend_from_slice(chunk.as_ref());
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            match dispatch_responses_event(&line, &mut tool_calls, on_event) {
                None => {}
                Some(ResponsesStreamEnd::Done(obj)) => return ResponsesStreamEnd::Done(obj),
                Some(ResponsesStreamEnd::Failed(e)) => return ResponsesStreamEnd::Failed(e),
                Some(other) => return other,
            }
        }
    }
    // 容忍服务端未以换行收尾的最后一行
    if !buf.is_empty() {
        let line = String::from_utf8_lossy(&buf);
        if let Some(end) = dispatch_responses_event(&line, &mut tool_calls, on_event) {
            return end;
        }
    }
    // 走到这里说明连接在中途被切断且**没有任何终态事件**。
    // 显式失败：半截结果一旦当成功返回，下游只会看到「工具参数整包为 null」
    // 这种与病因完全无关的错误。
    //
    // 打「传输层瞬态」标（见 `mark_transient`）：中途断流是同一族瞬态故障，
    // 应允许同轮有界重试；`ErrorCode` 仍是 Internal，`Error::is_retryable()`
    // 不受影响（nack 通道口径不变）。
    ResponsesStreamEnd::Failed(super::mark_transient(err!(
        Internal,
        "responses stream ended without a terminal event \
         (completed/incomplete/failed): connection cut mid-stream"
    )))
}

/// 处理一条 SSE 行：语义事件回调出去，终态/失败返回 `Some(end)`，其余返回 `None`
///
/// 抽成函数是为了让「换行循环」与「流尾残行」两处走**同一份**分发逻辑（此前两处
/// 各写一遍 match，新增事件类型时容易只改一处）。
fn dispatch_responses_event(
    line: &str,
    tool_calls: &mut ResponsesToolCalls,
    on_event: &mut impl FnMut(ResponsesStreamEvent),
) -> Option<ResponsesStreamEnd> {
    match parse_responses_sse_line(line) {
        Ok(ResponsesSse::Ignore) => None,
        Ok(ResponsesSse::Delta { content, reasoning }) => {
            on_event(ResponsesStreamEvent::Delta { content, reasoning });
            None
        }
        Ok(ResponsesSse::ToolCall(event)) => {
            if let Some(call) = tool_calls.absorb(event) {
                on_event(ResponsesStreamEvent::ToolCallReady(call));
            }
            None
        }
        Ok(ResponsesSse::Terminal(obj)) => Some(ResponsesStreamEnd::Done(obj)),
        Ok(ResponsesSse::Failed(e)) => Some(ResponsesStreamEnd::Failed(e)),
        Err(e) => Some(ResponsesStreamEnd::Failed(e)),
    }
}

fn parse_responses_sse_line(line: &str) -> Result<ResponsesSse> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(':') {
        return Ok(ResponsesSse::Ignore);
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(ResponsesSse::Ignore);
    };
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(ResponsesSse::Ignore);
    }
    let value: Value = serde_json::from_str(data)
        .map_err(|e| err!(Internal, "responses sse event parse failed: {e}"))?;
    let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let delta_text = || {
        value
            .get("delta")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    match kind {
        "response.output_text.delta" => Ok(ResponsesSse::Delta {
            content: delta_text(),
            reasoning: String::new(),
        }),
        // 推理摘要增量（OpenAI / 方舟）：只回填 reasoning_content，不进终态结果
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            Ok(ResponsesSse::Delta {
                content: String::new(),
                reasoning: delta_text(),
            })
        }
        // 终态：payload 里的 `response` 含完整 output 数组 + usage
        "response.completed" | "response.incomplete" => {
            Ok(ResponsesSse::Terminal(terminal_object(&value, kind)?))
        }
        "response.failed" => {
            let obj = terminal_object(&value, kind)?;
            let (code, message) = error_fields(obj.error.as_ref());
            Ok(ResponsesSse::Failed(responses_error(
                "responses stream failed",
                &code,
                &message,
            )))
        }
        // 带外错误事件（`response.failed` 是生成失败，`error` 是传输/流层错误）
        "error" => {
            let code = value
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("-")
                .to_string();
            let message = value
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("-")
                .to_string();
            Ok(ResponsesSse::Failed(responses_error(
                "responses error event",
                &code,
                &message,
            )))
        }
        // function_call 项：`output_item.added` 起槽（身份 = item.id）、`output_item.done` 定稿，
        // 只认 function_call item（message / reasoning 等仍走 Ignore）
        "response.output_item.added" | "response.output_item.done" => {
            Ok(parse_function_call_item(&value))
        }
        // arguments 续写：流式闭合判据在消费侧统一判定（`ResponsesToolCalls`）
        "response.function_call_arguments.delta" => {
            Ok(ResponsesSse::ToolCall(ResponsesToolEvent::ArgumentsDelta {
                item_id: str_field(&value, "item_id"),
                output_index: value.get("output_index").and_then(Value::as_u64),
                delta: delta_text(),
            }))
        }
        // arguments 定稿：整段覆盖已累加的分片
        "response.function_call_arguments.done" => {
            Ok(ResponsesSse::ToolCall(ResponsesToolEvent::ArgumentsDone {
                item_id: str_field(&value, "item_id"),
                output_index: value.get("output_index").and_then(Value::as_u64),
                arguments: str_field(&value, "arguments").unwrap_or_default(),
            }))
        }
        // 其余事件一律忽略：created / in_progress / reasoning_summary_part.* 等
        // （终态 envelope 仍含完整 output，是唯一事实源）。
        _ => Ok(ResponsesSse::Ignore),
    }
}
/// 从 JSON 值取字符串字段（非字符串 / 缺失 → `None`）
fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// 解析 `response.output_item.added` / `response.output_item.done`：
/// 只认 `item.type == "function_call"` 的项，其余（message / reasoning / …）→ `Ignore`。
///
/// 槽位身份取 `item.id`（`fc_xxx`）：它是这些事件上稳定的归并键；`output_index`
/// 作为兜底。`call_id`（`call_xxx`）才是进 `ToolCallRequest.id` 的那个字段。
fn parse_function_call_item(value: &Value) -> ResponsesSse {
    let item = value.get("item").unwrap_or(&Value::Null);
    let is_function_call = item.get("type").and_then(Value::as_str) == Some("function_call");
    if !is_function_call {
        return ResponsesSse::Ignore;
    }
    ResponsesSse::ToolCall(ResponsesToolEvent::Item {
        item_id: str_field(item, "id"),
        output_index: value.get("output_index").and_then(Value::as_u64),
        call_id: str_field(item, "call_id"),
        name: str_field(item, "name"),
        arguments: str_field(item, "arguments"),
    })
}

/// 从终态事件里取出 `response` 子对象
fn terminal_object(value: &Value, kind: &str) -> Result<ResponseObject> {
    serde_json::from_value(value.get("response").cloned().unwrap_or(Value::Null))
        .map_err(|e| err!(Internal, "responses `{kind}` payload parse failed: {e}"))
}

#[cfg(test)]
mod tests;
