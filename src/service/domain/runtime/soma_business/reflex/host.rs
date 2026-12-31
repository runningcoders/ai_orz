//! 反射宿主：反射通路的生命周期、AOP 事件面与资源缓存（Soma 外层适配）
//!
//! 反射的**策略执行**已经迁到神经中枢组件里：每个进入反射模式的 Agent 由宿主装配
//! 一个 `SomaSystem` 实例，注册
//! - 快通路处理器 [`ReflexProcessor`]（`Lane::Reflex`：常驻会话，批帧 → 策略脑端口）；
//! - 帧传感器 [`ReflexFrameSensor`]（按节拍拉取状态 → `ReflexFrame` 信号）；
//! - 输出效应器 [`ReflexOutputEffector`]（`ReflexOutput` 动作 → `agent.reflex.output`）。
//!
//! 宿主自身只做四件事：维护 Agent → `SomaSystem` 的实例表；持有业务注入的端口
//! （旁路大脑 / 策略脑 / 轮询 / 产物仓储）与产物缓存、会话绑定、流式指导锚点；
//! 作为 `agent.reflex.input` / `agent.reflex.output` 两个 AOP topic 的网关适配；
//! 半秒级监督者按 `mode` 期望态补建缺失实例。
//!
//! 两 topic 的分工：
//! - input：唯一输入网关经 [`ReflexHost::publish_input`] 发事件，消费者按 `agent_id`
//!   把信号提交到对应 Soma 实例（`OrganismSignal::ReflexFrame`）；
//! - output：效应器经绑定的 `EventSink` 发响应事件，下游接 `focus_live`。
//!
//! ⚠️ 业务实现（旁路大脑 / 策略脑 / 产物仓储）经 [`crate::pkg::reflex::bridge`]
//! trait object 注入：pkg 不依赖 domain。产物快照缓存在宿主私有字段，由标准产物
//! 事件消费者触发替换（`artifact.created` / `artifact.updated`），宿主不做 FS 轮询。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use once_cell::sync::Lazy;

use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::models::reflex_artifact::{ReflexArtifact, ReflexArtifactScope};
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::aop::{EventSink, ProducerLoop};
use crate::pkg::reflex::DEFAULT_SIGNAL_CAPACITY;
use crate::pkg::reflex::bridge::{
    ReflexArtifactStore, ReflexBrainHook, ReflexDecisionHook, ReflexPollHook, ReflexSessionClose,
};
use crate::pkg::reflex::context::ReflexContext;
use crate::pkg::reflex::route::{ReflexRoute, route_signal};
use crate::pkg::reflex::signal::SensorSignal;
use crate::pkg::reflex::stream::GuidanceItem;
use crate::service::domain::runtime::soma::{Lane, Soma, SomaSystem, SubmitOutcome};
use crate::service::domain::runtime::soma_business::{
    OrganismAction, OrganismRouter, OrganismSignal,
};
use common::enums::AgentRuntimeMode;
use common::error::{Result, err};

use super::effector::ReflexOutputEffector;
use super::processor::ReflexProcessor;
use super::sensor::ReflexFrameSensor;
use super::state::{ReflexAgentState, ReflexShared, system_ctx_for_agent};

/// 监督者巡检间隔：实例在内存中极少意外死亡，半秒级足够。
const SUPERVISOR_INTERVAL: Duration = Duration::from_millis(500);

/// 反射会话在 Soma 里的场景标识（诊断 / 轨迹用）
const REFLEX_SCENE: &str = "reflex";

/// 停止反射会话时等待其收尾的上限：超过后由 `shutdown` 直接中止任务
const STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// 一个 Agent 的常驻反射有机体条目
struct ReflexEntry {
    system: SomaSystem<OrganismSignal, OrganismAction>,
    state: Arc<ReflexAgentState>,
}

