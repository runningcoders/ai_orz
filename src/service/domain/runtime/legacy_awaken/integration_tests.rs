//! `legacy_awaken` 的集成测试：**真实装配 + 真实收尾**，只替换 LLM 触碰点
//!
//! 与 `tests.rs` 的分工：
//!
//! | 文件 | 测什么 |
//! |------|--------|
//! | `tests.rs` | 图**长什么样**：拓扑、预算、Signal ↔ 边的双向一致 |
//! | 本文件 | 图**跑起来怎样**：真 `ContextProvider` 装配 + 真 `Consolidate` 收尾 |
//!
//! ⚠️⚠️ LLM 触碰点一律走 `ScriptedBackend`（见 `backend.rs`），**绝不裸调 `domain`**。
//! 红线：集成测试报 `connect error ... api.openai.com` 默认当真 bug —— 若这里
//! 直接调 `run_think_loop`，测试是否通过就取决于本机能不能连上 OpenAI，
//! 那就是把「模型可用」当成了「链路正确」，是典型的假绿。
//!
//! 编排层之所以要 `backend` 这个缝，价值正在于此：**用退出信号驱动流转**，
//! 而不是靠构造特定的 LLM 响应去「诱使」链路走到某个分支。
//!
//! ⚠️ 蓝图已扩成完整思考图（entry=`intent`）：intent / retrieve / discover
//! 均已是真正实现——intent 降级为空意图时 retrieve 短路，discover 产出
//! 新词时回 retrieve 再检索，无新词时走 force_compact 压缩退出。

use super::backend::{CompactInput, DiscoverInput, IntentInput, ThinkBackend, ThinkInput};
use super::blueprint::{declared_loops, derived_max_activations};
use super::context::{AwakenDeps, RetrievalPack, build_deps_with_backend, read_bus};
use super::nodes::{
    EXIT_CANCELLED, EXIT_CLARIFY, EXIT_DIRECT, EXIT_FINAL, EXIT_MAX_ROUNDS, NODE_CONSOLIDATE,
};
use super::runner::run_legacy_awaken;
use crate::models::agent::{Agent, AgentPo, AgentRuntimeConfig};
use crate::models::brain::Brain;
use crate::models::cortex_types::ChatMessage;
use crate::models::file::FileMeta;
use crate::models::memory::MemoryTrace;
use crate::models::message::Message;
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::policy::decision::{DecisionAnswers, DecisionRequest, DecisionValue};
use crate::pkg::think_path::{ContextKey, LoadDepth, NodeSignal, ThinkBus, ThinkNode};
use crate::service::dal::brain::{BrainDal, DecisionOutcome};
use crate::service::domain::runtime::compaction::CompactOutcome;
use crate::service::domain::runtime::inbox_intent_shift::QUESTION_ID;
use crate::service::domain::runtime::intent_analyze::IntentOutcome;
use crate::service::domain::runtime::types::{IntentAnalysis, ThinkLoopResult, ThinkingOptions};
use async_trait::async_trait;
use common::api::cerebellum::CerebellumUsage;
use common::enums::{AgentStatus, MessageRole, MessageType, ModelCapability, ProviderType};
use common::error::{Result, err};
use sqlx::SqlitePool;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ==================== 脚本化的 LLM 后端 ====================

/// 按队列返回预设结果；队列耗尽视为**测试写错**（而不是链路的错）
///
/// ⚠️ `Debug` 是手写而非 derive：`CompactOutcome` 没实现 `Debug`，
/// 而 `ThinkBackend: Debug` 是这个 trait 的硬要求（诊断用）。
struct ScriptedBackend {
    thinks: Mutex<VecDeque<ThinkLoopResult>>,
    compacts: Mutex<VecDeque<CompactOutcome>>,
    discovers: Mutex<VecDeque<String>>,
    intents: Mutex<VecDeque<IntentAnalysis>>,
    /// analyze_intent 直接报错（意图降级路径）；队列与它互斥使用
    fail_intent: AtomicBool,
    /// analyze_intent 返回「取消」（T5：取消不是失败，不降级）；与队列互斥使用
    cancelled_intent: AtomicBool,
    /// 每次 think() 收到的 (max_rounds, start_round)：锁「周期满额重启」口径
    pub think_round_inputs: Mutex<Vec<(usize, usize)>>,
    pub think_calls: AtomicUsize,
    pub compact_calls: AtomicUsize,
    pub discover_calls: AtomicUsize,
    pub intent_calls: AtomicUsize,
}

impl std::fmt::Debug for ScriptedBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedBackend")
            .field(
                "thinks_left",
                &self.thinks.lock().map(|q| q.len()).unwrap_or(0),
            )
            .field(
                "compacts_left",
                &self.compacts.lock().map(|q| q.len()).unwrap_or(0),
            )
            .field(
                "discovers_left",
                &self.discovers.lock().map(|q| q.len()).unwrap_or(0),
            )
            .field(
                "intents_left",
                &self.intents.lock().map(|q| q.len()).unwrap_or(0),
            )
            .field("fail_intent", &self.fail_intent.load(Ordering::SeqCst))
            .field("think_calls", &self.think_calls.load(Ordering::SeqCst))
            .field("compact_calls", &self.compact_calls.load(Ordering::SeqCst))
            .field(
                "discover_calls",
                &self.discover_calls.load(Ordering::SeqCst),
            )
            .field("intent_calls", &self.intent_calls.load(Ordering::SeqCst))
            .finish()
    }
}

impl ScriptedBackend {
    fn new(thinks: Vec<ThinkLoopResult>) -> Arc<Self> {
        Arc::new(Self {
            thinks: Mutex::new(thinks.into()),
            compacts: Mutex::new(VecDeque::new()),
            discovers: Mutex::new(VecDeque::new()),
            intents: Mutex::new(VecDeque::new()),
            fail_intent: AtomicBool::new(false),
            cancelled_intent: AtomicBool::new(false),
            think_round_inputs: Mutex::new(Vec::new()),
            think_calls: AtomicUsize::new(0),
            compact_calls: AtomicUsize::new(0),
            discover_calls: AtomicUsize::new(0),
            intent_calls: AtomicUsize::new(0),
        })
    }

    fn with_compacts(self: Arc<Self>, outcomes: Vec<CompactOutcome>) -> Arc<Self> {
        if let Ok(mut q) = self.compacts.lock() {
            *q = outcomes.into();
        }
        self
    }

    fn with_discovers(self: Arc<Self>, texts: Vec<String>) -> Arc<Self> {
        if let Ok(mut q) = self.discovers.lock() {
            *q = texts.into();
        }
        self
    }

    /// 编排 analyze_intent 的返回序列（真意图：带 key_terms，retrieve 会真正查库）
    fn with_intents(self: Arc<Self>, analyses: Vec<IntentAnalysis>) -> Arc<Self> {
        if let Ok(mut q) = self.intents.lock() {
            *q = analyses.into();
        }
        self
    }

    /// 让 analyze_intent 报错：意图降级路径（intent 节点写空意图继续走）
    fn with_failing_intent(self: Arc<Self>) -> Arc<Self> {
        self.fail_intent.store(true, Ordering::SeqCst);
        self
    }

    /// 让 analyze_intent 返回「取消」（T5：取消不是失败，不降级、走取消出口）
    fn with_cancelled_intent(self: Arc<Self>) -> Arc<Self> {
        self.cancelled_intent.store(true, Ordering::SeqCst);
        self
    }
}

#[async_trait]
impl ThinkBackend for ScriptedBackend {
    async fn think(&self, _deps: &AwakenDeps, input: ThinkInput) -> Result<ThinkLoopResult> {
        self.think_calls.fetch_add(1, Ordering::SeqCst);
        // 记录轮次口径：P2 回归锁靠它断言「每个周期满额重启」
        match self.think_round_inputs.lock() {
            Ok(mut q) => q.push((input.max_rounds, input.start_round)),
            Err(poisoned) => poisoned
                .into_inner()
                .push((input.max_rounds, input.start_round)),
        }
        let front = self
            .thinks
            .lock()
            .map(|mut q| q.pop_front())
            .unwrap_or_else(|poisoned| poisoned.into_inner().pop_front());
        front.ok_or_else(|| {
            err!(
                Internal,
                "scripted backend exhausted: think() was called more times than scripted"
            )
        })
    }

