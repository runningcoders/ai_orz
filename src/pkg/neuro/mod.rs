//! 神经中枢基建（进程内信号通路）
//!
//! 三层结构：
//! - [`NeuralPath`]：上层与协议层之间的双向通路（上行控制 / 下行信号）；
//! - [`NeuralRouter`]：按 [`SignalKind`] 分发的神经信号路由控制器；
//! - [`NeuralCenter`]：通路 + 路由 + 信号泵的中枢最小可用基线。
//!
//! 缓冲区模型：下行信号走「保序合并邮箱」——写入侧永不阻塞；增量（`Delta`）在
//! 订阅者邮箱内合并而不丢字；阶段信号与终态无损保序，订阅者积压超限时熔断隔离，
//! 慢订阅者不会反压协议读流或拖累其它订阅者。
//!
//! 与 `pkg::aop` 的边界：AOP 是全局事件中心（持久化队列、异步消费、重试、
//! `ContextCarrier` 序列化），面向跨模块/外部完整事件；本模块只做 run 内高频
//! typed 信号分发，无持久化、无重试队列、无 `static HashMap<run_id, _>`。
//! 实例 per-call 创建并沿调用链显式传递。

pub mod center;
mod drive;
mod mailbox;
pub mod path;
pub mod router;
pub mod signal;

pub use center::NeuralCenter;
pub use drive::{StartPayload, accept_start, complete_unary};
pub use path::{NeuralControlRx, NeuralEndpoint, NeuralExecutor, NeuralPath, NeuralSignalTx};
pub use router::{NeuralRouter, NeuralSubscription};
pub use signal::{
    NeuralControl, NeuralFailure, NeuralSignal, SignalKind, TimeoutInfo, TimeoutSource,
};
