use super::*;
use crate::models::cortex_types::{ModelCallOptions, ThinkResult};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::neuro::{
    NeuralCenter, NeuralControl, NeuralFailure, NeuralSignal, SignalKind, TimeoutSource,
};
use crate::pkg::provider::openai;
use crate::pkg::request_context_test_support::new_test_ctx;
use common::enums::{ModelCapability, ModelProviderStatus, ProviderType};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

fn test_ctx() -> RequestContext {
    let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("lazy pool");
    new_test_ctx("test-user", pool)
}

fn provider(base_url: String) -> ModelProviderPo {
    ModelProviderPo {
        id: "prov_1".into(),
        name: "test-provider".into(),
        provider_type: ProviderType::OpenAI,
        model_name: "gpt-4o".into(),
        capability: ModelCapability::Agent,
        api_key: "sk-test".into(),
        base_url: Some(base_url),
        description: None,
        config: "{}".into(),
        status: ModelProviderStatus::Normal,
        created_by: "tester".into(),
        modified_by: "tester".into(),
        created_at: 0,
        updated_at: 0,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn start_control() -> NeuralControl {
    NeuralControl::Start {
        messages: Vec::new(),
        tools: Vec::new(),
        options: ModelCallOptions::default(),
    }
}

fn provider_with_config(base_url: String, config: &str) -> ModelProviderPo {
    ModelProviderPo {
        config: config.into(),
        ..provider(base_url)
    }
}

/// 读完一个 HTTP 请求的头部（到 `\r\n\r\n` 为止）
fn read_request_head(stream: &mut TcpStream) {
    let mut buf = [0u8; 4096];
    let mut seen: Vec<u8> = Vec::new();
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                seen.extend_from_slice(&buf[..n]);
                if seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
}

/// 按脚本分块写 SSE 的本地服务：每个 `(chunk, delay)` 先等 delay 再写 chunk。
fn spawn_scripted_sse_server(
    chunks: Vec<(String, Duration)>,
) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        read_request_head(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        let _ = stream.flush();
        for (chunk, delay) in chunks {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if stream.write_all(chunk.as_bytes()).is_err() {
                break;
            }
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), handle)
}

/// 延迟 delay 后才回一次性 JSON 响应的本地服务（non_stream 路径用）
fn spawn_delayed_json_server(
    body: String,
    delay: Duration,
) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        read_request_head(&mut stream);
        std::thread::sleep(delay);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    (format!("http://{addr}"), handle)
}

/// 回响应头后不再发任何字节的本地服务（触发协议层空闲超时）
fn spawn_stalled_sse_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        read_request_head(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        let _ = stream.flush();
        // 挂住不回字节：让协议层 idle 计时到点（客户端超时后会自行断开）
        std::thread::sleep(Duration::from_millis(300));
    });
    (format!("http://{addr}"), handle)
}

/// 一段只含 tool_calls arguments 分片的 SSE data 行（无 content / reasoning）
fn arguments_only_chunk(fragment: &str) -> String {
    let payload = serde_json::json!({
        "choices": [{
            "delta": {"tool_calls": [{"index": 0, "function": {"arguments": fragment}}]}
        }]
    });
    format!("data: {payload}\n\n")
}

/// 起一个一次性本地 SSE 服务，返回 base_url
fn spawn_sse_server(body: String, requests: usize) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), handle)
}

const SSE_TOOL_CALL: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"SF\\\"}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
    "data: [DONE]\n\n",
);

#[tokio::test]
async fn channel_signals_match_aggregate_result() {
    let (base_url, server) = spawn_sse_server(SSE_TOOL_CALL.to_string(), 2);
    let p = provider(base_url);
    let expected = openai::call_chat_completions(
        test_ctx(),
        &client(),
        &p,
        &[],
        &[],
        &ModelCallOptions::default(),
    )
    .await
    .expect("aggregate result");

    let (mut center, executor) = NeuralCenter::new();
    let mut all_rx = center.subscribe(&[]);
    let control_tx = center.control_sender();
    let p2 = p.clone();
    let worker = tokio::spawn(async move {
        call_chat_completions_channel(test_ctx(), &client(), &p2, executor).await;
    });
    control_tx.send(start_control()).await.unwrap();
    let result = center.run().await;
    worker.await.unwrap();
    server.join().unwrap();

    let mut kinds = Vec::new();
    while let Some(signal) = all_rx.recv().await {
        kinds.push(signal.kind());
    }
    let result = result.expect("channel result");
    assert_eq!(format!("{expected:?}"), format!("{result:?}"));
    assert_eq!(kinds.first(), Some(&SignalKind::Started));
    assert!(kinds.contains(&SignalKind::Delta));
    assert!(kinds.contains(&SignalKind::ToolCall));
    assert_eq!(kinds.last(), Some(&SignalKind::Completed));
}

