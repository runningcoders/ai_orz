//! Soma 装配体（中枢机制）、Agent 级常驻实例（SomaSystem）与信号调度
//!
//! 两级生命周期：
//! - [`Soma`]：不可变装配体，显式注册全部器官端口，可被多个 Agent 实例共享；
//! - [`SomaSystem`]：某个 Agent 的常驻实例，持有活跃 Run 表、收件箱、取消令牌与
//!   常驻传感器的任务句柄；信号到达后按「无活跃 Run 唤醒 / 有活跃 Run 投递」处理；
//! - [`SomaRun`]：一条通路的一次 Run 数据（`run_id` / `agent_id` / `scene` / `ctx`）。

use super::cancel::CancelToken;
use super::context::{RunContext, RunOutput, SignalSink};
use super::inbox::{InboxPush, RunInbox};
use super::observer::{Observer, RunEnd, SomaEvent};
use super::ports::{
    Effector, GateDecision, Guard, Processor, RouteDecision, Router, Sensor, Session, ToolPort,
};
use super::run::SomaRun;
use super::signal::{Delivery, Destination, Lane, SomaSignal, SubmitOutcome};
use crate::pkg::RequestContext;
use common::error::{Result, err};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, Weak};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

/// 普通收件箱默认容量（`Delivery::Latest`，满时覆盖最旧并计数）
pub const DEFAULT_INBOX_CAPACITY: usize = 64;

/// 同一 lane 连续「唤醒 → 会话零消费即返回 → 重投同一信号」的止损阈值
///
/// 任何「不消费收件箱就返回」的会话都会被 `RunDriver::drive` 的收尾重投打成
/// 自激死循环（每次收敛不了就再唤醒一个新 Run）：2027-01-01 的线上事故里
/// `IdleSession` 把 soma_trace 写到 66.5 GiB。达到该阈值即**丢弃这批信号**并
/// `warn` 留痕（然后计数并在 `SystemStats::resubmit_aborted` 上可见），不静默吞。
pub const MAX_ZERO_CONSUME_RESUBMIT_STREAK: u32 = 3;

/// 无损收件箱默认容量（`Delivery::Lossless`，满时拒绝新入队并计数）
///
/// 与普通队列同宽：并发工具调用结果、控制类信号同时到达时留足余量，
/// 避免正常并行工具批被拒；满了仍走「拒绝 + 计数 + 告警」而非静默覆盖。
pub const DEFAULT_LOSSLESS_INBOX_CAPACITY: usize = 64;

/// Soma：由器官端口装配而成的中枢（不可变装配体）
///
/// 显式持有全部注册组件，不含任何全局静态状态；构造后不可变，可跨任务共享。
pub struct Soma<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    router: Arc<dyn Router<S>>,
    guards: Vec<Arc<dyn Guard<S>>>,
    processors: HashMap<Lane, Arc<dyn Processor<S, A>>>,
    tools: Vec<Arc<dyn ToolPort<S>>>,
    effectors: Vec<Arc<dyn Effector<A>>>,
    sensors: Vec<Arc<dyn Sensor<S>>>,
    observers: Vec<Arc<dyn Observer<S, A>>>,
    inbox_capacity: usize,
    lossless_capacity: usize,
}

/// [`Soma`] 的显式注册构建器（组合根在业务层）
pub struct SomaBuilder<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    router: Option<Arc<dyn Router<S>>>,
    guards: Vec<Arc<dyn Guard<S>>>,
    processors: Vec<(Lane, Arc<dyn Processor<S, A>>)>,
    tools: Vec<Arc<dyn ToolPort<S>>>,
    effectors: Vec<Arc<dyn Effector<A>>>,
    sensors: Vec<Arc<dyn Sensor<S>>>,
    observers: Vec<Arc<dyn Observer<S, A>>>,
    inbox_capacity: usize,
    lossless_capacity: usize,
}

impl<S, A> Default for SomaBuilder<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    fn default() -> Self {
        Self {
            router: None,
            guards: Vec::new(),
            processors: Vec::new(),
            tools: Vec::new(),
            effectors: Vec::new(),
            sensors: Vec::new(),
            observers: Vec::new(),
            inbox_capacity: DEFAULT_INBOX_CAPACITY,
            lossless_capacity: DEFAULT_LOSSLESS_INBOX_CAPACITY,
        }
    }
}

