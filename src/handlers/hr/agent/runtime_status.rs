//! Handler: GET /api/v1/hr/agents/{id}/runtime-status - 查询 Agent 运行时状态

use crate::handlers::hr::agent::runtime_dto;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{RuntimeStatusRequest, RuntimeStatusResponse};
use common::error::Result;

/// 查询 Agent 运行时状态 + 思考运行时快照
#[register_handler_tool(
    id = "get_runtime_status",
    name = "Get System Runtime Status",
    description = "Get one agent's live runtime overview: the attention-focus lane's state (idle/busy/resting) with its thinking snapshot, plus every lane's own state (standard / reflex) including what each is doing (task, project, round, token usage). A background lane may keep running while the focus lane is idle; use `lanes` to see that. For an overview across all agents use list_runtime_agents.",
    params = "common::api::RuntimeStatusRequest",
    tags = "collaboration,query"
)]
#[generate_http_handler]
pub async fn runtime_status(
    ctx: RequestContext,
    params: RuntimeStatusRequest,
) -> Result<RuntimeStatusResponse> {
    let runtime = domain();
    let view = runtime.get_runtime_status(&params.id);
    let resp = runtime_dto::status_response(&params.id, &view);

    log_debug!(
        &ctx,
        "runtime_status",
        "agent_id={}, state={}, focus={}, lanes={}",
        params.id,
        resp.state,
        resp.mode,
        resp.lanes.len()
    );

    Ok(resp)
}
