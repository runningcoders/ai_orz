//! 会话运行上下文与外部信号提交口

use super::cancel::CancelToken;
use super::inbox::RunInbox;
use super::run::SomaRun;
use super::signal::{Lane, SomaSignal, SubmitOutcome};
use common::error::{Result, err};
use std::sync::Arc;
use tokio::sync::mpsc;

/// 会话向中枢发出的输出（内部通道类型）
pub(crate) enum RunOutput<S, A> {
    /// 后续信号：按 [`SomaSignal::destination`] 重新进入中枢
    Signal(S),
    /// 输出动作：交给效应器执行
    Action(A),
}

/// 一次 Run 会话的运行上下文：身份数据 + 收件箱 + 取消令牌 + 输出口
///
/// 会话通过 `emit_*` 边跑边发信号 / 动作，不必等整轮结束；新信号由中枢投递
/// 到同一收件箱，外部新输入与工具返回在这里汇合，由会话自行决定怎么处理。
pub struct RunContext<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    run: SomaRun,
    inbox: RunInbox<S>,
    cancel: CancelToken,
    output: mpsc::UnboundedSender<RunOutput<S, A>>,
    /// 跨通路取消句柄：翻指定通路活跃 Run 的取消令牌（耳侧 barge-in 用）
    cancel_lane: Arc<dyn Fn(Lane) -> bool + Send + Sync>,
}

impl<S, A> RunContext<S, A>
where
    S: SomaSignal,
    A: Send + Sync + 'static,
{
    pub(crate) fn new(
        run: SomaRun,
        inbox: RunInbox<S>,
        cancel: CancelToken,
        output: mpsc::UnboundedSender<RunOutput<S, A>>,
        cancel_lane: Arc<dyn Fn(Lane) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            run,
            inbox,
            cancel,
            output,
            cancel_lane,
        }
    }

    /// 本次 Run 的身份数据
    pub fn run(&self) -> &SomaRun {
        &self.run
    }

    /// 收件箱（新输入 / 工具返回 / 控制信号都从这里进入）
    pub fn inbox(&self) -> &RunInbox<S> {
        &self.inbox
    }

    /// 取消令牌（与收件箱并行的即时打断原语）
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// 是否已取消
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// 取消**指定通路**的活跃 Run（跨通路控制：耳器官 barge-in 取消 Think Run）
    ///
    /// 语义与 [`SomaSystem::cancel`](super::SomaSystem::cancel) 完全一致：翻该通路
    /// 活跃 Run 的取消令牌（幂等）；无活跃 Run 返回 `false`。令牌在状态锁内翻转，
    /// 后续投递看到已取消槽位会将其视为不活跃并唤醒新 Run。
    pub fn cancel_lane(&self, lane: Lane) -> bool {
        (self.cancel_lane)(lane)
    }

    /// 发出一条后续信号（重新进入中枢路由 / 工具派发 / 回投）
    pub fn emit_signal(&self, signal: S) -> Result<()> {
        self.output.send(RunOutput::Signal(signal)).map_err(|_| {
            err!(
                Internal,
                "soma: Run 输出通道已关闭（run_id={}）",
                self.run.run_id
            )
        })
    }

    /// 发出一个动作（交给效应器执行）
    pub fn emit_action(&self, action: A) -> Result<()> {
        self.output.send(RunOutput::Action(action)).map_err(|_| {
            err!(
                Internal,
                "soma: Run 输出通道已关闭（run_id={}）",
                self.run.run_id
            )
        })
    }
}

/// 信号提交口（Sensor / 外部触发方使用）
///
/// 只暴露 `submit`：系统销毁后自动失效（内部持弱引用，返回 `Dropped("系统已关闭")`）。
pub struct SignalSink<S> {
    submit: Arc<dyn Fn(S) -> SubmitOutcome + Send + Sync>,
}

impl<S> Clone for SignalSink<S> {
    fn clone(&self) -> Self {
        Self {
            submit: self.submit.clone(),
        }
    }
}

impl<S> SignalSink<S> {
    pub(crate) fn new(submit: impl Fn(S) -> SubmitOutcome + Send + Sync + 'static) -> Self {
        Self {
            submit: Arc::new(submit),
        }
    }

    /// 提交一条信号（同步非阻塞，返回投递结果）
    pub fn submit(&self, signal: S) -> SubmitOutcome {
        (self.submit)(signal)
    }
}