    async fn compact(&self, _deps: &AwakenDeps, _input: CompactInput) -> Result<CompactOutcome> {
        self.compact_calls.fetch_add(1, Ordering::SeqCst);
        let front = self
            .compacts
            .lock()
            .map(|mut q| q.pop_front())
            .unwrap_or_else(|poisoned| poisoned.into_inner().pop_front());
        front.ok_or_else(|| {
            err!(
                Internal,
                "scripted backend exhausted: compact() was called more times than scripted"
            )
        })
    }

    async fn analyze_intent(
        &self,
        _deps: &AwakenDeps,
        _input: IntentInput,
    ) -> Result<IntentOutcome> {
        self.intent_calls.fetch_add(1, Ordering::SeqCst);
        // 意图降级路径：Err 由 intent 节点兜成空意图继续走
        if self.fail_intent.load(Ordering::SeqCst) {
            return Err(err!(Internal, "scripted intent failure"));
        }
        // 取消路径（T5）：不是 Err，走 IntentOutcome::Cancelled → intent_node 取消出口
        if self.cancelled_intent.load(Ordering::SeqCst) {
            return Ok(IntentOutcome::Cancelled { total_rounds: 0 });
        }
        // 队列空 → 默认空意图（key_terms 为空 → retrieve 短路），照既有用例口径；
        // 需要真意图（retrieve 真正查库）的用例用 with_intents 编排
        let front = self
            .intents
            .lock()
            .map(|mut q| q.pop_front())
            .unwrap_or_else(|poisoned| poisoned.into_inner().pop_front());
        Ok(IntentOutcome::Analysis(front.unwrap_or_default()))
    }

    async fn discover(&self, _deps: &AwakenDeps, _input: DiscoverInput) -> Result<String> {
        // 与 thinks/compacts 同口径：队列耗尽 = 测试写错（discover 被调用了
        // 却没编排返回值），而不是链路的错
        self.discover_calls.fetch_add(1, Ordering::SeqCst);
        let front = self
            .discovers
            .lock()
            .map(|mut q| q.pop_front())
            .unwrap_or_else(|poisoned| poisoned.into_inner().pop_front());
        front.ok_or_else(|| {
            err!(
                Internal,
                "scripted backend exhausted: discover() was called more times than scripted"
            )
        })
    }
}

// ==================== fixture ====================

fn init_env(pool: SqlitePool) -> crate::pkg::request_context::RequestContext {
    let _ = crate::config::init();
    // ⚠️ 用全量初始化而不是逐个补：漏掉任一个单例都会在链路深处
    // panic（`unwrap on None`），而报错位置看起来跟缺席的那个毫无关系。
    crate::service::dao::init_all();
    crate::service::dal::init_all();

    // `ToolCallLogger::get()` 未初始化会 panic，而它的 init 走 OnceCell、
    // 只认第一次 —— 用临时目录，避免真实数据目录被写脏。
    crate::pkg::tool_tracing::logger::ToolCallLogger::init(
        std::env::temp_dir().join("ai_orz_legacy_awaken_it"),
    );

    // ⚠️ 顺序不能变：`user::init()` 依赖 dao 已就绪，而 domain 内部取的
    // 是 user DAL 单例 —— 漏了这一步会在真实链路里 panic（unwrap on None）。
    crate::service::dal::user::init();

    crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
}

/// 本次用例专属的 domain 实例
///
/// ⚠️ 不能用全局单例：`AwakenDeps.domain` 必须绑在这个用例的 DB 池上，
/// 而 `sqlx::test` 每例一个池、且用例之间**共享同一个进程**——单例一旦被
/// 第一个用例 set 住，后面的用例就会拿着前任的连接跑（`RUNTIME_DOMAIN` 是
/// OnceLock，`set` 第二次必然失败）。
fn test_domain() -> std::sync::Arc<crate::service::domain::runtime::RuntimeDomainImpl> {
    // `RuntimeDomainImpl` 其余依赖（tool / user / lark）在内部取全局单例，
    // 所以 `dal::init_all()` 必须先跑完。
    std::sync::Arc::new(crate::service::domain::runtime::RuntimeDomainImpl::new(
        crate::service::dal::brain::dal(),
    ))
}

fn make_agent(agent_id: &str) -> Agent {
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
        AgentRuntimeConfig::default(),
        provider,
        vec![],
    ));
    agent
}

fn make_message(content: &str) -> Message {
    Message::new_with_context(
        uuid::Uuid::now_v7().to_string(),
        None,
        None,
        "test-user".to_string(),
        "test-agent".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "test-user".to_string(),
    )
}

/// 组装一次链路的运行依赖（`drive` 与节点级用例共用同一装配口径）
///
/// `shadow=true` 保证不落库、不发通知；后端由调用方注入（脚本/失败后端）。
fn make_deps(
    ctx: crate::pkg::request_context::RequestContext,
    backend: Arc<dyn ThinkBackend>,
) -> Arc<AwakenDeps> {
    make_deps_with_options(ctx, backend, ThinkingOptions::new())
}

/// 同 [`make_deps`]，但可指定思考选项（用于把唤醒预算配小）
fn make_deps_with_options(
    ctx: crate::pkg::request_context::RequestContext,
    backend: Arc<dyn ThinkBackend>,
    options: ThinkingOptions,
) -> Arc<AwakenDeps> {
    make_deps_with_options_and_shadow(ctx, backend, options, true)
}

/// 同 [`make_deps_with_options`]，但可指定影子开关（TurnArchive 只在非影子路径 spawn）
fn make_deps_with_options_and_shadow(
    ctx: crate::pkg::request_context::RequestContext,
    backend: Arc<dyn ThinkBackend>,
    options: ThinkingOptions,
    shadow: bool,
) -> Arc<AwakenDeps> {
    let agent = make_agent(&format!("agent-{}", uuid::Uuid::now_v7()));
    let trace = MemoryTrace::new(
        agent.po.id.clone(),
        String::new(),
        "test-user".to_string(),
        String::new(),
        common::enums::MemoryRole::Assistant,
        String::new(),
        None,
    );
    let input = super::context::AwakenInput {
        domain: test_domain(),
        ctx,
        agent,
        message: make_message("帮我看下这个任务"),
        options,
        trace,
        shadow,
    };
    build_deps_with_backend(backend, input)
}

/// 组装一条链路并跑完
async fn drive(
    ctx: crate::pkg::request_context::RequestContext,
    backend: Arc<ScriptedBackend>,
) -> super::runner::LegacyAwakenOutcome {
    let deps = make_deps(ctx, backend);
    run_legacy_awaken(deps)
        .await
        .expect("legacy_awaken should complete")
}

fn user_msg() -> Vec<ChatMessage> {
    Vec::new()
}

fn final_result(content: &str) -> ThinkLoopResult {
    ThinkLoopResult::Final {
        content: content.to_string(),
        messages: user_msg(),
        // 脚本后端不经过真实思考循环：按「跑完 1 轮就 Final」记账，
        // 与真实链路「rounds_used = 绝对轮次」的口径一致。
        rounds_used: 1,
    }
}

fn compact_outcome(summary: &str, final_text: &str) -> CompactOutcome {
    CompactOutcome {
        final_text: final_text.to_string(),
        compacted_summary: Some(summary.to_string()),
        compacted_memory_id: Some(format!("mem-{}", uuid::Uuid::now_v7())),
    }
}

// ==================== 四个退出路径 ====================

/// 主路径：`final` —— 每个思考路径最终都该落到这里
#[sqlx::test]
async fn final_answer_walks_prepare_deliberate_consolidate(pool: SqlitePool) {
    let ctx = init_env(pool);
    let outcome = drive(ctx, ScriptedBackend::new(vec![final_result("done")])).await;

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(outcome.raw_output, "done");
    // intent / poll_front / retrieve / prepare / deliberate / poll_exit / consolidate
    assert_eq!(outcome.steps, 7);
}

/// 溢出回环：`overflow` → 压缩 → **重装配** → 再思考 → 完成
///
/// 这条才是新引擎相对老 `match` 的核心提升：回环是图上一条边，
/// 且 `prepare#2` / `deliberate#2` 在轨迹里是**可区分的两次出现**。
#[sqlx::test]
async fn overflow_loops_back_and_rethinks(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![
        ThinkLoopResult::ContextOverflow {
            messages: user_msg(),
            input_tokens: 100,
            rounds_used: 2,
        },
        final_result("recovered"),
    ])
    .with_compacts(vec![compact_outcome("上一轮摘要", "")]);

    let outcome = drive(ctx, backend).await;

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>compact#1>prepare#2>deliberate#2>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(outcome.raw_output, "recovered");
}

