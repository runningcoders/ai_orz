//! 反射运行时骨架（首期：只搭主体，不装业务逻辑）
//!
//! 四层边界：
//! - [`signal`]：上行刺激载体（游戏实时信号 / 消息改道后的指导信号，共用 `SensorSignal`
//!   + 有界 channel）；
//! - [`route`]：来源分流的**纯判断**（game→规则集 / user·agent·system→旁路大脑）；
//! - [`session`]：调用方持有的常驻 tick 循环，`start`/`stop` 生命周期显式；
//! - [`bridge`]：依赖倒置契约（产物仓储 / 旁路大脑 / 快决策），由 domain 注入实现，pkg 不碰业务；
//! - [`decision`]：快通道决策结果值对象（来源 / 候选 / 置信度），domain 产生、宿主透传；
//! - [`context`]：会话绑定的 project/task 值对象（产物归档与任务管理的上下文）；
//! - [`stream`]：旁路大脑的流式输入锚点（per-agent pending 队列 + 单飞标志），
//!   连发指导只入队、由单个 worker 在每轮 LLM 前 drain，不查 messages 表。

//!
//! 主路径读产物锚点快照（无快照回显「未加载技能」），旁路大脑经 [`bridge`] 异步
//! 写产物；规则集裁决止于 GameAction IR，真实输入执行器下一期接。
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
pub mod bridge;
pub mod change_detector;
pub mod context;
pub mod decision;
pub mod decision_history;
pub mod frame_buffer;
pub mod hit_stats;
pub mod host;
pub mod poll_control;
pub mod poll_tune_clock;
pub mod poll_tuning;
pub mod route;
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
pub use decision_history::{
    DEFAULT_FRAME_INTERVAL_MS, DEFAULT_HISTORY_WINDOW_MS, HistoryFacts, MAX_HISTORY_WINDOW_MS,
    MIN_HISTORY_WINDOW_MS, ReflexDecisionHistory,
};
pub use frame_buffer::{
    KEY_FRAME_LIMIT, RECENT_FRAME_LIMIT, RECENT_FRAME_WINDOW_MS, ReflexKeyFrame,
    ReflexKeyFrameBuffer, ReflexRecentFrame, ReflexRecentFrameBuffer,
};
pub use hit_stats::ReflexHitStats;
pub use host::ReflexHost;
pub use poll_tune_clock::ReflexPollTuneClock;
pub use poll_tuning::{
    DEFAULT_POLL_TUNE_BOUNDS_MS, DEFAULT_POLL_TUNE_MIN_GAP_MS, MAX_POLL_TUNE_GAP_MS,
    MIN_POLL_TUNE_GAP_MS, PollTuneResolution, PollTuneSceneRule, PollTuneSpec, resolve_poll_tune,
};
pub use route::{ReflexRoute, route_signal};
pub use scene::{scene_fingerprint, scene_fingerprint_with};
pub use session::{NoopReflexExecutor, ReflexExecutor, ReflexSession, ReflexTick};
pub use signal::{DEFAULT_SIGNAL_CAPACITY, ReflexSignalSender, SensorSignal};
pub use state_view::{ProjectedState, project_state, state_fingerprint};
pub use stream::{GuidanceItem, GuidanceStream, SharedGuidanceStream};
