//! 轮级环图的三个节点实现
//!
//! 节点顺序等价于老 `run_think_loop` 的循环体，只是按「模型调用 / 工具执行 / 策略裁决」
//! 切成三段。所有跨段状态经 [`RoundState`] 传递；节点之间互不引用后继。

use super::blueprint::{
    NODE_DISPATCH, NODE_EVALUATE, NODE_POLL, NODE_REFLECT, NODE_THINK, SIGNAL_CANCELLED,
    SIGNAL_CONTINUE, SIGNAL_EXIT, SIGNAL_FINAL, SIGNAL_REDIRECT, SIGNAL_REFLECT, SIGNAL_TOOL_CALLS,
};
use super::deps::RoundDeps;
use super::state::{OutputKind, RoundState, pending_tool_trace, tool_result_preview};
use crate::models::cortex_types::{ChatMessage, ThinkResult};
use crate::models::events::ThinkRoundEvent;
use crate::pkg::agent_runtime_state::{AgentRuntimeStateManager, race_cancel};
use crate::pkg::request_context::RequestContext;
use crate::pkg::think_path::{
    ActivationBudget, NodeId, NodeOutcome, NodeSignal, PhaseId, ThinkBus, ThinkNode,
};
use crate::service::domain::runtime::RuntimeToolExecution;
use crate::service::domain::runtime::inbox::MAX_ABSORPTIONS_PER_WAKE;
use crate::service::domain::runtime::think_loop::{
    ROUND_DIGEST_MAX_CONTENT, TOOL_NUDGE_AFTER_CONSECUTIVE_ROUNDS, is_recursive_settle_call,
    is_settle_queue_write, policy_exit, publish_policy_exec, round_metrics,
};
use crate::service::domain::runtime::think_trace::ThinkTraceRound;
use crate::service::domain::runtime::types::{RoundDigest, ThinkLoopResult};
use async_trait::async_trait;
use common::enums::{ThinkingIntensity, ThinkingScene};
use common::error::{Result, err};
use std::sync::{Arc, Mutex, MutexGuard};

/// 取状态锁：锁中毒属于编程错误，直接中止本次思考
fn lock(state: &Mutex<RoundState>) -> Result<MutexGuard<'_, RoundState>> {
    state
        .lock()
        .map_err(|_| err!(Internal, "think round state lock poisoned"))
}

/// 思考场景 → 所属通路（每条通路有独立运行态槽，进度/阈值按通路读）
fn lane_of_scene(scene: ThinkingScene) -> common::enums::AgentRuntimeMode {
    match scene {
        ThinkingScene::Reflex => common::enums::AgentRuntimeMode::Reflex,
        _ => common::enums::AgentRuntimeMode::Standard,
    }
}

/// 本 run 所属通路（由场景决定）的上下文压缩阈值，随轮次事件带给专注浮层当「水位分母」
///
/// 与 `init_think_runtime_in` 写入对应通路槽的是同一份值（在循环开始前已写入），
/// 未配置时为 0。读不到运行时条目（测试 / 外部 Agent）同样按 0 处理，前端退化为纯读数。
fn context_threshold_for(agent_id: &str, scene: ThinkingScene) -> u64 {
    AgentRuntimeStateManager::global()
        .lane_snapshot(agent_id, lane_of_scene(scene))
        .map(|snap| snap.context_length_threshold)
        .unwrap_or(0)
}

/// 节点角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Think,
    Dispatch,
    Evaluate,
    Reflect,
    /// 轮边界收集新输入（仅 awaken 主链启用）
    Poll,
}

/// 轮级环图节点（各角色共用一个实现，避免多份样板）
#[derive(Debug)]
struct RoundNode {
    id: NodeId,
    role: Role,
    deps: Arc<RoundDeps>,
}

impl RoundNode {
    fn new(id: &'static str, role: Role, deps: Arc<RoundDeps>) -> Self {
        Self {
            id: NodeId::new(id),
            role,
            deps,
        }
    }
}

#[async_trait]
impl ThinkNode for RoundNode {
    fn id(&self) -> NodeId {
        self.id.clone()
    }

    fn phase(&self) -> PhaseId {
        match self.role {
            Role::Think => PhaseId::Deliberate,
            Role::Dispatch | Role::Evaluate | Role::Reflect | Role::Poll => PhaseId::Review,
        }
    }

    fn purpose(&self) -> &str {
        match self.role {
            Role::Think => "调用模型进行一轮思考（含失败重试）",
            Role::Dispatch => "执行本轮工具调用并记录进度",
            Role::Evaluate => "策略裁决：继续下一轮或退出循环",
            Role::Reflect => "自省：重复调用时注入换方向提示",
            Role::Poll => "轮边界：收集并尾插新输入",
        }
    }

    /// 各节点都按「可用轮次」放开预算：环的终止性由轮次上限 + 图步数护栏保证
    fn budget(&self) -> ActivationBudget {
        ActivationBudget {
            max_activations: self.deps.available_rounds,
            cooldown_steps: 0,
        }
    }

    async fn run(&self, _bus: &mut ThinkBus) -> Result<NodeOutcome> {
        match self.role {
            Role::Think => run_think(&self.deps).await,
            Role::Dispatch => run_dispatch(&self.deps).await,
            Role::Evaluate => run_evaluate(&self.deps).await,
            Role::Reflect => run_reflect(&self.deps),
            Role::Poll => run_poll_round(&self.deps).await,
        }
    }
}

/// 按蓝图顺序构造节点池（reflect 仅在开关打开时加入）
pub(crate) fn build_nodes(deps: &Arc<RoundDeps>) -> Vec<Arc<dyn ThinkNode>> {
    let mut nodes: Vec<Arc<dyn ThinkNode>> = vec![
        Arc::new(RoundNode::new(NODE_THINK, Role::Think, Arc::clone(deps))),
        Arc::new(RoundNode::new(
            NODE_DISPATCH,
            Role::Dispatch,
            Arc::clone(deps),
        )),
        Arc::new(RoundNode::new(
            NODE_EVALUATE,
            Role::Evaluate,
            Arc::clone(deps),
        )),
    ];
    if deps.enable_reflect {
        nodes.push(Arc::new(RoundNode::new(
            NODE_REFLECT,
            Role::Reflect,
            Arc::clone(deps),
        )));
    }
    if deps.runtime.is_some() {
        nodes.push(Arc::new(RoundNode::new(
            NODE_POLL,
            Role::Poll,
            Arc::clone(deps),
        )));
    }
    nodes
}

// ==================== poll_round ====================

