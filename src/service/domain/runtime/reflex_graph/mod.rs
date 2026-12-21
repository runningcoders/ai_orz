//! 反射旁路大脑的**外层编排图**
//!
//! 把 `ReflexLifecycle::execute` 原先手写的「装配 → 思考 → 溢出压缩回环 →
//! Final 归档」循环拆成独立节点，跑在**与 awaken / think_round 同一台**
//! [`ThinkPathEngine`](crate::pkg::think_path::ThinkPathEngine) 上。拓扑：
//!
//! ```text
//! deliberate --overflow--> compact --resume--> deliberate
//!     |
//!     +--final--> archive（无出边 ⇒ 自然终止）
//! ```
//!
//! 节点只负责「调用 + 产出信号」；跨节点可变状态（messages / usage / 轮次 /
//! Final 正文）收敛在 [`state::ReflexRuntime`]，不可序列化的强类型依赖
//! （domain / ctx / agent / inbox / prompt seed）放在 `'static` 的
//! [`deps::ReflexDeps`] 里。节点不认识生命周期、不碰 BusyGuard / 双通路状态机——
//! 那些仍由 `ReflexLifecycle::prepare` / `finish` 在图外持有。

mod blueprint;
mod deps;
mod nodes;
mod runner;
mod state;

pub(crate) use deps::{ReflexDeps, ReflexPromptSeed};
pub(crate) use runner::{new_runtime, run};
pub(crate) use state::lock as lock_state;
