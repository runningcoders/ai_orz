//! tests 单元测试（拆分自 think_loop.rs）
//!
//! 文件瘦身：原 1843 行 → 812 行，测试体 1032 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use common::enums::ThinkingScene;

#[test]
fn map_final_answer_returns_final_with_content() {
    let r = map_triggered_to_result(
        &["final_answer".to_string()],
        Vec::new(),
        3,
        100,
        Some("done".to_string()),
    );
    assert!(matches!(r, ThinkLoopResult::Final { content, .. } if content == "done"));
}

#[test]
fn map_priority_follows_triggered_order() {
    // 声明顺序即优先级：user_cancel 先于 final_answer → 取消胜出
    let r = map_triggered_to_result(
        &["user_cancel".to_string(), "final_answer".to_string()],
        Vec::new(),
        3,
        100,
        Some("done".to_string()),
    );
    assert!(matches!(r, ThinkLoopResult::Cancelled { .. }));

    // 同理：溢出优先于轮次上限
    let r = map_triggered_to_result(
        &["context_overflow".to_string(), "max_rounds".to_string()],
        Vec::new(),
        5,
        9000,
        None,
    );
    assert!(matches!(r, ThinkLoopResult::ContextOverflow { .. }));
}

#[test]
fn map_unknown_id_falls_back_to_max_rounds() {
    let r = map_triggered_to_result(&["no_such_policy".to_string()], Vec::new(), 2, 0, None);
    assert!(matches!(r, ThinkLoopResult::MaxRoundsExceeded { .. }));
}

#[test]
fn recursive_settle_blocked_in_settle_and_compact() {
    // 沉淀/压缩流程中再调 settle_memory 属自我递归，必须拦截
    assert!(is_recursive_settle_call(
        ThinkingScene::Settle,
        "settle_memory"
    ));
    assert!(is_recursive_settle_call(
        ThinkingScene::Compact,
        "settle_memory"
    ));
}

#[test]
fn short_term_write_blocked_in_settle_only() {
    // 沉淀场景写短期记忆 = 给待沉淀队列自续料，回环永远排不空
    assert!(is_settle_queue_write(
        ThinkingScene::Settle,
        "save_short_term_memory"
    ));
    // 压缩的产出就是一条短期记忆，必须放行
    assert!(!is_settle_queue_write(
        ThinkingScene::Compact,
        "save_short_term_memory"
    ));
    // 主循环正常记账，不拦
    assert!(!is_settle_queue_write(
        ThinkingScene::Awaken,
        "save_short_term_memory"
    ));
    // 沉淀里写图谱/技能才是正事
    assert!(!is_settle_queue_write(
        ThinkingScene::Settle,
        "save_long_term_memory"
    ));
}

#[test]
fn recursive_settle_guard_does_not_affect_other_cases() {
    // 主循环里 Agent 主动触发一次沉淀是合法需求，不拦
    assert!(!is_recursive_settle_call(
        ThinkingScene::Awaken,
        "settle_memory"
    ));
    // 其他工具在任何场景都不受影响
    assert!(!is_recursive_settle_call(
        ThinkingScene::Compact,
        "save_short_term_memory"
    ));
    assert!(!is_recursive_settle_call(
        ThinkingScene::Settle,
        "search_memory"
    ));
}
// ══════ 第 0 案：装配为空 vs 装配正常，必须在轨迹里可区分 ══════

#[test]
fn bootstrap_item_is_written_when_cerebellum_absent() {
    let item = bootstrap_not_assembled_item::<()>(None)
        .expect("装配为空时必须写一条记账留痕，否则「没装配」与「没触发」在 jsonl 上同形");

    // 值域逐项钉死：改任何一个都会让这条红
    assert_eq!(item.scene, "bootstrap", "scene 必须是独立记账域");
    assert_eq!(item.decision, "not_assembled");
    assert!(
        !item.applied,
        "没参与判断就不能记生效，否则生效率被这批样本抬高"
    );
    assert_eq!(
        item.degraded, None,
        "装配缺失不是降级：记成 degraded 会进降级率的分母，而这里根本没调用过小脑"
    );
    assert_eq!(item.confidence, None, "没有判断就没有置信度");
    assert_eq!(item.latency_ms, None, "没有调用就没有时延");
}

