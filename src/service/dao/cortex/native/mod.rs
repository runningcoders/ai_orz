//! Native Cortex DAO - 自建的模型调用实现（替代 rig）
//!
//! 提供新的 `CortexDao` trait（与 `crate::service::dao::cortex::CortexDao` 旧 trait 区分），
//! 按 provider_type 路由到具体实现。所有实现都是无状态单例（仅持有共享 reqwest::Client），
//! 所有配置从 `&ModelProviderPo` 读取。

use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
use crate::models::model_provider::ModelProviderPo;
use crate::models::vector::{VectorIndexParams, VectorPayload, Vectorizable};
use crate::pkg::RequestContext;
use crate::pkg::neuro::NeuralExecutor;
use async_trait::async_trait;
use common::error::{Result, err};
use std::sync::{Arc, OnceLock};

pub mod openai;

/// no-vision 降级（**仅测试入口**）：provider 不支持视觉输入时把 `UserMultimodal`
/// 降级为纯文本
///
/// 生产路径不调本函数：`CortexDaoRegistry::chat_dao` 会直接给不支持视觉的 provider
/// 套 [`NoVisionGuardDao`]，由它在 `think` 里做同一次降级（多一层包装但少一次探测）。
/// 这里保留一个「能力位 → 降级结果」的纯函数形态，只为让契约测试能直接断言降级语义。
#[cfg(test)]
pub fn downgrade_messages_for_no_vision(
    messages: &[ChatMessage],
    provider: &ModelProviderPo,
) -> Vec<ChatMessage> {
    if provider_supports_vision(provider) {
        return messages.to_vec();
    }
    downgrade_messages(messages)
}

/// 无条件降级：仅由「已确认不支持视觉」的路径调用，避免重复探测能力位。
fn downgrade_messages(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    messages
        .iter()
        .map(|m| match m {
            ChatMessage::UserMultimodal { text, images } => {
                let mut downgraded = text.clone();
                if !images.is_empty() {
                    downgraded.push_str(&crate::pkg::adapter::vision::omitted_images_note(
                        images.len(),
                        "当前模型",
                    ));
                }
                ChatMessage::user(downgraded)
            }
            other => other.clone(),
        })
        .collect()
}

/// 读取 provider 的 vision 能力位（批5：改读 `ModelProviderConfig` 结构体字段，
/// 消除 raw JSON 键硬编码与「非 bool 静默 false」两类隐患，单一事实源）
///
/// 缺省 None / 解析失败 → false（保守降级，与存量纯文本链路行为一致；
/// 显式非 bool 值经 serde 反序列化报错，走解析失败分支，行为与批4 等价）。
fn provider_supports_vision(provider: &ModelProviderPo) -> bool {
    match provider.try_config() {
        Ok(cfg) => cfg.supports_vision_or_default(),
        Err(_) => {
            log_warn!(
                "cortex supports_vision probe: provider config parse failed, fallback to false, provider_id={}",
                provider.id
            );
            false
        }
    }
}

/// Native Cortex DAO trait - 模型调用接口
///
/// 职责：
/// - `think()`: 调用模型推理，返回 ThinkResult（Final 或 ToolCall）
/// - `embed()`: 文本转向量
///
/// 实现是无状态单例（仅持有共享 reqwest::Client），所有配置从 &ModelProviderPo 读取。
#[async_trait]
pub trait CortexDao: Send + Sync {
    /// 调用模型推理
    ///
    /// 返回 ThinkResult::Final（最终回答）或 ThinkResult::ToolCall（工具调用请求）。
    /// 接收完整的 messages 数组（多轮对话历史），确保模型能看到之前的 tool_calls 和 tool 结果。
    async fn think(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        messages: &[ChatMessage],
        tools: &[ToolDescriptor],
        options: &crate::models::cortex_types::ModelCallOptions,
    ) -> Result<ThinkResult>;

    /// 神经通路入口：从执行端读取 `Start`，回填阶段信号与终态
    ///
    /// 默认实现基于 [`Self::think`] 聚合，供测试替身复用；具备流式能力的 DAO
    /// 应 override 本方法。视觉降级 DAO 见 [`NoVisionGuardDao`] 的 override。
    async fn think_channel(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        executor: NeuralExecutor,
    ) {
        let Some((start, control_rx, signal_tx)) = crate::pkg::neuro::accept_start(executor).await
        else {
            return;
        };
        let fut = self.think(ctx, provider, &start.messages, &start.tools, &start.options);
        crate::pkg::neuro::complete_unary(control_rx, signal_tx, fut).await;
    }