/// 轮边界收集器：把新输入按序号尾插为一条用户消息
///
/// 只在轮边界注入；工具批量执行中途不插队（v1 约束）。
async fn run_poll_round(deps: &Arc<RoundDeps>) -> Result<NodeOutcome> {
    let Some(runtime) = &deps.runtime else {
        return Ok(continue_to_think());
    };

    // 收件箱共享参数由运行总线统一取出；轮级状态仍在本图内读取。
    let absorptions = runtime.inbox_absorptions()?;
    let (judge_ctx, rounds_started) = {
        let round_state = lock(&deps.state)?;
        // 现场上下文在锁内组装：身份 + 场景 + 任务/项目/输入理解摘要 + 最近动作，
        // 让小脑能判断候选与「正在处理的那件事」的间接关联。
        let mut judge_ctx = crate::service::domain::runtime::inbox_relevance::build_judge_context(
            &deps.agent,
            deps.scene,
            &round_state.messages,
        );
        judge_ctx.trace_sink = Some(deps.trace_sink.clone());
        (judge_ctx, round_state.rounds_started)
    };

    // 吸收批次封顶（回 intent 与尾插共用） & 剩余轮次检查：
    // 只剩最后一轮时不再注入，避免「听完没轮次回答」。
    // 预算已归零时同样早退，避免白查库 + 白调小脑。
    if absorptions >= MAX_ABSORPTIONS_PER_WAKE
        || rounds_started >= deps.available_rounds
        || runtime.inbox_remaining_tokens()? == Some(0)
    {
        return Ok(continue_to_think());
    }

    // 剩余预算由运行总线持有，collect 返回本次实际用量后由总线扣回总账。
    // 优先用 Agent 携带的 Brain（日后绑定自己的小脑时链路自动跟随）；
    // Agent 尚未装配时退回本轮已唤醒的 Brain，二者通常同源。
    let brain = deps.agent.brain.as_ref().unwrap_or(&deps.brain);
    // 小脑判定 await（inbox 收集内部会调 dal.decide）同样与取消竞争：
    // 取消赢 → 与轮首 / LLM await 同一出口（ThinkLoopResult::Cancelled → SIGNAL_CANCELLED）。
    // 注意：取消只抢占「等待」，不中断已经派出去的调用（工具执行归 T2）。
    let mut cancel_watch = deps.think_runtime.as_ref().map(|tr| tr.cancel_watch());
    let collect_fut = runtime.inbox_collect(&deps.ctx, &judge_ctx, Some(brain));
    let Some(collected) = race_cancel(cancel_watch.as_mut(), collect_fut).await else {
        log_info!(
            &deps.ctx,
            "think_loop",
            "cancel signal won during inbox collect await at round={}, exiting loop",
            deps.wake_rounds(rounds_started)
        );
        let mut state = lock(&deps.state)?;
        let messages = std::mem::take(&mut state.messages);
        state.result = Some(ThinkLoopResult::Cancelled {
            messages,
            total_rounds: deps.wake_round_index(rounds_started),
        });
        return Ok(NodeSignal::Yield(SIGNAL_CANCELLED.to_string()).into());
    };
    let outcome = collected?;

    // 先回写本批已判定 ID + 扣减实际用量：即便本批没有可注入消息，也要让下批
    // 扫描窗口后移。被拒的候选不会被游标越过，不回写就会每批重扫同一批头部、
    // 新消息永远进不来。`剩余 -= 实际用量` 让 poll_exit 接着用同一份预算。
    runtime.inbox_record_judged(&outcome.judged, outcome.used_tokens)?;

    if outcome.injected.is_empty() {
        return Ok(continue_to_think());
    }

    // 本批带图补充消息：把附件引用解析成视觉 part 后与文本一起尾插。
    // ⚠️ 轮级图不经过 PrepareNode，若只记进 absorbed_attachment_ids 而尾插纯文本，
    // 图片永远不会进模型请求（但消息已 advance ⇒ 被置 Processed ⇒ 不可恢复）。
    let att_ids: Vec<String> = outcome
        .injected
        .iter()
        .flat_map(|item| item.attachment_ids.iter().cloned())
        .collect();
    let (images, resource_lines) =
        crate::service::domain::runtime::awakening::resolve_injected_images(&deps.ctx, &att_ids)
            .await;

    {
        let mut state = lock(&deps.state)?;
        // 同一批只尾插一条用户消息：连续多条 user turn 在部分模型协议下
        // 会被合并/拒绝，且设计约定就是「带序号的一条」
        let mut merged = outcome
            .injected
            .iter()
            .enumerate()
            .map(|(index, item)| item.numbered_text(index))
            .collect::<Vec<_>>()
            .join("\n\n");
        // 非图片附件（PDF / 文本等）不会进视觉 part，必须把资源行并入文本，
        // 否则轮级注入会让它们静默消失，模型只看到图看不到文件说明。
        if !resource_lines.is_empty() {
            merged.push_str("\n\n");
            merged.push_str(&resource_lines.join("\n"));
        }
        // 与 PrepareNode 侧同口径：有图则同一条 UserMultimodal，不另起第二条。
        // 这里只放本批附件图；锚点图由 PrepareNode 在 seed 里装配，不在此重复。
        let message = if images.is_empty() {
            ChatMessage::user(merged)
        } else {
            ChatMessage::user_multimodal(merged, images)
        };
        state.messages.push(message);
    }

    runtime.inbox_advance_round(&outcome.injected)?;

    Ok(continue_to_think())
}

/// 轮边界检查结束：无论是否注入，都进入下一轮 `think`
fn continue_to_think() -> NodeOutcome {
    NodeOutcome::new(NodeSignal::Yield(SIGNAL_CONTINUE.to_string()))
}

// ==================== think ====================

/// 从模型返回中提取可读推理摘要
///
/// 只取 `ReasoningItem.summary`（provider 主动给出的可读摘要）；
/// `encrypted_content` 是私有密文，绝不进入轨迹（沿用 RoundDigest 的排除红线）。
///
/// 展示与落盘都使用**完整文本**，不做长度截断。
fn reasoning_summaries(result: &ThinkResult) -> Vec<String> {
    result
        .reasoning_items()
        .iter()
        .flat_map(|item| item.summary.iter())
        .filter(|s| !s.is_empty())
        .cloned()
        .collect()
}

/// 组装本轮轨迹明细（工具结果由 dispatch 回填）
///
/// `round` 收的是**唤醒级 0 基绝对轮次**（`d.wake_round_index`），对外写 1 基。
/// 这样一次唤醒里第二个思考周期写进轨迹的轮次是 11、12…… 而不是重新从 1 数起
/// ——「明明第 10 轮就该结束，轨迹里却还有第 11 轮」正是老口径每周期重置造成的。
///
/// `thinking_intensity` 必须是**本轮实际传给模型的调用参数快照**，而不是 run 级
/// 默认值——未来按轮动态调整强度时，轨迹仍需如实反映每一轮实际下发的值。
#[allow(clippy::too_many_arguments)]
fn build_trace_round(
    round: usize,
    assistant_text: Option<String>,
    reasoning: Vec<String>,
    tool_calls: Vec<crate::service::domain::runtime::think_trace::ThinkTraceToolCall>,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    reasoning_tokens: u64,
    duration_ms: u64,
    thinking_intensity: Option<ThinkingIntensity>,
) -> ThinkTraceRound {
    ThinkTraceRound {
        round: round + 1,
        assistant_text,
        reasoning,
        tool_calls,
        input_tokens,
        output_tokens,
        cached_tokens,
        reasoning_tokens,
        duration_ms,
        decision: None,
        thinking_intensity,
        reflex: None,
    }
}

/// 细节层上报：一轮思考的推理摘要 + 助手输出（完整，不截断）
///
/// 专注浮层需要看到完整内容，因此事件侧不做长度限制；
/// 轨迹落盘体积由 [`build_trace_round`] 统一控制。
/// 发布失败不影响主流程（AOP publish 内部吞掉序列化错误），事件也不落库。
async fn publish_think_output(
    deps: &RoundDeps,
    ctx: &crate::pkg::request_context::RequestContext,
    local_round: usize,
    reasoning: &[String],
    content: Option<&str>,
) {
    let event = crate::models::events::think_output::think_output_event(
        &deps.agent.po.id,
        deps.scene.as_str(),
        &deps.graph_id,
        &deps.trace_id,
        deps.wake_round_index(local_round),
        reasoning.join("\n"),
        content.unwrap_or_default().to_string(),
        // 本轮实际下发的思考强度（0–100）：随输出一起带给专注浮层，
        // 让「思考结果」标题行能直接展示强度，而不是再单列一行小脑决策。
        deps.call_options.thinking_intensity.map(|v| v.score()),
    );
    crate::pkg::aop::publish(ctx, event).await;
}

