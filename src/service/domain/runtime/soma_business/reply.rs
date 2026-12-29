//! 答复效应器：归一化 → NO_REPLY 哨兵过滤 → 交给投递端口 → 收尾钩子
//!
//! 判定只看 Final 正文（`Reply` 动作），不反查本轮是否调用过发送工具；投递路由
//! （对等回复 / 用户回复 / 知会收口 / 小脑判定等）由 [`ReplySender`] 实现承载，
//! 本效应器只守「空正文不回、哨兵不回」两条协议底线：被抑制的答复不投递，
//! 但仍走 `after_reply` 收尾（例如 A2A 项目无在途任务即完成）。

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
    ///
    /// `produced` 是本轮工具产出的附件 / 产物（final 正文漏写引用时由实现方
    /// 在**路由判定之后**查漏补缺——放在实现方是因为路由判定要看未回填的正文）。
    async fn send(
        &self,
        run: &SomaRun,
        to: &Message,
        content: &str,
        produced: &[crate::models::produced_resource::ProducedResource],
    ) -> Result<()>;

    /// 本轮答复处理完毕后的收尾钩子（空正文 / 哨兵被抑制时也会调用）
    ///
    /// 与「是否真的发出了回复」无关：例如 A2A 项目的一轮问答在空正文或
    /// NO_REPLY 时同样应按「无在途任务即完成」收口。默认无操作。
    async fn after_reply(&self, _run: &SomaRun, _to: &Message) -> Result<()> {
        Ok(())
    }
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
        let OrganismAction::Reply {
            to,
            content,
            produced,
        } = action
        else {
            return Ok(());
        };
        let content = content.trim();
        if content.is_empty() {
            return self.sender.after_reply(run, &to).await;
        }
        if is_no_reply_sentinel(content) {
            // 对齐旧链路：哨兵命中同样属于静态路由判定命中，仍然发布留痕事件
            let (_, event) =
                crate::consumer::message_route_policy::judge_static_reply_route_with_event(
                    crate::consumer::message_route_policy::RouteInput {
                        from_role: to.from_role(),
                        from_id: &to.po.from_id,
                        agent_id: &run.agent_id,
                        message_type: to.message_type(),
                        raw_output: content,
                    },
                );
            crate::pkg::aop::publish(&run.ctx, event).await;
            crate::log_info!(
                &run.ctx,
                "soma.reply",
                agent_id = %run.agent_id,
                run_id = %run.run_id,
                message_id = %to.id(),
                "Final 命中 NO_REPLY 哨兵，放弃回复"
            );
            return self.sender.after_reply(run, &to).await;
        }
        let send_result = self.sender.send(run, &to, content, &produced).await;
        let settle_result = self.sender.after_reply(run, &to).await;
        send_result.and(settle_result)
    }
}

#[cfg(test)]
#[path = "reply_tests.rs"]
mod tests;
