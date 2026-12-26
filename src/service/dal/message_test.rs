//! Message DAL 单元测试

use crate::models::cortex_types::{ThinkResult, ToolDescriptor};
use crate::models::file::FileMeta;
use crate::models::message::Message;
use crate::models::model_provider::ModelProviderPo;
use crate::models::vector::{MatchType, VectorIndexParams, VectorPayload};
use crate::pkg::RequestContext;
use crate::pkg::aop::{DEFAULT_MAX_ATTEMPTS, Producer, RetryDecision};
use crate::service::dal::message::MessageDal;
use crate::service::dao::cortex::CortexDao;
use crate::service::dao::message;
use crate::service::dao::message::{MessageQuery, MessageSearch};
use crate::service::dao::model_provider::{ModelProviderDao, ModelProviderQuery};
use common::enums::{EventTopic, MessageRole, MessageStatus, MessageType};
use common::error::Result;
use sqlx::SqlitePool;
use std::sync::Arc;
use uuid::Uuid;

// ========== Mock 实现（跳过向量依赖）==========

/// Mock ModelProviderDao（返回 None，跳过向量搜索）
struct MockModelProviderDao;

#[async_trait::async_trait]
impl ModelProviderDao for MockModelProviderDao {
    async fn insert(&self, _ctx: RequestContext, _provider: &ModelProviderPo) -> Result<()> {
        Ok(())
    }
    async fn find_by_id(&self, _ctx: RequestContext, _id: &str) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }
    async fn query(
        &self,
        _ctx: RequestContext,
        _query: ModelProviderQuery,
    ) -> Result<common::api::PagedResult<ModelProviderPo>> {
        Ok(common::api::PagedResult {
            items: Vec::new(),
            total: 0,
        })
    }
    async fn find_all(&self, _ctx: RequestContext) -> Result<Vec<ModelProviderPo>> {
        Ok(Vec::new())
    }
    async fn update(&self, _ctx: RequestContext, _provider: &ModelProviderPo) -> Result<()> {
        Ok(())
    }
    async fn delete(&self, _ctx: RequestContext, _provider: &ModelProviderPo) -> Result<()> {
        Ok(())
    }

    async fn get_default_embedding_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }

    async fn find_enabled_embedding_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }

    async fn get_default_cerebellum_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }

    async fn find_enabled_decision_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }
}

/// Mock CortexDao（跳过向量搜索）
struct MockCortexDao;

#[async_trait::async_trait]
impl CortexDao for MockCortexDao {
    async fn think(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProviderPo,
        _messages: &[crate::models::cortex_types::ChatMessage],
        _tools: &[ToolDescriptor],
        _options: &crate::models::cortex_types::ModelCallOptions,
    ) -> Result<ThinkResult> {
        Ok(ThinkResult::Final {
            content: "".to_string(),
            usage: crate::models::cortex_types::TokenUsage::default(),
            reasoning_items: Vec::new(),
        })
    }

    async fn embed(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProviderPo,
        _texts: &[String],
    ) -> Result<Vec<Vec<f32>>> {
        Ok(Vec::new())
    }
}

// ========== 测试辅助函数 ==========

/// 初始化测试环境（使用 Mock Cortex/ModelProvider，跳过向量索引自动维护）
async fn init_test_env(pool: SqlitePool) -> (Arc<dyn MessageDal + Send + Sync>, RequestContext) {
    // `Arc<MessageDalImpl>` → `Arc<dyn MessageDal>`：同一份分配，coerce 而已
    let (concrete, ctx) = init_test_env_impl(pool).await;
    (concrete, ctx)
}

/// 具体类型版本：验证 `Producer` 回调（`on_consumed` / `on_failed`）时必须用具体类型
async fn init_test_env_impl(
    pool: SqlitePool,
) -> (
    Arc<crate::service::dal::message::MessageDalImpl>,
    RequestContext,
) {
    let message_dao = message::sqlite::new();
    let message_vector_dao = message::vector::new();
    let cortex_dao: Arc<dyn CortexDao> = Arc::new(MockCortexDao);
    let model_provider_dao: Arc<dyn ModelProviderDao> = Arc::new(MockModelProviderDao);
    crate::service::dao::organization::init();
    let dal = crate::service::dal::message::new_impl(
        message_dao,
        message_vector_dao,
        cortex_dao,
        model_provider_dao,
        crate::service::dao::organization::dao(),
    );
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    (dal, ctx)
}

