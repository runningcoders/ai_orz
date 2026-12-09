//! Agent 运行时状态管理器
//!
//! 纯内存状态，全局单例，不持久化。
//! 服务重启后状态自动重置（Agent 相当于自动休息）。

use crate::models::events::AgentStateEvent;
use crate::pkg::RequestContext;
use common::enums::AgentRuntimeMode;
use common::enums::AgentRuntimeState;
use common::enums::ThinkingScene;
use dashmap::DashMap;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// 链深判定（`chain_reply`）小脑熔断的缺省阈值
///
/// 连续 3 次 **transport 级**失败（`timeout` / `call_error`）后跳过后续尝试。
/// 取 3 而非 1：一次抖动不该让整条链失去快判断；也不是 10：每条白等一个超时，
/// 3 次已经付了 3 秒。
pub const CEREBELLUM_FAILURE_THRESHOLD: usize = 3;

/// 熔断期间每 N 次尝试放一次**真探针**（自愈）
///
/// 纯计数、无时钟 ⇒ 单测确定性可复现；周期 = 5 次尝试（4 次跳过 + 第 5 次探针）。
/// 没有它，熔断只能等进程重启才解除 —— 在「每条入站消息重建 Brain」的接线形态下
/// 等价于「永久关闭」。
pub const CEREBELLUM_PROBE_EVERY: usize = 5;

/// 小脑熔断的单次尝试裁决
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CerebellumGuardVerdict {
    /// 未熔断（或该 Agent 从未出现过 transport 级失败）—— 正常发请求
    Allow,
    /// 熔断中 —— 本次跳过：零渲染 / 零配额 / 零请求
    Skip,
    /// 熔断中但到了探针周期 —— 放行一次真请求，用来判断端点是否已恢复
    Probe,
}

/// Agent 运行时信息（内存中）
#[derive(Debug, Clone)]
pub struct AgentRuntimeInfo {
    pub state: AgentRuntimeState,
    /// 运行模式（与 state 正交）
    ///
    /// ⚠️ `Reflex` 是常驻的：不随 `set_idle` / `set_busy` / `set_resting` 变化，
    /// 只由 `enter_reflex` / `exit_reflex` 显式切换。Busy + Reflex 合法（边打边想）。
    pub mode: AgentRuntimeMode,
    /// 当前处理的消息 ID（仅 Busy 时有效）
    pub current_message_id: Option<String>,
    /// 状态开始时间戳（毫秒）
    pub state_started_at: i64,
    /// 当前关联的任务 ID
    ///
    /// 常规模式：跟消息走——`set_busy` 写入、`set_idle` 清空、`set_resting` 保留。
    /// 反射模式：进入时随模式一并**锁定**（沉浸于单一上下文，跟模式走而非跟消息走），
    /// `set_idle` 不清空、`set_busy` 不被消息上下文改写，直到退出反射后的状态收尾才释放。
    /// 工作台据此在反射空闲期也能常驻展示关联任务。
    pub task_id: Option<String>,
    /// 当前关联的项目 ID（语义同 [`Self::task_id`]）
    pub project_id: Option<String>,
    /// 思考运行时（仅 Busy 时有值）
    pub think_runtime: Option<Arc<AgentThinkRuntime>>,
    /// 最近一次 LLM 调用的上下文长度（prompt token 数）
    ///
    /// 纯内存指标，**不入库**（DuckDB / SQLite 都不写）——它只在「此刻这一轮的上下
    /// 文有多大」上有意义，没有时序价值，落表只会放大存储与查询成本。
    /// 用途：让使用者直观看到 Agent 的上下文思考强度。
    ///
    /// 由 think_loop 每轮覆盖更新；**Agent 转 Idle / Resting 后仍保留最后一次的值**
    /// （思考结束后仍能回看），仅服务重启归零。
    pub context_length: u64,
    /// 上下文压缩触发阈值（与 `context_length` 同口径的 prompt token 数）
    ///
    /// 与 [`ContextOverflowPolicy`](crate::pkg::policy::builtin::ContextOverflowPolicy)
    /// 同源：`recommended_context_length` 优先，否则 `max_context_length * 0.6`。
    /// 由 `build_policy_for_scene` 在每次思考循环开始时写入，同样**纯内存不入库**。
    ///
    /// 只上报原始值，百分比由前端按 `context_length / context_length_threshold` 计算。
    /// 0 = 未配置（前端退化为不展示进度）。
    pub context_length_threshold: u64,
    /// 链深判定（`chain_reply`）小脑端点的**连续 transport 级失败次数**
    /// （只计 `timeout` / `call_error`；有应答一律清零）
    ///
    /// 纯内存、不落 DB、不跨进程、服务重启归零。
    ///
    /// ⚠️ 刻意**不随 Busy ↔ Idle / Resting 转换清空**：熔断是「端点可用性」事实，
    /// 与「这个 Agent 此刻在不在思考」无关。若 `set_idle` 顺手清零，熔断会在每条
    /// 消息收尾时被重置一次 —— 而 Brain 也是每条消息重建，等于熔断从未存在。
    pub cerebellum_consecutive_failures: u32,
    /// 熔断期间已跳过的尝试次数；满 [`CEREBELLUM_PROBE_EVERY`] 放一次真探针
    ///
    /// 同样不随状态转换清空（探针周期必须跨消息累计，否则永远等不到第 5 次）。
    pub cerebellum_skipped_since_probe: u32,
}

