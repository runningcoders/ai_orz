//! A2A v1.0 JSON-RPC 协议实现（纯协议层）
//!
//! 统一由 `ExternalAgentProvider` 分发调用；联邦签名/任务令牌等编排留在 DAO。

use common::api::a2a::{
    A2aMessage, A2aMessageRole, A2aPart, A2aSendMessageParams, A2aTask, A2aTaskState,
    GetTaskParams, HEADER_A2A_VERSION, JsonRpcRequest, JsonRpcResponse, PROTOCOL_VERSION, methods,
};
use common::error::{Result, err};
use reqwest::Client;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

use super::a2a_parse::parse_send_message_result;

static REQUEST_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_request_id() -> Value {
    Value::Number(REQUEST_ID_COUNTER.fetch_add(1, Ordering::SeqCst).into())
}

/// 通用 A2A v1.0 JSON-RPC 调用
#[allow(clippy::too_many_arguments)]
pub(crate) async fn call_a2a_jsonrpc(
    http: &Client,
    endpoint: &str,
    auth_token: &Option<String>,
    federation_signing_key: Option<&str>,
    extra_header: Option<(&str, &str)>,
    method: &str,
    params: Value,
    context: &str,
) -> Result<Value> {
    let request = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        method: method.to_string(),
        params,
        id: next_request_id(),
    };
    let body = serde_json::to_vec(&request).map_err(|e| {
        err!(
            Internal,
            "{}: failed to serialize JSON-RPC request: {}",
            context,
            e
        )
    })?;

    let mut builder = http
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header(HEADER_A2A_VERSION, PROTOCOL_VERSION);

    if let Some(signing_key) = federation_signing_key {
        let path = crate::pkg::url_util::path_and_query(endpoint).ok_or_else(|| {
            err!(
                Internal,
                "{}: 无法解析 A2A 端点 path: {}",
                context,
                endpoint
            )
        })?;
        let signed =
            crate::pkg::crypto::did::sign_federation_request(signing_key, "POST", path, &body)?;
        builder = builder
            .header(
                common::constants::http_header::FEDERATION_KEY_ID,
                &signed.key_id,
            )
            .header(
                common::constants::http_header::FEDERATION_TIMESTAMP,
                signed.timestamp.to_string(),
            )
            .header(
                common::constants::http_header::FEDERATION_NONCE,
                signed.nonce,
            )
            .header(
                common::constants::http_header::FEDERATION_SIGNATURE,
                signed.signature,
            );
    }
    if let Some(token) = auth_token {
        builder = builder.bearer_auth(token);
    }
    if let Some((name, value)) = extra_header {
        builder = builder.header(name, value);
    }

    let response = builder
        .body(body)
        .send()
        .await
        .map_err(|e| err!(Internal, "{}: A2A HTTP request failed: {}", context, e))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(err!(
            Internal,
            "{}: A2A HTTP error {}: {}",
            context,
            status,
            body
        ));
    }
    let rpc_response: JsonRpcResponse = response.json().await.map_err(|e| {
        err!(
            Internal,
            "{}: failed to parse A2A JSON-RPC response: {}",
            context,
            e
        )
    })?;
    if let Some(rpc_error) = rpc_response.error {
        return Err(err!(
            Internal,
            "{}: A2A JSON-RPC error {}: {}",
            context,
            rpc_error.code,
            rpc_error.message
        ));
    }
    Ok(rpc_response.result.unwrap_or_default())
}

/// 构造 v1.0 SendMessage 参数
pub(crate) fn build_send_message_params(
    prompt: &str,
    metadata: Option<Value>,
) -> A2aSendMessageParams {
    let message = A2aMessage {
        message_id: common::id::A2aTaskId::generate().to_string(),
        role: A2aMessageRole::User,
        parts: vec![A2aPart::text(prompt)],
        context_id: None,
        task_id: None,
        metadata: None,
        extensions: vec![],
        reference_task_ids: vec![],
    };
    A2aSendMessageParams {
        message,
        configuration: None,
        metadata,
        tenant: None,
    }
}

