//! 反射会话宿主：会话与 AOP 事件面的唯一拥有者。
//!
//! ⚠️ `enter_reflex` handler 不直接 new session / spawn loop：它经 RuntimeDomain
//! 调本宿主的 `ensure_started`，由宿主持有 session 与 `EventSink`。这样停机权
//! 始终在 AOP 生命周期手里，也不会散落成「谁起谁忘」的游离 task。
//!
//! 两 topic 的分工：
//! - input：唯一输入网关经 [`ReflexHost::publish_input`] 发事件，消费者按
//!   `agent_id` 把信号投递到对应 session 的有界 channel；
//! - output：tick executor 经绑定的 `EventSink` 发响应事件，下游接 `focus_live`。
//!
//! 宿主内另有半秒级监督者：以 `mode` 位为唯一期望态，只补 `Reflex` 但未就绪的会话。
//! `exit_reflex` / 删除 Agent / AOP 停机都会让期望态消失，监督者不会重建。
//!
//! ⚠️ 业务实现（旁路大脑 / 产物仓储）经 [`bridge`](super::bridge) trait object 注入：
//! pkg 不依赖 domain。产物快照缓存在宿主私有字段，由标准产物事件消费者触发替换
//! （`artifact.created` / `artifact.updated`），宿主自身不做 FS 轮询。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::enums::AgentRuntimeMode;
use common::error::{Result, err};

use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::models::reflex_artifact::{ReflexArtifact, ReflexArtifactScope};
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::aop::{EventSink, ProducerLoop};
use crate::pkg::reflex::brain_report::{BrainReportEntry, BrainReportState};
use crate::pkg::reflex::bridge::{
    ReflexArtifactStore, ReflexBrainHook, ReflexDecisionHook, ReflexPollHook, ReflexSessionClose,
};
use crate::pkg::reflex::change_detector::ReflexChangeDetector;
use crate::pkg::reflex::context::ReflexContext;
use crate::pkg::reflex::decision::{
    BrainInterveneReason, ReflexFrameKind, ReflexTraceContext, classify_frame,
};
use crate::pkg::reflex::frame_buffer::{ReflexKeyFrame, ReflexKeyFrameBuffer, ReflexRecentFrame};
use crate::pkg::reflex::poll_tune_clock::ReflexPollTuneClock;
use crate::pkg::reflex::route::{ReflexRoute, route_signal};
use crate::pkg::reflex::session::{ReflexExecutor, ReflexSession, ReflexTick};
use crate::pkg::reflex::signal::SensorSignal;
use crate::pkg::reflex::state_view::project_state;
use crate::pkg::reflex::stream::{GuidanceItem, GuidanceStream, SharedGuidanceStream};

/// 监督者巡检间隔：会话在内存中极少意外死亡，半秒级足够。
const SUPERVISOR_INTERVAL: Duration = Duration::from_millis(500);

/// 大脑介入提示词引导语：按理由区分「流程操作」与「策略卡住」。
/// 策略卡住时明确要求大脑读产物、重写决策脚本并重新发布，闭环由大脑自己完成。
fn brain_intervene_lead(
    reason: BrainInterveneReason,
    scene: Option<&str>,
    cerebellum_count: i64,
) -> String {
    match reason {
        BrainInterveneReason::StrategyStuck => format!(
            "【反射快通道 · 策略卡住，请大脑重写决策脚本】\n\
             当前场景已反复升级小脑（{} 次）仍无改善（由同场景同动作重复判据或 \
             `update_strategy` 选项提交，再由小脑裁决），说明现有 `script.rhai` 在该场景失效。\
             请先 `fs_read` 产物手册（manual.md / game_manual.md）与运行态 `script.rhai`，\
             定位是输入解析错、分支缺失还是记忆没维护；再用 `fs_write` 改写 `work/reflex/script.rhai`：\
             针对场景 {} 增加/调整 `fn decide(input)` 的显式分支，跨帧历史用 \
             `mem_get` / `mem_incr` / `mem_push_bounded` 自己维护（框架不注入任何历史字段），\
             所有分支都必须显式返回 route，动作只用协议 key。\
             改完必须先用 `fs_write` 写回四份正文（含 script.rhai）与 artifact.json，\
             再调用 `register_artifact_from_path` 注册（编译发布同步完成，工具返回即生效）；\
             确认注册成功后再输出 Final，不要只写文件就宣称策略已生效。\n",
            cerebellum_count,
            scene.unwrap_or("当前场景"),
        ),
        BrainInterveneReason::FlowOperation => "【反射快通道 · 小脑请求大脑介入】\n\
             小脑判定当前不是对局内的移动/交互，而是需要理解画面后再操作的低频流程动作，\
             只有你能主动调用工具。请结合当前态势与战术手册，判断这是开局、匹配、加载、\
             结算还是其它流程节点，调用合适的工具完成；必要时按产物流程更新手册。\n"
            .to_string(),
    }
}

/// 反射宿主：进程内唯一，但会话表是它的**私有字段**，不是静态总线。
pub struct ReflexHost {
    sessions: Mutex<HashMap<String, ReflexSession>>,
    /// 正在主动停机的 Agent：监督者期间不得重建，避免与 `stop().await` 竞态。
    stopping: Mutex<HashSet<String>>,
    /// AOP 停机屏障：置位后任何入口都不再新建 session。
    shutdown: AtomicBool,
    supervisor: Mutex<Option<SupervisorHandle>>,
    input_sink: Arc<Mutex<Option<EventSink>>>,
    output_sink: Arc<Mutex<Option<EventSink>>>,
    /// domain 注入的旁路大脑（未注入时 Brain 信号只回显、不触发思考）
    brain_hook: Arc<Mutex<Option<Arc<dyn ReflexBrainHook>>>>,
    /// domain 注入的快决策（未注入时 Ruleset 信号只回显、不裁决）
    decision_hook: Arc<Mutex<Option<Arc<dyn ReflexDecisionHook>>>>,
    /// domain 注入的主动拉取实现（未注入时会话不启动 poll task）
    poll_hook: Arc<Mutex<Option<Arc<dyn ReflexPollHook>>>>,
    /// domain 注入的产物仓储（未注入时产物快照为空）
    artifact_store: Arc<Mutex<Option<Arc<dyn ReflexArtifactStore>>>>,
    /// 进程内已解析的产物快照（key=agent_id）
    artifacts: Arc<Mutex<HashMap<String, ReflexArtifact>>>,
    /// 会话绑定的任务上下文（key=agent_id）；随 enter_reflex 写入、stop 清除。
    contexts: Arc<Mutex<HashMap<String, ReflexContext>>>,
    /// 旁路大脑流式输入锚点（key=agent_id）：指导信号入队，单 worker drain。
    guidance: Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
}

