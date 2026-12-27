//! Agent 运行时状态管理器
//!
//! 纯内存状态，全局单例，不持久化。
//! 服务重启后状态自动重置（Agent 相当于自动休息）。

use crate::models::events::AgentStateEvent;
use crate::pkg::RequestContext;
use crate::pkg::voice_session::VoiceSessionState;
use common::enums::AgentRuntimeMode;
use common::enums::AgentRuntimeState;
use common::enums::ThinkingScene;
use dashmap::DashMap;
use std::sync::Arc;
use std::sync::Mutex;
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

/// 反射通路内部旁路思考占用 Busy 时的占位 `current_message_id`。
///
/// 不是真实消息 ID：撤回反查、自动回复锚点等按消息归属的逻辑必须跳过它们。
/// 定义放在状态模块（这些值会写进 `current_message_id` 槽），
/// `pkg::reflex` 再 re-export，避免状态模块反向依赖 reflex 形成环。
pub const REFLEX_REVIEW_BUSY_ID: &str = "reflex-review";
pub const REFLEX_GUIDANCE_BUSY_ID: &str = "reflex-guidance";

/// 是否为反射通路内部占位 ID（不是真实消息，不能用作回复锚点）
pub fn is_reflex_busy_sentinel(id: &str) -> bool {
    id == REFLEX_REVIEW_BUSY_ID || id == REFLEX_GUIDANCE_BUSY_ID
}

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
///
/// # 模型：注意力焦点 + 两条通路上下文
///
/// - `focus`（原 `mode`）：注意力焦点 = 当前主路。只决定**展示以谁为准**与**默认路由落点**，
///   不参与抢占、不是资源锁。进入/退出反射就是一次焦点切换。
/// - 常规通路上下文：本结构上的 `state` / `current_message_id` / `think_runtime` … 平铺字段
///   （历史设计原样保留，语义只服务常规 run，不再被反射 run 改写）。
/// - 反射通路上下文：[`ReflexRuntime`]（独立结构、独立字段），只由反射 run 读写。
/// - 共享层：`cerebellum_*` 端点健康（与通路无关）、`focus` 本身。
///
/// 纪律：**展示读 `focus` 对应槽；判定/抢占/取消/写入按通路（owner）寻址**。
/// 写入口一律带 lane（`*_in(agent_id, lane, ...)`），不带 lane 的旧方法只服务常规通路。
#[derive(Debug, Clone)]
pub struct AgentRuntimeInfo {
    /// 注意力焦点（主路）："以谁为准"的展示选择 + 默认路由落点
    pub focus: AgentRuntimeMode,
    /// 常规通路：当前状态
    pub state: AgentRuntimeState,
    /// 常规通路：当前处理的消息 ID（仅 Busy 时有效）
    pub current_message_id: Option<String>,
    /// 常规通路：状态开始时间戳（毫秒）
    pub state_started_at: i64,
    /// 常规通路：当前关联的任务 ID（跟消息走：`set_busy` 写入、`set_idle` 清空、`set_resting` 保留）
    pub task_id: Option<String>,
    /// 常规通路：当前关联的项目 ID（语义同 [`Self::task_id`]）
    pub project_id: Option<String>,
    /// 常规通路：思考运行时（仅 Busy 时有值）
    pub think_runtime: Option<Arc<AgentThinkRuntime>>,
    /// 常规通路：最近一次 LLM 调用的上下文长度（prompt token 数，纯内存不入库）
    pub context_length: u64,
    /// 常规通路：上下文压缩触发阈值（纯内存不入库）
    pub context_length_threshold: u64,
    /// 反射通路：独立运行态上下文（与常规通路互不覆盖）
    pub reflex: ReflexRuntime,
    /// 共享：链深判定（`chain_reply`）小脑端点的连续 transport 级失败次数
    ///
    /// 纯内存、不落 DB、不跨进程、服务重启归零；**不随状态转换清空**（端点可用性事实）。
    pub cerebellum_consecutive_failures: u32,
    /// 共享：熔断期间已跳过的尝试次数；满 [`CEREBELLUM_PROBE_EVERY`] 放一次真探针
    pub cerebellum_skipped_since_probe: u32,
    /// 共享：语音会话运行态（每 Agent 一份；随运行时条目回收，不随状态转换清空）
    pub voice: Arc<VoiceSessionState>,
}

/// 反射通路的独立运行态上下文
///
/// 与常规通路（[`AgentRuntimeInfo`] 平铺字段）同构但完全隔离：反射 run 的 Busy / message /
/// task+project（进入时锁定）/ think_runtime / context_length 只落在这里，退出反射或
/// 常规 run 收尾都不会碰它，反之亦然。
#[derive(Debug, Clone)]
pub struct ReflexRuntime {
    /// 反射通路状态（Idle / Busy；反射不做 Resting）
    pub state: AgentRuntimeState,
    /// 当前处理的消息 ID（哨兵 `REFLEX_*_BUSY_ID` 或触发消息）
    pub current_message_id: Option<String>,
    /// 状态开始时间戳（毫秒）
    pub state_started_at: i64,
    /// 进入反射时锁定的任务 ID（跟模式走，不随消息变；空闲时保留）
    pub task_id: Option<String>,
    /// 进入反射时锁定的项目 ID
    pub project_id: Option<String>,
    /// 反射 run 的思考运行时
    pub think_runtime: Option<Arc<AgentThinkRuntime>>,
    /// 反射 run 最近一次 LLM 调用的上下文长度
    pub context_length: u64,
    /// 反射 run 的上下文压缩阈值
    pub context_length_threshold: u64,
}

