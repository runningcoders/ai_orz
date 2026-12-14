//! Integration tests for authentication & system initialization flow.
//!
//! Covers:
//! - `POST /organization/initialize` creates org + admin + 2 providers
//! - `POST /organization/auth/login` returns a JWT token
//! - Protected routes return 401 without JWT
//! - Protected routes succeed with valid JWT
//!
//! 注意：`test_check_initialized_returns_false_on_fresh_db` 已被刻意省略 ——
//! 所有集成测试共享同一个全局 SQLite 数据库（`storage::init` 用 `OnceLock`，
//! 第二次调用 no-op），并行运行时其他测试可能先 bootstrap 让 initialized=true，
//! 导致该测试 flaky。改用 `test_initialize_system_creates_org_and_providers`
//! 中的正向断言（bootstrap 后 initialized=true）覆盖 check_initialized 路径。

#[path = "../common/mod.rs"]
mod common;

use crate::common::TestApp;
use sqlx::SqlitePool;

/// Initialize the system end-to-end: creates org + admin + chat provider.
/// `embedding_model` is `None`, so no embedding provider is configured.
#[sqlx::test]
async fn test_initialize_system_creates_org_and_providers(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    let bs = crate::common::factories::bootstrap_system(&app).await;

    assert!(!bs.organization_id.is_empty(), "org_id should be non-empty");
    assert!(!bs.user_id.is_empty(), "user_id should be non-empty");
    assert!(
        !bs.chat_provider_id.is_empty(),
        "chat_provider_id should be non-empty"
    );
    assert!(
        bs.embedding_provider_id.is_none(),
        "embedding_provider_id should be None when not configured"
    );

    // After initialization, check_initialized should return true
    // 协议化改造后契约：data 为 CheckInitializedResponse 结构体（而非裸 bool）
    let (status, body) = app.get("/api/v1/organization/initialize/check").await;
    let data = crate::common::assert_api_ok(status, &body);
    let initialized = data
        .get("initialized")
        .and_then(|v| v.as_bool())
        .expect("expected initialized field in CheckInitializedResponse");
    assert!(initialized, "system should be initialized after bootstrap");
}

/// After system initialization, login with the admin credentials should return a JWT.
#[sqlx::test]
async fn test_login_returns_jwt_after_initialization(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    let bs = crate::common::factories::bootstrap_system(&app).await;
    let jwt = crate::common::factories::login_and_get_jwt(
        &app,
        &bs.organization_id,
        &bs.username,
        &bs.password,
    )
    .await;

    assert!(!jwt.is_empty(), "JWT token should be non-empty");
    // JWT format check: header.payload.signature (3 dot-separated base64 segments)
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3, "JWT should have 3 dot-separated parts");
}

/// Accessing a protected route without a JWT should return 401 Unauthorized.
#[sqlx::test]
async fn test_protected_route_returns_401_without_jwt(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    // Hit a known protected route (e.g., list agents) without JWT
    let (status, _body) = app.get("/api/v1/hr/agents").await;
    assert_eq!(
        status,
        axum::http::StatusCode::UNAUTHORIZED,
        "protected route without JWT should return 401"
    );
}

