//! Soma 业务组件（器官实现与业务规则）
//!
//! 与框架 `soma` 的分工：
//! - `soma` 只提供机制（信号通路、收件箱、调度、观察者），不认识业务 schema；
//! - 本模块定义业务信号 [`OrganismSignal`]、路由规则 [`OrganismRouter`] 与具体
//!   器官实现（消息输入 [`MessageSensor`] 等），后续 Think / Reflex 会话、工具
//!   端口、效应器、AOP 投影与装配器都在这里落地。
//!
//! 组件之间不互相持有引用：传感器只产出信号，会话只读写收件箱与 emit 输出，
//! 全部经中枢寻址与调度。

pub mod message_sensor;
pub mod router;
pub mod signal;

pub use message_sensor::{
    DEFAULT_MESSAGE_INGRESS_CAPACITY, MessageIngress, MessagePuller, MessageSensor,
};
pub use router::OrganismRouter;
pub use signal::OrganismSignal;

#[cfg(test)]
#[path = "business_tests.rs"]
mod tests;
