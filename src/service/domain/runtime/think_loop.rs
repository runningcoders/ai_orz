//! 共享 think loop 引擎
//!
//! `run_think_loop` 是 awaken / sleep_and_settle / summary / intent_analyze
//! 共用的多轮思考循环，封装：超时控制 + 小脑路由 + 轮级环图驱动。
//!
//! ## 轮级环图
//!
//! 每一轮思考不再是主循环里的一段直线代码，而是图上的节点：
//!
//! ```text
//! think --tool_calls--> dispatch --done--> evaluate
//!   ^                                       │
//!   ├──────────── continue ─────────────────┤
//!   └── redirect ── reflect <── reflect ────┘   （enable_round_reflect 开启时）
//!
//! think --final--> evaluate --exit--> 结束
//! ```
//!
//! 拓扑定义在 [`think_round::blueprint`]，节点实现在 [`think_round::nodes`]。
//! 本文件只保留小脑路由、超时控制与跨场景共用的策略/指标工具函数。

use super::cerebellum_router::{self, RouteDecision};
use super::think_round::{self, RoundRun};
use super::thinking_strength;
use super::types::ThinkLoopResult;
use crate::models::agent::Agent;
use crate::models::cortex_types::ChatMessage;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::RuntimeThink;
use crate::service::domain::runtime::think_trace::{ThinkTraceCerebellum, TraceFinishGuard};
use common::enums::ThinkingScene;
use common::error::{Result, err};
use std::sync::Arc;

// ==================== 策略映射 ====================

/// 构造单轮策略评估用的 Metrics（错误路径与轮末评估点共用）
pub(crate) fn round_metrics(
    round_number: usize,
    max_rounds: usize,
    elapsed_secs: u64,
    total_tokens: u64,
    context_tokens: u64,
    tool_call_counts: &std::collections::HashMap<String, usize>,
    llm_consecutive_errors: u64,
) -> crate::pkg::policy::Metrics {
    let mut metrics = crate::pkg::policy::Metrics::new()
        .with("round_number", round_number as u64)
        .with("max_rounds", max_rounds as u64)
        .with("elapsed_secs", elapsed_secs)
        .with("total_tokens", total_tokens)
        .with("context_tokens", context_tokens)
        .with("llm_consecutive_errors", llm_consecutive_errors);
    // 按工具名上报各自累计调用次数（NoProgressPolicy 按工具差异化检测）
    for (name, count) in tool_call_counts {
        metrics = metrics.with(&format!("tool_calls.{name}"), *count as u64);
    }
    metrics
}

/// 发一条策略执行事件（命中 / 未命中都发）。
///
/// ⚠️ 命中列表由调用方在策略评估处同步取得后传入，本函数**只发事件、不再评估**。
/// 这样 `run_evaluate` 可以先在持锁状态同步裁决、释放锁后再 await 发布，
/// 避免 `MutexGuard` 跨 await 导致 future 非 Send。
/// 落库由 `PolicyExecStatsConsumer` 负责，热路径不等 DB。
pub(crate) async fn publish_policy_exec(
    ctx: &crate::pkg::request_context::RequestContext,
    policy: &dyn crate::pkg::policy::Policy,
    metrics: &crate::pkg::policy::Metrics,
    triggered: &[String],
) {
    let result = triggered
        .first()
        .cloned()
        .unwrap_or_else(|| "none".to_string());
    let event = crate::models::events::PolicyExecEvent::from_policy(
        policy,
        metrics,
        result,
        !triggered.is_empty(),
    );
    crate::pkg::aop::publish(ctx, event).await;
}

/// 策略裁决：评估当前 Metrics，命中则映射为退出结果，未命中返回 None（继续循环）
///
/// think_loop 的统一退出裁决点：Final 完成 / 取消 / 溢出 / 预算耗尽等
/// 所有退出情况都经此分派，优先级 = 策略组声明顺序。
/// 返回 `(退出结果, 命中 id 列表)`：命中列表交给调用方在锁外发执行事件。
pub(crate) fn policy_exit(
    ctx: &crate::pkg::request_context::RequestContext,
    policy: Option<&dyn crate::pkg::policy::Policy>,
    metrics: &crate::pkg::policy::Metrics,
    messages: &[ChatMessage],
    round_number: usize,
    input_tokens: u64,
    final_content: Option<String>,
) -> (Option<ThinkLoopResult>, Vec<String>) {
    let Some(policy) = policy else {
        return (None, Vec::new());
    };
    let triggered = policy.evaluate(metrics);
    if triggered.is_empty() {
        return (None, triggered);
    }
    log_info!(
        ctx,
        "think_loop",
        "policy triggered: {:?} at round={}",
        triggered,
        round_number
    );
    (
        Some(map_triggered_to_result(
            &triggered,
            messages.to_vec(),
            round_number,
            input_tokens,
            final_content,
        )),
        triggered,
    )
}

