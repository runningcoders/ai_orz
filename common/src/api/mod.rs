//! Shared API request/response DTOs - these are used by both backend and frontend

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Standard API response format for all HTTP responses
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    /// Response code: 0 means success, non-zero means error
    pub code: i32,
    /// Response message: error message when code != 0
    pub message: String,
    /// Response data: present when code == 0
    pub data: Option<T>,
}

impl<T> ApiResponse<T> {
    /// Successful response with data
    pub fn success(data: T) -> Self {
        Self {
            code: 0,
            message: "success".to_string(),
            data: Some(data),
        }
    }

    /// Successful response without data
    pub fn ok() -> ApiResponse<()> {
        ApiResponse {
            code: 0,
            message: "success".to_string(),
            data: None,
        }
    }

    /// Error response without data
    pub fn error(code: i32, message: String) -> ApiResponse<()> {
        ApiResponse {
            code,
            message,
            data: None,
        }
    }

    /// Check if the response is successful
    pub fn is_success(&self) -> bool {
        self.code == 0
    }
}

/// Empty response for operations that don't return data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmptyResponse {}

/// 逗号分隔的多值 query 参数 → 去重后的 ID 列表
///
/// GET query 的解析走 `HashMap`（重复键后值覆盖前值），无法承载 `?agent_ids=a&agent_ids=b`，
/// 因此多 Agent 过滤统一用 `agent_ids=a,b,c` 单键形式。空白项与重复项丢弃；
/// 解析后为空时返回 `None`，与「未指定该过滤维度」同义。
pub fn split_csv_ids(raw: Option<&str>) -> Option<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for id in raw?.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_string());
        }
    }
    (!ids.is_empty()).then_some(ids)
}

/// Unified offset-based pagination parameters.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct PaginationParams {
    /// Limit result count.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Skip count.
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Unified paged query result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PagedResult<T> {
    /// Current page items.
    pub items: Vec<T>,
    /// Total count matching query, ignoring pagination.
    pub total: usize,
}

/// 空页默认值：不要求 `T: Default`（DTO 通常不值得为此加派生）。
impl<T> Default for PagedResult<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: 0,
        }
    }
}

impl<T> PagedResult<T> {
    /// Transform page items while preserving total count.
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> PagedResult<U> {
        PagedResult {
            items: self.items.into_iter().map(f).collect(),
            total: self.total,
        }
    }
}

pub mod a2a;
#[cfg(test)]
mod a2a_test;
pub mod agent;
#[cfg(test)]
mod agent_test;
pub mod artifact;
#[cfg(test)]
mod artifact_test;
pub mod attachment;
#[cfg(test)]
mod attachment_test;
pub mod auth;
pub mod background_task;
pub mod cache;
pub mod cerebellum;
pub mod cron_trigger;
#[cfg(test)]
mod csv_ids_test;
pub mod email_integration;
pub mod external_agent;
pub mod focus;
pub mod generic_token_integration;
pub mod github_integration;
pub mod lark_integration;
pub mod log_stats;
pub mod mcp_server;
#[cfg(test)]
mod mcp_server_test;
pub mod mcp_tool;
pub mod message;
pub mod message_channel;
pub mod model_provider;
pub mod neural_tools;
pub mod ontology;
pub mod organization;
pub mod organization_link;
pub mod policy;
pub mod project;
#[cfg(test)]
mod project_test;
pub mod runtime;
pub mod scene;
pub mod seed;
pub mod skill;
#[cfg(test)]
mod skill_test;
pub mod system;
pub mod task;
#[cfg(test)]
mod task_test;
pub mod text_content;
#[cfg(test)]
mod text_content_test;
pub mod tool;
pub mod user;
pub mod voice;
pub mod wechat_integration;

// Re-exports for convenient import
pub use a2a::*;
pub use agent::*;
pub use artifact::*;
pub use attachment::*;
pub use auth::*;
pub use background_task::{
    CleanupTasksRequest, CleanupTasksResponse, GetTaskProgressRequest, ListBackgroundTasksRequest,
    ListBackgroundTasksResponse, TaskIdResponse, TaskProgressSnapshot, TaskStatus, TaskType,
};
pub use cache::*;
pub use cerebellum::*;
pub use cron_trigger::*;
pub use email_integration::*;
pub use external_agent::*;
pub use focus::*;
pub use generic_token_integration::*;
pub use github_integration::*;
pub use lark_integration::*;
pub use log_stats::*;
pub use mcp_server::*;
pub use mcp_tool::*;
pub use message::*;
pub use message_channel::*;
pub use model_provider::*;
pub use neural_tools::*;
pub use ontology::*;
pub use organization::*;
pub use organization_link::*;
pub use project::*;
pub use runtime::*;
pub use scene::*;
pub use seed::*;
pub use skill::*;
pub use system::*;
pub use task::*;
pub use text_content::*;
pub use tool::*;
pub use user::*;
pub use voice::*;
pub use wechat_integration::*;
