//! 反射运行时骨架（首期：只搭主体，不装业务逻辑）
//!
//! 四层边界：
//! - [`signal`]：上行刺激载体（游戏实时信号 / 消息改道后的指导信号，共用 `SensorSignal`
//!   + 有界 channel）；
//! - [`route`]：来源分流的**纯判断**（game→规则集 / user·agent·system→旁路大脑）；
//! - [`session`]：调用方持有的常驻 tick 循环，`start`/`stop` 生命周期显式；
//! - 动作执行 / 旁路大脑 / 异步思考触发：**本期刻意留空**，后续在 executor 里补。
//!
//! ⚠️ reflex input topic 的消费者是 `ConsumeMode::Sync`：AOP 内联直投、**不排队**、不重试。
//! 快通道丢一两帧可接受（下一帧即补），可靠性由 `messages` 落库 + 原 Async 队列负责。
//!
//! ⚠️ 本模块**不提供全局 session 登记表**：会话与发送端由调用方持有，
//! 与 `runtime_data_bus_design.md` 的「不新增 static HashMap 总线」一致。
//! 进程级只有 `AgentRuntimeInfo.mode` 这个正交状态位，不承载会话本身。

pub mod host;
pub mod route;
pub mod session;
pub mod signal;

pub use host::ReflexHost;
pub use route::{ReflexRoute, route_signal};
pub use session::{NoopReflexExecutor, ReflexExecutor, ReflexSession, ReflexTick};
pub use signal::{DEFAULT_SIGNAL_CAPACITY, ReflexSignalSender, SensorSignal};