/// 将命中的策略 id 列表映射为 ThinkLoopResult
///
/// 多个策略命中时按优先级取第一个匹配的——优先级 = `policy_set!`
/// 声明顺序（见 `build_policy_for_scene`）：
/// 用户取消 > Final 完成 > 上下文溢出 > 轮次上限 > 超时 > token 预算 > 无进展
///
/// 兜底返回 MaxRoundsExceeded（不应发生，防御性）。
pub(crate) fn map_triggered_to_result(
    triggered: &[String],
    messages: Vec<ChatMessage>,
    round_number: usize,
    input_tokens: u64,
    final_content: Option<String>,
) -> ThinkLoopResult {
    for id in triggered {
        match id.as_str() {
            "user_cancel" => {
                return ThinkLoopResult::Cancelled {
                    messages,
                    total_rounds: round_number,
                };
            }
            // 正常完成：final_answer 策略命中即正常退出，进入正常总结路径
            "final_answer" => {
                return ThinkLoopResult::Final {
                    content: final_content.unwrap_or_default(),
                    messages,
                    rounds_used: round_number,
                };
            }
            "context_overflow" => {
                return ThinkLoopResult::ContextOverflow {
                    messages,
                    input_tokens,
                    rounds_used: round_number,
                };
            }
            // no_progress / token_budget 与轮次耗尽同路：进入调用方的总结退出流程，
            // 保证用户最终能收到一条兜底回复（而非静默失败）
            "token_budget" | "no_progress" | "max_rounds" | "timeout" => {
                return ThinkLoopResult::MaxRoundsExceeded {
                    messages,
                    total_rounds: round_number,
                };
            }
            _ => {}
        }
    }
    // 未知策略 id 兜底（不应发生）
    ThinkLoopResult::MaxRoundsExceeded {
        messages,
        total_rounds: round_number,
    }
}

/// 判断是否为「沉淀/压缩循环中递归触发沉淀」的工具调用
///
/// 处于 Settle / Compact / Summary 场景时，模型再调 `settle_memory` 即为自我递归，需拦截。
/// 其他场景（含 Awaken）不拦截——主循环里 Agent 主动触发一次沉淀是合法需求。
/// 入参 `tool_name` 是模型回传的 wire name（`to_wire_tool_name` 输出），
/// 常量侧同样过一遍该函数，两侧禁各写一份字面量。
pub(crate) fn is_recursive_settle_call(
    scene: common::enums::ThinkingScene,
    tool_name: &str,
) -> bool {
    use common::enums::ThinkingScene;
    matches!(
        scene,
        ThinkingScene::Settle | ThinkingScene::Compact | ThinkingScene::Summary
    ) && tool_name
        == common::llm_schema::to_wire_tool_name(super::compaction::RECURSIVE_SETTLE_TOOL)
}

/// 判断是否为「沉淀过程中往待沉淀队列写新短期记忆」的工具调用
///
/// 只拦 [`ThinkingScene::Settle`]：待沉淀队列是本轮的输入，写回去等于自续料，
/// `prepare` 永远取得到 → 回环排不空。压缩场景的产出**就是**一条短期记忆，必须放行；
/// 主循环写短期记忆是正常记账，同样放行。
pub(crate) fn is_settle_queue_write(scene: common::enums::ThinkingScene, tool_name: &str) -> bool {
    use common::enums::ThinkingScene;
    scene == ThinkingScene::Settle
        && tool_name
            == common::llm_schema::to_wire_tool_name(super::compaction::SHORT_TERM_WRITE_TOOL)
}

/// 进度快照中单条消息摘要的最大字符数
///
/// 兜底摘要是「信息保全」而非「信息复现」，超长的工具返回（搜索结果、文件全文）
/// 截断即可 —— 真要回看细节还有 trace 的 JSONL 原文。
pub(crate) const ROUND_DIGEST_MAX_CONTENT: usize = 800;

/// 连续工具调用轮数的疲劳提示阈值：达到后注入一条 System 提醒，逼模型收尾
///
/// 业界通用做法（OpenAI Assistants / LangChain max_iterations 同类机制）：
/// 模型连续多轮只调工具不给最终回复时，大概率已陷入循环，注入提醒给一次自纠机会。
pub(crate) const TOOL_NUDGE_AFTER_CONSECUTIVE_ROUNDS: usize = 8;

/// LLM 连续失败重试预算：连续失败达到该次数即命中策略、终止循环
///
/// 预算内立即重试（无退避，YAGNI）；命中后错误照常向上传播，
/// 下游 abort_summary 走无 LLM 兜底存档（异常总结路径）。
pub(crate) const LLM_ERROR_RETRY_BUDGET: u64 = 3;

