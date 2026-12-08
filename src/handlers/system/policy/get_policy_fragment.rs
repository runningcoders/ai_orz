//! Handler: GET /api/v1/system/policy/fragments/{name} - 读取片段源码

use crate::pkg::RequestContext;
use crate::service::domain::system;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::policy::{PolicyFragmentDetail, PolicyFragmentPath};
use common::error::Result;

/// Read a script fragment's full source.
///
/// Call this after `list_policy_fragments` to check the exact function signatures before
/// referencing them, or to copy the body when you need a variant. Disabled / missing
/// fragments return NotFound.
#[register_handler_tool(
    id = "get_policy_fragment",
    name = "Get Policy Script Fragment",
    description = "Read a reusable Rhai script fragment's full source, description and tags. Use it to check exact function signatures before calling namespace::fn(...). Missing or disabled fragments return NotFound.",
    params = "common::api::policy::PolicyFragmentPath",
    tags = "skill_management,policy"
)]
#[generate_http_handler]
pub async fn get_policy_fragment(
    ctx: RequestContext,
    params: PolicyFragmentPath,
) -> Result<PolicyFragmentDetail> {
    system::domain()
        .policy_config()
        .get_script_fragment(ctx, &params.name)
        .await
}