/// 外包派单轮询间隔与默认上限（可由配置 `timeout_secs` 覆盖）
const A2A_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1000);
const DEFAULT_A2A_POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// 执行 A2A SendMessage 调用，提取交付文本（默认 600s 轮询上限）
pub async fn execute_a2a_send(
    http: &Client,
    agent_id: &str,
    endpoint: &str,
    auth_token: &Option<String>,
    prompt: &str,
) -> Result<String> {
    execute_a2a_send_with_timeout(
        http,
        agent_id,
        endpoint,
        auth_token,
        prompt,
        DEFAULT_A2A_POLL_TIMEOUT,
    )
    .await
}

/// 执行 A2A SendMessage 调用，按 `poll_timeout` 控制轮询上限
///
/// 对端返回 `TASK_STATE_SUBMITTED` / `TASK_STATE_WORKING` 时用 `GetTask` 轮询至终态，
/// 而不仅取首包文本；与联邦 DAO 的轮询语义保持一致。
pub async fn execute_a2a_send_with_timeout(
    http: &Client,
    agent_id: &str,
    endpoint: &str,
    auth_token: &Option<String>,
    prompt: &str,
    poll_timeout: std::time::Duration,
) -> Result<String> {
    let params = build_send_message_params(prompt, None);
    let params_value = serde_json::to_value(&params).map_err(|e| {
        err!(
            Internal,
            "Agent {}: failed to serialize params: {}",
            agent_id,
            e
        )
    })?;
    let context = format!("Agent {}", agent_id);
    let result = call_a2a_jsonrpc(
        http,
        endpoint,
        auth_token,
        None,
        None,
        methods::SEND_MESSAGE,
        params_value,
        &context,
    )
    .await?;
    let (text, task) = parse_send_message_result(&result);
    if let Some(text) = text {
        return Ok(text);
    }
    let Some(mut task) = task else {
        return Err(err!(
            Internal,
            "Agent {}: A2A response has no text content: {}",
            agent_id,
            result
        ));
    };

    let deadline = tokio::time::Instant::now() + poll_timeout;
    loop {
        let state = task.status.state;
        match state {
            A2aTaskState::Completed => {
                return super::a2a_parse::extract_text_from_task_result(
                    &serde_json::to_value(&task).unwrap_or_default(),
                )
                .ok_or_else(|| {
                    err!(
                        Internal,
                        "Agent {}: A2A task completed but has no text content",
                        agent_id
                    )
                });
            }
            A2aTaskState::Failed | A2aTaskState::Canceled | A2aTaskState::Rejected => {
                return Err(err!(
                    Internal,
                    "Agent {}: A2A task ended with state {:?}",
                    agent_id,
                    state
                ));
            }
            A2aTaskState::InputRequired | A2aTaskState::AuthRequired => {
                return Err(err!(
                    Internal,
                    "Agent {}: A2A task requires interaction ({:?})",
                    agent_id,
                    state
                ));
            }
            A2aTaskState::Submitted | A2aTaskState::Working | A2aTaskState::Unspecified => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(err!(
                Internal,
                "Agent {}: A2A task polling timed out after {}s",
                agent_id,
                poll_timeout.as_secs()
            ));
        }
        tokio::time::sleep(A2A_POLL_INTERVAL).await;
        task = fetch_a2a_task(http, endpoint, auth_token, &task.id).await?;
    }
}

/// 执行 A2A GetTask 调用，获取远程任务状态
pub async fn fetch_a2a_task(
    http: &Client,
    endpoint: &str,
    auth_token: &Option<String>,
    remote_task_id: &str,
) -> Result<A2aTask> {
    let params = GetTaskParams {
        id: remote_task_id.to_string(),
        history_length: None,
        metadata: None,
    };
    let params_value = serde_json::to_value(&params).map_err(|e| {
        err!(
            Internal,
            "Task {}: failed to serialize params: {}",
            remote_task_id,
            e
        )
    })?;
    let context = format!("Task {}", remote_task_id);
    let result = call_a2a_jsonrpc(
        http,
        endpoint,
        auth_token,
        None,
        None,
        methods::GET_TASK,
        params_value,
        &context,
    )
    .await?;
    serde_json::from_value(result).map_err(|e| {
        err!(
            Internal,
            "Task {}: failed to parse A2aTask: {}",
            remote_task_id,
            e
        )
    })
}