/// 助手文本落盘：完整保留（空文本返回 None）
fn assistant_preview(content: &str) -> Option<String> {
    if content.is_empty() {
        None
    } else {
        Some(content.to_string())
    }
}

/// 回填一条工具调用轨迹（工具执行期间只改本地副本，不持锁）
fn mark_trace_tool(
    traces: &mut [crate::service::domain::runtime::think_trace::ThinkTraceToolCall],
    index: usize,
    call_id: Option<String>,
    status: &str,
    result: Option<String>,
) {
    if let Some(entry) = traces.get_mut(index) {
        entry.call_id = call_id;
        entry.status = status.to_string();
        entry.result = result;
    }
}

/// 调用模型一轮：取消检查 → LLM 重试预算 → 产出 Final / ToolCall
async fn run_think(deps: &Arc<RoundDeps>) -> Result<NodeOutcome> {
    let d = deps;
    let ctx = d.ctx.clone();

    // ---- 轮次编号 + 轮首取消检查（原循环体开头）----
    // 锁作用域必须收在内层块里：节点内后面有 LLM await，std 锁守卫不能跨 await 存活
    let (
        round,
        mut messages,
        mut total_input_tokens,
        mut total_output_tokens,
        mut total_tool_calls,
        mut tool_call_counts,
        mut llm_consecutive_errors,
    ) = {
        let mut state = lock(&d.state)?;
        if d.think_runtime.as_ref().is_some_and(|tr| tr.is_cancelled()) {
            // 与主循环同口径：先取本周期局部 0 基编号，再统一走 wake_* 换算，
            // 不手写 `start_round + local`（手写曾在主循环造成二次叠加）。
            // 取消发生在轮首、本轮还没跑：`total_rounds` 是「已消耗轮次数」，
            // 取 0 基绝对 wake_round_index；日志里的「before round」是即将开始的
            // 1 基轮次，取 wake_rounds —— 两者差 1 是刻意区分，不是笔误。
            let local_round = state.rounds_started;
            let round = d.wake_round_index(local_round);
            log_info!(
                &ctx,
                "think_loop",
                "cancel flag detected before round={}, exiting loop",
                d.wake_rounds(local_round)
            );
            let messages = std::mem::take(&mut state.messages);
            state.result = Some(ThinkLoopResult::Cancelled {
                messages,
                total_rounds: round,
            });
            return Ok(NodeSignal::Yield(SIGNAL_CANCELLED.to_string()).into());
        }
        // `rounds_started` 是**本周期内**的 0 基编号：下游 `wake_rounds` /
        // `wake_round_index` 会统一叠加 `start_round` 换成唤醒级绝对编号，
        // `state.last_round` 的契约也是局部 0 基。
        // ⚠️ 绝不能在这里预先加 `start_round`：第二周期 start_round=76 时
        // 会算成 76+76=152，下游再加一次得到 153，轨迹从 153 起跳（真实
        // 只跑了 77..90），`sync_usage` 也把预算记账虚增一倍。
        let round = state.rounds_started;
        state.rounds_started += 1;
        // 取出可变状态：节点内异步调用期间不能持有 std 锁
        (
            round,
            std::mem::take(&mut state.messages),
            state.total_input_tokens,
            state.total_output_tokens,
            state.total_tool_calls,
            std::mem::take(&mut state.tool_call_counts),
            state.llm_consecutive_errors,
        )
    };

    // ---- Reflex 增量指导注入（按游标查 messages 表）----
    // 正文在 messages 表，这里在调模型前按 (agent + 游标) 拉增量追加到对话尾部，
    // 让本轮 LLM 感知到思考期间落库的新指导。非 Reflex 场景 inbox=None，零开销。
    // 信号丢了也不丢正文——下一轮查库按游标把滞留消息一并带上。
    if let Some(inbox) = &d.reflex_inbox {
        // 读库失败只降级为本轮无增量，不中断整条旁路思考：收件箱是增强项，
        // 正文仍在 messages 表里，下一轮按游标会自动补上。
        let pending = match inbox.drain(&ctx).await {
            Ok(pending) => pending,
            Err(e) => {
                log_warn!(
                    &ctx,
                    "think_loop",
                    "reflex inbox drain failed, skip injection: {}",
                    e
                );
                Vec::new()
            }
        };
        if !pending.is_empty() {
            log_info!(
                &ctx,
                "think_loop",
                "reflex inbox injected {} guidance item(s) before round={}",
                pending.len(),
                d.wake_rounds(round)
            );
            for (index, item) in pending.iter().enumerate() {
                let item_message = if item.images.is_empty() {
                    ChatMessage::user(item.numbered_text(index))
                } else {
                    // 大脑介入消息带当帧画面：内部消息也要把多模态一起注入，
                    // 避免同一轮的补充指导只剩文字、丢掉判定依据。
                    ChatMessage::user_multimodal(item.numbered_text(index), item.images.clone())
                };
                messages.push(item_message);
            }
        }
    }

    // ---- LLM 调用 + 错误预算 ----
    // 失败不再直接传播，计入因子交由策略裁决：预算内立即重试（无退避，YAGNI），
    // 策略命中则传播错误，下游 abort_summary 走无 LLM 兜底存档（异常总结路径）。
    //
    // 本轮调用参数快照：轨迹按轮记录实际下发值。未来若支持逐轮动态调整
    // （如按上下文长度/重试次数收敛强度），只需在这里产出不同的参数。
    let round_call_options = d.call_options.clone();
    let round_start = std::time::Instant::now();
    // 取消信号订阅（watch 通道）：本轮 LLM await 与 取消 竞争 —— 取消赢立即退出，
    // 不再等本轮模型调用跑完（旧口径「轮次边界才生效」已废除）。
    // think_runtime 为 None（无信号源）时 race_cancel 退化为直接 await，行为不变。
    let mut cancel_watch = d.think_runtime.as_ref().map(|tr| tr.cancel_watch());
    let result = loop {
        let think_fut = d.domain.brain_dal().think(
            ctx.clone(),
            &d.brain,
            &messages,
            &d.tool_descriptors,
            &round_call_options,
        );
        let raced = race_cancel(cancel_watch.as_mut(), think_fut).await;
        let Some(call_result) = raced else {
            // 取消赢（biased：两路同时就绪时取消优先）→ 走 ThinkLoopResult::Cancelled
            // 链路，**不得**做成普通 Err —— 否则 consumer:1028 会把本轮当失败 nack 重投。
            log_info!(
                &ctx,
                "think_loop",
                "cancel signal won during LLM await at round={}, exiting loop",
                d.wake_rounds(round)
            );
            let mut state = lock(&d.state)?;
            state.llm_consecutive_errors = llm_consecutive_errors;
            state.result = Some(ThinkLoopResult::Cancelled {
                messages,
                total_rounds: d.wake_rounds(round),
            });
            return Ok(NodeSignal::Yield(SIGNAL_CANCELLED.to_string()).into());
        };
        match call_result {
            Ok(result) => {
                llm_consecutive_errors = 0;
                break result;
            }
            Err(e) => {
                llm_consecutive_errors += 1;
                // 唤醒级口径：轮次 / token / 时长都带上前几个周期的已用量
                let local_tokens = total_input_tokens.saturating_add(total_output_tokens);
                d.sync_usage(d.wake_rounds(round), local_tokens);
                let metrics = round_metrics(
                    d.wake_rounds(round),
                    d.max_rounds,
                    d.wake_elapsed_secs(),
                    d.wake_tokens(local_tokens),
                    0,
                    &tool_call_counts,
                    llm_consecutive_errors,
                );
                // LLM 连续错误预算同样走策略裁决，发执行事件（含未命中），供统计归因
                if let Some(p) = d.policy.as_deref() {
                    let triggered = p.evaluate(&metrics);
                    publish_policy_exec(&ctx, p, &metrics, &triggered).await;
                    if !triggered.is_empty() {
                        log_info!(
                            &ctx,
                            "think_loop",
                            "llm error budget exhausted at round={}, propagating",
                            d.wake_rounds(round)
                        );
                        return Err(e);
                    }
                }
                log_info!(
                    &ctx,
                    "think_loop",
                    "llm call failed ({llm_consecutive_errors} consecutive), retrying"
                );
            }
        }
    };
    let round_duration_ms = round_start.elapsed().as_millis() as u64;

    // 推理摘要必须在 match 前取出：`result` 之后会被 move 分解
    let reasoning = reasoning_summaries(&result);

    match result {
        ThinkResult::Final { content, usage, .. } => {
            // 累计 token 用量
            total_input_tokens = total_input_tokens.saturating_add(usage.input_tokens);
            total_output_tokens = total_output_tokens.saturating_add(usage.output_tokens);
            // 上下文长度：本轮实际送进模型的 prompt token 数。
            // 纯内存指标（不入统计表），每轮覆盖，按 run 所属通路写入各自槽。
            AgentRuntimeStateManager::global().record_context_length_in(
                &d.agent.po.id,
                lane_of_scene(d.scene),
                usage.input_tokens,
            );
            // 上报最终轮运行时快照
            if let Some(tr) = d.think_runtime.as_ref() {
                tr.report_round(
                    &d.trace_id,
                    d.scene,
                    d.wake_rounds(round),
                    d.max_rounds,
                    total_input_tokens,
                    total_output_tokens,
                    total_input_tokens.saturating_add(total_output_tokens),
                    total_tool_calls,
                );
                tr.finish();
            }
            // 发布 ThinkRoundEvent（无工具调用，最终轮）
            let _ = crate::pkg::aop::publish(
                &ctx,
                ThinkRoundEvent::new(
                    &d.agent.po.id,
                    &d.trace_id,
                    d.scene.as_str(),
                    d.wake_round_index(round),
                    round_duration_ms,
                    false,
                    0,
                )
                .with_model_usage(d.model_provider_id.clone(), d.model_name.clone(), &usage)
                .with_context_threshold(context_threshold_for(&d.agent.po.id, d.scene))
                .with_context(
                    ctx.organization_id().cloned(),
                    ctx.user_id().cloned(),
                    ctx.task_id().cloned(),
                    ctx.project_id().cloned(),
                ),
            )
            .await;

            // 细节层：把本轮推理 / 输出推给专注浮层（不进消息库）
            publish_think_output(d, &ctx, round, &reasoning, Some(content.as_str())).await;

            // 策略裁决交给 evaluate：这里只登记本轮产出
            let mut state = lock(&d.state)?;
            state.trace_rounds.push(build_trace_round(
                d.wake_round_index(round),
                assistant_preview(&content),
                reasoning,
                Vec::new(),
                usage.input_tokens,
                usage.output_tokens,
                usage.cached_tokens,
                usage.reasoning_tokens,
                round_duration_ms,
                round_call_options.thinking_intensity,
            ));
            state.messages = messages;
            state.total_input_tokens = total_input_tokens;
            state.total_output_tokens = total_output_tokens;
            state.total_tool_calls = total_tool_calls;
            state.tool_call_counts = tool_call_counts;
            state.llm_consecutive_errors = llm_consecutive_errors;
            state.last_round = round;
            state.last_input_tokens = usage.input_tokens;
            state.output_kind = Some(OutputKind::Final);
            state.final_content = Some(content);
            Ok(NodeSignal::Yield(SIGNAL_FINAL.to_string()).into())
        }
        ThinkResult::ToolCall {
            content,
            tool_calls,
            usage,
            reasoning_items,
        } => {
            let tc_count = tool_calls.len();
            total_tool_calls = total_tool_calls.saturating_add(tc_count);
            total_input_tokens = total_input_tokens.saturating_add(usage.input_tokens);
            total_output_tokens = total_output_tokens.saturating_add(usage.output_tokens);
            // 上下文长度：本轮实际送进模型的 prompt token 数（同上，每轮覆盖，按通路写）
            AgentRuntimeStateManager::global().record_context_length_in(
                &d.agent.po.id,
                lane_of_scene(d.scene),
                usage.input_tokens,
            );
            // 按工具名累计调用次数（无进展检测数据源）
            for tc in &tool_calls {
                *tool_call_counts.entry(tc.name.clone()).or_insert(0) += 1;
            }
            // 本轮新增消息起点：必须在 push 之前取，push 会 move 掉 content / tool_calls
            let round_start_idx = messages.len();
            let digest_assistant_text = content.clone();
            // 轨迹用的助手文本预览（digest_assistant_text 稍后会被移入 state）
            let digest_assistant_text_for_trace =
                assistant_preview(digest_assistant_text.as_deref().unwrap_or_default());
            // usage 之后会被移入 state，token 数值先取出来给轨迹用
            let (
                round_input_tokens,
                round_output_tokens,
                round_cached_tokens,
                round_reasoning_tokens,
            ) = (
                usage.input_tokens,
                usage.output_tokens,
                usage.cached_tokens,
                usage.reasoning_tokens,
            );
            // 细节层：本轮推理 / 助手文本推给专注浮层（工具结果由 dispatch 另行上报）
            publish_think_output(d, &ctx, round, &reasoning, content.as_deref()).await;
            // 待执行的工具：先记 pending，dispatch 执行后回填 call_id / status / result
            let tool_traces: Vec<crate::service::domain::runtime::think_trace::ThinkTraceToolCall> =
                tool_calls.iter().map(pending_tool_trace).collect();
            // Responses 协议：模型本轮产出的推理项必须原样回传给下一轮
            // （部分推理模型强制要求，否则 400）。顺序排在助手消息之前，
            // 与 Responses 的 output 数组顺序（reasoning → message / function_call）一致。
            for item in reasoning_items {
                messages.push(ChatMessage::reasoning(item));
            }
            // 追加助手消息（含 tool_calls），让模型在下一轮看到自己发起的调用
            messages.push(ChatMessage::Assistant {
                content,
                tool_calls: Some(tool_calls.clone()),
            });

            let last_input_tokens = usage.input_tokens;
            let mut state = lock(&d.state)?;
            state.messages = messages;
            state.total_input_tokens = total_input_tokens;
            state.total_output_tokens = total_output_tokens;
            state.total_tool_calls = total_tool_calls;
            state.tool_call_counts = tool_call_counts;
            state.llm_consecutive_errors = llm_consecutive_errors;
            state.consecutive_tool_rounds = state.consecutive_tool_rounds.saturating_add(1);
            state.round_start_idx = round_start_idx;
            state.pending_assistant_text = digest_assistant_text;
            state.pending_usage = Some(usage);
            state.pending_round_duration_ms = round_duration_ms;
            state.trace_rounds.push(build_trace_round(
                d.wake_round_index(round),
                digest_assistant_text_for_trace,
                reasoning,
                tool_traces,
                round_input_tokens,
                round_output_tokens,
                round_cached_tokens,
                round_reasoning_tokens,
                round_duration_ms,
                round_call_options.thinking_intensity,
            ));
            state.pending_tool_calls = tool_calls;
            state.last_round = round;
            state.last_input_tokens = last_input_tokens;
            state.output_kind = Some(OutputKind::ToolCalls);
            Ok(NodeSignal::Yield(SIGNAL_TOOL_CALLS.to_string()).into())
        }
    }
}

