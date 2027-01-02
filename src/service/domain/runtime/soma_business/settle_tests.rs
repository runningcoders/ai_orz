//! Soma 沉淀链路集成测试：真实取数 + 真实落库，只替换大脑端口
//!
//! 覆盖：预算取数口径、分批扫完、溢出/失败/标记未生效的阻断语义。

use super::{
    PENDING_MAX_ITEMS, SettleInput, build_pending_memories_summary, run_settle_with_brain,
    short_term_of,
};
use crate::models::agent::{Agent, AgentPo, AgentRuntimeConfig};
use crate::models::brain::Brain;
use crate::models::cortex_types::{ChatMessage, ThinkResult, TokenUsage};
use crate::models::memory::{MemoryCreateParams, ShortTermMemoryIndexPo};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::request_context::RequestContext;
use crate::service::dao::memory::MemoryQuery;
use crate::service::domain::runtime::RuntimeDomain;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::soma::{CancelToken, SomaRun};
use crate::service::domain::runtime::soma_business::{
    ThinkBrain, ThinkDelta, ThinkError, ThinkRequest, ThinkStreamEvent,
};
use crate::service::domain::runtime::types::ThinkingOptions;
use async_trait::async_trait;
use common::enums::ThinkingScene;
use common::enums::{AgentStatus, MemoryStatus, MemoryType, ModelCapability, ProviderType};
use common::error::Result;
use sqlx::SqlitePool;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ==================== 脚本化大脑端口 ====================

struct ScriptedBrain {
    results: Mutex<VecDeque<std::result::Result<ThinkResult, ThinkError>>>,
    pub calls: AtomicUsize,
}

