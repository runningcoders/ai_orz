//! 取消唤醒后的消息终态：`MessageStatus::Cancelled`（T3）
//!
//! 锁住三件事：
//! 1. 用户取消唤幕后，触发消息 + 本轮吸收的补充消息**一起**落 `Cancelled`（不再保持 Pending）；
//! 2. 正常唤醒结束仍落 `Processed`（取消分支没把正常路径带歪）；
//! 3. 消费入口的终态守卫把 `Cancelled` 当终态：重复投递跳过唤醒（否则「取消」会被重投
//!    变成「过一会儿照样跑」）。
//!
//! ⚠️ 断言的是**判别值通道**（`to_i32()` = 5），不是 serde 变体名 —— 两条通道别写混。

use super::*;
use crate::models::file::FileMeta;
use crate::models::message::{Message, MessagePo};

/// 造一条「已落库的 Pending 消息」，返回 (ctx, message_id)
async fn seed_pending_message(ctx: &RequestContext, tag: &str) -> String {
    let id = format!("msg-cancel-status-{tag}");
    let po = MessagePo::new(
        id.clone(),
        None,
        None,
        "user-1".to_string(),
        "agent-1".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "帮我停一下".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "user-1".to_string(),
    );
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &Message::from_po(po))
        .await
        .expect("保存测试消息");
    id
}

async fn raw_status(ctx: &RequestContext, id: &str) -> MessageStatus {
    crate::service::dal::message::dal()
        .find_by_id_with_recalled(ctx.clone(), id)
        .await
        .expect("读消息")
        .expect("消息应存在")
        .po
        .status
}

/// 取消的唤醒：触发消息 + 吸收的补充消息一起落 `Cancelled`（判别值 5），不再保持 Pending
#[sqlx::test]
async fn cancelled_wake_commits_both_anchor_and_injected_as_cancelled(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();

    let anchor = seed_pending_message(&ctx, "anchor-cancelled").await;
    let injected = seed_pending_message(&ctx, "injected-cancelled").await;

    consumer
        .commit_wake_outcome(&ctx, &anchor, true, std::slice::from_ref(&injected))
        .await;

    assert_eq!(
        raw_status(&ctx, &anchor).await,
        MessageStatus::Cancelled,
        "触发消息必须落 Cancelled（不再保持 Pending）"
    );
    assert_eq!(
        raw_status(&ctx, &injected).await,
        MessageStatus::Cancelled,
        "本轮吸收的补充消息必须一并落 Cancelled"
    );
    // 判别值通道：5，且不是 1（Pending）
    assert_eq!(MessageStatus::Cancelled.to_i32(), 5);
    assert_ne!(
        MessageStatus::Cancelled.to_i32(),
        MessageStatus::Pending.to_i32()
    );
}

/// 正常唤醒：两条路径共用同一次 update_status_batch，正常跑完仍落 `Processed`
#[sqlx::test]
async fn completed_wake_still_commits_processed(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();

    let anchor = seed_pending_message(&ctx, "anchor-done").await;

    consumer
        .commit_wake_outcome(&ctx, &anchor, false, &[])
        .await;

    assert_eq!(raw_status(&ctx, &anchor).await, MessageStatus::Processed);
}

/// 消费入口终态守卫：`Cancelled` 的消息被重投时不再唤醒（Ok 直接返回、状态不动）
#[sqlx::test]
async fn cancelled_message_is_skipped_on_redelivery(pool: sqlx::SqlitePool) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    let consumer = MessageConsumer::new();

    let id = seed_pending_message(&ctx, "guard").await;
    crate::service::dal::message::dal()
        .update_status(ctx.clone(), &id, MessageStatus::Cancelled)
        .await
        .expect("置 Cancelled");

    let event = serde_json::json!({
        "kind": "message.created",
        "message_id": id,
        "project_id": null,
        "task_id": null,
        "from_id": "user-1",
        "from_role": 0,
        "to_id": "agent-1",
        "to_role": 1,
        "message_type": 0,
        "content": "帮我停一下",
        "created_at": 0
    });
    let result = consumer.on_event(ctx.clone(), event).await;
    assert!(
        result.is_ok(),
        "终态守卫应 Ok 跳过，而不是上抛触发 nack 重投"
    );
    assert_eq!(
        raw_status(&ctx, &id).await,
        MessageStatus::Cancelled,
        "守卫不得改动终态"
    );
}

