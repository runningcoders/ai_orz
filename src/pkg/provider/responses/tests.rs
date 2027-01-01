//! Responses 协议 wire 层单测
//!
//! 与 `http/tests.rs` 同规格：协议形状逐条配 twin test，重点锁死两类**静默**风险——
//! ① 有 function_call 却产出 Final（工具不执行但不报错）；② 终态缺失却返回半截结果。

use super::*;
use crate::pkg::request_context_test_support::new_test_ctx;
use futures_util::Stream;

/// 测试用 ctx（仅用于日志留痕路径；lazy pool 不会真实建连）
///
/// `SqlitePool::connect_lazy` 需要 tokio 上下文，故**用到 ctx 的用例必须是
/// `#[tokio::test]`**（与 `http/tests.rs` 同规格）。
fn ctx() -> RequestContext {
    let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("lazy pool");
    new_test_ctx("test-user", pool)
}

fn obj(v: Value) -> ResponseObject {
    serde_json::from_value(v).expect("valid response object")
}

fn stream_of(chunks: Vec<String>) -> impl Stream<Item = reqwest::Result<Vec<u8>>> {
    futures_util::stream::iter(chunks.into_iter().map(|s| Ok(s.into_bytes())))
}

const IDLE: Duration = Duration::from_secs(1);

// ==================== 请求体 ====================

