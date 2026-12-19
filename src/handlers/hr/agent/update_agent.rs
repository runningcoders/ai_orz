//! Handler: PUT /api/v1/agents/{id} - Update agent information

use crate::pkg::RequestContext;
use crate::service::domain::hr::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{UpdateAgentRequest, UpdateAgentResponse};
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
        // 器官 provider 绑定（空串 = 清除绑定，回落全局默认）；
        // 非空绑定写入前先校验「存在 + 可用于该能力」，非法绑定立即报错不落库。
        if let Some(id) = params.cerebellum_provider_id {
            let normalized = normalize_optional_id(id);
            if let Some(bound) = normalized.as_deref() {
                validate_organ_binding(
                    &ctx,
                    "cerebellum_provider_id",
                    bound,
                    common::enums::ModelCapability::Decision,
                )
                .await?;
            }
            agent.po.cerebellum_provider_id = normalized;
        }
        if let Some(id) = params.ear_provider_id {
            let normalized = normalize_optional_id(id);
            if let Some(bound) = normalized.as_deref() {
                validate_organ_binding(
                    &ctx,
                    "ear_provider_id",
                    bound,
                    common::enums::ModelCapability::Asr,
                )
                .await?;
            }
            agent.po.ear_provider_id = normalized;
        }
        if let Some(id) = params.mouth_provider_id {
            let normalized = normalize_optional_id(id);
            if let Some(bound) = normalized.as_deref() {
                validate_organ_binding(
                    &ctx,
                    "mouth_provider_id",
                    bound,
                    common::enums::ModelCapability::Tts,
                )
                .await?;
            }
            agent.po.mouth_provider_id = normalized;
        }
        // 更新运行时配置（整体替换：前端传入完整的 runtime_config 对象）
        if let Some(rc_info) = params.runtime_config {
            let mut rc = agent.po.get_runtime_config();
            super::apply_runtime_config_info(&mut rc, &rc_info);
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
    let runtime_config = Some(super::runtime_config_info(&agent.po.get_runtime_config()));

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
        cerebellum_provider_id: agent.po.cerebellum_provider_id.clone(),
        ear_provider_id: agent.po.ear_provider_id.clone(),
        mouth_provider_id: agent.po.mouth_provider_id.clone(),
        runtime_config,
        updated_at: agent.po.updated_at,
    })
}

/// 空白串归一化为 None（清除绑定），其余原样保留
fn normalize_optional_id(id: String) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 写入侧校验器官 provider 绑定：存在且对目标能力可用
///
/// 与运行时装配（`dal::model_provider::resolve_bound_or_default_provider`）共用
/// `pkg::provider::provider_record_usable` 口径（status=Normal / capability 匹配 /
/// api_key 非空 / 协议已实现），避免「能存库、运行时静默回落」的假绑定。
async fn validate_organ_binding(
    ctx: &RequestContext,
    field: &str,
    id: &str,
    capability: common::enums::ModelCapability,
) -> Result<()> {
    let provider = crate::service::domain::finance::domain()
        .model_provider_manage()
        .get_model_provider(ctx.clone(), id)
        .await?
        .ok_or_else(|| {
            common::error::Error::bad_request(format!("{field} 绑定的模型提供商 {id} 不存在"))
        })?;
    if !crate::pkg::provider::provider_record_usable(&provider.po, capability) {
        return Err(common::error::Error::bad_request(format!(
            "{field} 绑定的模型提供商 {id} 不可用于 {:?}：需状态正常、声明能力匹配、api_key 非空且该厂商协议已支持",
            capability
        )));
    }
    Ok(())
}
#[cfg(test)]
#[path = "update_agent_tests.rs"]
mod tests;