impl<S, A> SomaBuilder<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    /// 注册路由组件（必填，唯一）
    pub fn router(mut self, router: Arc<dyn Router<S>>) -> Self {
        self.router = Some(router);
        self
    }

    /// 追加一个门控组件（按注册顺序执行）
    pub fn guard(mut self, guard: Arc<dyn Guard<S>>) -> Self {
        self.guards.push(guard);
        self
    }

    /// 为指定通路注册处理器（每条通路至多一个）
    pub fn processor(mut self, lane: Lane, processor: Arc<dyn Processor<S, A>>) -> Self {
        self.processors.push((lane, processor));
        self
    }

    /// 追加一个工具端口（`Destination::Tool` 信号按 `supports` 匹配第一个）
    pub fn tool(mut self, tool: Arc<dyn ToolPort<S>>) -> Self {
        self.tools.push(tool);
        self
    }

    /// 追加一个效应器（动作按注册顺序匹配第一个支持的效应器）
    pub fn effector(mut self, effector: Arc<dyn Effector<A>>) -> Self {
        self.effectors.push(effector);
        self
    }

    /// 追加一个常驻传感器（实例启动时统一拉起）
    pub fn sensor(mut self, sensor: Arc<dyn Sensor<S>>) -> Self {
        self.sensors.push(sensor);
        self
    }

    /// 追加一个中枢观察者（只读旁路监听，不参与调度）
    pub fn observer(mut self, observer: Arc<dyn Observer<S, A>>) -> Self {
        self.observers.push(observer);
        self
    }

    /// 普通收件箱容量（默认 [`DEFAULT_INBOX_CAPACITY`]，必须 >= 1）
    pub fn inbox_capacity(mut self, capacity: usize) -> Self {
        self.inbox_capacity = capacity;
        self
    }

    /// 无损收件箱容量（默认 [`DEFAULT_LOSSLESS_INBOX_CAPACITY`]，必须 >= 1）
    pub fn lossless_capacity(mut self, capacity: usize) -> Self {
        self.lossless_capacity = capacity;
        self
    }

    /// 校验并构建装配体
    ///
    /// 失败即装配错误（`ConfigInvalid`）：缺路由、重复通路、任一收件箱容量为 0。
    pub fn build(self) -> Result<Soma<S, A>> {
        let Some(router) = self.router else {
            return Err(err!(ConfigInvalid, "soma: 缺少路由组件 Router"));
        };
        if self.inbox_capacity == 0 {
            return Err(err!(ConfigInvalid, "soma: inbox_capacity 必须 >= 1"));
        }
        if self.lossless_capacity == 0 {
            return Err(err!(ConfigInvalid, "soma: lossless_capacity 必须 >= 1"));
        }
        let mut processors = HashMap::with_capacity(self.processors.len());
        for (lane, processor) in self.processors {
            if processors.insert(lane, processor).is_some() {
                return Err(err!(
                    ConfigInvalid,
                    "soma: 通路 {} 重复注册处理器",
                    lane.as_str()
                ));
            }
        }
        Ok(Soma {
            router,
            guards: self.guards,
            processors,
            tools: self.tools,
            effectors: self.effectors,
            sensors: self.sensors,
            observers: self.observers,
            inbox_capacity: self.inbox_capacity,
            lossless_capacity: self.lossless_capacity,
        })
    }
}

impl<S, A> Soma<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    /// 创建装配构建器
    pub fn builder() -> SomaBuilder<S, A> {
        SomaBuilder::default()
    }
}

/// 实例级计数（诊断 / 测试观测）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemStats {
    /// 唤醒的新 Run 数
    pub woken: u64,
    /// 投递到活跃 Run 收件箱的信号数
    pub delivered: u64,
    /// 被路由忽略的信号数
    pub ignored: u64,
    /// 被门控拒绝的信号数
    pub rejected: u64,
    /// 被丢弃的信号/结果数
    pub dropped: u64,
    /// 派发给工具层的调用数
    pub tools: u64,
    /// 回投到发起 Run 的工具结果数
    pub replies: u64,
    /// 交给效应器的动作数
    pub actions: u64,
    /// 无效应器承接而丢弃的动作数
    pub actions_dropped: u64,
    /// 普通收件箱覆盖最旧的次数
    pub inbox_overflow: u64,
    /// 无损收件箱满被拒绝的信号数
    pub inbox_rejected: u64,
    /// 已收尾的 Run 数
    pub runs_finished: u64,
    /// 零消费会话连续重投达到阈值后被丢弃的信号批数（自激止损）
    pub resubmit_aborted: u64,
}

/// SomaSystem：某个 Agent 的常驻 Soma 实例（句柄）
///
/// 启动后 Sensors 常驻运行，中枢处于待命态（无活跃 Run）；调用 [`Self::submit`]
/// 提交信号即可唤醒会话或投递到活跃会话的收件箱。销毁 / `shutdown` 会取消并
/// 中止所有活跃 Run、停止 Sensors，后续提交返回 `Dropped("系统已关闭")`。
pub struct SomaSystem<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    inner: Arc<SystemInner<S, A>>,
}

