//! Handler: GET /api/v1/system/policy/fragments - 列出启用中的脚本片段

use crate::pkg::RequestContext;
use crate::service::domain::system;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::policy::{ListPolicyFragmentsRequest, ListPolicyFragmentsResponse};
use common::error::Result;

/// List enabled reusable script fragments (names, descriptions, no source).
///
/// Use this before writing a script that needs a shared helper: if a matching fragment
/// already exists, call it as `namespace::fn(...)` instead of duplicating the logic.
/// `keyword` filters by name or description (case-insensitive). Disabled fragments are
/// not listed.
#[register_handler_tool(
    id = "list_policy_fragments",
    name = "List Policy Script Fragments",
    description = "List enabled reusable Rhai script fragments (name, description, tags, version) without source. Filter by keyword on name/description. Paged: `limit` defaults to 50, use `offset` to continue; the response carries `total`. Call this before writing a script to see whether a shared helper already exists.",
    params = "common::api::policy::ListPolicyFragmentsRequest",
    tags = "skill_management,policy"
)]
#[generate_http_handler]
pub async fn list_policy_fragments(
    ctx: RequestContext,
    params: ListPolicyFragmentsRequest,
) -> Result<ListPolicyFragmentsResponse> {
    system::domain()
        .policy_config()
        .list_script_fragments(ctx, params)
        .await
}
