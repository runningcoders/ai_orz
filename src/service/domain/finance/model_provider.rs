//! Model Provider 具体实现

use crate::models::model_provider::ModelProvider;
use crate::pkg::RequestContext;
use crate::service::domain::finance::{FinanceDomainImpl, ModelProviderManage};
use common::enums::{ModelCapability, ModelProviderStatus};
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde_json::json;

use crate::enrich_ctx;

impl FinanceDomainImpl {
    /// TTS 连通性测试：**真的合成一句话**，按「拿到非空音频字节」判通过。
    ///
    /// 判据不是「HTTP 200」而是「字节非空」：真实端点在不带流式开关时会
    /// 返回 200 且 `output.audio.data` 为空串（只有 `output.audio.url`），
    /// 此时链路「成功」但一个字也放不出来。只有字节非空才算真通。
    ///
    /// 探测（建客户端、发请求、判有效载荷）全部在 `dao::audio::probe_tts`：
    /// 域层只拿结论并决定措辞，不持有 HTTP 基建，也不认识报文层的判别字段。
    async fn test_tts_connection(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
        prompt: &str,
    ) -> Result<String> {
        // 空 prompt 由 DAO 兜成默认话术：空文本不会发请求（协议层 O8），
        // 若原样传空串会得到「0 块音频」被误判成失败。
        let probe = crate::service::dao::audio::probe_tts(ctx, &provider.po, prompt).await?;
        Ok(format!(
            "TTS 合成成功：{} 个音频块 / {} 字节（voice={}，model={}）",
            probe.chunks,
            probe.bytes,
            if probe.voice.is_empty() {
                "<未配置>".to_string()
            } else {
                probe.voice
            },
            probe.model_name
        ))
    }

    /// ASR 连通性测试：真的转写一小段静音音频，按结论区分「成功」与「可达」
    ///
    /// 静音样本的正确期望是**转写为空**，故真实语义是「链路可达且协议正确」：
    /// `ReachableButEmpty` 说明请求被下游正确理解（协议对、鉴权对、模型可用），
    /// 而拿到 `Err` 才是配置问题。这一区分写进成功消息里，不假装"识别出了内容"。
    async fn test_asr_connection(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<String> {
        use crate::service::dao::audio::AsrProbe;

        let probe = crate::service::dao::audio::probe_asr(ctx, &provider.po).await?;
        Ok(match probe {
            AsrProbe::Transcribed { chars } => format!(
                "ASR 转写成功：model={}，文本长度={chars}",
                provider.po.model_name
            ),
            AsrProbe::ReachableButEmpty => format!(
                "ASR 链路可达：model={}，协议与鉴权均通过（静音样本无可识别内容，属预期）",
                provider.po.model_name
            ),
        })
    }
}

/// 单启用守卫的共享实现（Decision / Asr / Tts 三类能力复用同一段逻辑）
///
/// 为什么抽出来：create 的「静默降级」与 update 的「静默停旧」原本在 Decision 上
/// 各写了一遍，语音五官（Asr / Tts）引入后若不抽就是四份同义代码——同一语义多处
/// 出现 = 漂移（改一处漏一处，且漏的那处不会编译报错）。
///
/// 为什么用枚举白名单而不是 `!is_embedding()`：后者是两态推论，新增任何能力都会被
/// 静默纳入（Asr/Tts 就会被强制走「已有启用者则降级」而无人审过），编译不报错。
/// 白名单是显式的：新能力要不要单启用守卫，必须由作者主动回答。
impl FinanceDomainImpl {
    /// 是否需要「同能力单启用」语义的能力集合
    ///
    /// Embedding 不在此列：它的 create 守卫虽同构，但 update 语义是 **409 +
    /// switch modal + 向量重建确认**（另一条路径，见上方 update 的 embedding 分支），
    /// 合并会让两条语义不同的路径耦合。Agent 不需要守卫（可多启用）。
    fn wants_single_enabled(capability: ModelCapability) -> bool {
        matches!(
            capability,
            ModelCapability::Decision | ModelCapability::Asr | ModelCapability::Tts
        )
    }