// ==================== dispatch ====================

/// 反射场景的工具调用取宿主持有的最新产物对局变量。
///
/// 大脑可能在同一次思考里先写 `artifact.json` 并注册刷新，再立刻调用带
/// `header_injections` / `env_injections` 的工具；若只用生命周期开始时的
/// `turn.ctx`，拿到的 match_vars 会落后于刚写入的产物。非反射场景或无快照时
/// 原样返回 ctx。
fn reflex_tool_ctx(ctx: &RequestContext, scene: ThinkingScene) -> RequestContext {
    if scene != ThinkingScene::Reflex {
        return ctx.clone();
    }
    let Some(agent_id) = ctx.agent_id.as_deref() else {
        return ctx.clone();
    };
    let Some(artifact) =
        crate::service::domain::runtime::soma_business::ReflexHost::global().artifact(agent_id)
    else {
        return ctx.clone();
    };
    if artifact.match_vars == *ctx.match_vars() {
        return ctx.clone();
    }
    ctx.to_builder().match_vars(artifact.match_vars).build()
}

/// dispatch 的取消出口：回填轨迹 → `ThinkLoopResult::Cancelled` → `SIGNAL_CANCELLED`
///
/// 调用前 `messages` / `trace_tool_calls` 已从 `RoundState` 取出（dispatch 开头
/// `std::mem::take`）；这里把它们原样带回结果。`total_rounds` 取 `wake_rounds(round)`
/// （1 基 · 已开始轮次数），与 run_think 的 LLM-await 取消分支同口径。
fn dispatch_cancelled(
    d: &Arc<RoundDeps>,
    messages: Vec<ChatMessage>,
    trace_tool_calls: Vec<crate::service::domain::runtime::think_trace::ThinkTraceToolCall>,
    round: usize,
) -> Result<NodeOutcome> {
    let mut state = lock(&d.state)?;
    if let Some(trace_round) = state.trace_rounds.last_mut() {
        trace_round.tool_calls = trace_tool_calls;
    }
    state.result = Some(ThinkLoopResult::Cancelled {
        messages,
        total_rounds: d.wake_rounds(round),
    });
    Ok(NodeSignal::Yield(SIGNAL_CANCELLED.to_string()).into())
}