/// 轮次耗尽：`max_rounds` → `discover`（无新词）→ `force_compact` → 收尾
#[sqlx::test]
async fn max_rounds_exits_via_force_compact(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![ThinkLoopResult::MaxRoundsExceeded {
        messages: user_msg(),
        total_rounds: 10,
    }])
    // discover 真实现会调后端：canned「无新发现」JSON → 走 force_compact
    .with_discovers(vec![
        r#"{"new_key_terms":[],"prior_thinking_summary":""}"#.to_string(),
    ]);

    let outcome = drive(ctx, backend).await;

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>discover#1>force_compact#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_MAX_ROUNDS);
    // ForceCompact 的产物就是给用户的回复
    assert!(
        outcome.raw_output.contains("思考轮次耗尽"),
        "unexpected reply: {}",
        outcome.raw_output
    );
}

// ==================== 新拓扑全链路 ====================

/// happy path（真意图版）：intent 带 key_terms，但默认 retrieve 不再机械查库
///
/// 与 `final_answer_walks_prepare_deliberate_consolidate`（空意图、retrieve 短路）
/// 互补：两条都锁「默认路径无 discover 新词 → retrieve 空词短路、不进 visited」。
/// 真正的补查由 `discovery_loop_retrieves_again` 覆盖。
#[sqlx::test]
async fn happy_path_runs_intent_retrieve_deliberate(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend =
        ScriptedBackend::new(vec![final_result("done")]).with_intents(vec![IntentAnalysis {
            key_terms: vec!["测试".to_string()],
            summary: "用户要测试".to_string(),
            ..Default::default()
        }]);

    // 手动装配（不走 drive）：跑完还要检查 run 级检索状态的 visited 记账
    let deps = make_deps(ctx, backend.clone());
    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("happy path must complete");

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(outcome.raw_output, "done");
    assert_eq!(backend.intent_calls.load(Ordering::SeqCst), 1);
    // 默认路径不再按 key_terms 机械检索：visited 为空，retrieve 空词短路
    let queried = deps.runtime.queried_terms();
    assert!(queried.is_empty());
    assert_eq!(deps.runtime.retrieve_search_count(), 0);
}

/// 思考中收到同发送者的新消息：`poll_front` 收集并吸收
///
/// 本例 Agent 未配小脑 ⇒ 意图二选一判据降级为 `supplement`，新消息尾插进当前
/// Prompt（不回 intent）。护栏意义：新输入必须被当前唤醒吸收（而不是并发开
/// 第二次唤醒），成功后 `injected_ids` 回传消费者批量置 `Processed`。
/// `reinterpret` → 回 intent 的分支由 `inbox_intent_shift` 单测覆盖。
#[sqlx::test]
async fn poll_front_absorbs_same_sender_and_appends_without_cerebellum(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![final_result("done")]).with_intents(vec![
        IntentAnalysis {
            key_terms: vec!["第一问".to_string()],
            summary: "用户第一问".to_string(),
            ..Default::default()
        },
        IntentAnalysis {
            key_terms: vec!["第一问".to_string(), "第二问".to_string()],
            summary: "用户补充第二问".to_string(),
            ..Default::default()
        },
    ]);

    let deps = make_deps(ctx.clone(), backend.clone());
    // 锚点之后插入一条同发送者 / 同上下文的 Pending 消息
    let mut injected = make_message("我再补充一个问题");
    injected.po.to_id = deps.agent.po.id.clone();
    injected.po.created_at = deps.message.po.created_at + 1;
    // v2：无 project/task 时「同上下文」= 同链（锚点 root 缺省 ⇒ 以锚点为链根）
    injected.po.root_id = Some(deps.message.po.id.clone());
    crate::service::dal::message::dal()
        .save_message(ctx, &injected)
        .await
        .expect("injected message should save");

    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("poll_front absorb must complete");

    // 无小脑 ⇒ supplement 尾插，不回 intent（只有一次首轮意图识别）
    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.injected_ids, vec![injected.po.id.clone()]);
    assert_eq!(
        backend.intent_calls.load(Ordering::SeqCst),
        1,
        "无小脑时新输入尾插追加，不触发意图重识别"
    );
}

/// 直答落地前收到补充（无小脑）：`poll_exit` 走 supplement 尾插 + rethink，
/// 重装配后产出新回答，旧直答不再被发出
///
/// 护栏意义：直答路径在总线上留了 `Artifacts`；重装配路径一旦没重写产物，
/// 就会把已作废的直答原样发给用户。reinterpret 回退分支由
/// `poll_exit_reinterpret_rewinds_even_after_retrieve` 覆盖。
#[sqlx::test]
async fn poll_exit_supplements_direct_and_drops_stale_answer_without_brain(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![final_result("补充后的完整回答")]).with_intents(vec![
        IntentAnalysis {
            intent_type: "Chat".to_string(),
            direct_answer: "旧的直答".to_string(),
            summary: "用户打招呼".to_string(),
            ..Default::default()
        },
        IntentAnalysis {
            key_terms: vec!["补充".to_string()],
            summary: "用户补充后重新理解".to_string(),
            ..Default::default()
        },
    ]);

    let deps = make_deps(ctx.clone(), backend.clone());
    let mut injected = make_message("补充：请再展开讲讲");
    injected.po.to_id = deps.agent.po.id.clone();
    injected.po.created_at = deps.message.po.created_at + 1;
    // v2：无 project/task 时「同上下文」= 同链（锚点 root 缺省 ⇒ 以锚点为链根）
    injected.po.root_id = Some(deps.message.po.id.clone());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &injected)
        .await
        .expect("injected message should save");

    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("poll_exit rewind must complete");

    // 无小脑 ⇒ supplement：poll_exit 走 rethink 回 prepare 重装配，不回 intent
    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_exit#1>prepare#1>deliberate#1>poll_exit#2>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(outcome.raw_output, "补充后的完整回答");
    assert_ne!(outcome.raw_output, "旧的直答", "重装配后不得复用旧直答产物");
    assert_eq!(outcome.injected_ids, vec![injected.po.id.clone()]);
    assert_eq!(
        backend.intent_calls.load(Ordering::SeqCst),
        1,
        "无小脑时新输入尾插追加，不触发意图重识别"
    );

    // 补充消息此时仍为 Pending：状态提交属于消费者职责，图只负责回传 ID
    let stored = crate::service::dal::message::dal()
        .find_by_id(ctx.clone(), &injected.po.id)
        .await
        .expect("query injected message")
        .expect("injected message exists");
    assert_eq!(stored.po.status, common::enums::MessageStatus::Pending);
}

/// 简单问题直答：intent 命中 `direct_answer` → 直连 consolidate，跳过三节点
///
/// 护栏意义：直答一旦回归成「必须走满五节点」，用户一句寒暄又要付两次完整
/// LLM 调用（实测 48s + 32s）。这里同时锁「不进 deliberate」「不做后置压缩」。
#[sqlx::test]
async fn direct_answer_skips_retrieve_prepare_deliberate(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(Vec::new()).with_intents(vec![IntentAnalysis {
        intent_type: "Chat".to_string(),
        direct_answer: "你好，我是接待助手。".to_string(),
        summary: "用户打招呼".to_string(),
        ..Default::default()
    }]);

    let deps = make_deps(ctx, backend.clone());
    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("direct answer must complete");

    assert_eq!(outcome.fingerprint, "intent#1>poll_exit#1>consolidate#1");
    assert_eq!(outcome.exit, EXIT_DIRECT);
    assert_eq!(outcome.raw_output, "你好，我是接待助手。");
    assert_eq!(
        backend.think_calls.load(Ordering::SeqCst),
        0,
        "直答不应进入 deliberate"
    );
    assert_eq!(
        backend.compact_calls.load(Ordering::SeqCst),
        0,
        "直答/闲聊不做后置压缩"
    );
}

