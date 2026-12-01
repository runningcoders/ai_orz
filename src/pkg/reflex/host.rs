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

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::error::{Result, err};
use once_cell::sync::Lazy;

use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::pkg::RequestContext;
use crate::pkg::aop::EventSink;
use crate::pkg::reflex::route::route_signal;
use crate::pkg::reflex::session::{ReflexExecutor, ReflexSession, ReflexTick};
use crate::pkg::reflex::signal::SensorSignal;

/// 反射宿主：进程内唯一，但会话表是它的**私有字段**，不是静态总线。
pub struct ReflexHost {
    sessions: Mutex<HashMap<String, ReflexSession>>,
    input_sink: Arc<Mutex<Option<EventSink>>>,
    output_sink: Arc<Mutex<Option<EventSink>>>,
}

impl ReflexHost {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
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
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        match session {
            Some(session) => {
                session.stop().await;
                true
            }
            None => false,
        }
    }

    /// AOP 停机钩子：停掉所有会话并等循环退出（契约 2）
    pub(crate) async fn stop_all(&self) {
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
    /// 没有会话时静默丢弃——发信号的一方不该因为目标已退出反射而报错。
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
        if let Some(sender) = sender {
            let _ = sender.publish(event.signal).await;
        }
        Ok(())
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
