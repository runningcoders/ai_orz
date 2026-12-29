//! 反射 AOP 桥：两个 topic 各有一个明确的生产者。
//!
//! - `agent.reflex.input`：`ReflexInputProducer` 独占，外部信号源统一走
//!   `ReflexHost::publish_input`，不允许各处直接 `aop::publish` 同一 topic；
//!   同一实例兼作 Sync 消费者，按 `agent_id` 把信号路由进 session channel。
//! - `agent.reflex.output`：`ReflexOutputProducer` 独占，把 tick executor 的
//!   响应事件交给 AOP；`focus_live_consumer` 订阅后转 SSE。

use std::sync::Arc;

use async_trait::async_trait;
use common::enums::EventTopic;
use common::error::Result;

use crate::pkg::RequestContext;
use crate::pkg::aop::{ConsumeMode, Consumer, EventSink, Producer, Subscription};
use crate::service::domain::runtime::soma_business::ReflexHost;

/// 输入网关：唯一有权发布 `agent.reflex.input` 的生产者 + 路由消费者
pub struct ReflexInputProducer {
    host: Arc<ReflexHost>,
}

impl ReflexInputProducer {
    pub fn new(host: Arc<ReflexHost>) -> Self {
        Self { host }
    }
}

#[async_trait]
impl Producer for ReflexInputProducer {
    fn name(&self) -> &str {
        "reflex_input_gateway"
    }

    fn topic(&self) -> EventTopic {
        EventTopic::AgentReflexInput
    }

    async fn start(&self, sink: EventSink) -> Result<()> {
        self.host.bind_input_sink(sink);
        Ok(())
    }
}

#[async_trait]
impl Consumer for ReflexInputProducer {
    fn name(&self) -> &str {
        "reflex_input_router"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![Subscription::new(EventTopic::AgentReflexInput)]
    }

    /// Sync：只是查表 + 一次 channel send，入队只会给快通道增加一拍延迟
    fn consume_mode(&self) -> ConsumeMode {
        ConsumeMode::Sync
    }

    async fn on_event(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        self.host.route_input(ctx, event).await
    }
}

/// 输出生产者：持有 output topic 的 `EventSink`，停机时等所有 session 退出
pub struct ReflexOutputProducer {
    host: Arc<ReflexHost>,
}

impl ReflexOutputProducer {
    pub fn new(host: Arc<ReflexHost>) -> Self {
        Self { host }
    }
}

#[async_trait]
impl Producer for ReflexOutputProducer {
    fn name(&self) -> &str {
        "reflex_output"
    }

    fn topic(&self) -> EventTopic {
        EventTopic::AgentReflexOutput
    }

    async fn start(&self, sink: EventSink) -> Result<()> {
        self.host.bind_output_sink(sink);
        self.host.start_supervisor();
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        // 先停监督者并置屏障，再停会话；否则监督者可能在停机窗口把 session 拉回来。
        self.host.stop_supervisor().await;
        self.host.stop_all().await;
        Ok(())
    }
}
