//! Handler: POST /api/v1/system/policy/fragments - 保存可复用脚本片段

use crate::pkg::RequestContext;
use crate::service::domain::system;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::policy::{SavePolicyFragmentRequest, SavePolicyFragmentResponse};
use common::error::Result;

/// Save (create or fully overwrite) a reusable Rhai script fragment.
///
/// A fragment is a pure function library stored in the policy center and mounted as a
/// static module: any script can call `namespace::fn(args)` from it. Use this when several
/// scripts (reflex decision scripts, policy scripts) need the same parsing / judging helper —
/// write it once here instead of copying the code into every script.
///
/// Rules:
/// - `name` is the namespace used in scripts and must be a plain identifier
///   (`[A-Za-z_][A-Za-z0-9_]*`); dots, dashes and spaces are rejected.
/// - `builtin.` is reserved for system assets and cannot be written.
/// - The body is compiled before saving; a syntax error returns InvalidRequest.
/// - A fragment is self-contained: it must not call another fragment's namespace.
/// - The body may call `mem_*` host functions (session-scoped, reset by build), which is
///   what makes cache / dedupe helpers work; nothing else from the host is available.
/// - Save is an upsert by name; existing enabled fragments with that name are overwritten.
///
/// Effect: the fragment becomes callable immediately (the script registry reloads), so a
/// script saved afterwards can reference it. Disabling a fragment should be done explicitly
/// unless you are replacing it — scripts that still call a disabled namespace fail at runtime.
#[register_handler_tool(
    id = "save_policy_fragment",
    name = "Save Policy Script Fragment",
    description = "Create or overwrite a reusable Rhai script fragment (pure function library) in the policy center. Scripts call it as namespace::fn(...). Name must be a plain identifier; builtin.* is reserved and rejected. Body is compiled before saving, and the fragment becomes callable immediately; it may call mem_* host functions (session-scoped). Reusing a name that already holds a different asset type is rejected with Conflict — pick another name.",
    params = "common::api::policy::SavePolicyFragmentRequest",
    tags = "skill_management,policy"
)]
#[generate_http_handler]
pub async fn save_policy_fragment(
    ctx: RequestContext,
    params: SavePolicyFragmentRequest,
) -> Result<SavePolicyFragmentResponse> {
    system::domain()
        .policy_config()
        .save_script_fragment(ctx, params)
        .await
}