/// 创建测试消息
fn create_test_message(
    task_id: &str,
    from_id: &str,
    to_id: &str,
    from_role: MessageRole,
    to_role: MessageRole,
    content: String,
) -> Message {
    let id = Uuid::now_v7().to_string();
    let file_meta = FileMeta::default();
    Message::new_with_context(
        id,
        None,
        Some(task_id.to_string()),
        from_id.to_string(),
        to_id.to_string(),
        from_role,
        to_role,
        MessageType::Text,
        content,
        None,
        file_meta,
        None,
        None, // root_id
        None, // organization_id
        from_id.to_string(),
    )
}

/// 创建测试向量参数
fn create_test_vector_params(message_id: &str, dimension: usize) -> VectorIndexParams {
    VectorIndexParams {
        vector: (0..dimension)
            .map(|i| i as f32 / dimension as f32)
            .collect(),
        content_hash: format!("hash_{}", message_id),
        payload: VectorPayload::default(),
        payload_hash: VectorPayload::default().hash(),
        model_provider_id: "test_provider".to_string(),
        embedding_model: "test-embedding-v1".to_string(),
        expire_at: None,
    }
}

#[sqlx::test]
async fn test_save_and_find_by_id(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let msg = create_test_message(
        "task-1",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Hello world".to_string(),
    );

    dal.save_message(ctx.clone(), &msg).await.unwrap();
    let found = dal.find_by_id(ctx, msg.id()).await.unwrap();

    assert!(found.is_some());
    let found = found.unwrap();
    assert_eq!(found.po.content, "Hello world");
    assert_eq!(found.task_id(), Some("task-1"));
    assert_eq!(found.po.from_role, MessageRole::User);
    assert_eq!(found.po.to_role, MessageRole::Agent);
    assert_eq!(found.po.status, MessageStatus::Pending);
}

