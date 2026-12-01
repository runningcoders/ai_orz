//! 反射运行时骨架（首期：只搭主体，不装业务逻辑）
//!
//! 三层边界：
//! - [`signal`]：非 message 的实时刺激（`SensorSignal` + 有界 channel）；
//! - [`session`]：调用方持有的常驻 tick 循环，`start`/`stop` 生命周期显式；
//! - 动作执行 / 异步思考触发：**本期刻意留空**，后续在 executor 里补。
//!
//! ⚠️ 本模块**不提供全局 session 登记表**：会话与发送端由调用方持有，
//! 与 `runtime_data_bus_design.md` 的「不新增 static HashMap 总线」一致。
//! 进程级只有 `AgentRuntimeInfo.mode` 这个正交状态位，不承载会话本身。

pub mod host;
pub mod session;
pub mod signal;

pub use host::ReflexHost;
pub use session::{NoopReflexExecutor, ReflexExecutor, ReflexSession, ReflexTick};
pub use signal::{DEFAULT_SIGNAL_CAPACITY, ReflexSignalSender, SensorSignal};
