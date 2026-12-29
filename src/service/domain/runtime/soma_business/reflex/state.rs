//! 反射通路的共享状态与 Agent 级会话状态（Soma 组件与宿主共用）
//!
//! - [`ReflexShared`]：宿主注入的端口（旁路大脑 / 决策 / 拉取 / 产物仓储）与产物缓存、
//!   会话绑定、流式指导锚点、AOP 输入输出句柄；Soma 的处理器 / 传感器 / 效应器只读
//!   这些句柄，不反向持有宿主。
//! - [`ReflexAgentState`]：一次反射会话内的运行态（会话 ID、策略轮次、判重表、抽样
//!   时钟等），由 [`ReflexProcessor`](super::processor::ReflexProcessor) 的会话持有，
//!   宿主按 Agent 查询 / 推进；生命周期与 `SomaSystem` 实例一致。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::id::TimeId;

use crate::models::reflex_artifact::{ReflexArtifact, ReflexPollSpec};
use crate::pkg::RequestContext;
use crate::pkg::aop::EventSink;
use crate::pkg::reflex::brain_report::BrainReportState;
use crate::pkg::reflex::bridge::{
    ReflexArtifactStore, ReflexBrainHook, ReflexDecisionHook, ReflexPollHook,
};
use crate::pkg::reflex::change_detector::ReflexChangeDetector;
use crate::pkg::reflex::context::ReflexContext;
use crate::pkg::reflex::decision::ReflexTraceContext;
use crate::pkg::reflex::decision_history::ReflexDecisionHistory;
use crate::pkg::reflex::hit_stats::ReflexHitStats;
use crate::pkg::reflex::poll_control::PollControl;
use crate::pkg::reflex::sample_clock::ReflexSampleClock;
use crate::pkg::reflex::stream::{GuidanceItem, GuidanceStream, SharedGuidanceStream};

/// 反射宿主注入的端口与共享缓存（由宿主持有 `Arc`，Soma 组件按需借用句柄）
pub(crate) struct ReflexShared {
    pub input_sink: Mutex<Option<EventSink>>,
    pub output_sink: Arc<Mutex<Option<EventSink>>>,
    pub brain_hook: Mutex<Option<Arc<dyn ReflexBrainHook>>>,
    pub decision_hook: Mutex<Option<Arc<dyn ReflexDecisionHook>>>,
    pub poll_hook: Mutex<Option<Arc<dyn ReflexPollHook>>>,
    pub artifact_store: Mutex<Option<Arc<dyn ReflexArtifactStore>>>,
    /// 进程内已解析的产物快照（key=agent_id）
    pub artifacts: Mutex<HashMap<String, ReflexArtifact>>,
    /// 会话绑定的任务上下文（key=agent_id）；随 enter_reflex 写入、stop 清除
    pub contexts: Mutex<HashMap<String, ReflexContext>>,
    /// 旁路大脑流式输入锚点（key=agent_id）：指导信号入队，单 worker drain
    pub guidance: Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
}