/// 信息不足澄清：intent 命中 `need_clarification` → 直连 consolidate
///
/// 缺的是用户输入而不是知识，继续检索/思考只是空转一轮——这里锁住
/// 「澄清即终态」以及问题原文确实被拼成了面向用户的回复。
#[sqlx::test]
async fn clarification_skips_retrieve_prepare_deliberate(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(Vec::new()).with_intents(vec![IntentAnalysis {
        intent_type: "TaskRequest".to_string(),
        need_clarification: vec!["你要改哪份文档？".to_string(), "改哪一部分？".to_string()],
        summary: "用户要改文档，信息不足".to_string(),
        ..Default::default()
    }]);

    let deps = make_deps(ctx, backend.clone());
    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("clarification must complete");

    assert_eq!(outcome.fingerprint, "intent#1>poll_exit#1>consolidate#1");
    assert_eq!(outcome.exit, EXIT_CLARIFY);
    assert!(outcome.raw_output.contains("你要改哪份文档？"));
    assert!(
        outcome.raw_output.contains("\n2. 改哪一部分？"),
        "多条澄清应渲染成编号清单: {}",
        outcome.raw_output
    );
    assert_eq!(
        backend.think_calls.load(Ordering::SeqCst),
        0,
        "澄清不应进入 deliberate"
    );
    assert_eq!(
        backend.compact_calls.load(Ordering::SeqCst),
        0,
        "澄清不做后置压缩"
    );
}

/// 新发现回环：max_rounds → discover 有新词 → retrieve#2 → prepare#2 → 再思考完成
///
/// 新拓扑的核心增量（design §3.2「新发现循环边」）：轮次耗尽不再直接压缩退出，
/// 而是先问 discover「有没有值得再查的线索」——有就带着新词回检索装配再想一轮。
#[sqlx::test]
async fn discovery_loop_retrieves_again(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![
        ThinkLoopResult::MaxRoundsExceeded {
            messages: user_msg(),
            total_rounds: 8,
        },
        final_result("recovered after loop"),
    ])
    .with_intents(vec![IntentAnalysis {
        key_terms: vec!["初始词".to_string()],
        ..Default::default()
    }])
    .with_discovers(vec![
        r#"{"new_key_terms":["新线索"],"prior_thinking_summary":"轨迹里出现了未检索的线索"}"#
            .to_string(),
    ]);

    let deps = make_deps(ctx, backend.clone());
    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("discovery loop must complete");

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>discover#1>retrieve#2>prepare#2>deliberate#2>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(outcome.raw_output, "recovered after loop");
    assert_eq!(backend.discover_calls.load(Ordering::SeqCst), 1);
    // Phase 1 已自行检索；retrieve 只消费 discover 新线索，初始词不再进 visited。
    let queried = deps.runtime.queried_terms();
    assert_eq!(queried, vec!["新线索".to_string()]);
    // 只有 discover 补查真正发起检索（初始那次 retrieve 空词短路）。
    // 差值能挡住两类回归：①短路却仍发检索（>1）②一次进入分多趟查（>1）。
    assert_eq!(
        deps.runtime.retrieve_search_count(),
        1,
        "只有 discover 新线索应发起一次补查（初始词不再机械检索）"
    );
    assert_eq!(
        deps.runtime.discovery_rounds(),
        1,
        "new_findings 路径必须计一轮软预算"
    );
}

/// 图级回环收敛回归锁（P1+P2）
///
/// - P1（discover 双层预算）：软预算 2 轮用尽后，第 3 次 discover 激活必须由
///   软预算**零模型调用**优雅退出（no_new_findings → force_compact 收尾），
///   而不是被蓝图硬预算拦成「无合法候选 → run 终止 → ensure_consolidated 报
///   Internal」——两层同值时后者必然发生。
/// - P2（唤醒级累计）：deliberate 的 `start_round` 逐周期递增（0 / 10 / 20），
///   总预算 `max_rounds` 不变——每次回环都从**剩余额度**里继续，而不是重新领满。
///
/// 编排：三次 deliberate 全部轮次耗尽，两次 discover 出新词把回环吃满，
/// 第 3 次 discover 撞软预算退出 → force_compact 收尾。
#[sqlx::test]
async fn graph_level_loop_converges_via_discover_soft_budget(pool: SqlitePool) {
    let ctx = init_env(pool);
    // 绝对轮次口径：每次周期结束报的是「唤醒累计到第几轮」（10 / 20 / 30）
    let exhausted = |total_rounds: usize| ThinkLoopResult::MaxRoundsExceeded {
        messages: user_msg(),
        total_rounds,
    };
    let backend = ScriptedBackend::new(vec![exhausted(10), exhausted(20), exhausted(30)])
        .with_discovers(vec![
            r#"{"new_key_terms":["线索甲"],"prior_thinking_summary":"第一轮"}"#.to_string(),
            r#"{"new_key_terms":["线索乙"],"prior_thinking_summary":"第二轮"}"#.to_string(),
        ])
        .with_compacts(vec![compact_outcome(
            "回环耗尽摘要",
            "<user_reply>已尽力收尾</user_reply>",
        )]);

    let deps = make_deps(ctx, backend.clone());
    let outcome = run_legacy_awaken(Arc::clone(&deps))
        .await
        .expect("图级回环必须由软预算收敛，而不是 Internal 终止");

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>discover#1>retrieve#2>prepare#2>\
deliberate#2>discover#2>retrieve#3>prepare#3>deliberate#3>discover#3>force_compact#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_MAX_ROUNDS);
    assert_eq!(outcome.raw_output, "已尽力收尾");
    // P1 锁：3 次 discover 激活只有 2 次模型调用（第 3 次软预算零调用退出）
    assert_eq!(backend.discover_calls.load(Ordering::SeqCst), 2);
    // P2 锁：3 次 deliberate 的起始轮次依次累加（唤醒级累计，不再每周期重置），
    // 总预算 max_rounds 保持不变
    let inputs = backend
        .think_round_inputs
        .lock()
        .map(|q| q.clone())
        .unwrap_or_default();
    assert_eq!(inputs.len(), 3);
    let max_rounds = inputs[0].0;
    assert!(max_rounds > 0, "effective_max_rounds 应为正数");
    for (i, (m, start)) in inputs.iter().enumerate() {
        assert_eq!(
            *m,
            max_rounds,
            "第 {} 次 deliberate 的 max_rounds（总预算）应一致",
            i + 1
        );
        assert_eq!(
            *start,
            i * 10,
            "第 {} 次 deliberate 的起始轮次应累计（脚本每次报 10 轮）",
            i + 1
        );
    }
    // 两次 new_findings 各计一轮软预算；回环新词全部被 retrieve 消费记账
    let queried = deps.runtime.queried_terms();
    assert_eq!(queried, vec!["线索甲".to_string(), "线索乙".to_string()]);
    assert_eq!(
        deps.runtime.discovery_rounds(),
        2,
        "两次 new_findings 各计一轮软预算"
    );
}

/// 唤醒总轮次已耗尽时，`discover` 必须**零模型调用**直接退出
///
/// 改成唤醒级累计后，「轮次耗尽 → discover 再判断有没有新线索」已经没有意义：
/// 就算找到新线索，回环也领不到任何思考轮次。老口径下这一次判断要白打一次模型
/// —— 用户看到的「明明已经第 10 轮了，还在第 11 轮思考」就是它。
#[sqlx::test]
async fn discover_is_skipped_when_wake_round_budget_is_spent(pool: SqlitePool) {
    let ctx = init_env(pool);
    // 预算 5 轮，脚本直接报「已用满 5 轮」（绝对值口径）
    let backend = ScriptedBackend::new(vec![ThinkLoopResult::MaxRoundsExceeded {
        messages: user_msg(),
        total_rounds: 5,
    }])
    .with_compacts(vec![compact_outcome(
        "轮次耗尽摘要",
        "<user_reply>已经尽力了</user_reply>",
    )]);

    let deps = make_deps_with_options(
        ctx,
        backend.clone(),
        ThinkingOptions::new().with_max_thinking_rounds(5),
    );
    let outcome = run_legacy_awaken(deps).await.expect("应正常收尾");

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>discover#1>force_compact#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_MAX_ROUNDS);
    assert_eq!(
        backend.discover_calls.load(Ordering::SeqCst),
        0,
        "总预算耗尽时 discover 不应再打模型"
    );
}