struct SupervisorHandle {
    loop_ctl: Arc<ProducerLoop>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl ReflexHost {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            stopping: Mutex::new(HashSet::new()),
            shutdown: AtomicBool::new(false),
            supervisor: Mutex::new(None),
            input_sink: Arc::new(Mutex::new(None)),
            output_sink: Arc::new(Mutex::new(None)),
            brain_hook: Arc::new(Mutex::new(None)),
            decision_hook: Arc::new(Mutex::new(None)),
            poll_hook: Arc::new(Mutex::new(None)),
            artifact_store: Arc::new(Mutex::new(None)),
            artifacts: Arc::new(Mutex::new(HashMap::new())),
            contexts: Arc::new(Mutex::new(HashMap::new())),
            guidance: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn global() -> Arc<Self> {
        static HOST: Lazy<Arc<ReflexHost>> = Lazy::new(|| Arc::new(ReflexHost::new()));
        Arc::clone(&HOST)
    }

    /// 注入旁路大脑实现（domain 初始化时调用一次）
    pub fn bind_brain_hook(&self, hook: Arc<dyn ReflexBrainHook>) {
        *self.brain_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 注入快决策实现（domain 初始化时调用一次）
    pub fn bind_decision_hook(&self, hook: Arc<dyn ReflexDecisionHook>) {
        *self.decision_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 注入主动拉取实现（domain 初始化时调用一次）
    pub fn bind_poll_hook(&self, hook: Arc<dyn ReflexPollHook>) {
        *self.poll_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 注入产物仓储实现（domain 初始化时调用一次）
    pub fn bind_artifact_store(&self, store: Arc<dyn ReflexArtifactStore>) {
        *self
            .artifact_store
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(store);
    }

    /// AOP 注入输入主题的生产句柄（只允许 `ReflexInputProducer` 调用）
    pub(crate) fn bind_input_sink(&self, sink: EventSink) {
        *self.input_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// AOP 注入输出主题的生产句柄（只允许 `ReflexOutputProducer` 调用）
    pub(crate) fn bind_output_sink(&self, sink: EventSink) {
        *self.output_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// 确保 Agent 的常驻 tick 已启动；幂等，重复调用返回 false。
    pub fn ensure_started(&self, agent_id: &str) -> bool {
        self.ensure_started_with(agent_id, None)
    }

    /// 启动会话并绑定任务上下文（project/task），供旁路大脑归档产物与建任务。
    /// 已有会话时返回 false（幂等语义不变）；上下文独立保留，监督者重建循环不会丢。
    pub fn ensure_started_with(&self, agent_id: &str, context: Option<ReflexContext>) -> bool {
        if self.shutdown.load(Ordering::SeqCst) {
            return false;
        }
        if self
            .stopping
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(agent_id)
        {
            return false;
        }
        if let Some(context) = context {
            self.contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(agent_id.to_string(), context);
        }

        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if sessions.contains_key(agent_id) {
            return false;
        }

        let mut session = ReflexSession::new(agent_id);
        // 历史容量 = 时间窗口 ÷ 帧率，两者同在产物里：冷启动取初值，缺省 30 秒。
        let initial_artifact = self
            .artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned();
        session.apply_history_window(
            initial_artifact.as_ref().and_then(|a| a.history_window_ms),
            initial_artifact
                .as_ref()
                .and_then(|a| a.poll.as_ref())
                .filter(|p| p.is_actionable())
                .map(|p| p.effective_interval_ms() as i64),
        );
        // 拉取 hook 与初始配置在 start 前注入；产物尚未加载时为空，等刷新事件补上。
        if let Some(hook) = self
            .poll_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            session.set_poll_hook(hook);
        }
        // poll 工具调用与 tick 内执行器共用同一份会话上下文（project/task/user）。
        session.set_poll_contexts(Arc::clone(&self.contexts));
        let initial_poll = self
            .artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .and_then(|artifact| artifact.poll.clone());
        session.update_poll_spec(initial_poll);
        let executor = Arc::new(ReflexBridgeExecutor {
            output_sink: Arc::clone(&self.output_sink),
            brain_hook: Arc::clone(&self.brain_hook),
            decision_hook: Arc::clone(&self.decision_hook),
            artifacts: Arc::clone(&self.artifacts),
            contexts: Arc::clone(&self.contexts),
            guidance: Arc::clone(&self.guidance),
            decision_round: session.decision_count(),
            strategy_round: session.strategy_round(),
            hit_stats: session.hit_stats(),
            sample_clock: session.sample_clock(),
            change_detector: session.change_detector(),
            decision_history: session.decision_history(),
            key_frames: session.key_frames(),
            poll_tune_clock: session.poll_tune_clock(),
            brain_report: session.brain_report(),
        });
        if !session.start(executor) {
            return false;
        }
        sessions.insert(agent_id.to_string(), session);
        true
    }

    /// 读取会话绑定的任务上下文；无会话 / 未绑定时返回 None。
    pub fn context(&self, agent_id: &str) -> Option<ReflexContext> {
        self.contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned()
    }

    /// 当前策略周期的 trace run_id：快判判定与大脑思考写同一条轨迹。
    /// 无会话（外部指导先于 reflex 进入）时返回 None，调用方回退旧口径。
    pub fn current_trace_run_id(&self, agent_id: &str) -> Option<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .map(|session| session.trace_run_id())
    }

    /// 一次大脑思考完成（策略可能已改）后切下一轮：后续判定写新 run_id。
    /// 返回切换后的轮次（1-based）；无会话时无操作。
    pub fn advance_strategy_round(&self, agent_id: &str) -> Option<usize> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let session = sessions.get(agent_id)?;
        let next = session.strategy_round().fetch_add(1, Ordering::Relaxed) + 1;
        // 去重状态按产物 build 分区（见 brain_report），与思考轮次无关；
        // 这里只推进 trace run_id，不再清任何判重标记。
        Some(next)
    }

    /// 大脑思考失败时清掉本策略版本已反馈记录：这次没产出新策略，
    /// 同一情况必须还能再唤醒一次，否则会卡在「已反馈」上永不重试。
    pub fn clear_brain_report(&self, agent_id: &str) {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions.get(agent_id)
            && let Ok(mut report) = session.brain_report().lock()
        {
            report.clear();
        }
    }

    /// 只回滚一条判重键：大脑失败时避免把同版本其他场景的记录一并清掉。
    pub fn clear_brain_report_key(&self, agent_id: &str, key: &str) {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions.get(agent_id)
            && let Ok(mut report) = session.brain_report().lock()
        {
            report.remove(key);
        }
    }

    /// 把指导入队并尝试启动（或复用）旁路大脑 worker（退出复盘也走这里）。
    pub fn enqueue_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: GuidanceItem,
    ) -> bool {
        self.enqueue_guidance_with_frames(ctx, agent_id, item, None)
    }

    /// 带会话关键帧的指导入队：退出复盘在 `stop` 前取快照，让大脑看到本次对局
    /// 的关键帧与最近 5 秒流水（与实时指导同口径），而不是只拿到一段复盘指令。
    pub fn enqueue_guidance_with_frames(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: GuidanceItem,
        key_frames: Option<Arc<ReflexKeyFrameBuffer>>,
    ) -> bool {
        let guidance = Arc::clone(&self.guidance);
        let hook = self
            .brain_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        enqueue_guidance_impl(&guidance, hook, ctx, agent_id, item, key_frames)
    }

    /// 小脑调参消息入队：与大脑共用同一份内部消息锚点，但走独立单飞 worker。
    ///
    /// 这是「特殊内部消息」的调度入口——不额外起定时器，消息到达即触发小脑思考；
    /// 同类型消息只保留最新一条，旧帧调参没有价值。
    pub fn enqueue_poll_tune(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: GuidanceItem,
        trace: &ReflexTraceContext,
    ) -> bool {
        let guidance = Arc::clone(&self.guidance);
        let hook = self
            .brain_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        enqueue_poll_tune_impl(&guidance, hook, ctx, agent_id, item, trace)
    }

    /// 当前 Agent 的产物快照（小脑调参不重复读盘 / 查库）。
    pub fn artifact(&self, agent_id: &str) -> Option<ReflexArtifact> {
        self.artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned()
    }

    /// 取会话内关键帧句柄（供退出复盘在 stop 前取快照）；无会话返回 `None`。
    pub fn key_frames(&self, agent_id: &str) -> Option<Arc<ReflexKeyFrameBuffer>> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.get(agent_id).map(|session| session.key_frames())
    }

    /// 小脑异步调参落地入口：只改会话内存节拍，不阻塞决策线程。
    ///
    /// 用 `session_id` 防串场：调参任务异步执行，期间会话可能已重建，旧任务不得
    /// 改写新会话的节拍。会话已停 / 不匹配时静默丢弃。
    pub fn apply_poll_tune(&self, agent_id: &str, session_id: &str, interval_ms: u64) {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions.get(agent_id)
            && session.session_id() == session_id
        {
            session.apply_poll_interval(interval_ms);
        }
    }

    /// 停止单个 Agent 的反射会话（不翻 mode，由 Domain 负责状态位）
    pub async fn stop(&self, agent_id: &str) -> bool {
        {
            let mut stopping = self.stopping.lock().unwrap_or_else(|e| e.into_inner());
            if !stopping.insert(agent_id.to_string()) {
                return false;
            }
        }

        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        let stopped = if let Some(session) = session {
            let binding = self
                .contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(agent_id)
                .cloned();
            let exit = session.stop().await;
            let trace = ReflexTraceContext {
                session_id: session.session_id().to_string(),
                run_id: session.trace_run_id(),
                round: session.total_decisions(),
                hit_stats: session.hit_stats(),
                sample_due: false,
                change_detector: session.change_detector(),
                decision_history: Arc::new(super::decision_history::ReflexDecisionHistory::new()),
                key_frames: session.key_frames(),
                // 停机收尾不查小脑，专用空时钟即可。
                poll_tune_clock: Arc::new(ReflexPollTuneClock::new()),
                brain_report: Arc::new(Mutex::new(crate::pkg::reflex::BrainReportState::default())),
            };
            let close = exit
                .map(|exit| ReflexSessionClose::Interrupted {
                    reason: exit.reason,
                })
                .unwrap_or(ReflexSessionClose::Stopped);
            // trace 关闭属于 domain 写穿出口；宿主只把会话身份与停止语义交回去。
            let decision_hook = self
                .decision_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(hook) = decision_hook {
                let ctx = system_ctx_for_agent(agent_id, binding.as_ref());
                hook.on_session_stopped(&ctx, agent_id, &trace, close).await;
            }
            self.contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(agent_id);
            true
        } else {
            false
        };
        self.stopping
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        stopped
    }

    /// AOP 停机钩子：置屏障后停掉所有会话并等循环退出（契约 2）
    pub(crate) async fn stop_all(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let sessions: Vec<(String, ReflexSession)> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for (agent_id, session) in sessions {
            let binding = self
                .contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&agent_id)
                .cloned();
            let exit = session.stop().await;
            let trace = ReflexTraceContext {
                session_id: session.session_id().to_string(),
                run_id: session.trace_run_id(),
                round: session.total_decisions(),
                hit_stats: session.hit_stats(),
                sample_due: false,
                change_detector: session.change_detector(),
                decision_history: Arc::new(super::decision_history::ReflexDecisionHistory::new()),
                key_frames: session.key_frames(),
                // 停机收尾不查小脑，专用空时钟即可。
                poll_tune_clock: Arc::new(ReflexPollTuneClock::new()),
                brain_report: Arc::new(Mutex::new(crate::pkg::reflex::BrainReportState::default())),
            };
            let close = exit
                .map(|exit| ReflexSessionClose::Interrupted {
                    reason: exit.reason,
                })
                .unwrap_or(ReflexSessionClose::Stopped);
            let decision_hook = self
                .decision_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(hook) = decision_hook {
                let ctx = system_ctx_for_agent(&agent_id, binding.as_ref());
                hook.on_session_stopped(&ctx, &agent_id, &trace, close)
                    .await;
            }
        }
    }

