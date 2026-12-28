//! 答复效应器：归一化 → NO_REPLY 哨兵过滤 → 交给投递端口
//!
//! 判定只看 Final 正文（`Reply` 动作），不反查本轮是否调用过发送工具；投递路由
//! （对等回复 / 用户回复 / 知会收口 / 小脑判定等）由 [`ReplySender`] 实现承载，
//! 本效应器只守「空正文不回、哨兵不回」两条协议底线。

use crate::models::message::Message;
use crate::service::domain::runtime::soma::{Effector, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismAction;
use async_trait::async_trait;
use common::constants::reply::is_no_reply_sentinel;
use common::error::Result;
use std::sync::Arc;

/// 答复投递端口（业务实现：按来源角色 / 协作压力 / 会话绑定选择落库通道）
#[async_trait]
pub trait ReplySender: Send + Sync + 'static {
    /// 把答复 `content` 投递给触发消息 `to` 的来源方
    async fn send(&self, run: &SomaRun, to: &Message, content: &str) -> Result<()>;
}

/// 答复效应器
pub struct ReplyEffector {
    sender: Arc<dyn ReplySender>,
}

impl ReplyEffector {
    /// 绑定答复投递端口
    pub fn new(sender: Arc<dyn ReplySender>) -> Self {
        Self { sender }
    }
}

#[async_trait]
impl Effector<OrganismAction> for ReplyEffector {
    fn name(&self) -> &str {
        "reply-effector"
    }

    fn supports(&self, action: &OrganismAction) -> bool {
        matches!(action, OrganismAction::Reply { .. })
    }

    async fn execute(&self, run: &SomaRun, action: OrganismAction) -> Result<()> {
        let OrganismAction::Reply { to, content } = action else {
            return Ok(());
        };
        let content = content.trim();
        if content.is_empty() {
            return Ok(());
        }
        if is_no_reply_sentinel(content) {
            crate::log_info!(
                &run.ctx,
                "soma.reply",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                message_id = %to.id(),
                "Final 命中 NO_REPLY 哨兵，放弃回复"
            );
            return Ok(());
        }
        self.sender.send(run, &to, content).await
    }
}

#[cfg(test)]
#[path = "reply_tests.rs"]
mod tests;
