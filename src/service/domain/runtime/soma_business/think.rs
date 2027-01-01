//! 慢通路思考契约：大脑流式调用（[`ThinkBrain`]）与上下文装配（[`ThinkContext`]）
//!
//! 会话（[`ThinkProcessor`](super::think_session::ThinkProcessor)）只做状态机：
//! 从收件箱收 `Message` / `ToolResult`，调大脑拿 `ThinkResult`，把工具调用经中枢
//! 派发出去，等结果回来再进入下一轮。上下文怎么拼、模型怎么流式调用，分别由这两个
//! 端口注入；工具怎么执行由中枢的 [`ToolPort`] 负责。
//!
//! [`ToolPort`]: crate::service::domain::runtime::soma::ToolPort

use crate::models::cortex_types::{
    ChatMessage, ModelCallOptions, ThinkResult, ToolCallRequest, ToolDescriptor,
};
use crate::models::message::Message;
use crate::service::domain::runtime::soma::{CancelToken, SomaRun};
use async_trait::async_trait;
use common::error::Result;
use std::fmt;

/// 一次模型调用的输入（完整对话历史 + 工具清单 + 调用参数）
#[derive(Debug, Clone)]
pub struct ThinkRequest {
    /// 完整多轮对话历史（system → user → assistant(tool_calls) → tool ...）
    pub messages: Vec<ChatMessage>,
    /// 本轮注入模型的工具描述符
    pub tools: Vec<ToolDescriptor>,
    /// 模型调用参数（思考强度等）
    pub options: ModelCallOptions,
}

/// 思考流式增量（文本 / 推理）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThinkDelta {
    /// 助手正文增量
    pub content: String,
    /// 推理内容增量
    pub reasoning: String,
}

/// 大脑一次调用失败的分类（业务视角，不暴露具体协议错误类型）
///
/// 三个变体表达「能不能在同一轮内重试」这一条分类位：
/// - [`Self::Transient`]：传输层断流 / 空闲超时等瞬时故障，**可重试**（同上轮同请求）；
/// - [`Self::Failed`]：鉴权 / 400 / 内容过滤 / 流截断 / 限流等，**不可在本层重试**
///   （限流与 5xx 由既有 consumer nack / AOP 重投通道处理，不叠第二层）；
/// - [`Self::Cancelled`]：主动取消，语义不变（不重试、不进 abort 存档）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThinkError {
    /// 本次 Run 被取消 / 神经通路已取消
    Cancelled,
    /// 模型 / 传输 / 超时 / 截断等失败（附可读原因）
    Failed(String),
    /// 可重试的瞬时失败（传输层断连 / 空闲超时；附可读原因）
    Transient(String),
}

impl ThinkError {
    /// 是否属于「瞬时故障、可在同一轮内重试」的分类
    ///
    /// 分类位在类型层（载体是本枚举），**不靠字符串嗅探**。
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Transient(_))
    }
}

impl fmt::Display for ThinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("思考已取消"),
            Self::Failed(reason) | Self::Transient(reason) => f.write_str(reason),
        }
    }
}

/// 思考流式事件：正文/推理增量，或某个工具调用参数已闭合（就绪即派）
///
/// `ToolCallReady` 是「提前派发」的输入：chat_completions 协议层在
/// tool_call arguments 能解析成 JSON 时就发出 `NeuralSignal::ToolCallReady`，
/// 大脑端口把它原样转成本事件交给轮次内核，不必等整轮模型调用返回。
/// 没有就绪事件的通道（只发终态 / 增量）行为不变。
#[derive(Debug, Clone)]
pub enum ThinkStreamEvent {
    /// 正文 / 推理增量
    Delta(ThinkDelta),
    /// 单个工具调用参数已完整闭合（就绪）
    ToolCallReady(ToolCallRequest),
}

/// 大脑端口：发起一次流式思考并把本轮跑完
///
/// 实现负责驱动模型协议（流式增量与工具就绪经 `on_event` 实时回调），返回本轮终态
/// （最终回答或工具调用请求）；取消由 `cancel` 触发，应尽快中断在飞请求并
/// 返回 [`ThinkError::Cancelled`]。
#[async_trait]
pub trait ThinkBrain: Send + Sync + 'static {
    /// 发起一次模型调用
    async fn stream(
        &self,
        run: &SomaRun,
        request: ThinkRequest,
        on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError>;
}

/// 上下文压缩后重建首轮对话所需的注入材料
///
/// 会话在溢出压缩取得摘要后重新调用 [`ThinkContext::open`]，把「上一轮工作压缩
/// 结果」与「更早记忆参考」注入新对话；两者都由框架/记忆端口产出，业务上下文
/// 端口只负责按既有提示词基础设施渲染。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactedTurn {
    /// 压缩摘要（【上一轮工作压缩结果】）
    pub summary: String,
    /// 更早的短期记忆摘要（【更早记忆】参考块）
    pub past_memories: Vec<String>,
}

/// 思考上下文端口：把业务输入归一化为模型可用的对话（由装配器按 Agent 绑定）
#[async_trait]
pub trait ThinkContext: Send + Sync + 'static {
    /// 本次 Run 注入模型的工具清单
    fn tools(&self) -> Vec<ToolDescriptor>;

    /// 为一次唤醒装配首轮对话（系统提示 + 历史 + 触发消息）
    ///
    /// `compacted` 仅在上下文溢出压缩后重建对话时传入；首次唤醒为 `None`。
    async fn open(
        &self,
        run: &SomaRun,
        message: &Message,
        compacted: Option<&CompactedTurn>,
    ) -> Result<Vec<ChatMessage>>;

    /// 运行中追加的新消息 → 对话项（同一次 Run 内的补充输入）
    ///
    /// 带附件的补充消息需要解析视觉输入（图片内联为 `UserMultimodal`）时由实现方
    /// 负责：`RuntimeThinkContext` 走 `resolve_injected_images`（与首轮装配同源：
    /// 单图 ≤10MB / 单条 ≤4 张 / mime 白名单，超限降级为文本资源行）。
    async fn render(&self, run: &SomaRun, message: &Message) -> ChatMessage;
}