impl Default for ReflexRuntime {
    fn default() -> Self {
        Self {
            state: AgentRuntimeState::Idle,
            current_message_id: None,
            state_started_at: 0,
            task_id: None,
            project_id: None,
            think_runtime: None,
            context_length: 0,
            context_length_threshold: 0,
        }
    }
}

/// 单条通路的运行态快照（展示 / DTO 用，克隆得到）
#[derive(Debug, Clone)]
pub struct LaneSnapshot {
    pub lane: AgentRuntimeMode,
    pub state: AgentRuntimeState,
    pub current_message_id: Option<String>,
    pub task_id: Option<String>,
    pub project_id: Option<String>,
    pub state_started_at: i64,
    pub context_length: u64,
    pub context_length_threshold: u64,
    pub think_runtime: Option<ThinkRuntimeSnapshot>,
}

/// 单个 Agent 的运行态总览：注意力焦点 + 两条通路的快照（固定顺序 Standard、Reflex）
#[derive(Debug, Clone)]
pub struct RuntimeStatusView {
    pub focus: AgentRuntimeMode,
    pub lanes: Vec<LaneSnapshot>,
}

impl AgentRuntimeInfo {
    /// 取指定通路的运行态快照（按 lane 显式寻址，绝不给"默认槽"）
    pub fn lane_snapshot(&self, lane: AgentRuntimeMode) -> LaneSnapshot {
        match lane {
            AgentRuntimeMode::Standard => LaneSnapshot {
                lane,
                state: self.state,
                current_message_id: self.current_message_id.clone(),
                task_id: self.task_id.clone(),
                project_id: self.project_id.clone(),
                state_started_at: self.state_started_at,
                context_length: self.context_length,
                context_length_threshold: self.context_length_threshold,
                think_runtime: self.think_runtime.as_ref().map(|tr| tr.snapshot()),
            },
            AgentRuntimeMode::Reflex => LaneSnapshot {
                lane,
                state: self.reflex.state,
                current_message_id: self.reflex.current_message_id.clone(),
                task_id: self.reflex.task_id.clone(),
                project_id: self.reflex.project_id.clone(),
                state_started_at: self.reflex.state_started_at,
                context_length: self.reflex.context_length,
                context_length_threshold: self.reflex.context_length_threshold,
                think_runtime: self.reflex.think_runtime.as_ref().map(|tr| tr.snapshot()),
            },
        }
    }

    /// 焦点通路（主路）快照：展示层"以谁为准"
    pub fn focus_snapshot(&self) -> LaneSnapshot {
        self.lane_snapshot(self.focus)
    }

    /// 单 Agent 运行态总览：焦点 + 两条通路快照（固定顺序 Standard、Reflex）
    ///
    /// 单一构造点：`AgentRuntimeStateManager::runtime_status_view`（按 id 取）与
    /// `runtime-list` handler（批量取）都走这里，避免两处各拼一份 view 导致口径漂移。
    pub fn status_view(&self) -> RuntimeStatusView {
        RuntimeStatusView {
            focus: self.focus,
            lanes: vec![
                self.lane_snapshot(AgentRuntimeMode::Standard),
                self.lane_snapshot(AgentRuntimeMode::Reflex),
            ],
        }
    }

    /// 聚合运行态（统计 / 列表 / 过滤口径）
    ///
    /// 任一通路 Busy 即 Busy（有人在干活就不算空闲）；否则任一路 Resting 即 Resting
    /// （全局静默）；两路都空闲才是 Idle。单卡片 / HUD 计数 / 场景投影 / 过滤统一用
    /// 这个口径，`focus` 只决定 `RuntimePanel` 的主路展示与默认路由兜底。
    pub fn aggregate_state(&self) -> AgentRuntimeState {
        if self.state == AgentRuntimeState::Busy || self.reflex.state == AgentRuntimeState::Busy {
            AgentRuntimeState::Busy
        } else if self.state == AgentRuntimeState::Resting
            || self.reflex.state == AgentRuntimeState::Resting
        {
            AgentRuntimeState::Resting
        } else {
            AgentRuntimeState::Idle
        }
    }

    /// 聚合展示用的「活跃通路」快照：优先正在忙碌的通路（同一时刻只有主路 Busy 时取主路，
    /// 主路空闲而旁路 Busy 时取旁路），都不忙时回退焦点通路。
    ///
    /// 供 agent 详情 / 列表 DTO 把 `runtime_state` 与 `current_message_id/task/project/
    /// context_length` 取到同一条通路，避免「状态显示忙碌、上下文却来自空闲的主路」。
    pub fn active_snapshot(&self) -> LaneSnapshot {
        let focus = self.focus_snapshot();
        if focus.state.is_unavailable() {
            return focus;
        }
        let other_lane = match self.focus {
            AgentRuntimeMode::Standard => AgentRuntimeMode::Reflex,
            AgentRuntimeMode::Reflex => AgentRuntimeMode::Standard,
        };
        let other = self.lane_snapshot(other_lane);
        if other.state.is_unavailable() {
            return other;
        }
        focus
    }

