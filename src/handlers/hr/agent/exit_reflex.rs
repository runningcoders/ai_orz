//! Handler: POST /api/v1/hr/agents/{id}/exit-reflex - 退出反射模式
//!
//! 只清正交状态位；正在进行的慢通道思考不受影响。

use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use crate::service::domain::runtime::mode::RuntimeModeOutcome;
use ai_orz_macros::generate_http_handler;
use common::api::{RuntimeModeRequest, RuntimeModeResponse};
use common::error::Result;

#[generate_http_handler]
pub async fn exit_reflex(
    ctx: RequestContext,
    params: RuntimeModeRequest,
) -> Result<RuntimeModeResponse> {
    let outcome = domain().exit_reflex(ctx, &params.id).await?;

    Ok(RuntimeModeResponse {
        agent_id: params.id,
        mode: outcome.mode().as_str().to_string(),
        message: match &outcome {
            RuntimeModeOutcome::Exited => "已退出反射模式，回到常规模式".to_string(),
            RuntimeModeOutcome::Unchanged(_) => "Agent 已处于常规模式".to_string(),
            RuntimeModeOutcome::Entered | RuntimeModeOutcome::SwitchRequired(_) => {
                unreachable!("exit_reflex 不会返回 Entered / SwitchRequired")
            }
        },
        switch_required: None,
    })
}