/// 意图分析失败 → 降级为空意图照常走完链路（intent 是增强，不是闸门）
#[sqlx::test]
async fn intent_failure_degrades_and_continues(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![final_result("still done")]).with_failing_intent();

    let outcome = drive(ctx, backend.clone()).await;

    // 降级不炸链路：走线与空意图 happy path 完全一致，照常收尾
    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(outcome.raw_output, "still done");
    assert_eq!(backend.intent_calls.load(Ordering::SeqCst), 1);
}

// ==================== 失败路径 ====================

/// 永远失败的后端：验证错误语义
#[derive(Debug)]
struct FailingBackend;

#[async_trait]
impl ThinkBackend for FailingBackend {
    async fn think(&self, _deps: &AwakenDeps, _input: ThinkInput) -> Result<ThinkLoopResult> {
        Err(err!(Internal, "deliberation boom"))
    }

    async fn compact(&self, _deps: &AwakenDeps, _input: CompactInput) -> Result<CompactOutcome> {
        Err(err!(Internal, "compaction boom"))
    }

    async fn analyze_intent(
        &self,
        _deps: &AwakenDeps,
        _input: IntentInput,
    ) -> Result<IntentOutcome> {
        Err(err!(Internal, "intent analyze boom"))
    }

    async fn discover(&self, _deps: &AwakenDeps, _input: DiscoverInput) -> Result<String> {
        Err(err!(Internal, "discover boom"))
    }
}

/// 思考失败必须向上冒泡，不能被吞掉变成「正常结束」
///
/// 这条用例的价值在于区分两种失败形态：
/// - 节点返回 `Err` → run 中断、`Err` 冒泡（本例）
/// - 节点返回 `Fail` 信号但没有对应边 → run **静默终止**（see `tests.rs` 的一致性断言）
///
/// 后者的危害大得多，却没有任何报错信号 —— 所以要在拓扑层用测试锁住。
#[sqlx::test]
async fn deliberation_error_propagates(pool: SqlitePool) {
    let ctx = init_env(pool);
    let deps = make_deps(ctx, Arc::new(FailingBackend));

    let err = run_legacy_awaken(deps)
        .await
        .expect_err("deliberation failure must surface");
    assert!(
        format!("{err}").contains("deliberation boom"),
        "unexpected error: {err}"
    );
}

/// 回环预算耗尽必须**报错**，而不是「跑完了但什么都没做」
///
/// 锁的是 `runner::ensure_consolidated`：引擎把「没有合法候选」当成正常结束，
/// 而在有环的图里预算耗尽正是这种情形 —— 没有这道护栏，一次跑不完的唤醒会安静地
/// `Ok` 返回（不写 Trace、不报统计、不发事件、用户拿不到回复），日志里一行错都没有。
///
/// ⚠️ 这是**替换引入的新失效模式**：老 `awaken` 的同一段循环没有次数上限，
/// 所以老链路里不存在「走到一半不知道该去哪」的状态，也没有任何既有测试会替它看着。
#[sqlx::test]
async fn loop_budget_exhaustion_errors_instead_of_returning_ok(pool: SqlitePool) {
    let ctx = init_env(pool);
    // 一路溢出：`prepare / deliberate` 的预算由回环推导（overflow + discovery +
    // absorption），`compact` 比之少 discovery 那一份。队列按推导预算给足，
    // 下一次 prepare 无处可去时应中断。
    let loop_capacity = derived_max_activations("prepare", &declared_loops());
    let backend = ScriptedBackend::new(
        (0..loop_capacity)
            .map(|_| ThinkLoopResult::ContextOverflow {
                messages: user_msg(),
                input_tokens: 100,
                rounds_used: 1,
            })
            .collect(),
    )
    .with_compacts(
        (0..loop_capacity)
            .map(|i| compact_outcome(&format!("第 {i} 轮摘要"), ""))
            .collect(),
    );

    let deps = make_deps(ctx, backend);
    let err = run_legacy_awaken(deps)
        .await
        .expect_err("回环耗尽必须冒泡成错误，不能返回 Ok");
    let msg = format!("{err}");
    assert!(
        msg.contains(NODE_CONSOLIDATE),
        "错误信息应指明没走到收尾节点：{msg}"
    );
}

/// 取消：`cancelled` 直达收尾，走兜底存档语义且不进压缩回环
#[sqlx::test]
async fn cancelled_shortcuts_to_consolidate(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![ThinkLoopResult::Cancelled {
        messages: user_msg(),
        total_rounds: 3,
    }]);

    let outcome = drive(ctx, Arc::clone(&backend)).await;

    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>consolidate#1"
    );
    assert_eq!(outcome.exit, EXIT_CANCELLED);
    // 取消不该碰压缩（没有活儿要沉淀）
    assert_eq!(backend.compact_calls.load(Ordering::SeqCst), 0);
}

// ==================== 节点级行为：意图降级 / 检索短路 ====================

/// 意图识别失败必须降级为空产物继续走图，而不是把 Err 甩给引擎
///
/// 与 `deliberation_error_propagates` 的口径相反：思考（deliberate）失败要冒泡，
/// 意图识别失败只是「没有 Phase 1」，链路照常（老 awakening 行为的同一约定）。
#[sqlx::test]
async fn intent_node_writes_bus_and_degrades(pool: SqlitePool) {
    let ctx = init_env(pool);
    let deps = make_deps(ctx, Arc::new(FailingBackend));

    let node = super::intent_node::IntentNode::new(
        Arc::clone(&deps) as Arc<dyn super::intent_node::IntentNodeInput>
    );
    let mut bus = ThinkBus::new();
    let outcome = node
        .run(&mut bus)
        .await
        .expect("intent node must not fail on backend error");

    assert!(matches!(outcome.signal, NodeSignal::Done));
    // 降级产物是「空结构字段」而不是「没有分区」：下游统一按空意图处理
    let ia = read_bus::<IntentAnalysis>(&bus, ContextKey::Intent)
        .expect("bus[Intent] must be present after degradation");
    assert!(ia.key_terms.is_empty());
    assert_eq!(ia.intent_type, "");
}

/// visited 全命中过 → 差集为空 → 短路写空 pack，不产生检索动作
///
/// 回环语义的哨兵：discover 回环重新进 retrieve 时，已查过的词不二次检索。
#[sqlx::test]
async fn retrieve_node_short_circuits_on_no_new_terms(pool: SqlitePool) {
    let ctx = init_env(pool);
    let deps = make_deps(ctx, ScriptedBackend::new(vec![]));

    // 预置 discover 过渡 pack：唯一新词也已检索过
    let pack = RetrievalPack {
        query_terms: vec!["已检索".to_string()],
        ..Default::default()
    };
    let mut bus = ThinkBus::new();
    bus.insert(
        ContextKey::Knowledge,
        LoadDepth::Full,
        serde_json::to_value(&pack).expect("encode discovery pack"),
    );
    deps.runtime.set_queried_terms(vec!["已检索".to_string()]);

    let node = super::retrieve_node::RetrieveNode::new(
        Arc::clone(&deps) as Arc<dyn super::retrieve_node::RetrieveNodeInput>
    );
    let outcome = node
        .run(&mut bus)
        .await
        .expect("retrieve node must not fail");

    assert!(matches!(outcome.signal, NodeSignal::Done));
    let pack = read_bus::<RetrievalPack>(&bus, ContextKey::Knowledge)
        .expect("bus[Knowledge] must be present");
    assert!(pack.query_terms.is_empty());
    assert!(pack.knowledge_hits.is_empty());
    assert!(pack.prior_thinking_summary.is_none());
}

/// discover 新词 → 补查路径走通：查库（空库零命中合法）+ visited 记账
#[sqlx::test]
async fn retrieve_node_records_new_terms_and_queries(pool: SqlitePool) {
    let ctx = init_env(pool);
    let deps = make_deps(ctx, ScriptedBackend::new(vec![]));

    let pack = RetrievalPack {
        query_terms: vec!["新线索".to_string()],
        ..Default::default()
    };
    let mut bus = ThinkBus::new();
    bus.insert(
        ContextKey::Knowledge,
        LoadDepth::Full,
        serde_json::to_value(&pack).expect("encode discovery pack"),
    );

    let node = super::retrieve_node::RetrieveNode::new(
        Arc::clone(&deps) as Arc<dyn super::retrieve_node::RetrieveNodeInput>
    );
    let outcome = node
        .run(&mut bus)
        .await
        .expect("retrieve node must not fail");

    assert!(matches!(outcome.signal, NodeSignal::Done));
    let pack = read_bus::<RetrievalPack>(&bus, ContextKey::Knowledge)
        .expect("bus[Knowledge] must be present");
    assert_eq!(pack.query_terms, vec!["新线索".to_string()]);
    // 空库：零命中是合法结果（检索是增强，不是闸门）
    assert!(pack.knowledge_hits.is_empty());
    // visited 记账：同词下次差集为空 → 短路（上一条用例锁的行为）
    let queried = deps.runtime.queried_terms();
    assert_eq!(queried, vec!["新线索".to_string()]);
}