impl ScriptedBrain {
    fn new(results: Vec<std::result::Result<ThinkResult, ThinkError>>) -> Arc<Self> {
        Arc::new(Self {
            results: Mutex::new(results.into()),
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl ThinkBrain for ScriptedBrain {
    async fn stream(
        &self,
        _run: &SomaRun,
        request: ThinkRequest,
        on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        _cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let front = self
            .results
            .lock()
            .map(|mut q| q.pop_front())
            .unwrap_or_else(|poisoned| poisoned.into_inner().pop_front());
        front
            .unwrap_or_else(|| {
                Err(ThinkError::Failed(format!(
                    "scripted brain exhausted: {}",
                    request.messages.len()
                )))
            })
            .inspect(|result| {
                if let ThinkResult::Final { content, .. } = result {
                    on_event(ThinkStreamEvent::Delta(ThinkDelta {
                        content: content.clone(),
                        reasoning: String::new(),
                    }));
                }
            })
    }
}

fn final_with_usage(
    content: &str,
    input_tokens: u64,
) -> std::result::Result<ThinkResult, ThinkError> {
    Ok(ThinkResult::Final {
        content: content.to_string(),
        usage: TokenUsage {
            input_tokens,
            output_tokens: 10,
            total_tokens: Some(input_tokens + 10),
            cached_tokens: 0,
            reasoning_tokens: 0,
        },
        reasoning_items: Vec::new(),
    })
}

fn final_result(content: &str) -> std::result::Result<ThinkResult, ThinkError> {
    final_with_usage(content, 10)
}

/// 在模型调用期间抢先标记本批记忆（复现「标记未生效」护栏）
struct PreSettledBrain {
    domain: Arc<RuntimeDomainImpl>,
    pub calls: AtomicUsize,
}

#[async_trait]
impl ThinkBrain for PreSettledBrain {
    async fn stream(
        &self,
        run: &SomaRun,
        _request: ThinkRequest,
        _on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        _cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // 直接把当前全部 Active 短期记忆抢先置为已沉淀 → settle 再标记时 marked=0
        let active = self
            .domain
            .memory()
            .query(
                run.ctx.clone(),
                MemoryQuery {
                    agent_id: Some(run.agent_id.clone()),
                    status: Some(MemoryStatus::Active),
                    memory_type: Some(MemoryType::ShortTerm),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| ThinkError::Failed(e.to_string()))?;
        let ids: Vec<String> = active
            .iter()
            .filter_map(short_term_of)
            .map(|index| index.id.clone())
            .collect();
        self.domain
            .memory()
            .mark_short_term_settled(run.ctx.clone(), &run.agent_id, &ids)
            .await
            .map_err(|e| ThinkError::Failed(e.to_string()))?;
        Ok(ThinkResult::Final {
            content: "pre-settled".to_string(),
            usage: TokenUsage::default(),
            reasoning_items: Vec::new(),
        })
    }
}

// ==================== fixture ====================

fn init_env_sync(pool: SqlitePool) -> RequestContext {
    let _ = crate::config::init();
    crate::service::dao::init_all();
    crate::service::dal::init_all();
    crate::pkg::tool_tracing::logger::ToolCallLogger::init(
        std::env::temp_dir().join("ai_orz_soma_settle_it"),
    );
    crate::service::dal::user::init();
    crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
}

async fn init_env(pool: SqlitePool) -> RequestContext {
    crate::pkg::storage::test_support::init_for_test().await;
    init_env_sync(pool)
}

fn test_domain() -> Arc<RuntimeDomainImpl> {
    Arc::new(RuntimeDomainImpl::new(crate::service::dal::brain::dal()))
}

fn make_agent(agent_id: &str, context_length: Option<u32>) -> Agent {
    let mut po = AgentPo::new(
        "Test Agent".to_string(),
        vec!["assistant".to_string()],
        "Test description".to_string(),
        vec!["chat".to_string()],
        "Test soul".to_string(),
        "provider-001".to_string(),
        "test-user".to_string(),
    );
    po.id = agent_id.to_string();
    po.status = AgentStatus::Onboarded;

    let mut agent = Agent::from_po(po);
    let config = match context_length {
        Some(len) => format!(r#"{{"recommended_context_length":{len}}}"#),
        None => "{}".to_string(),
    };
    let provider = ModelProviderPo {
        id: "mock-provider".to_string(),
        name: "Mock Provider".to_string(),
        provider_type: ProviderType::OpenAI,
        model_name: "gpt-4".to_string(),
        capability: ModelCapability::Agent,
        api_key: "fake-key".to_string(),
        base_url: None,
        description: None,
        config,
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "test-user".to_string(),
        modified_by: "test-user".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    agent.brain = Some(Brain::new_local(
        agent_id.to_string(),
        "Test Agent".to_string(),
        AgentRuntimeConfig::default(),
        provider,
        vec![],
    ));
    agent
}

async fn seed(
    domain: &RuntimeDomainImpl,
    ctx: &RequestContext,
    agent_id: &str,
    id: &str,
    summary: String,
    offset_ms: i64,
) {
    let now = chrono::Utc::now().timestamp_millis() + offset_ms;
    domain
        .memory()
        .create(
            ctx.clone(),
            MemoryCreateParams::CreateShortTerm(ShortTermMemoryIndexPo {
                id: id.to_string(),
                agent_id: agent_id.to_string(),
                task_id: None,
                role: "user".to_string(),
                summary,
                tags: "[]".to_string(),
                trace_ids: "[]".to_string(),
                status: MemoryStatus::Active,
                created_at: now,
                updated_at: now,
            }),
        )
        .await
        .expect("seed memory");
}

async fn status_of(
    domain: &RuntimeDomainImpl,
    ctx: &RequestContext,
    agent_id: &str,
    id: &str,
) -> MemoryStatus {
    let list = domain
        .memory()
        .query(
            ctx.clone(),
            MemoryQuery {
                ids: Some(vec![id.to_string()]),
                agent_id: Some(agent_id.to_string()),
                memory_type: Some(MemoryType::ShortTerm),
                ..Default::default()
            },
        )
        .await
        .expect("query memory");
    short_term_of(list.first().expect("memory should exist"))
        .expect("should be short term")
        .status
}

async fn drive(
    domain: Arc<RuntimeDomainImpl>,
    ctx: RequestContext,
    agent: Agent,
    brain: Arc<dyn ThinkBrain>,
) -> Result<super::SettleOutcome> {
    let input = SettleInput {
        domain,
        ctx,
        agent,
        options: ThinkingOptions::for_scene(ThinkingScene::Settle),
        trace_ids: Vec::new(),
        settle_limit: PENDING_MAX_ITEMS,
    };
    run_settle_with_brain(input, brain).await
}

// ==================== 取数口径 ====================

#[sqlx::test]
async fn pending_summary_uses_oldest_first(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();

    seed(&domain, &ctx, "agent-settle", "p-old", "摘要 old".into(), 0).await;
    seed(
        &domain,
        &ctx,
        "agent-settle",
        "p-mid",
        "摘要 mid".into(),
        10,
    )
    .await;
    seed(
        &domain,
        &ctx,
        "agent-settle",
        "p-new",
        "摘要 new".into(),
        20,
    )
    .await;

    let (summary, ids, truncated) =
        build_pending_memories_summary(&ctx, domain.memory(), "agent-settle", 10_000, 2)
            .await
            .expect("query pending")
            .expect("应有待沉淀记忆");

    assert_eq!(ids, vec!["p-old".to_string(), "p-mid".to_string()]);
    assert!(summary.contains("[id=p-old]"));
    assert!(!summary.contains("[id=p-new]"));
    assert!(truncated);
}

#[sqlx::test]
async fn pending_summary_returns_none_when_empty(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    assert!(
        build_pending_memories_summary(
            &ctx,
            domain.memory(),
            "agent-settle",
            10_000,
            PENDING_MAX_ITEMS,
        )
        .await
        .expect("query pending")
        .is_none()
    );
}

// ==================== 整条链路 ====================

#[sqlx::test]
async fn settles_every_pending_memory_across_batches(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    let agent_id = "agent-settle-multi";

    let long_summary =
        "沉淀素材".repeat((500.0 * crate::pkg::tokens::chars_per_token() / 4.0) as usize + 20);
    for i in 0..3 {
        seed(
            &domain,
            &ctx,
            agent_id,
            &format!("m-{i}"),
            format!("{i}-{long_summary}"),
            i,
        )
        .await;
    }

    let brain = ScriptedBrain::new(vec![
        final_result("batch 1"),
        final_result("batch 2"),
        final_result("batch 3"),
    ]);
    let outcome = drive(
        Arc::clone(&domain),
        ctx.clone(),
        make_agent(agent_id, Some(1000)),
        Arc::clone(&brain) as Arc<dyn ThinkBrain>,
    )
    .await
    .expect("settle should complete");

    assert_eq!(outcome.settled_count, 3);
    assert_eq!(outcome.batches, 3);
    assert_eq!(outcome.attempts, 3);
    assert_eq!(brain.calls.load(Ordering::SeqCst), 3);
    assert!(outcome.blocked.is_none());

    for i in 0..3 {
        assert_eq!(
            status_of(&domain, &ctx, agent_id, &format!("m-{i}")).await,
            MemoryStatus::Settled,
            "m-{i} 应被标记为已沉淀"
        );
    }
}

#[sqlx::test]
async fn overflow_batch_stops_run_without_marking(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    let agent_id = "agent-settle-overflow";

    seed(&domain, &ctx, agent_id, "m-overflow", "溢出素材".into(), 0).await;

    // 阈值 1000：第一轮返回工具调用且 input_tokens=2000 → 工具回执后于下一轮前
    // 判定溢出并按阻断收尾（不写入 Settled、不写记忆 Trace 的成功态）
    let tool_call = ThinkResult::ToolCall {
        content: Some("need tool".to_string()),
        tool_calls: vec![crate::models::cortex_types::ToolCallRequest {
            id: "call-overflow".to_string(),
            name: "not_exist_tool".to_string(),
            arguments: serde_json::json!({}),
        }],
        usage: TokenUsage {
            input_tokens: 2000,
            output_tokens: 10,
            ..Default::default()
        },
        reasoning_items: Vec::new(),
    };
    let brain = ScriptedBrain::new(vec![Ok(tool_call)]);
    let outcome = drive(
        Arc::clone(&domain),
        ctx.clone(),
        make_agent(agent_id, Some(1000)),
        Arc::clone(&brain) as Arc<dyn ThinkBrain>,
    )
    .await
    .expect("blocked run still reaches finalize");

    assert_eq!(outcome.settled_count, 0);
    assert_eq!(outcome.batches, 0);
    assert_eq!(outcome.blocked.as_deref(), Some(super::EXIT_OVERFLOW));
    assert_eq!(brain.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        status_of(&domain, &ctx, agent_id, "m-overflow").await,
        MemoryStatus::Active,
        "无效沉淀必须保持 Active 交给下一次"
    );
}

#[sqlx::test]
async fn backend_error_propagates(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    let agent_id = "agent-settle-error";

    seed(&domain, &ctx, agent_id, "m-error", "错误素材".into(), 0).await;

    let brain = ScriptedBrain::new(vec![Err(ThinkError::Failed("settle boom".to_string()))]);
    let err = drive(
        Arc::clone(&domain),
        ctx.clone(),
        make_agent(agent_id, None),
        brain,
    )
    .await
    .expect_err("brain failure must surface");
    assert!(
        format!("{err}").contains("settle boom"),
        "unexpected error: {err}"
    );
    assert_eq!(
        status_of(&domain, &ctx, agent_id, "m-error").await,
        MemoryStatus::Active,
        "失败批次不得翻状态"
    );
}

#[sqlx::test]
async fn mark_zero_blocks_run_instead_of_looping(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    let agent_id = "agent-settle-mark-zero";

    for i in 0..2 {
        seed(
            &domain,
            &ctx,
            agent_id,
            &format!("mz-{i}"),
            format!("素材{i}"),
            i,
        )
        .await;
    }

    let brain = Arc::new(PreSettledBrain {
        domain: Arc::clone(&domain),
        calls: AtomicUsize::new(0),
    });
    let outcome = drive(
        Arc::clone(&domain),
        ctx.clone(),
        make_agent(agent_id, None),
        brain.clone() as Arc<dyn ThinkBrain>,
    )
    .await
    .expect("pre-settled batch should stop cleanly");

    assert_eq!(outcome.settled_count, 0);
    assert_eq!(outcome.batches, 0);
    assert_eq!(brain.calls.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.blocked.as_deref(), Some(super::MARK_SETTLE_FAILED));
    for i in 0..2 {
        assert_eq!(
            status_of(&domain, &ctx, agent_id, &format!("mz-{i}")).await,
            MemoryStatus::Settled
        );
    }
}

#[sqlx::test]
async fn no_pending_memory_stays_silent(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    let brain = ScriptedBrain::new(vec![]);
    let outcome = drive(
        Arc::clone(&domain),
        ctx.clone(),
        make_agent("agent-settle-empty", None),
        brain,
    )
    .await
    .expect("empty settle should succeed");
    assert_eq!(outcome.settled_count, 0);
    assert_eq!(outcome.attempts, 0);
    assert!(outcome.blocked.is_none());
}

/// 工具调用轮：派发工具后收到回执再进下一轮，最终沉淀成功
#[sqlx::test]
async fn tool_round_completes_then_final_settles(pool: SqlitePool) {
    let ctx = init_env(pool).await;
    let domain = test_domain();
    let agent_id = "agent-settle-tool";

    seed(&domain, &ctx, agent_id, "m-tool", "工具素材".into(), 0).await;

    // 第一轮返回一个不存在的工具调用：端口回错误文本；第二轮出 Final
    let tool_call = ThinkResult::ToolCall {
        content: Some("thinking".to_string()),
        tool_calls: vec![crate::models::cortex_types::ToolCallRequest {
            id: "call-1".to_string(),
            name: "not_exist_tool".to_string(),
            arguments: serde_json::json!({}),
        }],
        usage: TokenUsage::default(),
        reasoning_items: Vec::new(),
    };
    let brain = ScriptedBrain::new(vec![Ok(tool_call), final_result("done")]);
    let outcome = drive(
        Arc::clone(&domain),
        ctx.clone(),
        make_agent(agent_id, None),
        Arc::clone(&brain) as Arc<dyn ThinkBrain>,
    )
    .await
    .expect("tool round settle should complete");

    assert_eq!(outcome.settled_count, 1);
    assert_eq!(brain.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        status_of(&domain, &ctx, agent_id, "m-tool").await,
        MemoryStatus::Settled
    );
    let _ = ChatMessage::user("unused");
}
