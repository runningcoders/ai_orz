//! 常驻反射会话（骨架）：只负责节拍、信号搬运与生命周期，不负责业务决策。
//!
//! ⚠️ 生产 executor 由 `ReflexHost` 注入（`ReflexBridgeExecutor`，当前只做通道自检），
//! `NoopReflexExecutor` 仅作占位/测试；「感知 → 规则集 → IDL 翻译 → 执行器」留到下一期。
//! session 的生命周期只经宿主管理，不散落成全局总线。

use std::any::Any;
use std::collections::HashMap;
use std::fmt::Debug;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use common::error::Result;
use common::id::TimeId;
use futures::FutureExt;

use super::brain_report::BrainReportState;
use super::bridge::ReflexPollHook;
use super::context::ReflexContext;
use super::frame_buffer::ReflexKeyFrameBuffer;
use super::poll_control::PollControl;
use super::poll_tune_clock::ReflexPollTuneClock;
use super::signal::{ReflexSignalChannel, ReflexSignalSender, SensorSignal};
use crate::models::reflex_artifact::ReflexPollSpec;
use crate::pkg::aop::ProducerLoop;

/// 默认 tick 间隔（毫秒）：骨架期只用于证明循环活着，不代表生产节拍。
pub const DEFAULT_TICK_MS: u64 = 50;

/// 单 tick 最多搬运的信号数，防止信号风暴让一轮 tick 无限长。
const MAX_SIGNALS_PER_TICK: usize = 64;

/// 停机等待 poll 在途工具的上限：超时 abort，避免长超时工具拖住会话退出。
const POLL_STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// 宿主共享的会话上下文表句柄：poll 工具调用按 agent 读取 project/task/user 归属。
type SharedPollContexts = Mutex<Option<Arc<Mutex<HashMap<String, ReflexContext>>>>>;

/// 一次 tick 的输入快照：信号由 session 从有界 channel 搬出来，executor 只读。
#[derive(Debug, Clone, PartialEq)]
pub struct ReflexTick {
    pub agent_id: String,
    /// 本次会话的 trace run_id；每次进入 reflex 生成一次，重建会话即换 ID
    pub session_id: String,
    pub signals: Vec<SensorSignal>,
}

/// 反射动作执行点。下一期在这里接规则集与 IDL；本期只有空实现。
#[async_trait]
pub trait ReflexExecutor: Send + Sync + Debug {
    async fn execute(&self, tick: ReflexTick) -> Result<()>;
}

/// 首期占位：证明循环在跑，不产生任何业务副作用。
#[derive(Debug, Default)]
pub struct NoopReflexExecutor;

#[async_trait]
impl ReflexExecutor for NoopReflexExecutor {
    async fn execute(&self, _tick: ReflexTick) -> Result<()> {
        Ok(())
    }
}

/// tick task 的退出原因（只在异常退出时填充）。
///
/// 正常停机由宿主在 `stop` / `stop_all` 里写「正常收尾」，不进这里；
/// 这里回答的是「为什么这条 reflex trace 停在半成品」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionExit {
    pub(crate) reason: String,
}

impl SessionExit {
    /// 从 panic payload 提取原因；未知类型退化为固定文案，不暴露敏感数据。
    fn from_panic(payload: &(dyn Any + Send)) -> Self {
        let reason = if let Some(text) = payload.downcast_ref::<&str>() {
            (*text).to_string()
        } else if let Some(text) = payload.downcast_ref::<String>() {
            text.clone()
        } else {
            "non-string panic payload".to_string()
        };
        Self {
            reason: format!("tick panicked: {reason}"),
        }
    }

    /// tick 循环自己走完但宿主没置停机位：属于异常退出，只能给出分类原因。
    pub(crate) fn unexpected() -> Self {
        Self {
            reason: "tick task exited without stop signal".to_string(),
        }
    }

    /// 没来得及在 task 内写原因（被 abort / 直接 panic）时的兜底。
    fn from_join_error(err: tokio::task::JoinError) -> Self {
        if err.is_cancelled() {
            return Self {
                reason: "tick task cancelled".to_string(),
            };
        }
        if err.is_panic() {
            return match err.try_into_panic() {
                Ok(payload) => Self::from_panic(&*payload),
                Err(err) => Self {
                    reason: format!("tick task failed: {err}"),
                },
            };
        }
        Self {
            reason: format!("tick task failed: {err}"),
        }
    }
}

