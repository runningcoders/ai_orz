//! 共享 think loop 引擎
//!
//! `run_think_loop` 是 awaken / sleep_and_settle / summary / intent_analyze
//! 共用的多轮思考循环，封装：超时控制 + 思考强度 + 轮级环图驱动。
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
//! 本文件只保留思考强度、超时控制与跨场景共用的策略/指标工具函数。

use super::think_round::{self, RoundRun};
use super::thinking_strength;
use super::types::ThinkLoopResult;
use crate::models::agent::Agent;
use crate::models::cortex_types::ChatMessage;
use crate::pkg::agent_runtime_state::race_cancel;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::RuntimeThink;
use crate::service::domain::runtime::think_trace::{ThinkTraceCerebellum, TraceFinishGuard};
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
/// 多个策略命中时按优先级取第一个匹配的——优先级 = `builtin.think_exit.script` 里的
/// 声明顺序：
/// 用户取消 > Final 完成 > 上下文溢出 > 轮次上限 > 超时 > 无进展 > token 预算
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

/// 退出裁决脚本的参数投影（纯计算、无副作用）：
/// 配置阈值走 init facts，动态工具上限走判定源。脚本只认这些 key、按优先级短路；
/// 判定逻辑在策略配置中心的 `builtin.think_exit.script` 脚本里。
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
        .and_then(|po| po.recommended_context_length_tokens())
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
    /// `params.think_runtime` 是唯一的策略接入点：
    /// - `Some`：每轮上报运行时快照，并装载 `builtin.think_exit.script` 做退出裁决
    /// - `None`：不做策略裁决，仅靠 max_rounds + timeout_secs 控制
    pub(crate) async fn run_think_loop(
        &self,
        params: super::types::ThinkLoopParams<'_>,
    ) -> Result<ThinkLoopResult> {
        // 解构入参：后续循环体按字段名使用，避免 params. 前缀噪声
        let super::types::ThinkLoopParams {
            ctx,
            agent,
            brain_dal: cerebellum_dal,
            scene,
            trace_id,
            initial_messages,
            tool_descriptors,
            max_rounds,
            start_round,
            timeout_secs,
            think_runtime,
            progress,
            thinking_intensity_offset,
            strength_slot,
            usage,
            runtime,
            reflex_inbox,
            silent,
        } = params;

        // 唤醒级用量：None = 本次循环独立计量（compact / intent / settle）
        let usage = usage.unwrap_or_else(super::types::WakeUsage::shared);
        let base = super::types::WakeUsage::snapshot(&usage);

        // 退出裁决完全由脚本决定：按名从策略配置中心读 `builtin.think_exit.script`（`kind=script`）
        // 并编译。缺失 / 类型不对 / 编译失败一律报错，不回退代码常量或规则集。
        let policy: Option<Arc<dyn crate::pkg::policy::Policy>> = match think_runtime.as_ref() {
            Some(rt) => {
                let program = super::think_loop_policy_rules::load_exit_script(&ctx).await?;
                let (init_facts, judgement) = exit_policy_inputs(agent);
                Some(Arc::from(
                    super::think_loop_policy_rules::build_script_exit_policy(
                        program,
                        init_facts,
                        rt.cancel_flag(),
                        judgement,
                    ),
                ))
            }
            None => None,
        };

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
            // 最后一条用户消息：思考强度**不再**只靠它，下方另有
            // `StrengthNodeContext` 把整个节点现场传进去。
            // ⚠️ compact / summary / settle 的这条 User 其实是整份拼装 Prompt
            // （不是用户原话），已在强度装配里按容量截断并标注语义。
            let last_user_text: Option<String> = messages.iter().rev().find_map(|m| match m {
                ChatMessage::User { content } => Some(content.clone()),
                // 带图消息取文本 part（强度装配需要文本）
                ChatMessage::UserMultimodal { text, .. } => Some(text.clone()),
                _ => None,
            });

            // ---- 思考强度：一轮只判一次，判完写图总线槽，后续阶段节点复用 ----
            //
            // 2026-12-12 AMan 拍板：强度判定挪到意图识别之后，每轮只花一次决策
            // 模型调用。分四种口径：
            // - 意图识别：不判。首轮用配置基准；回意图新轮读槽的 carried，用
            //   max(carried, base) 审题（上一轮判深了不因新输入变浅）；直答轮在
            //   意图阶段就短路，连这里都不进，零判定；
            // - 睡眠：不判，用配置基准 + 场景偏移 +50 兜底（大脑最活跃的时候）；
            // - awaken 主链（deliberate / discover / 图内 compact）：槽里已判过
            //   就直接复用（含降级态，绝不重复问），首次判完写入槽；回意图时
            //   carried 结转、verdict 打回 Pending ⇒ 新轮 deliberate 重判并覆盖；
            // - Reflex / 无槽独立场景：每次 think loop 各判一次（Reflex 每次唤醒
            //   实际情况不同，判定仍有价值）。
            // 小脑判定 await 同样与取消竞争（watch 通道）：取消赢立即走 Cancelled 终态，
            // 不再等这次决策模型调用跑完（与轮首 / LLM await 两条路径汇到同一结果）。
            let mut thinking_cancel_watch = think_runtime.as_ref().map(|tr| tr.cancel_watch());
            let raced_strength = race_cancel(
                thinking_cancel_watch.as_mut(),
                resolve_thinking_strength(
                    &ctx,
                    &brain,
                    scene,
                    last_user_text.as_deref(),
                    &messages,
                    tool_descriptors.len(),
                    start_round,
                    max_rounds,
                    thinking_intensity_offset,
                    strength_slot.as_ref(),
                    &scope,
                    cerebellum_dal.clone(),
                ),
            )
            .await;
            let Some(thinking_strength) = raced_strength else {
                log_info!(
                    &ctx,
                    "think_loop",
                    "cancel signal won during thinking-strength await, exiting loop (total_rounds={})",
                    start_round
                );
                return Ok(ThinkLoopResult::Cancelled {
                    messages,
                    total_rounds: start_round,
                });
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
        let result = if timeout_secs == 0 {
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
        };
        // 取消退出（无论撞的是哪个 await 点）：收尾行 reason 记为 cancelled 而非默认 finished
        if matches!(&result, Ok(ThinkLoopResult::Cancelled { .. })) {
            trace_finish_guard.set_reason("cancelled");
        }
        result
    }
}