#[test]
fn request_body_has_store_false_and_flat_tools() {
    let provider = crate::models::model_provider::ModelProviderPo {
        id: "p".to_string(),
        name: "p".to_string(),
        provider_type: common::enums::ProviderType::OpenAI,
        model_name: "gpt".to_string(),
        capability: common::enums::ModelCapability::Agent,
        api_key: String::new(),
        base_url: None,
        description: None,
        config: "{}".to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "system".to_string(),
        modified_by: "system".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    let tools = vec![ToolDescriptor {
        name: "list_tools".to_string(),
        description: "d".to_string(),
        parameters: serde_json::json!({"type": "object"}),
    }];
    let body = build_responses_body(
        &provider,
        &[ChatMessage::user("hi")],
        &tools,
        ModelAccessMode::Stream,
        &crate::models::cortex_types::ModelCallOptions::default(),
    );
    // 脱敏：默认服务端会留存 payload，必须显式关掉
    assert_eq!(body["store"], serde_json::json!(false));
    assert_eq!(body["stream"], serde_json::json!(true));
    // tools 扁平：没有 `function` 嵌套层
    let t = &body["tools"][0];
    assert_eq!(t["type"], "function");
    assert_eq!(t["name"], "list_tools");
    assert!(t.get("function").is_none(), "tools 不得保留 function 嵌套");
    // strict 恒 false：MCP 外部 schema 是不可信输入
    assert_eq!(t["strict"], serde_json::json!(false));
}

#[test]
fn request_body_non_stream_omits_stream_flag() {
    let provider = crate::models::model_provider::ModelProviderPo {
        id: "p".to_string(),
        name: "p".to_string(),
        provider_type: common::enums::ProviderType::OpenAI,
        model_name: "gpt".to_string(),
        capability: common::enums::ModelCapability::Agent,
        api_key: String::new(),
        base_url: None,
        description: None,
        config: "{}".to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "system".to_string(),
        modified_by: "system".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    let body = build_responses_body(
        &provider,
        &[],
        &[],
        ModelAccessMode::NonStream,
        &crate::models::cortex_types::ModelCallOptions::default(),
    );
    assert!(body.get("stream").is_none());
}

fn provider_with_config(config: &str) -> crate::models::model_provider::ModelProviderPo {
    crate::models::model_provider::ModelProviderPo {
        id: "p".to_string(),
        name: "p".to_string(),
        provider_type: common::enums::ProviderType::OpenAI,
        model_name: "gpt".to_string(),
        capability: common::enums::ModelCapability::Agent,
        api_key: String::new(),
        base_url: None,
        description: None,
        config: config.to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "system".to_string(),
        modified_by: "system".to_string(),
        created_at: 0,
        updated_at: 0,
    }
}

/// Provider 未配置 = 能力开关关闭：override 也不能激活该字段
#[test]
fn reasoning_omitted_when_provider_unconfigured() {
    let provider = provider_with_config("{}");
    let body = build_responses_body(
        &provider,
        &[],
        &[],
        ModelAccessMode::NonStream,
        &crate::models::cortex_types::ModelCallOptions {
            thinking_intensity: Some(common::enums::ThinkingIntensity::MAX),
        },
    );
    assert!(
        body.get("reasoning").is_none(),
        "provider 未配置时不得下发 reasoning: {body}"
    );
}

/// Provider 配置后：Responses 使用嵌套 `reasoning.effort` 结构，分数按六档转换
#[test]
fn reasoning_uses_provider_default_effort() {
    let provider = provider_with_config(r#"{"thinking_intensity":50}"#);
    let body = build_responses_body(
        &provider,
        &[],
        &[],
        ModelAccessMode::NonStream,
        &crate::models::cortex_types::ModelCallOptions::default(),
    );
    assert_eq!(body["reasoning"]["effort"], json!("medium"));
}

/// 必须显式索取可读思考摘要：不传 summary 时 provider 只回 reasoning_tokens，
/// reasoning item 没有文本，前端思考框只能是空的。
#[test]
fn reasoning_requests_readable_summary() {
    let provider = provider_with_config(r#"{"thinking_intensity":50}"#);
    let body = build_responses_body(
        &provider,
        &[],
        &[],
        ModelAccessMode::NonStream,
        &crate::models::cortex_types::ModelCallOptions::default(),
    );
    assert_eq!(body["reasoning"]["summary"], json!("auto"));
}

/// Provider 配置后：override 优先，分数按六档转换
#[test]
fn reasoning_override_wins() {
    let provider = provider_with_config(r#"{"thinking_intensity":10}"#);
    let body = build_responses_body(
        &provider,
        &[],
        &[],
        ModelAccessMode::NonStream,
        &crate::models::cortex_types::ModelCallOptions {
            thinking_intensity: Some(common::enums::ThinkingIntensity::MAX),
        },
    );
    assert_eq!(body["reasoning"]["effort"], json!("max"));
}

// ==================== input 转换 ====================

#[test]
fn input_plain_user_uses_input_text_part() {
    let out = messages_to_input(&[ChatMessage::user("你好")]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["type"], "message");
    assert_eq!(out[0]["role"], "user");
    assert_eq!(out[0]["content"][0]["type"], "input_text");
    assert_eq!(out[0]["content"][0]["text"], "你好");
}

#[test]
fn input_system_kept_in_input_not_instructions() {
    // 系统消息可能多条（人设 / 技能 / 规则），合并进 instructions 会丢结构
    let out = messages_to_input(&[ChatMessage::system("s1"), ChatMessage::system("s2")]);
    assert_eq!(out.len(), 2, "多条 system 必须各自成为 item");
    assert_eq!(out[0]["role"], "system");
    assert_eq!(out[1]["role"], "system");
}

/// 一条 Assistant 展开成 1 个 message item + N 个 function_call item
#[test]
fn input_assistant_expands_to_message_plus_function_calls() {
    let msg = ChatMessage::Assistant {
        content: Some("我来查".to_string()),
        tool_calls: Some(vec![crate::models::cortex_types::ToolCallRequest {
            id: "call_1".to_string(),
            name: "list_tools".to_string(),
            arguments: serde_json::json!({"a": 1}),
        }]),
    };
    let out = messages_to_input(&[msg]);
    assert_eq!(out.len(), 2, "1 条 message + 1 个 function_call");
    assert_eq!(out[0]["type"], "message");
    assert_eq!(out[0]["role"], "assistant");
    assert_eq!(out[0]["content"][0]["type"], "output_text");
    assert_eq!(out[1]["type"], "function_call");
    assert_eq!(out[1]["call_id"], "call_1");
    assert_eq!(out[1]["name"], "list_tools");
    assert_eq!(out[1]["arguments"], "{\"a\":1}");
}

#[test]
fn input_assistant_with_empty_content_skips_message_item() {
    // 空 content 数组会被部分实现拒收
    let msg = ChatMessage::Assistant {
        content: None,
        tool_calls: Some(vec![crate::models::cortex_types::ToolCallRequest {
            id: "c".to_string(),
            name: "t".to_string(),
            arguments: serde_json::json!({}),
        }]),
    };
    let out = messages_to_input(&[msg]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["type"], "function_call");
}

#[test]
fn input_tool_result_uses_function_call_output() {
    let out = messages_to_input(&[ChatMessage::tool("call_9", "结果")]);
    assert_eq!(out[0]["type"], "function_call_output");
    assert_eq!(out[0]["call_id"], "call_9");
    assert_eq!(out[0]["output"], "结果");
}

/// 推理项回传：id + summary + encrypted_content 都要能原样往返
#[test]
fn input_reasoning_item_roundtrip() {
    let item = ReasoningItem {
        id: Some("rs_abc".to_string()),
        summary: vec!["第一步".to_string()],
        encrypted_content: Some("gAAA".to_string()),
    };
    let out = messages_to_input(&[ChatMessage::reasoning(item)]);
    assert_eq!(out[0]["type"], "reasoning");
    assert_eq!(out[0]["id"], "rs_abc");
    assert_eq!(out[0]["summary"][0]["type"], "summary_text");
    assert_eq!(out[0]["summary"][0]["text"], "第一步");
    assert_eq!(out[0]["encrypted_content"], "gAAA");
}

/// **核心守卫**：空 summary 必须输出 `"summary": []`，不得省略 key。
///
/// 部分网关（modelhub 实测）把字段缺失规范化成 `summary: null` 再校验，
/// 报 400 `Invalid type for 'input[N].summary': expected an array of
/// objects, but got null instead`。`store=false` + 模型未吐 summary 文本
/// 正是常态路径，省略 key 会让该 provider 每轮全挂。
#[test]
fn input_reasoning_item_empty_summary_is_empty_array_not_missing() {
    let item = ReasoningItem {
        id: Some("rs_abc".to_string()),
        summary: Vec::new(),
        encrypted_content: None,
    };
    let out = messages_to_input(&[ChatMessage::reasoning(item)]);
    assert_eq!(out[0]["type"], "reasoning");
    assert_eq!(
        out[0]["summary"],
        json!([]),
        "summary 缺失会被网关规范化成 null 而 400，必须显式给空数组"
    );
    assert!(
        out[0].get("encrypted_content").is_none(),
        "encrypted_content 为 None 时省略 key（该字段网关不强制）"
    );
}

// ==================== 终态解析 ====================

#[tokio::test]
async fn completed_with_text_yields_final() {
    let o = obj(json!({
        "status": "completed",
        "output": [{"type": "message", "content": [{"type": "output_text", "text": "答案"}]}],
        "usage": {"input_tokens": 5, "output_tokens": 7, "total_tokens": 12}
    }));
    match parse_response_object(&ctx(), o).expect("ok") {
        ThinkResult::Final { content, usage, .. } => {
            assert_eq!(content, "答案");
            assert_eq!(usage.input_tokens, 5);
            assert_eq!(usage.output_tokens, 7);
            assert_eq!(usage.total(), 12);
        }
        other => panic!("期望 Final，实际 {other:?}"),
    }
}

/// **核心守卫**：有 function_call 必须产出 ToolCall。
///
/// Responses 没有 finish_reason，判定只能靠扫描 output 数组；一旦漏判，表现是
/// 「模型要求调工具但被当成 Final 直接返回」——不报错、工具不执行，属静默退化。
#[tokio::test]
async fn completed_with_function_call_yields_tool_call() {
    let o = obj(json!({
        "status": "completed",
        "output": [{
            "type": "function_call",
            "call_id": "call_1",
            "name": "list_tools",
            "arguments": "{\"a\":1}"
        }],
        "usage": {"input_tokens": 10, "output_tokens": 2, "total_tokens": 12}
    }));
    match parse_response_object(&ctx(), o).expect("ok") {
        ThinkResult::ToolCall { tool_calls, .. } => {
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].id, "call_1");
            assert_eq!(tool_calls[0].name, "list_tools");
            assert_eq!(tool_calls[0].arguments, json!({"a": 1}));
        }
        other => panic!("期望 ToolCall（漏判即静默退化为 Final），实际 {other:?}"),
    }
}

#[tokio::test]
async fn mixed_message_and_function_call_keeps_both() {
    let o = obj(json!({
        "status": "completed",
        "output": [
            {"type": "message", "content": [{"type": "output_text", "text": "先查一下"}]},
            {"type": "function_call", "call_id": "c1", "name": "t", "arguments": "{}"}
        ]
    }));
    match parse_response_object(&ctx(), o).expect("ok") {
        ThinkResult::ToolCall {
            content,
            tool_calls,
            ..
        } => {
            assert_eq!(content.as_deref(), Some("先查一下"));
            assert_eq!(tool_calls.len(), 1);
        }
        other => panic!("期望 ToolCall，实际 {other:?}"),
    }
}

/// 未知 item 类型必须被忽略，而不是让整轮解析失败
#[tokio::test]
async fn unknown_output_item_types_are_ignored() {
    let o = obj(json!({
        "status": "completed",
        "output": [
            {"type": "web_search_call", "action": {"query": "x"}},
            {"type": "message", "content": [{"type": "output_text", "text": "ok"}]}
        ]
    }));
    match parse_response_object(&ctx(), o).expect("不得因未知 item 失败") {
        ThinkResult::Final { content, .. } => assert_eq!(content, "ok"),
        other => panic!("期望 Final，实际 {other:?}"),
    }
}

#[tokio::test]
async fn incomplete_fails_loud() {
    let o = obj(json!({
        "status": "incomplete",
        "incomplete_details": {"reason": "max_output_tokens"},
        "output": [{"type": "message", "content": [{"type": "output_text", "text": "半截"}]}]
    }));
    let e = parse_response_object(&ctx(), o).expect_err("截断必须显式失败");
    assert!(
        format!("{e}").contains("max_output_tokens"),
        "错误需带出原因：{e}"
    );
}

#[tokio::test]
async fn failed_fails_with_error_fields() {
    let o = obj(json!({
        "status": "failed",
        "error": {"code": "server_error", "message": "boom"}
    }));
    let e = parse_response_object(&ctx(), o).expect_err("failed 必须失败");
    let s = format!("{e}");
    assert!(
        s.contains("server_error") && s.contains("boom"),
        "错误需带出 code/message：{s}"
    );
}

#[tokio::test]
async fn missing_status_fails() {
    let o = obj(json!({"output": []}));
    assert!(
        parse_response_object(&ctx(), o).is_err(),
        "无 status 不得当成功"
    );
}

/// token 明细折算：Responses 的 input/output 命名 → 内部 prompt/completion 命名
#[tokio::test]
async fn usage_details_map_to_cached_and_reasoning_tokens() {
    let o = obj(json!({
        "status": "completed",
        "output": [{"type": "message", "content": [{"type": "output_text", "text": "x"}]}],
        "usage": {
            "input_tokens": 100,
            "output_tokens": 20,
            "total_tokens": 120,
            "input_tokens_details": {"cached_tokens": 60},
            "output_tokens_details": {"reasoning_tokens": 15}
        }
    }));
    let usage = parse_response_object(&ctx(), o)
        .expect("ok")
        .usage()
        .clone();
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.output_tokens, 20);
    assert_eq!(usage.cached_tokens, 60, "缓存命中数必须落到统计链路");
    assert_eq!(usage.reasoning_tokens, 15, "思考开销必须落到统计链路");
}

#[tokio::test]
async fn reasoning_items_are_collected() {
    let o = obj(json!({
        "status": "completed",
        "output": [
            {"type": "reasoning", "id": "rs_1", "summary": [{"type":"summary_text","text":"想了一下"}], "encrypted_content": "gAAA"},
            {"type": "message", "content": [{"type": "output_text", "text": "ok"}]}
        ]
    }));
    let items = parse_response_object(&ctx(), o)
        .expect("ok")
        .reasoning_items()
        .to_vec();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id.as_deref(), Some("rs_1"));
    assert_eq!(items[0].summary, vec!["想了一下".to_string()]);
    assert_eq!(items[0].encrypted_content.as_deref(), Some("gAAA"));
}

// ==================== SSE 事件 ====================

#[test]
fn sse_non_semantic_events_are_ignored() {
    for data in [
        r#"{"type":"response.created","response":{}}"#,
        r#"{"type":"response.output_item.done","item":{}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"message","id":"msg_1"}}"#,
        r#"{"type":"response.reasoning_summary_part.added"}"#,
        r#"{"type":"response.in_progress","response":{}}"#,
    ] {
        let line = format!("data: {data}\n");
        assert!(
            matches!(
                parse_responses_sse_line(&line).expect("parse"),
                ResponsesSse::Ignore
            ),
            "非语义事件应被忽略：{data}"
        );
    }
    assert!(matches!(
        parse_responses_sse_line("data: [DONE]\n").expect("parse"),
        ResponsesSse::Ignore
    ));
}

/// 语义增量：正文 delta → content；推理摘要 delta → reasoning（两者都不进终态）
#[test]
fn sse_semantic_delta_events_map_to_increment() {
    let line = r#"data: {"type":"response.output_text.delta","delta":"你好"}"#;
    match parse_responses_sse_line(line).expect("parse") {
        ResponsesSse::Delta { content, reasoning } => {
            assert_eq!(content, "你好");
            assert!(reasoning.is_empty());
        }
        other => panic!(
            "output_text.delta 必须产出 Delta，实际 Ignore={} Terminal={}",
            matches!(other, ResponsesSse::Ignore),
            matches!(other, ResponsesSse::Terminal(_))
        ),
    }
    for kind in [
        "response.reasoning_summary_text.delta",
        "response.reasoning_text.delta",
    ] {
        let line = format!(r#"data: {{"type":"{kind}","delta":"想一想"}}"#);
        match parse_responses_sse_line(&line).expect("parse") {
            ResponsesSse::Delta { content, reasoning } => {
                assert!(content.is_empty(), "推理增量不得混进正文");
                assert_eq!(reasoning, "想一想", "{kind}");
            }
            other => panic!(
                "{kind} 必须产出 Delta，Ignore={}",
                matches!(other, ResponsesSse::Ignore)
            ),
        }
    }
}

#[test]
fn sse_completed_is_terminal() {
    let line =
        r#"data: {"type":"response.completed","response":{"status":"completed","output":[]}}"#;
    match parse_responses_sse_line(line).expect("parse") {
        ResponsesSse::Terminal(o) => assert_eq!(o.status.as_deref(), Some("completed")),
        other => panic!(
            "期望 Terminal，实际 {}",
            matches!(other, ResponsesSse::Ignore)
        ),
    }
}

#[test]
fn sse_error_event_is_failed() {
    let line = r#"data: {"type":"error","code":"rate_limit","message":"slow down"}"#;
    match parse_responses_sse_line(line).expect("parse") {
        ResponsesSse::Failed(e) => {
            let s = format!("{e}");
            assert!(
                s.contains("rate_limit") && s.contains("slow down"),
                "错误需带出 code/message：{s}"
            );
        }
        _ => panic!("error 事件必须判为 Failed"),
    }
}

/// **核心守卫**：流内限流必须落到 `ModelRateLimited`，不得退化为 `Internal`
///
/// 退化的后果远比「文案不对」严重：`Internal` 不被 `is_model_error()` 认可，
/// AOP 消费者会按普通故障 nack 重投（见 `src/consumer/message.rs`）——在上游限流
/// 期间反复重试等于火上浇油，且**不会通知用户**；而 HTTP 429 路径是「不重试 +
/// 告知用户」。同一故障两种行为，由本组用例锁死为同口径。
#[test]
fn sse_error_event_rate_limit_maps_to_model_rate_limited() {
    let line = r#"data: {"type":"error","code":"rate_limit_exceeded","message":"slow down"}"#;
    match parse_responses_sse_line(line).expect("parse") {
        ResponsesSse::Failed(e) => {
            assert!(
                matches!(e.code_enum(), ErrorCode::ModelRateLimited),
                "流内限流必须归为 ModelRateLimited，实际 {:?}",
                e.code()
            );
            assert!(e.is_model_error(), "限流必须被识别为模型类错误");
            assert!(e.is_retryable(), "限流可重试");
        }
        _ => panic!("error 事件必须判为 Failed"),
    }
}

/// 流内 `response.failed` 事件同样是限流入口，与 `error` 事件同口径
#[test]
fn sse_response_failed_rate_limit_maps_to_model_rate_limited() {
    let line = r#"data: {"type":"response.failed","response":{"status":"failed","error":{"code":"rate_limit","message":"quota"}}}"#;
    match parse_responses_sse_line(line).expect("parse") {
        ResponsesSse::Failed(e) => {
            assert!(
                matches!(e.code_enum(), ErrorCode::ModelRateLimited),
                "response.failed 限流必须归为 ModelRateLimited，实际 {:?}",
                e.code()
            );
        }
        _ => panic!("response.failed 必须判为 Failed"),
    }
}

/// 非流式 / 终态 `status:"failed"` 是两条访问模式的汇合点，同样不得漏判
#[tokio::test]
async fn non_stream_failed_status_rate_limit_maps_to_model_rate_limited() {
    let o = obj(json!({
        "status": "failed",
        "error": {"code": "rate_limit", "message": "quota exceeded"}
    }));
    let e = parse_response_object(&ctx(), o).expect_err("failed 必须失败");
    assert!(
        matches!(e.code_enum(), ErrorCode::ModelRateLimited),
        "非流式 failed 限流必须归为 ModelRateLimited，实际 {:?}",
        e.code()
    );
    assert!(e.is_model_error(), "限流必须被识别为模型类错误");
}

/// 反向护栏：非限流错误**不得**被误判为限流（否则会错误地改变 AOP 的重投语义）
#[test]
fn sse_error_event_non_rate_limit_stays_internal() {
    let line = r#"data: {"type":"error","code":"server_error","message":"boom"}"#;
    match parse_responses_sse_line(line).expect("parse") {
        ResponsesSse::Failed(e) => {
            assert!(
                matches!(e.code_enum(), ErrorCode::Internal),
                "非限流错误不得被误判为限流，实际 {:?}",
                e.code()
            );
            assert!(!e.is_model_error());
        }
        _ => panic!("error 事件必须判为 Failed"),
    }
}

/// **核心守卫**：流在中途断掉且无终态事件时，不得返回半截结果
#[tokio::test]
async fn stream_without_terminal_event_fails() {
    let s = stream_of(vec![
        "event: response.output_text.delta\n".to_string(),
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"半截内容\"}\n".to_string(),
    ]);
    let e = consume_responses_stream(s, IDLE)
        .await
        .expect_err("连接中途断开必须显式失败");
    assert!(format!("{e}").contains("terminal"), "错误需说明缺终态：{e}");
    // 缺口态＝中途断流：打 transient 标（可同轮重试），ErrorCode 仍是 Internal
    assert!(
        crate::pkg::provider::is_transient_error(&e),
        "responses mid-stream cut must be marked transient: {e}"
    );
}

#[tokio::test]
async fn stream_completed_returns_object() {
    let s = stream_of(vec![
        "data: {\"type\":\"response.created\",\"response\":{}}\n".to_string(),
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n".to_string(),
        concat!(
            r#"data: {"type":"response.completed","response":{"status":"completed","#,
            r#""output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}],"#,
            r#""usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}"#,
            "\n"
        )
        .to_string(),
        "data: [DONE]\n".to_string(),
    ]);
    let o = consume_responses_stream(s, IDLE).await.expect("ok");
    assert_eq!(o.status.as_deref(), Some("completed"));
    match parse_response_object(&ctx(), o).expect("ok") {
        ThinkResult::Final { content, .. } => assert_eq!(content, "ok"),
        other => panic!("期望 Final，实际 {other:?}"),
    }
}

#[tokio::test]
async fn stream_failed_event_fails() {
    let s = stream_of(vec![
        r#"data: {"type":"response.failed","response":{"status":"failed","error":{"code":"x","message":"y"}}}"#
            .to_string()
            + "\n",
    ]);
    let e = consume_responses_stream(s, IDLE)
        .await
        .expect_err("failed 事件必须失败");
    assert!(format!("{e}").contains("y"), "{e}");
}

// ==================== 神经通路：逐条回填 Delta ====================

/// 语义增量逐条回调（含推理摘要）；终态仍返回 envelope
#[tokio::test]
async fn stream_with_emits_semantic_deltas_and_returns_terminal() {
    let s = stream_of(vec![
        "data: {\"type\":\"response.created\",\"response\":{}}\n".to_string(),
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"你\"}\n".to_string(),
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"想\"}\n".to_string(),
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"好\"}\n".to_string(),
        "data: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"{}\"}\n"
            .to_string(),
        concat!(
            r#"data: {"type":"response.completed","response":{"status":"completed","#,
            r#""output":[{"type":"message","content":[{"type":"output_text","text":"你好"}]}],"#,
            r#""usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}"#,
            "\n"
        )
        .to_string(),
        "data: [DONE]\n".to_string(),
    ]);
    let mut deltas: Vec<(String, String)> = Vec::new();
    let end = consume_responses_stream_with(s, IDLE, None, &mut |event| {
        if let ResponsesStreamEvent::Delta { content, reasoning } = event {
            deltas.push((content, reasoning));
        }
    })
    .await;
    match end {
        ResponsesStreamEnd::Done(obj) => {
            assert_eq!(obj.status.as_deref(), Some("completed"));
            match parse_response_object(&ctx(), obj).expect("终态可装配") {
                ThinkResult::Final { content, .. } => assert_eq!(content, "你好"),
                other => panic!("期望 Final，实际 {other:?}"),
            }
        }
        _ => panic!("应收到终态 envelope"),
    }
    assert_eq!(
        deltas,
        vec![
            ("你".to_string(), String::new()),
            (String::new(), "想".to_string()),
            ("好".to_string(), String::new()),
        ],
        "只有语义增量回调：created / tool_call_arguments.delta / [DONE] 不回调"
    );
}

/// 流里没有终态就断开 → Failed（携带 terminal 文案）；已到达的增量仍回调
#[tokio::test]
async fn stream_with_connection_cut_is_failed() {
    let s = stream_of(vec![
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"半截\"}\n".to_string(),
    ]);
    let mut seen = 0usize;
    let end = consume_responses_stream_with(s, IDLE, None, &mut |event| {
        if matches!(event, ResponsesStreamEvent::Delta { .. }) {
            seen += 1;
        }
    })
    .await;
    match end {
        ResponsesStreamEnd::Failed(e) => {
            assert!(format!("{e}").contains("terminal"), "{e}");
        }
        _ => panic!("连接中途断开必须 Failed"),
    }
    assert_eq!(
        seen, 1,
        "已到达的增量仍要回调（增量是展示流，不是终态承诺）"
    );
}

// ==================== Responses 神经通路端到端 ====================

use crate::pkg::neuro::{NeuralCenter, NeuralControl, NeuralSignal, SignalKind};

fn provider_with_base(base_url: String) -> ModelProviderPo {
    ModelProviderPo {
        id: "prov_resp".to_string(),
        name: "resp".to_string(),
        provider_type: common::enums::ProviderType::OpenAI,
        model_name: "gpt-responses".to_string(),
        capability: common::enums::ModelCapability::Agent,
        api_key: "sk-test".to_string(),
        base_url: Some(base_url),
        description: None,
        config: "{}".to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "tester".to_string(),
        modified_by: "tester".to_string(),
        created_at: 0,
        updated_at: 0,
    }
}

fn responses_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// 单连接本地 HTTP 服务：回一段固定的 Responses SSE 流
fn spawn_responses_sse_server(body: String) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
    });
    (format!("http://{addr}"), handle)
}

