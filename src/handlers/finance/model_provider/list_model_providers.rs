//! Handler: GET /api/v1/model-providers - List all model providers

use crate::pkg::RequestContext;
use crate::service::domain::finance::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{ListModelProvidersRequest, ListModelProvidersResponse, ModelProviderListItem};
use common::error::Result;

/// List all configured model providers. Returns basic information for each provider.
#[register_handler_tool(
    id = "list_model_providers",
    name = "List Model Providers",
    description = "List all configured model providers with basic info (type, capability, model name, status), no pagination. Use query_model_providers to filter by type, capability, or status when you need a subset.",
    params = "common::api::ListModelProvidersRequest",
    tags = "admin"
)]
#[generate_http_handler]
pub async fn list_model_providers(
    ctx: RequestContext,
    _params: ListModelProvidersRequest,
) -> Result<ListModelProvidersResponse> {
    let providers = domain()
        .model_provider_manage()
        .list_model_providers(ctx)
        .await?;
    let providers: Vec<ModelProviderListItem> = providers
        .iter()
        .map(|provider| ModelProviderListItem {
            id: provider.po.id.clone(),
            name: provider.po.name.clone(),
            provider_type: provider.po.provider_type,
            capability: provider.po.capability,
            model_name: provider.po.model_name.clone(),
            description: if provider
                .po
                .description
                .as_ref()
                .is_none_or(|d| d.is_empty())
            {
                None
            } else {
                provider.po.description.clone()
            },
            status: provider.po.status as i32,
            created_at: provider.po.created_at,
            // 方案 §2.3：恒返回按 config 解析后的访问模式（缺省 Stream）
            access_mode: provider.po.config().access_mode_or_default(),
            // 批5：恒返回按 config 解析后的 vision 能力位（缺省 false）
            supports_vision: provider.po.config().supports_vision_or_default(),
            // 恒返回按 config 解析后的协议口味（缺省 Responses）
            api_flavor: provider.po.config().api_flavor_or_default(),
            thinking_intensity: provider.po.config().thinking_intensity,
            protocol: provider.po.config().protocol,
        })
        .collect();

    Ok(ListModelProvidersResponse { providers })
}