// ==================== 节点级行为：queried_terms ②（K4-b 缺口） ====================

/// `queried_terms` ②：discover 新词进 visited；同一批词第二次进入**零检索发起**
///
/// 本用例锁两件事：
/// ① discover 新词经 `diff_terms → queried_terms.extend` 进 run 级 visited；
/// ② 第二次进入 retrieve 时差集为空 → 走短路分支，一次检索都不发起。
///
/// ⚠️ 判据是 `retrieve_searches` 计数，不是 pack 形态：短路空 pack 与「真查了但
/// 零命中」形态相同，用形态断言会假绿。
#[sqlx::test]
async fn retrieve_second_pass_on_same_terms_issues_no_search(pool: SqlitePool) {
    let ctx = init_env(pool);
    let deps = make_deps(ctx, ScriptedBackend::new(vec![]));

    let original = deps.message.content().to_string();
    assert!(!original.trim().is_empty(), "fixture 消息内容不应为空");
    let pack = RetrievalPack {
        query_terms: vec![original.clone()],
        ..Default::default()
    };
    let node = super::retrieve_node::RetrieveNode::new(
        Arc::clone(&deps) as Arc<dyn super::retrieve_node::RetrieveNodeInput>
    );

    let mut first = ThinkBus::new();
    first.insert(
        ContextKey::Knowledge,
        LoadDepth::Full,
        serde_json::to_value(&pack).expect("encode discovery pack"),
    );
    node.run(&mut first).await.expect("first retrieve pass");

    let queried = deps.runtime.queried_terms();
    assert_eq!(
        queried,
        vec![original.clone()],
        "discover 新词必须登记进 queried_terms"
    );
    assert_eq!(
        deps.runtime.retrieve_search_count(),
        1,
        "首进有新词 → 必须真发起一次补查"
    );

    let mut second = ThinkBus::new();
    second.insert(
        ContextKey::Knowledge,
        LoadDepth::Full,
        serde_json::to_value(&pack).expect("encode discovery pack"),
    );
    node.run(&mut second).await.expect("second retrieve pass");

    assert_eq!(
        deps.runtime.retrieve_search_count(),
        1,
        "第二次进入差集为空必须短路：检索发起次数增加即差集机制失效"
    );
    let queried = deps.runtime.queried_terms();
    assert_eq!(queried, vec![original], "短路路径不得重复登记已查词");
}

// ==================== 节点级行为：discover 回环 ====================

/// discover 软预算尽 → 直接 no_new_findings，模型一次都不被调
///
/// 锁的是软预算先于模型调用：省一次 discover 开销（蓝图硬预算是兜底，
/// 软预算的价值就是「不到万不得已不花这一次调用」）。
#[sqlx::test]
async fn discover_node_yields_no_new_findings_when_budget_exhausted(pool: SqlitePool) {
    let ctx = init_env(pool);
    // discovers 队列留空：一旦被调会报「script exhausted」——但软预算先退出，
    // discover_calls 必须是 0 才算软预算真正生效
    let backend = ScriptedBackend::new(vec![]);
    let deps = make_deps(ctx, backend.clone());
    deps.runtime.set_discovery_rounds(2);

    let node = super::discover_node::DiscoverNode::new(
        Arc::clone(&deps) as Arc<dyn super::discover_node::DiscoverNodeInput>
    );
    let mut bus = ThinkBus::new();
    let outcome = node
        .run(&mut bus)
        .await
        .expect("discover node must not fail on exhausted budget");

    assert!(matches!(
        &outcome.signal,
        NodeSignal::Yield(tag) if tag == "no_new_findings"
    ));
    assert_eq!(
        backend.discover_calls.load(Ordering::SeqCst),
        0,
        "软预算尽时不得调模型"
    );
    // 退出不计轮次：状态原样（不像 new_findings 路径那样 +1）
    let rounds = deps.runtime.discovery_rounds();
    assert_eq!(rounds, 2);
}

/// 有新词 → Yield(new_findings) + 写「新词 + 思考摘要」过渡 pack + 轮次记账
///
/// 过渡 pack 是 discover → retrieve 的接力棒（design §3.4）：retrieve 会把它
/// 覆写成完整检索产物，prior_thinking_summary 透传到 prepare 消费。
#[sqlx::test]
async fn discover_node_writes_pack_and_yields_new_findings(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![]).with_discovers(vec![
        // 新词里混一个已查过的词：验证 visited 差集去重
        r#"{"new_key_terms":["新线索","已检索"],"prior_thinking_summary":"已尝试检索并整理出三步方案"}"#
            .to_string(),
    ]);
    let deps = make_deps(ctx, backend.clone());
    deps.runtime.set_queried_terms(vec!["已检索".to_string()]);

    // 预置思考轨迹（Artifacts）：discover 的模型输入来自这里
    let artifacts = super::nodes::Artifacts {
        exit: super::nodes::EXIT_MAX_ROUNDS.to_string(),
        content: String::new(),
        messages: vec![
            ChatMessage::user("帮我看下这个任务"),
            ChatMessage::Assistant {
                content: Some("查了三个工具都没找到".to_string()),
                tool_calls: None,
            },
        ],
    };
    let mut bus = ThinkBus::new();
    bus.insert(
        ContextKey::Artifacts,
        LoadDepth::Full,
        serde_json::to_value(&artifacts).expect("encode artifacts"),
    );

    let node = super::discover_node::DiscoverNode::new(
        Arc::clone(&deps) as Arc<dyn super::discover_node::DiscoverNodeInput>
    );
    let outcome = node
        .run(&mut bus)
        .await
        .expect("discover node must not fail");

    assert!(matches!(
        &outcome.signal,
        NodeSignal::Yield(tag) if tag == "new_findings"
    ));
    assert_eq!(backend.discover_calls.load(Ordering::SeqCst), 1);
    // 过渡 pack：只有差集后的新词 + 思考摘要，命中留空（retrieve 覆写）
    let pack = read_bus::<RetrievalPack>(&bus, ContextKey::Knowledge)
        .expect("bus[Knowledge] must be present after discovery");
    assert_eq!(pack.query_terms, vec!["新线索".to_string()]);
    assert_eq!(
        pack.prior_thinking_summary.as_deref(),
        Some("已尝试检索并整理出三步方案")
    );
    assert!(pack.knowledge_hits.is_empty());
    // 轮次记账：new_findings 才计 1（软预算的递增点）
    let rounds = deps.runtime.discovery_rounds();
    assert_eq!(rounds, 1);
}

/// discover 回环词必须被 retrieve 真正检索：过渡 pack 的 query_terms 是唯一输入
///
/// 这是回环接力的关键一环：默认 retrieve 不再看 intent 关键词，只有 discover
/// 写出的新词才会触发补查；否则回环形同虚设。
#[sqlx::test]
async fn retrieve_node_consumes_discovery_pack_terms(pool: SqlitePool) {
    let ctx = init_env(pool);
    let deps = make_deps(ctx, ScriptedBackend::new(vec![]));

    // 模拟 discover 已写过渡 pack：query_terms = 回环新词，prior = 思考摘要
    let discovery_pack = RetrievalPack {
        query_terms: vec!["回环新词".to_string()],
        knowledge_hits: Vec::new(),
        prior_thinking_summary: Some("上一轮已整理三步方案".to_string()),
    };
    let mut bus = ThinkBus::new();
    bus.insert(
        ContextKey::Knowledge,
        LoadDepth::Full,
        serde_json::to_value(&discovery_pack).expect("encode discovery pack"),
    );
    // 已查词在 visited 里：差集只留下 discover pack 的新词，触发补查
    deps.runtime.set_queried_terms(vec!["已查".to_string()]);

    let node = super::retrieve_node::RetrieveNode::new(
        Arc::clone(&deps) as Arc<dyn super::retrieve_node::RetrieveNodeInput>
    );
    let outcome = node
        .run(&mut bus)
        .await
        .expect("retrieve node must not fail");

    assert!(matches!(outcome.signal, NodeSignal::Done));
    let pack = read_bus::<RetrievalPack>(&bus, ContextKey::Knowledge)
        .expect("bus[Knowledge] must be present");
    // 回环新词被真正检索（成为完整 pack 的 query_terms），而非短路
    assert_eq!(pack.query_terms, vec!["回环新词".to_string()]);
    // discover 的思考摘要透传：prepare 要消费的衔接线索
    assert_eq!(
        pack.prior_thinking_summary.as_deref(),
        Some("上一轮已整理三步方案")
    );
    // visited 记账：回环新词从此不再重复检索
    let queried = deps.runtime.queried_terms();
    assert!(queried.contains(&"回环新词".to_string()));
}