fn responses_sse_body() -> String {
    concat!(
        "data: {\"type\":\"response.created\",\"response\":{}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"你好\"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"，世界\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",",
        "\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"你好，世界\"}]}],",
        "\"usage\":{\"input_tokens\":3,\"output_tokens\":4,\"total_tokens\":7}}}\n\n",
        "data: [DONE]\n\n",
    )
    .to_string()
}

fn start_control() -> NeuralControl {
    NeuralControl::Start {
        messages: Vec::new(),
        tools: Vec::new(),
        options: crate::models::cortex_types::ModelCallOptions::default(),
    }
}

/// **核心守卫（B2a）**：Responses 神经通道逐条回填 Delta；终态与聚合路径逐字段等价
#[tokio::test]
async fn responses_channel_emits_deltas_and_matches_aggregate_result() {
    // 同一段 SSE 流：第一条连接走聚合 call_responses，第二条走神经通道
    let body = responses_sse_body();
    let (base_url, server_agg) = spawn_responses_sse_server(body.clone());
    let provider_agg = provider_with_base(base_url);
    let aggregate = call_responses(
        ctx(),
        &responses_client(),
        &provider_agg,
        &[],
        &[],
        &crate::models::cortex_types::ModelCallOptions::default(),
    )
    .await
    .expect("聚合路径应成功");
    server_agg.join().unwrap();

    let (base_url, server_chan) = spawn_responses_sse_server(body);
    let provider_chan = provider_with_base(base_url);
    let (mut center, executor) = NeuralCenter::new();
    let mut all_rx = center.subscribe(&[]);
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_responses_channel_with_idle(
            ctx(),
            &responses_client(),
            &provider_chan,
            executor,
            IDLE,
        )
        .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let result = center.run().await.expect("通道应返回 Completed");
    worker.await.unwrap();
    server_chan.join().unwrap();

    let mut kinds = Vec::new();
    let mut content = String::new();
    while let Some(signal) = all_rx.recv().await {
        kinds.push(signal.kind());
        if let NeuralSignal::Delta { content: c, .. } = signal {
            content.push_str(&c);
        }
    }
    assert_eq!(kinds.first(), Some(&SignalKind::Started));
    assert!(kinds.contains(&SignalKind::Delta), "必须回填 Delta 增量");
    assert_eq!(kinds.last(), Some(&SignalKind::Completed));
    assert_eq!(content, "你好，世界", "增量拼接后等于完整正文");
    assert_eq!(
        format!("{aggregate:?}"),
        format!("{result:?}"),
        "终态结果必须与改造前（聚合路径）逐字段等价"
    );
}

