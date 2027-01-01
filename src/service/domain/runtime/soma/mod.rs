//! Soma（人体系统）v2：常驻中枢实例 + 器官端口 + 信号回路
//!
//! 定位：`runtime` 域内的**新运行时骨架**，与现有唤醒 / 思考 / 反射链路完全隔离
//! （不接线、不改旧入口），作为后续整体替换旧业务层的落点。
//!
//! 组成：
//! - [`Soma`]：不可变装配体（中枢机制），显式注册门控 / 路由 / 通路处理器 / 工具端口 /
//!   效应器 / 传感器 / 观察者；可被多个 Agent 实例共享；
//! - [`SomaSystem`]：某个 Agent 的常驻实例（唤醒 = 按配置装配并启动），持有活跃 Run 表、
//!   收件箱、取消令牌与传感器任务；所有外部信号与 Run 输出都经它路由/投递；
//! - [`SomaRun`]：一条通路的一次 Run 数据（`run_id` / `agent_id` / `scene` / `ctx`）；
//! - [`RunContext`]：会话视角的运行上下文（收件箱 + 取消令牌 + 输出口）；
//! - [`Sensor`] / [`Processor`] / [`Session`] / [`ToolPort`] / [`Effector`] / [`Guard`] /
//!   [`Router`] / [`Observer`]：面向 trait 编程的全部可变点；
//! - [`SomaSignal`]：业务信号 schema 的最小契约（去向 `Destination` + 投递策略
//!   `Delivery` + 关联 `correlation`）。
//!
//! 模型：
//! - 输入是持续流：常驻 [`Sensor`] 归一化外部消息 / 反射帧 / 定时事件后 `submit`；
//! - 中枢按 [`SomaSignal::destination`] 分流：`Auto` 走门控 + 业务 [`Router`]，
//!   `Tool` 派发 [`ToolPort`]，`Reply` 按 correlation 回投发起 Run；
//! - 无活跃 Run → 唤醒新 Run 会话；有活跃 Run → 非阻塞投递到其有界收件箱：
//!   信号自行声明 [`Delivery::Latest`]（满覆盖最旧）或 [`Delivery::Lossless`]
//!   （独立优先队列，满则拒绝并计数；工具回执由中枢强制无损）；慢会话只影响自己，
//!   不反压中枢；
//! - 会话通过 `emit_signal` / `emit_action` 边跑边输出：follow-up 信号重新进入中枢，
//!   动作交 [`Effector`]；取消是独立令牌（即时打断），不占信号队列；
//! - [`Observer`] 旁路监听中枢事件（只读、同步、panic 隔离）；[`SomaTraceObserver`]
//!   是写穿新轨迹 schema 的骨架实现。
//!
//! 边界：
//! - 中枢不认识业务 schema，不依赖 `pkg::neuro` 协议信号，不直接发 AOP 事件
//!   （对外事件由业务层订阅/投影后自行发布）；
//! - 无全局静态状态：活跃 Run 表、call 关联表、传感器任务都在实例内部，随实例销毁；
//! - 状态 / 业务产出不挤入信号流：状态走 StatePort / 存储，产出走 Run 结果出口。

pub mod cancel;
pub mod context;
pub mod inbox;
pub mod observer;
pub mod ports;
pub mod run;
pub mod signal;
mod system;
pub mod trace;

pub use cancel::CancelToken;
pub use context::{RunContext, SignalSink};
pub use inbox::{InboxPush, RunInbox};
pub use observer::{Observer, RunEnd, SomaEvent};
pub use ports::{
    Effector, GateDecision, Guard, Processor, RouteDecision, Router, Sensor, Session, ToolPort,
};
pub use run::SomaRun;
pub use signal::{Delivery, Destination, Lane, SomaSignal, SubmitOutcome};
pub use system::{
    DEFAULT_INBOX_CAPACITY, DEFAULT_LOSSLESS_INBOX_CAPACITY, MAX_ZERO_CONSUME_RESUBMIT_STREAK,
    Soma, SomaBuilder, SomaSystem, SystemStats,
};
pub use trace::SomaTraceObserver;
