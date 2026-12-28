//! Soma 器官端口契约
//!
//! 面向 trait 编程的全部可变点都在这里：中枢不认识业务，只按这些契约调用。
//! 所有信号 / 动作类型由业务层以泛型参数提供，默认实现只提供少量便利。
//!
//! 端口按方向分四类：
//! - [`Sensor`]：传入神经，常驻产出信号（渠道入站、反射帧拉取、定时器等）；
//! - [`Processor`] / [`Session`]：中枢通路处理器，每条 [`Lane`] 注册一个，用会话消费收件箱；
//! - [`ToolPort`]：带反馈的运动，请求-响应异步执行（工具调用 → 结果信号回投）；
//! - [`Effector`]：传出神经，单向执行动作（说话、写消息、交付物等）。
//!
//! 门控（[`Guard`]）与路由（[`Router`]）是中枢内的纯策略组件，只参与
//! [`Destination::Auto`](super::signal::Destination::Auto) 信号的决策。

use super::context::{RunContext, SignalSink};
use super::run::SomaRun;
use super::signal::{Lane, SomaSignal};
use async_trait::async_trait;
use common::error::Result;

/// 门控结论：闸门在路由之前运行，可拒绝信号
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// 放行，继续后续门控与路由
    Allow,
    /// 拦截（权限 / 预算 / 忙闲等），原因仅用于日志
    Reject(String),
}

/// 路由结论：决定信号送往哪条通路，或直接忽略
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteDecision {
    /// 分派给指定通路（无活跃 Run 时唤醒，有活跃 Run 时投递收件箱）
    Dispatch(Lane),
    /// 忽略该信号（如重复帧 / 被合并的旧状态）
    Ignore,
}

/// 门控组件：路由前的前置检查（权限 / 预算 / 忙闲 / 冷却等）
///
/// 同步方法：门控必须是快速内存判断，不做 I/O；按注册顺序依次检查，
/// 任一 `Reject` 即拦截。只作用于 `Destination::Auto` 信号。
pub trait Guard<S: SomaSignal>: Send + Sync + 'static {
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 检查信号是否放行
    ///
    /// `run` 是实例基准上下文（`agent_id` / `scene` / `ctx`），不是某条活跃 Run 的 run_id。
    fn gate(&self, run: &SomaRun, signal: &S) -> GateDecision;
}

/// 路由组件：根据信号与实例上下文决定去向
///
/// 快反射与常规思考的差异收敛在路由规则实现里；中枢本身不猜业务。
pub trait Router<S: SomaSignal>: Send + Sync + 'static {
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 路由单条 `Destination::Auto` 信号
    ///
    /// `run` 是实例基准上下文（`agent_id` / `scene` / `ctx`），不是某条活跃 Run 的 run_id。
    fn route(&self, run: &SomaRun, signal: &S) -> RouteDecision;
}

/// 处理组件（通路处理器）：每条 [`Lane`] 注册一个，负责为该通路开启会话
///
/// 处理器本身是无状态单例；每次 Run 通过 [`Processor::open`] 得到一个独立
/// [`Session`]，会话状态（上下文、轮次、收件箱进度）全部放在会话实例里。
pub trait Processor<S, A>: Send + Sync + 'static
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 为一次 Run 打开会话（同步、应快速完成）
    fn open(&self, run: &SomaRun) -> Result<Box<dyn Session<S, A>>>;
}

/// 通路会话：一次 Run 的活跃期执行体
///
/// 会话从 [`RunContext::inbox`] 持续消费信号，通过 `emit_signal` / `emit_action`
/// 边跑边输出；返回即表示该 Run 收尾（中枢会关闭收件箱并释放槽位）。
/// 反射会话通常是常驻型（活跃期持续收帧），思考会话通常是任务型（完成即返回）。
#[async_trait]
pub trait Session<S, A>: Send + 'static
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    /// 驱动本次 Run，直到会话主动返回
    async fn run(&mut self, cx: RunContext<S, A>) -> Result<()>;
}

/// 工具端口：请求-响应式异步执行（手 / 运动 + 回执）
///
/// 中枢把 `Destination::Tool` 信号派发给第一个 `supports` 的端口并 spawn 执行，
/// 不阻塞发起会话；执行返回 `Some(result)` 时经中枢 `submit` 按
/// `correlation` 回投到发起 Run 的收件箱。业务失败应转为带错误语义的结果信号；
/// 返回 `Err` / `None` 时中枢按信号 schema 的 `tool_failure` 合成失败回执，
/// schema 不支持合成则只记日志并清理登记。
#[async_trait]
pub trait ToolPort<S>: Send + Sync + 'static
where
    S: SomaSignal,
{
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 是否承接该工具调用信号
    fn supports(&self, call: &S) -> bool;

    /// 执行工具调用；返回 `Some(结果信号)` 时由中枢回投发起 Run
    async fn execute(&self, run: &SomaRun, call: S) -> Result<Option<S>>;
}

/// 传感器：常驻输入源（传入神经）
///
/// 由 [`SomaSystem::start`](super::SomaSystem::start) 启动为常驻任务，产出的信号
/// 经 [`SignalSink`] 提交中枢；节奏由传感器自身控制，与思考节奏解耦。
#[async_trait]
pub trait Sensor<S>: Send + Sync + 'static
where
    S: SomaSignal,
{
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 常驻运行，产出信号直到返回或任务被中止
    ///
    /// `run` 是实例基准上下文（`agent_id` / `scene` / `ctx`），供按 Agent 取数、
    /// 打日志与拼装信号；不是某条活跃 Run 的 run_id。
    async fn run(&self, run: &SomaRun, sink: SignalSink<S>) -> Result<()>;
}

/// 效应器：把会话产出的动作落到外部（嘴 / 消息 / 任务产出等）
#[async_trait]
pub trait Effector<A>: Send + Sync + 'static
where
    A: Send + Sync + 'static,
{
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 是否承接该动作（按注册顺序匹配到第一个支持的效应器）
    fn supports(&self, action: &A) -> bool;

    /// 执行动作
    async fn execute(&self, run: &SomaRun, action: A) -> Result<()>;
}