    /// 文本转向量（原始向量）
    ///
    /// 默认实现显式失败：只有厂商实现（[`CortexDaoRegistry::embed_dao`] 选出的
    /// OpenAI 兼容 DAO）具备向量化能力。chat 协议实现（如 Responses DAO）不提供
    /// 该能力，也不应被路由到 —— 默认失败把「误路由」变成可见错误而非静默走错端点。
    async fn embed(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProviderPo,
        _texts: &[String],
    ) -> Result<Vec<Vec<f32>>> {
        Err(err!(
            UnsupportedOperation,
            "this CortexDao does not support embeddings; route via CortexDaoRegistry::embed_dao"
        ))
    }

    /// 向量化实体（返回完整 VectorIndexParams，用于索引场景）
    async fn embed_entity(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        entity: &dyn Vectorizable,
    ) -> Result<VectorIndexParams> {
        let text = entity.vectorize_text();
        let vectors = self
            .embed(ctx, provider, std::slice::from_ref(&text))
            .await?;
        let vector = vectors.into_iter().next().unwrap_or_default();
        let payload = entity.vector_payload();
        let payload_hash = payload.hash();
        Ok(VectorIndexParams {
            vector,
            content_hash: entity.vector_content_hash(),
            payload,
            payload_hash,
            model_provider_id: provider.id.clone(),
            embedding_model: provider.model_name.clone(),
            expire_at: entity.vector_expire_at(),
        })
    }

    /// 向量化搜索关键词（返回完整 VectorIndexParams，用于搜索场景）
    async fn embed_text_for_search(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        text: &str,
    ) -> Result<VectorIndexParams> {
        let vectors = self
            .embed(ctx, provider, std::slice::from_ref(&text.to_string()))
            .await?;
        let vector = vectors.into_iter().next().unwrap_or_default();
        Ok(VectorIndexParams {
            vector,
            content_hash: sha256::digest(text),
            // 搜索场景无实体，payload 为空（过滤条件由搜索侧谓词承担）
            payload: VectorPayload::default(),
            payload_hash: VectorPayload::default().hash(),
            model_provider_id: provider.id.clone(),
            embedding_model: provider.model_name.clone(),
            expire_at: None,
        })
    }
}

// ==================== Registry ====================

/// Cortex DAO 注册表
///
/// 协议选择已下沉到 [`provider_protocol`]：`chat_dao` / `embed_dao` 返回同一个协议适配器，
/// 它内部按 `config.api_flavor` + `provider_type` 调 [`provider_protocol::ChatProvider`] /
/// [`EmbeddingProvider`] trait 实现。registry 不再写 `match provider_type`——新增厂商 =
/// 在 pkg::provider 加一个 struct + impl 能力 trait，本层零改动。
///
/// 商用品类错配（如把 Jev 当对话模型、FastEmbed 无实现）在适配器入口返回明确的
/// `Unsupported`，不再 panic / 静默 fallback。
pub struct CortexDaoRegistry {
    adapter: Arc<openai::OpenAiCompatibleCortexDao>,
}

impl CortexDaoRegistry {
    fn new() -> Self {
        Self {
            adapter: Arc::new(openai::OpenAiCompatibleCortexDao::new()),
        }
    }

    /// 获取思考（`think()`）面 DAO
    ///
    /// 仅当 provider 未开启视觉时才套 [`NoVisionGuardDao`]：支持视觉的 provider
    /// 直接返回内层 DAO，热路径上零包装、零克隆。
    pub fn chat_dao(&self, provider: &ModelProviderPo) -> Arc<dyn CortexDao> {
        if provider_supports_vision(provider) {
            return self.adapter.clone();
        }
        Arc::new(NoVisionGuardDao {
            inner: self.adapter.clone(),
        })
    }

