//! 中枢观察者端口：只读事件流（轨迹 / 监控 / 审计投影的接入点）
//!
//! 观察者只看到中枢层面的调度事实，不参与路由、不改信号、不阻塞中枢；
//! 内容详情（轮次、messages、token 用量、工具入参）由业务组件随事件或自行记录。

use super::run::SomaRun;
use super::signal::{Lane, SomaSignal};

/// Run 结束原因（观察者口径）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// 会话正常返回
    Completed,
    /// 会话因取消令牌结束
    Cancelled,
    /// 会话返回错误
    Failed,
    /// 实例关闭时被中止
    Aborted,
}

impl RunEnd {
    /// 稳定标识（轨迹行 / 日志）
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        }
    }
}

/// 中枢事件（只读快照）
///
/// 事件不携带可被篡改的句柄；业务信号 / 动作仅以 `&S` / `&A` 借出，便于观察者
/// 序列化或提取字段。
pub enum SomaEvent<'a, S: SomaSignal, A> {
    /// 新 Run 被唤醒（槽位已就绪，即将启动会话）
    RunStarted { lane: Lane, run: &'a SomaRun },
    /// Run 结束（槽位已移除、收件箱已关闭）
    RunFinished {
        lane: Lane,
        run: &'a SomaRun,
        end: RunEnd,
        /// 失败原因（仅 `RunEnd::Failed` 时有值，供观察者 / 生命周期收尾定位）
        error: Option<&'a str>,
    },
    /// 信号投递到活跃 Run 的收件箱（覆盖 / 拒绝以投递结果计数为准）
    SignalDelivered {
        lane: Lane,
        run: &'a SomaRun,
        signal: &'a S,
    },
    /// 信号被业务路由忽略
    SignalIgnored { agent_id: &'a str, signal: &'a S },
    /// 信号被门控拦截
    SignalRejected {
        agent_id: &'a str,
        signal: &'a S,
        guard: &'a str,
        reason: &'a str,
    },
    /// 信号 / 输出因硬约束无法送达（原因）
    SignalDropped { agent_id: &'a str, reason: &'a str },
    /// 工具调用派发给工具端口
    ToolDispatched {
        run: &'a SomaRun,
        call: &'a S,
        correlation: &'a str,
    },
    /// 工具结果按 correlation 回投发起 Run（投递失败会继续产生 `SignalDropped`）
    ToolReplied {
        run: &'a SomaRun,
        lane: Lane,
        result: &'a S,
        correlation: &'a str,
    },
    /// 动作交给效应器
    ActionEmitted { run: &'a SomaRun, action: &'a A },
}

/// 观察者端口：中枢旁路的只读监听者
///
/// 同步回调、只读、快速返回；禁止阻塞（如等待网络 / IO 批处理）或反向调用中枢，
/// 重活请在自己的实现里投递到后台队列。框架用 `catch_unwind` 隔离 panic，
/// 但实现仍不应以 panic 表达业务失败。
pub trait Observer<S: SomaSignal, A: Send + Sync + 'static>: Send + Sync + 'static {
    /// 组件名（日志 / 诊断用）
    fn name(&self) -> &str {
        std::any::type_name::<Self>()
    }

    /// 接收一条中枢事件
    fn observe(&self, event: &SomaEvent<'_, S, A>);
}
