//! Handler: POST /api/v1/mcp-servers/{server_id}/tools/sync - Sync MCP tools.

use crate::pkg::RequestContext;
use crate::service::domain::finance::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{SyncMcpToolsRequest, SyncMcpToolsResponse};
use common::error::Result;

/// Sync remote MCP tools from one server into local Tool records.
#[register_handler_tool(
    id = "sync_mcp_tools",
    name = "Sync MCP Server Tools",
    description = "Pull the tool list from a remote MCP Server and upsert it into the server's single Tool shell: the shell's actions are refreshed from the remote list, and a shell that yields no usable action is marked Stale. Naming conflicts (a remote tool named help, an illegal subcommand name, or a duplicate subcommand name) are pre-validated before writing: nothing is written and the conflicts array is returned with a suggested alias per row; call again with aliases (remote_name -> local subcommand name) to finish the sync. Returns the number of subcommands synced.",
    params = "common::api::SyncMcpToolsRequest",
    tags = "admin"
)]
#[generate_http_handler]
pub async fn sync_mcp_tools(
    ctx: RequestContext,
    params: SyncMcpToolsRequest,
) -> Result<SyncMcpToolsResponse> {
    let response = domain()
        .mcp_tool_manage()
        .sync_mcp_tools(ctx, &params.server_id, &params.aliases)
        .await?;

    Ok(response)
}