impl<S, A> SomaSystem<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    /// 启动一个 Agent 级常驻实例（拉起 Sensors，中枢待命）
    ///
    /// 需要在 Tokio 运行时上下文内调用；`soma` 装配体可被多个实例共享。
    pub fn start(
        agent_id: impl Into<String>,
        scene: impl Into<String>,
        ctx: RequestContext,
        soma: Arc<Soma<S, A>>,
    ) -> Result<Self> {
        let Ok(handle) = Handle::try_current() else {
            return Err(err!(Internal, "soma: 启动实例需要异步运行时"));
        };
        let inner = Arc::new(SystemInner {
            soma,
            base_run: SomaRun::new(agent_id, scene, ctx),
            state: Mutex::new(RunState {
                runs: HashMap::new(),
                retired: Vec::new(),
                calls: HashMap::new(),
                zero_consume_streak: HashMap::new(),
                sensor_tasks: Vec::new(),
                closed: false,
            }),
            stats: Mutex::new(SystemStats::default()),
        });
        inner.spawn_sensors(&handle);
        Ok(Self { inner })
    }

    /// 提交一条信号（同步非阻塞，短临界区）
    pub fn submit(&self, signal: S) -> SubmitOutcome {
        self.inner.submit(signal)
    }

    /// 外部信号提交口（弱引用句柄，实例销毁后自动失效）
    ///
    /// 供外部输入源 / 业务入口持有，不必反过来强引用整个实例。
    pub fn sink(&self) -> SignalSink<S> {
        signal_sink(&self.inner)
    }

    /// 取消指定通路的活跃 Run（翻取消令牌并唤醒等待者）；无活跃 Run 返回 false
    ///
    /// 令牌在状态锁内翻转：后续 `deliver` 看到已取消槽位会将其视为不活跃，
    /// 新信号将唤醒新的 Run，而不是投进正在退出的旧收件箱。
    pub fn cancel(&self, lane: Lane) -> bool {
        self.inner.cancel_lane(lane)
    }

    /// 停止 Sensors、取消并中止所有活跃 Run；幂等
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// 归属 Agent
    pub fn agent_id(&self) -> &str {
        &self.inner.base_run.agent_id
    }

    /// 指定通路当前是否有活跃 Run
    pub fn is_active(&self, lane: Lane) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .runs
            .contains_key(&lane)
    }

    /// 实例计数快照
    pub fn stats(&self) -> SystemStats {
        *self.inner.stats.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl<S, A> Clone for SomaSystem<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

/// 跨通路取消句柄：会话经 [`RunContext::cancel_lane`] 翻指定通路活跃 Run 的取消令牌
fn cross_lane_cancel<S, A>(weak: Weak<SystemInner<S, A>>) -> Arc<dyn Fn(Lane) -> bool + Send + Sync>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    Arc::new(move |lane| weak.upgrade().is_some_and(|sys| sys.cancel_lane(lane)))
}

fn signal_sink<S, A>(inner: &Arc<SystemInner<S, A>>) -> SignalSink<S>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    let weak = Arc::downgrade(inner);
    SignalSink::new(move |signal| match weak.upgrade() {
        Some(sys) => sys.submit(signal),
        None => SubmitOutcome::Dropped("系统已关闭"),
    })
}

struct SystemInner<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    soma: Arc<Soma<S, A>>,
    base_run: SomaRun,
    state: Mutex<RunState<S>>,
    stats: Mutex<SystemStats>,
}

struct RunState<S> {
    /// 每条通路当前可接收投递的槽位
    runs: HashMap<Lane, RunSlot<S>>,
    /// 已被新 Run 顶替、仍在收尾（排空输出 / 关闭收件箱）的旧槽位
    ///
    /// 保留 abort 句柄与身份供 `shutdown` / `finish_run` 精确收尾，避免旧任务脱离管理。
    retired: Vec<RunSlot<S>>,
    calls: HashMap<String, RunRef>,
    /// 每个 lane 连续「会话零消费即返回」的次数（re-submit 自激止损用）
    zero_consume_streak: HashMap<Lane, u32>,
    sensor_tasks: Vec<JoinHandle<()>>,
    closed: bool,
}

#[derive(Debug, Clone)]
struct RunRef {
    lane: Lane,
    run_id: String,
}

struct RunSlot<S> {
    lane: Lane,
    run: SomaRun,
    inbox: RunInbox<S>,
    cancel: CancelToken,
    abort: Option<AbortHandle>,
    /// 会话已返回、正在排空尾输出；不再接收新投递
    closing: bool,
}

impl<S> RunState<S> {
    /// 按身份定位槽位（活跃或已顶替待收尾）
    fn slot_mut(&mut self, lane: Lane, run_id: &str) -> Option<&mut RunSlot<S>> {
        if self
            .runs
            .get(&lane)
            .is_some_and(|slot| slot.run.run_id == run_id)
        {
            return self.runs.get_mut(&lane);
        }
        self.retired
            .iter_mut()
            .find(|slot| slot.lane == lane && slot.run.run_id == run_id)
    }

    /// 取出并移除一个槽位（先查活跃槽位，再查待收尾旧槽位）
    fn take_slot(&mut self, lane: Lane, run_id: &str) -> Option<RunSlot<S>> {
        if self
            .runs
            .get(&lane)
            .is_some_and(|slot| slot.run.run_id == run_id)
        {
            return self.runs.remove(&lane);
        }
        let pos = self
            .retired
            .iter()
            .position(|slot| slot.lane == lane && slot.run.run_id == run_id)?;
        Some(self.retired.remove(pos))
    }
}

struct SpawnRequest<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    processor: Arc<dyn Processor<S, A>>,
    run_ref: RunRef,
    driver: RunDriver<S, A>,
}

/// `deliver` 在临界区内求出的下一步：已有 Run 到锁外投递，或唤醒新 Run
enum DeliverNext<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    Existing {
        run: SomaRun,
        inbox: RunInbox<S>,
        signal: S,
    },
    Wake {
        run: SomaRun,
        request: Box<SpawnRequest<S, A>>,
    },
}

struct RunDriver<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    run: SomaRun,
    run_ref: RunRef,
    inbox: RunInbox<S>,
    cancel: CancelToken,
    out_tx: mpsc::UnboundedSender<RunOutput<S, A>>,
    out_rx: mpsc::UnboundedReceiver<RunOutput<S, A>>,
}

