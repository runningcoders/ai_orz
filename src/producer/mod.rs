pub mod a2a_polling;
pub mod cron_dispatch_queue;
pub mod cron_trigger;
pub mod inbound_filter;
pub mod message_channel;
pub mod reflex;

use crate::pkg::aop;
use common::error::Result;
use std::sync::Arc;

pub async fn init() -> Result<()> {
    sys_info!("registering business producers to AOP event center...");

    // 同一实例双身份：既是 `cron.trigger` 的生产者，也是 `schedule.changed` 的消费者。
    // 派发队列是这个类型的私有字段，consumer 入队与 producer 出队共享同一份状态。
    let cron = Arc::new(cron_trigger::CronTriggerProducer::new());
    aop::registry().register_producer(cron.clone())?;
    aop::registry().register_consumer(cron)?;

    aop::registry().register_producer(Arc::new(a2a_polling::A2aPollingProducer::new()))?;

    // 反射快通道：input 网关（同时是路由消费者）+ output 生产者。
    // 同一 input Arc 双身份，与 cron producer 的同构范式一致。
    let reflex_host = crate::service::domain::runtime::soma_business::ReflexHost::global();
    let reflex_input = Arc::new(reflex::ReflexInputProducer::new(Arc::clone(&reflex_host)));
    aop::registry().register_producer(reflex_input.clone())?;
    aop::registry().register_consumer(reflex_input)?;
    aop::registry().register_producer(Arc::new(reflex::ReflexOutputProducer::new(reflex_host)))?;

    sys_info!("all business producers registered");

    sys_info!("starting message channel producers...");
    message_channel::init().await?;

    Ok(())
}
