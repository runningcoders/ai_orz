//! Handler: POST /api/v1/model-providers - Create a new model provider

use crate::handlers::finance::model_provider::rebuild_vectors_task::RebuildVectorsTask;
use crate::models::model_provider::{ModelProvider, ModelProviderConfig, ModelProviderPo};
use crate::pkg::RequestContext;
use crate::pkg::background_task::registry;
use crate::service::domain::finance::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{CreateModelProviderRequest, CreateModelProviderResponse};
use common::enums::ProviderConfigField;
use common::error::Result;
use std::sync::Arc;

/// Create a new model provider configuration for AI inference
#[register_handler_tool(
    id = "create_model_provider",
    name = "Add Model Provider",
    description = "Register a model provider (type, capability, model name, api_key, base_url, context lengths) for AI inference and return its id and status. base_url is REQUIRED for every provider except FastEmbed (local embedding): domains differ by billing channel / proxy, so the backend has no default domain. max_context_length is REQUIRED for Agent / Decision models: it is the basis of the context-compaction threshold, and omitting it makes the agent never compact its context. Embedding models do have a token input limit (configurable, but optional: legacy embeddings may omit it); voice models (Asr / Tts) have no token context window at all (ASR is bounded by audio duration, TTS by character count), so those are exempt. An embedding provider may come back Disabled when another embedding provider is already active.",
    params = "common::api::CreateModelProviderRequest",
    tags = "admin"
)]
#[generate_http_handler]
pub async fn create_model_provider(
    ctx: RequestContext,
    params: CreateModelProviderRequest,
) -> Result<CreateModelProviderResponse> {
    // 上下文长度：**Agent / Decision 模型**必填。
    // 缺失 → ContextOverflowPolicy 退化为 threshold=0（恒不命中）→ Agent 永不压缩，
    // 只能撑到模型硬上限报错或 token 预算耗尽。这里 fail-fast 挡住，避免静默降级。
    //
    // ⚠️ 判据走 `ModelCapability::requires_context_window()` 这唯一事实源，
    // 不写 `!is_embedding()`：后者是两态推论，只要不是 Embedding 就一律当成
    // 「对话类」。语音五官（Asr / Tts）没有 token 上下文窗口概念——ASR 的实际上限
    // 是音频**时长**（≤5 分钟 / ≤2GB），TTS 的上限是**字符数**（且是计费口径、
    // 非硬限制）——被两态推论误伤后，第一次配置语音模型就会卡在这条校验上。
    // 快照导入校验（seed/diff.rs）共用同一判据，避免「能创建但导不进去」。
    if params.capability.requires_context_window()
        && params.max_context_length.is_none_or(|v| v <= 0)
    {
        return Err(common::error::Error::bad_request(
            "max_context_length 为必填项：Agent / Decision 模型必须填写上下文窗口长度，\
             否则无法计算压缩触发阈值，Agent 将永远不会压缩上下文",
        ));
    }

    // Base URL：**必填**（FastEmbed 纯本地嵌入除外）。
    // 不同付费渠道/代理网关的域名不同（path 后缀通用、域名不可猜），
    // 后端不再内置任何默认域名兜底，缺省会导致出站请求无地址可用。
    // 判据走 DAO 的厂商目录（业务结论 = 「这一栏必不必填」），不直连协议层。
    if crate::service::dao::model_provider::catalog::requires_base_url(params.provider_type)
        && params
            .base_url
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
    {
        return Err(common::error::Error::bad_request(
            "base_url 为必填项：不同付费渠道/代理网关的域名不同，\
             请显式填写模型服务根地址（如 https://<你的网关域名>/v1）",
        ));
    }

    // 能力 × 厂商组合校验：**该厂商是否真的有这个能力的协议实现**。
    // 判据唯一事实源是 `pkg::provider` 的分发表——前端按能力矩阵过滤，但客户端
    // 可绕过，这里 fail-fast 挡住「DoubaoVision + Agent」「OpenAI + Asr」这类
    // 组合，避免落库后在运行时才 Unsupported（旧形态正是靠前端单向约束，无后端校验）。
    if !crate::service::dao::model_provider::catalog::supports_capability(
        params.provider_type,
        params.capability,
    ) {
        return Err(common::error::Error::bad_request(format!(
            "厂商 {} 不支持 {} 能力（该能力当前无对应协议实现）；\
             请改选厂商或能力，可调用 capabilities 接口查询可用组合",
            params.provider_type, params.capability
        )));
    }

    let mut provider_po = ModelProviderPo::new(
        params.name.clone(),
        params.provider_type,
        params.capability,
        params.model_name.clone(),
        params.api_key.clone(),
        params.base_url.clone(),
        params.description.clone(),
        ctx.uid().to_string(),
    );

    // 写入上下文长度配置（0 视为未设置）
    //
    // 所有**能力相关**的可选字段统一走 `supports_field` 归一化：该能力下没有语义的
    // 字段一律**不落盘**（写进 config 只会被运行时误读，历史缺陷正是「Embedding 也写
    // api_flavor=Responses」导致向量化走错协议）。客户端可绕过前端表单，故这道门
    // 必须在服务端，不能只靠 UI 隐藏。通用字段（name/model_name/api_key/base_url/
    // description）不在矩阵里，照常落库。
    let cap = params.capability;
    let supports = |field: ProviderConfigField| cap.supports_field(field);
    let config = ModelProviderConfig {
        max_context_length: params
            .max_context_length
            .filter(|&v| v > 0)
            .filter(|_| supports(ProviderConfigField::ContextWindow)),
        recommended_context_length: params
            .recommended_context_length
            .filter(|&v| v > 0)
            .filter(|_| supports(ProviderConfigField::ContextWindow)),
        // 方案②：访问模式落 config；None=未配置（生效时等价 Stream）
        access_mode: params
            .access_mode
            .filter(|_| supports(ProviderConfigField::AccessMode)),
        // 批5：vision 能力位落 config；None=false（缺省保守降级）
        supports_vision: params
            .supports_vision
            .filter(|_| supports(ProviderConfigField::SupportsVision)),
        // 协议口味落 config；None=未配置（生效时等价 Responses，见枚举定义）
        api_flavor: params
            .api_flavor
            .filter(|_| supports(ProviderConfigField::ApiFlavor)),
        // 思考强度（0–100）落 config；None=不启用（请求体不下发该字段，保持存量行为）
        thinking_intensity: params
            .thinking_intensity
            .filter(|_| supports(ProviderConfigField::ThinkingIntensity)),
        // 音色落 config（仅 Tts 有意义）；空白串视为未配置
        voice: params
            .voice
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .filter(|_| supports(ProviderConfigField::Voice)),
        ..Default::default()
    };
    provider_po.set_config(&config);

    let provider = ModelProvider::from_po(provider_po);

    domain()
        .model_provider_manage()
        .create_model_provider(ctx.clone(), &provider)
        .await?;

    // 回读落库状态（domain 对已有启用者的 embedding 创建降级为 Disabled）
    let created = domain()
        .model_provider_manage()
        .get_model_provider(ctx.clone(), &provider.po.id)
        .await?
        .ok_or_else(|| common::error::Error::internal("created provider not found after create"))?;

    // 首个补配（即时启用）→ 存量实体无向量索引，注册全量重建；
    // 降级 Disabled 的创建不重建（推迟到启用切换，switch handler 已注册）
    let rebuild_task_id = if created.po.capability.is_embedding()
        && created.po.status == common::enums::ModelProviderStatus::Normal
    {
        let task = Arc::new(RebuildVectorsTask::new(ctx));
        Some(registry().register(task).await)
    } else {
        None
    };

    let config = created.po.config();
    Ok(CreateModelProviderResponse {
        id: created.po.id.clone(),
        name: created.po.name.clone(),
        provider_type: created.po.provider_type,
        model_name: created.po.model_name.clone(),
        description: if created.po.description.as_ref().is_none_or(|d| d.is_empty()) {
            None
        } else {
            created.po.description.clone()
        },
        created_at: created.po.created_at,
        status: created.po.status as i32,
        rebuild_task_id,
        max_context_length: config.max_context_length,
        recommended_context_length: config.recommended_context_length,
    })
}

#[cfg(test)]
#[path = "create_model_provider_tests.rs"]
mod tests;