// ==================== 意图变更二选一判据（scripted DAL） ====================

/// 只实现 decide、按剧本给出 reinterpret/supplement 的 DAL；其余方法本场景用不到
struct IntentShiftDal {
    verdict: DecisionOutcome,
}

impl IntentShiftDal {
    fn reinterpret() -> Self {
        Self {
            verdict: DecisionOutcome {
                answers: DecisionAnswers::new().with(
                    QUESTION_ID,
                    DecisionValue::Pick {
                        chosen: "reinterpret".to_string(),
                        confidence: 1.0,
                        weights: Default::default(),
                    },
                ),
                degraded: None,
                latency_ms: 0,
                usage: CerebellumUsage::default(),
            },
        }
    }
}

#[async_trait]
impl BrainDal for IntentShiftDal {
    async fn decide(
        &self,
        _ctx: crate::pkg::RequestContext,
        _brain: &Brain,
        _requests: Vec<DecisionRequest>,
    ) -> DecisionOutcome {
        self.verdict.clone()
    }
    async fn wake_brain(
        &self,
        _ctx: crate::pkg::RequestContext,
        _agent: &AgentPo,
        _memories: Vec<crate::models::memory::Memory>,
    ) -> Result<Brain> {
        unimplemented!("not needed")
    }
    async fn test_connection(
        &self,
        _ctx: crate::pkg::RequestContext,
        _provider: &crate::models::model_provider::ModelProvider,
        _prompt: &str,
    ) -> Result<String> {
        unimplemented!("not needed")
    }
    async fn think(
        &self,
        _ctx: crate::pkg::RequestContext,
        _brain: &Brain,
        _messages: &[ChatMessage],
        _tools: &[crate::models::cortex_types::ToolDescriptor],
        _options: &crate::models::cortex_types::ModelCallOptions,
    ) -> Result<crate::models::cortex_types::ThinkResult> {
        unimplemented!("not needed")
    }
    async fn embed_entity(
        &self,
        _ctx: crate::pkg::RequestContext,
        _entity: &dyn crate::models::vector::Vectorizable,
    ) -> Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }
    async fn embed_text_for_search(
        &self,
        _ctx: crate::pkg::RequestContext,
        _text: &str,
    ) -> Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }
}

/// 给 deps 注入 scripted 判据 DAL，并给 agent.brain 装一个 decision-capable 小脑
/// （`inbox_intent_shift::decide` 会检查 cerebellum 与配额）
fn with_intent_shift_dal(mut deps: Arc<AwakenDeps>, dal: Arc<dyn BrainDal>) -> Arc<AwakenDeps> {
    {
        let agent = Arc::get_mut(&mut Arc::get_mut(&mut deps).expect("deps 尚未被 clone").agent)
            .expect("agent 尚未被 clone");
        let provider = ModelProviderPo::new(
            "cerebellum".to_string(),
            ProviderType::Jev,
            ModelCapability::Decision,
            "m".to_string(),
            "k".to_string(),
            None,
            None,
            "t".to_string(),
        );
        agent.brain.as_mut().expect("agent 有 brain").cerebellum = Some(provider);
    }
    // 同一个替身同时注入运行时的小脑判定入口：inbox 相关性判定默认走
    // `brain::dal()` 真实单例，不注入就会打真实模型（靠 base_url 残缺快速
    // 失败才没超时）。ScriptedDAL 对相关性问题无 weights 答案 ⇒ fail-open
    // 放行全部候选，正是这些用例期待的「补充消息被收集」。
    let deps_mut = Arc::get_mut(&mut deps).expect("deps 尚未被 clone");
    Arc::get_mut(&mut deps_mut.runtime)
        .expect("runtime 尚未被 clone")
        .set_judge_dal(Arc::clone(&dal));
    deps_mut.intent_shift_dal = Some(dal);
    deps
}

/// 小脑判定 reinterpret：`poll_front` 回 intent 做增量修订（与是否检索无关）
#[sqlx::test]
async fn poll_front_reinterpret_rewinds_intent_with_brain(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![final_result("done")]).with_intents(vec![
        IntentAnalysis {
            key_terms: vec!["第一问".to_string()],
            summary: "用户第一问".to_string(),
            ..Default::default()
        },
        IntentAnalysis {
            key_terms: vec!["新方向".to_string()],
            summary: "用户改了意图".to_string(),
            ..Default::default()
        },
    ]);
    let deps = with_intent_shift_dal(
        make_deps(ctx.clone(), backend.clone()),
        Arc::new(IntentShiftDal::reinterpret()),
    );
    let mut injected = make_message("换个方向，别做原来那个了");
    injected.po.to_id = deps.agent.po.id.clone();
    injected.po.created_at = deps.message.po.created_at + 1;
    // v2：无 project/task 时「同上下文」= 同链（锚点 root 缺省 ⇒ 以锚点为链根）
    injected.po.root_id = Some(deps.message.po.id.clone());
    crate::service::dal::message::dal()
        .save_message(ctx, &injected)
        .await
        .expect("injected message should save");

    let outcome = run_legacy_awaken(deps)
        .await
        .expect("reinterpret must complete");
    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>intent#2>poll_front#2>retrieve#1>prepare#1>deliberate#1>poll_exit#1>consolidate#1"
    );
    assert_eq!(
        backend.intent_calls.load(Ordering::SeqCst),
        2,
        "reinterpret 应触发意图增量修订"
    );
}

/// 小脑判定 reinterpret：`poll_exit`（出口挂点）回 intent
///
/// 覆盖取消「已检索就不能回」的位置硬约束后，出口处的 reinterpret 仍能回 intent
#[sqlx::test]
async fn poll_exit_reinterpret_rewinds_intent(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![final_result("补充后的完整回答")]).with_intents(vec![
        IntentAnalysis {
            // 首轮走直答短路：intent → poll_exit（跳过 poll_front），
            // 这样新消息只在 poll_exit 被收集，才能真正测到「出口处 reinterpret」
            intent_type: "Chat".to_string(),
            direct_answer: "旧的直答".to_string(),
            summary: "用户第一问".to_string(),
            ..Default::default()
        },
        IntentAnalysis {
            key_terms: vec!["新方向".to_string()],
            summary: "用户改了意图".to_string(),
            ..Default::default()
        },
    ]);
    let deps = with_intent_shift_dal(
        make_deps(ctx.clone(), backend.clone()),
        Arc::new(IntentShiftDal::reinterpret()),
    );
    let mut injected = make_message("换方向：请重新梳理需求");
    injected.po.to_id = deps.agent.po.id.clone();
    injected.po.created_at = deps.message.po.created_at + 1;
    // v2：无 project/task 时「同上下文」= 同链（锚点 root 缺省 ⇒ 以锚点为链根）
    injected.po.root_id = Some(deps.message.po.id.clone());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &injected)
        .await
        .expect("injected message should save");

    let outcome = run_legacy_awaken(deps)
        .await
        .expect("reinterpret must complete");
    // 关键：poll_exit（无论 direct 短路还是已检索）收到 reinterpret 都回 intent#2，
    // 不再被「已检索就不能回」的位置硬约束挡住
    assert!(
        outcome.fingerprint.contains("poll_exit#1>intent#2"),
        "poll_exit 的 reinterpret 必须回 intent，实际：{}",
        outcome.fingerprint
    );
    assert_eq!(
        backend.intent_calls.load(Ordering::SeqCst),
        2,
        "已检索后 reinterpret 仍触发意图重识别"
    );
}

