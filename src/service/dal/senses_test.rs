//! Senses DAL 单元测试
//!
//! 覆盖 Agent 级器官绑定（耳朵/嘴巴 provider 优先，失效回落全局默认）、
//! 标准音色风格的透传（不写 provider 配置、兜底默认模型仍保留），以及无器官时的显式报错。

use crate::models::agent::{AgentPo, AgentRuntimeConfig, VoiceRuntimeConfig};
use crate::models::model_provider::{ModelProvider, ModelProviderPo};
use crate::models::senses::Senses;
use crate::pkg::request_context::RequestContext;
use crate::service::dal::senses::{self, SensesDal};
use crate::service::dao::model_provider;
use common::enums::{AgentKind, ModelCapability, ProviderType, VoiceStyle};
use sqlx::SqlitePool;
use std::sync::Arc;

/// 构造一个指定能力的测试 provider（status=Normal + 非空 api_key + 协议支持该能力）
///
/// ASR / TTS 当前仅 Qwen（DashScope 原生族）有协议实现（`supports_capability`），
/// 故用 Qwen 作为可用器官候选；不可用形态由专门用例覆盖。
fn organ_provider(name: &str, capability: ModelCapability) -> ModelProvider {
    let po = ModelProviderPo::new(
        name.to_string(),
        ProviderType::Qwen,
        capability,
        "model-x".to_string(),
        "test-key".to_string(),
        None,
        None,
        "test".to_string(),
    );
    ModelProvider::from_po(po)
}

/// 构造一个未绑定器官、使用默认运行时配置的 Local AgentPo
fn plain_agent() -> AgentPo {
    let mut po = AgentPo::new(
        "Test Agent".to_string(),
        vec!["assistant".to_string()],
        "Test description".to_string(),
        vec!["chat".to_string()],
        "Test soul".to_string(),
        String::new(),
        "test-user".to_string(),
    );
    po.id = "test-agent".to_string();
    po.kind = AgentKind::Local;
    po
}

/// 以测试 pool 初始化全局 model_provider DAO，返回 `(dal, ctx, dao)`
async fn init_senses_env(
    pool: SqlitePool,
) -> (
    Arc<dyn SensesDal>,
    RequestContext,
    Arc<dyn model_provider::ModelProviderDao + Send + Sync>,
) {
    model_provider::init();
    let dao = model_provider::dao();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    (senses::new(dao.clone()), ctx, dao)
}

/// 同时插入绑定候选与默认耳朵/嘴巴，返回四者 id
///
/// 默认取法按 `created_at DESC`（最新一条）→ 先插绑定候选，后插默认，保证默认唯一确定。
async fn seed_organs(
    ctx: &RequestContext,
    dao: &Arc<dyn model_provider::ModelProviderDao + Send + Sync>,
) -> (String, String, String, String) {
    let bound_ear = organ_provider("Bound Ear", ModelCapability::Asr);
    dao.insert(ctx.clone(), &bound_ear.po).await.unwrap();
    let bound_mouth = organ_provider("Bound Mouth", ModelCapability::Tts);
    dao.insert(ctx.clone(), &bound_mouth.po).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let default_ear = organ_provider("Default Ear", ModelCapability::Asr);
    dao.insert(ctx.clone(), &default_ear.po).await.unwrap();
    let default_mouth = organ_provider("Default Mouth", ModelCapability::Tts);
    dao.insert(ctx.clone(), &default_mouth.po).await.unwrap();
    (
        default_ear.po.id,
        bound_ear.po.id,
        default_mouth.po.id,
        bound_mouth.po.id,
    )
}

/// Agent 绑定的耳朵/嘴巴优先于全局默认，音色风格取 runtime_config.voice.style
#[sqlx::test]
async fn wake_senses_prefers_bound_organs_and_voice(pool: SqlitePool) {
    let (dal, ctx, dao) = init_senses_env(pool).await;
    let (_, bound_ear, _, bound_mouth) = seed_organs(&ctx, &dao).await;

    let mut agent = plain_agent();
    agent.ear_provider_id = Some(bound_ear.clone());
    agent.mouth_provider_id = Some(bound_mouth.clone());
    agent.set_runtime_config(&AgentRuntimeConfig {
        voice: Some(VoiceRuntimeConfig {
            style: Some(VoiceStyle::GentleFemale),
        }),
        ..Default::default()
    });

    let senses = dal.wake_senses(ctx, &agent).await.unwrap();
    assert_eq!(
        senses.ear().map(|p| p.id.as_str()),
        Some(bound_ear.as_str()),
        "绑定的耳朵应优先于全局默认"
    );
    assert_eq!(
        senses.mouth().map(|p| p.id.as_str()),
        Some(bound_mouth.as_str()),
        "绑定的嘴巴应优先于全局默认"
    );
    assert_eq!(senses.voice_style(), Some(VoiceStyle::GentleFemale));
}