/// 调用方持有的常驻反射会话。
///
/// - `start` 是同步的：spawn 后立即返回；`stop` 置位并**等循环退出**；
/// - receiver 只被取走一次（`start` 之后再 `start` 返回 false），避免两个循环抢信号；
/// - 会话由 `ReflexHost` 私有持有，Domain 只调宿主启停，不直接拿 session；
/// - 不散落成全局总线：与 `runtime_data_bus_design.md` 的红线一致。
pub struct ReflexSession {
    agent_id: String,
    /// 会话级 trace run_id 的基线（策略轮次追加在其后）。
    session_id: String,
    /// 策略周期轮次（1-based）：同一套规则/产物下所有反射与小脑判定共用
    /// `{session_id}_{round}` 作 trace run_id；大脑改完策略后 +1，换下一条
    /// 独立轨迹。与 executor / hook 共享，不落全局表。
    strategy_round: Arc<AtomicUsize>,
    /// 会话内「已反馈大脑」的判重状态：按产物 build 分区记录本策略版本下
    /// 已唤醒过大脑的 (场景指纹, 动作指纹)。快通道拼小脑上下文与宿主唤醒闸
    /// 共享同一份内存；build 变了（编译发布成功）自动清空，失败可显式清。
    /// 不落全局表，生命周期与会话一致。
    brain_report: Arc<Mutex<BrainReportState>>,
    interval: Duration,
    loop_ctl: Arc<ProducerLoop>,
    handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// tick task 写、宿主/监督者读：异常退出原因只经这里过，不散落日志。
    exit: Arc<Mutex<Option<SessionExit>>>,
    /// 退出原因是否已经交给 hook 落盘；防止 stop 与监督者各写一条 close。
    exit_reported: AtomicBool,
    /// 会话内已裁决次数：与 executor 共享，收尾时交给 domain 写会话总账。
    /// 不进全局表——调用方持有 Arc，生命周期与会话严格一致。
    decision_count: Arc<AtomicUsize>,
    /// 会话内规则命中聚合：每帧只改内存，收尾一次性落盘（不抽帧漏计数）。
    hit_stats: Arc<super::hit_stats::ReflexHitStats>,
    /// 会话内抽样节流时钟：每次决策 tick 一次，结果随 trace 下传，
    /// trace 落盘与 SSE 输出共用同一次判定。
    sample_clock: Arc<super::sample_clock::ReflexSampleClock>,
    /// 会话内「明显变化」检测基线（上一帧 kind / action）：与 executor 共享，
    /// domain 每帧判一次并随决策带回，trace 落盘与 SSE 共用。
    change_detector: Arc<super::change_detector::ReflexChangeDetector>,
    /// 会话内历史决策窗口 + 场景小脑计数：规则集读 `hist_*` facts 的唯一来源。
    decision_history: Arc<super::decision_history::ReflexDecisionHistory>,
    /// 会话内关键帧缓存（上限 64）：小脑判断拼上下文时读，定长环形、不落全局表。
    key_frames: Arc<ReflexKeyFrameBuffer>,
    /// domain 注入的主动拉取实现（未注入时不启动 poll task）。
    poll_hook: Arc<Mutex<Option<Arc<dyn ReflexPollHook>>>>,
    /// 主动拉取节拍：产物改了间隔就 update，当前 sleep 立即唤醒按新间隔跑。
    poll_ctl: Arc<PollControl>,
    /// 小脑 poll 调参节流：仅关键帧（变化 / 判定）最快 1s 一次；普通采样帧不调参。
    poll_tune_clock: Arc<ReflexPollTuneClock>,
    /// 当前生效的拉取配置（产物变更时整体替换，task 每拍重读）。
    poll_spec: Arc<Mutex<Option<ReflexPollSpec>>>,
    /// 宿主共享的会话上下文表：poll 工具调用需要 project/task/user 归属，
    /// 与 tick 内的执行器读同一份，避免快通道状态读取脱离任务上下文。
    poll_contexts: SharedPollContexts,
    /// 拉取 task 句柄：stop 时与 tick 循环一起等退出。
    poll_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    channel: ReflexSignalChannel,
}

