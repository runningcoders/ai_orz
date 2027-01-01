//! OpenAI 兼容 CortexDao 实现（单例，仅持有共享 reqwest::Client）

use crate::models::cortex_types::{ThinkResult, ToolDescriptor};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::neuro::NeuralExecutor;
use crate::pkg::stats::ModelCallEvent;
use async_trait::async_trait;
use common::error::{Result, err};

/// 解析该 provider 的 chat 协议实现（`api_flavor` + `provider_type` 共同决定）
///
/// `think` 与 `think_channel` 共用同一口径，避免实现漂移。
fn resolve_chat_protocol(
    provider: &ModelProviderPo,
) -> Result<&'static dyn crate::pkg::provider::ChatProvider> {
    let api_flavor = crate::pkg::provider::chat_api_flavor(provider);
    crate::pkg::provider::chat_provider(
        provider.provider_type,
        api_flavor == common::enums::ChatApiFlavor::Responses,
    )
    .ok_or_else(|| {
        err!(
            UnsupportedOperation,
            "provider type {} has no chat protocol implementation",
            provider.provider_type
        )
    })
}

/// OpenAI 兼容 CortexDao
///
/// 无状态单例：所有配置从 `&ModelProviderPo` 读取，自身仅持有共享的 reqwest::Client。
pub struct OpenAiCompatibleCortexDao {
    client: reqwest::Client,
}

impl OpenAiCompatibleCortexDao {
    pub fn new() -> Self {
        let bypass_system_proxy = crate::pkg::http::presets::model_no_proxy_enabled();
        let client = crate::pkg::http::presets::llm_with_proxy_policy(bypass_system_proxy)
            .build()
            .expect("Failed to build reqwest client for OpenAiCompatibleCortexDao");
        // R8 可诊断：模型出站代理口径（是否绕过系统代理）在构建处留痕；
        // 目标 host 随每次请求在 `cortex_chat_request` / `cortex_responses_request` 打。
        crate::log_info!(
            "模型出站客户端已构建: kind=cortex_chat bypass_system_proxy={} env={}",
            bypass_system_proxy,
            crate::pkg::http::presets::MODEL_NO_PROXY_ENV
        );
        Self { client }
    }
}

impl Default for OpenAiCompatibleCortexDao {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl super::CortexDao for OpenAiCompatibleCortexDao {
    async fn think(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        messages: &[crate::models::cortex_types::ChatMessage],
        tools: &[ToolDescriptor],
        options: &crate::models::cortex_types::ModelCallOptions,
    ) -> Result<ThinkResult> {
        // 协议选择下沉到 pkg::provider：api_flavor（Responses/ChatCompletions）与
        // provider_type 共同决定 ChatProvider 实现。DAO 只做分发，不认识 wire 协议。
        let protocol = resolve_chat_protocol(provider)?;
        protocol
            .chat(ctx, &self.client, provider, messages, tools, options)
            .await
    }

    async fn think_channel(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        executor: NeuralExecutor,
    ) {
        let protocol = match resolve_chat_protocol(provider) {
            Ok(protocol) => protocol,
            // 协议不可用时仍要回填终态，避免上层中枢挂到空闲超时
            Err(e) => {
                let Some((_start, control_rx, signal_tx)) =
                    crate::pkg::neuro::accept_start(executor).await
                else {
                    return;
                };
                crate::pkg::neuro::complete_unary(control_rx, signal_tx, async { Err(e) }).await;
                return;
            }
        };
        protocol
            .chat_channel(ctx, &self.client, provider, executor)
            .await
    }

    async fn embed(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>> {
        // 协议选择下沉到 pkg::provider：由 EmbeddingProvider trait 的 impl 决定 path
        // （DoubaoVision override 多模态端点、其余走标准）。DAO 只做分发 + 打点，
        // 不再写 `if provider_type == DoubaoVision` 这类 vendor 特判。
        let protocol = crate::pkg::provider::embedding_provider(provider.provider_type)
            .ok_or_else(|| common::error::err!(
                UnsupportedOperation,
                "no embedding protocol implementation for provider type {}; embeddings are unavailable",
                provider.provider_type
            ))?;
        let outcome = protocol.embed(&self.client, provider, texts).await?;

        // 向量模型被上层多处调用，统一在最底层收口打点：
        // 一次 HTTP 请求一条事件；provider 未上报 usage 时 token 为 0，仅计调用次数。
        //
        // 耗时（`duration_ms`）在本路径**逐请求精确计时**：
        //
        // 上一版这里写着「一次 HTTP 请求会产出多条事件、耗时无法一对一归属」——
        // 那是误读，已在 `http.rs` 两条路径上核对过 as-built 事实：
        //   · 标准 `/embeddings`：一次请求 → 恰好一条 usage（`input` 是数组不是逐条请求）
        //   · DoubaoVision `/embeddings/multimodal`：逐条文本各发一次请求 → 各一条 usage
        // 即 **事件条数 == 真实 HTTP 请求数**，`EmbeddingOutcome.durations_ms` 与
        // `usages` 同长同序，可以一对一挂上去。于是 `SUM` / `COUNT` / `AVG` 三者同时
        // 正确，不需要「总时间 ÷ 总次数」的近似口径。
        //
        // `durations_ms.get(idx)` 而非直接下标：万一日后两条 push 出现不同步，
        // 退化路径是「这一条没有耗时」（落 NULL）而不是丢掉整条事件——
        // 事件条数等于请求数是更硬的契约，不能因为耗时缺失而少记调用次数。
        let now = chrono::Utc::now().timestamp_millis();
        for (idx, usage) in outcome.usages.iter().enumerate() {
            let event = ModelCallEvent::new(now)
                .with_call_kind(Some("embedding".to_string()))
                .with_agent_id(ctx.agent_id.clone())
                .with_project_id(ctx.project_id.clone())
                .with_task_id(ctx.task_id.clone())
                .with_model_provider_id(Some(provider.id.clone()))
                .with_model_name(Some(provider.model_name.clone()))
                .with_organization_id(ctx.organization_id.clone())
                .with_user_id(ctx.user_id.clone())
                .with_tokens_input(usage.input_tokens)
                .with_tokens_output(usage.output_tokens)
                .with_total_tokens(usage.total())
                .with_cached_tokens(usage.cached_tokens)
                .with_reasoning_tokens(usage.reasoning_tokens)
                .with_duration_ms(outcome.durations_ms.get(idx).copied());
            let _ = crate::record_event!(ctx, event);
        }

        Ok(outcome.vectors)
    }
}
