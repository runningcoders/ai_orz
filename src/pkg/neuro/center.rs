//! 神经中枢（最小可用基线）：通路 + 路由 + 信号泵
//!
//! 中枢不认识业务，只负责「接信号 → 按路由表广播 → 守终态」。
//! 分发与回填全程非阻塞：慢订阅者只会积压自己的邮箱（增量合并、关键信号
//! 有界熔断），不会反压阅读流，也不拖累其它订阅者。
//!
//! **超时归属（⚠️ 单点原则）**：空闲判定**只**在协议层
//! （`consume_think_stream_with` 的相邻 SSE chunk 间隔）一处生效 —— 那里量的是
//! 「流在不在动」，任何字节到达（含只有 `tool_calls[].function.arguments` 分片的
//! chunk）都能续命。中枢**不再自设 idle 看门狗**：
//! - 中枢量的是「上层收到多少信号」，不是「SSE chunk 在到」；用它计时会在长工具参数流
//!   （content / reasoning 均空、`emit_delta` 直接 drop）与 non_stream（全程无信号）下
//!   误杀仍在正常运行的流（这正是 2026-12 「神经通路超时」回归的根因）；
//! - 中枢保留的兜底只有两条：执行端在终态前关闭 → `Failed(Truncated)`（`recv_signal`
//!   返回 `None`）；真挂死 → 协议层 idle（`LLM_STREAM_IDLE_TIMEOUT`）+ HTTP 总时长
//!   `.timeout(LLM_STREAM_TOTAL_TIMEOUT)`（同源 MAX_TIMEOUT，600s）。
//!
//! 想在中枢再放第二个计时器前，先读上面两条：除非它能回答「凭什么比协议层知道得更多」。

use super::path::{NeuralEndpoint, NeuralExecutor, NeuralPath};
use super::router::{NeuralRouter, NeuralSubscription};
use super::signal::{NeuralControl, NeuralFailure, NeuralSignal, SignalKind};
use crate::models::cortex_types::ThinkResult;
use tokio::sync::mpsc;

/// 神经中枢实例：per-call 创建，沿调用链显式传递（禁全局 run_id 注册表）
pub struct NeuralCenter {
    endpoint: NeuralEndpoint,
    router: NeuralRouter,
}

impl NeuralCenter {
    /// 创建中枢与配套执行端；执行端交给协议层，中枢留在上层
    pub fn new() -> (Self, NeuralExecutor) {
        Self::with_capacity(super::mailbox::MAX_PENDING_SIGNALS)
    }

    /// 指定通路邮箱关键信号上限（压测 / 熔断测试用）
    pub(crate) fn with_capacity(capacity: usize) -> (Self, NeuralExecutor) {
        let (endpoint, executor) = NeuralPath::split_with_capacity(capacity);
        (
            Self {
                endpoint,
                router: NeuralRouter::new(),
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
    /// - **不做空闲判定**：只等终态（空闲归属协议层，见模块级注释）；
    /// - **执行端早退**：未发终态就关闭 → 补广播 `Failed(Truncated)`；
    /// - **终态收敛**：恰好投递一次终态，此后清空路由表并退出；
    /// - **失败可区分**：返回 `Err(NeuralFailure)`，取消 / 截断 / 协议错误不混淆。
    pub async fn run(mut self) -> std::result::Result<ThinkResult, NeuralFailure> {
        loop {
            let signal = match self.endpoint.recv_signal().await {
                Some(signal) => signal,
                None => {
                    let failure = NeuralFailure::Truncated("执行端在终态前关闭".to_string());
                    self.router.dispatch(NeuralSignal::Failed(failure.clone()));
                    return Err(failure);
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
