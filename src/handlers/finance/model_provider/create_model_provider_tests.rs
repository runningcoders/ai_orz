//! Create / Update / Get Model Provider handler 的单测（P0a 语音五官 + P0a-补 voice 契约）
//!
//! ## 覆盖点一：`max_context_length` 的**正向白名单**判据
//! 回归的两态缺陷：原判据是 `!is_embedding()`，只要不是 Embedding 就当成
//! 「对话类」强制要求上下文窗口 —— Asr / Tts 第一次配置就会被挡住，且编译不报错。
//!
//! ## 覆盖点二：`voice` 的**写读闭环**（create → get → update → get）
//! 这是 P0a 遗留缺口的回归守卫：`ModelProviderConfig.voice` 当时只落在内部模型上，
//! API 契约层（Create / Update / Get 三个 DTO）完全不可达 —— 前端填的音色会被
//! **静默丢弃**。只断言「DTO 上有字段」抓不住这类缺陷（字段在、handler 不接、
//! 读侧不回填，全都编译通过且断言为真），所以这里的判据一律是：
//! **写进去 → 从 get 读回来相等**，外加三态语义（未配置 / 空白清除 / 非空覆盖）。
//!
//! 本测试直接调 handler 函数（`#[generate_http_handler]` 保留原函数可见性），
//! 因此校验分支与落库链路都是**真实执行**的，不是复刻一份逻辑来断言自己。

use super::*;
use crate::handlers::finance::model_provider::get_model_provider::get_model_provider;
use crate::handlers::finance::model_provider::update_model_provider::update_model_provider;
use common::api::{
    CreateModelProviderRequest, GetModelProviderRequest, GetModelProviderResponse,
    UpdateModelProviderRequest,
};
use common::enums::{ModelCapability, ModelProviderStatus, ProviderType};

/// 构造创建请求（除能力外全部字段合法，使失败只能来自上下文窗口校验）
fn request(
    capability: ModelCapability,
    max_context_length: Option<i32>,
) -> CreateModelProviderRequest {
    request_with_voice(capability, max_context_length, None)
}

/// 同上，但可指定 `voice`（音色相关用例用；其余字段仍全部合法）
fn request_with_voice(
    capability: ModelCapability,
    max_context_length: Option<i32>,
    voice: Option<&str>,
) -> CreateModelProviderRequest {
    CreateModelProviderRequest {
        name: format!("测试-{capability:?}-{voice:?}"),
        provider_type: ProviderType::Qwen,
        capability,
        model_name: "qwen-audio-3.0-tts-plus".to_string(),
        api_key: "sk-test".to_string(),
        base_url: Some("https://example.invalid/v1".to_string()),
        description: None,
        max_context_length,
        recommended_context_length: None,
        access_mode: None,
        supports_vision: None,
        api_flavor: None,
        thinking_intensity: None,
        // 语音能力必须显式协议（缺它 adapter 会硬失败）；其余能力走缺省。
        // 这里跟随能力真值而非恒 None，是为了让本夹具在「创建后再调用」的用例里
        // 也能走通——恒 None 会让 Tts/Asr 用例在 adapter 侧撞配置错误。
        protocol: capability
            .requires_explicit_protocol()
            .then_some(::common::enums::AudioProtocol::DashScopeNative),
        voice: voice.map(str::to_string),
    }
}

/// 读回详情（`get_model_provider` handler 的真实链路，含 config 反序列化）
async fn read_back(ctx: RequestContext, id: &str) -> GetModelProviderResponse {
    get_model_provider(
        ctx,
        GetModelProviderRequest {
            id: id.to_string(),
            ..Default::default()
        },
    )
    .await
    .expect("get_model_provider 应能读回刚写入的 provider")
}

/// Asr / Tts **不填** `max_context_length` 必须创建成功（两态推论会在这里被挡）
#[sqlx::test]
async fn asr_and_tts_create_without_context_length_succeeds(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    for capability in [ModelCapability::Asr, ModelCapability::Tts] {
        let created = create_model_provider(ctx.clone(), request(capability, None))
            .await
            .unwrap_or_else(|e| {
                panic!("{capability:?} 不填 max_context_length 必须能创建，实际报错：{e}")
            });
        assert!(!created.id.is_empty());
    }
}

/// Agent（及 Decision）**不填** `max_context_length` 仍必须被拒（守住原红线）
#[sqlx::test]
async fn agent_create_without_context_length_is_rejected(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    for capability in [ModelCapability::Agent, ModelCapability::Decision] {
        let err = create_model_provider(ctx.clone(), request(capability, None))
            .await
            .expect_err("{capability:?} 缺上下文窗口必须被拒");
        assert!(
            err.to_string().contains("max_context_length"),
            "{capability:?} 的错误信息应指明 max_context_length，实际：{err}"
        );
    }
}

/// 填了合法 `max_context_length` 时 Agent 正常创建（证明拒绝只源于缺失，不是无差别拒绝）
#[sqlx::test]
async fn agent_create_with_context_length_succeeds(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    let created = create_model_provider(ctx, request(ModelCapability::Agent, Some(128_000)))
        .await
        .expect("Agent 填写上下文窗口后应能创建");
    assert!(!created.id.is_empty());
}

// ---------------------------------------------------------------------------
// voice 契约写读闭环（P0a-补）
// ---------------------------------------------------------------------------

