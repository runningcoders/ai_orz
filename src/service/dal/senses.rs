//! Senses DAL 模块（对称 [`crate::service::dal::brain`]）
//!
//! # 职责
//!
//! 耳朵 / 嘴巴是 Agent 的**感官器官**，与大脑 / 小脑同构：
//!
//! | | 思考器官 | 感官器官 |
//! |---|---|---|
//! | models 实体 | `Brain { model_provider, cerebellum }` | `Senses { ear, mouth }` |
//! | DAL 装配 | `BrainDal::wake_brain` | `SensesDal::wake_senses` |
//! | DAL 统一调用 | `BrainDal::think`（从 PO 现场造 `chat_dao`） | `SensesDal::transcribe`/`synthesize`（从 PO 现场造 `AsrDao`/`TtsDao`） |
//! | domain 句柄 | `brain_dal()` | `senses_dal()` |
//!
//! **DAO 只在此层现场构造**：models 层的 `Senses` 只持 provider 配置对象（PO），
//! 正如 `Brain` 不持 `Arc<dyn CortexDao>`。调用点拿 `&Senses` 传进来，本 DAL 用 PO
//! 造 DAO 执行——所有「选路 + 造 DAO」决策收敛在此一处。
//!
//! # 装配口径
//!
//! `wake_senses` 按 `AgentPo` 的绑定 ID 解析 `ear`/`mouth`，未绑定或失效时按
//! `capability=Asr/Tts` 取全局默认 provider（对称 `wake_brain` 的小脑默认兜底）。
//! `voice_style` 直接从 `runtime_config.voice.style` 带出，**不改写 provider 配置**；
//! 翻译成下游 `input.voice` 由协议层（`pkg::adapter::audio::resolve_tts_voice`）负责。

use crate::models::agent::AgentPo;
use crate::models::senses::Senses;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::provider::audio::resolve_timeout;
use crate::pkg::provider::audio_transport::{AudioTransport, ReqwestAudioTransport};
use crate::service::dao::audio::{AsrDao, AsrDaoImpl, TtsDao, TtsDaoImpl};
use crate::service::dao::model_provider::ModelProviderDao;
use async_trait::async_trait;
use common::api::voice::AudioChunk;
use common::enums::ModelCapability;
use common::error::{Error, ErrorCode, Result};
use std::sync::{Arc, OnceLock};

// ==================== 单例管理（对称 brain::dal/init）====================

static SENSES_DAL: OnceLock<Arc<dyn SensesDal>> = OnceLock::new();

/// 获取 Senses DAL 单例（须在 `init_all()` 之后）
pub fn dal() -> Arc<dyn SensesDal> {
    SENSES_DAL.get().cloned().unwrap()
}

/// 初始化 Senses DAL（组合 model_provider DAO，与 brain DAL 同依赖）
pub fn init() {
    let _ = SENSES_DAL.set(new(crate::service::dao::model_provider::dao()));
}

/// 创建 Senses DAL（返回 trait 对象）
pub fn new(model_provider_dao: Arc<dyn ModelProviderDao + Send + Sync>) -> Arc<dyn SensesDal> {
    Arc::new(SensesDalImpl { model_provider_dao })
}

// ==================== Trait ====================

/// 感官 DAL：装配 Agent 的耳朵 / 嘴巴 + 统一调用入口
#[async_trait]
pub trait SensesDal: Send + Sync {
    /// 装配 Senses（对称 `BrainDal::wake_brain`）
    ///
    /// 按 Agent 的 `ear_provider_id` / `mouth_provider_id` 绑定解析 provider：
    /// 绑定优先，但须通过可用性校验（status=Normal / 能力匹配 / api_key 非空 /
    /// 协议已实现，统一口径 `pkg::provider::provider_record_usable`）；
    /// 未绑定或失效时回落 `capability=Asr/Tts` 的全局默认；任一侧取不到就留
    /// `None`（失败降级，不阻断）。
    async fn wake_senses(&self, ctx: RequestContext, agent: &AgentPo) -> Result<Senses>;

    /// 无 Agent 上下文时的默认装配（全局默认耳朵/嘴巴，无音色风格）
    ///
    /// HTTP 控制面/无 agent_id 场景走这里，不再伪造空 `AgentPo` 占位。
    async fn wake_default_senses(&self, ctx: RequestContext) -> Result<Senses>;

    /// 耳朵统一调用：从 `senses.ear` 现场造 `AsrDao` → 转写
    ///
    /// `senses` 无 ear 时返回明确错误（调用方决定降级）。
    async fn transcribe(
        &self,
        ctx: RequestContext,
        senses: &Senses,
        audio: &[u8],
    ) -> Result<AsrTranscript>;

