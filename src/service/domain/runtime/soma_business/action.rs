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
    /// 思考流式增量（展示投影用，效应器可合并 / 节流后推送）
    ThinkDelta {
        /// 助手正文增量
        content: String,
        /// 推理内容增量
        reasoning: String,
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
