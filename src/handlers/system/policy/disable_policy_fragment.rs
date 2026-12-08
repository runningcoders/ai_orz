//! Handler: POST /api/v1/system/policy/fragments/{name}/disable - 停用片段

use crate::pkg::RequestContext;
use crate::service::domain::system;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::policy::{DisablePolicyFragmentResponse, PolicyFragmentPath};
use common::error::Result;

/// Disable a reusable script fragment (soft delete, `status=0`).
///
/// The fragment leaves the registry immediately. Scripts that still call its namespace
/// keep compiling (rhai resolves namespaces at call time) but fail at runtime, so update
/// those scripts first. Returns `changed=false` when the fragment was already disabled or
/// never existed — that is not an error.
#[register_handler_tool(
    id = "disable_policy_fragment",
    name = "Disable Policy Script Fragment",
    description = "Soft-delete a reusable Rhai script fragment. It leaves the registry immediately; scripts still calling its namespace will fail at runtime, so update them first. changed=false means it was already disabled or absent.",
    params = "common::api::policy::PolicyFragmentPath",
    tags = "skill_management,policy"
)]
#[generate_http_handler]
pub async fn disable_policy_fragment(
    ctx: RequestContext,
    params: PolicyFragmentPath,
) -> Result<DisablePolicyFragmentResponse> {
    system::domain()
        .policy_config()
        .disable_script_fragment(ctx, &params.name)
        .await
}