/// 退出裁决规则集的参数投影（纯计算、无副作用）：
/// 配置阈值走 init facts，动态工具上限走判定源。规则集只认这些 key、按优先级短路；
/// 判定逻辑在规则树里（代码常量 fallback 与配置中心 DB 版共用本投影）。
pub(crate) fn exit_policy_inputs(
    agent: &Agent,
) -> (
    crate::pkg::policy::Facts,
    Arc<dyn crate::pkg::policy::Judgement>,
) {
    use super::types::config_resolve;
    use crate::pkg::policy::builtin::NoProgressPolicy;
    use crate::pkg::policy::{Facts, Judgement, PolicyJudgement};

    let timeout_secs = config_resolve::think_timeout_secs(agent);
    // 无进展检测数据源：每个工具自身的运行时配置（po.config.no_progress_max_calls），
    // 未配置该键的工具不参与限制；token 预算 try_get 兜底（测试环境可能未初始化全局配置）
    // key 用 wire name（与 tool_call_counts 的 tc.name 同空间，见回站匹配处）
    let tool_limits: std::collections::HashMap<String, usize> = agent
        .tools()
        .iter()
        .filter_map(|t| {
            t.po.config_no_progress_max_calls()
                .map(|limit| (common::llm_schema::to_wire_tool_name(&t.po.id), limit))
        })
        .collect();
    let token_budget = crate::config::try_get()
        .map(|cfg| cfg.agent.token_budget)
        .unwrap_or(0);

    let overflow_threshold = context_overflow_threshold(agent).unwrap_or(0);
    let mut init_facts = Facts::new();
    init_facts.insert(
        "cfg.context_overflow".into(),
        serde_json::json!(overflow_threshold),
    );
    init_facts.insert("cfg.timeout_secs".into(), serde_json::json!(timeout_secs));
    init_facts.insert("cfg.token_budget".into(), serde_json::json!(token_budget));
    init_facts.insert(
        "cfg.llm_error_budget".into(),
        serde_json::json!(LLM_ERROR_RETRY_BUDGET),
    );

    // NoProgress 动态工具名无法静态写进规则树 → 作为算子经 Policy("no_progress") 复用
    let judgement: Arc<dyn Judgement> = Arc::new(PolicyJudgement::new(vec![Arc::new(
        NoProgressPolicy::new(tool_limits),
    )]));
    (init_facts, judgement)
}

/// 按场景构造策略组（同步 fallback：代码常量规则树）。
///
/// 生产路径在 async 的 `run_think_loop` 里优先从配置中心按名装载 `think_exit`，
/// 装载失败才用本函数兜底，因此这里必须保持同步无 I/O。
/// 声明顺序即优先级：用户取消 > Final 完成 > 上下文溢出 > 轮次上限 > 超时 >
/// 无进展 > token 预算 > LLM 错误预算（见 `THINK_EXIT_RULES`）。
pub(crate) fn build_policy_for_scene(
    agent: &Agent,
    _scene: ThinkingScene,
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,
) -> Arc<dyn crate::pkg::policy::Policy> {
    // 阈值同步进运行时内存（纯内存、不入库），供前端把上下文长度渲染成进度。
    // 与规则集 cfg.context_overflow 同源，避免两处各算一遍导致展示与裁决口径不一致。
    let overflow_threshold = context_overflow_threshold(agent).unwrap_or(0);
    AgentRuntimeStateManager::global()
        .record_context_length_threshold(&agent.po.id, overflow_threshold);

    use super::think_loop_policy_rules::build_rule_exit_policy;
    let (init_facts, judgement) = exit_policy_inputs(agent);
    Arc::from(build_rule_exit_policy(init_facts, cancel_flag, judgement))
}