#[sqlx::test]
async fn test_list_by_task_id(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    // Add messages to two different tasks
    for i in 0..5 {
        let msg = create_test_message(
            "task-1",
            "user-1",
            "agent-1",
            MessageRole::User,
            MessageRole::Agent,
            format!("Message {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    for i in 0..3 {
        let msg = create_test_message(
            "task-2",
            "user-1",
            "agent-2",
            MessageRole::User,
            MessageRole::Agent,
            format!("Other {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    let list = dal
        .list_by_task_id(ctx.clone(), "task-1", None)
        .await
        .unwrap();
    assert_eq!(list.len(), 5);
    // Check order: created_at ASC
    for (i, msg) in list.iter().enumerate() {
        assert_eq!(msg.po.content, format!("Message {}", i));
    }

    let list2 = dal.list_by_task_id(ctx, "task-2", None).await.unwrap();
    assert_eq!(list2.len(), 3);
}

#[sqlx::test]
async fn test_list_by_task_id_with_limit(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    for i in 0..10 {
        let msg = create_test_message(
            "task-1",
            "user-1",
            "agent-1",
            MessageRole::User,
            MessageRole::Agent,
            format!("Message {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    let list = dal.list_by_task_id(ctx, "task-1", Some(5)).await.unwrap();
    assert_eq!(list.len(), 5);
    // First 5 messages in order
    for (i, msg) in list.iter().enumerate() {
        assert_eq!(msg.po.content, format!("Message {}", i));
    }
}

#[sqlx::test]
async fn test_list_by_from_id(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    for i in 0..3 {
        let msg = create_test_message(
            "task-1",
            "user-alice",
            "agent-1",
            MessageRole::User,
            MessageRole::Agent,
            format!("From Alice {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    let msg2 = create_test_message(
        "task-1",
        "user-bob",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "From Bob".to_string(),
    );
    dal.save_message(ctx.clone(), &msg2).await.unwrap();

    let list = dal.list_by_from_id(ctx, "user-alice", None).await.unwrap();
    assert_eq!(list.len(), 3);
}

#[sqlx::test]
async fn test_list_by_to_id(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    for i in 0..4 {
        let msg = create_test_message(
            "task-1",
            "user-1",
            "agent-alice",
            MessageRole::User,
            MessageRole::Agent,
            format!("To Alice {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    let list = dal.list_by_to_id(ctx, "agent-alice", None).await.unwrap();
    assert_eq!(list.len(), 4);
}

#[sqlx::test]
async fn test_list_by_status(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let mut msg1 = create_test_message(
        "task-1",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Pending".to_string(),
    );
    let mut msg2 = create_test_message(
        "task-1",
        "agent-1",
        "user-1",
        MessageRole::Agent,
        MessageRole::User,
        "Processed".to_string(),
    );
    msg1.po.status = MessageStatus::Pending;
    msg2.po.status = MessageStatus::Processed;

    dal.save_message(ctx.clone(), &msg1).await.unwrap();
    dal.save_message(ctx.clone(), &msg2).await.unwrap();

    let pending = dal
        .list_by_status(ctx.clone(), vec![MessageStatus::Pending], None)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);

    let processed = dal
        .list_by_status(ctx.clone(), vec![MessageStatus::Processed], None)
        .await
        .unwrap();
    assert_eq!(processed.len(), 1);

    let both = dal
        .list_by_status(
            ctx,
            vec![MessageStatus::Pending, MessageStatus::Processed],
            None,
        )
        .await
        .unwrap();
    assert_eq!(both.len(), 2);
}

#[sqlx::test]
async fn test_update_status(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let mut msg = create_test_message(
        "task-1",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Hello".to_string(),
    );
    msg.po.status = MessageStatus::Pending;
    dal.save_message(ctx.clone(), &msg).await.unwrap();

    let found = dal
        .find_by_id(ctx.clone(), msg.id())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.po.status, MessageStatus::Pending);

    dal.update_status(ctx.clone(), msg.id(), MessageStatus::Processed)
        .await
        .unwrap();

    let found = dal.find_by_id(ctx, msg.id()).await.unwrap().unwrap();
    assert_eq!(found.po.status, MessageStatus::Processed);
}

#[sqlx::test]
async fn test_count_by_task_id(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    for i in 0..7 {
        let msg = create_test_message(
            "task-counter",
            "user-1",
            "agent-1",
            MessageRole::User,
            MessageRole::Agent,
            format!("Msg {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    let count = dal
        .count_by_task_id(ctx.clone(), "task-counter")
        .await
        .unwrap();
    assert_eq!(count, 7);

    let count2 = dal.count_by_task_id(ctx, "empty-task").await.unwrap();
    assert_eq!(count2, 0);
}

#[sqlx::test]
async fn test_delete_message(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let msg = create_test_message(
        "task-1",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "To be deleted".to_string(),
    );
    dal.save_message(ctx.clone(), &msg).await.unwrap();

    let found = dal.find_by_id(ctx.clone(), msg.id()).await.unwrap();
    assert!(found.is_some());

    dal.delete_message(ctx.clone(), msg.id()).await.unwrap();

    let found = dal.find_by_id(ctx, msg.id()).await.unwrap();
    assert!(found.is_none());
}

#[sqlx::test]
async fn test_delete_by_task_id(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    for i in 0..5 {
        let msg = create_test_message(
            "task-to-delete",
            "user-1",
            "agent-1",
            MessageRole::User,
            MessageRole::Agent,
            format!("Msg {}", i),
        );
        dal.save_message(ctx.clone(), &msg).await.unwrap();
    }

    let count = dal
        .count_by_task_id(ctx.clone(), "task-to-delete")
        .await
        .unwrap();
    assert_eq!(count, 5);

    dal.delete_by_task_id(ctx.clone(), "task-to-delete")
        .await
        .unwrap();

    let count = dal.count_by_task_id(ctx, "task-to-delete").await.unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn test_find_not_exists(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let found = dal.find_by_id(ctx, "not-existent-id").await.unwrap();
    assert!(found.is_none());
}

// ========== 搜索测试 ==========

#[sqlx::test]
async fn test_search_fts5_keyword(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    // 创建几条消息
    let msg1 = create_test_message(
        "task-search",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Hello world from Rust".to_string(),
    );
    let msg2 = create_test_message(
        "task-search",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Rust programming language".to_string(),
    );
    let msg3 = create_test_message(
        "task-search",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Python is also great".to_string(),
    );
    dal.save_message(ctx.clone(), &msg1).await.unwrap();
    dal.save_message(ctx.clone(), &msg2).await.unwrap();
    dal.save_message(ctx.clone(), &msg3).await.unwrap();

    // 搜索关键词 "Rust"
    let results = dal
        .search(
            ctx.clone(),
            MessageSearch {
                keyword: Some("Rust".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 应该匹配到 msg1 和 msg2
    assert_eq!(results.len(), 2);
    for msg in &results {
        assert!(msg.po.content.contains("Rust"));
        // 关键词命中，match_type 应为 Keyword
        assert_eq!(
            msg.search_match.as_ref().unwrap().match_type,
            MatchType::Keyword
        );
    }
}

#[sqlx::test]
async fn test_search_fts5_chinese(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    // 创建包含中文的消息
    let msg1 = create_test_message(
        "task-cn",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "你好世界，这是一个测试消息".to_string(),
    );
    let msg2 = create_test_message(
        "task-cn",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Rust 是一门系统级编程语言".to_string(),
    );
    let msg3 = create_test_message(
        "task-cn",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "今天天气不错".to_string(),
    );
    dal.save_message(ctx.clone(), &msg1).await.unwrap();
    dal.save_message(ctx.clone(), &msg2).await.unwrap();
    dal.save_message(ctx.clone(), &msg3).await.unwrap();

    // 搜索中文关键词 "测试消息"（trigram 分词器需要 ≥3 字符才能形成 trigram）
    let results = dal
        .search(
            ctx.clone(),
            MessageSearch {
                keyword: Some("测试消息".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // trigram 分词器应该能匹配到包含 "测试消息" 的消息
    assert!(!results.is_empty());
    for msg in &results {
        assert!(msg.po.content.contains("测试"));
    }

    // 搜索 "编程语言"
    let results2 = dal
        .search(
            ctx,
            MessageSearch {
                keyword: Some("编程语言".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(!results2.is_empty());
    for msg in &results2 {
        assert!(msg.po.content.contains("编程语言"));
    }
}

#[sqlx::test]
async fn test_search_vector_with_explicit_query(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    // 直接用 MessageVectorDao 插入向量索引（绕过 save_message 的向量自动维护）
    let vector_dao = message::vector::new();

    // 创建 3 条消息并保存
    let msg1 = create_test_message(
        "task-vec",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Vector search test 1".to_string(),
    );
    let msg2 = create_test_message(
        "task-vec",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Vector search test 2".to_string(),
    );
    let msg3 = create_test_message(
        "task-vec",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Vector search test 3".to_string(),
    );
    dal.save_message(ctx.clone(), &msg1).await.unwrap();
    dal.save_message(ctx.clone(), &msg2).await.unwrap();
    dal.save_message(ctx.clone(), &msg3).await.unwrap();

    // 手动插入向量索引
    let params1 = create_test_vector_params(msg1.id(), 3);
    let mut params2 = create_test_vector_params(msg2.id(), 3);
    params2.vector = vec![0.9, 0.1, 0.0];
    let mut params3 = create_test_vector_params(msg3.id(), 3);
    params3.vector = vec![0.0, 0.9, 0.1];

    vector_dao
        .upsert_vector(ctx.clone(), msg1.id(), &params1)
        .await
        .unwrap();
    vector_dao
        .upsert_vector(ctx.clone(), msg2.id(), &params2)
        .await
        .unwrap();
    vector_dao
        .upsert_vector(ctx.clone(), msg3.id(), &params3)
        .await
        .unwrap();

    // 用接近 msg1 的 query_vector 搜索（无关键词，纯向量搜索）
    // params1 = [0.0, 1/3, 2/3]，query 用 [0.0, 0.3, 0.6]（同方向，cosine 距离=0）
    let results = dal
        .search(
            ctx,
            MessageSearch {
                query_vector: Some(vec![0.0, 0.3, 0.6]),
                top_k: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 应该返回结果，且 match_type 为 Vector
    assert!(!results.is_empty());
    for msg in &results {
        assert_eq!(
            msg.search_match.as_ref().unwrap().match_type,
            MatchType::Vector
        );
        assert!(msg.search_match.as_ref().unwrap().vector_distance.is_some());
    }
}

#[sqlx::test]
async fn test_search_hybrid_matching(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let vector_dao = message::vector::new();

    // 创建消息
    let msg1 = create_test_message(
        "task-hybrid",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Hybrid search Rust test".to_string(),
    );
    let msg2 = create_test_message(
        "task-hybrid",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Another Rust message".to_string(),
    );
    let msg3 = create_test_message(
        "task-hybrid",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Python is different".to_string(),
    );
    dal.save_message(ctx.clone(), &msg1).await.unwrap();
    dal.save_message(ctx.clone(), &msg2).await.unwrap();
    dal.save_message(ctx.clone(), &msg3).await.unwrap();

    // 为 msg1 和 msg2 插入向量索引
    let params1 = create_test_vector_params(msg1.id(), 3);
    let mut params2 = create_test_vector_params(msg2.id(), 3);
    params2.vector = vec![0.9, 0.1, 0.0];

    vector_dao
        .upsert_vector(ctx.clone(), msg1.id(), &params1)
        .await
        .unwrap();
    vector_dao
        .upsert_vector(ctx.clone(), msg2.id(), &params2)
        .await
        .unwrap();

    // 搜索 "Rust" 关键词 + query_vector（接近 msg1，cosine 距离=0）
    // msg1 应该同时命中关键词和向量 → Hybrid
    // msg2 应该命中关键词但向量距离过大 → Keyword
    let results = dal
        .search(
            ctx,
            MessageSearch {
                keyword: Some("Rust".to_string()),
                query_vector: Some(vec![0.0, 0.3, 0.6]),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 应该有结果
    assert!(!results.is_empty());

    // 检查是否有 Hybrid 匹配
    let has_hybrid = results.iter().any(|m| {
        m.search_match
            .as_ref()
            .map(|sm| sm.match_type == MatchType::Hybrid)
            .unwrap_or(false)
    });
    assert!(has_hybrid, "应该有 Hybrid 匹配的结果");
}

#[sqlx::test]
async fn test_vector_index_lifecycle(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let vector_dao = message::vector::new();

    // 创建消息并保存
    let msg = create_test_message(
        "task-lifecycle",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Vector lifecycle test".to_string(),
    );
    dal.save_message(ctx.clone(), &msg).await.unwrap();

    // 手动插入向量索引
    let params = create_test_vector_params(msg.id(), 3);
    vector_dao
        .upsert_vector(ctx.clone(), msg.id(), &params)
        .await
        .unwrap();

    // 验证向量索引已创建 → 可以搜索到
    // params = [0.0, 1/3, 2/3]，query 用 [0.0, 0.3, 0.6]（同方向，cosine 距离=0）
    let results = dal
        .search(
            ctx.clone(),
            MessageSearch {
                query_vector: Some(vec![0.0, 0.3, 0.6]),
                top_k: Some(10),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let found = results.iter().find(|m| m.id() == msg.id());
    assert!(found.is_some(), "向量索引创建后应该能搜索到消息");

    // 删除消息 → DAL 应自动删除向量索引
    dal.delete_message(ctx.clone(), msg.id()).await.unwrap();

    // 验证向量索引已被删除 → 搜索不到
    let results_after_delete = dal
        .search(
            ctx,
            MessageSearch {
                query_vector: Some(vec![0.0, 0.3, 0.6]),
                top_k: Some(10),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let found_after = results_after_delete.iter().find(|m| m.id() == msg.id());
    assert!(
        found_after.is_none(),
        "消息删除后向量索引也应被删除，搜索不到"
    );
}

#[sqlx::test]
async fn test_search_empty_keyword(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    let msg = create_test_message(
        "task-empty",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Some content".to_string(),
    );
    dal.save_message(ctx.clone(), &msg).await.unwrap();

    // 空关键词搜索应返回空结果
    let results = dal
        .search(
            ctx,
            MessageSearch {
                keyword: Some("".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(results.is_empty());
}

#[sqlx::test]
async fn test_search_with_filters(pool: SqlitePool) {
    let (dal, ctx) = init_test_env(pool).await;

    // 创建不同 task 的消息
    let msg1 = create_test_message(
        "task-A",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Search filter test Rust".to_string(),
    );
    let msg2 = create_test_message(
        "task-B",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Search filter test Rust".to_string(),
    );
    dal.save_message(ctx.clone(), &msg1).await.unwrap();
    dal.save_message(ctx.clone(), &msg2).await.unwrap();

    // 搜索 "Rust" 并过滤 task_id
    let results = dal
        .search(
            ctx,
            MessageSearch {
                keyword: Some("Rust".to_string()),
                filters: MessageQuery {
                    task_id: Some("task-A".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].task_id(), Some("task-A"));
}

// ========== Producer：`message.created` 的业务收尾 ==========
//
// 这一组测试守住的是「搬迁没搬丢」：原先 `consumer/message.rs::ack` / `nack` 对
// `messages.status` 的写入，现在必须由 `impl Producer for MessageDalImpl` 完成。
// 两者之间没有任何编译期联系（消费者删了方法照样编译通过）→ 只能靠测试钉住。

/// 造一封「已落库」的消息，返回 (dal, ctx, message_id)
async fn seed_message(
    pool: SqlitePool,
    status: MessageStatus,
) -> (
    Arc<crate::service::dal::message::MessageDalImpl>,
    RequestContext,
    String,
) {
    let (dal, ctx) = init_test_env_impl(pool).await;

    let mut msg = create_test_message(
        "task-1",
        "user-1",
        "agent-1",
        MessageRole::User,
        MessageRole::Agent,
        "Hello".to_string(),
    );
    msg.po.status = status;
    dal.save_message(ctx.clone(), &msg).await.unwrap();

    let message_id = msg.id().to_string();
    (dal, ctx, message_id)
}

/// 事件封套（publish 会用 `Event::id()` 注入 `event_id`，对 message.created 就是 message_id）
fn envelope(message_id: &str) -> serde_json::Value {
    serde_json::json!({
        "event_id": message_id,
        "kind": EventTopic::MessageCreated.as_str(),
    })
}

/// 归属声明：`name()` / `topic()` 与 `message.created` 一一对应
#[sqlx::test]
async fn test_producer_owns_message_created_topic(pool: SqlitePool) {
    let (dal, _ctx, _id) = seed_message(pool, MessageStatus::Pending).await;

    assert_eq!(dal.name(), "message_dal");
    assert_eq!(dal.topic(), EventTopic::MessageCreated);
}

/// `on_consumed` **不再写消息状态**：终态由真正处理它的业务路径负责
#[sqlx::test]
async fn test_producer_on_consumed_does_not_touch_status(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Processing).await;

    dal.on_consumed(&ctx, &envelope(&message_id)).await.unwrap();

    let found = dal.find_by_id(ctx, &message_id).await.unwrap().unwrap();
    assert_eq!(
        found.po.status,
        MessageStatus::Processing,
        "ack 不得代替业务翻终态"
    );
}

/// 反射快通道只送达未消费：业务把状态回退 `Pending` 后，ack 不得误标终态
#[sqlx::test]
async fn test_producer_on_consumed_skips_unconsumed_pending(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Pending).await;

    dal.on_consumed(&ctx, &envelope(&message_id)).await.unwrap();

    let found = dal.find_by_id(ctx, &message_id).await.unwrap().unwrap();
    assert_eq!(found.po.status, MessageStatus::Pending);
}

/// `on_failed(Retry)` → 消息置回 `Pending`（等价于改造前 `Consumer::nack`）
///
/// 置回 `Pending` **不可省**：它是启动恢复的依据（`message_dal` 按
/// `status = Pending` 扫出未处理消息重投）。
#[sqlx::test]
async fn test_producer_on_failed_marks_pending_when_retried(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Processed).await;

    dal.on_failed(
        &ctx,
        &envelope(&message_id),
        "db timeout",
        RetryDecision::Retry,
        1,
    )
    .await
    .unwrap();

    let found = dal.find_by_id(ctx, &message_id).await.unwrap().unwrap();
    assert_eq!(found.po.status, MessageStatus::Pending);
}

/// `on_failed(Discard)` → **不**置回 `Pending`
///
/// 否则启动恢复会把这条已被放弃的消息再扫出来重投，等于把「放弃」变回「无限重试」。
#[sqlx::test]
async fn test_producer_on_failed_keeps_status_when_discarded(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Processed).await;

    dal.on_failed(
        &ctx,
        &envelope(&message_id),
        "[invalid_request] 报文非法",
        RetryDecision::Discard,
        DEFAULT_MAX_ATTEMPTS,
    )
    .await
    .unwrap();

    let found = dal.find_by_id(ctx, &message_id).await.unwrap().unwrap();
    assert_eq!(
        found.po.status,
        MessageStatus::Processed,
        "放弃时不得回退状态"
    );
}

/// **撤回终态**：`on_consumed` 不得把已 `Recalled` 的消息抹成 `Processed`
///
/// 撤回之后事件仍会走完队列（Phase 1 不动物理队列）：出队 → 消费者守卫跳过 → ack →
/// 框架回调 `on_consumed`。若这里覆盖，撤回痕迹消失（前端徽章退回「已处理」）。
#[sqlx::test]
async fn test_producer_on_consumed_keeps_recalled(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Recalled).await;

    dal.on_consumed(&ctx, &envelope(&message_id)).await.unwrap();

    let found = dal
        .find_by_id_with_recalled(ctx, &message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        found.po.status,
        MessageStatus::Recalled,
        "收尾写入不得覆盖撤回终态"
    );
}

/// **撤回终态**：`on_failed(Retry)` 不得把已 `Recalled` 的消息写回 `Pending`
///
/// 否则重投 / 启动恢复会把它复活 —— 撤回被静默撤销。
#[sqlx::test]
async fn test_producer_on_failed_keeps_recalled_when_retried(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Recalled).await;

    dal.on_failed(
        &ctx,
        &envelope(&message_id),
        "db timeout",
        RetryDecision::Retry,
        1,
    )
    .await
    .unwrap();

    let found = dal
        .find_by_id_with_recalled(ctx, &message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        found.po.status,
        MessageStatus::Recalled,
        "重投收尾不得撤销撤回"
    );
}

/// 读路径分离：`find_by_id` 过滤撤回态（默认软删除语义），
/// `find_by_id_with_recalled` 必须能读到它
///
/// 两条依赖它的链路：撤回幂等校验（重复撤回要回 `already_recalled` 而非 404）、
/// 消费入口守卫（撤回消息出队时必须识别为「已撤回」并 ack 跳过，而不是当作
/// 「消息不存在」上抛触发 8 次重投）。
#[sqlx::test]
async fn test_find_by_id_with_recalled_sees_recalled_message(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Recalled).await;

    assert!(
        dal.find_by_id(ctx.clone(), &message_id)
            .await
            .unwrap()
            .is_none(),
        "默认读路径必须过滤撤回态"
    );

    let found = dal
        .find_by_id_with_recalled(ctx, &message_id)
        .await
        .unwrap()
        .expect("不过滤撤回态的读路径必须能读到撤回的消息");
    assert_eq!(found.po.status, MessageStatus::Recalled);
    assert_eq!(found.po.id, message_id);
}

/// 非撤回态在两条读路径上都可见（新读路径不能退化成「只读撤回态」）
#[sqlx::test]
async fn test_find_by_id_with_recalled_sees_pending_message(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Pending).await;

    let found = dal
        .find_by_id_with_recalled(ctx, &message_id)
        .await
        .unwrap()
        .expect("普通消息也必须能读到");
    assert_eq!(found.po.status, MessageStatus::Pending);
}

/// **幂等**：同一事件回调两次结果一致（ack 本身不写状态）
#[sqlx::test]
async fn test_producer_on_consumed_is_idempotent(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Processing).await;

    dal.on_consumed(&ctx, &envelope(&message_id)).await.unwrap();
    dal.on_consumed(&ctx, &envelope(&message_id)).await.unwrap();

    let found = dal.find_by_id(ctx, &message_id).await.unwrap().unwrap();
    assert_eq!(found.po.status, MessageStatus::Processing);
}

/// 封套缺 `event_id`（理论不可达）→ 回调变成无操作，且**不报错**
///
/// 回调失败不改变投递结论（框架只记日志）→ 此处必须是 `Ok`，否则会白白打 error 日志。
#[sqlx::test]
async fn test_producer_callbacks_tolerate_missing_event_id(pool: SqlitePool) {
    let (dal, ctx, _id) = seed_message(pool, MessageStatus::Pending).await;
    let broken = serde_json::json!({ "kind": EventTopic::MessageCreated.as_str() });

    dal.on_consumed(&ctx, &broken).await.unwrap();
    // 两种结论都不报错（ Hook 无 event_id 可写 → 无操作即可）
    dal.on_failed(&ctx, &broken, "boom", RetryDecision::Retry, 1)
        .await
        .unwrap();
    dal.on_failed(&ctx, &broken, "boom", RetryDecision::Discard, 8)
        .await
        .unwrap();
}

/// 反查归属：`agent.settle.requested` 的事件封套拿去喂消息 DAL 的收尾也**照样会写库**
///
/// 这是**故意**的：归属由框架按 kind 反查决定，回调一经触发就不再二次校验 kind
/// （那道硬编码的 `if source != "message.created"` 分流已随 `ack`/`nack` 一起删除）。
/// 所以本测试锁的是「框架**不会**把非本 topic 的事件交过来」这条前提 ——
/// 若哪天有人绕过 `finish_consumption` 直接回调，这里会立刻红。
#[sqlx::test]
async fn test_producer_has_no_kind_filter_by_design(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Processing).await;

    // 沉淀事件的 id 不是 message_id：拿它去写库只会命中 0 行、静默 Ok
    let settle_envelope = serde_json::json!({
        "event_id": message_id,
        "kind": EventTopic::AgentSettleRequested.as_str(),
    });

    // 只有 `on_consumed` 的前置条件（封套有 event_id）成立，kind 不再参与判断
    dal.on_consumed(&ctx, &settle_envelope).await.unwrap();

    let found = dal.find_by_id(ctx, &message_id).await.unwrap().unwrap();
    // ack 不写状态：仍是 Processing，由业务路径负责翻终态
    assert_eq!(found.po.status, MessageStatus::Processing);
}

/// **取消终态**：`Cancelled` 与 `Recalled` 同为「不可复活终态」——
/// `find_by_id_with_recalled` 必须能读到它（否则消费入口守卫读到 None 会误判「消息不存在」→
/// 上抛 → nack 重投 8 次）；`on_failed(Retry)` 不得把它写回 `Pending`。
///
/// 这两条都是 T3 引入 `Cancelled` 后必须人工补的静默失效点：
/// 前者是「显式列全部状态」的枚举清单（漏一个 ⇒ 读不到该状态的消息），
/// 后者是 `on_failed` 的 Retry 守卫（漏一个 ⇒ 取消被重投复活、用户刚喊停又跑一轮）。
#[sqlx::test]
async fn test_find_by_id_with_recalled_sees_cancelled_message(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Cancelled).await;

    let found = dal
        .find_by_id_with_recalled(ctx.clone(), &message_id)
        .await
        .unwrap()
        .expect("不过滤终态的读路径必须能读到已取消的消息");
    assert_eq!(found.po.status, MessageStatus::Cancelled);
}

/// **取消终态**：`on_failed(Retry)` 不得把 `Cancelled` 写回 `Pending`
/// （否则下一次重投 / 启动恢复会把它复活 —— 用户刚喊停又跑一轮）
#[sqlx::test]
async fn test_producer_on_failed_keeps_cancelled_when_retried(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Cancelled).await;

    dal.on_failed(
        &ctx,
        &envelope(&message_id),
        "db timeout",
        RetryDecision::Retry,
        1,
    )
    .await
    .unwrap();

    let found = dal
        .find_by_id_with_recalled(ctx, &message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        found.po.status,
        MessageStatus::Cancelled,
        "重投收尾不得撤销取消"
    );
}

/// **取消终态**：`on_started` 不得把 `Cancelled` 覆盖成 `Processing`
/// （取消后事件仍排在队列里，框架回调 `on_started` 时必须被终态守卫挡下）
#[sqlx::test]
async fn test_producer_on_started_skips_cancelled(pool: SqlitePool) {
    let (dal, ctx, message_id) = seed_message(pool, MessageStatus::Cancelled).await;

    dal.on_started(&ctx, &envelope(&message_id)).await.unwrap();

    let found = dal
        .find_by_id_with_recalled(ctx, &message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        found.po.status,
        MessageStatus::Cancelled,
        "on_started 不得覆盖取消终态"
    );
}