impl<S, A> RunDriver<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    /// 驱动会话并在同一任务内消费其输出
    ///
    /// 会话返回后先把槽位标记 `closing`（新信号改为唤醒新 Run，不再投进本 Run
    /// 即将关闭的收件箱），再按序排空尾输出（动作 / follow-up），最后收尾。
    async fn drive(self, weak: Weak<SystemInner<S, A>>, mut session: Box<dyn Session<S, A>>) {
        let RunDriver {
            run,
            run_ref,
            inbox,
            cancel,
            out_tx,
            mut out_rx,
        } = self;
        let cancel_for_end = cancel.clone();
        // 会话返回后用于回收关闭竞态投递（会话决定退出瞬间仍在箱内的信号）
        let inbox_after = inbox.clone();
        // 会话消费计数基线：收尾时对比它识别「零消费会话」（见收尾段止损）
        let consumed_before = inbox.consumed();
        // 每个 Run 一个串行动作 worker：同一 Run 内动作严格按 emit 顺序执行，
        // 避免多个 spawn 并发导致「先发消息后写库」一类顺序依赖错乱。
        let (action_tx, mut action_rx) = mpsc::unbounded_channel::<(Arc<dyn Effector<A>>, A)>();
        let action_run = run.clone();
        let action_worker = tokio::spawn(async move {
            while let Some((effector, action)) = action_rx.recv().await {
                if let Err(e) = effector.execute(&action_run, action).await {
                    crate::log_error!(
                        &action_run.ctx,
                        "soma",
                        agent_id = %action_run.agent_id,
                        run_id = %action_run.run_id,
                        effector = %effector.name(),
                        error = %e,
                        "效应器执行失败"
                    );
                }
            }
        });
        let cancel_lane = cross_lane_cancel(weak.clone());
        let cx = RunContext::new(run.clone(), inbox, cancel, out_tx, cancel_lane);
        let mut session_fut = session.run(cx);
        let result = loop {
            tokio::select! {
                biased;
                res = &mut session_fut => break res,
                maybe = out_rx.recv() => {
                    let Some(output) = maybe else { break Ok(()); };
                    if let Some(sys) = weak.upgrade() {
                        sys.handle_run_output(&run_ref, &run, output, &action_tx);
                    } else {
                        break Ok(());
                    }
                }
            }
        };
        if let Some(sys) = weak.upgrade() {
            sys.mark_closing(&run_ref);
            // 会话返回瞬间仍在收件箱排队的信号（关闭竞态投递）重新交回中枢：
            // 槽位已 closing，同通路信号会唤醒新 Run，不会随旧收件箱关闭丢失。
            let pending = inbox_after.drain();
            let consumed = inbox_after.consumed().saturating_sub(consumed_before);
            // 零消费会话的 re-submit 止损：会话一条都没消费却留下信号，重投就会
            // 再唤醒一个（同样零消费的）Run → 自激死循环。连续达到阈值即丢弃并 warn。
            if !sys.resubmit_aborted(run_ref.lane, &run, consumed, pending.len()) {
                for signal in pending {
                    let _ = sys.submit(signal);
                }
            }
        }
        // 会话返回后把已排队的输出（follow-up 信号 / 动作）处理完，避免丢失；
        // 此时槽位已 closing：同通路 follow-up 会唤醒新 Run 而不是进旧收件箱。
        while let Ok(output) = out_rx.try_recv() {
            if let Some(sys) = weak.upgrade() {
                sys.handle_run_output(&run_ref, &run, output, &action_tx);
            }
        }
        drop(action_tx);
        // 动作按 emit 顺序串行落完后再收尾：RunFinished 语义覆盖「副作用已冲刷」
        let _ = action_worker.await;
        let end = match &result {
            Err(_) => RunEnd::Failed,
            Ok(()) if cancel_for_end.is_cancelled() => RunEnd::Cancelled,
            Ok(()) => RunEnd::Completed,
        };
        let error_text = result.as_ref().err().map(|e| e.to_string());
        if let Err(e) = result {
            crate::log_warn!(
                &run.ctx,
                "soma",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                error = %e,
                "Run 会话异常结束"
            );
        }
        if let Some(sys) = weak.upgrade() {
            sys.finish_run(&run, run_ref.lane, end, error_text.as_deref());
        }
    }
}

