//! JSON-RPC 2.0 入口（A2A v1.0）
//!
//! POST /a2a
//! 挂双模鉴权中间件（本地 JWT / 联邦 Ed25519 签名），解析 JSON-RPC 请求并按
//! PascalCase 方法名分发。RequestContext 通过 request_context_middleware 注入。

use axum::Extension;
use axum::http::HeaderMap;
use axum::response::Json;
use common::api::a2a::{
    A2aSendMessageParams, A2aSendMessageResponse, A2aTask, CancelTaskParams, GetTaskParams,
    JsonRpcRequest, JsonRpcResponse, PROTOCOL_VERSION, error_codes, methods,
};
use serde_json::Value;

use crate::handlers::a2a::{cancel_task, get_task, send_task};
use crate::pkg::RequestContext;

/// JSON-RPC 入口 handler
pub async fn handle_jsonrpc(
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    Json(req): Json<JsonRpcRequest>,
) -> Json<JsonRpcResponse> {
    let config = crate::config::get();

    if !config.a2a_server.enabled {
        return Json(JsonRpcResponse::error(
            req.id,
            error_codes::METHOD_NOT_FOUND,
            "A2A Server 未启用".to_string(),
        ));
    }

    if req.jsonrpc != "2.0" {
        return Json(JsonRpcResponse::error(
            req.id,
            error_codes::INVALID_REQUEST,
            "Unsupported JSON-RPC version".to_string(),
        ));
    }

    // A2A-Version 协商：缺省视为 1.0，显式声明非 1.0 则拒绝
    if let Some(version) = headers.get(common::api::a2a::HEADER_A2A_VERSION)
        && let Ok(v) = version.to_str()
        && !v.is_empty()
        && v != PROTOCOL_VERSION
    {
        return Json(JsonRpcResponse::error(
            req.id,
            error_codes::VERSION_NOT_SUPPORTED,
            format!("Unsupported A2A version: {v}, expected {PROTOCOL_VERSION}"),
        ));
    }

    let result = match req.method.as_str() {
        methods::SEND_MESSAGE => dispatch_send(ctx, req.params).await,
        methods::GET_TASK => dispatch_get(ctx, req.params).await,
        methods::CANCEL_TASK => dispatch_cancel(ctx, req.params).await,
        methods::GET_EXTENDED_AGENT_CARD => {
            let card = crate::handlers::a2a::agent_card::get_agent_card().await;
            Ok(serde_json::to_value(card.0).unwrap_or(Value::Null))
        }
        _ => {
            return Json(JsonRpcResponse::error(
                req.id,
                error_codes::METHOD_NOT_FOUND,
                format!("Method not found: {}", req.method),
            ));
        }
    };

    match result {
        Ok(value) => Json(JsonRpcResponse::success(req.id, value)),
        Err(e) => Json(JsonRpcResponse::error(
            req.id,
            error_codes::INTERNAL_ERROR,
            format!("{}", e),
        )),
    }
}

async fn dispatch_send(ctx: RequestContext, params: Value) -> common::error::Result<Value> {
    let params: A2aSendMessageParams = serde_json::from_value(params)
        .map_err(|e| common::error::Error::bad_request(format!("Invalid params: {}", e)))?;
    let task: A2aTask = send_task::handle_send_task(ctx, params).await?;
    let response = A2aSendMessageResponse {
        task: Some(task),
        message: None,
    };
    serde_json::to_value(response)
        .map_err(|e| common::error::Error::internal(format!("Serialize response failed: {}", e)))
}

async fn dispatch_get(ctx: RequestContext, params: Value) -> common::error::Result<Value> {
    let params: GetTaskParams = serde_json::from_value(params)
        .map_err(|e| common::error::Error::bad_request(format!("Invalid params: {}", e)))?;
    let task: A2aTask = get_task::handle_get_task(ctx, params).await?;
    serde_json::to_value(task)
        .map_err(|e| common::error::Error::internal(format!("Serialize task failed: {}", e)))
}

async fn dispatch_cancel(ctx: RequestContext, params: Value) -> common::error::Result<Value> {
    let params: CancelTaskParams = serde_json::from_value(params)
        .map_err(|e| common::error::Error::bad_request(format!("Invalid params: {}", e)))?;
    let task: A2aTask = cancel_task::handle_cancel_task(ctx, params).await?;
    serde_json::to_value(task)
        .map_err(|e| common::error::Error::internal(format!("Serialize task failed: {}", e)))
}