/// **本次缺口的回归守卫**：Tts + voice 创建 → get 读回相等。
///
/// 只测「DTO 有字段」没有意义 —— 缺口正是「字段/模型都在，契约层与 handler
/// 不接」，那种形态下所有字段存在性断言都是绿的。唯一能抓住它的是端到端闭环。
#[sqlx::test]
async fn tts_voice_survives_create_and_reads_back(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    let created = create_model_provider(
        ctx.clone(),
        request_with_voice(ModelCapability::Tts, None, Some("Cherry")),
    )
    .await
    .expect("Tts 填 voice 应能创建");

    let detail = read_back(ctx, &created.id).await;
    assert_eq!(
        detail.voice.as_deref(),
        Some("Cherry"),
        "voice 必须能写进去再从 get 读回来：契约层不通时会静默丢弃（后端拿到 None）"
    );
}

/// **决定固化**：非 Tts（Agent）填 voice 也照常创建成功 —— 本单刻意**不做**
/// 能力联动校验，避免后人以为是漏了而去补一道会把配置挡在外面的门。
///
/// 语义边界（写进断言，免得后人凭猜测改动）：
/// - 平台只**透传**音色，清单在下游 TTS 服务端，复制一份进平台＝必然漂移；
/// - 因此非 Tts 的值不校验、不报错、也不静默丢弃（存进 config 原样读回），
///   运行时由 adapter 按能力决定是否使用 —— Agent 等能力忽略此字段。
#[sqlx::test]
async fn non_tts_voice_is_ignored_not_rejected(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    let created = create_model_provider(
        ctx.clone(),
        request_with_voice(ModelCapability::Agent, Some(128_000), Some("Cherry")),
    )
    .await
    .expect("非 Tts 填 voice 不应被校验拒绝（本单刻意不做能力联动）");

    let detail = read_back(ctx, &created.id).await;
    assert_eq!(
        detail.voice.as_deref(),
        Some("Cherry"),
        "非 Tts 的 voice 是「存了但运行时不使用」，不是「被丢弃」——静默丢弃会让\
         能力升级（改成 Tts）后配置莫名其妙消失"
    );
}

/// **toggle 不许搞掉音色**：仅 `status` 有值、其余字段全 None 的 Update
/// （＝前端 `toggle_model_provider` 的 `..Default::default()` 路径），
/// voice 必须原样保留。
///
/// 两种错误实现会被这条抓住：
/// ① 用请求体整体覆盖 config（None 即清空）—— 点一下启用，音色没了；
/// ② 在 None 分支写 `cfg.voice = None`（把「不变更」误实现成「清除」）。
#[sqlx::test]
async fn status_only_update_preserves_voice(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    let created = create_model_provider(
        ctx.clone(),
        request_with_voice(ModelCapability::Tts, None, Some("Cherry")),
    )
    .await
    .expect("Tts 填 voice 应能创建");

    // 与 frontend/src/api/finance.rs 的 toggle_model_provider 逐字同构
    let toggled = update_model_provider(
        ctx.clone(),
        UpdateModelProviderRequest {
            id: created.id.clone(),
            status: Some(ModelProviderStatus::Normal.to_i32()),
            ..Default::default()
        },
    )
    .await
    .expect("仅改 status 的 Update 应成功");

    assert_eq!(toggled.status, ModelProviderStatus::Normal.to_i32());
    let detail = read_back(ctx, &created.id).await;
    assert_eq!(
        detail.voice.as_deref(),
        Some("Cherry"),
        "status-only Update（toggle 路径）不得清掉 voice：None 的语义是「不变更」"
    );
}

/// **空白=清除**：Update 传 `Some("   ")` → 再 get 得 None。
///
/// doc 承诺了「传入 trim 后为空的字符串表示清除配置」，就必须有覆盖点，
/// 否则该语义无守卫（与 `max_context_length` 的 `Some(0)`=清除同构）。
#[sqlx::test]
async fn update_blank_voice_clears_config(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    let created = create_model_provider(
        ctx.clone(),
        request_with_voice(ModelCapability::Tts, None, Some("Cherry")),
    )
    .await
    .expect("Tts 填 voice 应能创建");

    update_model_provider(
        ctx.clone(),
        UpdateModelProviderRequest {
            id: created.id.clone(),
            voice: Some("   ".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("空白 voice 应被接受（= 清除，不是错误）");

    let detail = read_back(ctx, &created.id).await;
    assert_eq!(
        detail.voice, None,
        "trim 后为空必须落成 None（清除），而不是把空白串存进 config"
    );
}

/// **覆盖**：Update 传新的非空值 → get 得新值。
///
/// 三态语义的第三态（未配置 / 清除 / 覆盖）—— 缺这一条时，「更新音色」这条
/// 主路径没有任何断言兜底（create 只覆盖了首写）。任务书未列，属主动补的守卫。
#[sqlx::test]
async fn update_voice_overwrites_previous_value(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    let created = create_model_provider(
        ctx.clone(),
        request_with_voice(ModelCapability::Tts, None, Some("Cherry")),
    )
    .await
    .expect("Tts 填 voice 应能创建");

    update_model_provider(
        ctx.clone(),
        UpdateModelProviderRequest {
            id: created.id.clone(),
            // 前后带空白：同时验证写入侧 trim（存进去的是 "longxiaochun_v2"）
            voice: Some("  longxiaochun_v2  ".to_string()),
            ..Default::default()
        },
    )
    .await
    .expect("改音色应成功");

    let detail = read_back(ctx, &created.id).await;
    assert_eq!(
        detail.voice.as_deref(),
        Some("longxiaochun_v2"),
        "非空 voice 必须覆盖旧值并 trim：旧值残留或空白未去都算失败"
    );
}
