//! Handler: GET /api/v1/hr/agents/runtime-list - 查询运行中 Agent 列表

use crate::handlers::hr::agent::runtime_dto;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{RuntimeListRequest, RuntimeListResponse, RuntimeStatusResponse};
use common::error::Result;

/// 查询运行中 Agent 列表（支持按 state/task_id/project_id 过滤）
#[register_handler_tool(
    id = "list_runtime_agents",
    name = "List Running Agents",
    description = "List all agents' runtime overviews (same fields as get_runtime_status, including per-lane states). Filterable by aggregate runtime state (busy when either lane is running), or by task_id/project_id matched on any lane. Each item's top-level state follows its attention-focus lane; check `lanes` for the full per-lane breakdown (a background lane may be busy while the focus lane is idle). Use it to see which agents are busy or working on a specific task; for a single agent query it by id with get_runtime_status.",
    params = "common::api::RuntimeListRequest",
    tags = "collaboration,query"
)]
#[generate_http_handler]
pub async fn runtime_list(
    ctx: RequestContext,
    params: RuntimeListRequest,
) -> Result<RuntimeListResponse> {
    let runtime = domain();
    let agents = runtime.list_runtime_agents(
        params.state.as_deref(),
        params.task_id.as_deref(),
        params.project_id.as_deref(),
    );

    let items: Vec<RuntimeStatusResponse> = agents
        .into_iter()
        .map(|(agent_id, info)| {
            let view = info.status_view();
            runtime_dto::status_response(&agent_id, &view)
        })
        .collect();

    let total = items.len();
    log_info!(&ctx, "runtime_list", "returned {} agents", total);

    Ok(RuntimeListResponse { items, total })
}
