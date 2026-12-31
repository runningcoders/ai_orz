//! 反射通路（快通路）的 Soma 组件：策略执行的神经中枢落点
//!
//! - [`host`]：反射宿主（生命周期 / AOP 网关 / 端口注入 / 监督者）；
//! - [`processor`]：`Lane::Reflex` 处理器与常驻会话（批帧 → 策略脑 → 输出动作）；
//! - [`sensor`]：帧传感器（按节拍拉取状态 → 中枢信号）；
//! - [`effector`]：输出效应器（`ReflexOutput` 动作 → AOP 输出主题）；
//! - [`state`]：宿主与中枢组件共享的端口句柄与 Agent 级运行态。
//!
//! 组件之间不互相持有引用：传感器只提交信号，会话只读收件箱并 `emit_action`，
//! 效应器只消费动作；策略脑 / 旁路大脑 / 产物仓储都是注入的端口。

pub mod effector;
pub mod host;
pub mod processor;
pub mod sensor;
mod state;

pub use effector::ReflexOutputEffector;
pub use host::ReflexHost;
pub use processor::ReflexProcessor;
pub use sensor::ReflexFrameSensor;
