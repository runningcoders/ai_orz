//! Handler: GET /api/v1/model-providers/{id} - Get model provider detailed information

use crate::pkg::RequestContext;
use crate::service::dal::model_provider::ModelProviderFetchOptions;
use crate::service::domain::finance::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{GetModelProviderRequest, GetModelProviderResponse};
use common::error::Result;
use common::models::StatsInterval;

/// Get detailed information about a specific model provider configuration
#[register_handler_tool(
    id = "get_model_provider",
    name = "Get Provider Details",
    description = "Get one model provider's full configuration by id (type, capability, model name, base_url, status), optionally with model-call statistics over a time range at hourly or daily interval. Fails if the provider does not exist.",
    params = "common::api::GetModelProviderRequest",
    tags = "admin"
)]
#[generate_http_handler]
pub async fn get_model_provider(
    ctx: RequestContext,
    params: GetModelProviderRequest,
) -> Result<GetModelProviderResponse> {
    // 构建 FetchOptions
    let options = ModelProviderFetchOptions {
        with_model_call_stats: params.with_model_call_stats,
        stats_time_range: params.stats_start_time.zip(params.stats_end_time),
        stats_interval: params.stats_interval.and_then(|s| match s.as_str() {
            // 窄窗口（详情页「最近 1 小时」）必须用分钟桶，否则整段只有 1 个点
            "Minutely" | "minutely" => Some(StatsInterval::Minutely),
            "Hourly" | "hourly" => Some(StatsInterval::Hourly),
            "Daily" | "daily" => Some(StatsInterval::Daily),
            _ => None,
        }),
    };

    let provider = domain()
        .model_provider_manage()
        .get_model_provider_with_options(ctx, &params.id, options)
        .await?
        .ok_or_else(|| {
            common::error::Error::not_found(format!("ModelProvider {} not found", params.id))
        })?;

    let config = provider.po.config();
    Ok(GetModelProviderResponse {
        id: provider.po.id.clone(),
        name: provider.po.name.clone(),
        provider_type: provider.po.provider_type,
        capability: provider.po.capability,
        model_name: provider.po.model_name.clone(),
        base_url: if provider.po.base_url.as_ref().is_none_or(|d| d.is_empty()) {
            None
        } else {
            provider.po.base_url.clone()
        },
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
        updated_at: provider.po.updated_at,
        max_context_length: config.max_context_length,
        recommended_context_length: config.recommended_context_length,
        // 方案 §2.3：恒返回按 config 解析后的访问模式（缺省 Stream）
        access_mode: config.access_mode_or_default(),
        // 批5：恒返回按 config 解析后的 vision 能力位（缺省 false）
        supports_vision: config.supports_vision_or_default(),
        // 恒返回按 config 解析后的协议口味（缺省 Responses）
        api_flavor: config.api_flavor_or_default(),
        // 思考强度（0–100）：None=未配置（不启用该字段）
        thinking_intensity: config.thinking_intensity,
        // 音色（仅 Tts 有意义）：None=未配置
        protocol: config.protocol,
        voice: config.voice.clone(),
        stats: provider.stats,
    })
}