/// 未绑定（None 或空白串）回落全局默认；音色风格来自 Agent 配置，兜底默认模型下仍保留
#[sqlx::test]
async fn wake_senses_unbound_falls_back_to_defaults(pool: SqlitePool) {
    let (dal, ctx, dao) = init_senses_env(pool).await;
    let (default_ear, _, default_mouth, _) = seed_organs(&ctx, &dao).await;

    let mut agent = plain_agent();
    agent.ear_provider_id = Some("   ".to_string());
    agent.mouth_provider_id = None;
    agent.set_runtime_config(&AgentRuntimeConfig {
        voice: Some(VoiceRuntimeConfig {
            style: Some(VoiceStyle::SweetFemale),
        }),
        ..Default::default()
    });

    let senses = dal.wake_senses(ctx, &agent).await.unwrap();
    assert_eq!(
        senses.ear().map(|p| p.id.as_str()),
        Some(default_ear.as_str())
    );
    assert_eq!(
        senses.mouth().map(|p| p.id.as_str()),
        Some(default_mouth.as_str())
    );
    assert_eq!(
        senses.voice_style(),
        Some(VoiceStyle::SweetFemale),
        "未绑定嘴巴时仍保留 Agent 的标准音色风格（协议层翻译到默认模型）"
    );
}

/// 绑定指向能力不匹配的 provider（拿嘴巴当耳朵）→ 回落全局默认而非误用
#[sqlx::test]
async fn wake_senses_bound_wrong_capability_falls_back(pool: SqlitePool) {
    let (dal, ctx, dao) = init_senses_env(pool).await;
    let (default_ear, bound_ear, default_mouth, bound_mouth) = seed_organs(&ctx, &dao).await;

    let mut agent = plain_agent();
    // 耳朵绑定到 TTS provider；嘴巴绑定到 ASR provider
    agent.ear_provider_id = Some(bound_mouth);
    agent.mouth_provider_id = Some(bound_ear);

    let senses = dal.wake_senses(ctx, &agent).await.unwrap();
    assert_eq!(
        senses.ear().map(|p| p.id.as_str()),
        Some(default_ear.as_str())
    );
    assert_eq!(
        senses.mouth().map(|p| p.id.as_str()),
        Some(default_mouth.as_str())
    );
}

/// 无任何可用 provider → 两侧留 None（降级不报错）
#[sqlx::test]
async fn wake_senses_without_providers_degrades_to_none(pool: SqlitePool) {
    let (dal, ctx, _dao) = init_senses_env(pool).await;
    let senses = dal.wake_senses(ctx, &plain_agent()).await.unwrap();
    assert!(senses.ear().is_none());
    assert!(senses.mouth().is_none());
    assert_eq!(senses.voice_style(), None);
}

/// 未装配器官时：转写与取嘴巴 DAO 都是显式错误（调用方据此降级）
#[sqlx::test]
async fn missing_organs_return_explicit_errors(pool: SqlitePool) {
    let (dal, ctx, _dao) = init_senses_env(pool).await;
    let empty = Senses::default();

    let err = match dal.transcribe(ctx, &empty, b"audio").await {
        Ok(_) => panic!("无耳朵应报错"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("未装配耳朵"),
        "错误信息应明确指出缺少耳朵，实际: {err}"
    );
    let err = match dal.mouth_dao(&empty) {
        Ok(_) => panic!("无嘴巴应报错"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("未装配嘴巴"),
        "错误信息应明确指出缺少嘴巴，实际: {err}"
    );
}

/// 绑定到不可用 provider（停用 / 空 api_key / 厂商无该协议）→ 回落全局默认，不误用
#[sqlx::test]
async fn wake_senses_unusable_bound_falls_back_to_default(pool: SqlitePool) {
    let (dal, ctx, dao) = init_senses_env(pool).await;
    let (default_ear, _bound_ear, default_mouth, _) = seed_organs(&ctx, &dao).await;

    // 1) 停用的 Asr 候选：不能作为耳朵
    let mut disabled = organ_provider("Disabled Ear", ModelCapability::Asr);
    disabled.po.status = common::enums::ModelProviderStatus::Disabled;
    dao.insert(ctx.clone(), &disabled.po).await.unwrap();
    // 2) api_key 为空的 Tts 候选：不能作为嘴巴
    let mut empty_key = organ_provider("No-Key Mouth", ModelCapability::Tts);
    empty_key.po.api_key = "   ".to_string();
    dao.insert(ctx.clone(), &empty_key.po).await.unwrap();

    let mut agent = plain_agent();
    agent.ear_provider_id = Some(disabled.po.id.clone());
    agent.mouth_provider_id = Some(empty_key.po.id.clone());

    let senses = dal.wake_senses(ctx, &agent).await.unwrap();
    assert_eq!(
        senses.ear().map(|p| p.id.as_str()),
        Some(default_ear.as_str()),
        "停用的绑定耳朵必须回落全局默认"
    );
    assert_eq!(
        senses.mouth().map(|p| p.id.as_str()),
        Some(default_mouth.as_str()),
        "空 api_key 的绑定嘴巴必须回落全局默认"
    );
}

/// 无 Agent 上下文：默认装配走全局默认耳朵/嘴巴（无音色风格）
#[sqlx::test]
async fn wake_default_senses_uses_global_defaults(pool: SqlitePool) {
    let (dal, ctx, dao) = init_senses_env(pool).await;
    let (default_ear, _, default_mouth, _) = seed_organs(&ctx, &dao).await;

    let senses = dal.wake_default_senses(ctx).await.unwrap();
    assert_eq!(
        senses.ear().map(|p| p.id.as_str()),
        Some(default_ear.as_str())
    );
    assert_eq!(
        senses.mouth().map(|p| p.id.as_str()),
        Some(default_mouth.as_str())
    );
    assert_eq!(senses.voice_style(), None);
}
