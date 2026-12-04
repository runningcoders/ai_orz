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
use crate::pkg::reflex::bridge::{
    ReflexArtifactStore, ReflexBrainHook, ReflexDecisionHook, ReflexSessionClose,
};
use crate::pkg::reflex::change_detector::ReflexChangeDetector;
use crate::pkg::reflex::context::ReflexContext;
use crate::pkg::reflex::decision::{ReflexFrameKind, ReflexTraceContext, classify_frame};
use crate::pkg::reflex::route::{ReflexRoute, route_signal};
use crate::pkg::reflex::session::{ReflexExecutor, ReflexSession, ReflexTick};
use crate::pkg::reflex::signal::SensorSignal;
use crate::pkg::reflex::stream::{GuidanceItem, GuidanceStream, SharedGuidanceStream};

/// 监督者巡检间隔：会话在内存中极少意外死亡，半秒级足够。
const SUPERVISOR_INTERVAL: Duration = Duration::from_millis(500);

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
        let executor = Arc::new(ReflexBridgeExecutor {
            output_sink: Arc::clone(&self.output_sink),
            brain_hook: Arc::clone(&self.brain_hook),
            decision_hook: Arc::clone(&self.decision_hook),
            artifacts: Arc::clone(&self.artifacts),
            contexts: Arc::clone(&self.contexts),
            guidance: Arc::clone(&self.guidance),
            decision_round: session.decision_count(),
            hit_stats: session.hit_stats(),
            sample_clock: session.sample_clock(),
            change_detector: session.change_detector(),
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

    /// 把指导入队并尝试启动（或复用）旁路大脑 worker（退出复盘也走这里）。
    pub fn enqueue_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: GuidanceItem,
    ) -> bool {
        let guidance = Arc::clone(&self.guidance);
        let hook = self
            .brain_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        enqueue_guidance_impl(&guidance, hook, ctx, agent_id, item)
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
                round: session.total_decisions(),
                hit_stats: session.hit_stats(),
                sample_due: false,
                change_detector: session.change_detector(),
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
                round: session.total_decisions(),
                hit_stats: session.hit_stats(),
                sample_due: false,
                change_detector: session.change_detector(),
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
                let (session_id, reason, total_decisions, hit_stats, change_detector) = {
                    let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    sessions
                        .get(&agent_id)
                        .map(|session| {
                            (
                                session.session_id().to_string(),
                                session.take_exit_reason(),
                                session.total_decisions(),
                                session.hit_stats(),
                                session.change_detector(),
                            )
                        })
                        .unwrap_or_default()
                };
                if !session_id.is_empty() {
                    let trace = ReflexTraceContext {
                        session_id,
                        round: total_decisions,
                        hit_stats,
                        sample_due: false,
                        change_detector,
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
            None => store.load(agent_id).await,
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
             请按提示词检查并修正产物文件（artifact.json 与三份编译产物），\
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
    /// 与会话共享的规则命中聚合句柄：每帧只改内存，收尾落盘。
    hit_stats: Arc<super::hit_stats::ReflexHitStats>,
    /// 与会话共享的抽样节流时钟：每次决策 tick 一次，3 秒窗口。
    sample_clock: Arc<super::sample_clock::ReflexSampleClock>,
    /// 与会话共享的变化检测基线：domain 判定后随 `ReflexDecision.change` 带回。
    change_detector: Arc<ReflexChangeDetector>,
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
                            let trace = ReflexTraceContext {
                                session_id: session_id.clone(),
                                round: self.decision_round.fetch_add(1, Ordering::Relaxed) + 1,
                                hit_stats: Arc::clone(&self.hit_stats),
                                // 会话级 3 秒节流：判定一次，trace 落盘与 SSE 共用。
                                sample_due: self.sample_clock.tick(),
                                change_detector: Arc::clone(&self.change_detector),
                            };
                            event.payload["trace_run_id"] = serde_json::json!(trace.session_id);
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
                            match decision {
                                Some(decision) => {
                                    match classify_frame(trace.sample_due, &decision) {
                                        Some(kind) => {
                                            event.output_kind = kind.as_str().to_string();
                                            event.action_key = Some(decision.action_key.clone());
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
                                        None => emit_frame = false,
                                    }
                                }
                                None => {
                                    // 小脑不可用 / 无候选：判定帧照推，但按 decision 型标记。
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
            hook.handle_guidance(&worker_ctx, &worker_agent, &item, &worker_stream)
                .await;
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
fn system_ctx_for_agent(agent_id: &str, binding: Option<&ReflexContext>) -> RequestContext {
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
