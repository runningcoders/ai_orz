//! MCP Tool related API request/response DTOs - shared between backend and frontend.

use crate::api::PaginationParams;
use crate::api::ToolListItem;
use crate::enums::ToolStatus;
use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Sync remote MCP tools from a server into local Tool records.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct SyncMcpToolsRequest {
    /// MCP Server ID.
    #[param(source = "path")]
    pub server_id: String,
    /// 远端工具名 → 本地子命令名（仅在上一次同步返回 conflicts 后回传，用于消解命名冲突）
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
}

/// 一条远端工具名冲突：本次同步**未写库**，需要管理员提供别名后带 `aliases` 重放。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct McpToolNameConflict {
    /// 远端 `tools/list` 里的原始工具名
    pub remote_name: String,
    /// 冲突原因（与系统保留 help 同名 / 名称不合法 / 与其它子命令重名）
    pub reason: String,
    /// 建议的本地子命令名（前端预填，可编辑）
    pub suggested_alias: String,
}

/// Sync remote MCP tools response.
///
/// `conflicts` 非空表示同步**预校验失败、未写库**：管理员为每条冲突指定别名后，
/// 带同一接口的 `aliases` 重放即可完成同步。
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SyncMcpToolsResponse {
    /// Number of remote tools synced/upserted (0 when conflicts are returned).
    pub synced: usize,
    /// 命名冲突清单（空 = 同步成功）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<McpToolNameConflict>,
    /// 本次生效的别名映射（远端名 → 本地子命令名），已随壳 config 持久化
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
}

/// List local MCP Tool records bound to one MCP Server.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct ListMcpToolsByServerRequest {
    /// MCP Server ID.
    #[param(source = "path")]
    pub server_id: String,
    /// Optional keyword filter over tool name/description.
    #[param(source = "query")]
    pub keyword: Option<String>,
    /// Optional tool status filter.
    #[param(source = "query")]
    pub status: Option<ToolStatus>,
    /// Unified pagination parameters.
    #[serde(flatten)]
    #[param(source = "query")]
    pub pagination: PaginationParams,
}

/// List local MCP Tool records response.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ListMcpToolsByServerResponse {
    /// Current page of tools.
    pub tools: Vec<ToolListItem>,
    /// Total count matching query, ignoring pagination.
    pub total: usize,
}
