//! 业务信号契约（Soma 业务层）
//!
//! 信号只表达「发生了什么」的业务事实，不携带执行指令；框架只按
//! [`SomaSignal`] 的最小契约读取去向 / 投递策略 / 关联 id 与失败回执形态，
//! 其余字段由业务组件自行解释。

use crate::models::message::Message;
use crate::pkg::reflex::signal::SensorSignal;
use crate::service::domain::runtime::soma::{Delivery, Destination, SomaSignal};
use serde_json::Value;
use std::sync::Arc;

/// 有机体信号：外部输入与内部器官之间的全部业务事实
#[derive(Debug, Clone)]
pub enum OrganismSignal {
    /// 外部消息到达（消息已持久化，正文以 messages 表为事实源）
    ///
    /// 投递策略为 [`Delivery::Latest`]：Agent 思考期间连续来消息时保留最新触发，
    /// 会话应按需从消息存储对账，因此覆盖旧信号不丢数据。
    Message { message: Arc<Message> },
    /// 反射帧批（帧传感器 → 小脑；高频流，可覆盖旧批）
    ReflexFrame { signals: Vec<SensorSignal> },
    /// 大脑发起的工具调用（→ [`ToolPort`](crate::service::domain::runtime::soma::ToolPort)）
    ToolCall {
        call_id: String,
        tool_name: String,
        arguments: Value,
    },
    /// 工具执行结果（→ 发起会话收件箱；中枢强制无损回投）
    ToolResult {
        call_id: String,
        content: String,
        is_error: bool,
    },
}

impl OrganismSignal {
    /// 外部消息信号
    pub fn message(message: impl Into<Arc<Message>>) -> Self {
        Self::Message {
            message: message.into(),
        }
    }

    /// 反射帧批信号
    pub fn reflex_frame(signals: Vec<SensorSignal>) -> Self {
        Self::ReflexFrame { signals }
    }

    /// 工具调用信号
    pub fn tool_call(
        call_id: impl Into<String>,
        tool_name: impl Into<String>,
        arguments: Value,
    ) -> Self {
        Self::ToolCall {
            call_id: call_id.into(),
            tool_name: tool_name.into(),
            arguments,
        }
    }

    /// 工具结果信号
    pub fn tool_result(
        call_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::ToolResult {
            call_id: call_id.into(),
            content: content.into(),
            is_error,
        }
    }
}

impl SomaSignal for OrganismSignal {
    fn destination(&self) -> Destination {
        match self {
            Self::Message { .. } | Self::ReflexFrame { .. } => Destination::Auto,
            Self::ToolCall { .. } => Destination::Tool,
            Self::ToolResult { .. } => Destination::Reply,
        }
    }

    fn delivery(&self) -> Delivery {
        match self {
            Self::Message { .. } | Self::ReflexFrame { .. } => Delivery::Latest,
            Self::ToolCall { .. } | Self::ToolResult { .. } => Delivery::Lossless,
        }
    }

    fn correlation(&self) -> Option<&str> {
        match self {
            Self::ToolCall { call_id, .. } | Self::ToolResult { call_id, .. } => {
                Some(call_id.as_str())
            }
            Self::Message { .. } | Self::ReflexFrame { .. } => None,
        }
    }

    fn tool_failure(&self, reason: &str) -> Option<Self> {
        match self {
            Self::ToolCall { call_id, .. } => Some(Self::tool_result(
                call_id.clone(),
                format!("Error: {reason}"),
                true,
            )),
            _ => None,
        }
    }
}
