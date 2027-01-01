//! Soma 业务组件（器官实现与业务规则）
//!
//! 与框架 `soma` 的分工：
//! - `soma` 只提供机制（信号通路、收件箱、调度、观察者），不认识业务 schema；
//! - 本模块定义业务信号 [`OrganismSignal`]、动作 [`OrganismAction`]、路由规则
//!   [`OrganismRouter`] 与具体器官实现（消息输入 [`MessageSensor`]、慢通路思考
//!   [`ThinkProcessor`]、流式大脑 [`NeuralBrain`]、工具端口 [`RuntimeToolPort`]、
//!   组合根 [`OrganismAssembler`] 等），后续反射会话、效应器、AOP 投影继续在此落地。
//!
//! 组件之间不互相持有引用：传感器只产出信号，会话只读写收件箱与 emit 输出，
//! 全部经中枢寻址与调度。

pub(crate) mod abort;
pub mod action;
pub mod assembler;
pub mod assembly;
pub(crate) mod compaction;
pub mod context;
pub mod host;
pub mod message_sensor;
pub mod neural_brain;
pub mod projection;
pub mod reflex;
pub mod reflex_brain;
pub mod reply;
pub mod reply_sender;
pub mod round_runner;
pub mod router;
pub mod runtime_observer;
pub mod settle;
pub mod signal;
pub mod think;
pub(crate) mod think_budget;
pub mod think_session;
pub mod tool_port;
pub mod trace_query;
pub mod turn_context;
pub(crate) mod vision_frame;
pub mod voice;

pub use action::OrganismAction;
pub use assembler::{Organism, OrganismAssembler};
pub use assembly::{assemble_organism, assemble_organism_with};
pub use context::{
    EmptyTurnContext, PromptSource, RuntimeThinkContext, TurnContext, TurnContextProvider,
};
pub use host::{OrganismHost, RunReport};
pub use message_sensor::{
    DEFAULT_MESSAGE_INGRESS_CAPACITY, MessageIngress, MessagePuller, MessageSensor,
};
pub use neural_brain::{BrainChannel, BrainDalChannel, NeuralBrain};
pub use projection::ThinkOutputEffector;
pub use reflex::{ReflexFrameSensor, ReflexHost, ReflexOutputEffector, ReflexProcessor};
pub use reply::{ReplyEffector, ReplySender};
pub use reply_sender::RuntimeReplySender;
pub use router::OrganismRouter;
pub use runtime_observer::ThinkRuntimeObserver;
pub use signal::OrganismSignal;
pub use think::{
    CompactedTurn, ThinkBrain, ThinkContext, ThinkDelta, ThinkError, ThinkRequest, ThinkStreamEvent,
};
pub use think_session::ThinkProcessor;
pub use tool_port::{AgentTools, RuntimeToolPort, ToolRunner};
pub use trace_query::{SomaTraceQuery, query as query_soma_traces};
pub use turn_context::RuntimeTurnContext;

#[cfg(test)]
#[path = "test_support.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "business_tests.rs"]
mod tests;

/// Soma 轨迹落盘基址（显式初始化；未初始化时写穿观察者不挂载，测试零文件副作用）
static SOMA_TRACE_BASE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// 启动期注入 Soma 轨迹基础目录（与 `think_trace::init` 同一显式初始化口径）
pub fn init_trace(base_data_path: impl Into<std::path::PathBuf>) {
    let _ = SOMA_TRACE_BASE.set(base_data_path.into());
}

/// 读取 Soma 轨迹基础目录（未显式初始化时为 `None`）
pub(crate) fn trace_base_path() -> Option<&'static std::path::Path> {
    SOMA_TRACE_BASE.get().map(|path| path.as_path())
}