// ══════ T5：全链路回归（取消 → 终态 Cancelled → 旧消息不重唤 → 新消息重新唤醒） ══════

/// 造一条发给指定 Agent 的 Pending 消息（同文件 `seed_pending_message` 的 to_id 是写死的
/// `agent-1`，本用例要打自己 seed 的 Agent，故单独一个 helper）
async fn seed_pending_message_to(ctx: &RequestContext, id: &str, agent_id: &str, content: &str) {
    let po = MessagePo::new(
        id.to_string(),
        None,
        None,
        "user-1".to_string(),
        agent_id.to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "user-1".to_string(),
    );
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &Message::from_po(po))
        .await
        .expect("保存测试消息");
}

/// `message.created` 的队列信封（与 `message_cancel_status_tests` 既有用例同形）
fn message_event(message_id: &str, agent_id: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "message.created",
        "message_id": message_id,
        "project_id": null,
        "task_id": null,
        "from_id": "user-1",
        "from_role": 0,
        "to_id": agent_id,
        "to_role": 1,
        "message_type": 0,
        "content": "帮我停一下",
        "created_at": 0
    })
}

/// T5 全链路回归（TL 2026-12-27 第 3 条）：
///
/// 走**真实** `MessageConsumer::on_event → dormant→awaken 全链路`（`run_awaken` 图 +
/// `run_think_loop` + consolidate 的 EXIT_CANCELLED 收尾），唯一被替换的是 BrainDal：
/// - 第 1 轮 think（意图分析）挂起 → 测试在 await 点真翻 `cancel_thinking`；
/// - 断言一：`on_event` 返回 `Ok`（取消走 `ThinkLoopResult::Cancelled` 链路，**不是** Err
///   —— Err 才会触发框架 nack 重投；Ok = 不重投）；
/// - 断言二：触发消息落 `MessageStatus::Cancelled`（终态），本轮只发生 1 次 think
///   （取消赢在意图分析的 LLM await，deliberate 没发生）；
/// - 断言三（独立一条）：同一 `message.created` 重投 → 终态守卫 Ok 跳过、状态不动、
///   think 计数不变 = **旧消息不自动重唤**；
/// - 断言四（独立一条）：取消后用户发**新消息** → 重新唤醒正常跑到 `Processed`。
#[sqlx::test]
async fn cancel_then_new_message_rewakes_and_old_message_never_rewakes(pool: sqlx::SqlitePool) {
    use crate::models::agent::AgentPo;
    use crate::models::brain::Brain;
    use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult, ToolDescriptor};
    use crate::models::model_provider::ModelProviderPo;
    use crate::service::dal::brain::BrainDal;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// 第 1 轮 think 挂起等取消；之后各轮按脚本返回 Final（意图 JSON / 主回答）
    struct CancelThenFinalBrainDal {
        calls: AtomicUsize,
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl BrainDal for CancelThenFinalBrainDal {
        async fn wake_brain(
            &self,
            _ctx: RequestContext,
            agent: &AgentPo,
            _memories: Vec<crate::models::memory::Memory>,
        ) -> common::error::Result<Brain> {
            let provider = ModelProviderPo {
                id: "mock-provider".to_string(),
                name: "Mock Provider".to_string(),
                provider_type: common::enums::ProviderType::OpenAI,
                model_name: "gpt-4".to_string(),
                capability: common::enums::ModelCapability::Agent,
                api_key: "fake-key".to_string(),
                base_url: None,
                description: None,
                config: "{}".to_string(),
                status: common::enums::ModelProviderStatus::Normal,
                created_by: "user-1".to_string(),
                modified_by: "user-1".to_string(),
                created_at: 0,
                updated_at: 0,
            };
            Ok(Brain::new_local(
                agent.id.clone(),
                agent.name.clone(),
                Default::default(),
                provider,
                vec![],
            ))
        }

        async fn test_connection(
            &self,
            _ctx: RequestContext,
            _provider: &crate::models::model_provider::ModelProvider,
            _prompt: &str,
        ) -> common::error::Result<String> {
            unimplemented!("T5 chain test: test_connection not needed")
        }

        async fn think(
            &self,
            _ctx: RequestContext,
            _brain: &Brain,
            _messages: &[ChatMessage],
            _tools: &[ToolDescriptor],
            _options: &ModelCallOptions,
        ) -> common::error::Result<ThinkResult> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            match n {
                1 => {
                    // 第 1 轮（意图分析）的 LLM await：挂起，等测试真翻 cancel_flag；
                    // 取消赢 → race_cancel 返回 None（这个 future 被 drop）
                    self.entered.notify_one();
                    std::future::pending::<()>().await;
                    unreachable!("pending 永不返回")
                }
                2 => Ok(ThinkResult::Final {
                    content: r#"{"intent_type":"Chat"}"#.to_string(),
                    usage: Default::default(),
                    reasoning_items: Vec::new(),
                }),
                _ => Ok(ThinkResult::Final {
                    content: "新消息的回复".to_string(),
                    usage: Default::default(),
                    reasoning_items: Vec::new(),
                }),
            }
        }

        async fn decide(
            &self,
            _ctx: RequestContext,
            _brain: &Brain,
            _requests: Vec<crate::pkg::policy::DecisionRequest>,
        ) -> crate::service::dal::brain::DecisionOutcome {
            unimplemented!("T5 chain test: decide not needed (no cerebellum)")
        }

        async fn embed_entity(
            &self,
            _ctx: RequestContext,
            _entity: &dyn crate::models::vector::Vectorizable,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }

        async fn embed_text_for_search(
            &self,
            _ctx: RequestContext,
            _text: &str,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
    }

    // 状态变更事件（notify_state_change 的 tokio::spawn 里 RequestContext::new_system）
    // 在测试环境会读全局 Storage 单例 —— 必须点亮，否则 detached 任务刷 panic
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-1", pool);
    // think_loop 的退出裁决脚本按名从策略配置中心读，缺 seed 会在进模型前报错
    crate::service::dal::policy::PolicyDal::new(crate::service::dao::policy::sqlite::new())
        .seed_builtin(ctx.clone())
        .await
        .expect("seed builtin.think_exit.script");

    // Agent 落库：consumer 走 hr get_agent 从 DB 读它
    let agent_id = format!("agent-t5-chain-{}", uuid::Uuid::now_v7());
    let mut po = AgentPo::new(
        "T5 Chain Agent".to_string(),
        vec!["assistant".to_string()],
        "desc".to_string(),
        vec!["chat".to_string()],
        "soul".to_string(),
        "provider-001".to_string(),
        "user-1".to_string(),
    );
    po.id = agent_id.clone();
    po.status = common::enums::AgentStatus::Onboarded;
    crate::service::dal::agent::dal()
        .create(ctx.clone(), &crate::models::agent::Agent::from_po(po))
        .await
        .expect("seed agent");

    // msg1 = 会被取消的触发消息；msg2 = 取消后用户发的新消息
    let msg1 = format!("msg-t5-chain-anchor-{}", uuid::Uuid::now_v7());
    let msg2 = format!("msg-t5-chain-new-{}", uuid::Uuid::now_v7());
    seed_pending_message_to(&ctx, &msg1, &agent_id, "帮我停一下").await;
    seed_pending_message_to(&ctx, &msg2, &agent_id, "新问题").await;

    let dal = Arc::new(CancelThenFinalBrainDal {
        calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
    });
    // 唯一替换的是 runtime_domain 的 BrainDal 边界；其余 domain 全是真实单例（同一 pool）
    let consumer = MessageConsumer {
        runtime_domain: crate::service::domain::runtime::new_with_all(
            dal.clone(),
            crate::service::dal::tool::dal(),
            crate::service::dal::mcp_tool::dal(),
            crate::service::dal::agent::dal(),
            Arc::new(crate::pkg::tool_tracing::logger::ToolCallLogger::new(
                std::env::temp_dir().join("ai_orz_t5_chain_test"),
            )),
            crate::service::dal::user::dal(),
            crate::service::dal::lark::dal(),
        ),
        message_domain: crate::service::domain::message::domain(),
        hr_domain: crate::service::domain::hr::domain(),
        project_domain: crate::service::domain::project::domain(),
        organization_domain: crate::service::domain::organization::domain(),
    };

    let event1 = message_event(&msg1, &agent_id);

    // 取消：等第 1 轮 LLM await 进去后再真翻 cancel_flag
    let cancelled_flag = Arc::new(AtomicBool::new(false));
    let canceller = {
        let entered = dal.entered.clone();
        let aid = agent_id.clone();
        let cancelled_flag = cancelled_flag.clone();
        tokio::spawn(async move {
            entered.notified().await;
            cancelled_flag.store(
                AgentRuntimeStateManager::global().cancel_thinking(&aid),
                Ordering::SeqCst,
            );
        })
    };

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        consumer.on_event(ctx.clone(), event1.clone()),
    )
    .await
    .expect("取消应在 LLM await 点立即生效，不得等挂起的模型调用返回");
    canceller.await.expect("canceller task");

    // 断言一：取消走 ThinkLoopResult::Cancelled 链路 → on_event 返回 Ok → 不产 nack 重投
    assert!(
        cancelled_flag.load(Ordering::SeqCst),
        "前置：cancel_thinking 必须真的翻到等待中的 think_runtime 的 flag"
    );
    assert!(
        result.is_ok(),
        "取消不得作为 Err 上抛（Err 才触发框架 nack 重投）: {result:?}"
    );

    // 断言二：触发消息落终态 Cancelled；本轮只发生 1 次 think（取消赢在意图分析的 await）
    assert_eq!(
        raw_status(&ctx, &msg1).await,
        MessageStatus::Cancelled,
        "取消的唤醒：触发消息必须落 Cancelled（终态）"
    );
    assert_eq!(
        dal.calls.load(Ordering::SeqCst),
        1,
        "取消赢在意图分析的 LLM await → deliberate 不得发生（只应有一次 intent think）"
    );

    // 断言三（独立）：同一 message.created 重投 → 终态守卫 Ok 跳过，状态不动、不再唤醒
    let redelivered = consumer.on_event(ctx.clone(), event1.clone()).await;
    assert!(
        redelivered.is_ok(),
        "终态守卫必须 Ok 跳过（不是 Err → 不触发 nack）"
    );
    assert_eq!(
        raw_status(&ctx, &msg1).await,
        MessageStatus::Cancelled,
        "重投不得改动终态"
    );
    assert_eq!(
        dal.calls.load(Ordering::SeqCst),
        1,
        "Cancelled 消息重投不得再唤醒 — 旧消息不自动重唤"
    );

    // 断言四（独立）：取消后用户发新消息 → 重新唤醒正常（intent + deliberate 都跑）
    let result2 = consumer
        .on_event(ctx.clone(), message_event(&msg2, &agent_id))
        .await;
    assert!(result2.is_ok(), "取消后新消息应正常唤醒: {result2:?}");
    assert_eq!(
        raw_status(&ctx, &msg2).await,
        MessageStatus::Processed,
        "新消息正常跑完应落 Processed"
    );
    assert!(
        dal.calls.load(Ordering::SeqCst) >= 3,
        "新消息重新唤醒应至少再走 intent + deliberate 两轮 think，实际 calls={}",
        dal.calls.load(Ordering::SeqCst)
    );
}
