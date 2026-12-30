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
use std::time::{Duration, Instant};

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

    /// 稳定文案（超时现场 / 日志用，不随 Debug 格式漂移）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "Started",
            Self::Delta => "Delta",
            Self::ToolCall => "ToolCall",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }
}

/// 超时判定的来源：空闲判定收归协议层单点后，中枢侧不再构造 `Center`
/// （保留该变体，让历史现场与「来源不明」在日志里可区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutSource {
    /// 协议层空闲看门狗（SSE 相邻 chunk 间隔，`consume_think_stream_with`）——现唯一生效的判定点
    Protocol,
    /// 中枢侧（已废弃：中枢不再自设 idle，不再构造）
    Center,
}

impl TimeoutSource {
    /// 稳定文案（日志 / 用户可见 Display 用）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Protocol => "协议层",
            Self::Center => "中枢侧",
        }
    }
}

impl std::fmt::Display for TimeoutSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 超时现场：让「神经通路超时」可追查（实际空闲多久 / 最后信号 / 来源 / provider / model）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeoutInfo {
    /// 实际空闲时长（协议层实测：从最后一次收到数据到判定超时）
    pub idle: Duration,
    /// 判定来源
    pub source: TimeoutSource,
    /// 最后一条已发出的非终态信号（无则 `None`）
    pub last_signal: Option<SignalKind>,
    /// 模型提供商 id（未知则 `None`）
    pub provider_id: Option<String>,
    /// 模型名（未知则 `None`）
    pub model: Option<String>,
}

impl std::fmt::Display for TimeoutInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "来源：{}，空闲 {}ms，最后信号：{}，provider={}，model={}",
            self.source.as_str(),
            self.idle.as_millis(),
            self.last_signal.map(SignalKind::as_str).unwrap_or("无"),
            self.provider_id.as_deref().unwrap_or("未知"),
            self.model.as_deref().unwrap_or("未知"),
        )
    }
}

/// 失败分类：让上层区分「主动取消」与「模型/传输故障」
#[derive(Debug, Clone)]
pub enum NeuralFailure {
    /// 上层主动取消，不应触发失败重试 / nack 重投
    Cancelled,
    /// 空闲超时（带现场：实际空闲时长 / 最后信号 / 来源 / provider / model）
    Timeout(TimeoutInfo),
    /// 流未留下终止证据或被 `max_tokens` 截断
    Truncated(String),
    /// 其它协议 / 传输错误
    Error(Arc<Error>),
}

impl std::fmt::Display for NeuralFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "神经通路已取消"),
            // 用户可见文案保持「神经通路超时」关键词，后面带现场（来源/空闲/最后信号/provider/model）
            Self::Timeout(info) => write!(f, "神经通路超时（{info}）"),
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