    /// 嘴巴统一调用：从 `senses.mouth` 现场造 `TtsDao` → 合成
    async fn synthesize(
        &self,
        ctx: RequestContext,
        senses: &Senses,
        text: &str,
    ) -> Result<Vec<AudioChunk>>;

    /// 取嘴巴 DAO（供需要持有句柄的调用方，如 ReflexAudioBridge）
    ///
    /// 与 `synthesize` 同源造 DAO，只是把句柄交出去而非立即调用。
    fn mouth_dao(&self, senses: &Senses) -> Result<Arc<dyn TtsDao>>;

    /// 取耳朵 DAO（对称 `mouth_dao`；供需要句柄 + provider 元信息的调用方）
    fn ear_dao(&self, senses: &Senses) -> Result<Arc<dyn AsrDao>>;
}

// ==================== 实现 ====================

struct SensesDalImpl {
    model_provider_dao: Arc<dyn ModelProviderDao + Send + Sync>,
}

impl SensesDalImpl {
    /// 从 ear PO 现场造 AsrDao（对称 `registry().chat_dao(provider)`）
    fn ear_dao(&self, senses: &Senses) -> Result<Arc<dyn AsrDao>> {
        let po = senses.ear().ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidRequest,
                "Agent 未装配耳朵（ear）：没有可用的 ASR provider".to_string(),
            )
        })?;
        let transport: Arc<dyn AudioTransport> =
            Arc::new(ReqwestAudioTransport::new(resolve_timeout(po))?);
        Ok(Arc::new(AsrDaoImpl::new(po.clone(), transport)))
    }
}

#[async_trait]
impl SensesDal for SensesDalImpl {
    async fn wake_senses(&self, ctx: RequestContext, agent: &AgentPo) -> Result<Senses> {
        // 按 Agent 绑定解析（未绑定/不可用回落全局默认）；任一侧取不到留 None，失败降级不阻断。
        let ear = crate::service::dal::model_provider::resolve_bound_or_default_provider(
            self.model_provider_dao.as_ref(),
            &ctx,
            agent.ear_provider_id.as_deref(),
            ModelCapability::Asr,
            "wake_senses",
        )
        .await;
        let mouth = crate::service::dal::model_provider::resolve_bound_or_default_provider(
            self.model_provider_dao.as_ref(),
            &ctx,
            agent.mouth_provider_id.as_deref(),
            ModelCapability::Tts,
            "wake_senses",
        )
        .await;
        // 嘴巴音色风格来自 Agent runtime_config.voice.style（标准业务档位，None 跟随模型默认）
        let voice_style = agent.get_runtime_config().voice.and_then(|v| v.style);
        Ok(Senses {
            ear,
            mouth,
            voice_style,
        })
    }

    async fn wake_default_senses(&self, ctx: RequestContext) -> Result<Senses> {
        let ear = crate::service::dal::model_provider::resolve_bound_or_default_provider(
            self.model_provider_dao.as_ref(),
            &ctx,
            None,
            ModelCapability::Asr,
            "wake_senses",
        )
        .await;
        let mouth = crate::service::dal::model_provider::resolve_bound_or_default_provider(
            self.model_provider_dao.as_ref(),
            &ctx,
            None,
            ModelCapability::Tts,
            "wake_senses",
        )
        .await;
        Ok(Senses {
            ear,
            mouth,
            voice_style: None,
        })
    }

    async fn transcribe(
        &self,
        ctx: RequestContext,
        senses: &Senses,
        audio: &[u8],
    ) -> Result<AsrTranscript> {
        self.ear_dao(senses)?.transcribe(ctx, audio).await
    }

    async fn synthesize(
        &self,
        ctx: RequestContext,
        senses: &Senses,
        text: &str,
    ) -> Result<Vec<AudioChunk>> {
        self.mouth_dao(senses)?.synthesize(ctx, text).await
    }

    fn mouth_dao(&self, senses: &Senses) -> Result<Arc<dyn TtsDao>> {
        let po = senses
            .mouth()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidRequest,
                    "Agent 未装配嘴巴（mouth）：没有可用的 TTS provider".to_string(),
                )
            })?
            .clone();
        let transport: Arc<dyn AudioTransport> =
            Arc::new(ReqwestAudioTransport::new(resolve_timeout(&po))?);
        // 音色风格作为标准业务档位随 DAO 下传，协议层按厂商翻译为下游 voice 参数；
        // 不修改 provider 配置，保证切换/兜底模型时 Agent 配置仍然可用。
        Ok(Arc::new(
            TtsDaoImpl::new(po, transport).with_voice_style(senses.voice_style()),
        ))
    }

    fn ear_dao(&self, senses: &Senses) -> Result<Arc<dyn AsrDao>> {
        self.ear_dao(senses)
    }
}