    /// 由 `ReflexOutputProducer::start` 调用：开启会话监督循环（spawn 后立即返回）
    pub(crate) fn start_supervisor(self: &Arc<Self>) {
        self.shutdown.store(false, Ordering::SeqCst);
        let mut slot = self.supervisor.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }

        let loop_ctl = Arc::new(ProducerLoop::new());
        let host = Arc::clone(self);
        let ctl = Arc::clone(&loop_ctl);
        let handle = tokio::spawn(async move {
            while ctl.sleep(SUPERVISOR_INTERVAL).await {
                host.reconcile_once().await;
            }
        });
        *slot = Some(SupervisorHandle {
            loop_ctl,
            handle: Some(handle),
        });
    }

    /// 由 `ReflexOutputProducer::stop` 调用：置屏障、停监督者并等它退出
    pub(crate) async fn stop_supervisor(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let supervisor = self
            .supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut supervisor) = supervisor {
            supervisor.loop_ctl.stop();
            if let Some(handle) = supervisor.handle.take() {
                let _ = handle.await;
            }
        }
    }

    /// 一次巡检：期望态只读 `mode` 位；用户已退出 / 删除的 Agent 绝不重建。
    /// 顺带刷新产物快照：发现变更即替换缓存并通知 domain 重载下游。
    async fn reconcile_once(&self) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        for agent_id in AgentRuntimeStateManager::global().list_reflex_agents() {
            if self
                .stopping
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&agent_id)
            {
                continue;
            }
            let needs_recovery = self
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&agent_id)
                .map(|session| session.needs_recovery())
                .unwrap_or(true);

            // tick task 意外结束（panic / 无停机位退出）时先把旧 trace 关掉并标原因；
            // 是否重建仍由下面的 mode 期望态决定，恢复语义不在这里动。
            let interrupted = self
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&agent_id)
                .is_some_and(|session| session.should_report_exit());
            if interrupted {
                let (
                    session_id,
                    run_id,
                    reason,
                    total_decisions,
                    hit_stats,
                    change_detector,
                    key_frames,
                ) = {
                    let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    sessions
                        .get(&agent_id)
                        .map(|session| {
                            (
                                session.session_id().to_string(),
                                session.trace_run_id(),
                                session.take_exit_reason(),
                                session.total_decisions(),
                                session.hit_stats(),
                                session.change_detector(),
                                session.key_frames(),
                            )
                        })
                        .unwrap_or_default()
                };
                if !session_id.is_empty() {
                    let trace = ReflexTraceContext {
                        session_id,
                        run_id,
                        round: total_decisions,
                        hit_stats,
                        sample_due: false,
                        change_detector,
                        decision_history: Arc::new(
                            super::decision_history::ReflexDecisionHistory::new(),
                        ),
                        key_frames,
                        poll_tune_clock: Arc::new(ReflexPollTuneClock::new()),
                        brain_report: Arc::new(Mutex::new(
                            crate::pkg::reflex::BrainReportState::default(),
                        )),
                    };
                    let binding = self
                        .contexts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&agent_id)
                        .cloned();
                    let hook = self
                        .decision_hook
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(hook) = hook {
                        let ctx = system_ctx_for_agent(&agent_id, binding.as_ref());
                        hook.on_session_stopped(
                            &ctx,
                            &agent_id,
                            &trace,
                            ReflexSessionClose::Interrupted {
                                reason: reason.clone(),
                            },
                        )
                        .await;
                    }
                    sys_warn!(
                        "[reflex] 会话异常中断已留痕: agent_id={}, reason={}",
                        agent_id,
                        reason
                    );
                }
            }

            if needs_recovery {
                // ⚠️ 意外结束的会话仍留在 `sessions` 里；若直接 ensure_started，
                // 幂等检查会认为「已有会话」而永远返回 false，监督者就再也建不回来。
                // 先摘掉旧会话（异常收尾已在上面的 interrupted 分支完成），再重建。
                let removed = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&agent_id)
                    .is_some();
                if removed {
                    sys_warn!("[reflex] 移除已结束的会话: agent_id={}", agent_id);
                }
                if self.ensure_started(&agent_id) {
                    sys_warn!("[reflex] 会话监督者重建: agent_id={}", agent_id);
                }
            }
        }
    }

    /// 产物刷新：仓储读出产物且与缓存不同 → **整体替换**内存快照 + 通知重载。
    /// 有任务上下文时从**任务产物**（权威源）加载；工作区暂存只在新任务尚未发布时
    /// 兜底。快通道只读这里的内存缓存，不直接读文件。
    /// 解析失败 / 无文件 → 保留上一版快照（坏输出不打断快通道）。
    ///
    /// 由标准产物事件消费者调用（`artifact.created` / `artifact.updated`）。
    pub async fn refresh_artifact(&self, ctx: &RequestContext, agent_id: &str) {
        self.refresh_artifact_inner(ctx, agent_id, None).await;
    }

    /// 按任务上下文刷新：任务产物是权威源；工作区加载仅用于模式入口兜底。
    pub async fn refresh_artifact_scoped(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        scope: &ReflexArtifactScope,
    ) {
        self.refresh_artifact_inner(ctx, agent_id, Some(scope))
            .await;
    }

    async fn refresh_artifact_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        scope: Option<&ReflexArtifactScope>,
    ) {
        let Some(store) = self
            .artifact_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let loaded = match scope {
            Some(scope) => store.load_scoped(ctx, agent_id, scope).await,
            None => store.load(ctx, agent_id).await,
        };
        let artifact = match loaded {
            Ok(artifact) => artifact,
            Err(reason) => {
                // 解析失败 / 文件缺失：保留上一版快照，不影响快通道继续跑；
                // 反射模式内再把原因发回 Agent，让它修正产物后重注册，形成闭环。
                crate::sys_warn!(
                    "[reflex] 产物加载失败，保留上一版快照: agent_id={} reason={}",
                    agent_id,
                    reason
                );
                self.notify_artifact_failure(ctx, agent_id, &reason);
                return;
            }
        };
        let changed = self
            .artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .is_none_or(|old| old != &artifact);
        if !changed {
            return;
        }
        self.artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(agent_id.to_string(), artifact.clone());

        // 产物改了拉取间隔 / 工具 / 开关 → 运行中的 poll task 下一拍就按新配置跑。
        // 历史窗口时长同理：大脑改 artifact.json 的 history_window_ms 后下一帧生效。
        // 没有会话时只更新缓存，等 ensure_started 启动时从缓存取初值。
        {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = sessions.get_mut(agent_id) {
                session.update_poll_spec(artifact.poll.clone());
                session.apply_history_window(
                    artifact.history_window_ms,
                    artifact
                        .poll
                        .as_ref()
                        .filter(|p| p.is_actionable())
                        .map(|p| p.effective_interval_ms() as i64),
                );
            }
        }

        let ctx = system_ctx_for_agent(agent_id, None);
        store.on_changed(&ctx, agent_id, &artifact).await;
    }

    /// 产物加载失败：把原因作为内部指导发回 Agent，让旁路思考闭环修正产物。
    ///
    /// 只在反射模式内通知：常规模式下的产物注册不应顺手把 Agent 拉进旁路思考。
    fn notify_artifact_failure(&self, ctx: &RequestContext, agent_id: &str, reason: &str) {
        if AgentRuntimeStateManager::global().get_mode(agent_id) != AgentRuntimeMode::Reflex {
            return;
        }
        let (project_id, task_id) = self
            .contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .map(|b| (b.project_id.clone(), b.task_id.clone()))
            .unwrap_or_default();
        let content = format!(
            "【内部提示】反射产物加载失败，本次修改未生效，当前仍使用上一版产物。\n\
             失败原因：{reason}\n\
             请按提示词检查并修正产物文件（artifact.json 与四份编译产物，含 script.rhai），\
             修正后重新写入并调用 register_artifact_from_path 注册；\
             若无法修复，请结束反射并说明原因。"
        );
        self.enqueue_guidance(
            ctx,
            agent_id,
            GuidanceItem::inline(content, project_id, task_id),
        );
    }

    #[cfg(test)]
    pub(crate) fn has_session(&self, agent_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(agent_id)
    }

    /// 模拟会话意外死亡：绕过 `stopping` 标记，让监督者有机会重建。
    #[cfg(test)]
    pub(crate) async fn crash_session_for_test(&self, agent_id: &str) -> bool {
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        if let Some(session) = session {
            session.stop().await;
            true
        } else {
            false
        }
    }

    /// 快通道对外投递口：把一条消息作为「上行指导信号」直接投进会话队列。
    ///
    /// 语义是**实时对话**（best-effort）：没有会话 / 队列满 / 发布失败 → 返回 Err，
    /// 由调用方决定回退强队列还是当作丢弃。正文不在这里搬运，信号只带 `message_id`；
    /// 旁路大脑每轮调 LLM 前会按游标从库里拉最新消息兜底，所以丢信号不丢消息。
    ///
    /// 上下文兜底：消息未声明 project/task 时回落到会话绑定，保证产物归档有真实项目。
    // 六个参数是「一条消息的定位与来源」这一件事的字段，各自从上游不同结构取用；
    // 收成结构体只在两处调用点各加一层搬运样板，不减少任何真实信息。
    // 沿用仓内既有口径（`models/message.rs` 的构造器、`inbox_relevance::trace_verdict`）。
    #[allow(clippy::too_many_arguments)]
    pub async fn relay_message_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        message_id: &str,
        from_id: &str,
        from_role: common::enums::MessageRole,
        project_id: Option<&str>,
        task_id: Option<&str>,
    ) -> Result<()> {
        use crate::pkg::reflex::route::{SOURCE_AGENT, SOURCE_SYSTEM, SOURCE_USER};
        use common::enums::MessageRole;

        let binding = self.context(agent_id);
        let project_id = project_id
            .map(str::to_string)
            .or_else(|| binding.as_ref().map(|b| b.project_id.clone()));
        let task_id = task_id
            .map(str::to_string)
            .or_else(|| binding.as_ref().map(|b| b.task_id.clone()));
        let source = match from_role {
            MessageRole::User => SOURCE_USER,
            MessageRole::Agent => SOURCE_AGENT,
            MessageRole::System => SOURCE_SYSTEM,
        };
        let signal = SensorSignal::new(
            source,
            "message_guidance",
            serde_json::json!({
                "message_id": message_id,
                "from_id": from_id,
                "task_id": task_id,
                "project_id": project_id,
            }),
        );
        crate::sys_info!(
            ctx,
            "reflex_input_relay",
            agent_id = %agent_id,
            source = source,
            message_id = %message_id,
            "反射模式：消息直投快通道，不唤醒常规思考"
        );
        self.publish_input(ctx, agent_id.to_string(), signal).await
    }

    /// 输入网关的唯一发入口：把信号作为 `agent.reflex.input` 事件发出。
    pub async fn publish_input(
        &self,
        ctx: &RequestContext,
        agent_id: impl Into<String>,
        signal: SensorSignal,
    ) -> Result<()> {
        let sink = self
            .input_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| err!(Internal, "reflex input producer 尚未启动"))?;
        sink.emit(ctx, ReflexInputEvent::new(agent_id, signal))
            .await
    }

    /// 输入消费者的路由：事件里的 `agent_id` 决定投递到哪个 session channel。
    ///
    /// ⚠️ 快通道语义：没有会话 / channel 满 / 接收端已停止 → **直接丢**，不重建、
    /// 不重投、不阻塞 AOP 发布线程。丢弃只留可观测性（output 事件 + 指导类 warn）。
    pub(crate) async fn route_input(
        &self,
        _ctx: RequestContext,
        event: serde_json::Value,
    ) -> Result<()> {
        let event: ReflexInputEvent = serde_json::from_value(event)
            .map_err(|e| err!(InvalidRequest, "非法 reflex input 事件: {}", e))?;
        let sender = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&event.agent_id)
            .map(|session| session.sender());

        match sender {
            Some(sender) if sender.try_publish(event.signal.clone()) => Ok(()),
            Some(_) => {
                self.report_drop(&event.agent_id, &event.signal, "channel_unavailable")
                    .await;
                Ok(())
            }
            None => {
                self.report_drop(&event.agent_id, &event.signal, "no_session")
                    .await;
                Ok(())
            }
        }
    }

    /// 丢弃留痕：输出事件给前端/监控，指导类（用户 / Agent / 系统）额外打 warn。
    /// 高频屏幕帧只走事件，不刷日志；事件载荷不带正文。
    async fn report_drop(&self, agent_id: &str, signal: &SensorSignal, reason: &str) {
        if route_signal(signal) == ReflexRoute::Brain {
            let message_id = signal
                .payload
                .get("message_id")
                .and_then(|value| value.as_str())
                .unwrap_or("-");
            sys_warn!(
                "[reflex] 指导信号丢弃(不重投): agent_id={}, reason={}, message_id={}",
                agent_id,
                reason,
                message_id
            );
        }

        let sink = self
            .output_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(sink) = sink else {
            return;
        };
        let ctx = RequestContext::new_system();
        if let Err(e) = sink
            .emit(&ctx, ReflexOutputEvent::dropped(agent_id, signal, reason))
            .await
        {
            sys_warn!(
                "[reflex] 丢弃事件上报失败: agent_id={}, err={}",
                agent_id,
                e
            );
        }
    }
}

