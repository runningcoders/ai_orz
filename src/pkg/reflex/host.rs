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

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::error::{Result, err};
use once_cell::sync::Lazy;

use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::aop::{EventSink, ProducerLoop};
use crate::pkg::reflex::route::{ReflexRoute, route_signal};
use crate::pkg::reflex::session::{ReflexExecutor, ReflexSession, ReflexTick};
use crate::pkg::reflex::signal::SensorSignal;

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
        }
    }

    pub fn global() -> Arc<Self> {
        static HOST: Lazy<Arc<ReflexHost>> = Lazy::new(|| Arc::new(ReflexHost::new()));
        Arc::clone(&HOST)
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

        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if sessions.contains_key(agent_id) {
            return false;
        }

        let executor = Arc::new(ReflexBridgeExecutor {
            output_sink: Arc::clone(&self.output_sink),
        });
        let mut session = ReflexSession::new(agent_id);
        if !session.start(executor) {
            return false;
        }
        sessions.insert(agent_id.to_string(), session);
        true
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
            session.stop().await;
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
        for (_, session) in sessions {
            session.stop().await;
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
                host.reconcile_once();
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
    fn reconcile_once(&self) {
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
            if needs_recovery && self.ensure_started(&agent_id) {
                sys_warn!("[reflex] 会话监督者重建: agent_id={}", agent_id);
            }
        }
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

/// 首期 executor：只把收到的信号回投到 output topic 做通道自检。
/// 规则集裁决 / IDL 翻译 / 输入执行仍是下一期工作，这里刻意不碰。
struct ReflexBridgeExecutor {
    output_sink: Arc<Mutex<Option<EventSink>>>,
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
        for signal in tick.signals {
            // 首期只落分发 hook：路由结果随 observed 回显，规则集/旁路大脑本体下一期接。
            let route = route_signal(&signal);
            let mut event = ReflexOutputEvent::observed(&tick.agent_id, &signal);
            event.payload["route"] = serde_json::json!(route.as_str());
            sink.emit(&ctx, event).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
