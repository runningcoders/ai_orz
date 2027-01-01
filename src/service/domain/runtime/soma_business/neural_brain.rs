//! 基于 `pkg::neuro` 的流式大脑端口实现
//!
//! 把一次「请求 → 模型 → 终态」的模型调用跑在神经双向通路上：
//! 上层创建 [`NeuralCenter`]，订阅全部信号，把执行端交给协议层（[`BrainChannel`]）；
//! 发送 `Start` 后一边消费订阅（流式增量实时回调）一边守终态，终态到达即返回。
//! 取消令牌翻位时向控制端发 `Cancel`，协议层回填 `Failed(Cancelled)` 后收敛。

use crate::models::brain::Brain;
use crate::models::cortex_types::ThinkResult;
use crate::pkg::RequestContext;
use crate::pkg::neuro::{NeuralCenter, NeuralControl, NeuralExecutor, NeuralFailure, NeuralSignal};
use crate::service::dal::brain::BrainDal;
use crate::service::domain::runtime::soma::{CancelToken, SomaRun};
use crate::service::domain::runtime::soma_business::think::{
    ThinkBrain, ThinkDelta, ThinkError, ThinkRequest, ThinkStreamEvent,
};
use async_trait::async_trait;
use std::sync::Arc;

/// 协议层大脑信道：消费一个神经执行端并把本次调用跑完
///
/// 与 [`BrainDal::think_channel`] 同形，抽成业务端口便于测试替身注入。
#[async_trait]
pub trait BrainChannel: Send + Sync + 'static {
    /// 通过神经执行端完成一次模型调用（读取控制、回填信号）
    async fn think_channel(&self, ctx: RequestContext, executor: NeuralExecutor);
}

/// 基于 [`BrainDal`] 的信道实现（Local Agent 的真实模型调用）
pub struct BrainDalChannel {
    dal: Arc<dyn BrainDal>,
    brain: Brain,
}

impl BrainDalChannel {
    /// 绑定大脑 DAL 与已装配的大脑实体
    pub fn new(dal: Arc<dyn BrainDal>, brain: Brain) -> Self {
        Self { dal, brain }
    }
}

#[async_trait]
impl BrainChannel for BrainDalChannel {
    async fn think_channel(&self, ctx: RequestContext, executor: NeuralExecutor) {
        self.dal.think_channel(ctx, &self.brain, executor).await;
    }
}

/// 流式大脑端口：每次调用创建独立神经中枢与通路
pub struct NeuralBrain {
    channel: Arc<dyn BrainChannel>,
}

impl NeuralBrain {
    /// 绑定协议层信道
    pub fn new(channel: Arc<dyn BrainChannel>) -> Self {
        Self { channel }
    }
}

#[async_trait]
impl ThinkBrain for NeuralBrain {
    async fn stream(
        &self,
        run: &SomaRun,
        request: ThinkRequest,
        on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        let (mut center, executor) = NeuralCenter::new();
        let mut sub = center.subscribe(&[]);
        let control = center.control_sender();
        let channel = self.channel.clone();
        let ctx = run.ctx.clone();
        let driver = tokio::spawn(async move {
            channel.think_channel(ctx, executor).await;
        });
        let start = NeuralControl::Start {
            messages: request.messages,
            tools: request.tools,
            options: request.options,
        };
        if control.send(start).await.is_err() {
            driver.abort();
            return Err(ThinkError::Failed("神经通路控制端已关闭".to_string()));
        }
        let mut center_fut = Box::pin(center.run());
        let mut center_done = false;
        let mut cancel_sent = false;
        let mut outcome: Option<std::result::Result<ThinkResult, NeuralFailure>> = None;
        loop {
            tokio::select! {
                biased;
                maybe = sub.recv() => match maybe {
                    Some(NeuralSignal::Delta { content, reasoning_content }) => {
                        on_event(ThinkStreamEvent::Delta(ThinkDelta {
                            content,
                            reasoning: reasoning_content,
                        }));
                    }
                    Some(NeuralSignal::ToolCallReady(call)) => {
                        on_event(ThinkStreamEvent::ToolCallReady(call));
                    }
                    Some(NeuralSignal::Started { .. }) => {}
                    Some(NeuralSignal::Completed(result)) => {
                        outcome = Some(Ok(result));
                        break;
                    }
                    Some(NeuralSignal::Failed(failure)) => {
                        outcome = Some(Err(failure));
                        break;
                    }
                    None => break,
                },
                _ = cancel.cancelled(), if !cancel_sent => {
                    cancel_sent = true;
                    let _ = control.try_send(NeuralControl::Cancel);
                }
                _ = &mut center_fut, if !center_done => {
                    // 中枢已收敛（终态已派发 / 超时 / 截断）：继续读订阅直到排空
                    center_done = true;
                }
            }
        }
        drop(control);
        driver.abort();
        match outcome {
            Some(Ok(result)) => Ok(result),
            Some(Err(failure)) => Err(classify_failure(&failure)),
            None => Err(ThinkError::Failed("神经通路未返回终态".to_string())),
        }
    }
}

#[cfg(test)]
#[path = "neural_brain_tests.rs"]
mod tests;

/// 把神经通路的失败分类映射成思考契约的失败分类（**保留可重试位**）
///
/// 映射表（与验收判据 R1 两侧一致）：
/// - `Cancelled` → [`ThinkError::Cancelled`]（语义不变）
/// - `Timeout(_)` → [`ThinkError::Transient`]（空闲超时 = 瞬时，可重试）
/// - `Truncated(_)` → [`ThinkError::Failed`]（流截断 / max_tokens 截断：重试不会变好）
/// - `Error(e)` → 带传输层瞬态标记（`transport_error` 打的 `extra["transient"]`）→
///   `Transient`；其余（鉴权 / 400 / 内容过滤 / 限流 / 5xx）→ `Failed`
fn classify_failure(failure: &NeuralFailure) -> ThinkError {
    let reason = failure.to_string();
    match failure {
        NeuralFailure::Cancelled => ThinkError::Cancelled,
        NeuralFailure::Timeout(_) => ThinkError::Transient(reason),
        NeuralFailure::Truncated(_) => ThinkError::Failed(reason),
        NeuralFailure::Error(e) => {
            if crate::pkg::provider::is_transient_error(e) {
                ThinkError::Transient(reason)
            } else {
                ThinkError::Failed(reason)
            }
        }
    }
}
