//! 神经中枢（最小可用基线）：通路 + 路由 + 信号泵
//!
//! 中枢不认识业务，只负责「接信号 → 按路由表广播 → 守终态与超时」。
//! 分发与回填全程非阻塞：慢订阅者只会积压自己的邮箱（增量合并、关键信号
//! 有界熔断），不会反压阅读流，也不拖累其它订阅者。
//! 总时长硬上限由协议层 HTTP `.timeout()` 负责（与现有 `LLM_STREAM_TOTAL_TIMEOUT`
//! 同源），中枢只守相邻信号空闲超时，避免两处总时长口径漂移。

use super::path::{NeuralEndpoint, NeuralExecutor, NeuralPath};
use super::router::{NeuralRouter, NeuralSubscription};
use super::signal::{NeuralControl, NeuralFailure, NeuralSignal, SignalKind};
use crate::models::cortex_types::ThinkResult;
use crate::pkg::http::presets;
use std::time::Duration;
use tokio::sync::mpsc;

/// 神经中枢实例：per-call 创建，沿调用链显式传递（禁全局 run_id 注册表）
pub struct NeuralCenter {
    endpoint: NeuralEndpoint,
    router: NeuralRouter,
    idle_timeout: Duration,
}

impl NeuralCenter {
    /// 创建中枢与配套执行端；执行端交给协议层，中枢留在上层
    pub fn new() -> (Self, NeuralExecutor) {
        Self::with_idle_timeout(presets::LLM_STREAM_IDLE_TIMEOUT)
    }

    /// 自定义空闲超时创建中枢（与流空闲超时同口径）
    pub fn with_idle_timeout(idle_timeout: Duration) -> (Self, NeuralExecutor) {
        Self::with_capacity(super::mailbox::MAX_PENDING_SIGNALS, idle_timeout)
    }

    /// 指定通路邮箱关键信号上限（压测 / 熔断测试用）
    pub(crate) fn with_capacity(capacity: usize, idle_timeout: Duration) -> (Self, NeuralExecutor) {
        let (endpoint, executor) = NeuralPath::split_with_capacity(capacity);
        (
            Self {
                endpoint,
                router: NeuralRouter::new(),
                idle_timeout,
            },
            executor,
        )
    }

    /// 注册订阅者；`kinds` 为空表示订阅全部信号，须在 [`Self::run`] 前完成
    pub fn subscribe(&mut self, kinds: &[SignalKind]) -> NeuralSubscription {
        self.router.subscribe(kinds)
    }

    /// 指定积压上限注册订阅者（熔断测试用）
    #[cfg(test)]
    pub(crate) fn subscribe_with_capacity(
        &mut self,
        kinds: &[SignalKind],
        capacity: usize,
    ) -> NeuralSubscription {
        self.router.subscribe_with_capacity(kinds, capacity)
    }

    /// 下发取消信号；执行端应中断下游并回填 `Failed(Cancelled)`
    pub async fn cancel(&self) {
        let _ = self.endpoint.cancel().await;
    }

    /// 取一份控制信号发送句柄（供外部看门狗 / 多源取消使用）
    pub fn control_sender(&self) -> mpsc::Sender<NeuralControl> {
        self.endpoint.control_sender()
    }

    /// 驱动信号泵直至终态
    ///
    /// 高可用基线：
    /// - **空闲超时**：超过 `idle_timeout` 无新信号 → 发 `Cancel` 并广播 `Failed(Timeout)`；
    /// - **执行端早退**：未发终态就关闭 → 补广播 `Failed(Truncated)`；
    /// - **终态收敛**：恰好投递一次终态，此后清空路由表并退出；
    /// - **失败可区分**：返回 `Err(NeuralFailure)`，取消 / 超时 / 截断 / 协议错误不混淆。
    pub async fn run(mut self) -> std::result::Result<ThinkResult, NeuralFailure> {
        loop {
            let next = tokio::time::timeout(self.idle_timeout, self.endpoint.recv_signal()).await;
            let signal = match next {
                Ok(Some(signal)) => signal,
                Ok(None) => {
                    let failure = NeuralFailure::Truncated("执行端在终态前关闭".to_string());
                    self.router.dispatch(NeuralSignal::Failed(failure.clone()));
                    return Err(failure);
                }
                Err(_) => {
                    let _ = self.endpoint.cancel().await;
                    self.router
                        .dispatch(NeuralSignal::Failed(NeuralFailure::Timeout));
                    return Err(NeuralFailure::Timeout);
                }
            };
            match signal {
                NeuralSignal::Completed(result) => {
                    self.router
                        .dispatch(NeuralSignal::Completed(result.clone()));
                    return Ok(result);
                }
                NeuralSignal::Failed(failure) => {
                    self.router.dispatch(NeuralSignal::Failed(failure.clone()));
                    return Err(failure);
                }
                other => self.router.dispatch(other),
            }
        }
    }
}

#[cfg(test)]
#[path = "center_tests.rs"]
mod tests;