    /// create 守卫：同能力已有启用者 → 新记录静默降级 Disabled（首个直接 Normal）
    async fn demote_if_capability_enabled(
        &self,
        ctx: RequestContext,
        provider: &mut ModelProvider,
    ) -> Result<()> {
        if !Self::wants_single_enabled(provider.po.capability)
            || provider.po.status != ModelProviderStatus::Normal
        {
            return Ok(());
        }
        if self
            .model_provider_dal
            .find_enabled_provider_by_capability(ctx, provider.po.capability)
            .await?
            .is_some()
        {
            provider.po.status = ModelProviderStatus::Disabled;
        }
        Ok(())
    }

    /// update 守卫：切到启用态时静默停用旧的启用者（不做 409 / 无 switch modal / 无重建）
    async fn disable_previous_enabled(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()> {
        if !Self::wants_single_enabled(provider.po.capability)
            || provider.po.status != ModelProviderStatus::Normal
        {
            return Ok(());
        }
        if let Some(mut current) = self
            .model_provider_dal
            .find_enabled_provider_by_capability(ctx.clone(), provider.po.capability)
            .await?
            && current.po.id != provider.po.id
        {
            current.po.status = ModelProviderStatus::Disabled;
            self.model_provider_dal.update(ctx, &current).await?;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ModelProviderManage for FinanceDomainImpl {
    async fn create_model_provider(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()> {
        // Embedding「创建不阻塞 + 启用时切换」：已有启用的 Embedding Provider 时，
        // 新的允许创建但降级为 Disabled（未启用）；启用时走 update 守卫 409
        // → 前端 switch modal 确认 → switch_embedding（禁用旧+启用新，重建另行确认）。
        // 首个 Embedding 直接 Normal 启用（当前无任何启用者）。
        let mut provider = provider.clone();
        if provider.po.capability.is_embedding()
            && provider.po.status == ModelProviderStatus::Normal
            && self
                .model_provider_dal
                .find_enabled_embedding_provider(ctx.clone())
                .await?
                .is_some()
        {
            provider.po.status = ModelProviderStatus::Disabled;
        }

        // Decision（小脑）/ Asr（耳朵）/ Tts（嘴巴）**单启用**：与 Embedding 同构的
        // 「创建不阻塞」，已有同能力启用者时新记录静默降级 Disabled；首个直接 Normal。
        // 切换形态见 update 守卫：静默自动停用旧记录（无 409 / 无 switch modal /
        // 无重建——这三类模型切换零重建成本，选路逻辑下次自然选到新模型）。
        self.demote_if_capability_enabled(ctx.clone(), &mut provider)
            .await?;

        let ctx = enrich_ctx!(&ctx, &provider);
        self.model_provider_dal.create(ctx, &provider).await
    }

    async fn get_model_provider(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<ModelProvider>> {
        self.model_provider_dal.find_by_id(ctx, id).await
    }

    async fn get_model_provider_with_options(
        &self,
        ctx: RequestContext,
        id: &str,
        options: crate::service::dal::model_provider::ModelProviderFetchOptions,
    ) -> Result<Option<ModelProvider>> {
        self.model_provider_dal
            .get_model_provider(ctx, id, options)
            .await
    }

    async fn query(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::model_provider::ModelProviderQuery,
    ) -> Result<common::api::PagedResult<ModelProvider>> {
        self.model_provider_dal.query(ctx, query).await
    }

    async fn list_model_providers(&self, ctx: RequestContext) -> Result<Vec<ModelProvider>> {
        self.model_provider_dal.find_all(ctx).await
    }

    async fn update_model_provider(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()> {
        if provider.po.capability.is_embedding()
            && provider.po.status == ModelProviderStatus::Normal
            && let Some(current) = self
                .model_provider_dal
                .find_enabled_embedding_provider(ctx.clone())
                .await?
            && current.po.id != provider.po.id
        {
            let mut field = ErrorField::new();
            field.insert("current_provider_id".into(), json!(current.po.id));
            field.insert("current_provider_name".into(), json!(current.po.name));
            return Err(Error::new(
                ErrorCode::EmbeddingProviderSwitchRequired,
                format!(
                    "Another embedding provider '{}' is already enabled",
                    current.po.name
                ),
            )
            .with_field(field));
        }

        // Decision（小脑）/ Asr（耳朵）/ Tts（嘴巴）「随时切换零额外操作」
        // （AMan 澄清口径）：启用某条记录时，静默自动停用旧的启用记录——不做
        // 409 / switch modal / 全量重建（切换零重建成本，选路逻辑下次选到新模型即可）。
        self.disable_previous_enabled(ctx.clone(), provider).await?;

        let ctx = enrich_ctx!(&ctx, provider);
        self.model_provider_dal.update(ctx, provider).await
    }

    async fn delete_model_provider(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
    ) -> Result<()> {
        let ctx = enrich_ctx!(&ctx, provider);
        self.model_provider_dal.delete(ctx, provider).await
    }

    async fn test_connection(
        &self,
        ctx: RequestContext,
        provider: &ModelProvider,
        prompt: &str,
    ) -> Result<String> {
        let ctx = enrich_ctx!(&ctx, provider);

        // 语音能力（Asr / Tts）**不能走文本对话链路**：它们不是 Chat Completions
        // 协议，`brain_dal.test_connection` 会把 prompt 当成对话消息发出去，
        // 下游要么 400 要么报文不合法。这里改用出站 gateway 做**真实往返**：
        // 只有真的合成出音频字节 / 真的转写出文本，才敢说这条配置「能用」。
        //
        // 为什么是「真往返」而不是「发个探针看 200」：语音链路的失败模式是
        // 「HTTP 200 但没有音频字节」（TTS 不带流式开关时正是如此），只看状态码
        // 会把这种配置判成健康——那正是本项目 V1~V5 判据全绿却不出声的根因。
        match provider.po.capability {
            ModelCapability::Tts => {
                self.test_tts_connection(ctx.clone(), provider, prompt)
                    .await
            }
            ModelCapability::Asr => self.test_asr_connection(ctx.clone(), provider).await,
            // Embedding / Decision / Agent：既有文本链路不变
            _ => self.brain_dal.test_connection(ctx, provider, prompt).await,
        }
    }

    async fn switch_embedding_provider(
        &self,
        ctx: RequestContext,
        new_provider_id: &str,
    ) -> Result<Option<ModelProvider>> {
        let new_provider = self
            .get_model_provider(ctx.clone(), new_provider_id)
            .await?
            .ok_or_else(|| {
                Error::not_found(format!("ModelProvider {} not found", new_provider_id))
            })?;

        if !new_provider.po.capability.is_embedding() {
            return Err(Error::bad_request(
                "Target provider is not an embedding provider",
            ));
        }

        let current_provider = self
            .model_provider_dal
            .find_enabled_embedding_provider(ctx.clone())
            .await?;

        if let Some(ref current) = current_provider
            && current.po.id == new_provider_id
        {
            // 同一 provider，无需切换
            return Ok(current_provider);
        }

        // 旧 provider 置为 Disabled（保留可见、可再次启用），而不是软删除
        if let Some(mut current) = current_provider.clone() {
            current.po.status = ModelProviderStatus::Disabled;
            self.model_provider_dal
                .update(ctx.clone(), &current)
                .await?;
        }

        let mut new_provider_to_enable = new_provider.clone();
        new_provider_to_enable.po.status = ModelProviderStatus::Normal;
        self.update_model_provider(ctx.clone(), &new_provider_to_enable)
            .await?;

        // 切换只改启用状态；向量索引重建由调用方在用户二次确认后显式触发
        Ok(current_provider)
    }

    async fn model_call_time_series(
        &self,
        ctx: RequestContext,
        minutes: u32,
    ) -> Result<Vec<common::models::TimeSeriesPoint>> {
        self.model_provider_dal
            .model_call_time_series(ctx, minutes)
            .await
    }

    async fn get_model_call_stats_for_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        options: common::models::StatsFetchOptions,
    ) -> Result<common::models::ModelCallStats> {
        self.model_provider_dal
            .get_model_call_stats_for_user(ctx, user_id, options)
            .await
    }
}