/// 老 `policy_set!` 实现，保留为回滚点与 A/B 对照。
///
/// ⚠️ 非回滚不要启用：当前生产走 [`build_policy_for_scene`] 的规则集版。
/// 若规则集版出现行为偏差，把 `build_policy_for_scene` 尾部换回本函数返回值即可。
#[allow(dead_code)]
pub(crate) fn build_legacy_policy_for_scene(
    agent: &Agent,
    _scene: ThinkingScene,
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,
) -> Arc<dyn crate::pkg::policy::Policy> {
    use super::types::config_resolve;
    use crate::pkg::policy::builtin::{
        ConsecutiveLlmErrorsPolicy, ContextOverflowPolicy, FinalAnswerPolicy, MaxRoundsPolicy,
        NoProgressPolicy, TimeoutPolicy, TokenBudgetPolicy, UserCancelPolicy,
    };
    use crate::pkg::policy::policy_set;

    let max_rounds = config_resolve::max_thinking_rounds(agent);
    let timeout_secs = config_resolve::think_timeout_secs(agent);
    let tool_limits: std::collections::HashMap<String, usize> = agent
        .tools()
        .iter()
        .filter_map(|t| {
            t.po.config_no_progress_max_calls()
                .map(|limit| (common::llm_schema::to_wire_tool_name(&t.po.id), limit))
        })
        .collect();
    let token_budget = crate::config::try_get()
        .map(|cfg| cfg.agent.token_budget)
        .unwrap_or(0);
    let overflow_threshold = context_overflow_threshold(agent).unwrap_or(0);

    Arc::from(policy_set! {
        OR {
            UserCancelPolicy(cancel_flag),
            FinalAnswerPolicy(),
            ContextOverflowPolicy(overflow_threshold),
            MaxRoundsPolicy(max_rounds),
            TimeoutPolicy(timeout_secs),
            NoProgressPolicy(tool_limits),
            TokenBudgetPolicy(token_budget),
            ConsecutiveLlmErrorsPolicy(LLM_ERROR_RETRY_BUDGET),
        }
    })
}

/// 从 Agent 的 Brain 配置读出上下文压缩触发阈值（prompt token）。
///
/// 优先 `recommended_context_length` > `max_context_length × 0.6` > 未启用。
/// `ContextOverflowPolicy` 与【历史对话】索引块的 10% 脑容量预算**共用这一个
/// 取值入口**，避免两处各算一遍导致展示、裁决与记忆加载口径漂移。
pub(crate) fn context_overflow_threshold(agent: &Agent) -> Option<u64> {
    // ⚠️ 取值链**只有一处实现**（`ModelProviderConfig::recommended_context_length_tokens`）：
    // 本函数与「按模型容量估输入预算」的决策点（如 `chain_reply`）共用同一条链、
    // 同一字段，禁止在这里再算一遍 60% —— 两处各算一遍必然漂移（吃过亏的口径）。
    agent
        .brain
        .as_ref()
        .and_then(|brain| brain.model_provider())
        .and_then(|po| po.config().recommended_context_length_tokens())
}

/// 记忆索引块的 token 预算 = 压缩阈值 × 10%。
///
/// ⚠️ **唯一入口**：Phase 1 装配、C 路径重建、分页取数三处必须拿到同一个数，
/// 否则 Phase 1 快照与 Phase 2 重建的【历史对话】会逐字节不一致，整段前缀
/// 缓存失配。调用方不要再自己 `unwrap_or(0)` + 乘 10%。
pub(crate) fn memory_index_budget_for(agent: &Agent) -> usize {
    crate::models::memory::memory_index_budget_tokens(
        context_overflow_threshold(agent).unwrap_or(0) as usize,
    )
}

// ==================== 共享 think loop ====================

