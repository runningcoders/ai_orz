//! 信号契约：执行通路、去向、关联与投递结果
//!
//! 框架只认这一层最小契约，业务信号 schema 由业务层以泛型 `S` 提供。

use crate::pkg::RequestContext;
use std::fmt;

/// 执行通路：快反射 / 慢思考
///
/// 通路是**路由目标**而非具体组件；每条通路注册一个处理器实现，
/// 后续若新增第三条通路只需扩展本枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    /// 快通路：小脑 / 策略脚本 / 批量帧反射
    Reflex,
    /// 慢通路：大脑 / 多轮思考 / 工具回路
    Think,
    /// 慢通路：沉睡沉淀（分批扫待沉淀记忆，独立于常规对话）
    Settle,
    /// 慢通路：反射旁路大脑（指导思考 / 溢出压缩回环）
    ReflexBrain,
    /// 常驻通路：耳器官（语音流 → 段 → 转写 → [`Utterance`] 信号）
    ///
    /// 与 `Think` 的生命周期相反：`Think` 是任务型（一次 Run 一个 turn），
    /// 耳是常驻型（一次通话一条 Run、跨 N 个 turn、不因 barge-in 退出）。
    /// [`Utterance`]: crate::service::domain::runtime::soma_business::OrganismSignal::Utterance
    Voice,
}

impl Lane {
    /// 稳定标识（日志 / 错误信息）
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reflex => "reflex",
            Self::Think => "think",
            Self::Settle => "settle",
            Self::ReflexBrain => "reflex_brain",
            Self::Voice => "voice",
        }
    }
}

impl fmt::Display for Lane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 信号去向（由业务信号 schema 声明，中枢据此选择处理路径）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// 交给中枢：门控 → 业务 Router 决策（外部输入、传感器帧等）
    Auto,
    /// 交给工具层（按 [`super::ports::ToolPort::supports`] 匹配）
    Tool,
    /// 按 `correlation` 回投到发起 Run 的收件箱（工具结果等）
    Reply,
}

/// 收件箱投递策略（由信号 schema 声明，产出组件按信号种类自行选择）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// 可覆盖：普通队列满时覆盖最旧一条（外部输入、反射帧偏这类，保留最新）
    Latest,
    /// 不可覆盖：独立保底队列并优先出队；满时拒绝新入队并计数（结果 / 控制类）
    Lossless,
}

/// 框架对业务信号 schema 的最小契约
///
/// 声明三件事：这条信号是「要路由的输入」还是「目标明确的投递」、
/// 投递进收件箱时走可覆盖还是无损队列、以及请求-响应型投递的关联 id。
/// 其余业务字段框架一概不看。
pub trait SomaSignal: Send + Sync + 'static {
    /// 信号去向；默认交给中枢路由决策
    fn destination(&self) -> Destination {
        Destination::Auto
    }

    /// 投递策略；默认可覆盖最旧（适合高频输入流），重要信号由产出组件自行声明无损
    fn delivery(&self) -> Delivery {
        Delivery::Latest
    }

    /// 请求-响应关联 id（工具调用 / 工具结果必须携带）
    fn correlation(&self) -> Option<&str> {
        None
    }

    /// 工具调用无法完成时合成的失败回执（业务 schema 自定形态）
    ///
    /// 工具信号无法派发（无端口承接 / 缺少异步运行时）或工具端口执行返回
    /// `Err` / `Ok(None)` 时，中枢调用本方法取一份失败回执并按 `correlation`
    /// 回投发起 Run，保证等待回执的会话不会永久挂起；回执应与工具结果同去向
    /// （[`Destination::Reply`]）。默认 `None`：该 schema 不做合成，中枢只记录
    /// 丢弃告警并清理登记。
    fn tool_failure(&self, _reason: &str) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }

    /// 本 Run 的执行上下文（默认沿用实例基准上下文）
    ///
    /// 唤醒新 Run 时中枢调用本方法确定该 Run 的 `RequestContext`；业务信号可据此
    /// 把消息级上下文（组织 / 用户 / 项目 / 任务 / 消息锚点）同步绑定到 Run 上，
    /// 使会话、工具与轨迹共享同一份上下文。已有活跃 Run 时沿用原 Run 上下文
    /// （追加输入不改变既有 Run 的身份）。
    fn run_context(&self, base: &RequestContext) -> RequestContext {
        base.clone()
    }

    /// 本信号的语音通话锚（`Some` = 这条信号归属某次语音通话）
    ///
    /// 唤醒新 Run 时中枢把它带到 [`SomaRun::voice_id`](super::run::SomaRun::voice_id)：
    /// 下行「口」器官据此区分「语音 Run（要发声）」与「文字 Run（不发声）」——
    /// 同一 Agent 通话期间仍可能有并行文字对话，不能按「当前是否有通话」判。
    fn voice_id(&self) -> Option<&str> {
        None
    }
}

/// 单次提交 / 投递的结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// 路由到指定通路并唤醒了一个新 Run
    Woken(Lane),
    /// 投递到该通路已有活跃 Run 的收件箱（满时覆盖最旧）
    Delivered(Lane),
    /// 已派发给工具层（异步执行，结果另行回投）
    ToTool,
    /// 已按 correlation 回投到发起 Run 的收件箱
    Replied,
    /// 路由忽略
    Ignored,
    /// 被门控拦截（原因）
    Rejected(String),
    /// 丢弃（原因）
    Dropped(&'static str),
}