/// 执行本轮工具调用，并完成进度快照 / 事件 / 疲劳提示 / 运行时快照
async fn run_dispatch(deps: &Arc<RoundDeps>) -> Result<NodeOutcome> {
    let d = deps;
    let ctx = d.ctx.clone();

    let (
        mut messages,
        mut trace_tool_calls,
        pending_tool_calls,
        round_start_idx,
        round,
        round_duration_ms,
        digest_assistant_text,
        usage,
        total_input_tokens,
        total_output_tokens,
        total_tool_calls,
        consecutive_tool_rounds,
        nudge_injected,
    ) = {
        let mut state = lock(&d.state)?;
        (
            std::mem::take(&mut state.messages),
            // 本轮工具调用轨迹取出后本地回填，执行期间不持锁
            state
                .trace_rounds
                .last_mut()
                .map(|trace_round| std::mem::take(&mut trace_round.tool_calls))
                .unwrap_or_default(),
            std::mem::take(&mut state.pending_tool_calls),
            state.round_start_idx,
            state.last_round,
            state.pending_round_duration_ms,
            state.pending_assistant_text.take(),
            state.pending_usage.take(),
            state.total_input_tokens,
            state.total_output_tokens,
            state.total_tool_calls,
            state.consecutive_tool_rounds,
            state.nudge_injected,
        )
    };

    let tc_count = pending_tool_calls.len();
    // 进度快照统计的是「尝试过哪些工具」：执行失败与工具不存在同样要计入
    let mut round_tool_names: Vec<String> = Vec::with_capacity(tc_count);

    // 取消信号订阅（watch 通道）：每个工具的 await 与「取消」竞争 —— 取消赢立即
    // 退出，不再等工具返回（**不 kill 进程**：shell_exec 没有 kill_on_drop，drop 掉
    // future 只是放弃等待，子进程继续跑）。think_runtime 为 None（无信号源）时
    // race_cancel 退化为直接 await，行为不变。
    let mut cancel_watch = d.think_runtime.as_ref().map(|tr| tr.cancel_watch());

    for (trace_idx, tc) in pending_tool_calls.into_iter().enumerate() {
        // 沉淀/压缩场景：拦截对 settle_memory 的递归调用。
        //
        // `settle_memory` 会直接触发一整套 sleep_and_settle，在沉淀或压缩
        // 循环里再调它属于自我递归（一次压缩可能放大成 N 次完整沉淀）。
        // 这里选择「运行时拦截」而非收窄工具白名单：工具仍对其他场景可见，
        // 且拦截时能即时给模型一句可理解的反馈，比静默过滤更容易让它改道。
        if is_recursive_settle_call(d.scene, &tc.name) {
            log_info!(
                &ctx,
                "think_loop",
                "blocked recursive {} call in scene={}",
                tc.name,
                d.scene.as_str()
            );
            messages.push(ChatMessage::tool(
                tc.id,
                "你当前已经在沉淀/压缩流程中，无需再调用 settle_memory —— \
                 重复调用会嵌套触发新的沉淀循环。\
                 请直接继续当前任务（完成当前工作后输出 Final 文本结束）。"
                    .to_string(),
            ));
            mark_trace_tool(
                &mut trace_tool_calls,
                trace_idx,
                None,
                "blocked",
                Some("已拦截：沉淀/压缩流程内不允许递归调用 settle_memory".to_string()),
            );
            continue;
        }
        // 沉淀场景：拦截往待沉淀队列写新短期记忆。
        //
        // 待沉淀队列是本轮的**输入**：框架刚把本批标记 Settled，若模型又写一条，
        // 回环的 `prepare` 会立刻取到它 → 队列永远扫不空，最终打满
        // `MAX_SETTLE_BATCHES` 并触发整轮重投（实测把一次夜间沉淀拖成 520 轮
        // 模型调用、持续 2.5 小时）。与上面同样选择运行时拦截：工具在其它场景
        // （主循环 / 压缩）必须可用，且拦截能把「产出该进图谱」即时告诉模型。
        if is_settle_queue_write(d.scene, &tc.name) {
            log_info!(
                &ctx,
                "think_loop",
                "blocked short-term write tool {} in scene={}",
                tc.name,
                d.scene.as_str()
            );
            messages.push(ChatMessage::tool(
                tc.id,
                "沉淀期间不要写新的短期记忆：待沉淀队列是本轮沉淀的输入，再写一条会让\
                 队列永远排不空。请把这次沉淀的结论写进知识图谱\
                 （save_long_term_memory / update_memory）或沉淀成技能；\
                 本次沉淀的 Trace 由框架记录，无需另记摘要。"
                    .to_string(),
            ));
            mark_trace_tool(
                &mut trace_tool_calls,
                trace_idx,
                None,
                "blocked",
                Some("已拦截：沉淀期间禁止写入新的短期记忆（防止待沉淀队列自续料）".to_string()),
            );
            continue;
        }
        round_tool_names.push(tc.name.clone());
        // 回站匹配必须与出站（ToolDescriptor::from → to_wire_tool_name）同一函数：
        // 模型回传的是 wire name，不是 DB 显示名。
        match d
            .agent
            .tools()
            .iter()
            .find(|t| common::llm_schema::to_wire_tool_name(&t.po.id) == tc.name)
        {
            Some(tool) => {
                // 意图识别 / 压缩 / 总结退出：工具描述符与主循环完全一致（否则请求
                // 前缀在 tools 段就分叉，prompt cache 整段失配），允许集合改在
                // 「调用时」拦截。被拦的调用不执行任何副作用，只回一条 tool message。
                if scene_blocks_tool(d.scene, &tool.po.get_tags()) {
                    log_info!(
                        &ctx,
                        "think_loop",
                        "blocked tool {} in scene={}",
                        tc.name,
                        d.scene.as_str()
                    );
                    messages.push(ChatMessage::tool(tc.id, blocked_tool_message(d.scene)));
                    mark_trace_tool(
                        &mut trace_tool_calls,
                        trace_idx,
                        None,
                        "blocked",
                        Some(format!("已拦截：{}阶段不允许执行该工具", d.scene.as_str())),
                    );
                    continue;
                }
                // 取消信号已到（上一工具返回后 / 两工具之间）：本轮剩余工具不再发起。
                // 轮首检查（run_think 开头）只在每轮起点生效，同一轮里的第二个工具
                // 要靠这里兜住 —— 取消后不再产生新的工具副作用。
                if d.think_runtime.as_ref().is_some_and(|tr| tr.is_cancelled()) {
                    log_info!(
                        &ctx,
                        "think_loop",
                        "cancel signal detected before tool={} at round={}, skipping remaining tools",
                        tc.name,
                        d.wake_rounds(round)
                    );
                    return dispatch_cancelled(d, messages, trace_tool_calls, round);
                }
                let tool_ctx = reflex_tool_ctx(&ctx, d.scene);
                // 预分配 call_id：in-flight 行动槽必须在进入 await **之前** 就能写出
                // call_id（取消时按它精确过滤进程 registry —— shell_exec 的进程条目
                // 用的就是 ctx.tool_call_id()）。`tool_call_id_preallocated` 标记让
                // DAO 跳过「业务指定 call_id」的幂等查重（全新 UUID 必不命中，
                // 查一次只是白扫 sidecar 索引）。
                let call_id = common::new_id!(ToolCall);
                let tool_ctx = tool_ctx
                    .to_builder()
                    .tool_call_id(call_id.clone())
                    .tool_call_id_preallocated(true)
                    .build();
                // 进 await 前写 in-flight 行动槽：record_round 在整轮 dispatch 完才写，
                // 中途取消读不到「当前行动」，只能提前写。
                if let Some(tr) = d.think_runtime.as_ref() {
                    tr.set_in_flight(crate::pkg::agent_runtime_state::InFlightAction {
                        call_id: call_id.clone(),
                        tool_name: tc.name.clone(),
                        args_preview: super::state::tool_arguments_preview(&tc.arguments),
                        started_at: common::constants::utils::current_timestamp_ms() as u64,
                    });
                }
                let call_future = async {
                    match tool.po.control_mode {
                        common::enums::tool::ControlMode::Auto => {
                            d.domain.call_tool(tool_ctx, tool, tc.arguments).await
                        }
                        common::enums::tool::ControlMode::Manual => {
                            d.domain
                                .dispatch_manual_tool(tool_ctx, tool, tc.arguments)
                                .await
                        }
                    }
                };
                let raced = race_cancel(cancel_watch.as_mut(), call_future).await;
                let Some(call_result) = raced else {
                    // 取消赢（biased：两路同时就绪时取消优先）→ **不 kill 进程**：
                    // shell_exec 没有 kill_on_drop，drop 掉 future 只是放弃等待，
                    // 子进程继续跑（registry 仍 Running，shell_status / shell_kill
                    // 可用；退出后由 refresh 探活补 mark_exited）。in-flight 槽**不清**：
                    // 留给 consolidate 的取消提示消息读。
                    log_info!(
                        &ctx,
                        "think_loop",
                        "cancel signal won during tool await at round={}, tool={} (call_id={}), exiting loop without killing process",
                        d.wake_rounds(round),
                        tc.name,
                        call_id
                    );
                    mark_trace_tool(
                        &mut trace_tool_calls,
                        trace_idx,
                        Some(call_id.clone()),
                        "cancelled",
                        Some(
                            "已取消：未等待该工具返回；进程未终止（可用 shell_status / shell_kill 管理）"
                                .to_string(),
                        ),
                    );
                    return dispatch_cancelled(d, messages, trace_tool_calls, round);
                };
                // 工具已返回：清 in-flight 槽（按 call_id 条件清，只清自己那条）
                if let Some(tr) = d.think_runtime.as_ref() {
                    tr.clear_in_flight(&call_id);
                }
                match call_result {
                    Ok(result) => {
                        // call_id 是 think trace → tool_tracing 的关联键
                        let call_id = result.trace_ref.call_id.clone();
                        let content = format!("{}", result.result);
                        mark_trace_tool(
                            &mut trace_tool_calls,
                            trace_idx,
                            Some(call_id),
                            "ok",
                            Some(tool_result_preview(&content)),
                        );
                        messages.push(ChatMessage::tool(tc.id, content));
                        // 收集本轮产出的附件 / 产物：final 正文若漏写引用，消费端据此
                        // 查漏补缺（见 runtime::collected）。非产出型
                        // 工具返回空，零开销。
                        //
                        // 写入图级运行总线的收集器，而不是进程级表：它在进入图
                        // 之前创建、随唤醒结果移交给消费侧，所有权一路显式。
                        // 内部小循环（compact / intent / settle）无 runtime：其产出
                        // 本就不作为交付物，跳过写入与原先「自建后丢弃」等价。
                        let produced = crate::service::domain::runtime::collected::collect_produced(
                            &tool.po.id,
                            &result.result,
                        );
                        if !produced.is_empty()
                            && let Some(runtime) = &d.runtime
                        {
                            runtime.record_resources(produced);
                        }
                    }
                    Err(e) => {
                        let content = format!("Error: {}", e);
                        mark_trace_tool(
                            &mut trace_tool_calls,
                            trace_idx,
                            None,
                            "error",
                            Some(tool_result_preview(&content)),
                        );
                        messages.push(ChatMessage::tool(tc.id, content));
                    }
                }
            }
            None => {
                let content = format!("Error: tool {} not found", tc.name);
                mark_trace_tool(
                    &mut trace_tool_calls,
                    trace_idx,
                    None,
                    "not_found",
                    Some(tool_result_preview(&content)),
                );
                messages.push(ChatMessage::tool(tc.id, content));
            }
        }
    }

    // 记录本轮进度到快照。
    //
    // 位置刻意选在「工具执行完、策略评估前」：上下文溢出检测与策略
    // 命中（轮次耗尽 / token 预算 / 无进展）都会立即终止，
    // 放在这里才能保证每一轮已完成的工具调用都不漏记。
    if let Some(progress) = &d.progress {
        progress.record_round(RoundDigest {
            round: d.wake_rounds(round),
            assistant_text: digest_assistant_text,
            tool_names: round_tool_names,
            transcript: messages[round_start_idx..]
                .iter()
                .map(|m| m.to_summary_text(ROUND_DIGEST_MAX_CONTENT))
                .collect(),
        });
    }

    // 发布 ThinkRoundEvent（有工具调用）
    let _ = crate::pkg::aop::publish(
        &ctx,
        ThinkRoundEvent::new(
            &d.agent.po.id,
            &d.trace_id,
            d.scene.as_str(),
            d.wake_round_index(round),
            round_duration_ms,
            true,
            tc_count,
        )
        .with_model_usage(
            d.model_provider_id.clone(),
            d.model_name.clone(),
            &usage.unwrap_or_default(),
        )
        .with_context_threshold(context_threshold_for(&d.agent.po.id, d.scene))
        .with_context(
            ctx.organization_id().cloned(),
            ctx.user_id().cloned(),
            ctx.task_id().cloned(),
            ctx.project_id().cloned(),
        ),
    )
    .await;

    // 疲劳提示：连续多轮只调工具不给最终回复时，注入 System 提醒给模型一次自纠机会
    // （只注入一次，避免 System 消息堆积）
    let mut nudge_injected = nudge_injected;
    if consecutive_tool_rounds >= TOOL_NUDGE_AFTER_CONSECUTIVE_ROUNDS && !nudge_injected {
        log_info!(
            &ctx,
            "think_loop",
            "no final response for {} consecutive tool rounds, injecting nudge",
            consecutive_tool_rounds
        );
        messages.push(ChatMessage::system(format!(
            "【系统提醒】你已经连续 {} 轮调用工具但尚未给出最终回复。请立即评估当前进度：\n\
             1. 如果已有足够信息，直接输出最终文本回复用户，不要再调用任何工具；\n\
             2. 如果任务确实无法完成（如检索始终无结果），直接向用户坦诚说明情况并停止；\n\
             3. 不要再继续重复或无意义的工具调用。",
            consecutive_tool_rounds
        )));
        nudge_injected = true;
    }

    // 上报运行时快照（每轮都更新，供前端实时查询）
    if let Some(tr) = d.think_runtime.as_ref() {
        tr.report_round(
            &d.trace_id,
            d.scene,
            d.wake_rounds(round),
            d.max_rounds,
            total_input_tokens,
            total_output_tokens,
            total_input_tokens.saturating_add(total_output_tokens),
            total_tool_calls,
        );
    }

    let mut state = lock(&d.state)?;
    // 工具结果回填到 think 节点创建的那条轮级轨迹（与本轮 pending_tool_calls 同序）
    if let Some(trace_round) = state.trace_rounds.last_mut() {
        trace_round.tool_calls = trace_tool_calls;
    }
    state.messages = messages;
    state.nudge_injected = nudge_injected;
    Ok(NodeSignal::Done.into())
}