/// 本次 think loop 的思考强度裁决：一轮只判一次，判完写槽供后续节点复用
///
/// # 四种口径（2026-12-12 AMan 拍板，2026-12-21 改为意图直接给推荐强度）
/// - `IntentAnalyze`：不判小脑。首轮用配置基准；回意图重入（新轮次）带槽时用
///   `max(carried, base)` 审题——`carried` 是上一轮 deliberate 的判定值，取更大
///   值防「上一轮判深了、有新输入反而审题变浅」。只用于审题，不写槽。
/// - `Settle`：不判。睡眠用基准 + 场景偏移（+50）。降级口径走
///   [`think_round::runner::resolve_call_options`] 的 `fallback`，即
///   `base + scene.fixed + dynamic`。
/// - awaken 主链（带了 `slot`）：槽里 `Selected` / `Degraded` 都直接复用，
///   绝不二次调用小脑；只有 `Pending` 才用意图识别直接产出的推荐偏移
///   （`dynamic_offset`）按剩余空间折算并写入 `Selected`，不再调小脑。回意图时
///   `carry_to_new_round` 结转到 carried、verdict 打回 Pending ⇒ 新轮 deliberate
///   用新识别的推荐值覆盖，同轮 discover/compact 复用新值。
/// - Reflex / 无槽场景：仍各判一次小脑（没有意图识别阶段，独立生命周期）。
///
/// trace 口径：判了才写一条 `thinking_strength.*`；复用 / 跳过不写，避免
/// 看板把「一次判定被用三次」误读成三次判定。
#[allow(clippy::too_many_arguments)]
async fn resolve_thinking_strength(
    ctx: &crate::pkg::RequestContext,
    brain: &crate::models::brain::Brain,
    scene: common::enums::ThinkingScene,
    last_user_text: Option<&str>,
    messages: &[ChatMessage],
    tool_count: usize,
    start_round: usize,
    max_rounds: usize,
    dynamic_offset: i32,
    slot: Option<&thinking_strength::StrengthSlot>,
    scope: &crate::service::domain::runtime::think_trace::TraceSink,
    cerebellum_dal: Option<Arc<dyn crate::service::dal::brain::BrainDal>>,
) -> Option<common::enums::ThinkingIntensity> {
    use common::enums::ThinkingScene;
    use thinking_strength::StrengthVerdict;

    // 意图识别（Phase 1）：不判小脑、也不碰 verdict。
    // - 回意图重入（新轮次）带了槽：用 max(carried, base) 审题，其中 carried 是
    //   上一轮 deliberate 的判定值（由 poll 回意图时结转）。取更大值是怕上一轮
    //   判低了导致重新审题反而降级——用户否定了意图，审题至少不该比上轮浅。
    // - 首轮没有槽 / carried 为空：返回 None，走 resolve_call_options 的 base fallback。
    // ⚠️ 必须在 verdict 复用之前：意图阶段永远只看 carried，绝不复用上一轮 verdict
    //    （回意图时 verdict 已由 carry_to_new_round 打成 Pending）。
    if scene == ThinkingScene::IntentAnalyze {
        let base = thinking_strength::strength_base(brain);
        return Some(thinking_strength::intent_strength(
            slot.and_then(|slot| slot.carried()),
            base,
        ));
    }

    // 睡眠：不判，留给 resolve_call_options 的 fallback（基准 + 场景偏移 +50）
    if scene == ThinkingScene::Settle {
        return None;
    }

    // 已判过（含降级）→ 直接复用，不再问小脑。槽位存在即代表 awaken 主链。
    if let Some(slot) = slot {
        match slot.verdict() {
            StrengthVerdict::Selected(v) => return Some(v),
            StrengthVerdict::Degraded => return None,
            StrengthVerdict::Pending => {}
        }
    }

    // awaken 主链：意图识别阶段已经读完输入并直接给出推荐偏移，这里按配置基准的
    // 剩余空间折算成最终下发强度，写入槽位供同轮 discover / compact 复用——
    // 不再额外调用一次小脑（2026-12-21 AMan 拍板）。
    if scene == ThinkingScene::Awaken {
        let base = thinking_strength::strength_base(brain);
        let resolved = thinking_strength::strength_from_offset(base, dynamic_offset);
        // 与降级留痕同口径：`applied` = Provider 是否启用下发力（未配置时
        // `resolve_call_options` 整链不下发该字段，算出的值只留痕）。
        let applied = brain
            .model_provider()
            .is_some_and(|po| po.supports_thinking_intensity());
        if let Some(slot) = slot {
            slot.record(StrengthVerdict::Selected(resolved));
        }
        crate::log_info!(
            ctx,
            "thinking_strength",
            decision = "intent",
            scene = thinking_strength::trace_scene(scene),
            base = base.score(),
            offset = dynamic_offset,
            strength = resolved.score(),
            applied = applied,
            "thinking strength resolved from intent recommendation"
        );
        return Some(resolved);
    }

    // 无小脑：零调用，也不写 trace（「第 0 案」已在入口记账）
    if brain.cerebellum.is_none() {
        if let Some(slot) = slot {
            slot.record(StrengthVerdict::Degraded);
        }
        return None;
    }

    let provider_capable = brain
        .model_provider()
        .is_some_and(|po| po.supports_thinking_intensity());
    let node = thinking_strength::StrengthNodeContext {
        messages,
        tool_count,
        start_round,
        max_rounds,
        dynamic_offset,
    };
    // 装配期注入的小脑 DAL 优先（`with_brain_dal`）；未注入时回退全局单例（与改造前一致）
    let selection = match cerebellum_dal {
        Some(dal) => thinking_strength::select(ctx, dal, brain, scene, last_user_text, node).await,
        None => {
            thinking_strength::select_with_default_dao(ctx, brain, scene, last_user_text, node)
                .await
        }
    };

    let result = match selection.choice {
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
    };

    // 只在首次判定写槽；Selected / Degraded 三态都落，后续节点据此复用
    if let Some(slot) = slot {
        slot.record(match result {
            Some(v) => StrengthVerdict::Selected(v),
            None => StrengthVerdict::Degraded,
        });
    }
    result
}