/// 取消：`Cancel` 后通道回填 Failed(Cancelled)，不再等终态
#[tokio::test]
async fn responses_channel_cancel_emits_failed_cancelled() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes());
        let _ = stream
            .write_all(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"first\"}\n\n");
        let _ = stream.flush();
        // 挂住不回终态：让取消先到
        std::thread::sleep(Duration::from_millis(600));
    });
    let provider = provider_with_base(format!("http://{addr}"));
    let (mut center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let mut delta_rx = center.subscribe(&[SignalKind::Delta]);
    let worker = tokio::spawn(async move {
        call_responses_channel_with_idle(
            ctx(),
            &responses_client(),
            &provider,
            executor,
            Duration::from_secs(5),
        )
        .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let cancel = async {
        assert!(delta_rx.recv().await.is_some(), "应收到首个 Delta");
        control_tx.send(NeuralControl::Cancel).await.unwrap();
    };
    let (_, run) = tokio::join!(cancel, center.run());
    worker.await.unwrap();
    server.join().unwrap();
    assert!(
        matches!(run, Err(crate::pkg::neuro::NeuralFailure::Cancelled)),
        "取消后必须收敛为 Cancelled，实际 {run:?}"
    );
}

/// 空闲超时：流挂住超过 idle ⇒ Failed(Timeout)，带 provider/model 现场
#[tokio::test]
async fn responses_channel_idle_timeout_emits_timeout() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        let _ = stream
            .write_all(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n");
        let _ = stream.flush();
        std::thread::sleep(Duration::from_millis(300));
    });
    let provider = provider_with_base(format!("http://{addr}"));
    let (center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_responses_channel_with_idle(
            ctx(),
            &responses_client(),
            &provider,
            executor,
            Duration::from_millis(80),
        )
        .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let run = center.run().await;
    worker.await.unwrap();
    server.join().unwrap();
    match run {
        Err(crate::pkg::neuro::NeuralFailure::Timeout(info)) => {
            assert_eq!(info.source, crate::pkg::neuro::TimeoutSource::Protocol);
            assert_eq!(info.last_signal, Some(SignalKind::Delta));
        }
        other => panic!("应判空闲超时，实际 {other:?}"),
    }
}

// ==================== function_call 流式就绪（ToolCallReady） ====================

/// 拼一个 Responses SSE 行（data: <json>）
fn sse(v: serde_json::Value) -> String {
    format!("data: {v}\n")
}

/// 收集一次流式消费里的 ToolCallReady 事件
async fn collect_ready(
    chunks: Vec<String>,
) -> (
    Vec<crate::models::cortex_types::ToolCallRequest>,
    ResponsesStreamEnd,
) {
    let s = stream_of(chunks);
    let mut ready = Vec::new();
    let end = consume_responses_stream_with(s, IDLE, None, &mut |event| {
        if let ResponsesStreamEvent::ToolCallReady(call) = event {
            ready.push(call);
        }
    })
    .await;
    (ready, end)
}

fn completed_line(output: serde_json::Value) -> String {
    sse(serde_json::json!({
        "type": "response.completed",
        "response": { "status": "completed", "output": output }
    }))
}

/// C1：arguments 闭合的那一刻发出 ToolCallReady（恰好一次），后续分片不重发
#[tokio::test]
async fn function_call_arguments_close_emits_tool_call_ready() {
    let chunks = vec![
        sse(serde_json::json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {
                "type": "function_call",
                "id": "fc_1",
                "call_id": "call_1",
                "name": "get_weather",
                "arguments": ""
            }
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_1",
            "output_index": 0,
            "delta": "{\"city\":"
        })),
        // 到这里还不闭合（JSON 半截）→ 不应有 ToolCallReady
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_1",
            "output_index": 0,
            "delta": "\"SF\"}"
        })),
        // 闭合后再来分片也不应重发
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_1",
            "output_index": 0,
            "delta": " "
        })),
        completed_line(serde_json::json!([
            {"type": "function_call", "call_id": "call_1", "name": "get_weather", "arguments": "{\"city\":\"SF\"}"}
        ])),
    ];
    let (ready, end) = collect_ready(chunks).await;
    assert!(matches!(end, ResponsesStreamEnd::Done(_)), "应收到终态");
    assert_eq!(ready.len(), 1, "一个槽位只发一次 ToolCallReady：{ready:?}");
    assert_eq!(ready[0].id, "call_1");
    assert_eq!(ready[0].name, "get_weather");
    assert_eq!(ready[0].arguments, serde_json::json!({"city": "SF"}));
}