// ==================== reflect ====================

/// 同一工具累计调用达到该次数即视为可能陷入重复路径
///
/// 与 `TOOL_NUDGE_AFTER_CONSECUTIVE_ROUNDS`（连续 8 轮只调工具的全局疲劳提示）
/// 互补：这里按工具维度更早介入，且每个工具只提示一次。
const REFLECT_REPEAT_THRESHOLD: usize = 3;

/// 找出值得「换方向」的工具：累计次数达阈值且尚未自省过
///
/// 排序保证提示文案与自省记录稳定（次数降序，同次数按名字升序）。
fn reflect_targets(state: &RoundState) -> Vec<(String, usize)> {
    let mut targets: Vec<(String, usize)> = state
        .tool_call_counts
        .iter()
        .filter(|(name, count)| {
            **count >= REFLECT_REPEAT_THRESHOLD && !state.reflected_tools.contains(*name)
        })
        .map(|(name, count)| (name.clone(), *count))
        .collect();
    targets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    targets
}

/// 复用主循环上下文的场景（意图 / 压缩 / 总结退出）的工具拦截判定
///
/// 两阶段工具描述符必须完全一致（否则请求前缀不同，prompt cache 不命中），
/// 所以允许集合改在**调用时**判定：命中拦截就回 tool message，不执行副作用。
fn scene_blocks_tool(scene: ThinkingScene, tags: &[String]) -> bool {
    matches!(
        scene,
        ThinkingScene::IntentAnalyze | ThinkingScene::Compact | ThinkingScene::Summary
    ) && !scene.is_tool_allowed(tags)
}