/// 「第 0 案」记账 scene：小脑**装配为空**时的留痕归类
///
/// 为什么单独开一个 scene 而不复用业务场景：装配缺失不是「某场景降级」，而是
/// 「本 run 根本没有小脑」这一上层事实。混进任何业务场景都会把该场景的降级率
/// 算脏（分母里塞进一批根本没调用过的样本）。
const BOOTSTRAP_SCENE: &str = "bootstrap";

/// 「第 0 案」记账结论：`brain.cerebellum == None`（未装配 / 未启用小脑模型）
///
/// 与「装配了但本场景未触发」严格区分：后者在任何业务 scene 下都不会出现本条，
/// 前者必然出现 —— 这正是本条留痕要回答的唯一问题。
const BOOTSTRAP_NOT_ASSEMBLED: &str = "not_assembled";

/// 装配为空时该写的「第 0 案」记账条目（`None` = 装配正常，不写）
///
/// ## 为什么抽成纯函数而不是内联 `if`
///
/// 这条留痕的价值全在「取值对不对」上：scene 写成某个业务场景会把装配缺失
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
            BOOTSTRAP_SCENE,
            BOOTSTRAP_NOT_ASSEMBLED,
            None,
            None,
            false,
            None,
        )
    })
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
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
                Ok(None)
            }
            async fn embed_text_for_search(
                &self,
                _ctx: crate::pkg::RequestContext,
                _text: &str,
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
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
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
                Ok(None)
            }
            async fn embed_text_for_search(
                &self,
                _ctx: crate::pkg::RequestContext,
                _text: &str,
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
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
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
                Ok(None)
            }
            async fn embed_text_for_search(
                &self,
                _ctx: crate::pkg::RequestContext,
                _text: &str,
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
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
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
                Ok(None)
            }
            async fn embed_text_for_search(
                &self,
                _ctx: RequestContext,
                _text: &str,
            ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>>
            {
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
}