impl Default for AgentRuntimeInfo {
    fn default() -> Self {
        Self {
            state: AgentRuntimeState::Idle,
            mode: AgentRuntimeMode::Standard,
            current_message_id: None,
            state_started_at: 0,
            task_id: None,
            project_id: None,
            think_runtime: None,
            context_length: 0,
            context_length_threshold: 0,
            cerebellum_consecutive_failures: 0,
            cerebellum_skipped_since_probe: 0,
        }
    }
}

/// 思考状态
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThinkStatus {
    #[default]
    Thinking,
    Cancelled,
    Finished,
}

/// 思考运行时快照（前端查询用，原子读写）
#[derive(Debug, Clone, Default)]
pub struct ThinkRuntimeSnapshot {
    pub agent_id: String,
    pub trace_id: String,
    /// 场景（ThinkingScene 枚举，定义在 common 层，无循环依赖）
    pub scene: ThinkingScene,
    pub round: usize,
    pub max_rounds: usize,
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub total_tokens: u64,
    pub tool_call_count: usize,
    pub status: ThinkStatus,
    pub started_at: i64,
    pub last_updated_at: i64,
}

impl ThinkRuntimeSnapshot {
    pub fn new(agent_id: String, trace_id: String) -> Self {
        let now = common::constants::utils::current_timestamp_ms();
        Self {
            agent_id,
            trace_id,
            started_at: now,
            last_updated_at: now,
            ..Default::default()
        }
    }

    /// think_loop 每轮上报时更新快照
    #[allow(clippy::too_many_arguments)]
    pub fn report_round(
        &mut self,
        trace_id: &str,
        scene: ThinkingScene,
        round: usize,
        max_rounds: usize,
        tokens_input: u64,
        tokens_output: u64,
        total_tokens: u64,
        tool_call_count: usize,
    ) {
        self.trace_id = trace_id.to_string();
        self.scene = scene;
        self.round = round;
        self.max_rounds = max_rounds;
        self.tokens_input = tokens_input;
        self.tokens_output = tokens_output;
        self.total_tokens = total_tokens;
        self.tool_call_count = tool_call_count;
        self.last_updated_at = common::constants::utils::current_timestamp_ms();
    }
}

