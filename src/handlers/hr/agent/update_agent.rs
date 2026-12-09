//! Handler: PUT /api/v1/agents/{id} - Update agent information

use crate::pkg::RequestContext;
use crate::service::domain::hr::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{AgentRuntimeConfigInfo, UpdateAgentRequest, UpdateAgentResponse};
use common::error::Result;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::enrich_ctx;

/// Update the metadata and configuration of an existing AI agent.
///
/// Note for agent callers: an agent may only update itself (params.id must match
/// ctx.agent_id, otherwise an error is returned) and only the self-edit fields are
/// applied (description, capabilities, soul). Identity / routing fields (name, roles,
/// model_provider_id, runtime_config) are silently ignored when called from an agent
/// context; to change those please ask a human administrator. Human callers (no
/// agent_id) may update any supported field without restrictions.
#[register_handler_tool(
    id = "update_agent",
    name = "Update Agent Config",
    description = "Update an existing agent's fields (name, roles, description, capabilities, soul, model_provider_id, runtime_config); only provided fields change, except runtime_config which is replaced as a whole object. Returns the updated agent. Fails with NotFound if the agent does not exist. For an agent caller: self-update only (params.id must match the calling agent_id), identity / routing fields (name, roles, model_provider_id, runtime_config) are ignored — only description, capabilities, soul are applied.",
    params = "common::api::UpdateAgentRequest",
    neural
)]
#[generate_http_handler]
pub async fn update_agent(
    ctx: RequestContext,
    params: UpdateAgentRequest,
) -> Result<UpdateAgentResponse> {
    fn current_timestamp() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    // Agent 上下文：只允许更新自己；基础设施字段（name/roles/model_provider_id/
    // runtime_config）静默忽略，仅保留 description/capabilities/soul 可改
    let is_agent_ctx = ctx.agent_id().is_some();
    if is_agent_ctx {
        let caller = ctx.agent_id().expect("is_agent_ctx guard above");
        if caller != &params.id {
            return Err(common::error::Error::bad_request(format!(
                "Agent can only update itself: params.id {} does not match calling agent {}",
                params.id, caller
            )));
        }
    }

    let mut agent = domain()
        .agent_manage()
        .get_agent(ctx.clone(), &params.id, Default::default())
        .await?
        .ok_or_else(|| common::error::Error::not_found(format!("Agent {} not found", params.id)))?;

    let ctx = enrich_ctx!(&ctx, &agent);

    // Update fields
    //
    // Identity / routing fields (name, roles, model_provider_id, runtime_config) are
    // reserved to human administrators when a neural agent self-edit is in progress.
    if !is_agent_ctx {
        if let Some(name) = params.name {
            agent.po.name = name;
        }
        if let Some(roles) = params.roles {
            agent.po.role = serde_json::to_string(&roles).unwrap_or_else(|_| "[]".to_string());
        }
        if let Some(model_provider_id) = params.model_provider_id {
            agent.po.model_provider_id = model_provider_id;
        }
        // 更新运行时配置（整体替换：前端传入完整的 runtime_config 对象）
        if let Some(rc_info) = params.runtime_config {
            let mut rc = agent.po.get_runtime_config();
            rc.max_thinking_depth = rc_info.max_thinking_depth;
            rc.max_thinking_rounds = rc_info.max_thinking_rounds;
            rc.intent_analyze_max_rounds = rc_info.intent_analyze_max_rounds;
            rc.summary_max_rounds = rc_info.summary_max_rounds;
            rc.think_timeout_secs = rc_info.think_timeout_secs;
            rc.compaction_threshold_tokens = rc_info.compaction_threshold_tokens;
            rc.thinking_intensity = rc_info.thinking_intensity;
            agent.po.set_runtime_config(&rc);
        }
    }
    if let Some(description) = params.description {
        agent.po.description = description;
    }
    if let Some(capabilities) = params.capabilities {
        agent.po.capabilities =
            serde_json::to_string(&capabilities).unwrap_or_else(|_| "[]".to_string());
    }
    if let Some(soul) = params.soul {
        agent.po.soul = soul;
    }

    // Update modified_by and updated_at
    agent.po.modified_by = ctx.uid();
    agent.po.updated_at = current_timestamp();

    domain().agent_manage().update_agent(ctx, &agent).await?;

    let roles: Vec<String> = agent.po.get_roles();
    let capabilities: Vec<String> = agent.po.get_capabilities();

    // 构造运行时配置信息（思考轮次 / 超时等用户可调参数）
    let runtime_config = {
        let rc = agent.po.get_runtime_config();
        Some(AgentRuntimeConfigInfo {
            max_thinking_depth: rc.max_thinking_depth,
            max_thinking_rounds: rc.max_thinking_rounds,
            intent_analyze_max_rounds: rc.intent_analyze_max_rounds,
            summary_max_rounds: rc.summary_max_rounds,
            think_timeout_secs: rc.think_timeout_secs,
            compaction_threshold_tokens: rc.compaction_threshold_tokens,
            prior_messages_limit: rc.prior_messages_limit,
            memory_recall_top_k: rc.memory_recall_top_k,
            thinking_intensity: rc.thinking_intensity,
        })
    };

    Ok(UpdateAgentResponse {
        id: agent.id().to_string(),
        name: agent.name().to_string(),
        roles,
        description: if agent.po.description.is_empty() {
            None
        } else {
            Some(agent.po.description.clone())
        },
        capabilities: if capabilities.is_empty() {
            None
        } else {
            Some(capabilities)
        },
        soul: if agent.po.soul.is_empty() {
            None
        } else {
            Some(agent.po.soul.clone())
        },
        kind: agent.po.kind.to_string(),
        model_provider_id: agent.po.model_provider_id.clone(),
        runtime_config,
        updated_at: agent.po.updated_at,
    })
}
#[cfg(test)]
#[path = "update_agent_tests.rs"]
mod tests;