/// executor：按 route 分流到旁路大脑（异步）/ 规则集快判（同步等决策）。
struct ReflexBridgeExecutor {
    output_sink: Arc<Mutex<Option<EventSink>>>,
    brain_hook: Arc<Mutex<Option<Arc<dyn ReflexBrainHook>>>>,
    decision_hook: Arc<Mutex<Option<Arc<dyn ReflexDecisionHook>>>>,
    artifacts: Arc<Mutex<HashMap<String, ReflexArtifact>>>,
    contexts: Arc<Mutex<HashMap<String, ReflexContext>>>,
    guidance: Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
    /// 本会话内已发出的实时决策数；每次 decide 前 +1，作为 trace round 编号。
    /// 与 `ReflexSession` 共享，收尾时读总数写会话摘要。
    decision_round: Arc<AtomicUsize>,
    /// 策略周期轮次句柄（1-based）：大脑改完策略后由 bridge +1。
    /// 与 `ReflexSession` 共享，逐帧判定按 `session_id_{round}` 写 trace。
    strategy_round: Arc<AtomicUsize>,
    /// 与会话共享的规则命中聚合句柄：每帧只改内存，收尾落盘。
    hit_stats: Arc<super::hit_stats::ReflexHitStats>,
    /// 与会话共享的抽样节流时钟：每次决策 tick 一次，3 秒窗口。
    sample_clock: Arc<super::sample_clock::ReflexSampleClock>,
    /// 与会话共享的变化检测基线：domain 判定后随 `ReflexDecision.change` 带回。
    change_detector: Arc<ReflexChangeDetector>,
    /// 与会话共享的历史决策句柄：domain 决策前读 facts、决策后写回本帧。
    decision_history: Arc<super::decision_history::ReflexDecisionHistory>,
    /// 与会话共享的关键帧缓存：classify 后写入，供下一帧小脑拼上下文。
    key_frames: Arc<ReflexKeyFrameBuffer>,
    /// 与会话共享的小脑 poll 调参节流时钟。
    poll_tune_clock: Arc<ReflexPollTuneClock>,
    /// 本策略版本已反馈大脑的情况：机械判重命中直接跳过，未命中才记录并入队。
    brain_report: Arc<Mutex<BrainReportState>>,
}

