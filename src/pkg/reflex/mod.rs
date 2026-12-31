//! 反射运行时（pkg 侧）：刺激载体、来源分流、策略脑值对象与依赖倒置契约。
//!
//! 分层边界：
//! - [`signal`]：上行刺激载体（游戏实时信号 / 消息改道后的指导信号，共用 `SensorSignal`）；
//! - [`route`]：来源分流的**纯判断**（game→脚本快反射 / user·agent·system→旁路大脑）；
//! - [`bridge`]：依赖倒置契约（产物仓储 / 旁路大脑 / 策略脑 / 轮询），由 domain 注入实现；
//! - [`decision`]：快通道决策结果值对象，domain 产生、反射会话消费；
//! - [`script`]：每帧决策者——动态 Rhai 脚本；小脑只是脚本的子调用，大脑只改策略；
//! - [`context`]：会话绑定的 project/task 值对象（产物归档与任务管理的上下文）；
//! - [`stream`]：旁路大脑的流式输入锚点（per-agent pending 队列 + 单飞标志），
//!   连发指导只入队、由单个 worker 在每轮 LLM 前 drain，不查 messages 表。
//!
//! ⚠️ 策略执行（节拍、批帧、判重、输出投影）已迁到神经中枢的快通路组件
//! （`service::domain::runtime::soma_business::reflex`）；本模块只保留与业务无关的
//! 值对象、纯判定、脚本引擎与端口契约，不持有任何全局会话表。
//!
//! 主路径读产物锚点快照（无快照回显「未加载技能」），旁路大脑经 [`bridge`] 异步写产物；
//! 脚本返回协议 action_key，domain 按 binding 翻译成真实工具调用并执行。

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
pub mod poll_control;
pub mod route;
pub mod routing;
pub mod sample_clock;
pub mod scene;
pub mod script;
pub mod signal;
pub mod state_view;
pub mod stream;

pub use brain_report::{
    BRAIN_REPORT_SUMMARY_TOKENS, BrainReportEntry, BrainReportState, MAX_BRAIN_REPORT_ENTRIES,
};
pub use bridge::{
    ReflexArtifactStore, ReflexBrainHook, ReflexDecisionHook, ReflexPollHook, ReflexSessionClose,
};
pub use change_detector::{ReflexChange, ReflexChangeDetector};
pub use context::ReflexContext;
pub use decision::{
    BrainInterveneReason, ReflexDecision, ReflexDecisionSource, ReflexFrameKind,
    ReflexTraceContext, classify_frame,
};
pub use decision_history::{ReflexDecisionHistory, STRATEGY_STUCK_CEREBELLUM_N};
pub use hit_stats::ReflexHitStats;
pub use route::{ReflexRoute, route_signal};
pub use routing::routes_to_reflex;
pub use scene::{scene_fingerprint, scene_fingerprint_with};
pub use signal::{DEFAULT_SIGNAL_CAPACITY, SensorSignal};
pub use state_view::{ProjectedState, project_state, state_fingerprint};
pub use stream::{GuidanceItem, GuidanceStream, SharedGuidanceStream};