#[tokio::test]
async fn truncated_stream_emits_failed_not_completed() {
    // 无 [DONE] 且无 finish_reason → check_stream_end 判截断
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
    let (base_url, server) = spawn_sse_server(body.to_string(), 1);
    let p = provider(base_url);
    let (mut center, executor) = NeuralCenter::new();
    let mut rx = center.subscribe(&[]);
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_chat_completions_channel(test_ctx(), &client(), &p, executor).await;
    });
    control_tx.send(start_control()).await.unwrap();
    assert!(center.run().await.is_err());
    worker.await.unwrap();
    server.join().unwrap();

    let mut got_failed = false;
    while let Some(signal) = rx.recv().await {
        if let NeuralSignal::Failed(failure) = &signal {
            assert!(matches!(
                failure,
                NeuralFailure::Error(_) | NeuralFailure::Truncated(_)
            ));
            got_failed = true;
        }
        assert!(!matches!(signal, NeuralSignal::Completed(_)));
    }
    assert!(got_failed);
}

#[tokio::test]
async fn cancel_before_start_emits_cancelled() {
    let (mut center, executor) = NeuralCenter::new();
    let mut rx = center.subscribe(&[]);
    let control_tx = center.control_sender();
    let p = provider("http://127.0.0.1:1".into());
    let worker = tokio::spawn(async move {
        call_chat_completions_channel(test_ctx(), &client(), &p, executor).await;
    });
    control_tx.send(NeuralControl::Cancel).await.unwrap();
    assert!(center.run().await.is_err());
    worker.await.unwrap();
    assert!(matches!(
        rx.recv().await,
        Some(NeuralSignal::Failed(NeuralFailure::Cancelled))
    ));
}

#[tokio::test]
async fn cancel_during_stream_stops_waiting_early() {
    // 服务发首块后静默 3s；上层收到 Delta 立刻取消，应在 1s 内结束
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"second\"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ =
                stream.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_secs(3));
            let _ = stream.write_all(body.as_bytes());
        }
    });

    let p = provider(format!("http://{addr}"));
    let (mut center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let mut delta_rx = center.subscribe(&[SignalKind::Delta]);
    let worker = tokio::spawn(async move {
        call_chat_completions_channel(test_ctx(), &client(), &p, executor).await;
    });
    control_tx.send(start_control()).await.unwrap();

    let started = Instant::now();
    let recv_delta = async {
        assert!(delta_rx.recv().await.is_some());
        control_tx.send(NeuralControl::Cancel).await.unwrap();
    };
    let run = center.run();
    let (_, result) = tokio::join!(recv_delta, run);
    let elapsed = started.elapsed();
    worker.await.unwrap();
    server.join().unwrap();
    assert!(
        elapsed < Duration::from_secs(2),
        "取消未及时生效: {elapsed:?}"
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn cancel_during_waiting_headers_stops_early() {
    // 服务端收到请求后先睡 2s 才回响应头：模拟首字节慢的模型
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            std::thread::sleep(Duration::from_secs(2));
            let body = "data: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let p = provider(format!("http://{addr}"));
    let (mut center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let mut started_rx = center.subscribe(&[SignalKind::Started]);
    let worker = tokio::spawn(async move {
        call_chat_completions_channel(test_ctx(), &client(), &p, executor).await;
    });
    control_tx.send(start_control()).await.unwrap();

    let cancel = async {
        assert!(started_rx.recv().await.is_some());
        let at = Instant::now();
        control_tx.send(NeuralControl::Cancel).await.unwrap();
        at
    };
    let (cancel_at, result) = tokio::join!(cancel, center.run());
    assert!(result.is_err());
    worker.await.unwrap();
    assert!(
        cancel_at.elapsed() < Duration::from_secs(1),
        "等待响应头期间取消未及时生效: {:?}",
        cancel_at.elapsed()
    );
}

#[tokio::test]
async fn long_tool_call_arguments_stream_within_idle_is_not_timeout() {
    // 8 个 arguments 分片 chunk（content / reasoning 均空）每 20ms 一个，
    // 总时长 ~220ms 远大于 idle 60ms：只要「流在动」就不得被空闲判定杀掉。
    let mut chunks: Vec<(String, Duration)> = Vec::new();
    let first = serde_json::json!({
        "choices": [{"delta": {"tool_calls": [{
            "index": 0,
            "id": "call_1",
            "function": {"name": "write_file", "arguments": "{\"path\":\"a.txt\",\"content\":\""}
        }]}}]
    });
    chunks.push((format!("data: {first}\n\n"), Duration::ZERO));
    for _ in 0..8 {
        chunks.push((arguments_only_chunk("x"), Duration::from_millis(20)));
    }
    chunks.push((arguments_only_chunk("\"}"), Duration::from_millis(20)));
    let finish = serde_json::json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]});
    chunks.push((format!("data: {finish}\n\n"), Duration::from_millis(20)));
    chunks.push(("data: [DONE]\n\n".to_string(), Duration::from_millis(20)));

    let (base_url, server) = spawn_scripted_sse_server(chunks);
    let p = provider(base_url);
    let (center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_chat_completions_channel_with_idle(
            test_ctx(),
            &client(),
            &p,
            executor,
            Duration::from_millis(60),
        )
        .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let started = Instant::now();
    let result = center.run().await.expect("长 tool_call 参数分片流不得超时");
    let elapsed = started.elapsed();
    worker.await.unwrap();
    server.join().unwrap();

    assert!(
        elapsed >= Duration::from_millis(150),
        "用例有效性：总时长须明显超过 idle，实际 {elapsed:?}"
    );
    match result {
        ThinkResult::ToolCall { tool_calls, .. } => {
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].name, "write_file");
            assert_eq!(tool_calls[0].arguments["content"], "xxxxxxxx");
        }
        other => panic!("应得到 ToolCall，实际 {other:?}"),
    }
}