    /// 消息回复锚点（run owner）：本次 run 的入口消息优先，缺失时按通路扫描真实消息。
    ///
    /// - `trigger`：本次 run 的入口消息 id，最权威的锚点（双路并行时互不串线）；
    ///   空串 / 反射内部占位（`reflex-review` / `reflex-guidance`）视为无效。
    /// - 兜底：焦点通路优先，其次另一条通路，只认真实消息 id，跳过占位哨兵。
    ///
    /// 与 `active_snapshot` 的区别：后者取「正在忙碌的通路」用于状态展示，
    /// 这里取「真实消息锚点」用于回复续链；两者语义不同，不能互相替代。
    /// 判据落在状态模块（单一事实源），handler 不再各写一遍扫描逻辑。
    pub fn reply_anchor(&self, trigger: Option<&str>) -> Option<String> {
        let is_real = |id: Option<&str>| {
            id.filter(|s| !s.is_empty() && !is_reflex_busy_sentinel(s))
                .map(str::to_string)
        };
        if let Some(id) = is_real(trigger) {
            return Some(id);
        }
        let other_lane = match self.focus {
            AgentRuntimeMode::Standard => AgentRuntimeMode::Reflex,
            AgentRuntimeMode::Reflex => AgentRuntimeMode::Standard,
        };
        let focus = self.lane_snapshot(self.focus);
        let other = self.lane_snapshot(other_lane);
        is_real(focus.current_message_id.as_deref())
            .or_else(|| is_real(other.current_message_id.as_deref()))
    }
}

