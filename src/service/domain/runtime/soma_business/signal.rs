//! 业务信号契约（Soma 业务层）
//!
//! 信号只表达「发生了什么」的业务事实，不携带执行指令；框架只按
//! [`SomaSignal`] 的最小契约读取去向 / 投递策略 / 关联 id 与失败回执形态，
//! 其余字段由业务组件自行解释。

use crate::models::message::Message;
use crate::models::produced_resource::ProducedResource;
use crate::pkg::RequestContext;
use crate::pkg::reflex::signal::SensorSignal;
use crate::service::domain::runtime::soma::{Delivery, Destination, SomaSignal};
use common::enums::{CallerType, MessageRole};
use serde_json::Value;
use std::sync::Arc;

/// 有机体信号：外部输入与内部器官之间的全部业务事实
#[derive(Debug, Clone)]
pub enum OrganismSignal {
    /// 外部消息到达（消息已持久化，正文以 messages 表为事实源）
    ///
    /// 投递策略为 [`Delivery::Latest`]：Agent 思考期间连续来消息时保留最新触发，
    /// 会话应按需从消息存储对账，因此覆盖旧信号不丢数据。
    ///
    /// `ctx` 非空时作为本次 Run 的上下文（消费层已按消息还原 / 补齐组织、归属用户
    /// 与模型信息）；为空时由 [`message_run_context`] 从消息字段构造。
    Message {
        message: Arc<Message>,
        ctx: Option<Arc<RequestContext>>,
    },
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
        /// 本次工具执行产出的附件 / 产物（非产出型工具为空）
        ///
        /// 由 `RuntimeToolPort` 在成功返回时用 `collect_produced` 解析；
        /// 会话累积后随 `OrganismAction::Reply` 交给投递侧做 final 正文查漏补缺。
        produced: Vec<ProducedResource>,
    },
    /// 沉睡沉淀请求（→ `Lane::Settle`；结果经请求内完成句柄回传）
    Settle {
        request: Arc<super::settle::SettleRequest>,
    },
    /// 反射旁路大脑请求（→ `Lane::ReflexBrain`；Final 正文经完成句柄回传）
    ReflexGuidance {
        request: Arc<super::reflex_brain::ReflexGuidanceRequest>,
    },
}

impl OrganismSignal {
    /// 外部消息信号
    pub fn message(message: impl Into<Arc<Message>>) -> Self {
        Self::Message {
            message: message.into(),
            ctx: None,
        }
    }