impl ReflexBridgeExecutor {
    /// 大脑自动唤醒的唯一闸：小脑判非游戏内操作 / 策略卡住都从这里入队。
    ///
    /// 机械判重（零 LLM）：按 **(产物 build, 场景指纹|上次真实动作指纹)** 查本会话
    /// 「已反馈大脑」集合。同版本同情况已反馈 ⇒ 不再唤醒，降级 Wait 兜底帧；
    /// 未命中 ⇒ 记录本次并入队。build 是四份产物的内容摘要，编译发布成功才变，
    /// 所以新策略会自动清空旧记录、重新接受判定。
    ///
    /// 用户在对话里直接给大脑的消息、退出复盘等不走本闸（它们本来就是不同消息）。
    /// 拦下时仍按 Decision 帧留痕，便于复盘看到这次判定确实发生过。
    fn dispatch_brain_intervene(
        &self,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        decision: &crate::pkg::reflex::decision::ReflexDecision,
        action_fp: &str,
        event: &mut crate::models::events::ReflexOutputEvent,
    ) {
        // 会话绑定从宿主缓存取，调用方不必再透传一份——保持本闸入口最小。
        let binding = self
            .contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned();
        let binding = binding.as_ref();
        let round = self.strategy_round.load(Ordering::Relaxed);
        // 脚本给出场景 / 现场说明时直接使用，不再按协议投影猜字段；
        // 只有旧产物（无脚本）才回退到投影与场景指纹。
        let brain_hint = decision
            .brain_hint
            .as_deref()
            .map(str::trim)
            .filter(|hint| !hint.is_empty());
        let projected = if brain_hint.is_some() {
            None
        } else {
            Some(project_state(&signal.payload, artifact.protocol.as_ref()))
        };
        let scene_fp = decision
            .brain_scene
            .as_deref()
            .map(str::trim)
            .filter(|scene| !scene.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| super::scene::scene_fingerprint_with(signal, projected.as_ref()));
        let key = BrainReportState::fingerprint(&scene_fp, action_fp);
        let duplicated = {
            let mut report = self.brain_report.lock().unwrap_or_else(|e| e.into_inner());
            report.sync_build(&artifact.build);
            report.contains(&key)
        };
        if duplicated {
            // 被拦：降级为 Wait 兜底。清掉 needs_brain 标记，前端不再挂「等待大脑」；
            // 本帧按普通决策帧下发 game_action_wait（本能操作原地等待，不空转催大脑）。
            event.payload["brain"] = serde_json::json!({
                "mode": "intervene",
                "dispatched": false,
                "reason": "already_reported",
                "fallback": "wait",
                "round": round,
                "build": artifact.build,
                "key": key,
            });
            event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
            event.payload["frame_kind"] = serde_json::json!(ReflexFrameKind::Decision.as_str());
            event.payload["needs_brain"] = serde_json::json!(false);
            event.payload["action_key"] = serde_json::json!(
                crate::pkg::policy::rule_set::game::GameAction::Wait.action_key()
            );
            event.action_key = Some(
                crate::pkg::policy::rule_set::game::GameAction::Wait
                    .action_key()
                    .to_string(),
            );
            return;
        }
        // 放行后先构造正文，再记录「已反馈」——不把半成品记进判重集合。
        // 留痕：按判定帧推 SSE，标记 needs_brain，前端据此显示「等待大脑操作」。
        event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
        event.payload["frame_kind"] = serde_json::json!(ReflexFrameKind::Decision.as_str());
        event.payload["needs_brain"] = serde_json::json!(true);
        event.payload["brain_reason"] = serde_json::json!(decision.brain_reason);
        event.payload["action_key"] = serde_json::json!(decision.action_key);

        let project_id = binding.map(|b| b.project_id.as_str()).unwrap_or("");
        let task_id = binding.map(|b| b.task_id.as_str()).unwrap_or("");
        // 给大脑的现场：脚本已解析好就直接用它的说明；旧产物才按协议投影兜底。
        let situation = match brain_hint {
            Some(hint) => hint.to_string(),
            None => {
                let projected = projected
                    .unwrap_or_else(|| project_state(&signal.payload, artifact.protocol.as_ref()));
                if projected.declared {
                    if projected.is_empty() {
                        let payload =
                            crate::pkg::reflex::signal::sanitized_payload_text(&signal.payload);
                        format!(
                            "协议重点字段：本次未命中任何声明字段（检查 state.fields / root_pointer）。原始载荷备查：{}",
                            crate::pkg::tokens::truncate_to_tokens(&payload, 512, "…")
                        )
                    } else {
                        format!(
                            "协议重点字段（按游戏协议声明）：\n{}",
                            projected.render_within(512)
                        )
                    }
                } else {
                    let payload =
                        crate::pkg::reflex::signal::sanitized_payload_text(&signal.payload);
                    format!(
                        "原始刺激载荷：{}",
                        crate::pkg::tokens::truncate_to_tokens(&payload, 512, "…")
                    )
                }
            }
        };
        let lead = brain_intervene_lead(
            decision.brain_reason,
            decision.brain_scene.as_deref(),
            decision.brain_cerebellum_n,
        );
        let content = format!(
            "{lead}game_id={} game_name={}\n\
             当前刺激：{}/{}\n{}\n\
             大脑介入理由：{:?} 小脑置信度：{:?} 规则集命中：{}",
            artifact.game_id,
            artifact.game_name,
            signal.source,
            signal.kind,
            situation,
            decision.brain_reason,
            decision.confidence,
            decision.ranked_candidates.len(),
        );
        // 先确认大脑 hook 存在：没有 hook 时消息只会滞留队列，不能把“已反馈”
        // 记进判重表，否则这个场景会被永久拦住、再也唤不醒大脑。
        let hook_ctx = system_ctx_for_agent(agent_id, binding);
        let hook = self
            .brain_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(hook) = hook else {
            event.payload["brain"] = serde_json::json!({
                "mode": "intervene",
                "dispatched": false,
                "reason": "brain_hook_missing",
                "fallback": "wait",
            });
            // 没有 hook 就没人会执行这次介入：降级 Wait，避免前端一直挂“等待大脑”。
            event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
            event.payload["frame_kind"] = serde_json::json!(ReflexFrameKind::Decision.as_str());
            event.payload["needs_brain"] = serde_json::json!(false);
            event.payload["action_key"] = serde_json::json!(
                crate::pkg::policy::rule_set::game::GameAction::Wait.action_key()
            );
            event.action_key = Some(
                crate::pkg::policy::rule_set::game::GameAction::Wait
                    .action_key()
                    .to_string(),
            );
            return;
        };
        let summary = BrainReportState::summary(&content);
        let spawned = enqueue_guidance_impl(
            &self.guidance,
            Some(hook),
            &hook_ctx,
            agent_id,
            GuidanceItem::inline(content, project_id, task_id)
                // 画面是小脑判定介入的依据：原样带给大脑，避免只凭文字二次猜。
                .with_images(signal.images())
                // 思考失败时按这个键精确回滚，不误清其他场景。
                .with_report_key(key.clone()),
            // 大脑判定时带上快通道历史帧（关键帧 + 5 秒流水），与消息指导同口径。
            Some(Arc::clone(&self.key_frames)),
        );
        // 入队成功后才记录“已反馈”：同时清掉该场景的重复计数——新策略要重新
        // 累计，不能一发布就带着旧计数再升级。
        self.decision_history.clear_scene(&scene_fp);
        {
            let mut report = self.brain_report.lock().unwrap_or_else(|e| e.into_inner());
            report.record(
                &artifact.build,
                BrainReportEntry {
                    key,
                    reason: format!("{:?}", decision.brain_reason),
                    summary,
                },
            );
        }
        event.payload["brain"] = serde_json::json!({
            "mode": "intervene",
            "dispatched": true,
            "worker": if spawned { "started" } else { "appended" },
        });
    }
}