impl RuntimeDomainImpl {
    /// 执行 think 循环（awaken/sleep_and_settle/summary 共用）
    ///
    /// 统一封装：小脑快判断路由 + 超时控制 + 轮级环图（think → dispatch → evaluate）。
    /// 每轮 think 后发布 ThinkRoundEvent（通过 AOP 同步转发）。
    ///
    /// # 退出条件（统一策略裁决）
    /// - `FinalAnswerPolicy` 命中（模型输出 Final）→ 正常退出，`ThinkLoopResult::Final`
    /// - 其他策略命中（取消/溢出/轮次/超时等）→ `map_triggered_to_result` 按声明顺序分派
    /// - LLM 调用失败：计入 `llm_consecutive_errors` 因子交由策略裁决——
    ///   预算内立即重试，`ConsecutiveLlmErrorsPolicy` 命中则传播错误
    ///   （下游 abort_summary 走无 LLM 兑底存档）
    ///
    /// 参数见 [`ThinkLoopParams`]：`start_round` 为本次循环的起始轮次编号（跨压缩累计），
    /// `max_rounds` 为总轮次上限（跨压缩累计二者详见调用方 awaken 的压缩循环）。
    ///
    /// `params.think_runtime` / `params.policy` 为可选的策略引擎接入点：
    /// - `think_runtime`：每轮上报运行时快照（供前端 cancel-thinking/runtime-status 查询）
    /// - `policy`：每轮评估策略（用户取消/轮次上限/超时），命中即退出循环
    ///
    /// 两者都为 None 时退化为旧行为（仅靠 max_rounds + timeout_secs 控制）。
    pub(crate) async fn run_think_loop(
        &self,
        params: super::types::ThinkLoopParams<'_>,
    ) -> Result<ThinkLoopResult> {
        // 解构入参：后续循环体按字段名使用，避免 params. 前缀噪声
        let super::types::ThinkLoopParams {
            ctx,
            agent,
            brain_dal,
            scene,
            trace_id,
            initial_messages,
            tool_descriptors,
            max_rounds,
            start_round,
            timeout_secs,
            think_runtime,
            policy,
            progress,
            thinking_intensity_offset,
            force_intensity,
            usage,
            runtime,
            reflex_inbox,
            silent,
        } = params;

        // 唤醒级用量：None = 本次循环独立计量（compact / intent / settle）
        let usage = usage.unwrap_or_else(super::types::WakeUsage::shared);
        let base = super::types::WakeUsage::snapshot(&usage);

        // ── 配置中心优先：DB 是策略源头，按名装载 think_exit 覆盖装配期的常量 fallback ──
        // 这里是四个场景唯一的 async 汇聚点，也是唯一能安全 await DAO 的位置；
        // build_deps / init_think_runtime_and_policy 保持同步，不改图编排链路。
        // 装载失败不阻断：保留调用方传入的 policy（代码常量版），Agent 照常运行。
        let mut policy = policy;
        if let Some(think_runtime) = &think_runtime {
            match super::think_loop_policy_rules::load_exit_rule_set(ctx.clone()).await {
                Ok(rule_set) => {
                    let (init_facts, judgement) = exit_policy_inputs(agent);
                    let db_policy = super::think_loop_policy_rules::build_rule_exit_policy_from(
                        rule_set,
                        init_facts,
                        think_runtime.cancel_flag(),
                        judgement,
                    );
                    policy = Some(Arc::from(db_policy));
                }
                Err(e) => {
                    crate::log_warn!(
                        &ctx,
                        "think_loop",
                        "load think_exit from config center failed, fallback to builtin: {}",
                        e
                    );
                }
            }
        }

        // brain 统一在此解析：四个场景取的都是 agent.brain，
        // 不必让每个调用点各自判空一遍「大脑未唤醒」。
        // 克隆一份 owned Brain：轮级环图节点是 'static，不能借用 params。
        let brain = agent
            .brain
            .as_ref()
            .ok_or_else(|| err!(Internal, "Agent 大脑未唤醒，请先调用 wake_agent_brain()"))?
            .clone();

        // 轨迹身份信封：本函数内所有写穿留痕共用一份（小脑留痕散落在路由 /
        // 强度 / 精选三处，逐点构造会各克隆一遍并容易漏填 project/task）
        let scope = crate::service::domain::runtime::think_trace::TraceSink::new(
            &agent.po.id,
            trace_id,
            scene.as_str(),
        )
        .with_scope(
            ctx.project_id().map(|s| s.as_str()),
            ctx.task_id().map(|s| s.as_str()),
        );

        let mut trace_finish_guard = TraceFinishGuard::new(scope.clone(), "finished");

        // 入口留痕（早于小脑路由）：「think loop entered」被小脑路由挡在后面，
        // 小脑那一步一旦挂住/降级，现场就只剩 brain woken → 再无下文。
        // 本行在路由之前，把这段盲区切成两半。
        log_info!(
            &ctx,
            "think_loop",
            "think loop entered (pre-cerebellum), scene={}, agent={}, has_cerebellum={}, max_rounds={}, start_round={}, timeout_secs={}",
            scene.as_str(),
            agent.po.id,
            brain.cerebellum.is_some(),
            max_rounds,
            start_round,
            timeout_secs,
        );

        // ══════ 「第 0 案」：装配为空时的记账留痕（AMan 2026-11-10 拍板）══════
        //
        // 缺的是什么：未装配小脑时，全部小脑记录点都是「先判缺失 → return，
        // 一条不记」（本文件下方 `if brain.cerebellum.is_some()` 与
        // `chain_reply::judge_chain_reply` 的 `if brain.cerebellum.is_none()`）。
        // 于是 jsonl 上「没装配」与「装配了但本场景未触发」**完全同形**，
        // 排查只能靠翻 wake_brain 日志倒推。
        //
        // 放在这里而不是 wake_brain：装配发生在 awaken 之前，那里没有 trace_id，
        // 而 `TraceSink` 对空 run_id 是「直接丢弃」——写在装配点等于没写。
        // 本位置在 brain 解析之后、小脑路由之前，trace_id 已就绪，且无论本周期
        // 后续走 Direct / Proceed / Skip 哪条分支，这一条都先落地。
        //
        // applied=false：本态没有任何下游行为被改变（小脑根本没参与判断）。
        // degraded=None：不是降级，是「能力未装配」这一事实本身 —— 记成 degraded
        // 会把它算进降级率，而分母里根本没有对应的小脑调用。
        //
        // 每周期一条：compaction 回环时同一 run 会有多条同值条目，这是刻意的
        // —— 条数本身反映周期数，不做去重（去重需要跨周期状态，收益不抵复杂度）。
        if let Some(item) = bootstrap_not_assembled_item(brain.cerebellum.as_ref()) {
            scope.cerebellum(item);
        }

        // 唤醒级时长预算：本周期只能用到剩余额度（跨周期累计耗时见 base）。
        // 放在 async 块外：外层 tokio::time::timeout 与块内的早退判定共用同一个值。
        let remaining_timeout = if timeout_secs == 0 {
            0
        } else {
            timeout_secs.saturating_sub(base.elapsed_secs)
        };

        let think_future = async {
            let messages = initial_messages;
            // 最后一条用户消息：路由的唯一输入；思考强度**不再**只靠它，
            // 下方另有 `StrengthNodeContext` 把整个节点现场传进去。
            // ⚠️ compact / summary / settle 的这条 User 其实是整份拼装 Prompt
            // （不是用户原话），已在强度装配里按容量截断并标注语义。
            // 取 owned String：路由分支要提前 `return` 带走 `messages`，不能同时持有借用。
            let last_user_text: Option<String> = messages.iter().rev().find_map(|m| match m {
                ChatMessage::User { content } => Some(content.clone()),
                // 批4 披露②：带图消息取文本 part（防小脑快判断静默跳过）
                ChatMessage::UserMultimodal { text, .. } => Some(text.clone()),
                _ => None,
            });
            // ---- B3 小脑快判断路由（单点接线；四场景自动全覆盖）----
            // 三层降级全部收敛为「静默跳过 = 现状」：无启用小脑、
            // 800ms 超时/调用失败、低置信。只有 Direct 会改变流程（提前返回）。
            if let Some(cerebellum) = brain.cerebellum.as_ref() {
                log_info!(
                    &ctx,
                    "think_loop",
                    "cerebellum route start, agent={}, provider={}",
                    agent.po.id,
                    cerebellum.id,
                );
                // 数据源由装配期注入：缺失说明调用方漏配，不能静默回退全局单例
                let dal = brain_dal.clone().ok_or_else(|| {
                    err!(Internal, "think_loop: brain_dal 未注入，无法执行小脑路由")
                })?;
                let route =
                    cerebellum_router::route(&ctx, dal, &brain, last_user_text.as_deref()).await;
                // 门与池是两条独立轨迹，耗时也分两列（合成一个数字会丢掉「谁慢」）
                let gate_latency_ms = route.gate_latency_ms;
                let pool_latency_ms = route.pool_latency_ms;
                let decision = route.decision;
                // 小脑留痕：结论与降级都要能在思考轨迹里被追问（细因在日志）
                let (route_decision, route_confidence, route_degraded, route_applied) =
                    match &decision {
                        RouteDecision::Direct { confidence, .. } => (
                            cerebellum_router::CHOICE_TRIVIAL_DIRECT.to_string(),
                            Some(*confidence),
                            None,
                            true,
                        ),
                        RouteDecision::Proceed { confidence } => (
                            cerebellum_router::CHOICE_CORTEX_NEEDED.to_string(),
                            Some(*confidence),
                            None,
                            false,
                        ),
                        RouteDecision::Skip { reason } => (
                            "skip".to_string(),
                            None,
                            Some(reason.as_str().to_string()),
                            false,
                        ),
                    };
                scope.cerebellum(ThinkTraceCerebellum::new(
                    cerebellum_router::ENTRY_GATE_SCENE,
                    route_decision,
                    route_confidence,
                    route_degraded.as_deref(),
                    route_applied,
                    gate_latency_ms,
                ));
                log_info!(
                    &ctx,
                    "think_loop",
                    "cerebellum route done, agent={}, direct={}, proceed={}, skip={}",
                    agent.po.id,
                    matches!(decision, RouteDecision::Direct { .. }),
                    matches!(decision, RouteDecision::Proceed { .. }),
                    matches!(decision, RouteDecision::Skip { .. }),
                );
                match decision {
                    // 入口门判无价值 → 候选池直回：跳过主循环提前返回
                    RouteDecision::Direct {
                        content,
                        confidence,
                        pool,
                    } => {
                        // 第二个决策点留痕（K1）：选出来了记 pool_N，回退记 pool_fallback
                        let pool_applied =
                            matches!(&pool, cerebellum_router::PoolReply::Picked { .. });
                        let (pool_decision, pool_confidence, pool_degraded) = match &pool {
                            cerebellum_router::PoolReply::Picked { id, confidence } => {
                                (id.clone(), Some(*confidence), None)
                            }
                            cerebellum_router::PoolReply::Fallback { .. } => (
                                "fallback".to_string(),
                                None,
                                Some(cerebellum_router::POOL_FALLBACK_DEGRADED.to_string()),
                            ),
                        };
                        scope.cerebellum(ThinkTraceCerebellum::new(
                            cerebellum_router::ENTRY_POOL_SCENE,
                            pool_decision,
                            pool_confidence,
                            pool_degraded.as_deref(),
                            pool_applied,
                            pool_latency_ms,
                        ));
                        log_info!(
                            &ctx,
                            "think_loop",
                            "cerebellum entry pool short-circuit, confidence={}, pool_applied={}",
                            confidence,
                            pool_applied
                        );
                        trace_finish_guard.set_reason("cerebellum_direct");
                        return Ok(ThinkLoopResult::Final {
                            content,
                            messages,
                            // 小脑直回没跑思考轮次：绝对轮次停在起点
                            rounds_used: start_round,
                        });
                    }
                    // 有价值：判了，但没有可执行动作 —— 不注入、不改消息序列。
                    //
                    // 路由层不再向 Prompt 推任何内容（K3 删 Inject）：「有价值」本来
                    // 就等于「按原逻辑跑」，多推一条 System 只会平白多付 token。
                    RouteDecision::Proceed { .. } => {}
                    // 静默跳过 = 现状
                    RouteDecision::Skip { .. } => {}
                }
            }

            // ---- 思考强度：小脑给相对偏移、按配置基准折算成 0–100 分 ----
            //
            // 2026-11-12：不再凭空判绝对值覆盖管理员配置（实测 100 被判成 46）。
            // 题面带着当前基准出门，`select` 折算回绝对强度；这里只记「选了什么、
            // 有没有生效」，不让它静默失效。
            // 降级（无小脑 / 失败 / 超时）→ None，退回原逻辑（意图确定性偏移）。
            // 分数是否真正下发由 `resolve_call_options` 里的 Provider 能力开关裁定。
            let thinking_strength = if brain.cerebellum.is_some() {
                let provider_capable = brain
                    .model_provider()
                    .and_then(|po| po.config().thinking_intensity)
                    .is_some();
                // 节点现场直接取自本循环入参：消息序列、工具面、轮次进度、意图
                // 动态偏移与强制值。小脑不再只凭「最后一条 User 文本」猜整个任务。
                let selection = thinking_strength::select_with_default_dao(
                    &ctx,
                    &brain,
                    scene,
                    last_user_text.as_deref(),
                    thinking_strength::StrengthNodeContext {
                        messages: &messages,
                        tool_count: tool_descriptors.len(),
                        start_round,
                        max_rounds,
                        dynamic_offset: thinking_intensity_offset,
                        force_intensity: force_intensity.map(|v| v.score()),
                    },
                )
                .await;
                // 值域分列：`degraded` 由 select 按**真实成因**给出
                // （无用户消息 / 配额耗尽 / 无 provider / 超时 / 调用失败 /
                //  无可用答案 / 分数坏），不再一律折叠成 no_usable_answer
                match selection.choice {
                    Some(choice) => {
                        scope.cerebellum(ThinkTraceCerebellum::new(
                            thinking_strength::trace_scene(scene),
                            choice.strength.score().to_string(),
                            Some(choice.confidence),
                            None,
                            provider_capable,
                            selection.latency_ms,
                        ));
                        Some(choice.strength)
                    }
                    None => {
                        scope.cerebellum(ThinkTraceCerebellum::new(
                            thinking_strength::trace_scene(scene),
                            "fallback",
                            None,
                            selection.degraded,
                            false,
                            selection.latency_ms,
                        ));
                        None
                    }
                }
            } else {
                None
            };
            // 提取模型提供商信息（入口日志用；事件发布由轮级节点自行取）
            let model_provider_id = brain.model_provider().map(|po| po.id.clone());
            // 本次循环可用轮次 = max_rounds - start_round
            let available_rounds = max_rounds.saturating_sub(start_round);
            // 策略评估用的起始时间（用于 elapsed_secs）
            let loop_start = std::time::Instant::now();
            // 入口留痕：这一行是「Agent 置忙但零进展」类故障的定位检查点。
            // 它缺失 ⇒ 冻结在上游（wake_brain / ThinkingOptions / 引擎启动）；
            // 它在而后续无日志 ⇒ 冻结在 LLM 调用本身。scene 字段区分
            // awaken / compact / settle 各自一次。
            log_info!(
                &ctx,
                "think_loop",
                "think loop entered, scene={}, agent={}, max_rounds={}, start_round={}, available_rounds={}, provider={}",
                scene.as_str(),
                agent.po.id,
                max_rounds,
                start_round,
                available_rounds,
                model_provider_id.as_deref().unwrap_or("<none>"),
            );
            // 零可用轮次 = 配置把思考禁光了：循环体一次都不进，没有任何 LLM
            // 请求、也不会有后续任何日志。不显式警告的话，「Agent 忙碌但
            // 什么都没做」在现场只剩沉默 —— 而它的成因（max_rounds 解析为 0）
            // 在另一台机器上完全可以由一份不同的 config / runtime_config 触发。
            if available_rounds == 0 {
                crate::log_warn!(
                    &ctx,
                    "think_loop",
                    "no available rounds (max_rounds={} <= start_round={}), exiting without any LLM call",
                    max_rounds,
                    start_round,
                );
                trace_finish_guard.set_reason("no_available_rounds");
                return Ok(ThinkLoopResult::MaxRoundsExceeded {
                    messages,
                    total_rounds: max_rounds,
                });
            }

            if timeout_secs > 0 && remaining_timeout == 0 {
                crate::log_warn!(
                    &ctx,
                    "think_loop",
                    "wake timeout budget exhausted (limit={}s, spent={}s), exiting without any LLM call",
                    timeout_secs,
                    base.elapsed_secs,
                );
                trace_finish_guard.set_reason("timeout_budget_exhausted");
                return Ok(ThinkLoopResult::MaxRoundsExceeded {
                    messages,
                    total_rounds: start_round,
                });
            }

            // 轮级环图：think → dispatch → evaluate，由引擎按节点信号驱动
            think_round::run(
                self.clone(),
                RoundRun {
                    ctx,
                    agent,
                    brain,
                    scene,
                    thinking_intensity_offset,
                    thinking_strength,
                    force_intensity,
                    trace_id,
                    messages,
                    tool_descriptors,
                    max_rounds,
                    start_round,
                    available_rounds,
                    think_runtime,
                    policy,
                    progress,
                    loop_start,
                    usage,
                    base,
                    runtime,
                    reflex_inbox,
                    trace_sink: scope.clone(),
                    silent,
                },
            )
            .await
        };

        // timeout_secs = 0 → 不限制；非 0 → 只等剩余额度（前几个周期已吃掉的时间要扣掉）
        if timeout_secs == 0 {
            think_future.await
        } else {
            match tokio::time::timeout(
                std::time::Duration::from_secs(remaining_timeout),
                think_future,
            )
            .await
            {
                Ok(inner) => inner,
                Err(_elapsed) => {
                    trace_finish_guard.set_reason("external_timeout");
                    Err(err!(
                        Internal,
                        "brain think timeout after {}s (wake budget {}s, already spent {}s)",
                        remaining_timeout,
                        timeout_secs,
                        base.elapsed_secs
                    ))
                }
            }
        }
    }
}