/// 最小初始化：跳过对话模型（`chat_model: None`，embedding 亦不配置），
/// 系统仍应完成初始化，且结果中 `chat_provider_id` / `embedding_provider_id` 均为 null；
/// 最小初始化创建的管理员可正常登录，并可通过 provider 列表接口。
///
/// 注意：无法断言「provider 列表全局为空」—— 所有集成测试共享同一个全局 DB
/// （见文件头注释），其他用例的 `bootstrap_system` 会并发写入 chat provider。
/// 「本次初始化未创建任何 provider」的权威信号是结果中的两个 null 字段。
#[sqlx::test]
async fn test_initialize_system_without_chat_model(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    let (result, username, password) =
        crate::common::factories::bootstrap_system_minimal(&app, None).await;

    // 轮询返回 result 即进度已完成（failed 会在工厂内 panic），此处断言核心字段
    assert!(
        result
            .get("organization_id")
            .and_then(|v| v.as_str())
            .is_some(),
        "organization_id should exist"
    );
    assert!(
        result.get("user_id").and_then(|v| v.as_str()).is_some(),
        "user_id should exist"
    );
    assert!(
        result
            .get("chat_provider_id")
            .map(|v| v.is_null())
            .unwrap_or(false),
        "chat_provider_id should be null when chat model skipped, got: {:?}",
        result.get("chat_provider_id")
    );
    assert!(
        result
            .get("embedding_provider_id")
            .map(|v| v.is_null())
            .unwrap_or(false),
        "embedding_provider_id should be null when embedding skipped, got: {:?}",
        result.get("embedding_provider_id")
    );

    // 初始化完成后系统应处于已初始化状态
    let (status, body) = app.get("/api/v1/organization/initialize/check").await;
    let data = crate::common::assert_api_ok(status, &body);
    let initialized = data
        .get("initialized")
        .and_then(|v| v.as_bool())
        .expect("expected initialized field in CheckInitializedResponse");
    assert!(
        initialized,
        "system should be initialized after minimal bootstrap"
    );

    // 可登录：最小初始化创建的管理员能正常走 JWT 登录链路
    let org_id = result
        .get("organization_id")
        .and_then(|v| v.as_str())
        .expect("organization_id should exist")
        .to_string();
    let jwt =
        crate::common::factories::login_and_get_jwt(&app, &org_id, &username, &password).await;
    assert!(
        !jwt.is_empty(),
        "minimal bootstrap admin should be able to login"
    );

    // provider 列表接口对最小管理员可用（200 + providers 数组契约）；
    // 「未创建 provider」由上方两个 null 字段权威证明（全局列表共享 DB 不可断空）
    let (status, body) = app
        .get_with_jwt("/api/v1/finance/model-providers", &jwt)
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "provider list should be accessible, got body: {}",
        body
    );
    let data = crate::common::assert_api_ok(status, &body);
    assert!(
        data.get("providers").and_then(|v| v.as_array()).is_some(),
        "providers array should exist in list response, got: {}",
        body
    );
}

/// Accessing a protected route with a valid JWT should return 200 OK.
#[sqlx::test]
async fn test_protected_route_returns_200_with_jwt(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    // Auth 链路验证用例保留完整 bootstrap（不删除 embedding provider），
    // 因为这个测试只验证路由 + JWT 注入，不触发实体创建。
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let (status, body) = app.get_with_jwt("/api/v1/hr/agents", &jwt).await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "protected route with valid JWT should return 200, got body: {}",
        body
    );
}