impl ReflexShared {
    pub(crate) fn new() -> Self {
        Self {
            input_sink: Mutex::new(None),
            output_sink: Arc::new(Mutex::new(None)),
            brain_hook: Mutex::new(None),
            decision_hook: Mutex::new(None),
            poll_hook: Mutex::new(None),
            artifact_store: Mutex::new(None),
            artifacts: Mutex::new(HashMap::new()),
            contexts: Mutex::new(HashMap::new()),
            guidance: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn output_sink(&self) -> Option<EventSink> {
        self.output_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn brain_hook(&self) -> Option<Arc<dyn ReflexBrainHook>> {
        self.brain_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn decision_hook(&self) -> Option<Arc<dyn ReflexDecisionHook>> {
        self.decision_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn poll_hook(&self) -> Option<Arc<dyn ReflexPollHook>> {
        self.poll_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn binding(&self, agent_id: &str) -> Option<ReflexContext> {
        self.contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned()
    }

    pub(crate) fn artifact(&self, agent_id: &str) -> Option<ReflexArtifact> {
        self.artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned()
    }

    /// 入队一条指导并尝试启动（或复用）旁路大脑 worker（退出复盘也走这里）
    pub(crate) fn enqueue_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: GuidanceItem,
    ) -> bool {
        let hook = self.brain_hook();
        enqueue_guidance_impl(&self.guidance, hook, ctx, agent_id, item)
    }
}

/// 取（或建）Agent 的流式输入锚点。锚点生命周期跟随进程，不随会话 stop 删除——
/// 退出时已启动的大脑思考仍在跑，需要继续从锚点读新消息直到完成。
pub(super) fn stream_for(
    guidance: &Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
    agent_id: &str,
) -> SharedGuidanceStream {
    let mut map = guidance.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        map.entry(agent_id.to_string())
            .or_insert_with(|| Arc::new(GuidanceStream::new())),
    )
}

/// 入队一条指导并在空闲时启动 worker。
///
/// 单飞：`try_start` 抢到权才 spawn，已有 worker 在跑时消息只进锚点，
/// 由 `run_think` 在下一轮 LLM 前 drain。worker 跑完一轮后回来看队列，
/// 有积压就接力下一轮，直到排空才 `finish()` 释放单飞标志。
pub(super) fn enqueue_guidance_impl(
    guidance: &Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
    hook: Option<Arc<dyn ReflexBrainHook>>,
    ctx: &RequestContext,
    agent_id: &str,
    item: GuidanceItem,
) -> bool {
    let stream = stream_for(guidance, agent_id);
    stream.push(item);
    if !stream.try_start() {
        return false;
    }
    let Some(hook) = hook else {
        stream.finish();
        return false;
    };
    let worker_ctx = ctx.clone();
    let worker_agent = agent_id.to_string();
    let worker_stream = Arc::clone(&stream);
    tokio::spawn(async move {
        loop {
            // 一次一轮：取首条作为本次指导，其余留在锚点里由 run_think 每轮注入。
            let Some(item) = worker_stream.drain_one() else {
                // 队列空：释放单飞标志后再确认一次，堵住「finish 与新消息入队」竞态。
                worker_stream.finish();
                if worker_stream.has_pending() && worker_stream.try_start() {
                    continue;
                }
                break;
            };
            // 本次 run 的入口消息锚点（按 run owner 归属）：真实消息级 guidance 带
            // trigger_message_id，内部指令（退出复盘等）不伪造锚点，沿用原 ctx。
            let item_ctx = if item.message_id.is_empty() {
                worker_ctx.clone()
            } else {
                worker_ctx
                    .to_builder()
                    .trigger_message_id(item.message_id.clone())
                    .build()
            };
            hook.handle_guidance(&item_ctx, &worker_agent, &item, &worker_stream)
                .await;
        }
    });
    true
}

/// 一次反射会话内的运行态（由 Soma 反射会话初始化，宿主按 Agent 读取 / 推进）
///
/// 与旧 `ReflexSession` 的共享句柄一一对应：策略轮次、判重表、命中聚合、抽样时钟、
/// 变化检测基线、场景计数都随会话（SomaSystem 实例）存活，不落全局表。
pub(crate) struct ReflexAgentState {
    pub agent_id: String,
    /// 会话级 trace run_id 的基线（策略轮次追加在其后）
    pub session_id: String,
    /// 策略周期轮次（1-based）：同一套规则 / 产物下所有反射与大脑判定共用
    /// `{session_id}_{round}` 作 trace run_id；大脑改完策略后 +1。
    pub strategy_round: AtomicUsize,
    /// 会话内已裁决次数（每次 decide 前 +1，作为 trace round 编号）
    pub decision_round: AtomicUsize,
    /// 本策略版本已反馈大脑的判重状态（按产物 build 分区）
    pub brain_report: Arc<Mutex<BrainReportState>>,
    /// 会话内命中聚合（每帧只改内存，收尾一次性落盘）
    pub hit_stats: Arc<ReflexHitStats>,
    /// 抽样节流时钟（3 秒窗口）
    pub sample_clock: Arc<ReflexSampleClock>,
    /// 明显变化检测基线（上一帧 kind / action）
    pub change_detector: Arc<ReflexChangeDetector>,
    /// 同场景连续问小脑计数
    pub decision_history: Arc<ReflexDecisionHistory>,
    /// 主动拉取节拍：传感器 task 与产物刷新共享
    pub poll_ctl: Arc<PollControl>,
    /// 当前生效的拉取配置（产物变更时整体替换，传感器每拍重读）
    pub poll_spec: Mutex<Option<ReflexPollSpec>>,
    /// 策略是否已编译就绪（未就绪时传感器照常接收信号，但不拉游戏帧）
    pub strategy_ready: AtomicBool,
}

impl ReflexAgentState {
    pub(crate) fn new(agent_id: &str, artifact: Option<&ReflexArtifact>) -> Self {
        let state = Self {
            agent_id: agent_id.to_string(),
            session_id: TimeId::generate().to_string(),
            strategy_round: AtomicUsize::new(1),
            decision_round: AtomicUsize::new(0),
            brain_report: Arc::new(Mutex::new(BrainReportState::default())),
            hit_stats: Arc::new(ReflexHitStats::new()),
            sample_clock: Arc::new(ReflexSampleClock::new()),
            change_detector: Arc::new(ReflexChangeDetector::new()),
            decision_history: Arc::new(ReflexDecisionHistory::new()),
            poll_ctl: Arc::new(PollControl::new()),
            poll_spec: Mutex::new(None),
            strategy_ready: AtomicBool::new(false),
        };
        // 已有编译快照才放行游戏帧拉取；新会话先等大脑写策略，避免空转帧。
        state.update_poll_spec(artifact.and_then(|artifact| artifact.poll.clone()));
        state.set_strategy_ready(artifact.is_some_and(|artifact| artifact.has_compiled_snapshot()));
        state
    }

    /// 当前策略轮次的 trace run_id：基线 + `_` + 轮次
    pub(crate) fn current_run_id(&self) -> String {
        format!(
            "{}_{}",
            self.session_id,
            self.strategy_round.load(Ordering::Relaxed)
        )
    }

    /// 本次决策的 trace 定位（推进会话内决策轮次，1-based）
    pub(crate) fn trace_context(&self, sample_due: bool) -> ReflexTraceContext {
        ReflexTraceContext {
            session_id: self.session_id.clone(),
            run_id: self.current_run_id(),
            round: self.decision_round.fetch_add(1, Ordering::Relaxed) + 1,
            hit_stats: Arc::clone(&self.hit_stats),
            sample_due,
            change_detector: Arc::clone(&self.change_detector),
            decision_history: Arc::clone(&self.decision_history),
            brain_report: Arc::clone(&self.brain_report),
        }
    }

    /// 会话收尾时的 trace 快照（不推进轮次；判重句柄用空表，避免收尾再改状态）
    pub(crate) fn trace_snapshot(&self) -> ReflexTraceContext {
        ReflexTraceContext {
            session_id: self.session_id.clone(),
            run_id: self.current_run_id(),
            round: self.decision_round.load(Ordering::Relaxed),
            hit_stats: Arc::clone(&self.hit_stats),
            sample_due: false,
            change_detector: Arc::clone(&self.change_detector),
            decision_history: Arc::new(ReflexDecisionHistory::new()),
            brain_report: Arc::new(Mutex::new(BrainReportState::default())),
        }
    }

    /// 产物变更时替换拉取配置并唤醒节拍：新间隔下一拍生效
    pub(crate) fn update_poll_spec(&self, spec: Option<ReflexPollSpec>) {
        let interval = spec
            .as_ref()
            .filter(|spec| spec.is_actionable())
            .map(|spec| spec.effective_interval_ms())
            .unwrap_or(0);
        *self.poll_spec.lock().unwrap_or_else(|e| e.into_inner()) = spec;
        self.poll_ctl.update_interval(interval);
    }

    /// 策略编译就绪后置位：传感器从下一拍起开始拉游戏帧
    pub(crate) fn set_strategy_ready(&self, ready: bool) {
        self.strategy_ready.store(ready, Ordering::Release);
        if ready {
            self.poll_ctl.wake();
        }
    }

    /// 脚本声明的调参落地：只改当前会话内存间隔，不碰产物文件
    pub(crate) fn apply_poll_interval(&self, interval_ms: u64) {
        let effective = {
            let mut guard = self.poll_spec.lock().unwrap_or_else(|e| e.into_inner());
            let Some(spec) = guard.as_mut() else {
                return;
            };
            spec.interval_ms = interval_ms;
            if spec.is_actionable() {
                spec.effective_interval_ms()
            } else {
                0
            }
        };
        self.poll_ctl.update_interval(effective);
    }
}

/// 构造带 agent_id 的 System ctx：旁路大脑写文件需要 `agent_id` 定位工作区，
/// 产物归档 / 任务管理需要会话绑定的 `project_id` / `task_id`（无绑定时留空）。
pub(crate) fn system_ctx_for_agent(
    agent_id: &str,
    binding: Option<&ReflexContext>,
) -> RequestContext {
    let mut builder = RequestContext::builder()
        .caller_type(common::enums::CallerType::System)
        .agent_id(agent_id);
    if let Some(binding) = binding {
        builder = builder
            .user_id(binding.user_id.clone())
            .project_id(binding.project_id.clone())
            .task_id(binding.task_id.clone());
        if !binding.organization_id.is_empty() {
            builder = builder.organization_id(binding.organization_id.clone());
        }
    }
    builder.build()
}

/// 信号自带上下文优先，未声明（空 / 缺失）时回退会话绑定；都没有才留空。
pub(super) fn non_empty_or_binding<'a>(
    declared: Option<&'a str>,
    binding: Option<&'a str>,
) -> &'a str {
    declared
        .filter(|value| !value.trim().is_empty())
        .or(binding)
        .unwrap_or("")
}