    /// 获取向量化（`embed()`）面 DAO
    ///
    /// 与 chat 的 `api_flavor` 无关：`/embeddings` 是独立端点，协议由
    /// [`provider_protocol::embedding_provider`] 按 provider_type 决定。
    pub fn embed_dao(&self, _provider: &ModelProviderPo) -> Arc<dyn CortexDao> {
        self.adapter.clone()
    }
}

/// 发送前的视觉能力门禁：两种协议共用一层，避免各自实现漂移
struct NoVisionGuardDao {
    inner: Arc<dyn CortexDao>,
}

#[async_trait]
impl CortexDao for NoVisionGuardDao {
    async fn think(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        messages: &[ChatMessage],
        tools: &[ToolDescriptor],
        options: &ModelCallOptions,
    ) -> Result<ThinkResult> {
        // 防御性口径：包装本身只在 `chat_dao` 判定无视觉时创建，但直接构造本
        // 包装的调用方（含测试）仍可能传入支持视觉的 provider。支持视觉时直通
        // 内层、零拷贝；不支持时才降级，能力位只探测一次。
        if provider_supports_vision(provider) {
            return self
                .inner
                .think(ctx, provider, messages, tools, options)
                .await;
        }
        let prepared = downgrade_messages(messages);
        self.inner
            .think(ctx, provider, &prepared, tools, options)
            .await
    }

    async fn think_channel(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        executor: NeuralExecutor,
    ) {
        if provider_supports_vision(provider) {
            return self.inner.think_channel(ctx, provider, executor).await;
        }
        // 无视觉能力：读 Start 后降级多模态消息，经聚合 think 回填终态
        let Some((start, control_rx, signal_tx)) = crate::pkg::neuro::accept_start(executor).await
        else {
            return;
        };
        let prepared = downgrade_messages(&start.messages);
        let fut = self
            .inner
            .think(ctx, provider, &prepared, &start.tools, &start.options);
        crate::pkg::neuro::complete_unary(control_rx, signal_tx, fut).await;
    }

    async fn embed(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>> {
        self.inner.embed(ctx, provider, texts).await
    }

    async fn embed_entity(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        entity: &dyn Vectorizable,
    ) -> Result<VectorIndexParams> {
        self.inner.embed_entity(ctx, provider, entity).await
    }

    async fn embed_text_for_search(
        &self,
        ctx: RequestContext,
        provider: &ModelProviderPo,
        text: &str,
    ) -> Result<VectorIndexParams> {
        self.inner.embed_text_for_search(ctx, provider, text).await
    }
}

static REGISTRY: OnceLock<CortexDaoRegistry> = OnceLock::new();

/// 获取 Cortex DAO Registry 单例
pub fn registry() -> &'static CortexDaoRegistry {
    REGISTRY
        .get()
        .expect("CortexDaoRegistry not initialized, call native::init() first")
}

