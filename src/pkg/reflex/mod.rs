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
//! 没有会话 / channel 满 / 接收端停止就**直接丢**：用 `try_publish` 立即失败，不阻塞发布线程，
//! 也不重建 session。丢弃经 `agent.reflex.output` 的 `signal_dropped` 事件留痕，指导类额外 warn；
//! 已落库消息的可靠性仍由 `messages` + 常规 Async 队列负责。
//!
//! ⚠️ 会话表封装在 `ReflexHost` 的**私有字段**，不是散落在各处的 static 总线；
//! Domain 只经宿主 `ensure_started` / `stop` 管理生命周期，不直接持有 session。
//! 退出时先清 `AgentRuntimeInfo.mode` 再停机：清位后的未消费消息回退常规唤醒链路。
//!
//! ⚠️ 宿主内有半秒级监督者：期望态直接读 `mode` 位，发现 `Reflex` 但 session
//! 缺失 / 循环意外结束就重建。用户退出或 Agent 删除后 `get_mode` 返回 `Standard`，
//! **绝不复活**；AOP 停机屏障也会阻止重建。监督者只恢复循环，丢过的信号不补。

pub mod host;
pub mod route;
pub mod session;
pub mod signal;

pub use host::ReflexHost;
pub use route::{ReflexRoute, route_signal};
pub use session::{NoopReflexExecutor, ReflexExecutor, ReflexSession, ReflexTick};
pub use signal::{DEFAULT_SIGNAL_CAPACITY, ReflexSignalSender, SensorSignal};