/// 把传入的可选字符串规格化：空白 / 空串一律视作 None。
///
/// 反射锁定上下文与消息上下文都会从 `Option<&str>` 写入状态槽；上游存在 `Some("")`
/// 的调用（如无绑定的退出复盘传空串），不归一化就会让 `is_some()` 为真、前端多出
/// 一条带空任务/项目的幽灵旁路。
fn non_empty_owned(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 反射槽写入上下文：已锁定值优先（非空），缺失时才用新传入值兜底（同样归一化空串）。
fn merge_locked_context(current: &mut Option<String>, incoming: Option<&str>) {
    let locked = current
        .take()
        .and_then(|s| non_empty_owned(Some(s.as_str())));
    *current = locked.or_else(|| non_empty_owned(incoming));
}

impl Default for AgentRuntimeInfo {
    fn default() -> Self {
        Self {
            focus: AgentRuntimeMode::Standard,
            state: AgentRuntimeState::Idle,
            current_message_id: None,
            state_started_at: 0,
            task_id: None,
            project_id: None,
            think_runtime: None,
            context_length: 0,
            context_length_threshold: 0,
            reflex: ReflexRuntime::default(),
            cerebellum_consecutive_failures: 0,
            cerebellum_skipped_since_probe: 0,
            voice: Arc::new(VoiceSessionState::new()),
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

/// in-flight 行动槽的一条记录：**正在 await 的工具调用**的「当前行动」
///
/// `report_round` / `record_round` 都在整轮 dispatch 完成后才写，中途取消时
/// 快照里没有「Agent 正在干什么」。dispatch 在进每个工具的 await 前把本结构
/// 写进 [`AgentThinkRuntime`] 的 in-flight 槽，取消时由 consolidate 读出来
/// 拼「取消提示消息」（停在哪 / 最近一次行动 / 进程清单按 `call_id` 精确过滤）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightAction {
    /// 本次工具调用的 call_id（**预分配**：dispatch 事前生成并注入 tool_ctx）
    pub call_id: String,
    /// 工具 wire name（模型回传的名字）
    pub tool_name: String,
    /// 入参摘要（截断的 JSON 预览，不含 `internal_intent`）
    pub args_preview: String,
    /// 开始时刻（epoch ms，用于算「已跑时长」）
    pub started_at: u64,
}

/// Agent 思考运行时：跟着 Agent 状态走，Busy 时存在，Idle 时清理
/// 持有 cancel 信号 + 运行时快照，由 think_loop 每轮上报
pub struct AgentThinkRuntime {
    agent_id: String,
    cancel_flag: Arc<AtomicBool>,
    /// 取消信号广播（watch 通道）：`cancel()` 时广播 `true`。
    ///
    /// `AtomicBool` 保留作同步快照读（`is_cancelled` / Debug / 策略 `user_cancel` 事实）；
    /// watch 供 await 点竞争（`select!` + [`race_cancel`]）—— 取消不再只在「轮次
    /// 边界」的同步检查点生效，在飞的 LLM / 小脑 await 也能立刻被抢占。
    cancel_tx: tokio::sync::watch::Sender<bool>,
    /// in-flight 行动槽：dispatch 进入工具 await 前写入、返回后清空；
    /// 取消时不清（留给 consolidate 的取消提示消息读）。
    in_flight: Mutex<Option<InFlightAction>>,
    snapshot: RwLock<ThinkRuntimeSnapshot>,
}

impl std::fmt::Debug for AgentThinkRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot.read().map(|s| s.clone()).unwrap_or_default();
        f.debug_struct("AgentThinkRuntime")
            .field("agent_id", &self.agent_id)
            .field("cancelled", &self.cancel_flag.load(Ordering::Relaxed))
            .field("in_flight", &self.in_flight())
            .field("snapshot", &snap)
            .finish()
    }
}

impl AgentThinkRuntime {
    pub fn new(agent_id: String, trace_id: String) -> Self {
        let (cancel_tx, _) = tokio::sync::watch::channel(false);
        Self {
            agent_id: agent_id.clone(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_tx,
            in_flight: Mutex::new(None),
            snapshot: RwLock::new(ThinkRuntimeSnapshot::new(agent_id, trace_id)),
        }
    }

    /// 写入 in-flight 行动槽（dispatch 进每个工具 await 前调用）
    pub fn set_in_flight(&self, action: InFlightAction) {
        if let Ok(mut slot) = self.in_flight.lock() {
            *slot = Some(action);
        }
    }

    /// 清空 in-flight 行动槽（工具返回后调用）
    ///
    /// 按 `call_id` 条件清：只有槽里还是这次调用才清 —— 防止并发 / 交错的
    /// 清理把新写入的槽误抹。`call_id` 不匹配时保持原值。
    pub fn clear_in_flight(&self, call_id: &str) {
        if let Ok(mut slot) = self.in_flight.lock()
            && slot.as_ref().is_some_and(|a| a.call_id == call_id)
        {
            *slot = None;
        }
    }

    /// 读 in-flight 行动槽（取消提示消息用）
    ///
    /// 取消时 **不** 清空它：consolidate 读完后运行时对象随 BusyGuard 一起回收。
    pub fn in_flight(&self) -> Option<InFlightAction> {
        self.in_flight.lock().ok().and_then(|slot| slot.clone())
    }

    /// 获取 agent_id
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// 获取 cancel_flag 的 Arc 引用（用于构造 UserCancelPolicy）
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    /// 订阅取消信号（watch 接收端）：await 点用 [`race_cancel`] / [`wait_cancel`] 竞争
    ///
    /// 每次调用得到独立接收端（`watch` 广播）：多个 await 点可同时竞争；订阅晚于
    /// `cancel()` 也能立刻看到（`borrow()` 为 true），不丢信号。
    pub fn cancel_watch(&self) -> tokio::sync::watch::Receiver<bool> {
        self.cancel_tx.subscribe()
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
    ///
    /// 同步翻转 `AtomicBool`（快照读可见）并广播 watch 信号（在飞的 await 点立即可见）。
    pub fn cancel(&self) -> bool {
        self.cancel_flag.store(true, Ordering::Relaxed);
        // watch 广播：`send_replace` 无接收者也能成功 —— 取消先于订阅的窗口不丢信号
        let _ = self.cancel_tx.send_replace(true);
        if let Ok(mut snap) = self.snapshot.write() {
            snap.status = ThinkStatus::Cancelled;
        }
        true
    }

    /// 是否已取消（同步快照读：轮首检查 / 策略 `user_cancel` 事实 / runtime-status）
    ///
    /// await 点的竞争走 [`cancel_watch`](Self::cancel_watch) + [`race_cancel`]。
    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Relaxed)
    }

    /// 获取运行时快照（前端查询用）
    pub fn snapshot(&self) -> ThinkRuntimeSnapshot {
        self.snapshot.read().map(|s| s.clone()).unwrap_or_default()
    }
}

/// 等待取消信号（watch 通道）：已取消则立即返回
///
/// 循环先读 `borrow()` 是必要的：`watch::Receiver::changed()` 只保证「值变了」，
/// 订阅晚于 `cancel()` 时 `changed()` 会先返回一次「已变更」；先读当前值可以短路，
/// 不必再等下一轮。
///
/// 发送端销毁（运行时对象已释放）按「已取消」处理：与 `ws::wait_shutdown` 同口径
/// —— 没有取消来源时不该让等待者永久挂起。
pub async fn wait_cancel(rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// 取消信号 × 任意 future 的竞争：取消赢 → `None`，future 先完成 → `Some(输出)`
///
/// `biased`：取消优先 —— 两路同时就绪时取消赢（已取消后不再产出一轮结果）。
/// `cancel == None`（无 think_runtime，取不到信号源）→ 直接等 future，行为与改造前一致。
pub async fn race_cancel<F: std::future::Future>(
    cancel: Option<&mut tokio::sync::watch::Receiver<bool>>,
    fut: F,
) -> Option<F::Output> {
    match cancel {
        Some(rx) => {
            tokio::select! {
                biased;
                _ = wait_cancel(rx) => None,
                out = fut => Some(out),
            }
        }
        None => Some(fut.await),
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
        // 取消两条通路上各自的在飞思考（互不牵连）
        if let Some(entry) = self.states.get(agent_id) {
            if let Some(rt) = &entry.think_runtime {
                rt.cancel();
            }
            if let Some(rt) = &entry.reflex.think_runtime {
                rt.cancel();
            }
            // 语音会话随 Agent 回收：关开关并中止在飞合成
            entry.voice.set_enabled(false);
            let _ = entry.voice.cancel_in_flight();
        }
        self.states.remove(agent_id).is_some()
    }

    /// 取（或创建）该 Agent 的语音会话运行态
    ///
    /// 每 Agent 一份，跨请求持久；随 [`Self::remove`] 回收（Drop 兜底 abort）。
    pub fn voice_state(&self, agent_id: &str) -> Arc<VoiceSessionState> {
        self.states
            .entry(agent_id.to_string())
            .or_default()
            .voice
            .clone()
    }

    /// 设置指定通路为空闲
    ///
    /// - 常规通路：清空 `current_message_id` / `task_id` / `project_id` / `think_runtime`（跟消息走）
    /// - 反射通路：清空 `current_message_id` / `think_runtime`；锁定的 task/project 在聚焦期间
    ///   保留（跟模式走），若焦点已切回常规（退出反射时的在飞收尾 run），此时顺手解锁
    pub fn set_idle_in(&self, agent_id: &str, lane: AgentRuntimeMode) {
        let from_state = self.state_of(agent_id, lane);
        let now = common::constants::utils::current_timestamp_ms();
        {
            let mut entry = self.states.entry(agent_id.to_string()).or_default();
            match lane {
                AgentRuntimeMode::Standard => {
                    entry.state = AgentRuntimeState::Idle;
                    entry.current_message_id = None;
                    entry.task_id = None;
                    entry.project_id = None;
                    entry.think_runtime = None;
                    entry.state_started_at = now;
                }
                AgentRuntimeMode::Reflex => {
                    entry.reflex.state = AgentRuntimeState::Idle;
                    entry.reflex.current_message_id = None;
                    entry.reflex.think_runtime = None;
                    entry.reflex.state_started_at = now;
                    // 延迟解锁：聚焦期间锁定；若焦点已切回常规（退出反射时反射 run
                    // 仍在飞），这条在飞 run 收尾时才真正释放锁定上下文。
                    if entry.focus == AgentRuntimeMode::Standard {
                        entry.reflex.task_id = None;
                        entry.reflex.project_id = None;
                    }
                }
            }
        }
        self.notify_state_change(agent_id, state_str(from_state), "idle", None);
    }

    /// 设置常规通路为空闲（旧入口，只服务常规 run）
    pub fn set_idle(&self, agent_id: &str) {
        self.set_idle_in(agent_id, AgentRuntimeMode::Standard);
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
        self.set_think_runtime_in(agent_id, AgentRuntimeMode::Standard, think_runtime);
    }

    /// 按通路挂载思考运行时（每条通路独立槽，互不覆盖）
    pub fn set_think_runtime_in(
        &self,
        agent_id: &str,
        lane: AgentRuntimeMode,
        think_runtime: Arc<AgentThinkRuntime>,
    ) {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        match lane {
            AgentRuntimeMode::Standard => entry.think_runtime = Some(think_runtime),
            AgentRuntimeMode::Reflex => entry.reflex.think_runtime = Some(think_runtime),
        }
    }

    /// 清理常规通路的思考运行时（BusyGuard Drop 时调用）
    pub fn clear_think_runtime(&self, agent_id: &str) {
        self.clear_think_runtime_in(agent_id, AgentRuntimeMode::Standard);
    }

    /// 按通路清理思考运行时（只清自己那条通路的槽）
    pub fn clear_think_runtime_in(&self, agent_id: &str, lane: AgentRuntimeMode) {
        if let Some(mut entry) = self.states.get_mut(agent_id) {
            match lane {
                AgentRuntimeMode::Standard => entry.think_runtime = None,
                AgentRuntimeMode::Reflex => entry.reflex.think_runtime = None,
            }
        }
    }

    /// 取消焦点通路的思考（cancel-thinking 接口调用；用户看到的就是焦点通路）
    ///
    /// 返回 true 表示成功取消（该通路正在思考），false 表示未在思考或运行时已清理。
    pub fn cancel_thinking(&self, agent_id: &str) -> bool {
        let lane = self.get_focus(agent_id);
        self.cancel_thinking_in(agent_id, lane)
    }

    /// 取消指定通路的思考（按 owner 精确取消，不误伤另一条 run）
    pub fn cancel_thinking_in(&self, agent_id: &str, lane: AgentRuntimeMode) -> bool {
        if let Some(entry) = self.states.get(agent_id) {
            let rt = match lane {
                AgentRuntimeMode::Standard => entry.think_runtime.as_ref(),
                AgentRuntimeMode::Reflex => entry.reflex.think_runtime.as_ref(),
            };
            if let Some(rt) = rt {
                return rt.cancel();
            }
        }
        false
    }

    /// 记录常规通路最近一次 LLM 调用的上下文长度（prompt token 数）
    ///
    /// 纯内存写入，由 think_loop 每轮按 run 归属通路覆盖更新。
    /// 刻意**不随 set_idle / set_resting 清零**：思考结束后仍需回看最后一次的上下文规模。
    pub fn record_context_length(&self, agent_id: &str, context_length: u64) {
        self.record_context_length_in(agent_id, AgentRuntimeMode::Standard, context_length);
    }

    /// 按通路记录上下文长度
    pub fn record_context_length_in(
        &self,
        agent_id: &str,
        lane: AgentRuntimeMode,
        context_length: u64,
    ) {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        match lane {
            AgentRuntimeMode::Standard => entry.context_length = context_length,
            AgentRuntimeMode::Reflex => entry.reflex.context_length = context_length,
        }
    }

    /// 记录常规通路的上下文压缩触发阈值（纯内存）
    pub fn record_context_length_threshold(&self, agent_id: &str, threshold: u64) {
        self.record_context_length_threshold_in(agent_id, AgentRuntimeMode::Standard, threshold);
    }

    /// 按通路记录上下文压缩触发阈值
    pub fn record_context_length_threshold_in(
        &self,
        agent_id: &str,
        lane: AgentRuntimeMode,
        threshold: u64,
    ) {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        match lane {
            AgentRuntimeMode::Standard => entry.context_length_threshold = threshold,
            AgentRuntimeMode::Reflex => entry.reflex.context_length_threshold = threshold,
        }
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

    /// 查询常规通路思考运行时快照（runtime-status 接口调用）
    pub fn get_think_runtime_snapshot(&self, agent_id: &str) -> Option<ThinkRuntimeSnapshot> {
        self.get_think_runtime_snapshot_in(agent_id, AgentRuntimeMode::Standard)
    }

    /// 按通路查询思考运行时快照
    pub fn get_think_runtime_snapshot_in(
        &self,
        agent_id: &str,
        lane: AgentRuntimeMode,
    ) -> Option<ThinkRuntimeSnapshot> {
        self.states.get(agent_id).and_then(|entry| match lane {
            AgentRuntimeMode::Standard => entry.think_runtime.as_ref().map(|tr| tr.snapshot()),
            AgentRuntimeMode::Reflex => entry.reflex.think_runtime.as_ref().map(|tr| tr.snapshot()),
        })
    }

    /// 设置常规通路为休息状态（旧入口，沉淀只走常规通路）
    pub fn set_resting(&self, agent_id: &str) {
        let from_state = self.get_state(agent_id);
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        entry.state = AgentRuntimeState::Resting;
        entry.current_message_id = None;
        // 注意：task_id / project_id 保留不清空（沉淀仍在同一业务上下文中）
        entry.state_started_at = common::constants::utils::current_timestamp_ms();
        drop(entry);
        self.notify_state_change(agent_id, state_str(from_state), "resting", None);
    }

    /// 设置指定通路为忙碌状态（不检查抢占）
    ///
    /// - 常规通路：task/project 完全跟消息走（写入传入值，None 即清空）。
    /// - 反射通路：上下文是进入反射时锁定的——锁定值优先，缺失时才用传入值兜底。
    pub fn set_busy_in(
        &self,
        agent_id: &str,
        lane: AgentRuntimeMode,
        message_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) {
        let from_state = self.state_of(agent_id, lane);
        let msg_id = message_id.to_string();
        let now = common::constants::utils::current_timestamp_ms();
        {
            let mut entry = self.states.entry(agent_id.to_string()).or_default();
            match lane {
                AgentRuntimeMode::Standard => {
                    entry.state = AgentRuntimeState::Busy;
                    entry.current_message_id = Some(msg_id.clone());
                    entry.task_id = task_id.map(str::to_string);
                    entry.project_id = project_id.map(str::to_string);
                    entry.state_started_at = now;
                }
                AgentRuntimeMode::Reflex => {
                    entry.reflex.state = AgentRuntimeState::Busy;
                    entry.reflex.current_message_id = Some(msg_id.clone());
                    merge_locked_context(&mut entry.reflex.task_id, task_id);
                    merge_locked_context(&mut entry.reflex.project_id, project_id);
                    entry.reflex.state_started_at = now;
                }
            }
        }
        self.notify_state_change(agent_id, state_str(from_state), "busy", Some(msg_id));
    }

    /// 设置常规通路为忙碌状态（旧入口，只服务常规 run）
    ///
    /// task_id / project_id 为业务上下文，整个 Busy 期间不变，
    /// 用于前端按任务/项目视角过滤运行中 Agent。
    pub fn set_busy(
        &self,
        agent_id: &str,
        message_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) {
        self.set_busy_in(
            agent_id,
            AgentRuntimeMode::Standard,
            message_id,
            task_id,
            project_id,
        );
    }

    /// 原子地尝试在指定通路上设置 Busy（道内单飞；道间并行）
    ///
    /// 返回 false 的条件：
    /// - 全局静默：常规通路处于 `Resting`（睡眠沉淀期间任何通路都不开新 run）；
    /// - 本通路当前已是 Busy / Resting（道内串行，同一通路同时只跑一条 run）。
    ///
    /// 常规通路 Busy 不阻挡反射通路，反射通路 Busy 也不阻挡常规通路。
    pub fn try_set_busy_in(
        &self,
        agent_id: &str,
        lane: AgentRuntimeMode,
        message_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) -> bool {
        let from_state;
        let msg_id = message_id.to_string();
        let now = common::constants::utils::current_timestamp_ms();
        {
            let mut entry = self.states.entry(agent_id.to_string()).or_default();
            // Resting 承载在常规通路状态位上，是全局静默（沉淀 = 整个 Agent 休息）
            if entry.state == AgentRuntimeState::Resting {
                return false;
            }
            match lane {
                AgentRuntimeMode::Standard => {
                    if entry.state.is_unavailable() {
                        return false;
                    }
                    from_state = entry.state;
                    entry.state = AgentRuntimeState::Busy;
                    entry.current_message_id = Some(msg_id.clone());
                    entry.task_id = task_id.map(str::to_string);
                    entry.project_id = project_id.map(str::to_string);
                    entry.state_started_at = now;
                }
                AgentRuntimeMode::Reflex => {
                    if entry.reflex.state.is_unavailable() {
                        return false;
                    }
                    from_state = entry.reflex.state;
                    entry.reflex.state = AgentRuntimeState::Busy;
                    entry.reflex.current_message_id = Some(msg_id.clone());
                    merge_locked_context(&mut entry.reflex.task_id, task_id);
                    merge_locked_context(&mut entry.reflex.project_id, project_id);
                    entry.reflex.state_started_at = now;
                }
            }
        }
        self.notify_state_change(agent_id, state_str(from_state), "busy", Some(msg_id));
        true
    }

    /// 原子地尝试在常规通路上设置 Busy（旧入口，只服务常规 run）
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
        self.try_set_busy_in(
            agent_id,
            AgentRuntimeMode::Standard,
            message_id,
            task_id,
            project_id,
        )
    }

    /// 原子地尝试进入休息状态（睡眠沉淀专用）
    ///
    /// 全局静默：常规通路与反射通路**都空闲**时才能进入 Resting；
    /// 任一通路有在跑 run 或已处于 Resting 都返回 false。
    ///
    /// 与 [`set_resting`](Self::set_resting) 的差异：加了「全空闲才可进入」的原子判定，
    /// 且**保留 task_id / project_id**、不触碰 think_runtime（沉淀自己会挂新的思考运行时）。
    pub fn try_set_resting(&self, agent_id: &str) -> bool {
        let from_state;
        {
            let mut entry = self.states.entry(agent_id.to_string()).or_default();
            if entry.state.is_unavailable() || entry.reflex.state.is_unavailable() {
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

    /// 进入反射模式：**注意力焦点切到反射通路** + 锁定反射通路的业务上下文
    ///
    /// 语义已从"模式互斥开关"升级为"注意力焦点切换"：
    /// - 只改 `focus` 与反射通路自己的 `task_id/project_id`（锁定值），**不碰常规通路的任何字段**
    ///   （常规 run 照常跑、上下文照常跟消息走，不被打断、不丢工作）；
    /// - 不触碰任何通路的 `state` / `think_runtime`，也不做抢占。
    ///
    /// 返回 true 表示焦点确实发生了变化（Standard → Reflex）；已经是 Reflex 时为 false。
    /// ⚠️ 已是 Reflex 时**不覆盖**已锁定的上下文（换任务的冲突在 Domain 层已拦下）。
    pub fn enter_reflex(
        &self,
        agent_id: &str,
        task_id: Option<&str>,
        project_id: Option<&str>,
    ) -> bool {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        if entry.focus == AgentRuntimeMode::Reflex {
            return false;
        }
        entry.focus = AgentRuntimeMode::Reflex;
        entry.reflex.task_id = non_empty_owned(task_id);
        entry.reflex.project_id = non_empty_owned(project_id);
        true
    }

    /// 退出反射模式：**注意力焦点切回常规通路**，解锁反射通路的锁定上下文
    ///
    /// 返回 true 表示焦点确实发生了变化（Reflex → Standard）。
    /// ⚠️ 不触碰任何通路的 state，不取消仍在收尾的反射 run（复盘/大脑收尾照常做完）。
    /// 解锁时机：反射通路空闲时立即清；若还有在飞的反射 run（退出复盘/收尾），
    /// 锁定上下文保留到该 run 收尾（[`set_idle_in`](Self::set_idle_in) 检测到焦点已回
    /// 常规再清），避免在飞 run 把上下文重新写回锁定值或展示丢归属。
    pub fn exit_reflex(&self, agent_id: &str) -> bool {
        let mut entry = self.states.entry(agent_id.to_string()).or_default();
        if entry.focus == AgentRuntimeMode::Standard {
            return false;
        }
        entry.focus = AgentRuntimeMode::Standard;
        if entry.reflex.state == AgentRuntimeState::Idle {
            entry.reflex.task_id = None;
            entry.reflex.project_id = None;
        }
        true
    }

    /// 获取注意力焦点（主路；条目不存在时为 Standard）
    pub fn get_focus(&self, agent_id: &str) -> AgentRuntimeMode {
        self.states
            .get(agent_id)
            .map(|entry| entry.focus)
            .unwrap_or(AgentRuntimeMode::Standard)
    }

    /// 兼容旧名：语义即注意力焦点（主路）
    pub fn get_mode(&self, agent_id: &str) -> AgentRuntimeMode {
        self.get_focus(agent_id)
    }

    /// 列出注意力焦点在反射通路的 Agent（供会话监督者读期望态）
    ///
    /// ⚠️ 只读 id，不克隆运行时快照；不存在的条目天然不在集合内。
    pub fn list_reflex_agents(&self) -> Vec<String> {
        self.states
            .iter()
            .filter(|entry| entry.value().focus == AgentRuntimeMode::Reflex)
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// 按通路取运行态快照（显式 owner 寻址，门禁/取消/写入判定用）
    pub fn lane_snapshot(&self, agent_id: &str, lane: AgentRuntimeMode) -> Option<LaneSnapshot> {
        self.states
            .get(agent_id)
            .map(|entry| entry.lane_snapshot(lane))
    }

    /// 取焦点通路（主路）快照：展示层"以谁为准"
    pub fn focus_snapshot(&self, agent_id: &str) -> Option<LaneSnapshot> {
        self.states
            .get(agent_id)
            .map(|entry| entry.focus_snapshot())
    }

    /// 单个 Agent 的运行态总览：焦点 + 两条通路快照（不存在时按默认 Idle 构造）
    pub fn runtime_status_view(&self, agent_id: &str) -> RuntimeStatusView {
        self.get(agent_id).unwrap_or_default().status_view()
    }

    /// 取指定通路的当前状态（不存在时为 Idle）
    pub fn state_of(&self, agent_id: &str, lane: AgentRuntimeMode) -> AgentRuntimeState {
        self.states
            .get(agent_id)
            .map(|entry| match lane {
                AgentRuntimeMode::Standard => entry.state,
                AgentRuntimeMode::Reflex => entry.reflex.state,
            })
            .unwrap_or(AgentRuntimeState::Idle)
    }

    /// 反射通路当前状态
    pub fn reflex_state(&self, agent_id: &str) -> AgentRuntimeState {
        self.state_of(agent_id, AgentRuntimeMode::Reflex)
    }

    /// 聚合运行态（任一通路 Busy 即 Busy；Resting 全局静默；否则 Idle；条目不存在为 Idle）
    pub fn aggregate_state_of(&self, agent_id: &str) -> AgentRuntimeState {
        self.states
            .get(agent_id)
            .map(|entry| entry.aggregate_state())
            .unwrap_or(AgentRuntimeState::Idle)
    }

    /// 获取 Agent 运行时信息
    pub fn get(&self, agent_id: &str) -> Option<AgentRuntimeInfo> {
        self.states.get(agent_id).map(|v| v.clone())
    }

    /// 获取常规通路状态（不存在则返回 Idle）——旧入口，只服务常规通路
    pub fn get_state(&self, agent_id: &str) -> AgentRuntimeState {
        self.state_of(agent_id, AgentRuntimeMode::Standard)
    }

    /// 按「正在处理的消息 ID」反查 `(agent_id, 通路)`
    ///
    /// 用途：撤回一条**正在处理**的消息时，入口只有 `message_id`，需要反查它落在哪个
    /// Agent 的哪条通路上，才能精确取消那一条 run（不误伤另一条通路的 run）。
    ///
    /// 为什么不看 `messages.status == Processing`：该状态**当前没有任何写入路径**
    /// （生产代码只写 `Pending` / `Processed`），在飞消息在库里仍是 `Pending`，
    /// 只看 DB 会把「正在跑」误判成「排队中」。运行时状态才是唯一可靠的在飞依据。
    pub fn find_busy_agent_by_message(
        &self,
        message_id: &str,
    ) -> Option<(String, AgentRuntimeMode)> {
        self.states.iter().find_map(|entry| {
            let info = entry.value();
            if info.current_message_id.as_deref() == Some(message_id) {
                return Some((entry.key().clone(), AgentRuntimeMode::Standard));
            }
            if info.reflex.current_message_id.as_deref() == Some(message_id) {
                return Some((entry.key().clone(), AgentRuntimeMode::Reflex));
            }
            None
        })
    }

    /// 常规通路是否不可用（忙碌或休息）——旧门禁语义
    pub fn is_unavailable(&self, agent_id: &str) -> bool {
        self.get_state(agent_id).is_unavailable()
    }

    /// 任一条通路是否不可用（两路都 Idle 才算真正空闲）
    pub fn is_any_lane_unavailable(&self, agent_id: &str) -> bool {
        self.state_of(agent_id, AgentRuntimeMode::Standard)
            .is_unavailable()
            || self
                .state_of(agent_id, AgentRuntimeMode::Reflex)
                .is_unavailable()
    }

    /// 查询运行中 Agent 列表（带过滤参数）
    ///
    /// 过滤按**聚合口径**：state 为 [`aggregate_state`](AgentRuntimeInfo::aggregate_state)
    /// （任一通路 Busy 即 busy），task_id / project_id 任一通路命中即算匹配
    /// （旁路/主路各自处理自己的上下文，统计视图不该漏掉在飞的旁路）。
    /// 返回的 `AgentRuntimeInfo` 原样带回，展示层自行决定取主路或聚合视图。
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
                // 状态过滤（聚合态：两路都空闲才算 idle）
                if let Some(state) = state_filter {
                    let info_state = match info.aggregate_state() {
                        AgentRuntimeState::Idle => "idle",
                        AgentRuntimeState::Busy => "busy",
                        AgentRuntimeState::Resting => "resting",
                    };
                    if info_state != state {
                        return false;
                    }
                }
                // 任务 / 项目 ID 过滤：任一通路命中即可
                let lanes = [
                    info.lane_snapshot(AgentRuntimeMode::Standard),
                    info.lane_snapshot(AgentRuntimeMode::Reflex),
                ];
                if let Some(tid) = task_id_filter
                    && !lanes.iter().any(|l| l.task_id.as_deref() == Some(tid))
                {
                    return false;
                }
                if let Some(pid) = project_id_filter
                    && !lanes.iter().any(|l| l.project_id.as_deref() == Some(pid))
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
