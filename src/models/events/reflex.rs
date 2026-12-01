//! 反射快通道的 AOP 事件：输入 / 输出两条独立主题。
//!
//! ⚠️ 输入事件只把 `SensorSignal` 交给进程内 ReflexHost 路由到会话的有界 channel，
//! 高频屏幕帧的**原始 body 不进 AOP 持久化链路**；输出事件才是给订阅者的响应面。

use crate::pkg::aop::Event;
use crate::pkg::reflex::SensorSignal;
use common::constants::utils::current_timestamp_ms;
use common::enums::EventTopic;
use common::id::TimeId;
use serde::{Deserialize, Serialize};

/// 发给某个 Agent 的反射输入（网关 → ReflexHost → session channel）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflexInputEvent {
    pub event_id: String,
    pub agent_id: String,
    pub signal: SensorSignal,
    pub created_at: i64,
}

impl ReflexInputEvent {
    pub fn new(agent_id: impl Into<String>, signal: SensorSignal) -> Self {
        Self {
            event_id: TimeId::generate().to_string(),
            agent_id: agent_id.into(),
            signal,
            created_at: current_timestamp_ms(),
        }
    }
}

impl Event for ReflexInputEvent {
    fn kind(&self) -> EventTopic {
        EventTopic::AgentReflexInput
    }

    fn id(&self) -> &str {
        &self.event_id
    }

    fn order_key(&self) -> &str {
        &self.agent_id
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }
}

/// 反射输出（ReflexHost → AOP → focus_live SSE）
///
/// `output_kind` 是开放字符串：首期只有通道自检 `signal_observed`，
/// 下一期由规则集裁决填 `action` / `action_key`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflexOutputEvent {
    pub event_id: String,
    pub agent_id: String,
    pub output_kind: String,
    pub action_key: Option<String>,
    /// 输出的最小载荷（不复制整帧原始 body，避免 SSE 出口流量放大）
    pub payload: serde_json::Value,
    pub created_at: i64,
}

impl ReflexOutputEvent {
    pub fn new(
        agent_id: impl Into<String>,
        output_kind: impl Into<String>,
        action_key: Option<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            event_id: TimeId::generate().to_string(),
            agent_id: agent_id.into(),
            output_kind: output_kind.into(),
            action_key,
            payload,
            created_at: current_timestamp_ms(),
        }
    }

    /// 通道自检事件：证明输入信号已经送达 tick，不代表任何业务裁决。
    pub fn observed(agent_id: &str, signal: &SensorSignal) -> Self {
        Self::new(
            agent_id,
            "signal_observed",
            None,
            serde_json::json!({
                "source": signal.source,
                "kind": signal.kind,
                "at_ms": signal.at_ms,
            }),
        )
    }
}

impl Event for ReflexOutputEvent {
    fn kind(&self) -> EventTopic {
        EventTopic::AgentReflexOutput
    }

    fn id(&self) -> &str {
        &self.event_id
    }

    fn order_key(&self) -> &str {
        &self.agent_id
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }
}