    /// 带运行上下文的外部消息信号（消费层已按消息补齐组织 / 归属用户 / 模型信息）
    pub fn message_with_context(message: impl Into<Arc<Message>>, ctx: RequestContext) -> Self {
        Self::Message {
            message: message.into(),
            ctx: Some(Arc::new(ctx)),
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

    /// 工具结果信号（非产出型工具 / 失败结果无产出）
    pub fn tool_result(
        call_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::ToolResult {
            call_id: call_id.into(),
            content: content.into(),
            is_error,
            produced: Vec::new(),
        }
    }

    /// 带产出的工具结果信号（`RuntimeToolPort` 成功返回时用）
    pub fn tool_result_with_produced(
        call_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
        produced: Vec<ProducedResource>,
    ) -> Self {
        Self::ToolResult {
            call_id: call_id.into(),
            content: content.into(),
            is_error,
            produced,
        }
    }

    /// 工具调用 / 回执等机制信号之外，新增通路信号统一 Auto 路由
    pub fn is_business_request(&self) -> bool {
        matches!(
            self,
            Self::Message { .. } | Self::Settle { .. } | Self::ReflexGuidance { .. }
        )
    }
}

impl SomaSignal for OrganismSignal {
    fn destination(&self) -> Destination {
        match self {
            Self::Message { .. }
            | Self::ReflexFrame { .. }
            | Self::Settle { .. }
            | Self::ReflexGuidance { .. } => Destination::Auto,
            Self::ToolCall { .. } => Destination::Tool,
            Self::ToolResult { .. } => Destination::Reply,
        }
    }

    fn delivery(&self) -> Delivery {
        match self {
            Self::Message { .. } | Self::ReflexFrame { .. } => Delivery::Latest,
            Self::ToolCall { .. }
            | Self::ToolResult { .. }
            | Self::Settle { .. }
            | Self::ReflexGuidance { .. } => Delivery::Lossless,
        }
    }

    fn correlation(&self) -> Option<&str> {
        match self {
            Self::ToolCall { call_id, .. } | Self::ToolResult { call_id, .. } => {
                Some(call_id.as_str())
            }
            Self::Message { .. }
            | Self::ReflexFrame { .. }
            | Self::Settle { .. }
            | Self::ReflexGuidance { .. } => None,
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

    fn run_context(&self, base: &RequestContext) -> RequestContext {
        match self {
            Self::Message { ctx: Some(ctx), .. } => (**ctx).clone(),
            Self::Message {
                message, ctx: None, ..
            } => message_run_context(base, message),
            Self::Settle { request } => request.ctx.clone(),
            _ => base.clone(),
        }
    }
}

/// 从消息还原该轮 Run 的执行上下文（同步字段，与旧 `rebuild_context` 同口径）
///
/// 组织 / 调用方角色 / 归属用户 / 项目 / 任务 / Agent / 消息链锚点都在这里一次性
/// 绑定到 Run 上，保证会话、工具与轨迹看到同一份上下文；需要查库补齐的画像组织
/// 与任务归属回落在回合上下文解析时完成。
pub(crate) fn message_run_context(base: &RequestContext, message: &Message) -> RequestContext {
    let mut builder = base.to_builder().reset_run_scope();
    if let Some(org_id) = &message.po.organization_id {
        builder = builder.organization_id(org_id.clone());
    }
    let from_role = message.from_role();
    builder = builder.caller_type(match from_role {
        MessageRole::User => CallerType::User,
        MessageRole::Agent => CallerType::Agent,
        MessageRole::System => CallerType::System,
    });
    if let Some(user_id) =
        crate::service::domain::runtime::soma_business::turn_context::resolve_owner_user_id(message)
    {
        builder = builder.user_id(user_id);
    }
    if let Some(project_id) = &message.po.project_id {
        builder = builder.project_id(project_id.clone());
    }
    if let Some(task_id) = &message.po.task_id {
        builder = builder.task_id(task_id.clone());
    }
    builder = builder.agent_id(message.po.to_id.clone());
    builder = builder.trigger_message_id(message.po.id.clone());
    builder.build()
}

/// 轨迹写穿用序列化：只记录可观测字段（消息正文 / 上下文不入轨迹，控制体积与隐私面）
impl serde::Serialize for OrganismSignal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = match self {
            Self::Message { message, .. } => serde_json::json!({
                "type": "message",
                "message_id": message.po.id,
                "from_role": format!("{:?}", message.from_role()),
                "from_id": message.po.from_id,
                "project_id": message.po.project_id,
                "task_id": message.po.task_id,
            }),
            Self::ReflexFrame { signals } => serde_json::json!({
                "type": "reflex_frame",
                "count": signals.len(),
            }),
            Self::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => serde_json::json!({
                "type": "tool_call",
                "call_id": call_id,
                "tool_name": tool_name,
                "arguments": arguments,
            }),
            Self::ToolResult {
                call_id,
                content,
                is_error,
                ..
            } => serde_json::json!({
                "type": "tool_result",
                "call_id": call_id,
                "content": content,
                "is_error": is_error,
            }),
            Self::Settle { request } => serde_json::json!({
                "type": "settle",
                "settle_limit": request.settle_limit,
            }),
            Self::ReflexGuidance { .. } => serde_json::json!({
                "type": "reflex_guidance",
            }),
        };
        value.serialize(serializer)
    }
}