impl ReflexSession {
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self::with_interval(agent_id, Duration::from_millis(DEFAULT_TICK_MS))
    }

    pub fn with_interval(agent_id: impl Into<String>, interval: Duration) -> Self {
        Self {
            agent_id: agent_id.into(),
            session_id: TimeId::generate().to_string(),
            strategy_round: Arc::new(AtomicUsize::new(1)),
            brain_report: Arc::new(Mutex::new(BrainReportState::default())),
            interval,
            loop_ctl: Arc::new(ProducerLoop::new()),
            handle: Mutex::new(None),
            exit: Arc::new(Mutex::new(None)),
            exit_reported: AtomicBool::new(false),
            decision_count: Arc::new(AtomicUsize::new(0)),
            hit_stats: Arc::new(super::hit_stats::ReflexHitStats::new()),
            sample_clock: Arc::new(super::sample_clock::ReflexSampleClock::new()),
            change_detector: Arc::new(super::change_detector::ReflexChangeDetector::new()),
            decision_history: Arc::new(super::decision_history::ReflexDecisionHistory::new()),
            key_frames: Arc::new(ReflexKeyFrameBuffer::new()),
            poll_hook: Arc::new(Mutex::new(None)),
            poll_ctl: Arc::new(PollControl::new()),
            poll_tune_clock: Arc::new(ReflexPollTuneClock::new()),
            poll_spec: Arc::new(Mutex::new(None)),
            poll_contexts: Mutex::new(None),
            poll_handle: Mutex::new(None),
            channel: ReflexSignalChannel::new(),
        }
    }

    /// 给信号生产者用的发送端；会话未 `start` 时也能先发，channel 会缓冲。
    pub fn sender(&self) -> ReflexSignalSender {
        self.channel.sender()
    }

    /// 本次会话的 trace run_id 基线；宿主停机时用它关闭对应轨迹。
    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 当前策略轮次的 trace run_id：基线 + `_` + 轮次。
    pub(crate) fn trace_run_id(&self) -> String {
        format!(
            "{}_{}",
            self.session_id,
            self.strategy_round.load(Ordering::Relaxed)
        )
    }

    /// 与 executor 共享的策略轮次句柄（大脑改完策略后 +1）。
    pub(crate) fn strategy_round(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.strategy_round)
    }

    /// 与 executor / 决策层共享的「已反馈大脑」判重句柄。
    pub(crate) fn brain_report(&self) -> Arc<Mutex<BrainReportState>> {
        Arc::clone(&self.brain_report)
    }

    /// 与 executor 共享的决策计数句柄（executor 构造时取走一个 clone）。
    pub(crate) fn decision_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.decision_count)
    }

    /// 本次会话已经裁决过的实时刺激数（收尾事实用）。
    pub(crate) fn total_decisions(&self) -> usize {
        self.decision_count.load(Ordering::Relaxed)
    }

    /// 与 executor / hook 共享的命中聚合句柄。
    pub(crate) fn hit_stats(&self) -> Arc<super::hit_stats::ReflexHitStats> {
        Arc::clone(&self.hit_stats)
    }

    /// 与 executor 共享的抽样节流时钟句柄。
    pub(crate) fn sample_clock(&self) -> Arc<super::sample_clock::ReflexSampleClock> {
        Arc::clone(&self.sample_clock)
    }

    /// 与 executor 共享的变化检测句柄（上一帧基线只随会话存活）。
    pub(crate) fn change_detector(&self) -> Arc<super::change_detector::ReflexChangeDetector> {
        Arc::clone(&self.change_detector)
    }

    /// 与 executor / hook 共享的历史决策句柄（规则集读 `hist_*` facts）。
    pub(crate) fn decision_history(&self) -> Arc<super::decision_history::ReflexDecisionHistory> {
        Arc::clone(&self.decision_history)
    }

    /// 产物变更时应用历史容量参数：大脑改 `history_window_ms` 后下一帧生效。
    /// `None` = 回退默认 30 秒（句柄内部钳到 [1s, 5min]）。
    /// 帧间隔取自 artifact 的 poll spec（与 `update_poll_spec` 同源）——历史容量 =
    /// `window_ms ÷ interval_ms`，两者一起注入才不会算错。
    pub(crate) fn apply_history_window(
        &self,
        window_ms: Option<i64>,
        frame_interval_ms: Option<i64>,
    ) {
        let ms = window_ms.unwrap_or(super::decision_history::DEFAULT_HISTORY_WINDOW_MS);
        self.decision_history.set_window_ms(ms);
        self.decision_history
            .set_frame_interval_ms(frame_interval_ms);
    }

    /// 与 executor 共享的关键帧缓存句柄（上限 64，供小脑拼上下文）。
    pub(crate) fn key_frames(&self) -> Arc<ReflexKeyFrameBuffer> {
        Arc::clone(&self.key_frames)
    }

    /// 与 executor 共享的小脑 poll 调参节流时钟。
    pub(crate) fn poll_tune_clock(&self) -> Arc<ReflexPollTuneClock> {
        Arc::clone(&self.poll_tune_clock)
    }

    /// 注入拉取实现；须在 `start` 前调用，之后只经 `update_poll_spec` 改配置。
    pub(crate) fn set_poll_hook(&self, hook: Arc<dyn ReflexPollHook>) {
        *self.poll_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 挂宿主共享的会话上下文表：poll task 每拍按 agent_id 取最新 project/task/user。
    pub(crate) fn set_poll_contexts(&self, contexts: Arc<Mutex<HashMap<String, ReflexContext>>>) {
        *self.poll_contexts.lock().unwrap_or_else(|e| e.into_inner()) = Some(contexts);
    }

    /// 产物变更时替换拉取配置并唤醒节拍：
    /// 新间隔下一拍生效，无需重建会话或等旧间隔睡完。
    pub(crate) fn update_poll_spec(&self, spec: Option<ReflexPollSpec>) {
        let interval = spec
            .as_ref()
            .filter(|spec| spec.is_actionable())
            .map(|spec| spec.effective_interval_ms())
            .unwrap_or(0);
        *self.poll_spec.lock().unwrap_or_else(|e| e.into_inner()) = spec;
        self.poll_ctl.update_interval(interval);
        // 与 apply_poll_interval 同口径：帧率变了就重算历史容量。
        self.decision_history
            .set_frame_interval_ms(if interval > 0 {
                Some(interval as i64)
            } else {
                None
            });
    }

    /// 小脑异步调参落地：只改当前会话内存间隔，不碰产物文件。
    ///
    /// 与 [`Self::update_poll_spec`] 同口径（0 = 暂停），但保留工具/入参等其余配置。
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
        // 历史容量 = window_ms ÷ 帧率；小脑改了帧率就重算容量（0 = 暂停时回退缺省间隔）。
        self.decision_history
            .set_frame_interval_ms(if effective > 0 {
                Some(effective as i64)
            } else {
                None
            });
    }

    /// 启动常驻循环。重复启动返回 false（首期不支持 stop 后重启）。
    pub fn start(&mut self, executor: Arc<dyn ReflexExecutor>) -> bool {
        let mut handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if handle.is_some() || self.channel.rx.is_none() {
            return false;
        }

        let mut rx = self.channel.rx.take().expect("receiver checked above");
        let agent_id = self.agent_id.clone();
        let session_id = self.session_id.clone();
        let interval = self.interval;
        let loop_ctl = Arc::clone(&self.loop_ctl);
        let exit = Arc::clone(&self.exit);

        // 主动拉取 task：与 tick 循环同生共死，配置随产物热更新。
        // 产出的信号直接投进本会话的 channel——与消息直投同构，规则集无感来源。
        let poll_hook = self
            .poll_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(poll_hook) = poll_hook {
            let poll_ctl = Arc::clone(&self.poll_ctl);
            let poll_spec = Arc::clone(&self.poll_spec);
            let poll_sender = self.sender();
            let poll_agent_id = self.agent_id.clone();
            let poll_contexts = self
                .poll_contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            *self.poll_handle.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(tokio::spawn(async move {
                    loop {
                        // 每拍重读配置：Agent 改产物（间隔 / 工具 / 开关）立即生效。
                        if !poll_ctl.sleep().await {
                            break;
                        }
                        let Some(spec) =
                            poll_spec.lock().unwrap_or_else(|e| e.into_inner()).clone()
                        else {
                            continue;
                        };
                        if !spec.is_actionable() {
                            continue;
                        }
                        // 每拍重读会话上下文：poll 工具需要 project/task/user 归属，
                        // 与 tick 内执行器同源；会话重建 / 上下文更新都能即时看到。
                        let binding = poll_contexts.as_ref().and_then(|contexts| {
                            contexts
                                .lock()
                                .ok()
                                .and_then(|map| map.get(&poll_agent_id).cloned())
                        });
                        let poll_ctx =
                            super::host::system_ctx_for_agent(&poll_agent_id, binding.as_ref())
                                .to_builder()
                                .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
                                .build();
                        if let Some(signal) = poll_hook.poll(&poll_ctx, &poll_agent_id, &spec).await
                        {
                            let _ = poll_sender.try_publish(signal);
                        }
                    }
                }));
        }

        *handle = Some(tokio::spawn(async move {
            // panic 必须在 task 内接住：一旦 unwind 到 JoinHandle，宿主只能拿到
            // 泛化的 JoinError，trace 就失去「为什么断在这里」的原因。
            let outcome = AssertUnwindSafe(async {
                loop {
                    // 先搬信号再执行：下一期把这里换成「感知 → 裁决 → 动作」链路即可，
                    // 生命周期骨架（节拍 + 可中断休眠 + 停机自检）不用改。
                    let mut signals = Vec::with_capacity(MAX_SIGNALS_PER_TICK);
                    while signals.len() < MAX_SIGNALS_PER_TICK {
                        match rx.try_recv() {
                            Ok(signal) => signals.push(signal),
                            Err(_) => break,
                        }
                    }

                    let tick = ReflexTick {
                        agent_id: agent_id.clone(),
                        session_id: session_id.clone(),
                        signals,
                    };
                    if let Err(e) = executor.execute(tick).await {
                        sys_error!("[reflex] tick failed: agent_id={}, err={}", agent_id, e);
                    }

                    if !loop_ctl.sleep(interval).await {
                        break;
                    }
                }
            })
            .catch_unwind()
            .await;

            let reason = match outcome {
                Ok(()) if !loop_ctl.is_stopped() => Some(SessionExit::unexpected()),
                Err(payload) => Some(SessionExit::from_panic(&*payload)),
                Ok(()) => None,
            };
            if let Some(exit_reason) = reason {
                sys_warn!(
                    "[reflex] tick 异常退出: agent_id={}, reason={}",
                    agent_id,
                    exit_reason.reason
                );
                *exit.lock().unwrap_or_else(|e| e.into_inner()) = Some(exit_reason);
            }
        }));

        true
    }

    /// 停机：置位并等循环真正退出（对齐 AOP Producer 的停机契约）。
    /// 返回异常退出原因（正常停机为 `None`），由宿主决定 trace 收尾语义。
    pub(crate) async fn stop(&self) -> Option<SessionExit> {
        self.loop_ctl.stop();
        self.poll_ctl.stop();

        let poll_handle = self
            .poll_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut poll_handle) = poll_handle {
            // poll 可能正卡在一次工具调用里；限时等待，超时直接 abort，
            // 不让慢工具把「退出 reflex」拖到工具超时的量级。
            if tokio::time::timeout(POLL_STOP_TIMEOUT, &mut poll_handle)
                .await
                .is_err()
            {
                poll_handle.abort();
                let _ = poll_handle.await;
            }
        }

        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle
            && let Err(err) = handle.await
        {
            // task 内 catch_unwind 通常已写入原因；这里兜住 abort / 直接 panic
            // 没写成的路径，避免把异常停机误记成正常收尾。
            let mut slot = self.exit.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(SessionExit::from_join_error(err));
            }
        }
        self.exit_reported.store(true, Ordering::SeqCst);
        self.exit.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// 监督者本轮是否要写「异常中断」收尾。
    ///
    /// 主动 stop 已写过收尾（且置了 `exit_reported`），此处不再重复；
    /// 未主动 stop 的 finished / 已写入的 panic 原因才是异常退出。
    pub(crate) fn should_report_exit(&self) -> bool {
        if self.loop_ctl.is_stopped() {
            return false;
        }
        let has_reason = self
            .exit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let finished = self
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|handle| handle.is_finished());
        if !(has_reason || finished) {
            return false;
        }
        // ⚠️ 只在「确实要上报」时才占用一次性标记。监督者每 500ms 巡检一次，
        // 若在健康时就 swap 掉标记，真正意外退出时将永远不再上报。
        !self.exit_reported.swap(true, Ordering::SeqCst)
    }

    /// 取走异常原因（只消费一次）；没有具体原因时给出分类文案。
    pub(crate) fn take_exit_reason(&self) -> String {
        self.exit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(|exit| exit.reason)
            .unwrap_or_else(|| SessionExit::unexpected().reason)
    }

    /// 会话是否需要宿主重建：主动停机过、或 tick task 意外结束。
    ///
    /// ⚠️ 只回答「健康状态」，不判断期望态——是否真重建由宿主查 `mode` 位决定，
    /// 避免用户主动退出 reflex 后被监督者复活。
    pub(crate) fn needs_recovery(&self) -> bool {
        if self.loop_ctl.is_stopped() {
            return true;
        }
        self.handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|handle| handle.is_finished())
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
