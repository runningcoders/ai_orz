//! Embedding provider 生命周期集成测试。
//!
//! 策略（创建不阻塞 + 启用时切换）：
//! - 首个 Embedding 创建 → 直接启用（Normal），并注册全量向量重建（后补场景）
//! - 已有启用的 Embedding 时再创建 → 成功但落库为未启用（Disabled=2），不注册重建
//! - 启用 Disabled 的 Embedding → 409 switch_required → 走 switch 完成切换确认
//! - switch 仅「禁用旧 + 启用新」，不自动重建；旧 provider 落 Disabled(2) 而非软删
//! - 编辑任何字段 → 不注册重建；是否重建由用户切换后二次确认显式触发

#[path = "../common/mod.rs"]
mod common;

use crate::common::TestApp;
use ::common::api::{CreateModelProviderRequest, SwitchEmbeddingProviderRequest};
use ::common::enums::{ModelCapability, ProviderType};
use sqlx::SqlitePool;

/// Embedding 状态敏感用例互斥锁：所有集成测试共享同一个全局 DB 的
/// 「已启用 Embedding Provider」状态，本文件用例必须串行执行 + 用例开始前
/// 清理启用态，才能拿到确定性的「首个/第二个」创建场景。
static EMBEDDING_STATE_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 生命周期用例的夹具用了带 base_url 的远程厂商
///
/// 为什么不用 FastEmbed：它是本地引擎，**当前没有任何已接入实现**，矩阵已如实判其
/// 无能力（`pkg::provider::supports_capability`），创建会被 400 拒掉。本套件测的是
/// 「创建不阻塞 / 切换语义」这一组业务规则，与厂商无关，故改用有实现的厂商 +
/// 一个必然连不上的根地址（这些用例不触发真实网络往返）。
fn embedding_req(name: &str) -> CreateModelProviderRequest {
    CreateModelProviderRequest {
        name: name.to_string(),
        provider_type: ProviderType::Custom,
        capability: ModelCapability::Embedding,
        model_name: "text-embedding-3-small".to_string(),
        api_key: "test-key".to_string(),
        base_url: Some("http://127.0.0.1:9/v1".to_string()),
        description: None,
        max_context_length: None,
        recommended_context_length: None,
        access_mode: None,
        // Embedding 端点无对话上下文的概念，vision 能力位对其无意义：走缺省
        supports_vision: None,
        // Embedding 走 embed 端点，不经过 chat 协议：走缺省
        api_flavor: None,
        // Embedding 无推理强度概念：走缺省（= 能力开关关闭）
        thinking_intensity: None,
        // Embedding 无音色概念：走缺省
        voice: None,
    }
}

const PROVIDERS_PATH: &str = "/api/v1/finance/model-providers";

/// 清理全局启用态：软删所有已启用的 Embedding provider，使后续断言拿到
/// 「无任何启用者」的初始态（其他测试文件不创建 embedding provider）。
async fn ensure_no_enabled_embedding(app: &TestApp, jwt: &str) {
    let (status, body) = app.get_with_jwt(PROVIDERS_PATH, jwt).await;
    let data = crate::common::assert_api_ok(status, &body);
    for p in data["providers"].as_array().expect("providers array") {
        if p["capability"].as_str() == Some("Embedding") && p["status"].as_i64() == Some(1) {
            let id = p["id"].as_str().expect("provider id").to_string();
            let _ = app
                .delete_with_jwt(&format!("{}/{}", PROVIDERS_PATH, id), jwt)
                .await;
        }
    }
}

/// 已有启用的 Embedding 时，创建第二个成功但为未启用状态（Disabled=2）
#[sqlx::test]
async fn test_create_second_embedding_lands_disabled(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    // 首个 → 启用
    let (status, _) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-A"), &jwt)
        .await;
    assert_eq!(
        status, 200,
        "first embedding provider should be created enabled"
    );

    // 第二个 → 成功但 Disabled
    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-B"), &jwt)
        .await;
    assert_eq!(
        status, 200,
        "second embedding provider should be created (not rejected)"
    );
    let data = crate::common::assert_api_ok(status, &body);
    assert_eq!(
        data.get("status").and_then(|v| v.as_i64()),
        Some(2),
        "second embedding provider should land as Disabled(2), got: {:?}",
        data.get("status")
    );

    // 列表中 A 仍唯一启用（capability 序列化为字符串 "Embedding"）
    let (status, body) = app.get_with_jwt(PROVIDERS_PATH, &jwt).await;
    let data = crate::common::assert_api_ok(status, &body);
    let enabled_count = data["providers"]
        .as_array()
        .expect("providers array")
        .iter()
        .filter(|p| {
            p["capability"].as_str() == Some("Embedding") && p["status"].as_i64() == Some(1)
        })
        .count();
    assert_eq!(enabled_count, 1, "exactly one enabled embedding provider");
}

/// 启用 Disabled 的 Embedding → 409 switch_required（切换确认由既有 switch 链路完成）
#[sqlx::test]
async fn test_enable_disabled_embedding_requires_switch_confirm(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let _ = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-A"), &jwt)
        .await;
    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-B"), &jwt)
        .await;
    let b_id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("created id")
        .to_string();

    // 直接启用 B → 409 + switch_required（前端据此弹确认 modal）
    let update = serde_json::json!({ "id": b_id, "status": 1 });
    let (status, body) = app
        .put_with_jwt(&format!("{}/{}", PROVIDERS_PATH, b_id), &update, &jwt)
        .await;
    assert_eq!(status, 409);
    assert!(
        body.to_string()
            .contains("embedding_provider_switch_required"),
        "expected switch_required error, got: {}",
        body
    );
}