/// 反射宿主：进程内唯一，但实例表是它的**私有字段**，不是静态总线。
pub struct ReflexHost {
    shared: Arc<ReflexShared>,
    entries: Mutex<HashMap<String, Arc<ReflexEntry>>>,
    /// 正在主动停机的 Agent：监督者期间不得重建，避免与 `stop().await` 竞态。
    stopping: Mutex<HashSet<String>>,
    /// AOP 停机屏障：置位后任何入口都不再新建实例。
    shutdown: AtomicBool,
    supervisor: Mutex<Option<SupervisorHandle>>,
}

struct SupervisorHandle {
    loop_ctl: Arc<ProducerLoop>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl ReflexHost {
    fn new() -> Self {
        Self {
            shared: Arc::new(ReflexShared::new()),
            entries: Mutex::new(HashMap::new()),
            stopping: Mutex::new(HashSet::new()),
            shutdown: AtomicBool::new(false),
            supervisor: Mutex::new(None),
        }
    }

    pub fn global() -> Arc<Self> {
        static HOST: Lazy<Arc<ReflexHost>> = Lazy::new(|| Arc::new(ReflexHost::new()));
        Arc::clone(&HOST)
    }

    /// 注入旁路大脑实现（domain 初始化时调用一次）
    pub fn bind_brain_hook(&self, hook: Arc<dyn ReflexBrainHook>) {
        *self
            .shared
            .brain_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 注入策略脑实现（domain 初始化时调用一次）
    ///
    /// 这是反射通路的「策略中心」端口：当前实现是脚本 + 小脑 / 战术大脑；
    /// 未来可直接换成小模型，宿主与中枢组件不需要改。
    pub fn bind_decision_hook(&self, hook: Arc<dyn ReflexDecisionHook>) {
        *self
            .shared
            .decision_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 注入主动拉取实现（domain 初始化时调用一次）
    pub fn bind_poll_hook(&self, hook: Arc<dyn ReflexPollHook>) {
        *self
            .shared
            .poll_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 注入产物仓储实现（domain 初始化时调用一次）
    pub fn bind_artifact_store(&self, store: Arc<dyn ReflexArtifactStore>) {
        *self
            .shared
            .artifact_store
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(store);
    }

    /// AOP 注入输入主题的生产句柄（只允许 `ReflexInputProducer` 调用）
    pub(crate) fn bind_input_sink(&self, sink: EventSink) {
        *self
            .shared
            .input_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// AOP 注入输出主题的生产句柄（只允许 `ReflexOutputProducer` 调用）
    pub(crate) fn bind_output_sink(&self, sink: EventSink) {
        *self
            .shared
            .output_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// 确保 Agent 的反射有机体已启动；幂等，重复调用返回 false。
    pub fn ensure_started(&self, agent_id: &str) -> bool {
        self.ensure_started_with(agent_id, None)
    }

    /// 启动反射有机体并绑定任务上下文（project/task），供旁路大脑归档产物与建任务。
    /// 已有实例时返回 false（幂等语义不变）；上下文独立保留，监督者重建循环不会丢。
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
            self.shared
                .contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(agent_id.to_string(), context);
        }

        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.contains_key(agent_id) {
            return false;
        }

        // 每个 Agent 一份独立装配：处理器 / 传感器 / 效应器共享该会话的共享端口与态，
        // 不跨 Agent 混用（传感器节拍、判重表与产物快照都按 Agent 隔离）。
        let shared = Arc::clone(&self.shared);
        let initial = shared.artifact(agent_id);
        let state = Arc::new(ReflexAgentState::new(agent_id, initial.as_ref()));
        let soma = Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(OrganismRouter))
            .processor(
                Lane::Reflex,
                Arc::new(ReflexProcessor::new(
                    Arc::clone(&shared),
                    Arc::clone(&state),
                )),
            )
            .sensor(Arc::new(ReflexFrameSensor::new(
                agent_id,
                Arc::clone(&shared),
                Arc::clone(&state),
            )))
            .effector(Arc::new(ReflexOutputEffector::new(Arc::clone(
                &shared.output_sink,
            ))))
            // 与旧快通道同容量：普通队列满时覆盖最旧帧，保住最新态势
            .inbox_capacity(DEFAULT_SIGNAL_CAPACITY)
            .build();
        let soma = match soma {
            Ok(soma) => Arc::new(soma),
            Err(e) => {
                crate::sys_warn!(
                    "[reflex] 反射中枢装配失败: agent_id={}, err={}",
                    agent_id,
                    e
                );
                return false;
            }
        };
        let binding = shared.binding(agent_id);
        let ctx = system_ctx_for_agent(agent_id, binding.as_ref());
        let system = match SomaSystem::start(agent_id, REFLEX_SCENE, ctx, soma) {
            Ok(system) => system,
            Err(e) => {
                crate::sys_warn!(
                    "[reflex] 反射中枢实例启动失败: agent_id={}, err={}",
                    agent_id,
                    e
                );
                return false;
            }
        };
        entries.insert(
            agent_id.to_string(),
            Arc::new(ReflexEntry { system, state }),
        );
        true
    }

    /// 读取会话绑定的任务上下文；无实例 / 未绑定时返回 None。
    pub fn context(&self, agent_id: &str) -> Option<ReflexContext> {
        self.shared.binding(agent_id)
    }

    /// 当前策略周期的 trace run_id：快判判定与大脑思考写同一条轨迹。
    /// 无会话（外部指导先于 reflex 进入）时返回 None，调用方回退旧口径。
    pub fn current_trace_run_id(&self, agent_id: &str) -> Option<String> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .get(agent_id)
            .map(|entry| entry.state.current_run_id())
    }

    /// 一次大脑思考完成（策略可能已改）后切下一轮：后续判定写新 run_id。
    /// 返回切换后的轮次（1-based）；无会话时无操作。
    pub fn advance_strategy_round(&self, agent_id: &str) -> Option<usize> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get(agent_id)?;
        let next = entry.state.strategy_round.fetch_add(1, Ordering::Relaxed) + 1;
        // 去重状态按产物 build 分区（见 brain_report），与思考轮次无关；
        // 这里只推进 trace run_id，不再清任何判重标记。
        Some(next)
    }

    /// 大脑思考失败时清掉本策略版本已反馈记录：这次没产出新策略，
    /// 同一情况必须还能再唤醒一次，否则会卡在「已反馈」上永不重试。
    ///
    /// ⚠️ 这是**整表**清空，只用于显式重置；单次思考失败走
    /// [`Self::mark_brain_report_failed`] 的退避，不要用它——失败清空等于
    /// 放开永久重试，下一帧同场景会立刻再入队。
    pub fn clear_brain_report(&self, agent_id: &str) {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(agent_id)
            && let Ok(mut report) = entry.state.brain_report.lock()
        {
            report.clear();
        }
    }

    /// 一次思考失败：保留判重键、累加失败次数并进入冷却退避。
    ///
    /// 只影响这一条，不误伤同版本其他场景；冷却期内同场景维持兜底（不进队列），
    /// 冷却结束后自动放行重试——**不用删记录**，删了就是无退避的重试风暴。
    pub fn mark_brain_report_failed(&self, agent_id: &str, key: &str) {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(agent_id)
            && let Ok(mut report) = entry.state.brain_report.lock()
        {
            report.mark_failed(key, common::constants::utils::current_timestamp_ms());
        }
    }

    /// 一次思考成功：该情况已被处理过，同键不再唤醒（直到策略版本变化）。
    pub fn mark_brain_report_succeeded(&self, agent_id: &str, key: &str) {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(agent_id)
            && let Ok(mut report) = entry.state.brain_report.lock()
        {
            report.mark_succeeded(key);
        }
    }

    /// 把指导入队并尝试启动（或复用）旁路大脑 worker（退出复盘也走这里）。
    pub fn enqueue_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: GuidanceItem,
    ) -> bool {
        self.shared.enqueue_guidance(ctx, agent_id, item)
    }

