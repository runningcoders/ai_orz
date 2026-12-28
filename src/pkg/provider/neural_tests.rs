use super::*;
use crate::models::cortex_types::ModelCallOptions;
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::neuro::{NeuralCenter, NeuralControl, NeuralFailure, NeuralSignal, SignalKind};
use crate::pkg::provider::openai;
use crate::pkg::request_context_test_support::new_test_ctx;
use common::enums::{ModelCapability, ModelProviderStatus, ProviderType};
use std::io::{Read, Write};
use std::net::TcpListener;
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