impl<S, A> SystemInner<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    fn spawn_sensors(self: &Arc<Self>, handle: &Handle) {
        let sink = signal_sink(self);
        let mut tasks = Vec::new();
        for sensor in &self.soma.sensors {
            let sensor = sensor.clone();
            let sink = sink.clone();
            let base_run = self.base_run.clone();
            tasks.push(handle.spawn(async move {
                if let Err(e) = sensor.run(&base_run, sink).await {
                    crate::log_error!(
                        &base_run.ctx,
                        "soma",
                        agent_id = %base_run.agent_id,
                        sensor = %sensor.name(),
                        error = %e,
                        "传感器异常退出"
                    );
                }
            }));
        }
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sensor_tasks = tasks;
    }

    /// 取消指定通路的活跃 Run（翻取消令牌；无活跃 Run 返回 false）
    fn cancel_lane(&self, lane: Lane) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.runs.get(&lane) {
            Some(slot) => {
                slot.cancel.cancel();
                true
            }
            None => false,
        }
    }

    fn submit(self: &Arc<Self>, signal: S) -> SubmitOutcome {
        match signal.destination() {
            Destination::Auto => self.submit_cognitive(signal),
            Destination::Tool => self.dispatch_tool(None, signal),
            Destination::Reply => self.submit_reply(signal),
        }
    }

    /// 门控 → 路由 → 唤醒/投递
    fn submit_cognitive(self: &Arc<Self>, signal: S) -> SubmitOutcome {
        for guard in &self.soma.guards {
            if let GateDecision::Reject(reason) = guard.gate(&self.base_run, &signal) {
                self.bump(|s| s.rejected += 1);
                crate::log_info!(
                    &self.base_run.ctx,
                    "soma",
                    agent_id = %self.base_run.agent_id,
                    guard = %guard.name(),
                    reason = %reason,
                    "信号被门控拦截"
                );
                self.notify(SomaEvent::SignalRejected {
                    agent_id: &self.base_run.agent_id,
                    signal: &signal,
                    guard: guard.name(),
                    reason: &reason,
                });
                return SubmitOutcome::Rejected(reason);
            }
        }
        match self.soma.router.route(&self.base_run, &signal) {
            RouteDecision::Ignore => {
                self.bump(|s| s.ignored += 1);
                self.notify(SomaEvent::SignalIgnored {
                    agent_id: &self.base_run.agent_id,
                    signal: &signal,
                });
                SubmitOutcome::Ignored
            }
            RouteDecision::Dispatch(lane) => self.deliver(lane, signal),
        }
    }

    /// 投递到指定通路：已有活跃 Run 入收件箱，否则唤醒新 Run
    ///
    /// `closing`（会话已返回、正在排空尾输出）与已取消的槽位不再接收投递，
    /// 会被移入 `retired` 等待自行收尾，新信号唤醒新 Run 接管该通路。
    fn deliver(self: &Arc<Self>, lane: Lane, signal: S) -> SubmitOutcome {
        let delivery = signal.delivery();
        let next = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                drop(state);
                return self.dropped("系统已关闭");
            }
            let active = state
                .runs
                .get(&lane)
                .filter(|slot| !slot.closing && !slot.cancel.is_cancelled())
                .map(|slot| (slot.run.clone(), slot.inbox.clone()));
            if let Some((run, inbox)) = active {
                DeliverNext::Existing { run, inbox, signal }
            } else {
                let Some(processor) = self.soma.processors.get(&lane).cloned() else {
                    drop(state);
                    return self.dropped("未注册处理器");
                };
                // 旧槽位（收尾中 / 已取消）转入 retired，交由各自 driver / shutdown 收尾
                if let Some(old) = state.runs.remove(&lane) {
                    state.retired.push(old);
                }
                // 唤醒信号可携带消息级上下文，据此确定该 Run 的执行上下文
                let run_ctx = signal.run_context(&self.base_run.ctx);
                let run = SomaRun::new(
                    self.base_run.agent_id.clone(),
                    self.base_run.scene.clone(),
                    run_ctx,
                )
                .with_voice_id(signal.voice_id().map(str::to_string));
                let inbox = RunInbox::new(self.soma.inbox_capacity, self.soma.lossless_capacity);
                // 空箱必接受初始信号；锁内入队保证唤醒信号先于并发投递
                let _ = inbox.push(signal, delivery);
                // 槽位与 Run 数据共用同一份取消令牌：效应器持 `&SomaRun` 也能感知取消
                // （barge-in 翻的就是这份令牌，下行口据此停嘴）。
                let cancel = run.cancel_token();
                let (out_tx, out_rx) = mpsc::unbounded_channel();
                let run_ref = RunRef {
                    lane,
                    run_id: run.run_id.clone(),
                };
                state.runs.insert(
                    lane,
                    RunSlot {
                        lane,
                        run: run.clone(),
                        inbox: inbox.clone(),
                        cancel: cancel.clone(),
                        abort: None,
                        closing: false,
                    },
                );
                DeliverNext::Wake {
                    run: run.clone(),
                    request: Box::new(SpawnRequest {
                        processor,
                        run_ref: run_ref.clone(),
                        driver: RunDriver {
                            run,
                            run_ref,
                            inbox,
                            cancel,
                            out_tx,
                            out_rx,
                        },
                    }),
                }
            }
        };
        match next {
            DeliverNext::Existing { run, inbox, signal } => {
                // 观察者在锁外调用：借出信号再投递，不持锁进入外部实现
                self.notify(SomaEvent::SignalDelivered {
                    lane,
                    run: &run,
                    signal: &signal,
                });
                self.push_delivery(lane, &inbox, signal, delivery)
            }
            DeliverNext::Wake { run, request } => {
                self.notify(SomaEvent::RunStarted { lane, run: &run });
                self.spawn_run(*request)
            }
        }
    }

    /// 锁外投递到收件箱并按结果记账（关闭 / 拒绝竞争由 push 结果兜底）
    fn push_delivery(
        self: &Arc<Self>,
        lane: Lane,
        inbox: &RunInbox<S>,
        signal: S,
        delivery: Delivery,
    ) -> SubmitOutcome {
        match inbox.push(signal, delivery) {
            InboxPush::Queued => {
                self.bump(|s| s.delivered += 1);
                SubmitOutcome::Delivered(lane)
            }
            InboxPush::DroppedOldest => {
                self.bump(|s| {
                    s.delivered += 1;
                    s.inbox_overflow += 1;
                });
                SubmitOutcome::Delivered(lane)
            }
            InboxPush::Rejected => {
                self.bump(|s| s.inbox_rejected += 1);
                self.dropped("无损收件箱已满")
            }
            InboxPush::Closed => self.dropped("收件箱已关闭"),
        }
    }

    fn spawn_run(self: &Arc<Self>, req: SpawnRequest<S, A>) -> SubmitOutcome {
        let SpawnRequest {
            processor,
            run_ref,
            driver,
        } = req;
        let session = match processor.open(&driver.run) {
            Ok(session) => session,
            Err(e) => {
                crate::log_error!(
                    &driver.run.ctx,
                    "soma",
                    agent_id = %driver.run.agent_id,
                    run_id = %driver.run.run_id,
                    error = %e,
                    "处理器开启会话失败"
                );
                self.finish_run(
                    &driver.run,
                    run_ref.lane,
                    RunEnd::Failed,
                    Some("处理器开启会话失败"),
                );
                return self.dropped("处理器开启会话失败");
            }
        };
        let Ok(handle) = Handle::try_current() else {
            self.finish_run(
                &driver.run,
                run_ref.lane,
                RunEnd::Failed,
                Some("缺少异步运行时"),
            );
            return self.dropped("缺少异步运行时");
        };
        let weak = Arc::downgrade(self);
        let lane = run_ref.lane;
        let task = handle.spawn(async move {
            driver.drive(weak, session).await;
        });
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = state.slot_mut(lane, &run_ref.run_id) {
                slot.abort = Some(task.abort_handle());
            }
        }
        // detach JoinHandle：任务自行收尾；abort 句柄已保存在 RunSlot 供 shutdown 使用
        drop(task);
        self.bump(|s| s.woken += 1);
        SubmitOutcome::Woken(lane)
    }

    /// 会话主动 emit 的输出进入中枢：信号重新分流，动作交给本 Run 的串行动作队列
    fn handle_run_output(
        self: &Arc<Self>,
        origin: &RunRef,
        origin_run: &SomaRun,
        output: RunOutput<S, A>,
        action_tx: &mpsc::UnboundedSender<(Arc<dyn Effector<A>>, A)>,
    ) {
        match output {
            RunOutput::Signal(signal) => {
                let destination = signal.destination();
                match destination {
                    Destination::Auto => {
                        let _ = self.submit_cognitive(signal);
                    }
                    Destination::Tool => {
                        let _ =
                            self.dispatch_tool(Some((origin.clone(), origin_run.clone())), signal);
                    }
                    Destination::Reply => {
                        let _ = self.submit_reply(signal);
                    }
                }
            }
            RunOutput::Action(action) => {
                self.enqueue_action(action_tx, origin_run, action);
            }
        }
    }

    /// 工具调用无法派发时合成失败回执并回投发起 Run
    ///
    /// 回执形态由信号 schema 的 `tool_failure` 给出；schema 不支持合成、系统已
    /// 关闭或该 correlation 已有在飞调用时退回普通丢弃。
    fn reject_tool(
        self: &Arc<Self>,
        origin: &RunRef,
        call: &S,
        reason: &'static str,
    ) -> SubmitOutcome {
        let Some(receipt) = call.tool_failure(reason) else {
            return self.dropped(reason);
        };
        let Some(correlation) = receipt.correlation().map(str::to_owned) else {
            return self.dropped(reason);
        };
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed || state.calls.contains_key(&correlation) {
                drop(state);
                return self.dropped(reason);
            }
            state.calls.insert(correlation.clone(), origin.clone());
        }
        self.dropped(reason);
        if matches!(self.submit(receipt), SubmitOutcome::Replied) {
            SubmitOutcome::Replied
        } else {
            self.remove_call(&correlation);
            SubmitOutcome::Dropped(reason)
        }
    }

    /// 工具调用：登记 call_id → 发起 Run，spawn 执行，结果另行回投
    fn dispatch_tool(
        self: &Arc<Self>,
        origin: Option<(RunRef, SomaRun)>,
        call: S,
    ) -> SubmitOutcome {
        let Some((origin_ref, origin_run)) = origin else {
            return self.dropped("工具调用缺少发起 Run");
        };
        let Some(correlation) = call.correlation().map(str::to_owned) else {
            return self.dropped("工具调用缺少 correlation");
        };
        let Some(tool) = self
            .soma
            .tools
            .iter()
            .find(|tool| tool.supports(&call))
            .cloned()
        else {
            return self.reject_tool(&origin_ref, &call, "无工具端口支持该信号");
        };
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                drop(state);
                return self.dropped("系统已关闭");
            }
            let active = state.runs.get(&origin_ref.lane).is_some_and(|slot| {
                slot.run.run_id == origin_ref.run_id && !slot.closing && !slot.cancel.is_cancelled()
            });
            if !active {
                drop(state);
                return self.dropped("发起 Run 已结束");
            }
            if state.calls.contains_key(&correlation) {
                drop(state);
                return self.dropped("工具调用 correlation 冲突");
            }
            state.calls.insert(correlation.clone(), origin_ref.clone());
        }
        let Ok(handle) = Handle::try_current() else {
            self.remove_call(&correlation);
            return self.reject_tool(&origin_ref, &call, "缺少异步运行时");
        };
        self.notify(SomaEvent::ToolDispatched {
            run: &origin_run,
            call: &call,
            correlation: &correlation,
        });
        let failure = call.tool_failure("工具执行异常");
        let weak = Arc::downgrade(self);
        let correlation_for_log = correlation.clone();
        handle.spawn(async move {
            let result = match tool.execute(&origin_run, call).await {
                Ok(Some(result)) => Some(result),
                Ok(None) => {
                    crate::log_warn!(
                        &origin_run.ctx,
                        "soma",
                        agent_id = %origin_run.agent_id,
                        run_id = %origin_run.run_id,
                        tool = %tool.name(),
                        correlation = %correlation_for_log,
                        "工具端口未返回结果信号"
                    );
                    None
                }
                Err(e) => {
                    crate::log_error!(
                        &origin_run.ctx,
                        "soma",
                        agent_id = %origin_run.agent_id,
                        run_id = %origin_run.run_id,
                        tool = %tool.name(),
                        error = %e,
                        "工具执行失败"
                    );
                    None
                }
            };
            let Some(sys) = weak.upgrade() else {
                return;
            };
            if let Some(result) = result {
                let outcome = sys.submit(result);
                if !matches!(outcome, SubmitOutcome::Replied) {
                    sys.remove_call(&correlation_for_log);
                    crate::log_warn!(
                        &origin_run.ctx,
                        "soma",
                        agent_id = %origin_run.agent_id,
                        run_id = %origin_run.run_id,
                        correlation = %correlation_for_log,
                        outcome = ?outcome,
                        "工具结果未能回投"
                    );
                }
                return;
            }
            // 端口未交出结果：按 schema 合成失败回执，保证等待回执的会话不挂起
            match failure {
                Some(receipt) => {
                    let outcome = sys.submit(receipt);
                    if !matches!(outcome, SubmitOutcome::Replied) {
                        sys.remove_call(&correlation_for_log);
                        crate::log_warn!(
                            &origin_run.ctx,
                            "soma",
                            agent_id = %origin_run.agent_id,
                            run_id = %origin_run.run_id,
                            correlation = %correlation_for_log,
                            outcome = ?outcome,
                            "工具失败回执未能回投"
                        );
                    }
                }
                None => sys.remove_call(&correlation_for_log),
            }
        });
        self.bump(|s| s.tools += 1);
        SubmitOutcome::ToTool
    }

    /// 回投：按 correlation 找到发起 Run，投递到其收件箱（强制无损）
    fn submit_reply(self: &Arc<Self>, signal: S) -> SubmitOutcome {
        let Some(correlation) = signal.correlation().map(str::to_owned) else {
            return self.dropped("回投缺少 correlation");
        };
        let target = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(origin) = state.calls.remove(&correlation) else {
                drop(state);
                return self.dropped("回投关联不存在");
            };
            state
                .runs
                .get(&origin.lane)
                .filter(|slot| {
                    slot.run.run_id == origin.run_id && !slot.closing && !slot.cancel.is_cancelled()
                })
                .map(|slot| (origin.lane, slot.run.clone(), slot.inbox.clone()))
        };
        let Some((lane, run, inbox)) = target else {
            return self.dropped("目标 Run 已结束");
        };
        self.notify(SomaEvent::ToolReplied {
            run: &run,
            lane,
            result: &signal,
            correlation: &correlation,
        });
        match inbox.push(signal, Delivery::Lossless) {
            InboxPush::Queued => {
                self.bump(|s| s.replies += 1);
                SubmitOutcome::Replied
            }
            InboxPush::Rejected => {
                self.bump(|s| s.inbox_rejected += 1);
                self.dropped("无损收件箱已满")
            }
            InboxPush::DroppedOldest => {
                // 无损队列不会走到这里，保留分支避免未来策略变化漏记账
                self.bump(|s| {
                    s.replies += 1;
                    s.inbox_overflow += 1;
                });
                SubmitOutcome::Replied
            }
            InboxPush::Closed => self.dropped("目标收件箱已关闭"),
        }
    }

    /// 动作交效应器：同步通知观察者并入该 Run 的串行动作队列，不阻塞驱动循环
    fn enqueue_action(
        &self,
        action_tx: &mpsc::UnboundedSender<(Arc<dyn Effector<A>>, A)>,
        run: &SomaRun,
        action: A,
    ) {
        let Some(effector) = self
            .soma
            .effectors
            .iter()
            .find(|effector| effector.supports(&action))
            .cloned()
        else {
            self.bump(|s| s.actions_dropped += 1);
            crate::log_warn!(
                &run.ctx,
                "soma",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                "无效应器支持该动作"
            );
            return;
        };
        self.notify(SomaEvent::ActionEmitted {
            run,
            action: &action,
        });
        if action_tx.send((effector, action)).is_ok() {
            self.bump(|s| s.actions += 1);
        } else {
            self.bump(|s| s.actions_dropped += 1);
        }
    }

    /// 零消费会话的 re-submit 止损判定
    ///
    /// 只有「会话一条没消费（`consumed == 0`）**且**返回时箱里还留着信号」才算
    /// 自激嫌疑——正常会话消费了初始唤醒信号 (`consumed > 0`)，或箱里本就空，
    /// 一律不触发（`system_tests.rs::signal_queued_just_before_session_return_is_redelivered_not_lost`
    /// 那条契约继续成立：会话消费了 1 条 → consumed=1 → 照常重投不丢）。
    ///
    /// 同一 lane 连续达到 [`MAX_ZERO_CONSUME_RESUBMIT_STREAK`] 次则丢弃这批信号
    /// 并 `warn` + `SignalDropped` 留痕，返回 `true` 表示调用方不要重投。
    fn resubmit_aborted(
        self: &Arc<Self>,
        lane: Lane,
        run: &SomaRun,
        consumed: u64,
        pending: usize,
    ) -> bool {
        let abort = if consumed > 0 || pending == 0 {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .zero_consume_streak
                .remove(&lane);
            false
        } else {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let streak = state.zero_consume_streak.entry(lane).or_insert(0);
            *streak += 1;
            if *streak >= MAX_ZERO_CONSUME_RESUBMIT_STREAK {
                *streak = 0;
                true
            } else {
                false
            }
        };
        if !abort {
            return false;
        }
        self.bump(|s| {
            s.dropped += 1;
            s.resubmit_aborted += 1;
        });
        crate::log_warn!(
            &run.ctx,
            "soma",
            agent_id = %run.agent_id,
            run_id = %run.run_id,
            lane = %lane,
            pending = pending,
            "会话零消费即返回：连续重投达到阈值，已丢弃该批信号（防自激死循环）"
        );
        self.notify(SomaEvent::SignalDropped {
            agent_id: &run.agent_id,
            reason: "会话零消费即返回：连续重投达到阈值，已丢弃（防自激死循环）",
        });
        true
    }

    /// 标记槽位进入收尾期：不再接受新投递，新信号将唤醒新 Run
    fn mark_closing(self: &Arc<Self>, run_ref: &RunRef) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = state.slot_mut(run_ref.lane, &run_ref.run_id) {
            slot.closing = true;
        }
    }

    /// 收尾：移除槽位（活跃或已顶替待收尾）、关闭收件箱、清掉该 Run 的 call 登记
    ///
    /// 被新 Run 顶替的旧 Run 同样会正常发出 `RunFinished`，不会因槽位被覆盖而丢收尾事件。
    fn finish_run(self: &Arc<Self>, run: &SomaRun, lane: Lane, end: RunEnd, error: Option<&str>) {
        let slot = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                // shutdown 已统一关闭并通知 Aborted，避免重复通知
                return;
            }
            let Some(slot) = state.take_slot(lane, &run.run_id) else {
                return;
            };
            // 与移除槽位同一临界区关闭收件箱：避免新投递写入旧箱
            slot.inbox.close();
            state
                .calls
                .retain(|_, target| !(target.lane == lane && target.run_id == run.run_id));
            slot
        };
        self.notify(SomaEvent::RunFinished {
            lane,
            run: &slot.run,
            end,
            error,
        });
        self.bump(|s| s.runs_finished += 1);
    }

    fn remove_call(&self, correlation: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.calls.remove(correlation);
    }

    fn shutdown(&self) {
        let (slots, sensors) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
            let mut slots: Vec<RunSlot<S>> = state.runs.drain().map(|(_, slot)| slot).collect();
            slots.append(&mut state.retired);
            state.calls.clear();
            let sensors = std::mem::take(&mut state.sensor_tasks);
            // 锁内先关收件箱：任何已取走句柄的并发投递都会得到 Closed
            for slot in &slots {
                slot.inbox.close();
            }
            (slots, sensors)
        };
        for slot in slots {
            slot.cancel.cancel();
            if let Some(abort) = slot.abort {
                abort.abort();
            }
            self.notify(SomaEvent::RunFinished {
                lane: slot.lane,
                run: &slot.run,
                end: RunEnd::Aborted,
                error: None,
            });
            self.bump(|s| s.runs_finished += 1);
        }
        for task in sensors {
            task.abort();
        }
    }

    /// 把事件分发给全部观察者：同步、只读，单个观察者 panic 只隔离该回调
    fn notify(&self, event: SomaEvent<'_, S, A>) {
        for observer in &self.soma.observers {
            let guarded = AssertUnwindSafe(|| observer.observe(&event));
            if std::panic::catch_unwind(guarded).is_err() {
                crate::log_error!(
                    &self.base_run.ctx,
                    "soma",
                    agent_id = %self.base_run.agent_id,
                    observer = %observer.name(),
                    "观察者回调异常，已隔离"
                );
            }
        }
    }

    fn bump(&self, f: impl FnOnce(&mut SystemStats)) {
        if let Ok(mut stats) = self.stats.lock() {
            f(&mut stats);
        }
    }

    fn dropped(&self, reason: &'static str) -> SubmitOutcome {
        self.bump(|s| s.dropped += 1);
        self.notify(SomaEvent::SignalDropped {
            agent_id: &self.base_run.agent_id,
            reason,
        });
        SubmitOutcome::Dropped(reason)
    }
}

impl<S, A> Drop for SystemInner<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
#[path = "system_tests.rs"]
mod tests;