/// 对话模型（非 Embedding）创建时必须提供 `max_context_length`。
///
/// 该字段是上下文压缩触发阈值的基准：缺失会让 `ContextOverflowPolicy` 退化为
/// threshold=0（恒不命中），Agent 永远不会压缩上下文，只能撑到模型硬上限报错。
/// 因此 API 必须 fail-fast，而不是静默落库一个没有阈值配置的 Provider。
#[sqlx::test]
async fn test_create_chat_provider_requires_max_context_length(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    // 缺失 → 400（fail-fast，不允许静默降级）
    let missing = serde_json::json!({
        "name": "No-Ctx-Chat",
        "provider_type": "OpenAI",
        "capability": "Agent",
        "model_name": "gpt-4o-mini",
        "api_key": "test-key",
        "base_url": "https://gateway.example.com/v1",
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &missing, &jwt)
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "chat provider without max_context_length should be rejected, got body: {}",
        body
    );

    // 0 同样视为未设置 → 400
    let zero = serde_json::json!({
        "name": "Zero-Ctx-Chat",
        "provider_type": "OpenAI",
        "capability": "Agent",
        "model_name": "gpt-4o-mini",
        "api_key": "test-key",
        "base_url": "https://gateway.example.com/v1",
        "max_context_length": 0,
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &zero, &jwt)
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "max_context_length=0 should be rejected, got body: {}",
        body
    );

    // 提供合法值 → 成功，且回读字段一致
    let ok = serde_json::json!({
        "name": "With-Ctx-Chat",
        "provider_type": "OpenAI",
        "capability": "Agent",
        "model_name": "gpt-4o-mini",
        "api_key": "test-key",
        "base_url": "https://gateway.example.com/v1",
        "max_context_length": 128000,
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &ok, &jwt)
        .await;
    let data = crate::common::assert_api_ok(status, &body);
    assert_eq!(
        data.get("max_context_length").and_then(|v| v.as_i64()),
        Some(128000),
        "created provider should echo max_context_length, got: {}",
        body
    );
}

/// Base URL 必填：域名随付费渠道/代理网关变化，后端不再内置任何默认域名。
///
/// 免填例外（本地引擎）当前不可达：FastEmbed 尚无已接入实现，矩阵已如实判其无能力，
/// 创建入口先一步拒绝（见 `test_fastembed_is_rejected_until_local_engine_lands`）。
#[sqlx::test]
async fn test_create_provider_requires_base_url(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    // 非本地厂商缺 base_url → 400（不允许落到任何默认域名）
    let missing = serde_json::json!({
        "name": "No-Base-Url-Chat",
        "provider_type": "OpenAI",
        "capability": "Agent",
        "model_name": "gpt-4o-mini",
        "api_key": "test-key",
        "max_context_length": 128000,
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &missing, &jwt)
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "provider without base_url should be rejected, got body: {}",
        body
    );
}

/// FastEmbed（本地向量）在本地引擎接入前不得可配
///
/// 它历史上被当成「唯一的免 base_url 例外」而放行，结果是创建成功、第一次向量化
/// 就 `UnsupportedOperation`，而引导页还把它设成默认向量模型。矩阵改为「可配 =
/// 有实现」后，这道门必须在本层就挡住，并给出可执行的提示。
#[sqlx::test]
async fn test_fastembed_is_rejected_until_local_engine_lands(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let local = serde_json::json!({
        "name": "Local-Embedding",
        "provider_type": "FastEmbed",
        "capability": "Embedding",
        "model_name": "BAAI/bge-small-en-v1.5",
        "api_key": "",
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &local, &jwt)
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "本地引擎未接入的组合必须被拒，got body: {}",
        body
    );
    assert!(
        body.to_string().contains("不支持"),
        "错误必须说明组合不可用（而不是笼统 400），got body: {}",
        body
    );
}

/// 更新不允许清空 base_url（FastEmbed 除外）：后端已无默认域名兜底。
#[sqlx::test]
async fn test_update_provider_rejects_clearing_base_url(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (_bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let create = serde_json::json!({
        "name": "Relay-Chat",
        "provider_type": "OpenAI",
        "capability": "Agent",
        "model_name": "gpt-4o-mini",
        "api_key": "test-key",
        "base_url": "https://gateway.example.com/v1",
        "max_context_length": 128000,
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &create, &jwt)
        .await;
    let created = crate::common::assert_api_ok(status, &body);
    let id = created
        .get("id")
        .and_then(|v| v.as_str())
        .expect("created id");

    // 清空 base_url → 400
    let clear = serde_json::json!({ "base_url": "" });
    let (status, body) = app
        .put_with_jwt(
            &format!("/api/v1/finance/model-providers/{id}"),
            &clear,
            &jwt,
        )
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::BAD_REQUEST,
        "clearing base_url should be rejected, got body: {}",
        body
    );

    // 换成另一个显式域名 → 成功并回读
    let change = serde_json::json!({ "base_url": "https://relay.example.com/v2" });
    let (status, body) = app
        .put_with_jwt(
            &format!("/api/v1/finance/model-providers/{id}"),
            &change,
            &jwt,
        )
        .await;
    let updated = crate::common::assert_api_ok(status, &body);
    assert_eq!(
        updated.get("base_url").and_then(|v| v.as_str()),
        Some("https://relay.example.com/v2"),
        "updated base_url should echo, got: {}",
        body
    );
}
