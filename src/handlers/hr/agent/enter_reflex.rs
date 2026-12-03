//! Handler: POST /api/v1/hr/agents/{id}/enter-reflex - 进入反射模式
//!
//! 经 Domain 同时翻转正交状态位并确保常驻会话已启动；handler 不持有会话。

use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use crate::service::domain::runtime::mode::RuntimeModeOutcome;
use ai_orz_macros::generate_http_handler;
use common::api::{RuntimeModeRequest, RuntimeModeResponse};
use common::error::Result;

#[generate_http_handler]
pub async fn enter_reflex(
    ctx: RequestContext,
    params: RuntimeModeRequest,
) -> Result<RuntimeModeResponse> {
    let outcome = domain().enter_reflex(ctx, &params.id).await?;

    Ok(RuntimeModeResponse {
        agent_id: params.id,
        mode: outcome.mode().as_str().to_string(),
        message: match outcome {
            RuntimeModeOutcome::Entered => "已进入反射模式（快通道会话已启动）".to_string(),
            RuntimeModeOutcome::Unchanged(_) => "Agent 已处于反射模式".to_string(),
            RuntimeModeOutcome::Exited => unreachable!("enter_reflex 不会返回 Exited"),
        },
    })
}