// ==================== T5：意图取消 / 压缩豁免 / TurnArchive ====================

/// 意图阶段取消（T5）：`IntentOutcome::Cancelled` 不是 Err —— 不降级、不吞，
/// 直接走 `intent --cancelled--> consolidate` 的取消出口
#[sqlx::test]
async fn intent_cancelled_short_circuits_to_consolidate(pool: SqlitePool) {
    let ctx = init_env(pool);
    let backend = ScriptedBackend::new(vec![]).with_cancelled_intent();

    let outcome = drive(ctx, Arc::clone(&backend)).await;

    assert_eq!(outcome.fingerprint, "intent#1>consolidate#1");
    assert_eq!(outcome.exit, EXIT_CANCELLED);
    // 取消发生在意图识别阶段：检索 / 装配 / 思考一次都不该发生
    assert_eq!(
        backend.think_calls.load(Ordering::SeqCst),
        0,
        "意图取消不得再往下走到 deliberate"
    );
    assert_eq!(backend.intent_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.compact_calls.load(Ordering::SeqCst), 0);
    assert!(
        outcome.raw_output.is_empty(),
        "取消分支不写 artifacts.content（不会把已作废的答复发出去）"
    );
}

/// 压缩 await 期间用户取消（T5）：
/// 主链立刻走 EXIT_CANCELLED（不等压缩），压缩 future 被 detach 到后台跑完。
///
/// 「转后台」的判据：主链返回时压缩还没完成（看 `finished`），放行 gate 后
/// 后台任务继续跑完（若被 abort，`finished` 永远 false / `done` 永不触发）。
#[sqlx::test]
async fn cancel_during_compact_await_exits_now_and_compaction_finishes_in_background(
    pool: SqlitePool,
) {
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct HangingCompactBackend {
        think_calls: AtomicUsize,
        compact_calls: AtomicUsize,
        entered: Arc<Notify>,
        gate: Arc<Notify>,
        done: Arc<Notify>,
        finished: AtomicBool,
    }

    impl std::fmt::Debug for HangingCompactBackend {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("HangingCompactBackend")
                .field("think_calls", &self.think_calls.load(Ordering::SeqCst))
                .field("compact_calls", &self.compact_calls.load(Ordering::SeqCst))
                .finish()
        }
    }

    #[async_trait]
    impl ThinkBackend for HangingCompactBackend {
        async fn think(&self, _deps: &AwakenDeps, _input: ThinkInput) -> Result<ThinkLoopResult> {
            self.think_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ThinkLoopResult::ContextOverflow {
                messages: user_msg(),
                input_tokens: 100,
                rounds_used: 1,
            })
        }

        async fn compact(
            &self,
            _deps: &AwakenDeps,
            _input: CompactInput,
        ) -> Result<CompactOutcome> {
            self.compact_calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            // 挂起：只有 gate 放行才会完成（主链不得等它）
            self.gate.notified().await;
            self.finished.store(true, Ordering::SeqCst);
            self.done.notify_one();
            Ok(compact_outcome("后台压完的摘要", ""))
        }

        async fn analyze_intent(
            &self,
            _deps: &AwakenDeps,
            _input: IntentInput,
        ) -> Result<IntentOutcome> {
            Ok(IntentOutcome::Analysis(IntentAnalysis::default()))
        }

        async fn discover(&self, _deps: &AwakenDeps, _input: DiscoverInput) -> Result<String> {
            Err(err!(Internal, "discover should not be called in this test"))
        }
    }

    let ctx = init_env(pool);
    let backend = Arc::new(HangingCompactBackend::default());
    let deps = make_deps(ctx, backend.clone());
    let rt = Arc::clone(&deps.think_runtime);

    let run = tokio::spawn(run_legacy_awaken(deps.clone()));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.entered.notified(),
    )
    .await
    .expect("compact 应已被调起（deliberate overflow → compact）");

    // 取消发生在 compact await 期间
    rt.cancel();

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("取消后主链必须立即返回，不得等压缩跑完")
        .expect("join task")
        .expect("legacy_awaken should complete");

    assert_eq!(outcome.exit, EXIT_CANCELLED);
    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>compact#1>consolidate#1",
        "取消赢在 compact await → compact 经 cancelled 边直达 consolidate"
    );
    assert!(
        !backend.finished.load(Ordering::SeqCst),
        "主链返回时压缩必须还在后台挂起（主链不得等它）"
    );
    assert_eq!(backend.compact_calls.load(Ordering::SeqCst), 1);

    // 放行后台压缩：JoinHandle 被 drop 只是 detach（不得 abort）→ 它照常跑完
    backend.gate.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), backend.done.notified())
        .await
        .expect("后台压缩应继续跑完（detach 不是 abort）");
    assert!(backend.finished.load(Ordering::SeqCst));
}

/// TurnArchive（正常结束后的总结）是 `tokio::spawn` fire-and-forget：
/// 取消置位不影响它跑完（T5-2c）。
#[sqlx::test]
async fn turn_archive_spawn_survives_cancel(pool: SqlitePool) {
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct FinalThenGatedArchiveBackend {
        entered: Arc<Notify>,
        gate: Arc<Notify>,
        done: Arc<Notify>,
        finished: AtomicBool,
    }

    impl std::fmt::Debug for FinalThenGatedArchiveBackend {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("FinalThenGatedArchiveBackend")
                .field("finished", &self.finished.load(Ordering::SeqCst))
                .finish()
        }
    }

    #[async_trait]
    impl ThinkBackend for FinalThenGatedArchiveBackend {
        async fn think(&self, _deps: &AwakenDeps, _input: ThinkInput) -> Result<ThinkLoopResult> {
            // rounds_used=3 命中链路分流策略（>=3 轮）→ consolidate 走 TurnArchive spawn
            Ok(ThinkLoopResult::Final {
                content: "done".to_string(),
                messages: user_msg(),
                rounds_used: 3,
            })
        }

        async fn compact(&self, _deps: &AwakenDeps, input: CompactInput) -> Result<CompactOutcome> {
            assert_eq!(
                input.mode,
                crate::service::domain::runtime::compaction::CompactMode::TurnArchive
            );
            self.entered.notify_one();
            self.gate.notified().await;
            self.finished.store(true, Ordering::SeqCst);
            self.done.notify_one();
            Ok(compact_outcome("turn archive 摘要", ""))
        }

        async fn analyze_intent(
            &self,
            _deps: &AwakenDeps,
            _input: IntentInput,
        ) -> Result<IntentOutcome> {
            Ok(IntentOutcome::Analysis(IntentAnalysis::default()))
        }

        async fn discover(&self, _deps: &AwakenDeps, _input: DiscoverInput) -> Result<String> {
            Err(err!(Internal, "discover should not be called in this test"))
        }
    }

    // TurnArchive 只在非影子路径 spawn（consolidate 的 `if !input.shadow()` 里）
    crate::pkg::request_context_test_support::init_service_for_test();
    // 非影子路径会触发 AgentRuntimeStateManager 的 tokio::spawn 状态广播 → RequestContext::new_system()
    // → storage::get()（全局单例）。不点亮会在 detached 任务里 panic 刷栈，故补一行全局 storage 初始化。
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = init_env(pool);
    let backend = Arc::new(FinalThenGatedArchiveBackend::default());
    let deps =
        make_deps_with_options_and_shadow(ctx, backend.clone(), ThinkingOptions::new(), false);
    let rt = Arc::clone(&deps.think_runtime);

    let outcome = run_legacy_awaken(deps)
        .await
        .expect("non-shadow legacy_awaken should complete");
    assert_eq!(outcome.exit, EXIT_FINAL);
    assert_eq!(
        outcome.fingerprint,
        "intent#1>poll_front#1>retrieve#1>prepare#1>deliberate#1>poll_exit#1>consolidate#1"
    );

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.entered.notified(),
    )
    .await
    .expect("TurnArchive 应在 consolidate 内被 spawn 并调起 compact");

    // 取消置位后再放行：归档不受影响，照常跑完
    rt.cancel();
    backend.gate.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), backend.done.notified())
        .await
        .expect("TurnArchive 不受取消影响、应跑完");
    assert!(backend.finished.load(Ordering::SeqCst));
}