/// 切换 Embedding Provider：旧 provider 落为 Disabled(2)（保留可见），不是软删 Deleted(0)
#[sqlx::test]
async fn test_switch_embedding_disables_previous_provider(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-Old"), &jwt)
        .await;
    let old_id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("old provider id")
        .to_string();

    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-New"), &jwt)
        .await;
    let new_id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("new provider id")
        .to_string();

    let req = SwitchEmbeddingProviderRequest {
        id: new_id.clone(),
        confirm: true,
    };
    let (status, body) = app
        .post_with_jwt(&format!("{}/{}/switch", PROVIDERS_PATH, new_id), &req, &jwt)
        .await;
    assert_eq!(status, 200, "switch failed: {}", body);

    // 旧 provider 应为 Disabled(2) 且仍在列表中（不是 Deleted(0) 软删）
    let (status, body) = app.get_with_jwt(PROVIDERS_PATH, &jwt).await;
    let data = crate::common::assert_api_ok(status, &body);
    let providers = data["providers"].as_array().expect("providers array");
    let old = providers
        .iter()
        .find(|p| p["id"].as_str() == Some(old_id.as_str()))
        .expect("old provider should stay visible in list");
    assert_eq!(
        old["status"].as_i64(),
        Some(2),
        "old embedding provider should be Disabled(2), got {:?}",
        old["status"]
    );
    let new = providers
        .iter()
        .find(|p| p["id"].as_str() == Some(new_id.as_str()))
        .expect("new provider in list");
    assert_eq!(
        new["status"].as_i64(),
        Some(1),
        "new provider should be Normal"
    );
}

/// 后补场景：初始化未配向量模型，事后创建首个 Embedding（落库 Normal）→ 携带 rebuild_task_id
#[sqlx::test]
async fn test_create_first_embedding_provider_triggers_rebuild(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-Late"), &jwt)
        .await;
    assert_eq!(status, 200);
    let data = crate::common::assert_api_ok(status, &body);
    assert_eq!(
        data.get("status").and_then(|v| v.as_i64()),
        Some(1),
        "first embedding lands Normal"
    );
    assert!(
        data.get("rebuild_task_id")
            .and_then(|v| v.as_str())
            .is_some(),
        "first embedding creation should register rebuild task"
    );
}

/// 已有启用者时创建第二个（Disabled）→ 不携带 rebuild_task_id（重建由用户后续显式确认）
#[sqlx::test]
async fn test_create_disabled_embedding_no_rebuild(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let _ = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-A"), &jwt)
        .await;
    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-B"), &jwt)
        .await;
    let data = crate::common::assert_api_ok(status, &body);
    assert_eq!(
        data.get("status").and_then(|v| v.as_i64()),
        Some(2),
        "second embedding lands Disabled"
    );
    assert!(
        data.get("rebuild_task_id").is_none(),
        "disabled embedding creation must NOT register rebuild (user decides later)"
    );
}

/// 编辑使用中（Normal）embedding 的 model_name → **不触发**重建
///
/// 重建只由显式切换（switch_embedding_provider）负责；编辑 model_name 可能只是
/// 同一个模型的别名/版本写法，不应按字段变化全量重建。
#[sqlx::test]
async fn test_update_enabled_embedding_model_no_rebuild(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-Edit"), &jwt)
        .await;
    let id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("id")
        .to_string();

    let update = serde_json::json!({ "id": id, "model_name": "BAAI/bge-m3" });
    let (status, body) = app
        .put_with_jwt(&format!("{}/{}", PROVIDERS_PATH, id), &update, &jwt)
        .await;
    assert_eq!(status, 200);
    assert!(
        crate::common::assert_api_ok(status, &body)
            .get("rebuild_task_id")
            .is_none(),
        "editing model_name on an enabled embedding must NOT trigger rebuild"
    );
}

/// 编辑使用中（Normal）embedding 的接入参数（api_key/base_url）→ 不触发重建：
/// 向量空间由模型 id 决定，换凭证 / 换代理不改变向量维度与语义。
#[sqlx::test]
async fn test_update_enabled_embedding_credentials_no_rebuild(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-Cred"), &jwt)
        .await;
    let id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("id")
        .to_string();

    let update = serde_json::json!({
        "id": id,
        "api_key": "rotated-key",
        "base_url": "https://example.com/v1",
    });
    let (status, body) = app
        .put_with_jwt(&format!("{}/{}", PROVIDERS_PATH, id), &update, &jwt)
        .await;
    assert_eq!(status, 200);
    assert!(
        crate::common::assert_api_ok(status, &body)
            .get("rebuild_task_id")
            .is_none(),
        "credential/endpoint edits on enabled embedding must NOT trigger rebuild"
    );
}

/// 编辑未启用（Disabled）embedding 的 model_name → 不触发重建
#[sqlx::test]
async fn test_update_disabled_embedding_no_rebuild(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;
    let _guard = EMBEDDING_STATE_MUTEX.lock().await;
    ensure_no_enabled_embedding(&app, &jwt).await;

    let _ = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-A"), &jwt)
        .await;
    let (status, body) = app
        .post_with_jwt(PROVIDERS_PATH, &embedding_req("Embedding-B"), &jwt)
        .await;
    let b_id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("id")
        .to_string();

    let update = serde_json::json!({ "id": b_id, "model_name": "BAAI/bge-m3" });
    let (status, body) = app
        .put_with_jwt(&format!("{}/{}", PROVIDERS_PATH, b_id), &update, &jwt)
        .await;
    assert_eq!(status, 200);
    assert!(
        crate::common::assert_api_ok(status, &body)
            .get("rebuild_task_id")
            .is_none(),
        "editing disabled embedding must NOT trigger rebuild"
    );
}