/// Agent 思考运行时：跟着 Agent 状态走，Busy 时存在，Idle 时清理
/// 持有 cancel 信号 + 运行时快照，由 think_loop 每轮上报
pub struct AgentThinkRuntime {
    agent_id: String,
    cancel_flag: Arc<AtomicBool>,
    snapshot: RwLock<ThinkRuntimeSnapshot>,
}

impl std::fmt::Debug for AgentThinkRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot.read().map(|s| s.clone()).unwrap_or_default();
        f.debug_struct("AgentThinkRuntime")
            .field("agent_id", &self.agent_id)
            .field("cancelled", &self.cancel_flag.load(Ordering::Relaxed))
            .field("snapshot", &snap)
            .finish()
    }
}

impl AgentThinkRuntime {
    pub fn new(agent_id: String, trace_id: String) -> Self {
        Self {
            agent_id: agent_id.clone(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            snapshot: RwLock::new(ThinkRuntimeSnapshot::new(agent_id, trace_id)),
        }
    }

    /// 获取 agent_id
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// 获取 cancel_flag 的 Arc 引用（用于构造 UserCancelPolicy）
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    /// think_loop 每轮上报时调用
    #[allow(clippy::too_many_arguments)]
    pub fn report_round(
        &self,
        trace_id: &str,
        scene: ThinkingScene,
        round: usize,
        max_rounds: usize,
        tokens_input: u64,
        tokens_output: u64,
        total_tokens: u64,
        tool_call_count: usize,
    ) {
        if let Ok(mut snap) = self.snapshot.write() {
            snap.report_round(
                trace_id,
                scene,
                round,
                max_rounds,
                tokens_input,
                tokens_output,
                total_tokens,
                tool_call_count,
            );
        }
    }

    /// 标记为完成（think_loop 正常结束时调用）
    pub fn finish(&self) {
        if let Ok(mut snap) = self.snapshot.write() {
            snap.status = ThinkStatus::Finished;
        }
    }

    /// 用户取消（由 StateManager.cancel_thinking 调用）
    pub fn cancel(&self) -> bool {
        self.cancel_flag.store(true, Ordering::Relaxed);
        if let Ok(mut snap) = self.snapshot.write() {
            snap.status = ThinkStatus::Cancelled;
        }
        true
    }

    /// 是否已取消（think_loop 每轮检查）
    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Relaxed)
    }

    /// 获取运行时快照（前端查询用）
    pub fn snapshot(&self) -> ThinkRuntimeSnapshot {
        self.snapshot.read().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Agent 运行时状态管理器（全局单例）
pub struct AgentRuntimeStateManager {
    states: DashMap<String, AgentRuntimeInfo>,
}

impl AgentRuntimeStateManager {
    /// 创建新的管理器实例（用于测试）
    pub fn new() -> Self {
        Self {
            states: DashMap::new(),
        }
    }

    /// 获取全局单例
    pub fn global() -> Arc<Self> {
        use std::sync::OnceLock;
        static INSTANCE: OnceLock<Arc<AgentRuntimeStateManager>> = OnceLock::new();
        INSTANCE.get_or_init(|| Arc::new(Self::new())).clone()
    }

    /// 注销 Agent 的运行时条目（软删 Agent / 目标已不存在时调用）
    ///
    /// `set_idle` / `set_busy` / `record_*` 等写入口一律 `entry().or_default()`，
    /// 只要拿 id 调一次就会凭空建条目；原本又没有删除入口，条目只能随进程退出
    /// 消失 —— 已删 Agent 的 Idle 残留会被 `list_runtime_agents` 读成幽灵席位。
    ///
    /// 若该 Agent 正在思考，先发取消信号再移除，避免思考循环拿着已失效的运行时
    /// 继续跑（cancel flag 随条目一起被丢掉）。返回移除前是否存在该条目。
    pub fn remove(&self, agent_id: &str) -> bool {
        self.cancel_thinking(agent_id);
        self.states.remove(agent_id).is_some()
    }

    /// 设置 Agent 为空闲状态
    pub fn set_idle(&self, agent_id: &str) {
        let from_state = self.get_state(agent_id);
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        entry.state = AgentRuntimeState::Idle;
        entry.current_message_id = None;
        // 反射模式的业务上下文是「锁定」的（进入时绑定，跟模式走而非跟消息走），
        // 空闲不等于退出——复盘结束 / BusyGuard 收尾都会走到这里，不能清掉关联项目/任务，
        // 否则工作台在反射空闲期显示「（未关联）」。常规模式沿用 set_idle 清空语义。
        if entry.mode != AgentRuntimeMode::Reflex {
            entry.task_id = None;
            entry.project_id = None;
        }
        entry.think_runtime = None;
        entry.state_started_at = common::constants::utils::current_timestamp_ms();
        drop(entry); // 释放 dashmap 借用
        self.notify_state_change(agent_id, state_str(from_state), "idle", None);
    }

    /// 挂载思考运行时（consumer 创建后调用）
    ///
    /// ⚠️ 必须在 entry 不存在时也创建它：调用方（`init_think_runtime_and_policy`）
    /// 在很多路径上**先于** `set_busy`/`set_resting` 执行（例如 `awaken` 里
    /// `build_deps` 在 `run_legacy_awaken` 的 `set_busy` 之前）。若只在 entry
    /// 已存在时才写入，这里会变成静默 no-op —— 于是 Agent 被 `set_busy` 标成
    /// Busy（前端显示「思考中」），但 `think_runtime` 一直是 `None`，`cancel_thinking`
    /// 读到 `None` 就返回 `NotThinking`（「当前没有在思考」）。这正是「显示忙碌却
    /// 无法取消」的错配根因。改用 `entry().or_default()` 与 `set_busy`/`set_idle`
    /// 同构，调用顺序不再影响挂载结果。
    pub fn set_think_runtime(&self, agent_id: &str, think_runtime: Arc<AgentThinkRuntime>) {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        entry.think_runtime = Some(think_runtime);
    }

    /// 清理思考运行时（BusyGuard Drop 时调用）
    pub fn clear_think_runtime(&self, agent_id: &str) {
        if let Some(mut entry) = self.states.get_mut(agent_id) {
            entry.think_runtime = None;
        }
    }

    /// 取消思考（cancel-thinking 接口调用）
    ///
    /// 返回 true 表示成功取消（Agent 正在思考），
    /// 返回 false 表示 Agent 当前未在思考或运行时已清理。
    pub fn cancel_thinking(&self, agent_id: &str) -> bool {
        if let Some(entry) = self.states.get(agent_id)
            && let Some(ref think_runtime) = entry.think_runtime
        {
            return think_runtime.cancel();
        }
        false
    }

    /// 记录最近一次 LLM 调用的上下文长度（prompt token 数）
    ///
    /// 纯内存写入，由 think_loop 每轮覆盖更新（见 [`AgentRuntimeInfo::context_length`]）。
    /// 刻意**不随 set_idle / set_resting 清零**：思考结束后仍需回看最后一次的上下文规模。
    pub fn record_context_length(&self, agent_id: &str, context_length: u64) {
        self.states
            .entry(agent_id.to_string())
            .or_default()
            .context_length = context_length;
    }

    /// 记录上下文压缩触发阈值（纯内存，见 [`AgentRuntimeInfo::context_length_threshold`]）
    ///
    /// 由 `build_policy_for_scene` 在思考循环开始时写入。与 `record_context_length`
    /// 一样不随 set_idle / set_resting 清零。
    pub fn record_context_length_threshold(&self, agent_id: &str, threshold: u64) {
        self.states
            .entry(agent_id.to_string())
            .or_default()
            .context_length_threshold = threshold;
    }

    /// 链深判定小脑熔断：判定本次尝试能不能发请求
    ///
    /// ⚠️ **有副作用**：`Skip` / `Probe` 都会推进探针计数，因此调用点必须保证
    /// 「一次尝试只调一次」，不要在同一跳里反复调用。
    pub fn cerebellum_guard_verdict(&self, agent_id: &str) -> CerebellumGuardVerdict {
        let Some(mut entry) = self.states.get_mut(agent_id) else {
            // 无运行时状态 = 从未记录过失败 ⇒ 正常放行
            return CerebellumGuardVerdict::Allow;
        };
        if (entry.cerebellum_consecutive_failures as usize) < CEREBELLUM_FAILURE_THRESHOLD {
            return CerebellumGuardVerdict::Allow;
        }
        let next = entry.cerebellum_skipped_since_probe.saturating_add(1);
        entry.cerebellum_skipped_since_probe = next;
        if (next as usize) >= CEREBELLUM_PROBE_EVERY {
            // 到周期：放一次真探针，并把周期计数归零（探针若失败，重新数 5 次）
            entry.cerebellum_skipped_since_probe = 0;
            CerebellumGuardVerdict::Probe
        } else {
            CerebellumGuardVerdict::Skip
        }
    }

    /// 当前连续 transport 级失败次数（只读，不推进任何计数）
    pub fn cerebellum_consecutive_failures(&self, agent_id: &str) -> u32 {
        self.states
            .get(agent_id)
            .map(|entry| entry.cerebellum_consecutive_failures)
            .unwrap_or(0)
    }

    /// 当前熔断期间已跳过的次数（只读）
    pub fn cerebellum_skipped_since_probe(&self, agent_id: &str) -> u32 {
        self.states
            .get(agent_id)
            .map(|entry| entry.cerebellum_skipped_since_probe)
            .unwrap_or(0)
    }

    /// 熔断是否已开闸（只读；阈值见 [`CEREBELLUM_FAILURE_THRESHOLD`]）
    pub fn is_cerebellum_circuit_open(&self, agent_id: &str) -> bool {
        (self.cerebellum_consecutive_failures(agent_id) as usize) >= CEREBELLUM_FAILURE_THRESHOLD
    }

    /// 记一次 transport 级失败（`timeout` / `call_error`），返回累计后的连续次数
    pub fn record_cerebellum_transport_failure(&self, agent_id: &str) -> u32 {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        let next = entry.cerebellum_consecutive_failures.saturating_add(1);
        entry.cerebellum_consecutive_failures = next;
        next
    }

    /// 记一次「端点有应答」：连续失败与探针计数一起清零
    ///
    /// 「有应答」不等于「有可用结论」：低置信 / 幻觉选项也走这里 ——
    /// 熔断判的是端点可用性，不是判断质量。
    pub fn record_cerebellum_healthy(&self, agent_id: &str) {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        entry.cerebellum_consecutive_failures = 0;
        entry.cerebellum_skipped_since_probe = 0;
    }

    /// 查询思考运行时快照（runtime-status 接口调用）
    pub fn get_think_runtime_snapshot(&self, agent_id: &str) -> Option<ThinkRuntimeSnapshot> {
        self.states
            .get(agent_id)
            .and_then(|entry| entry.think_runtime.as_ref().map(|tr| tr.snapshot()))
    }

    /// 设置 Agent 为休息状态
    pub fn set_resting(&self, agent_id: &str) {
        let from_state = self.get_state(agent_id);
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        entry.state = AgentRuntimeState::Resting;
        entry.current_message_id = None;
        // 注意：task_id / project_id 保留不清空
        // 沉淀（sleep_and_settle）在 awaken 的 Busy 期间触发，仍在同一业务上下文中
        entry.state_started_at = common::constants::utils::current_timestamp_ms();
        drop(entry);
        self.notify_state_change(agent_id, state_str(from_state), "resting", None);
    }

    /// 解析 Busy 时写入的业务上下文。
    ///
    /// 常规模式：完全用消息带来的 task/project（跟消息走）。
    /// 反射模式：上下文是进入时锁定的，游离消息（不带 project/task）不该抹掉它——
    /// 只在锁定值为空时才用消息值兜底（兼容尚未写入锁定的竞态窗口）。
    fn busy_context(
        mode: AgentRuntimeMode,
        locked: (Option<&str>, Option<&str>),
        incoming: (Option<&str>, Option<&str>),
    ) -> (Option<String>, Option<String>) {
        let (locked_task, locked_project) = locked;
        let (task, project) = incoming;
        if mode == AgentRuntimeMode::Reflex {
            (
                locked_task.or(task).map(str::to_string),
                locked_project.or(project).map(str::to_string),
            )
        } else {
            (task.map(str::to_string), project.map(str::to_string))
        }
    }

    /// 设置 Agent 为忙碌状态
    ///
    /// task_id / project_id 为业务上下文，整个 Busy 期间不变，
    /// 用于前端按任务/项目视角过滤运行中 Agent。反射模式下改用锁定上下文（见 [`Self::busy_context`]）。
    pub fn set_busy(
        &self,
        agent_id: &str,
        message_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) {
        let from_state = self.get_state(agent_id);
        let msg_id = message_id.to_string();
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        entry.state = AgentRuntimeState::Busy;
        entry.current_message_id = Some(msg_id.clone());
        let (task, project) = Self::busy_context(
            entry.mode,
            (entry.task_id.as_deref(), entry.project_id.as_deref()),
            (task_id, project_id),
        );
        entry.task_id = task;
        entry.project_id = project;
        entry.state_started_at = common::constants::utils::current_timestamp_ms();
        drop(entry);
        self.notify_state_change(agent_id, state_str(from_state), "busy", Some(msg_id));
    }

    /// 原子地尝试设置 Busy 状态
    ///
    /// 如果 Agent 当前是 Idle，设置为 Busy 并返回 true。
    /// 如果 Agent 当前是 Busy 或 Resting，返回 false（未修改状态）。
    ///
    /// 修复 TOCTOU 竞态：consumer 的 is_unavailable 检查与 awaken 的 set_busy 之间
    /// 会被其他 worker 插入，导致同一 Agent 被并发唤醒。
    pub fn try_set_busy(
        &self,
        agent_id: &str,
        message_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) -> bool {
        let from_state;
        let msg_id = message_id.to_string();
        {
            let mut entry = self.states.entry(agent_id.to_string()).or_default();
            if entry.state.is_unavailable() {
                return false;
            }
            from_state = entry.state;
            entry.state = AgentRuntimeState::Busy;
            entry.current_message_id = Some(msg_id.clone());
            let (task, project) = Self::busy_context(
                entry.mode,
                (entry.task_id.as_deref(), entry.project_id.as_deref()),
                (task_id, project_id),
            );
            entry.task_id = task;
            entry.project_id = project;
            entry.state_started_at = common::constants::utils::current_timestamp_ms();
        }
        self.notify_state_change(agent_id, state_str(from_state), "busy", Some(msg_id));
        true
    }

    /// 原子地尝试进入休息状态（睡眠沉淀专用）
    ///
    /// 如果 Agent 当前是 Idle，设置为 Resting 并返回 true。
    /// 如果 Agent 当前是 Busy 或 Resting，返回 false（未修改状态）。
    ///
    /// 与 [`set_resting`](Self::set_resting) 的差异：加了「空闲才可进入」的原子判定，
    /// 且**保留 task_id / project_id**（与 `set_resting` 一致：沉淀仍属同一业务上下文）、
    /// 不触碰 think_runtime（沉淀自己会挂新的思考运行时）。
    ///
    /// 设计意图：与 [`try_set_busy`](Self::try_set_busy) 对称，供定时触发链路
    /// 「抢占 Agent → 失败即排队重试」使用。若像以前那样先 `is_unavailable()` 查询、
    /// 再在别处 `set_resting`，两段之间会被消息链路插入，导致沉淀覆盖正在跑的唤醒。
    pub fn try_set_resting(&self, agent_id: &str) -> bool {
        let from_state;
        {
            let mut entry = self.states.entry(agent_id.to_string()).or_default();
            if entry.state.is_unavailable() {
                return false;
            }
            from_state = entry.state;
            entry.state = AgentRuntimeState::Resting;
            entry.current_message_id = None;
            // 注意：task_id / project_id 保留不清空（与 set_resting 一致）
            entry.state_started_at = common::constants::utils::current_timestamp_ms();
        }
        self.notify_state_change(agent_id, state_str(from_state), "resting", None);
        true
    }

    /// 进入反射模式（常驻快通道），并**锁定**业务上下文。
    ///
    /// 与 [`try_set_busy`](Self::try_set_busy) 的区别：mode 是**正交维度**，不做
    /// `is_unavailable()` 抢占判定——反射不占用「一次性认知 run」的状态位。
    /// 因此 Busy + Reflex 是合法组合（慢通道唤醒不打断快通道 tick）。
    ///
    /// 反射是「先锁定上下文再沉浸其中」：`task_id/project_id` 随模式一并写入，
    /// 之后 `set_idle` 不清、`set_busy` 不改写，工作台据此常驻展示关联项目/任务。
    /// 这与常规模式「上下文跟消息走」相反。
    ///
    /// 返回 true 表示模式确实发生了变化（Standard → Reflex）；已经是 Reflex 时为 false。
    /// ⚠️ 已是 Reflex 时**不覆盖**已锁定的上下文（同任务重复点幂等；换任务的冲突在
    /// Domain 层已拦下并走「退出 → 重进」，不会带着新 target 走到这里）。
    /// ⚠️ 不触碰 state / think_runtime，也不发 state 变更事件。
    pub fn enter_reflex(
        &self,
        agent_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) -> bool {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        if entry.mode == AgentRuntimeMode::Reflex {
            return false;
        }
        entry.mode = AgentRuntimeMode::Reflex;
        entry.task_id = task_id.map(str::to_string);
        entry.project_id = project_id.map(str::to_string);
        true
    }

    /// 退出反射模式，回到常规模式
    ///
    /// 返回 true 表示模式确实发生了变化（Reflex → Standard）。
    /// ⚠️ 不触碰 state，不取消正在跑的慢通道思考。
    /// 与 `enter_reflex` 对称：解锁业务上下文——退出后不再沉浸于锁定任务，
    /// 上下文重新「跟消息走」。复盘挂着的 BusyGuard 收尾会再走常规 set_idle 清空。
    pub fn exit_reflex(&self, agent_id: &str) -> bool {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        if entry.mode == AgentRuntimeMode::Standard {
            return false;
        }
        entry.mode = AgentRuntimeMode::Standard;
        entry.task_id = None;
        entry.project_id = None;
        true
    }

    /// 获取 Agent 运行模式（条目不存在时为 Standard）
    pub fn get_mode(&self, agent_id: &str) -> AgentRuntimeMode {
        self.states
            .get(agent_id)
            .map(|entry| entry.mode)
            .unwrap_or(AgentRuntimeMode::Standard)
    }

    /// 列出处于 reflex 模式的 Agent（供会话监督者读期望态）
    ///
    /// ⚠️ 只读 id，不克隆运行时快照；不存在的条目天然不在集合内。
    pub fn list_reflex_agents(&self) -> Vec<String> {
        self.states
            .iter()
            .filter(|entry| entry.value().mode == AgentRuntimeMode::Reflex)
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// 获取 Agent 运行时信息
    pub fn get(&self, agent_id: &str) -> Option<AgentRuntimeInfo> {
        self.states.get(agent_id).map(|v| v.clone())
    }

    /// 获取 Agent 运行时状态（不存在则返回 Idle）
    pub fn get_state(&self, agent_id: &str) -> AgentRuntimeState {
        self.get(agent_id)
            .map(|info| info.state)
            .unwrap_or(AgentRuntimeState::Idle)
    }

    /// 按「正在处理的消息 ID」反查 Agent（`current_message_id` 的反向索引）
    ///
    /// 用途：撤回一条**正在处理**的消息时，入口只有 `message_id`，而取消信号
    /// （[`Self::cancel_thinking`]）按 `agent_id` 发 —— 两者之间需要这层反查。
    ///
    /// 为什么不看 `messages.status == Processing`：该状态**当前没有任何写入路径**
    /// （生产代码只写 `Pending` / `Processed`），在飞消息在库里仍是 `Pending`，
    /// 只看 DB 会把「正在跑」误判成「排队中」。运行时状态才是唯一可靠的在飞依据。
    ///
    /// 同一时刻一条消息最多被一个 Agent 持有（AOP `order_key` 串行保证），
    /// 因此取首个命中即可；撤回是低频动作，遍历成本可接受。
    pub fn find_busy_agent_by_message(&self, message_id: &str) -> Option<String> {
        self.states
            .iter()
            .find(|entry| entry.value().current_message_id.as_deref() == Some(message_id))
            .map(|entry| entry.key().clone())
    }

    /// Agent 是否不可用（忙碌或休息）
    pub fn is_unavailable(&self, agent_id: &str) -> bool {
        self.get_state(agent_id).is_unavailable()
    }

    /// 查询运行中 Agent 列表（带过滤参数）
    ///
    /// 过滤参数均为 Option，None 表示不过滤。
    /// state_filter: "busy" / "resting" / "idle"（None 返回全部）
    pub fn list_runtime_agents(
        &self,
        state_filter: Option<&str>,
        task_id_filter: Option<&str>,
        project_id_filter: Option<&str>,
    ) -> Vec<(String, AgentRuntimeInfo)> {
        self.states
            .iter()
            .filter(|entry| {
                let info = entry.value();
                // 状态过滤
                if let Some(state) = state_filter {
                    let info_state = match info.state {
                        AgentRuntimeState::Idle => "idle",
                        AgentRuntimeState::Busy => "busy",
                        AgentRuntimeState::Resting => "resting",
                    };
                    if info_state != state {
                        return false;
                    }
                }
                // 任务 ID 过滤
                if let Some(tid) = task_id_filter
                    && info.task_id.as_deref() != Some(tid)
                {
                    return false;
                }
                // 项目 ID 过滤
                if let Some(pid) = project_id_filter
                    && info.project_id.as_deref() != Some(pid)
                {
                    return false;
                }
                true
            })
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect()
    }

    /// 发布状态变更事件（AOP 同步转发）
    ///
    /// 同步方法中无法 await，使用 tokio::spawn 异步发布事件。
    /// 事件为 fire-and-forget，不影响业务流程。
    /// 无 Tokio runtime 上下文时（如单元测试）跳过事件发布。
    fn notify_state_change(
        &self,
        agent_id: &str,
        from_state: &str,
        to_state: &str,
        message_id: Option<String>,
    ) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let agent_id = agent_id.to_string();
        let from_state = from_state.to_string();
        let to_state = to_state.to_string();
        tokio::spawn(async move {
            let _ = crate::pkg::aop::publish(
                &RequestContext::new_system(),
                AgentStateEvent::new(&agent_id, &from_state, &to_state, message_id),
            )
            .await;
        });
    }
}

impl Default for AgentRuntimeStateManager {
    fn default() -> Self {
        Self::new()
    }
}

/// 将 AgentRuntimeState 转为字符串（事件用）
fn state_str(state: AgentRuntimeState) -> &'static str {
    match state {
        AgentRuntimeState::Idle => "idle",
        AgentRuntimeState::Busy => "busy",
        AgentRuntimeState::Resting => "resting",
    }
}
#[cfg(test)]
#[path = "agent_runtime_state_tests.rs"]
mod tests;