impl fmt::Debug for ReflexBridgeExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReflexBridgeExecutor")
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl ReflexExecutor for ReflexBridgeExecutor {
    async fn execute(&self, tick: ReflexTick) -> Result<()> {
        if tick.signals.is_empty() {
            return Ok(());
        }
        let sink = self
            .output_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(sink) = sink else {
            return Ok(());
        };

        let ctx = RequestContext::new_system();
        let binding = self
            .contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&tick.agent_id)
            .cloned();
        let session_id = tick.session_id.clone();
        for signal in tick.signals {
            let route = route_signal(&signal);
            let mut event = ReflexOutputEvent::observed(&tick.agent_id, &signal);
            event.payload["route"] = serde_json::json!(route.as_str());
            // 只对规则集决策帧收窄：Brain 指导信号是低频回执，不属于决策帧。
            // 普通直返且未命中抽样时不下发，避免高频刺激灌满 SSE。
            let mut emit_frame = true;

            match route {
                ReflexRoute::Brain => {
                    // 指导信号：入流式锚点，单 worker 追加式处理，tick 不等待。
                    // 连发的多条消息只抢一次 worker，其余在同一轮思考的下一帧 LLM 注入，
                    // 不再各起一个独立思考并发写同一份产物。
                    let hook_ctx = system_ctx_for_agent(&tick.agent_id, binding.as_ref());
                    // 只取触发定位字段；正文留在 messages 表按 message_id + 游标查。
                    let message_id = signal
                        .payload
                        .get("message_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    // 消息未声明上下文（默认对话为 NULL）时用会话绑定兜底。
                    // ⚠️ 不能留空：`ReflexInbox` 的期望值为空会变成「接受所有上下文」，
                    // 把别的项目/任务的消息也拉进本轮思考，破坏会话隔离。
                    let project_id = non_empty_or_binding(
                        signal.payload.get("project_id").and_then(|v| v.as_str()),
                        binding.as_ref().map(|b| b.project_id.as_str()),
                    );
                    let task_id = non_empty_or_binding(
                        signal.payload.get("task_id").and_then(|v| v.as_str()),
                        binding.as_ref().map(|b| b.task_id.as_str()),
                    );
                    if !message_id.trim().is_empty() {
                        let item = GuidanceItem::from_message(message_id, project_id, task_id);
                        let hook = self
                            .brain_hook
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        let spawned = enqueue_guidance_impl(
                            &self.guidance,
                            hook,
                            &hook_ctx,
                            &tick.agent_id,
                            item,
                            // 大脑判定时要看到快通道关键帧及其当时决策。
                            Some(Arc::clone(&self.key_frames)),
                        );
                        event.payload["brain"] = serde_json::json!({
                            "mode": "inbox",
                            "worker": if spawned { "started" } else { "appended" },
                        });
                    } else {
                        event.payload["brain"] = serde_json::json!("empty_guidance");
                    }
                }
                ReflexRoute::Ruleset => {
                    // 游戏实时刺激：先确认产物已加载，再同步等 domain 裁决。
                    let artifact = self
                        .artifacts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&tick.agent_id)
                        .cloned();
                    match artifact {
                        Some(a) if a.has_loadable_content() => {
                            event.payload["load_state"] = serde_json::json!("ready");
                            event.payload["game_id"] = serde_json::json!(a.game_id);
                            event.payload["skills"] = serde_json::json!(a.skills);
                            let hook = self
                                .decision_hook
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            let run_id = format!(
                                "{}_{}",
                                session_id,
                                self.strategy_round.load(Ordering::Relaxed)
                            );
                            let trace = ReflexTraceContext {
                                session_id: session_id.clone(),
                                run_id: run_id.clone(),
                                round: self.decision_round.fetch_add(1, Ordering::Relaxed) + 1,
                                hit_stats: Arc::clone(&self.hit_stats),
                                // 会话级 3 秒节流：判定一次，trace 落盘与 SSE 共用。
                                sample_due: self.sample_clock.tick(),
                                change_detector: Arc::clone(&self.change_detector),
                                decision_history: Arc::clone(&self.decision_history),
                                key_frames: Arc::clone(&self.key_frames),
                                poll_tune_clock: Arc::clone(&self.poll_tune_clock),
                                brain_report: Arc::clone(&self.brain_report),
                            };
                            event.payload["trace_run_id"] = serde_json::json!(run_id);
                            event.payload["trace_round"] = serde_json::json!(trace.round);
                            let decision = match hook {
                                Some(hook) => {
                                    let decision_ctx =
                                        system_ctx_for_agent(&tick.agent_id, binding.as_ref());
                                    hook.decide(&decision_ctx, &tick.agent_id, &a, &signal, &trace)
                                        .await
                                }
                                None => None,
                            };
                            // 关键帧小脑调参已改为异步：domain 侧算完直接经
                            // `apply_poll_tune` 改会话内存，不阻塞本 tick，也不在
                            // 决策返回值里携带。这里只负责动作结果与帧记录。
                            match decision {
                                Some(decision) => {
                                    if decision.needs_brain {
                                        // 小脑判定「非游戏内流程操作」：转大脑指导链路，
                                        // 由大脑主动调工具执行开局/匹配/结算。快通道不当
                                        // 游戏动作下发（sentinel action_key 只留痕）。
                                        // 判重键用「场景 + 上次真实动作」：哨兵动作键
                                        // （brain_intervene / update_strategy）不能当行为指纹。
                                        let action_fp = trace
                                            .decision_history
                                            .last_cerebellum_action()
                                            .unwrap_or_default();
                                        self.dispatch_brain_intervene(
                                            &tick.agent_id,
                                            &a,
                                            &signal,
                                            &decision,
                                            &action_fp,
                                            &mut event,
                                        );
                                    } else {
                                        match classify_frame(trace.sample_due, &decision) {
                                            Some(kind) => {
                                                // 三类关键帧都入会话缓存（上限 KEY_FRAME_LIMIT，
                                                // 进 prompt 时再按容量预算分档裁剪）：
                                                // 下一帧小脑判断据此看到动作切换与调参的因果链。
                                                self.key_frames.observe(ReflexKeyFrame::new(
                                                    trace.round,
                                                    kind,
                                                    &signal,
                                                    &decision,
                                                ));
                                                event.output_kind = kind.as_str().to_string();
                                                event.action_key =
                                                    Some(decision.action_key.clone());
                                                event.payload["frame_kind"] =
                                                    serde_json::json!(kind.as_str());
                                                event.payload["action_key"] =
                                                    serde_json::json!(decision.action_key);
                                                event.payload["decision"] = serde_json::json!({
                                                    "source": decision.source.as_str(),
                                                    "candidates": decision.candidates,
                                                    "ranked_candidates": decision.ranked_candidates,
                                                    "confidence": decision.confidence,
                                                    "weights": decision.weights,
                                                    "needs_reflection": decision.needs_reflection,
                                                });
                                                if kind == ReflexFrameKind::Change {
                                                    event.payload["change"] = serde_json::json!({
                                                        "reason": decision.change.reason(),
                                                        "kind_changed": decision.change.kind_changed,
                                                        "action_changed": decision.change.action_changed,
                                                    });
                                                }
                                            }
                                            None => {
                                                // 普通帧不推 SSE，但入 5 秒流水：只留输入类型与
                                                // 输出动作，与关键帧配合还原这段时间的完整节奏。
                                                self.key_frames.observe_recent(
                                                    ReflexRecentFrame::new(
                                                        trace.round,
                                                        &signal,
                                                        &decision.action_key,
                                                    ),
                                                );
                                                emit_frame = false;
                                            }
                                        }
                                    } // end else (needs_brain == false)
                                }
                                None => {
                                    // 小脑不可用 / 无候选：判定帧照推，但按 decision 型标记。
                                    self.key_frames
                                        .observe(ReflexKeyFrame::unavailable(trace.round, &signal));
                                    event.output_kind =
                                        ReflexFrameKind::Decision.as_str().to_string();
                                    event.payload["frame_kind"] =
                                        serde_json::json!(ReflexFrameKind::Decision.as_str());
                                    event.payload["action_key"] = serde_json::json!(null);
                                    event.payload["decision"] = serde_json::json!("unavailable");
                                }
                            }
                        }
                        _ => {
                            event.payload["load_state"] = serde_json::json!("not_loaded");
                            event.payload["hint"] =
                                serde_json::json!("当前没有加载技能，无法操作，请先通过大脑加载");
                        }
                    }
                }
            }
            if emit_frame {
                sink.emit(&ctx, event).await?;
            }
        }
        Ok(())
    }
}