#[test]
fn bootstrap_item_is_not_written_when_cerebellum_assembled() {
    assert!(
        bootstrap_not_assembled_item(Some(&())).is_none(),
        "装配正常时一条都不许写：否则每次 run 都多一条假「未装配」"
    );
}

#[test]
fn bootstrap_item_survives_write_through_round_trip() {
    // 判定 → 写穿 → 取回：证明这条留痕真能落到轨迹里，而不是只存在于
    // 一个 Nobody 读取的 Option。用内存 sink，不依赖全局落盘基址。
    let scope = crate::service::domain::runtime::think_trace::TraceSink::memory(
        "test-agent",
        "test-run-bootstrap-not-assembled",
        "awaken",
    );
    let item = bootstrap_not_assembled_item::<()>(None).expect("前置条件：装配为空");
    scope.cerebellum(item);

    let items: Vec<crate::service::domain::runtime::think_trace::ThinkTraceCerebellum> = scope
        .recorded()
        .into_iter()
        .filter_map(|line| {
            serde_json::from_value::<crate::service::domain::runtime::think_trace::ThinkTraceEntry>(
                line,
            )
            .ok()
        })
        .flat_map(|entry| entry.cerebellum)
        .collect();
    assert_eq!(items.len(), 1, "记账条目必须能被写穿落盘");
    assert_eq!(items[0].scene, "bootstrap");
    assert_eq!(items[0].decision, "not_assembled");
}

// ══════ T1 取消原语：await 点竞争（watch 通道） ══════

/// 取消单测的最小环境（与 awakening_tests::init_awaken_test_env 同口径）：
/// `think_loop` 的退出裁决脚本按名从策略配置中心读，测试库必须先 seed。
async fn init_cancel_test_env(pool: sqlx::SqlitePool) -> crate::pkg::RequestContext {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    crate::service::dal::policy::PolicyDal::new(crate::service::dao::policy::sqlite::new())
        .seed_builtin(ctx.clone())
        .await
        .expect("seed builtin.think_exit.script 脚本");
    ctx
}

