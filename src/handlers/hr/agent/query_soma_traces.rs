//! Handler: GET /api/v1/hr/agents/soma-traces - 分页查询 Soma 运行轨迹
//!
//! 数据源为神经中枢写穿的 `soma_trace` JSONL（每次 Run 一行事件流），查询侧聚合成
//! 「一次 Run 一条」：轮次推理 / 模型输出 / 工具调用 / 用量 / 收尾状态全量内联。
//!
//! 两种调用姿势共用同一入口：
//! - Agent 详情页：带 `agent_id`，只看单个 Agent 的历史轨迹；
//! - 对话页右侧「思考」Tab：项目对话带 `project_id` 聚合多 Agent，
//!   默认对话带前台 `agent_id`（与工具调用列表同源的组织方式）。

use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use crate::service::domain::runtime::soma_business::SomaTraceQuery;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{PagedResult, QuerySomaTracesRequest, SomaTraceListItem};
use common::error::Result;

/// 分页查询 Soma 轨迹（轮次 / 工具调用 / 用量 / 结束状态）
#[register_handler_tool(
    id = "query_soma_traces",
    name = "Query Soma Traces",
    description = "Page through Soma run traces (rounds with reasoning, model output, tool calls, token usage and run outcome) for one agent or across agents in a project. Use it to inspect what an agent actually thought and did during a run.",
    params = "common::api::QuerySomaTracesRequest",
    tags = "runtime,query"
)]
#[generate_http_handler]
pub async fn query_soma_traces(
    ctx: RequestContext,
    params: QuerySomaTracesRequest,
) -> Result<PagedResult<SomaTraceListItem>> {
    let page = domain()
        .query_soma_traces(
            ctx,
            SomaTraceQuery {
                agent_id: params.agent_id,
                agent_ids: common::api::split_csv_ids(params.agent_ids.as_deref()),
                project_id: params.project_id,
                without_project: params.without_project.unwrap_or(false),
                task_id: params.task_id,
                run_id: params.run_id,
                scene: params.scene,
                started_after: params.started_after,
                started_before: params.started_before,
                pagination: params.pagination,
            },
        )
        .await?;

    Ok(page)
}