/// 取（或建）Agent 的流式输入锚点。锚点生命周期跟随进程，不随会话 stop 删除——
/// 退出时已启动的大脑思考仍在跑，需要继续从锚点读新消息直到完成。
fn stream_for(
    guidance: &Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
    agent_id: &str,
) -> SharedGuidanceStream {
    let mut map = guidance.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        map.entry(agent_id.to_string())
            .or_insert_with(|| Arc::new(GuidanceStream::new())),
    )
}

/// 入队一条指导并在空闲时启动 worker；host 的公开入口与 executor 共用同一实现。
///
/// 单飞：`try_start` 抢到权才 spawn，已有 worker 在跑时消息只进锚点，
/// 由 `run_think` 在下一轮 LLM 前 drain。worker 跑完一轮后回来看队列，
/// 有积压就接力下一轮，直到排空才 `finish()` 释放单飞标志。
fn enqueue_guidance_impl(
    guidance: &Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
    hook: Option<Arc<dyn ReflexBrainHook>>,
    ctx: &RequestContext,
    agent_id: &str,
    item: GuidanceItem,
    key_frames: Option<Arc<ReflexKeyFrameBuffer>>,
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
            hook.handle_guidance(
                &worker_ctx,
                &worker_agent,
                &item,
                &worker_stream,
                key_frames.as_ref(),
            )
            .await;
        }
    });
    true
}