/// C1 反例：arguments 永远拼不成合法 JSON → 零 ToolCallReady（终态兜底）
#[tokio::test]
async fn invalid_arguments_json_never_emit_tool_call_ready() {
    let chunks = vec![
        sse(serde_json::json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "t", "arguments": ""}
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_1",
            "output_index": 0,
            "delta": "{\"city\":"
        })),
        completed_line(serde_json::json!([
            {"type": "function_call", "call_id": "call_1", "name": "t", "arguments": "{\"city\":"}
        ])),
    ];
    let (ready, end) = collect_ready(chunks).await;
    assert!(matches!(end, ResponsesStreamEnd::Done(_)));
    assert!(
        ready.is_empty(),
        "JSON 未闭合不得发 ToolCallReady：{ready:?}"
    );
}

/// C2：多个 function_call 交错分片（无 index 语义，靠 item_id / output_index 归并）不得串参
#[tokio::test]
async fn parallel_function_calls_do_not_mix_arguments() {
    let chunks = vec![
        sse(serde_json::json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc_a", "call_id": "call_a", "name": "tool_a", "arguments": ""}
        })),
        sse(serde_json::json!({
            "type": "response.output_item.added", "output_index": 1,
            "item": {"type": "function_call", "id": "fc_b", "call_id": "call_b", "name": "tool_b", "arguments": ""}
        })),
        // 交错分片
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "item_id": "fc_a", "output_index": 0, "delta": "{\"a\":"
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "item_id": "fc_b", "output_index": 1, "delta": "{\"b\":"
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "item_id": "fc_b", "output_index": 1, "delta": "2}"
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "item_id": "fc_a", "output_index": 0, "delta": "1}"
        })),
        completed_line(serde_json::json!([
            {"type": "function_call", "call_id": "call_a", "name": "tool_a", "arguments": "{\"a\":1}"},
            {"type": "function_call", "call_id": "call_b", "name": "tool_b", "arguments": "{\"b\":2}"}
        ])),
    ];
    let (ready, end) = collect_ready(chunks).await;
    assert!(matches!(end, ResponsesStreamEnd::Done(_)));
    assert_eq!(ready.len(), 2, "两个槽位各发一次：{ready:?}");
    let by_id: std::collections::HashMap<&str, &crate::models::cortex_types::ToolCallRequest> =
        ready.iter().map(|c| (c.id.as_str(), c)).collect();
    assert_eq!(by_id["call_a"].name, "tool_a");
    assert_eq!(by_id["call_a"].arguments, serde_json::json!({"a": 1}));
    assert_eq!(by_id["call_b"].name, "tool_b");
    assert_eq!(by_id["call_b"].arguments, serde_json::json!({"b": 2}));
}