/// 场景拦截后回给模型的 tool message（场景不同，引导模型做的事也不同）
fn blocked_tool_message(scene: ThinkingScene) -> String {
    match scene {
        ThinkingScene::IntentAnalyze => {
            "当前是审题阶段（IntentAnalyze），该工具不可执行，也没有产生任何副作用。\
             请只使用理解类工具（检索 / 记忆 / 神经技能），继续完成理解后输出 \
             INTENT_ANALYSIS JSON。"
        }
        ThinkingScene::Summary => {
            "当前是总结退出阶段（Summary），该工具不可执行，也没有产生任何副作用。\
             请直接输出本轮工作摘要与用户可见的收尾回复。"
        }
        _ => {
            "当前是上下文压缩阶段（Compact），该工具不可执行，也没有产生任何副作用。\
             请只输出压缩后的短期记忆摘要。"
        }
    }
    .to_string()
}

/// 自省节点：把「别再重复同一个工具」的提示注入下一轮上下文
///
/// 纯确定性、零 LLM 调用：只在 evaluate 已判定值得自省时进入，
/// 因此不会增加任何额外模型成本。每个工具只提示一次，防止 System 消息堆积。
fn run_reflect(deps: &Arc<RoundDeps>) -> Result<NodeOutcome> {
    let d = deps;
    let mut state = lock(&d.state)?;
    let targets = reflect_targets(&state);
    if targets.is_empty() {
        // 防御：evaluate 已确认非空才发 reflect 信号，正常不会走到这里
        return Ok(NodeSignal::Yield(SIGNAL_REDIRECT.to_string()).into());
    }

    let round = state.last_round;
    let summary = targets
        .iter()
        .map(|(name, count)| format!("{name}（{count} 次）"))
        .collect::<Vec<_>>()
        .join("、");
    log_info!(
        &d.ctx,
        "think_loop",
        "reflect: repeated tool calls at round={}: {}",
        d.wake_rounds(round),
        summary
    );

    state.messages.push(ChatMessage::system(format!(
        "【系统提醒】检测到以下工具被反复调用：{summary}。请先判断是否陷入了重复路径：\n\
         1. 如果这些调用没有带来新信息，请换一种工具，或换一个检索/执行方向；\n\
         2. 如果已有足够信息，直接输出最终回复，不要再调用这些工具；\n\
         3. 如果确实无法推进，向用户说明卡点与已尝试过的方案。"
    )));
    for (name, _) in &targets {
        state.reflected_tools.insert(name.clone());
    }
    Ok(NodeSignal::Yield(SIGNAL_REDIRECT.to_string()).into())
}