    /// 当前 Agent 的产物快照（产物刷新不重复读盘 / 查库）。
    pub fn artifact(&self, agent_id: &str) -> Option<ReflexArtifact> {
        self.shared.artifact(agent_id)
    }

    /// 脚本 `poll_interval_ms` 落地入口：只改会话内存节拍，不碰产物文件。
    ///
    /// 用 `session_id` 防串场：调参任务异步执行，期间会话可能已重建，旧任务不得
    /// 改写新会话的节拍。会话已停 / 不匹配时静默丢弃。
    pub fn apply_poll_interval(&self, agent_id: &str, session_id: &str, interval_ms: u64) {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(agent_id)
            && entry.state.session_id == session_id
        {
            entry.state.apply_poll_interval(interval_ms);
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

        let entry = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        let stopped = if let Some(entry) = entry {
            let binding = self.shared.binding(agent_id);
            stop_entry(&entry).await;
            // trace 关闭属于 domain 写穿出口；宿主只把会话身份与停止语义交回去。
            let trace = entry.state.trace_snapshot();
            if let Some(hook) = self.shared.decision_hook() {
                let ctx = system_ctx_for_agent(agent_id, binding.as_ref());
                hook.on_session_stopped(&ctx, agent_id, &trace, ReflexSessionClose::Stopped)
                    .await;
            }
            self.shared
                .contexts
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
        let entries: Vec<(String, Arc<ReflexEntry>)> = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for (agent_id, entry) in entries {
            let binding = self.shared.binding(&agent_id);
            stop_entry(&entry).await;
            let trace = entry.state.trace_snapshot();
            if let Some(hook) = self.shared.decision_hook() {
                let ctx = system_ctx_for_agent(&agent_id, binding.as_ref());
                hook.on_session_stopped(&ctx, &agent_id, &trace, ReflexSessionClose::Stopped)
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
            let has_entry = self
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&agent_id);
            if !has_entry && self.ensure_started(&agent_id) {
                crate::sys_warn!("[reflex] 会话监督者重建: agent_id={}", agent_id);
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
        self.refresh_artifact_inner(ctx, agent_id, None, true).await;
    }

    /// 按任务上下文刷新：任务产物是权威源；工作区加载仅用于模式入口兜底。
    pub async fn refresh_artifact_scoped(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        scope: &ReflexArtifactScope,
    ) {
        self.refresh_artifact_inner(ctx, agent_id, Some(scope), true)
            .await;
    }

    /// 模式入口加载产物：失败只记日志，**不自动给大脑派发修复指导**。
    ///
    /// 进入专注模式只是启动快通道，不应因为「首次尚未配置产物」就自动拉起
    /// 一次大脑思考（空产物 / 新任务无任务产物都是正常初始态，不是修改失败）。
    /// 运行期产物更新失败仍走 [`Self::refresh_artifact_scoped`] 通知大脑闭环修正。
    pub async fn refresh_artifact_on_entry(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        scope: Option<&ReflexArtifactScope>,
    ) {
        self.refresh_artifact_inner(ctx, agent_id, scope, false)
            .await;
    }

    async fn refresh_artifact_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        scope: Option<&ReflexArtifactScope>,
        notify_failure: bool,
    ) {
        let Some(store) = self
            .shared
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
                // 只有运行期更新才把原因发回 Agent 让它修正产物后重注册形成闭环；
                // 模式入口首次加载失败不自动拉起大脑思考（见 refresh_artifact_on_entry）。
                crate::sys_warn!(
                    "[reflex] 产物加载失败，保留上一版快照: agent_id={} reason={}",
                    agent_id,
                    reason
                );
                if notify_failure {
                    self.notify_artifact_failure(ctx, agent_id, &reason);
                }
                return;
            }
        };
        let changed = self
            .shared
            .artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .is_none_or(|old| old != &artifact);
        if !changed {
            return;
        }
        self.shared
            .artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(agent_id.to_string(), artifact.clone());

        // 产物改了拉取间隔 / 工具 / 开关 → 运行中的传感器下一拍就按新配置跑。
        // 没有实例时只更新缓存，等 ensure_started 启动时从缓存取初值。
        {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.get(agent_id) {
                entry.state.update_poll_spec(artifact.poll.clone());
                entry
                    .state
                    .set_strategy_ready(artifact.has_compiled_snapshot());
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
            .shared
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
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(agent_id)
    }

    /// 模拟会话意外死亡：绕过 `stopping` 标记、直接销毁实例，让监督者有机会重建。
    #[cfg(test)]
    pub(crate) async fn crash_session_for_test(&self, agent_id: &str) -> bool {
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        if let Some(entry) = entry {
            stop_entry(&entry).await;
            true
        } else {
            false
        }
    }

    /// 快通道对外投递口：把一条消息作为「上行指导信号」直接投进会话。
    ///
    /// 语义是**实时对话**（best-effort）：没有会话 / 队列满 / 发布失败 → 返回 Err，
    /// 由调用方决定回退强队列还是当作丢弃。正文不在这里搬运，信号只带 `message_id`；
    /// 旁路大脑每轮调 LLM 前会按游标从库里拉最新消息兜底，所以丢信号不丢消息。
    ///
    /// 上下文：信号携带消息自带/会话绑定的 project/task（路由已保证只有显式匹配
    /// 绑定上下文的消息会走到这里，此处绑定仅作防御性回退）。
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
            .shared
            .input_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| err!(Internal, "reflex input producer 尚未启动"))?;
        sink.emit(ctx, ReflexInputEvent::new(agent_id, signal))
            .await
    }

    /// 输入消费者的路由：事件里的 `agent_id` 决定提交到哪个 Soma 实例。
    ///
    /// ⚠️ 快通道语义：没有实例 / 中枢已关闭 → **直接丢**，不重建、不重投、不阻塞
    /// AOP 发布线程。丢弃只留可观测性（output 事件 + 指导类 warn）。
    pub(crate) async fn route_input(
        &self,
        _ctx: RequestContext,
        event: serde_json::Value,
    ) -> Result<()> {
        let event: ReflexInputEvent = serde_json::from_value(event)
            .map_err(|e| err!(InvalidRequest, "非法 reflex input 事件: {}", e))?;
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&event.agent_id)
            .cloned();
        match entry {
            Some(entry) => {
                let outcome = entry
                    .system
                    .submit(OrganismSignal::reflex_frame(vec![event.signal.clone()]));
                match outcome {
                    SubmitOutcome::Woken(_) | SubmitOutcome::Delivered(_) => Ok(()),
                    _ => {
                        self.report_drop(&event.agent_id, &event.signal, "channel_unavailable")
                            .await;
                        Ok(())
                    }
                }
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
            crate::sys_warn!(
                "[reflex] 指导信号丢弃(不重投): agent_id={}, reason={}, message_id={}",
                agent_id,
                reason,
                message_id
            );
        }

        let Some(sink) = self.shared.output_sink() else {
            return;
        };
        let ctx = RequestContext::new_system();
        if let Err(e) = sink
            .emit(&ctx, ReflexOutputEvent::dropped(agent_id, signal, reason))
            .await
        {
            crate::sys_warn!(
                "[reflex] 丢弃事件上报失败: agent_id={}, err={}",
                agent_id,
                e
            );
        }
    }
}

/// 停掉一个实例里的反射会话：先停节拍、取消活跃 Run 并等它自然收尾，再关停实例
async fn stop_entry(entry: &ReflexEntry) {
    entry.state.poll_ctl.stop();
    if entry.system.is_active(Lane::Reflex) {
        entry.system.cancel(Lane::Reflex);
        let deadline = tokio::time::Instant::now() + STOP_WAIT_TIMEOUT;
        while entry.system.is_active(Lane::Reflex) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    entry.system.shutdown();
}

/// 构造带 agent_id 的系统上下文（测试辅助 / 兼容旧路径导出）
#[cfg(test)]
pub(crate) use super::state::system_ctx_for_agent as ctx_for_agent;

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