#[tokio::test]
async fn non_stream_wait_longer_than_idle_is_not_killed() {
    // non_stream：响应延迟 200ms 才回（> idle 60ms），不得被任何空闲判定杀掉
    let body = r#"{"choices":[{"message":{"content":"slow but fine"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#.to_string();
    let (base_url, server) = spawn_delayed_json_server(body, Duration::from_millis(200));
    let p = provider_with_config(base_url, r#"{"access_mode":"non_stream"}"#);
    let (center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_chat_completions_channel_with_idle(
            test_ctx(),
            &client(),
            &p,
            executor,
            Duration::from_millis(60),
        )
        .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let started = Instant::now();
    let result = center.run().await.expect("non_stream 不得被空闲判定杀掉");
    let elapsed = started.elapsed();
    worker.await.unwrap();
    server.join().unwrap();

    assert!(
        elapsed >= Duration::from_millis(180),
        "用例有效性：等待须明显超过 idle，实际 {elapsed:?}"
    );
    assert!(
        matches!(result, ThinkResult::Final { ref content, .. } if content == "slow but fine"),
        "应得到 Final(\"slow but fine\")"
    );
}

#[tokio::test]
async fn timeout_carries_observability_fields() {
    // 服务端回响应头后不再发字节：协议层 idle 40ms 到点，携带超时现场
    let (base_url, server) = spawn_stalled_sse_server();
    let p = provider(base_url);
    let (center, executor) = NeuralCenter::new();
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_chat_completions_channel_with_idle(
            test_ctx(),
            &client(),
            &p,
            executor,
            Duration::from_millis(40),
        )
        .await;
    });
    control_tx.send(start_control()).await.unwrap();
    let failure = center.run().await.expect_err("挂住的流必须超时");
    worker.await.unwrap();
    server.join().unwrap();

    let NeuralFailure::Timeout(info) = &failure else {
        panic!("应返回 Timeout，实际 {failure:?}");
    };
    assert_eq!(info.source, TimeoutSource::Protocol);
    assert!(
        info.idle >= Duration::from_millis(40),
        "idle={:?}",
        info.idle
    );
    assert_eq!(info.last_signal, Some(SignalKind::Started));
    assert_eq!(info.provider_id.as_deref(), Some("prov_1"));
    assert_eq!(info.model.as_deref(), Some("gpt-4o"));
    let display = failure.to_string();
    assert!(display.contains("神经通路超时"), "display: {display}");
    assert!(display.contains("协议层"), "display: {display}");
    assert!(display.contains("prov_1"), "display: {display}");
    assert!(display.contains("gpt-4o"), "display: {display}");
}

/// C6：无 index 的 tool_call delta（provider 不规范）⇒ 不发 `ToolCallReady`
/// （`saw_index_less_tool_call` 保守规则），终态仍完整带回 tool_calls（不回归）
#[tokio::test]
async fn index_less_tool_call_deltas_never_emit_tool_call_ready() {
    // 两个 chunk 的 tool_calls 都不带 index，参数在第二个 chunk 闭合
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_1\",\"function\":{\"arguments\":\"\\\"SF\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (base_url, server) = spawn_sse_server(body.to_string(), 1);
    let p = provider(base_url);
    let (mut center, executor) = NeuralCenter::new();
    let mut all_rx = center.subscribe(&[]);
    let control_tx = center.control_sender();
    let worker = tokio::spawn(async move {
        call_chat_completions_channel(test_ctx(), &client(), &p, executor).await;
    });
    control_tx.send(start_control()).await.unwrap();
    let result = center.run().await.expect("终态应完整");
    worker.await.unwrap();
    server.join().unwrap();

    let mut kinds = Vec::new();
    while let Some(signal) = all_rx.recv().await {
        kinds.push(signal.kind());
    }
    assert!(
        !kinds.contains(&SignalKind::ToolCall),
        "无 index 的 tool_call delta 保守跳过就绪信号（saw_index_less_tool_call）：{kinds:?}"
    );
    match result {
        ThinkResult::ToolCall { tool_calls, .. } => {
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].id, "call_1");
            assert_eq!(tool_calls[0].arguments, serde_json::json!({"city": "SF"}));
        }
        other => panic!("终态应仍为 ToolCall，实际 {other:?}"),
    }
}