// ==================== evaluate ====================

/// 给本轮轨迹补上裁决结果（前端据此显示 final / continue / reflect / exit）
fn set_trace_decision(state: &mut RoundState, decision: &str) {
    if let Some(trace_round) = state.trace_rounds.last_mut() {
        trace_round.decision = Some(decision.to_string());
    }
}

/// 统一策略裁决：final 与 tool_calls 两套指标，命中即退出，否则继续下一轮
async fn run_evaluate(deps: &Arc<RoundDeps>) -> Result<NodeOutcome> {
    let d = deps;
    // 持锁部分收进独立作用域：MutexGuard 不得跨 await，否则节点 future 非 Send
    let (triggered, finished_round, signal, metrics) = {
        let mut state = lock(&d.state)?;
        let Some(kind) = state.output_kind else {
            // 防御：evaluate 只由 think / dispatch 的确定信号进入，正常不会走到这里
            return Ok(NodeSignal::Yield(SIGNAL_EXIT.to_string()).into());
        };

        let round = state.last_round;
        // 唤醒级口径：轮次 / token / 时长都带上前几个周期的已用量
        let local_tokens = state
            .total_input_tokens
            .saturating_add(state.total_output_tokens);
        d.sync_usage(d.wake_rounds(round), local_tokens);
        let metrics = round_metrics(
            d.wake_rounds(round),
            d.max_rounds,
            d.wake_elapsed_secs(),
            d.wake_tokens(local_tokens),
            state.last_input_tokens,
            &state.tool_call_counts,
            state.llm_consecutive_errors,
        )
        .with("output_kind", kind.as_str());

        // 工具轮没有 Final 内容：显式传 None，避免任何历史残留影响策略映射
        let final_content = match kind {
            OutputKind::Final => state.final_content.clone(),
            OutputKind::ToolCalls => None,
        };
        let (exit, triggered) = policy_exit(
            &d.ctx,
            d.policy.as_deref(),
            &metrics,
            &state.messages,
            d.wake_rounds(round),
            state.last_input_tokens,
            final_content,
        );

        // 先把裁决与出口信号算成一对值，再统一写回轨迹。
        // 收在一处是为了让「本轮定型」只有一个出口——逐轮增量落盘（见函数尾部）
        // 才不会因为分支各自 return 而漏记某一轮。
        let (decision, signal): (&str, &str) = match kind {
            OutputKind::Final => {
                state.result = Some(match exit {
                    Some(exit) => exit,
                    None => {
                        // fail-safe：自定义策略组未含 final_answer 时保持原行为
                        let content = state.final_content.clone().unwrap_or_default();
                        let messages = std::mem::take(&mut state.messages);
                        ThinkLoopResult::Final {
                            content,
                            messages,
                            rounds_used: d.wake_rounds(round),
                        }
                    }
                });
                ("final", SIGNAL_EXIT)
            }
            OutputKind::ToolCalls => {
                if let Some(exit) = exit {
                    state.result = Some(exit);
                    ("exit", SIGNAL_EXIT)
                } else if d.enable_reflect && !reflect_targets(&state).is_empty() {
                    // 重复调用同一工具：插入自省节点，下一轮换方向
                    log_info!(
                        &d.ctx,
                        "think_loop",
                        "evaluate: repeated tools detected at round={}, entering reflect",
                        d.wake_rounds(round)
                    );
                    ("reflect", SIGNAL_REFLECT)
                } else {
                    ("continue", SIGNAL_CONTINUE)
                }
            }
        };

        set_trace_decision(&mut state, decision);
        // 本轮明细至此定型（assistant 文本 / reasoning / 工具结果 / 裁决齐备）
        let finished_round = state.trace_rounds.last().cloned();
        (triggered, finished_round, signal, metrics)
    }; // state 在此离开作用域，MutexGuard 不跨下面的 await

    // 写盘是同步 I/O，不持锁；前端在 run 未结束时也能看到已完成轮次
    if let Some(round_trace) = finished_round {
        super::runner::append_partial_round(d, &round_trace);
    }

    // 锁已释放：发策略执行事件（含未命中），落库由 consumer 负责
    if let Some(p) = d.policy.as_deref() {
        publish_policy_exec(&d.ctx, p, &metrics, &triggered).await;
    }

    Ok(NodeSignal::Yield(signal.to_string()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 非反射场景不读反射产物快照，原样保留调用方 ctx（含 match_vars）
    #[tokio::test]
    async fn reflex_tool_ctx_keeps_other_scenes_untouched() {
        crate::pkg::storage::test_support::init_for_test().await;
        let vars = std::collections::BTreeMap::from([("token".to_string(), "k".to_string())]);
        let ctx = RequestContext::builder()
            .agent_id("agent-1")
            .match_vars(vars.clone())
            .build();
        let refreshed = reflex_tool_ctx(&ctx, ThinkingScene::IntentAnalyze);
        assert_eq!(refreshed.match_vars(), &vars);
    }

    /// 达到阈值且未自省过的工具才进自省名单；自省过的工具不重复提示
    #[test]
    fn reflect_targets_picks_repeated_unreflected_tools() {
        let mut state = RoundState::new(vec![ChatMessage::system("hello")]);
        state.tool_call_counts.insert("search".to_string(), 3);
        state.tool_call_counts.insert("calc".to_string(), 2);

        assert_eq!(
            reflect_targets(&state),
            vec![("search".to_string(), 3)],
            "只有达到阈值且未自省的工具入选"
        );

        state.reflected_tools.insert("search".to_string());
        assert!(reflect_targets(&state).is_empty(), "同一工具只提示一次");
    }

    /// 意图 / 压缩 / 总结退出都复用主循环的工具 schema，执行集合改在调用时拦截
    #[test]
    fn reused_context_scenes_block_tools_at_call_time() {
        assert!(scene_blocks_tool(
            ThinkingScene::IntentAnalyze,
            &["tool_management".to_string()]
        ));
        assert!(!scene_blocks_tool(
            ThinkingScene::IntentAnalyze,
            &["search".to_string()]
        ));
        // 压缩只放通 neural / memory
        assert!(scene_blocks_tool(
            ThinkingScene::Compact,
            &["tool_management".to_string()]
        ));
        assert!(!scene_blocks_tool(
            ThinkingScene::Compact,
            &["memory".to_string()]
        ));
        // 总结退出放通消息 / 任务管理，但不放通执行类工具
        assert!(!scene_blocks_tool(
            ThinkingScene::Summary,
            &["messaging".to_string()]
        ));
        assert!(scene_blocks_tool(
            ThinkingScene::Summary,
            &["tool_management".to_string()]
        ));
        // 主循环不受影响
        assert!(!scene_blocks_tool(
            ThinkingScene::Awaken,
            &["tool_management".to_string()]
        ));
    }

    /// 拦截文案按场景区分，引导模型走对应的收尾动作
    #[test]
    fn blocked_tool_message_matches_scene() {
        assert!(blocked_tool_message(ThinkingScene::IntentAnalyze).contains("INTENT_ANALYSIS"));
        assert!(blocked_tool_message(ThinkingScene::Summary).contains("收尾回复"));
        assert!(blocked_tool_message(ThinkingScene::Compact).contains("短期记忆摘要"));
    }
}