/// 装配为空时该写的「第 0 案」记账条目（`None` = 装配正常，不写）
///
/// ## 为什么抽成纯函数而不是内联 `if`
///
/// 这条留痕的价值全在「取值对不对」上：scene 写成 `entry_gate` 会把装配缺失
/// 混进真场景的降级率，`applied = true` 会把「没参与判断」记成「生效」。内联在
/// `run_think_loop` 里，这些取值只能靠读代码相信 —— 而该函数要 `Brain` +
/// `RoundDeps` 才能跑起来（`ModelProviderPo` 没有 `Default`，重型 mock 只会让
/// 断言变成「测试脚手架对不对」）。
///
/// 泛型 `T` 而非 `&ModelProviderPo`：判定只关心「有没有」，与具体配置无关，
/// 单测用 `Some(&())` 就能覆盖「装配正常不写」那一侧，不必构造 provider。
fn bootstrap_not_assembled_item<T>(cerebellum: Option<&T>) -> Option<ThinkTraceCerebellum> {
    cerebellum.is_none().then(|| {
        ThinkTraceCerebellum::new(
            cerebellum_router::BOOTSTRAP_SCENE,
            cerebellum_router::BOOTSTRAP_NOT_ASSEMBLED,
            None,
            None,
            false,
            None,
        )
    })
}

#[cfg(test)]
mod tests {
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
        // scene 与既有业务场景不得重叠（否则该场景的降级率被算脏）
        assert_ne!(item.scene, cerebellum_router::ENTRY_GATE_SCENE);
        assert_ne!(item.scene, cerebellum_router::ENTRY_POOL_SCENE);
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
                serde_json::from_value::<
                    crate::service::domain::runtime::think_trace::ThinkTraceEntry,
                >(line)
                .ok()
            })
            .flat_map(|entry| entry.cerebellum)
            .collect();
        assert_eq!(items.len(), 1, "记账条目必须能被写穿落盘");
        assert_eq!(items[0].scene, "bootstrap");
        assert_eq!(items[0].decision, "not_assembled");
    }
}

#[async_trait::async_trait]
impl RuntimeThink for RuntimeDomainImpl {
    async fn run_think_loop(
        &self,
        params: super::types::ThinkLoopParams<'_>,
    ) -> Result<ThinkLoopResult> {
        RuntimeDomainImpl::run_think_loop(self, params).await
    }
}
