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
use common::enums::{
    ChatApiFlavor, ModelAccessMode, ModelCapability, ModelProviderStatus, ProviderType,
    ThinkingIntensity,
};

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
        // 厂商随能力取一个**真实可用**的组合：Decision 目前只有 Jev，其余用 Qwen。
        // 夹具不能再用「Qwen + Decision」——组合校验会先于被测的上下文校验拦下。
        provider_type: match capability {
            ModelCapability::Decision => ProviderType::Jev,
            _ => ProviderType::Qwen,
        },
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

/// 读回**落盘的 config 原文**（不是 DTO）
///
/// 「这个字段有没有真的写进 config」只能看原始 JSON：DTO 读侧对 `access_mode` /
/// `supports_vision` / `api_flavor` 走 `_or_default()`，「没写」与「写了默认值」
/// 在 DTO 上同形，用 DTO 断言等于给自己发假绿。
async fn read_config_json(ctx: RequestContext, id: &str) -> serde_json::Value {
    let provider = crate::service::domain::finance::domain()
        .model_provider_manage()
        .get_model_provider(ctx, id)
        .await
        .expect("get_model_provider 查询失败")
        .expect("provider 应存在");
    serde_json::from_str(&provider.po.config).expect("config 应是合法 JSON")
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

/// Embedding 的上下文窗口**可配但非必填**：不填能创建（存量配置没有该字段，
/// 强制必填会把已跑通的向量模型判成残缺），填了必须原样落盘。
#[sqlx::test]
async fn embedding_context_length_is_optional_but_persisted(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    // 不填：照常创建
    create_model_provider(ctx.clone(), request(ModelCapability::Embedding, None))
        .await
        .expect("Embedding 不填 max_context_length 必须能创建（非必填）");

    // 填了：必须落盘（向量模型的输入上限是真实约束，不能被归一化丢掉）
    let mut req = request(ModelCapability::Embedding, Some(8_191));
    req.recommended_context_length = Some(4_000);
    let created = create_model_provider(ctx.clone(), req)
        .await
        .expect("Embedding 填上下文窗口应能创建");
    let cfg = read_config_json(ctx, &created.id).await;
    assert_eq!(
        cfg.get("max_context_length").and_then(|v| v.as_i64()),
        Some(8_191),
        "向量模型的 token 输入上限必须落盘；实际 config={cfg}"
    );
    assert_eq!(
        cfg.get("recommended_context_length")
            .and_then(|v| v.as_i64()),
        Some(4_000),
        "推荐上下文长度必须落盘；实际 config={cfg}"
    );
}

/// Embedding 与 Decision 都接收图像：`supports_vision` 必须可配、可落盘；
/// 不适用的 `access_mode` / `api_flavor` 仍不写入。
#[sqlx::test]
async fn embedding_and_decision_persist_vision_but_not_chat_fields(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    for capability in [ModelCapability::Embedding, ModelCapability::Decision] {
        let mut req = request(capability, Some(8_191));
        req.supports_vision = Some(true);
        // 这两个是 chat 专属：即使客户端硬塞也不得落盘
        req.access_mode = Some(ModelAccessMode::NonStream);
        req.api_flavor = Some(ChatApiFlavor::ChatCompletions);

        let created = create_model_provider(ctx.clone(), req)
            .await
            .unwrap_or_else(|e| panic!("{capability:?} 带 vision 必须能创建，实际：{e}"));
        let cfg = read_config_json(ctx.clone(), &created.id).await;

        assert_eq!(
            cfg.get("supports_vision").and_then(|v| v.as_bool()),
            Some(true),
            "{capability:?} 接收图像输入，supports_vision 必须落盘；实际 config={cfg}"
        );
        for key in ["access_mode", "api_flavor"] {
            assert!(
                cfg.get(key).is_none(),
                "{capability:?} 无 chat 协议，{key} 不得落盘；实际 config={cfg}"
            );
        }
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

/// **配置项 × 能力归一化**：该能力下没有语义的字段**不落盘**。
///
/// 旧形态是「存了但运行时忽略」（`non_tts_voice_is_ignored_not_rejected` 曾这么锁），
/// 结果是 config 里躺着一堆对该能力永远不生效的键：排障时看不出哪条配置真的在起作用，
/// 而且和「Embedding 也写 api_flavor=Responses 导致向量化走错协议」是同一类隐患。
///
/// 现在的判据是 `ProviderConfigField` × 能力矩阵（`ModelCapability::supports_field`），
/// create 与 update 同源。断言必须看**落盘 JSON**，不能只看 DTO ——
/// `access_mode` / `supports_vision` / `api_flavor` 的读侧走 `_or_default()`，
/// 「没写」与「写了默认值」在 DTO 上完全同形（假绿）。
#[sqlx::test]
async fn non_applicable_fields_are_not_persisted(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user-001", pool);

    // Tts：只有 voice 有意义；其余五项全填也必须被丢弃
    let mut tts = request_with_voice(ModelCapability::Tts, Some(1_000), Some("Cherry"));
    tts.access_mode = Some(ModelAccessMode::NonStream);
    tts.supports_vision = Some(true);
    tts.api_flavor = Some(ChatApiFlavor::ChatCompletions);
    tts.thinking_intensity = Some(ThinkingIntensity::new(50));
    let created = create_model_provider(ctx.clone(), tts)
        .await
        .expect("Tts 创建不应因多余字段被拒（归一化不是校验）");

    let cfg = read_config_json(ctx.clone(), &created.id).await;
    for key in [
        "access_mode",
        "supports_vision",
        "api_flavor",
        "thinking_intensity",
        "max_context_length",
        "recommended_context_length",
    ] {
        assert!(
            cfg.get(key).is_none(),
            "Tts 下 {key} 无语义，不得落盘；实际 config={cfg}"
        );
    }
    assert_eq!(cfg.get("voice").and_then(|v| v.as_str()), Some("Cherry"));

    // Agent：voice 无意义，必须丢弃（音色是 Tts 合成参数，耳朵/大脑都用不上）
    let mut agent = request(ModelCapability::Agent, Some(128_000));
    agent.voice = Some("Cherry".to_string());
    let created = create_model_provider(ctx.clone(), agent)
        .await
        .expect("Agent 创建应成功");
    let cfg = read_config_json(ctx, &created.id).await;
    assert!(
        cfg.get("voice").is_none(),
        "Agent 下 voice 无语义，不得落盘；实际 config={cfg}"
    );
    assert_eq!(
        cfg.get("max_context_length").and_then(|v| v.as_i64()),
        Some(128_000),
        "Agent 的上下文窗口必须照常落盘（对照项，证明不是整体不写入）"
    );
}

/// Update 也走同一矩阵：能力不接受的字段**保持原值/不变更**，而不是被请求体覆盖。
///
/// 关键差异：create 的归一化是「丢弃」，update 的是「整块跳过」——
/// 后者若写成 `cfg.thinking_intensity = params.thinking_intensity`，会拿
/// 「本次没传的 None」把已有配置清空（改个名字顺手清配置，静默无报错）。
#[sqlx::test]
async fn update_skips_fields_the_capability_does_not_accept(pool: sqlx::SqlitePool) {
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
            access_mode: Some(ModelAccessMode::NonStream),
            supports_vision: Some(true),
            api_flavor: Some(ChatApiFlavor::ChatCompletions),
            thinking_intensity: Some(ThinkingIntensity::new(50)),
            max_context_length: Some(32_000),
            ..Default::default()
        },
    )
    .await
    .expect("Update 不应因不适用的字段报错");

    let cfg = read_config_json(ctx, &created.id).await;
    for key in [
        "access_mode",
        "supports_vision",
        "api_flavor",
        "thinking_intensity",
        "max_context_length",
    ] {
        assert!(
            cfg.get(key).is_none(),
            "Tts 的 Update 不得写入 {key}；实际 config={cfg}"
        );
    }
    assert_eq!(
        cfg.get("voice").and_then(|v| v.as_str()),
        Some("Cherry"),
        "无关字段被跳过时，原有 voice 不能被顺手清掉"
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