/// C2 兜底路径：事件不带 item_id，仅凭 output_index 归并
#[tokio::test]
async fn parallel_function_calls_fall_back_to_output_index_when_item_id_missing() {
    let chunks = vec![
        sse(serde_json::json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc_a", "call_id": "call_a", "name": "tool_a", "arguments": ""}
        })),
        sse(serde_json::json!({
            "type": "response.output_item.added", "output_index": 1,
            "item": {"type": "function_call", "id": "fc_b", "call_id": "call_b", "name": "tool_b", "arguments": ""}
        })),
        // 无 item_id，只有 output_index
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "output_index": 1, "delta": "{\"b\":2}"
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "output_index": 0, "delta": "{\"a\":1}"
        })),
        completed_line(serde_json::json!([
            {"type": "function_call", "call_id": "call_a", "name": "tool_a", "arguments": "{\"a\":1}"},
            {"type": "function_call", "call_id": "call_b", "name": "tool_b", "arguments": "{\"b\":2}"}
        ])),
    ];
    let (ready, end) = collect_ready(chunks).await;
    assert!(matches!(end, ResponsesStreamEnd::Done(_)));
    let by_id: std::collections::HashMap<&str, &crate::models::cortex_types::ToolCallRequest> =
        ready.iter().map(|c| (c.id.as_str(), c)).collect();
    assert_eq!(by_id["call_a"].arguments, serde_json::json!({"a": 1}));
    assert_eq!(by_id["call_b"].arguments, serde_json::json!({"b": 2}));
}

