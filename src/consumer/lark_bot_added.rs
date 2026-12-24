//! 飞书机器人进群事件消费者
//!
//! 订阅 `lark.bot.added` 事件（DAO 侧飞书 WS 长连接 adapter 收到
//! `im.chat.member.bot.added_v1` 后发布）：机器人被拉进群即落一条群会话记录
//! （`message_channel_conversations`，`chat_type = "group"`），之后该群可被绑定到项目。
//!
//! 入群事件不是消息语义：**不走** `adapt_inbound` / 入站过滤 / 群触发门禁链。
//!
//! **Async 模式**：DAO 读循环里只 publish（入队即返回），渠道查找 / 落库都在
//! AOP worker 线程执行，慢业务不阻塞 WS 收帧。

use async_trait::async_trait;
use common::error::{Error, Result};

use crate::models::events::LarkBotAddedInboundEvent;
use crate::pkg::RequestContext;
use crate::pkg::aop::{ConsumeMode, Consumer, Subscription};
use common::enums::EventTopic;

#[derive(Default)]
pub struct LarkBotAddedConsumer;

impl LarkBotAddedConsumer {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Consumer for LarkBotAddedConsumer {
    fn name(&self) -> &str {
        "lark_bot_added"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        // ⚠️ 不 `.notify_producer()`：该 topic 没有 Producer，声明了会在
        // `start_all` 的 ensure_producers_for_notifying_consumers 处启动失败。
        vec![Subscription::new(EventTopic::LarkBotAdded)]
    }

    fn consume_mode(&self) -> ConsumeMode {
        // 读循环里不能做业务：渠道查找 + 落库都可能耗 DB
        ConsumeMode::Async
    }

    async fn on_event(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        let event: LarkBotAddedInboundEvent = serde_json::from_value(event).map_err(|e| {
            Error::internal(format!(
                "failed to deserialize LarkBotAddedInboundEvent: {}",
                e
            ))
        })?;
        let app_id = event.app_id.clone();
        let tenant_key = event.event.header.tenant_key.clone();
        let event_id = event.event.header.event_id.clone();
        let chat_id = event.event.event.chat_id.trim().to_string();
        if chat_id.is_empty() {
            // 缺 chat_id：跳过并 ACK（不让服务端 3s 重推刷屏）
            log_warn!(
                "lark bot added event without chat_id (skipped): app_id={} event_id={}",
                app_id,
                event_id
            );
            return Ok(());
        }

        match crate::service::dal::lark::dal()
            .bind_bot_added_conversation(ctx, &app_id, &tenant_key, &chat_id)
            .await
        {
            Ok(true) => {
                log_info!(
                    "lark bot added conversation bound: app_id={} chat_id={} event_id={}",
                    app_id,
                    chat_id,
                    event_id
                );
            }
            Ok(false) => {
                log_info!(
                    "lark bot added conversation skipped (no channel or already bound): app_id={} chat_id={} event_id={}",
                    app_id,
                    chat_id,
                    event_id
                );
            }
            Err(e) => {
                log_error!(
                    "lark bot added conversation bind failed: app_id={} chat_id={} event_id={} err={}",
                    app_id,
                    chat_id,
                    event_id,
                    e
                );
                return Err(e);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 订阅契约：恰好订阅 lark.bot.added、Async 模式，且**不**声明 notify_producer
    /// （该 topic 没有 Producer，声明了会让 `start_all` 的前置校验启动失败）
    #[test]
    fn subscribes_lark_bot_added_without_notify_producer() {
        let consumer = LarkBotAddedConsumer::new();
        assert_eq!(consumer.name(), "lark_bot_added");
        let subs = consumer.subscriptions();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].kind, EventTopic::LarkBotAdded);
        assert!(!subs[0].notify_producer);
        assert!(matches!(consumer.consume_mode(), ConsumeMode::Async));
    }
}
