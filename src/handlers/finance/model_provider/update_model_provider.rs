//! Handler: PUT /api/v1/model-providers/{id} - Update model provider configuration

use crate::pkg::RequestContext;
use crate::service::domain::finance::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{UpdateModelProviderRequest, UpdateModelProviderResponse};
use common::enums::{ModelProviderStatus, ProviderConfigField};
use common::error::Result;

use crate::enrich_ctx;

/// Update an existing model provider configuration (name, credentials, model name)
#[register_handler_tool(
    id = "update_model_provider",
    name = "Update Provider Config",
    description = "Update a model provider's name, model_name, api_key, base_url, status, or context lengths; only provided fields change. base_url cannot be cleared (except FastEmbed local embedding): the backend has no default domain, so an empty value makes every request fail. For Agent / Decision models max_context_length cannot be cleared (it backs the context-compaction threshold); Embedding models may clear it (their token input limit is optional configuration); voice models (Asr / Tts) have no token context window at all, so clearing is always allowed there. Editing config never triggers a vector rebuild; to change the active embedding model, switch embedding providers explicitly (that path rebuilds vectors). Fails if not found.",
    params = "common::api::UpdateModelProviderRequest",
    tags = "admin"
)]
#[generate_http_handler]
pub async fn update_model_provider(
    ctx: RequestContext,
    params: UpdateModelProviderRequest,
) -> Result<UpdateModelProviderResponse> {
    let mut provider = domain()
        .model_provider_manage()
        .get_model_provider(ctx.clone(), &params.id)
        .await?
        .ok_or_else(|| {
            common::error::Error::not_found(format!("ModelProvider {} not found", params.id))
        })?;

    let ctx = enrich_ctx!(&ctx, &provider);

    // 编辑配置**不触发**向量重建：向量空间的重建只由显式切换 Embedding Provider
    // （switch handler）负责。编辑 model_name 也可能只是同一个模型的别名/版本写法，
    // 按字段变化就全量重建会产生大量无意义的重建任务。

    // Update fields
    // 记录本次请求是否真的动了 Base URL / provider_type：只有这类改动才需要校验
    // base_url 非空，避免存量「无 base_url」的 provider 连禁用/改名都被挡住。
    let base_url_touched = params.base_url.is_some();
    let provider_type_changed = params.provider_type.is_some();
    // 类型 × 能力：capability 在 update 里不可变更，若把类型换成不支持该能力的厂商，
    // 会造出「能存库、跑起来 Unsupported」的错配（`get_default_cerebellum_provider` 的
    // 协议自检会把它静默筛掉，等于配了永远不生效）。创建入口已有同一判据，此处补齐。
    //
    // 只在**真的换成不同值**时校验：存量错配（如早期写进去的 OpenAI 决策模型）仍需
    // 能改名/禁用，也要能改成受支持的类型来纠正——判据问的是目标组合，不是当前组合。
    if let Some(target_type) = params.provider_type
        && target_type != provider.po.provider_type
        && !crate::service::dao::model_provider::catalog::supports_capability(
            target_type,
            provider.po.capability,
        )
    {
        return Err(common::error::Error::bad_request(format!(
            "{} 不支持 {} 能力：换成该类型会得到一个能存库、运行时 Unsupported 的配置，\
             请改选支持 {} 的提供商（可用组合见能力矩阵）",
            target_type, provider.po.capability, provider.po.capability,
        )));
    }
    if let Some(name) = params.name {
        provider.po.name = name;
    }
    if let Some(provider_type) = params.provider_type {
        provider.po.provider_type = provider_type;
    }
    if let Some(model_name) = params.model_name {
        provider.po.model_name = model_name;
    }
    if let Some(api_key) = params.api_key {
        provider.po.api_key = api_key;
    }
    if let Some(base_url) = params.base_url {
        provider.po.base_url = Some(base_url);
    }
    if let Some(description) = params.description {
        provider.po.description = Some(description);
    }
    if let Some(status) = params.status {
        provider.po.status = ModelProviderStatus::from_i32(status);
    }
    // **Agent / Decision 模型**的上下文长度不允许清除（与创建时必填同源）：
    // 清成 None 会让 ContextOverflowPolicy 退化为 threshold=0（恒不命中），
    // Agent 永不压缩 —— 这条静默降级路径必须在入口挡住。
    //
    // ⚠️ 正向白名单，不写 `!is_embedding()`：Embedding 之外，语音五官
    // （Asr / Tts）同样没有 token 上下文窗口（ASR 限音频时长、TTS 限字符数），
    // 被两态推论误伤后连「清空」这种无害操作都会被拒。
    if provider.po.capability.requires_context_window()
        && params.max_context_length.is_some_and(|v| v <= 0)
    {
        return Err(common::error::Error::bad_request(
            "max_context_length 不能清除：Agent / Decision 模型必须保留上下文窗口长度，\
             否则压缩触发阈值失效，Agent 将永远不会压缩上下文",
        ));
    }

    // Base URL **不允许清空**（与创建时必填同源，FastEmbed 纯本地嵌入除外）：
    // 出站解析已无默认域名兜底，空值会让该 provider 的所有请求在运行时失败。
    // 仅当本次请求触碰 base_url 或 provider_type 时校验——否则存量空 base_url 的
    // provider 连「禁用/改名」这类无关操作都会被误挡（禁用是故障时的紧急动作）。
    if (base_url_touched || provider_type_changed)
        && crate::service::dao::model_provider::catalog::requires_base_url(
            provider.po.provider_type,
        )
        && provider
            .po
            .base_url
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
    {
        return Err(common::error::Error::bad_request(
            "base_url 不能为空：不同付费渠道/代理网关的域名不同，\
             请显式填写模型服务根地址（如 https://<你的网关域名>/v1）",
        ));
    }

    // 上下文长度配置 partial update：None 不修改，Some(0) 清除，Some(n>0) 设置
    //
    // 与本文件其余能力相关字段同源：只有该能力接受这个配置项时才处理
    // （`ProviderConfigField` × 能力矩阵）。capability 在 update 里不可变更，
    // 故判据始终取库里的现值；存量可能存在的脏字段不会因为改别的字段被误改。
    let cap = provider.po.capability;
    let supports = |field: ProviderConfigField| cap.supports_field(field);

    if supports(ProviderConfigField::ContextWindow)
        && (params.max_context_length.is_some() || params.recommended_context_length.is_some())
    {
        provider.po.update_config(|cfg| {
            if let Some(v) = params.max_context_length {
                cfg.max_context_length = if v > 0 { Some(v) } else { None };
            }
            if let Some(v) = params.recommended_context_length {
                cfg.recommended_context_length = if v > 0 { Some(v) } else { None };
            }
        });
    }
    // 访问模式 partial update（方案 §2.2：None=不变更，无清除语义）
    if let Some(mode) = params
        .access_mode
        .filter(|_| supports(ProviderConfigField::AccessMode))
    {
        provider.po.update_config(|cfg| {
            cfg.access_mode = Some(mode);
        });
    }
    // 批5：vision 能力位 partial update（None=不变更；编辑 UI 恒传当前选值）
    if let Some(vision) = params
        .supports_vision
        .filter(|_| supports(ProviderConfigField::SupportsVision))
    {
        provider.po.update_config(|cfg| {
            cfg.supports_vision = Some(vision);
        });
    }
    // 协议口味 partial update（None=不变更；编辑 UI 恒传当前选值）
    if let Some(flavor) = params
        .api_flavor
        .filter(|_| supports(ProviderConfigField::ApiFlavor))
    {
        provider.po.update_config(|cfg| {
            cfg.api_flavor = Some(flavor);
        });
    }
    // 思考强度**整体替换**（None=不启用）：本字段要能清空回退到「不下发」，
    // 无法沿用其余字段的 partial update 语义；编辑 UI 恒传当前选值。
    // 能力不适用时**整块跳过**（保持原值），否则「改个名字」会顺手清掉配置。
    if supports(ProviderConfigField::ThinkingIntensity) {
        provider.po.update_config(|cfg| {
            cfg.thinking_intensity = params.thinking_intensity;
        });
    }
    // 音色 partial update：None=不变更（不丢数据）；Some(trim 后为空)=清除
    // （与 max_context_length 的 Some(0)=清除同构）。能力不适用时整块跳过。
    if let Some(voice) = params
        .voice
        .filter(|_| supports(ProviderConfigField::Voice))
    {
        let trimmed = voice.trim().to_string();
        provider.po.update_config(|cfg| {
            cfg.voice = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        });
    }
    // Update modified_by and updated_at
    provider.po.modified_by = ctx.uid();
    provider.po.updated_at = common::constants::utils::current_timestamp_ms();

    domain()
        .model_provider_manage()
        .update_model_provider(ctx.clone(), &provider)
        .await?;

    let config = provider.po.config();
    Ok(UpdateModelProviderResponse {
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
        updated_at: provider.po.updated_at,
        max_context_length: config.max_context_length,
        recommended_context_length: config.recommended_context_length,
    })
}
