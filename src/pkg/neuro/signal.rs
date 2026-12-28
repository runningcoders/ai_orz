//! 神经信号契约：上行控制 + 下行信号
//!
//! 神经通路是**上层给协议层的一对双向通道**：上层持有 [`NeuralEndpoint`] 发控制、
//! 收信号；协议层持有 [`NeuralExecutor`](super::NeuralExecutor) 读控制、回填信号。
//! 第一阶段输入一次性随 [`NeuralControl::Start`] 下发，后续加流式输入只需扩展
//! 本枚举，通路骨架不变。

use crate::models::cortex_types::{
    ChatMessage, ModelCallOptions, ThinkResult, ToolCallRequest, ToolDescriptor,
};
use common::error::Error;
use std::sync::Arc;
use std::time::Instant;

/// 上行控制信号（上层 → 协议层）
#[derive(Debug, Clone)]
pub enum NeuralControl {
    /// 一次性下发完整请求（第一阶段唯一输入形态）
    Start {
        /// 完整多轮消息历史
        messages: Vec<ChatMessage>,
        /// 工具描述（供 function calling）
        tools: Vec<ToolDescriptor>,
        /// 本次调用参数
        options: ModelCallOptions,
    },
    /// 立即中断在飞处理；协议层应停止读流并回填 [`NeuralFailure::Cancelled`]
    ///
    /// 控制端被 drop 与发送 `Cancel` 等价，因此不再单设 `Close` 变体，
    /// 避免「正常收尾」与「取消」两种语义在协议层被混用。
    Cancel,
}

/// 下行信号分类（供路由表按类型订阅）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignalKind {
    /// 已发出下游请求
    Started,
    /// 文本 / 推理增量
    Delta,
    /// 单个工具调用参数完整闭合
    ToolCall,
    /// 正常终态
    Completed,
    /// 异常终态
    Failed,
}

impl SignalKind {
    /// 是否为终态信号（终态之后不得再有任何信号）
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// 失败分类：让上层区分「主动取消」与「模型/传输故障」
#[derive(Debug, Clone)]
pub enum NeuralFailure {
    /// 上层主动取消，不应触发失败重试 / nack 重投
    Cancelled,
    /// 空闲超时或总时长超时
    Timeout,
    /// 流未留下终止证据或被 `max_tokens` 截断
    Truncated(String),
    /// 其它协议 / 传输错误
    Error(Arc<Error>),
}

impl std::fmt::Display for NeuralFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "神经通路已取消"),
            Self::Timeout => write!(f, "神经通路超时"),
            Self::Truncated(reason) => write!(f, "神经通路流截断: {reason}"),
            Self::Error(e) => write!(f, "{}", e.msg),
        }
    }
}

/// 下行神经信号（协议层 → 上层）
#[derive(Debug, Clone)]
pub enum NeuralSignal {
    /// 已发出下游请求
    Started {
        /// 发出时刻
        at: Instant,
    },
    /// 文本与推理增量；相邻增量会被合并，不丢字
    Delta {
        /// 助手文本增量
        content: String,
        /// 推理文本增量
        reasoning_content: String,
    },
    /// 单个 tool_call 参数已完整闭合
    ToolCallReady(ToolCallRequest),
    /// 正常终态：已通过流结束校验的完整结果
    Completed(ThinkResult),
    /// 异常终态：恰好一个，与 [`Self::Completed`] 互斥
    Failed(NeuralFailure),
}

impl NeuralSignal {
    /// 信号分类（路由表按此分派）
    pub fn kind(&self) -> SignalKind {
        match self {
            Self::Started { .. } => SignalKind::Started,
            Self::Delta { .. } => SignalKind::Delta,
            Self::ToolCallReady(_) => SignalKind::ToolCall,
            Self::Completed(_) => SignalKind::Completed,
            Self::Failed(_) => SignalKind::Failed,
        }
    }

    /// 是否为终态信号
    pub fn is_terminal(&self) -> bool {
        self.kind().is_terminal()
    }

    /// 是否为可合并的展示增量（相邻合并，禁止逐条阻塞写入）
    pub fn is_droppable(&self) -> bool {
        matches!(self, Self::Delta { .. })
    }
}

#[cfg(test)]
#[path = "signal_tests.rs"]
mod tests;