/// C1 的另一条入口：`function_call_arguments.done`（整段定稿）也能闭合
#[tokio::test]
async fn function_call_arguments_done_emits_tool_call_ready() {
    let chunks = vec![
        sse(serde_json::json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "get_weather", "arguments": ""}
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.done", "item_id": "fc_1", "output_index": 0,
            "arguments": "{\"city\":\"SF\"}"
        })),
        completed_line(serde_json::json!([
            {"type": "function_call", "call_id": "call_1", "name": "get_weather", "arguments": "{\"city\":\"SF\"}"}
        ])),
    ];
    let (ready, end) = collect_ready(chunks).await;
    assert!(matches!(end, ResponsesStreamEnd::Done(_)));
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].arguments, serde_json::json!({"city": "SF"}));
}

/// message / reasoning 的 output_item.* 仍是 Ignore（不建 function_call 槽）
#[test]
fn non_function_call_output_items_stay_ignored() {
    for kind in ["message", "reasoning"] {
        let line = format!(
            "data: {{\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{{\"type\":\"{kind}\",\"id\":\"x\"}}}}"
        );
        assert!(
            matches!(
                parse_responses_sse_line(&line).expect("parse"),
                ResponsesSse::Ignore
            ),
            "{kind} 的 output_item 仍应忽略"
        );
    }
}

