//! 反射运行时：脚本驱动的快通道 + 旁路大脑的非实时产物迭代。
//!
//! 分层边界：
//! - [`signal`]：上行刺激载体（游戏实时信号 / 消息改道后的指导信号，共用 `SensorSignal`
//!   + 有界 channel，满则丢最旧）；
//! - [`route`]：来源分流的**纯判断**（game→脚本快反射 / user·agent·system→旁路大脑）；
//! - [`session`]：调用方持有的常驻 tick 循环，一轮 drain 一批积压帧，`start`/`stop` 生命周期显式；
//! - [`bridge`]：依赖倒置契约（产物仓储 / 旁路大脑 / 快决策），由 domain 注入实现，pkg 不碰业务；
//! - [`decision`]：快通道决策结果值对象，domain 产生、宿主透传；
//! - [`script`]：每帧唯一决策者——动态 Rhai 脚本；小脑只是脚本的子调用，大脑只改策略；
//! - [`context`]：会话绑定的 project/task 值对象（产物归档与任务管理的上下文）；
//! - [`stream`]：旁路大脑的流式输入锚点（per-agent pending 队列 + 单飞标志），
//!   连发指导只入队、由单个 worker 在每轮 LLM 前 drain，不查 messages 表。
//!
//! 主路径读产物锚点快照（无快照回显「未加载技能」），旁路大脑经 [`bridge`] 异步写产物；
//! 脚本返回协议 action_key，domain 按 binding 翻译成真实工具调用并执行。
//!
//! ⚠️ reflex input topic 的消费者是 `ConsumeMode::Sync`：AOP 内联直投、**不排队**、不重试。
//! 没有会话 / channel 满 / 接收端停止就**直接丢**：用 `try_publish` 立即失败，不阻塞发布线程，
//! 也不重建 session。丢弃经 `agent.reflex.output` 的 `signal_dropped` 事件留痕，指导类额外 warn；
//! 已落库消息的可靠性仍由 `messages` + 常规 Async 队列负责。
//!
//! ⚠️ 会话表封装在 `ReflexHost` 的**私有字段**，不是散落在各处的 static 总线；
//! Domain 只经宿主 `ensure_started` / `stop` 管理生命周期，不直接持有 session。
//! 退出时先清 `AgentRuntimeInfo.mode` 再停机：清位后**新到**的消息走常规唤醒链路；
//! 清位前已进快通道但未消费的信号允许丢弃（实时对话语义），正文仍在库里。
//!
//! ⚠️ 宿主内有半秒级监督者：期望态直接读 `mode` 位，发现 `Reflex` 但 session
//! 缺失 / 循环意外结束就重建。用户退出或 Agent 删除后 `get_mode` 返回 `Standard`，
//! **绝不复活**；AOP 停机屏障也会阻止重建。监督者只恢复循环，丢过的信号不补。

pub mod brain_report;

/// 反射通路内部旁路思考占用 Busy 时的占位 `current_message_id`。
///
/// 定义落在状态模块（这些值写进 `current_message_id` 槽，归属那里更准确，
/// 也避免状态模块反向依赖 reflex 成环）；此处 re-export 保持既有引用路径不变。
pub use crate::pkg::agent_runtime_state::{
    REFLEX_GUIDANCE_BUSY_ID, REFLEX_REVIEW_BUSY_ID, is_reflex_busy_sentinel,
};

pub mod bridge;
pub mod change_detector;
pub mod context;
pub mod decision;
pub mod decision_history;
pub mod hit_stats;
pub mod host;
pub mod poll_control;
pub mod route;
pub mod routing;
pub mod sample_clock;
pub mod scene;
pub mod script;
pub mod session;
pub mod signal;
pub mod state_view;
pub mod stream;

pub use brain_report::{
    BRAIN_REPORT_SUMMARY_TOKENS, BrainReportEntry, BrainReportState, MAX_BRAIN_REPORT_ENTRIES,
};
pub use bridge::{ReflexArtifactStore, ReflexBrainHook, ReflexDecisionHook, ReflexPollHook};
pub use change_detector::{ReflexChange, ReflexChangeDetector};
pub use context::ReflexContext;
pub use decision::{
    BrainInterveneReason, ReflexDecision, ReflexDecisionSource, ReflexFrameKind,
    ReflexTraceContext, classify_frame,
};
pub use decision_history::{ReflexDecisionHistory, STRATEGY_STUCK_CEREBELLUM_N};
pub use hit_stats::ReflexHitStats;
pub use host::ReflexHost;
pub use route::{ReflexRoute, route_signal};
pub use routing::routes_to_reflex;
pub use scene::{scene_fingerprint, scene_fingerprint_with};
pub use session::{NoopReflexExecutor, ReflexExecutor, ReflexSession, ReflexTick};
pub use signal::{DEFAULT_SIGNAL_CAPACITY, ReflexSignalSender, SensorSignal};
pub use state_view::{ProjectedState, project_state, state_fingerprint};
pub use stream::{GuidanceItem, GuidanceStream, SharedGuidanceStream};