/// 初始化 Cortex DAO Registry
pub fn init() {
    let _ = REGISTRY.set(CortexDaoRegistry::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::cortex_types::ImagePart;
    use common::enums::{ModelCapability, ModelProviderStatus, ProviderType};

    fn provider_with_config(config: &str) -> ModelProviderPo {
        ModelProviderPo {
            id: "p1".to_string(),
            name: "p1".to_string(),
            provider_type: ProviderType::Custom,
            model_name: "m".to_string(),
            capability: ModelCapability::Agent,
            api_key: String::new(),
            base_url: None,
            description: None,
            config: config.to_string(),
            status: ModelProviderStatus::Normal,
            created_by: "system".to_string(),
            modified_by: "system".to_string(),
            created_at: 0,
            updated_at: 0,
        }
    }

    fn multimodal() -> ChatMessage {
        ChatMessage::user_multimodal(
            "看图",
            vec![ImagePart {
                mime_type: "image/png".to_string(),
                data_base64: "AAAA".to_string(),
            }],
        )
    }

    #[test]
    fn default_config_downgrades_to_plain_user_with_placeholder() {
        let provider = provider_with_config("{}");
        let out = downgrade_messages_for_no_vision(&[multimodal()], &provider);
        match &out[0] {
            ChatMessage::User { content } => {
                assert!(content.starts_with("看图"));
                assert!(content.contains("[图片附件：共 1 张未展示：当前模型不支持视觉输入]"));
            }
            other => panic!("期望降级为纯文本 User，实际 {:?}", other),
        }
    }

    #[test]
    fn supports_vision_true_passes_through() {
        let provider = provider_with_config(r#"{"supports_vision": true}"#);
        let out = downgrade_messages_for_no_vision(&[multimodal()], &provider);
        assert!(matches!(out[0], ChatMessage::UserMultimodal { .. }));
    }

    #[test]
    fn dirty_config_falls_back_to_false_and_downgrades() {
        let provider = provider_with_config("not-json");
        let out = downgrade_messages_for_no_vision(&[multimodal()], &provider);
        assert!(matches!(out[0], ChatMessage::User { .. }));
    }

    #[test]
    fn plain_user_messages_untouched() {
        let provider = provider_with_config("{}");
        let out = downgrade_messages_for_no_vision(&[ChatMessage::user("hi")], &provider);
        match &out[0] {
            ChatMessage::User { content } => assert_eq!(content, "hi"),
            other => panic!("纯文本消息不得被降级改动，实际 {:?}", other),
        }
    }

    /// 批5：probe 改读结构体字段后行为等价断言——set_config 结构体字段 true
    /// 与 raw JSON 显式 true 两条写入路径均透传（单一事实源双向可写）
    #[test]
    fn supports_vision_via_struct_field_passes_through() {
        let mut provider = provider_with_config("{}");
        provider.update_config(|cfg| cfg.supports_vision = Some(true));
        let out = downgrade_messages_for_no_vision(&[multimodal()], &provider);
        assert!(matches!(out[0], ChatMessage::UserMultimodal { .. }));
    }

    /// 批5：显式 false 与非 bool 值（serde Err → 解析失败分支）均保守降级，
    /// 与批4 as_bool 失败行为等价
    #[test]
    fn explicit_false_and_non_bool_value_both_downgrade() {
        let explicit_false = provider_with_config(r#"{"supports_vision": false}"#);
        let out = downgrade_messages_for_no_vision(&[multimodal()], &explicit_false);
        assert!(matches!(out[0], ChatMessage::User { .. }));

        let non_bool = provider_with_config(r#"{"supports_vision": "yes"}"#);
        let out = downgrade_messages_for_no_vision(&[multimodal()], &non_bool);
        assert!(matches!(out[0], ChatMessage::User { .. }));
    }

    /// 接线回归：发送前的门禁确实把多模态改成文本（而非只在纯函数里生效）
    #[derive(Debug, Default)]
    struct RecordingDao {
        seen: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
    }

    #[async_trait]
    impl CortexDao for RecordingDao {
        async fn think(
            &self,
            _ctx: RequestContext,
            _provider: &ModelProviderPo,
            messages: &[ChatMessage],
            _tools: &[ToolDescriptor],
            _options: &ModelCallOptions,
        ) -> Result<ThinkResult> {
            self.seen.lock().expect("lock").push(messages.to_vec());
            Ok(ThinkResult::Final {
                content: "ok".to_string(),
                usage: Default::default(),
                reasoning_items: Vec::new(),
            })
        }

        async fn embed(
            &self,
            _ctx: RequestContext,
            _provider: &ModelProviderPo,
            _texts: &[String],
        ) -> Result<Vec<Vec<f32>>> {
            Err(err!(UnsupportedOperation, "stub"))
        }
    }

    #[sqlx::test]
    async fn no_vision_guard_downgrades_before_inner_think(pool: sqlx::SqlitePool) {
        let ctx = crate::pkg::request_context_test_support::new_test_ctx("u", pool);
        let inner = Arc::new(RecordingDao::default());
        let guard = NoVisionGuardDao {
            inner: inner.clone(),
        };
        let options = ModelCallOptions {
            thinking_intensity: None,
        };
        let no_vision = provider_with_config("{}");
        guard
            .think(ctx.clone(), &no_vision, &[multimodal()], &[], &options)
            .await
            .expect("think");
        assert!(matches!(
            &inner.seen.lock().expect("lock")[0][0],
            ChatMessage::User { .. }
        ));

        let with_vision = provider_with_config(r#"{"supports_vision": true}"#);
        guard
            .think(ctx, &with_vision, &[multimodal()], &[], &options)
            .await
            .expect("think");
        assert!(matches!(
            &inner.seen.lock().expect("lock")[1][0],
            ChatMessage::UserMultimodal { .. }
        ));
    }
}