/// C3：神经通道端到端 —— 流式先 ToolCall，再 Completed；终态 ThinkResult 逐字段等价
#[tokio::test]
async fn responses_channel_tool_call_ready_precedes_completed() {
    let body = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,",
        "\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",",
        "\"name\":\"get_weather\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",",
        "\"output_index\":0,\"delta\":\"{\\\"city\\\":\\\"SF\\\"}\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",",
        "\"output\":[{\"type\":\"function_call\",\"call_id\":\"call_1\",",
        "\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"SF\\\"}\"}]}}\n\n",
        "data: [DONE]\n\n",
    )
    .to_string();
    let (base_url, server) = spawn_responses_sse_server(body);
    let provider = provider_with_base(base_url);
    let (mut center, executor) = NeuralCenter::new();
    let mut all_rx = center.subscribe(&[]);
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_responses_channel_with_idle(ctx(), &responses_client(), &provider, executor, IDLE)
            .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let result = center.run().await.expect("通道应返回 Completed");
    worker.await.unwrap();
    server.join().unwrap();

    let mut kinds = Vec::new();
    while let Some(signal) = all_rx.recv().await {
        kinds.push(signal.kind());
    }
    assert_eq!(
        kinds,
        vec![
            SignalKind::Started,
            SignalKind::ToolCall,
            SignalKind::Completed
        ],
        "ToolCallReady 必须早于 Completed：{kinds:?}"
    );
    match result {
        ThinkResult::ToolCall { tool_calls, .. } => {
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].id, "call_1");
            assert_eq!(tool_calls[0].name, "get_weather");
            assert_eq!(tool_calls[0].arguments, serde_json::json!({"city": "SF"}));
        }
        other => panic!("终态应为 ToolCall，实际 {other:?}"),
    }
}

/// C1 时序证据：无终态事件时，闭合 delta 也已发出 ToolCallReady
/// （证明信号来自「参数闭合那一刻」，不是等到终态才补发）
#[tokio::test]
async fn tool_call_ready_is_emitted_at_closure_before_terminal() {
    let chunks = vec![
        sse(serde_json::json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "t", "arguments": ""}
        })),
        sse(serde_json::json!({
            "type": "response.function_call_arguments.delta", "item_id": "fc_1",
            "output_index": 0, "delta": "{\"a\":1}"
        })),
        // 故意不发 response.completed：流被截断
    ];
    let (ready, end) = collect_ready(chunks).await;
    assert_eq!(
        ready.len(),
        1,
        "闭合 delta 到达即发 ToolCallReady：{ready:?}"
    );
    assert_eq!(ready[0].id, "call_1");
    assert!(
        matches!(end, ResponsesStreamEnd::Failed(_)),
        "无终态应判失败"
    );
}