/// 小脑调参内部消息的 worker：与大脑共用锚点，独立单飞，避免互相阻塞。
fn enqueue_poll_tune_impl(
    guidance: &Arc<Mutex<HashMap<String, SharedGuidanceStream>>>,
    hook: Option<Arc<dyn ReflexBrainHook>>,
    ctx: &RequestContext,
    agent_id: &str,
    item: GuidanceItem,
    trace: &ReflexTraceContext,
) -> bool {
    let stream = stream_for(guidance, agent_id);
    stream.push(item);
    if !stream.try_start_tune() {
        return false;
    }
    let Some(hook) = hook else {
        stream.finish_tune();
        return false;
    };
    let worker_ctx = ctx.clone();
    let worker_agent = agent_id.to_string();
    let worker_trace = trace.clone();
    let worker_stream = Arc::clone(&stream);
    tokio::spawn(async move {
        loop {
            while let Some(item) = worker_stream.drain_tune() {
                hook.handle_poll_tune(&worker_ctx, &worker_agent, &item, &worker_trace)
                    .await;
            }
            worker_stream.finish_tune();
            // 空窗后再确认一次：期间若又有调参消息，重新抢单飞接力。
            if worker_stream.has_pending_tune() && worker_stream.try_start_tune() {
                continue;
            }
            break;
        }
    });
    true
}

/// 信号自带上下文优先，未声明（空 / 缺失）时回退会话绑定；都没有才留空。
fn non_empty_or_binding<'a>(declared: Option<&'a str>, binding: Option<&'a str>) -> &'a str {
    declared
        .filter(|value| !value.trim().is_empty())
        .or(binding)
        .unwrap_or("")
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
    }
    builder.build()
}

use once_cell::sync::Lazy;

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
