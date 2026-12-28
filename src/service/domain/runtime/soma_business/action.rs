//! 有机体动作（会话产出的外部副作用）
//!
//! 动作由通路会话 `emit_action` 产出，中枢按注册顺序交给匹配的 [`Effector`] 落地；
//! 动作只描述「要对外发生什么」，怎么投递（消息路由 / 展示投影 / 渠道适配）属于
//! 效应器的业务实现。
//!
//! [`Effector`]: crate::service::domain::runtime::soma::Effector

use crate::models::message::Message;
use std::sync::Arc;

/// 有机体动作
#[derive(Debug, Clone)]
pub enum OrganismAction {
    /// 思考流式增量（实时展示扩展点，效应器可合并 / 节流）
    ThinkDelta {
        /// 助手正文增量
        content: String,
        /// 推理内容增量
        reasoning: String,
    },
    /// 一轮模型调用完成（轮次级投影：推理摘要 + 助手输出）
    ThinkRound {
        /// 本 Run 内 0 基轮次
        round: usize,
        /// 本轮推理内容（流式增量按序拼接）
        reasoning: String,
        /// 本轮助手输出（工具调用轮的助手说明或最终答复）
        content: String,
        /// 本轮实际下发的思考强度（0–100）；`None` = 未下发
        thinking_intensity: Option<u8>,
    },
    /// 最终答复：回答触发本轮思考的这条消息
    ///
    /// 携带触发消息本体，由效应器按业务规则决定投递对象（对等回复 / 用户回复 /
    /// 哨兵放弃等），会话不承担消息路由策略。
    Reply {
        /// 触发本轮思考的消息（答复对象与线程上下文）
        to: Arc<Message>,
        /// 最终答复正文
        content: String,
    },
}