/// 带 Brain 的测试 Agent（ThinkLoopParams 要求 `agent.brain` 已唤醒）
fn make_cancel_test_agent(agent_id: &str) -> crate::models::agent::Agent {
    use crate::models::agent::{Agent, AgentPo};
    use crate::models::brain::Brain;
    use crate::models::model_provider::ModelProviderPo;
    use common::enums::{AgentStatus, ModelCapability, ProviderType};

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
    let provider = ModelProviderPo {
        id: "mock-provider".to_string(),
        name: "Mock Provider".to_string(),
        provider_type: ProviderType::OpenAI,
        model_name: "gpt-4".to_string(),
        capability: ModelCapability::Agent,
        api_key: "fake-key".to_string(),
        base_url: None,
        description: None,
        config: "{}".to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "test-user".to_string(),
        modified_by: "test-user".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    agent.brain = Some(Brain::new_local(
        agent_id.to_string(),
        "Test Agent".to_string(),
        Default::default(),
        provider,
        vec![],
    ));
    agent
}

/// 大脑 await 点取消：`think()` 挂起时广播 cancel → 立即返回
/// `ThinkLoopResult::Cancelled`（**不是**普通 Err —— 否则 consumer 会 nack 重投），
/// 不会等到挂起的模型调用返回。
#[sqlx::test]
async fn cancel_wins_brain_think_await_returns_cancelled(pool: sqlx::SqlitePool) {
    use crate::models::brain::Brain;
    use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult};
    use crate::models::model_provider::ModelProvider;
    use crate::pkg::agent_runtime_state::AgentThinkRuntime;
    use crate::service::dal::brain::BrainDal;
    use crate::service::domain::runtime::types::ThinkLoopParams;
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// think() 进入后先通知、再永久挂起：只有取消竞争能把它唤醒回来
    struct HangingThinkDal {
        think_calls: AtomicUsize,
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl BrainDal for HangingThinkDal {
        async fn wake_brain(
            &self,
            _ctx: crate::pkg::RequestContext,
            _agent: &crate::models::agent::AgentPo,
            _memories: Vec<crate::models::memory::Memory>,
        ) -> common::error::Result<Brain> {
            unimplemented!("cancel test: wake_brain not needed")
        }
        async fn test_connection(
            &self,
            _ctx: crate::pkg::RequestContext,
            _provider: &ModelProvider,
            _prompt: &str,
        ) -> common::error::Result<String> {
            unimplemented!("cancel test: test_connection not needed")
        }
        async fn think(
            &self,
            _ctx: crate::pkg::RequestContext,
            _brain: &Brain,
            _messages: &[ChatMessage],
            _tools: &[crate::models::cortex_types::ToolDescriptor],
            _options: &ModelCallOptions,
        ) -> common::error::Result<ThinkResult> {
            self.think_calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            // 永不返回：若取消没把它打断，外层 timeout 会判红
            std::future::pending::<()>().await;
            unreachable!("pending 永不返回")
        }
        async fn decide(
            &self,
            _ctx: crate::pkg::RequestContext,
            _brain: &Brain,
            _requests: Vec<crate::pkg::policy::DecisionRequest>,
        ) -> crate::service::dal::brain::DecisionOutcome {
            unimplemented!("cancel test: decide not needed")
        }
        async fn embed_entity(
            &self,
            _ctx: crate::pkg::RequestContext,
            _entity: &dyn crate::models::vector::Vectorizable,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
        async fn embed_text_for_search(
            &self,
            _ctx: crate::pkg::RequestContext,
            _text: &str,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
    }

    let ctx = init_cancel_test_env(pool).await;
    let agent_id = format!("agent-cancel-llm-{}", uuid::Uuid::now_v7());
    let agent = make_cancel_test_agent(&agent_id);

    let dal = Arc::new(HangingThinkDal {
        think_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
    });
    let domain = RuntimeDomainImpl::new(dal.clone());

    let think_runtime = Arc::new(AgentThinkRuntime::new(
        agent_id.clone(),
        "trace-cancel-llm".to_string(),
    ));
    let messages = vec![ChatMessage::system("sys"), ChatMessage::user("hi")];
    let tools: Vec<crate::models::cortex_types::ToolDescriptor> = Vec::new();
    let params = ThinkLoopParams::new(
        ctx.clone(),
        &agent,
        ThinkingScene::Awaken,
        "trace-cancel-llm",
        messages,
        &tools,
    )
    .with_rounds(5, 0)
    .with_monitoring(&think_runtime)
    .with_silent(true)
    .with_brain_dal(dal.clone());

    let canceller = {
        let rt = think_runtime.clone();
        let entered = dal.entered.clone();
        tokio::spawn(async move {
            entered.notified().await; // 等 LLM 调用真的发出去
            rt.cancel();
        })
    };

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        domain.run_think_loop(params),
    )
    .await
    .expect("取消应在 LLM await 点立即生效，不得等挂起的 think 返回")
    .expect("取消必须走 ThinkLoopResult::Cancelled，不得做成普通 Err");
    canceller.await.expect("canceller task");

    assert!(
        matches!(
            result,
            ThinkLoopResult::Cancelled {
                total_rounds: 1,
                ..
            }
        ),
        "取消赢在 LLM await → Cancelled 且 total_rounds=已开始轮次数(1)，实际: {result:?}"
    );
    assert_eq!(
        dal.think_calls.load(Ordering::SeqCst),
        1,
        "取消发生在第一轮 LLM 调用挂起期间"
    );
}

/// 轮首取消兜底仍生效（幂等）：循环开始前就已取消 → 不进 LLM（think 零调用），
/// 轮首检查直接产出 Cancelled —— 与 await 竞争两条路汇到同一结果。
#[sqlx::test]
async fn cancel_before_loop_still_hits_round_start_fallback(pool: sqlx::SqlitePool) {
    use crate::models::brain::Brain;
    use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult};
    use crate::models::model_provider::ModelProvider;
    use crate::pkg::agent_runtime_state::AgentThinkRuntime;
    use crate::service::dal::brain::BrainDal;
    use crate::service::domain::runtime::types::ThinkLoopParams;
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// think() 一旦被调用就计数（轮首兜底生效则恒为 0）
    struct CountingThinkDal {
        think_calls: AtomicUsize,
    }

    #[async_trait]
    impl BrainDal for CountingThinkDal {
        async fn wake_brain(
            &self,
            _ctx: crate::pkg::RequestContext,
            _agent: &crate::models::agent::AgentPo,
            _memories: Vec<crate::models::memory::Memory>,
        ) -> common::error::Result<Brain> {
            unimplemented!("cancel test: wake_brain not needed")
        }
        async fn test_connection(
            &self,
            _ctx: crate::pkg::RequestContext,
            _provider: &ModelProvider,
            _prompt: &str,
        ) -> common::error::Result<String> {
            unimplemented!("cancel test: test_connection not needed")
        }
        async fn think(
            &self,
            _ctx: crate::pkg::RequestContext,
            _brain: &Brain,
            _messages: &[ChatMessage],
            _tools: &[crate::models::cortex_types::ToolDescriptor],
            _options: &ModelCallOptions,
        ) -> common::error::Result<ThinkResult> {
            self.think_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ThinkResult::Final {
                content: "should not be reached".to_string(),
                usage: Default::default(),
                reasoning_items: Vec::new(),
            })
        }
        async fn decide(
            &self,
            _ctx: crate::pkg::RequestContext,
            _brain: &Brain,
            _requests: Vec<crate::pkg::policy::DecisionRequest>,
        ) -> crate::service::dal::brain::DecisionOutcome {
            unimplemented!("cancel test: decide not needed")
        }
        async fn embed_entity(
            &self,
            _ctx: crate::pkg::RequestContext,
            _entity: &dyn crate::models::vector::Vectorizable,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
        async fn embed_text_for_search(
            &self,
            _ctx: crate::pkg::RequestContext,
            _text: &str,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
    }

    let ctx = init_cancel_test_env(pool).await;
    let agent_id = format!("agent-cancel-pre-{}", uuid::Uuid::now_v7());
    let agent = make_cancel_test_agent(&agent_id);

    let dal = Arc::new(CountingThinkDal {
        think_calls: AtomicUsize::new(0),
    });
    let domain = RuntimeDomainImpl::new(dal.clone());

    let think_runtime = Arc::new(AgentThinkRuntime::new(
        agent_id.clone(),
        "trace-cancel-pre".to_string(),
    ));
    // 先取消、再进循环：轮首 `is_cancelled()` 兜底分支必须接住
    think_runtime.cancel();

    let messages = vec![ChatMessage::system("sys"), ChatMessage::user("hi")];
    let tools: Vec<crate::models::cortex_types::ToolDescriptor> = Vec::new();
    let params = ThinkLoopParams::new(
        ctx.clone(),
        &agent,
        ThinkingScene::Awaken,
        "trace-cancel-pre",
        messages,
        &tools,
    )
    .with_rounds(5, 0)
    .with_monitoring(&think_runtime)
    .with_silent(true)
    .with_brain_dal(dal.clone());

    let result = domain
        .run_think_loop(params)
        .await
        .expect("轮首兜底取消必须走 Cancelled，不得做成普通 Err");

    assert!(
        matches!(
            result,
            ThinkLoopResult::Cancelled {
                total_rounds: 0,
                ..
            }
        ),
        "轮首兜底：已取消 → Cancelled（本轮尚未开始，total_rounds=0），实际: {result:?}"
    );
    assert_eq!(
        dal.think_calls.load(Ordering::SeqCst),
        0,
        "轮首取消兜底生效时不得发出任何 LLM 调用"
    );
}

/// 小脑 await 点取消：强度判定（小脑 decide）挂起时广播 cancel → 立即 Cancelled，
/// 不再等小脑决策模型返回。
#[sqlx::test]
async fn cancel_wins_cerebellum_await_returns_cancelled(pool: sqlx::SqlitePool) {
    use crate::models::brain::Brain;
    use crate::models::cortex_types::ChatMessage;
    use crate::models::model_provider::ModelProvider;
    use crate::pkg::agent_runtime_state::AgentThinkRuntime;
    use crate::pkg::policy::DecisionRequest;
    use crate::service::dal::brain::{BrainDal, DecisionOutcome};
    use crate::service::domain::runtime::types::ThinkLoopParams;
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// decide() 进入后先通知、再永久挂起：只有取消竞争能把它唤醒回来
    struct HangingDecideDal {
        decide_calls: AtomicUsize,
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl BrainDal for HangingDecideDal {
        async fn wake_brain(
            &self,
            _ctx: crate::pkg::RequestContext,
            _agent: &crate::models::agent::AgentPo,
            _memories: Vec<crate::models::memory::Memory>,
        ) -> common::error::Result<Brain> {
            unimplemented!("cancel test: wake_brain not needed")
        }
        async fn test_connection(
            &self,
            _ctx: crate::pkg::RequestContext,
            _provider: &ModelProvider,
            _prompt: &str,
        ) -> common::error::Result<String> {
            unimplemented!("cancel test: test_connection not needed")
        }
        async fn think(
            &self,
            _ctx: crate::pkg::RequestContext,
            _brain: &Brain,
            _messages: &[ChatMessage],
            _tools: &[crate::models::cortex_types::ToolDescriptor],
            _options: &crate::models::cortex_types::ModelCallOptions,
        ) -> common::error::Result<crate::models::cortex_types::ThinkResult> {
            unimplemented!("cancel test: think not needed（取消应发生在小脑 await）")
        }
        async fn decide(
            &self,
            _ctx: crate::pkg::RequestContext,
            _brain: &Brain,
            _requests: Vec<DecisionRequest>,
        ) -> DecisionOutcome {
            self.decide_calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            // 永不返回：若取消没把它打断，外层 timeout 会判红
            std::future::pending::<()>().await;
            unreachable!("pending 永不返回")
        }
        async fn embed_entity(
            &self,
            _ctx: crate::pkg::RequestContext,
            _entity: &dyn crate::models::vector::Vectorizable,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
        async fn embed_text_for_search(
            &self,
            _ctx: crate::pkg::RequestContext,
            _text: &str,
        ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
            Ok(None)
        }
    }

    let ctx = init_cancel_test_env(pool).await;
    let agent_id = format!("agent-cancel-cerebellum-{}", uuid::Uuid::now_v7());
    let mut agent = make_cancel_test_agent(&agent_id);
    // 装小脑：Reflex 场景（无槽、非 Awaken）才会走到 `thinking_strength::select` 的
    // 小脑 decide await 点；配额默认 unlimited（try_acquire 恒真）。
    {
        let brain = agent.brain.as_mut().expect("agent.brain 已装配");
        brain.cerebellum = Some(crate::models::model_provider::ModelProviderPo::new(
            "Jev Cerebellum".to_string(),
            common::enums::ProviderType::Jev,
            common::enums::ModelCapability::Decision,
            "jev-latest".to_string(),
            "test-key".to_string(),
            None,
            None,
            "test".to_string(),
        ));
    }

    let dal = Arc::new(HangingDecideDal {
        decide_calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
    });
    let domain = RuntimeDomainImpl::new(dal.clone());

    let think_runtime = Arc::new(AgentThinkRuntime::new(
        agent_id.clone(),
        "trace-cancel-cerebellum".to_string(),
    ));
    let messages = vec![ChatMessage::system("sys"), ChatMessage::user("hi")];
    let tools: Vec<crate::models::cortex_types::ToolDescriptor> = Vec::new();
    let params = ThinkLoopParams::new(
        ctx.clone(),
        &agent,
        ThinkingScene::Reflex,
        "trace-cancel-cerebellum",
        messages,
        &tools,
    )
    .with_rounds(5, 0)
    .with_monitoring(&think_runtime)
    .with_silent(true)
    .with_brain_dal(dal.clone());

    let canceller = {
        let rt = think_runtime.clone();
        let entered = dal.entered.clone();
        tokio::spawn(async move {
            entered.notified().await; // 等小脑 decide 真的发出去
            rt.cancel();
        })
    };

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        domain.run_think_loop(params),
    )
    .await
    .expect("取消应在小脑 await 点立即生效，不得等挂起的 decide 返回")
    .expect("取消必须走 ThinkLoopResult::Cancelled，不得做成普通 Err");
    canceller.await.expect("canceller task");

    assert!(
        matches!(
            result,
            ThinkLoopResult::Cancelled {
                total_rounds: 0,
                ..
            }
        ),
        "取消赢在小脑 await → Cancelled 且 total_rounds=已开始轮次数(0)，实际: {result:?}"
    );
    assert_eq!(
        dal.decide_calls.load(Ordering::SeqCst),
        1,
        "取消发生在小脑 decide 挂起期间"
    );
}
// ══════ T2 dispatch 取消：工具 await 的取消竞争（不 kill 进程） ══════

/// dispatch 的取消竞争：工具的 `call()` 挂起时广播 cancel → 立即返回
/// `ThinkLoopResult::Cancelled`（不等工具返回），并且：
/// - **不 kill 进程**：registry 条目仍 Running，shell_status / shell_kill 可用；
/// - 本轮剩余工具不再发起（第二个工具 call 计数为 0）；
/// - in-flight 行动槽保留（consolidate 的取消提示消息据此拼文案：工具名 / 已跑时长 / PID / log 路径）。
#[cfg(unix)]
#[sqlx::test]
async fn cancel_wins_tool_await_keeps_in_flight_slot_and_process(pool: sqlx::SqlitePool) {
    use crate::models::brain::Brain;
    use crate::models::cortex_types::{
        ChatMessage, ModelCallOptions, ThinkResult, ToolCallRequest, ToolDescriptor,
    };
    use crate::models::model_provider::ModelProvider;
    use crate::models::tool::{CoreTool, Tool, ToolPo};
    use crate::pkg::agent_runtime_state::AgentThinkRuntime;
    use crate::pkg::request_context::RequestContext;
    use crate::pkg::tool_registry::{BuiltinToolFactory, get_registry};
    use crate::service::dal::brain::BrainDal;
    use crate::service::domain::runtime::types::ThinkLoopParams;
    use async_trait::async_trait;
    use common::enums::{CallerType, ToolProtocol};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 脚本化测试工具：`hang = true` → 进入 `call()` 先通知、再永久挂起
    /// （只有取消竞争能把它唤醒回来）；`hang = false` → 立即返回（用于
    /// 「取消后本轮剩余工具不再发起」的计数断言）。
    #[derive(Clone)]
    struct ScriptTool {
        po: ToolPo,
        hang: bool,
        calls: Arc<AtomicUsize>,
        entered: Option<Arc<tokio::sync::Notify>>,
    }

    #[async_trait]
    impl CoreTool for ScriptTool {
        fn po(&self) -> &ToolPo {
            &self.po
        }
        async fn call(
            &self,
            _ctx: RequestContext,
            _args: serde_json::Value,
        ) -> common::error::Result<serde_json::Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hang {
                if let Some(entered) = &self.entered {
                    entered.notify_one();
                }
                // 永不返回：若取消没把它打断，外层 timeout 会判红
                std::future::pending::<()>().await;
                unreachable!("pending 永不返回")
            }
            Ok(serde_json::Value::Null)
        }
    }

    #[derive(Clone)]
    struct ScriptToolFactory {
        po: ToolPo,
        hang: bool,
        calls: Arc<AtomicUsize>,
        entered: Option<Arc<tokio::sync::Notify>>,
    }

    impl BuiltinToolFactory for ScriptToolFactory {
        fn create_po(&self) -> ToolPo {
            self.po.clone()
        }
        fn create(&self, po: ToolPo) -> Box<dyn CoreTool> {
            Box::new(ScriptTool {
                po,
                hang: self.hang,
                calls: self.calls.clone(),
                entered: self.entered.clone(),
            })
        }
    }

    /// 首轮就回 ToolCall（两个工具：第一个挂起、第二个永不到达）的 BrainDal
    struct ToolCallThinkDal {
        think_calls: AtomicUsize,
        tool_calls: Vec<ToolCallRequest>,
    }

    #[async_trait]
    impl BrainDal for ToolCallThinkDal {
        async fn wake_brain(
            &self,
            _ctx: RequestContext,
            _agent: &crate::models::agent::AgentPo,
            _memories: Vec<crate::models::memory::Memory>,
        ) -> common::error::Result<Brain> {
            unimplemented!("cancel test: wake_brain not needed")
        }
        async fn test_connection(
            &self,
            _ctx: RequestContext,
            _provider: &ModelProvider,
            _prompt: &str,
        ) -> common::error::Result<String> {
            unimplemented!("cancel test: test_connection not needed")
        }
        async fn think(
            &self,
            _ctx: RequestContext,
            _brain: &Brain,
            _messages: &[ChatMessage],
            _tools: &[ToolDescriptor],
            _options: &ModelCallOptions,
        ) -> common::error::Result<ThinkResult> {
            self.think_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ThinkResult::ToolCall {
                content: None,
                tool_calls: self.tool_calls.clone(),
                usage: Default::default(),
                reasoning_items: Vec::new(),
            })
        }
        async fn decide(
            &self,
            _ctx: RequestContext,
            _brain: &Brain,
            _requests: Vec<crate::pkg::policy::DecisionRequest>,
        ) -> crate::service::dal::brain::DecisionOutcome {
            unimplemented!("cancel test: decide not needed")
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

    let ctx = init_cancel_test_env(pool).await;
    let agent_id = format!("agent-cancel-tool-{}", uuid::Uuid::now_v7());
    let mut agent = make_cancel_test_agent(&agent_id);

    let suffix = uuid::Uuid::now_v7();
    let hang_tool_id = format!("cancel_dispatch_hang_{suffix}");
    let after_tool_id = format!("cancel_dispatch_after_{suffix}");
    let wire_hang = common::llm_schema::to_wire_tool_name(&hang_tool_id);

    let hang_calls = Arc::new(AtomicUsize::new(0));
    let after_calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());

    let hang_po = ToolPo::new(
        hang_tool_id.clone(),
        "cancel_dispatch_hang".to_string(),
        "hangs on call".to_string(),
        ToolProtocol::Builtin,
        serde_json::Value::Null,
        None,
        vec![],
        Some("test-user".to_string()),
    );
    let after_po = ToolPo::new(
        after_tool_id.clone(),
        "cancel_dispatch_after".to_string(),
        "must not be called after cancel".to_string(),
        ToolProtocol::Builtin,
        serde_json::Value::Null,
        None,
        vec![],
        Some("test-user".to_string()),
    );
    get_registry().register_builtin_factory(Box::new(ScriptToolFactory {
        po: hang_po.clone(),
        hang: true,
        calls: hang_calls.clone(),
        entered: Some(entered.clone()),
    }));
    get_registry().register_builtin_factory(Box::new(ScriptToolFactory {
        po: after_po.clone(),
        hang: false,
        calls: after_calls.clone(),
        entered: None,
    }));
    agent.set_tools(vec![
        Tool {
            po: hang_po.clone(),
            our_tool: Box::new(ScriptTool {
                po: hang_po.clone(),
                hang: true,
                calls: hang_calls.clone(),
                entered: Some(entered.clone()),
            }),
            search_match: None,
            stats: None,
        },
        Tool {
            po: after_po.clone(),
            our_tool: Box::new(ScriptTool {
                po: after_po.clone(),
                hang: false,
                calls: after_calls.clone(),
                entered: None,
            }),
            search_match: None,
            stats: None,
        },
    ]);

    let dal = Arc::new(ToolCallThinkDal {
        think_calls: AtomicUsize::new(0),
        tool_calls: vec![
            ToolCallRequest {
                id: "model_call_1".to_string(),
                name: wire_hang.clone(),
                arguments: serde_json::json!({"command": "sleep 300"}),
            },
            ToolCallRequest {
                id: "model_call_2".to_string(),
                name: common::llm_schema::to_wire_tool_name(&after_tool_id),
                arguments: serde_json::json!({}),
            },
        ],
    });
    let domain = RuntimeDomainImpl::new(dal.clone());

    // Agent 身份 ctx：process registry 的 agent_id / shell_status / shell_kill 的 scope 校验都靠它
    let ctx = ctx
        .to_builder()
        .caller_type(CallerType::Agent)
        .agent_id(&agent_id)
        .build();

    let think_runtime = Arc::new(AgentThinkRuntime::new(
        agent_id.clone(),
        "trace-cancel-tool".to_string(),
    ));
    let messages = vec![ChatMessage::system("sys"), ChatMessage::user("hi")];
    let descriptors: Vec<ToolDescriptor> = Vec::new();
    let params = ThinkLoopParams::new(
        ctx.clone(),
        &agent,
        ThinkingScene::Awaken,
        "trace-cancel-tool",
        messages,
        &descriptors,
    )
    .with_rounds(5, 0)
    .with_monitoring(&think_runtime)
    .with_silent(true)
    .with_brain_dal(dal.clone());

    let canceller = {
        let rt = think_runtime.clone();
        let entered = entered.clone();
        tokio::spawn(async move {
            entered.notified().await; // 等工具 call 真的进入
            rt.cancel();
        })
    };

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        domain.run_think_loop(params),
    )
    .await
    .expect("取消应在工具 await 点立即生效，不得等挂起的工具返回")
    .expect("取消必须走 ThinkLoopResult::Cancelled，不得做成普通 Err");
    canceller.await.expect("canceller task");

    assert!(
        matches!(
            result,
            ThinkLoopResult::Cancelled {
                total_rounds: 1,
                ..
            }
        ),
        "取消赢在工具 await → Cancelled 且 total_rounds=已开始轮次数(1)，实际: {result:?}"
    );
    assert_eq!(
        hang_calls.load(Ordering::SeqCst),
        1,
        "取消前工具已进入 call 一次"
    );
    assert_eq!(
        after_calls.load(Ordering::SeqCst),
        0,
        "取消后本轮剩余工具不得再发起（不再产生新的工具副作用）"
    );
    assert_eq!(
        dal.think_calls.load(Ordering::SeqCst),
        1,
        "取消后不得再开下一轮 LLM 调用"
    );

    let action = think_runtime
        .in_flight()
        .expect("取消时 in-flight 行动槽不得被清（consolidate 的取消提示消息要读它）");
    assert_eq!(
        action.tool_name, wire_hang,
        "槽里工具名 = 模型回传的 wire name"
    );
    assert!(
        action.args_preview.contains("sleep 300"),
        "入参摘要：{}",
        action.args_preview
    );

    // ── 取消后：进程仍 Running（没 kill），shell_status / shell_kill 可用 ──
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep 30");
    let pid = child.id();
    let log_path = format!("/tmp/ai_orz_cancel_dispatch_{pid}.log");
    crate::pkg::process::registry().register(crate::pkg::process::ProcessEntry {
        pid,
        tool_id: "shell_exec".to_string(),
        call_id: action.call_id.clone(),
        agent_id: Some(agent_id.clone()),
        project_id: None,
        task_id: None,
        command: "sleep 300".to_string(),
        working_dir: "/tmp".to_string(),
        log_path: log_path.clone(),
        background: false,
        started_at: common::constants::utils::current_timestamp_ms() as u64,
        status: crate::pkg::process::ProcessStatus::Running,
        exit_code: None,
        finished_at: None,
    });
    assert_eq!(
        crate::pkg::process::registry()
            .get(pid)
            .expect("取消后进程条目仍在 registry")
            .status,
        crate::pkg::process::ProcessStatus::Running,
        "取消不 kill 进程：registry 条目仍 Running"
    );

    // 取消提示消息（consolidate 的 send_cancel_notice 走同一入口）：
    // 有 in-flight 形态 → 工具名 / 已跑时长 / PID / log 路径俱全
    let notice = crate::service::domain::runtime::cancel_notice::notice_from_runtime(
        &think_runtime,
        1,
        common::constants::utils::current_timestamp_ms() as u64,
    );
    assert!(notice.contains(&wire_hang), "提示含工具名: {notice}");
    assert!(notice.contains("已运行"), "提示含已跑时长: {notice}");
    assert!(notice.contains(&pid.to_string()), "提示含 PID: {notice}");
    assert!(notice.contains(&log_path), "提示含 log 路径: {notice}");
    assert!(notice.contains("shell_kill"), "提示给处理方式: {notice}");

    // shell_status（process_status 会 refresh 探活）：真实存活子进程 → 仍 Running
    let system_domain = crate::service::domain::system::new_for_test();
    let detail = system_domain
        .process_manager()
        .process_status(ctx.clone(), pid, Some(5))
        .expect("shell_status: 取消后进程仍可查询");
    assert_eq!(
        detail.entry.status,
        crate::pkg::process::ProcessStatus::Running
    );

    // shell_kill 可用
    let killed = system_domain
        .process_manager()
        .kill_process(ctx.clone(), pid)
        .expect("shell_kill: 取消后进程仍可终止");
    assert!(killed, "杀死存活子进程应返回 true");
    let _ = child.wait();

    crate::pkg::process::registry().remove(pid);
}
