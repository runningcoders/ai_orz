//! 神经信号路由控制器：声明式订阅表 + 按类型分发
//!
//! 中枢雏形的核心：路由表只声明「哪类信号送往哪些订阅者」，不认识任何业务。
//! 分发是同步、非阻塞的：每个订阅者持有独立邮箱，慢订阅者只会积压自己的
//! 队列（增量合并、关键信号有界、超限熔断），不会拖累中枢与其它订阅者。
//! 订阅必须在中枢启动前注册完，避免运行期增删带来的竞态与终态漏投。

use super::mailbox::{self, MAX_PENDING_SIGNALS, SignalSink, SignalSource};
use super::signal::{NeuralSignal, SignalKind};

/// 订阅句柄：单向信号流，排空且上游关闭后返回 `None`
pub struct NeuralSubscription {
    source: SignalSource,
}

impl NeuralSubscription {
    /// 接收下一条信号；上游关闭且排空后返回 `None`
    pub async fn recv(&mut self) -> Option<NeuralSignal> {
        self.source.recv().await
    }

    /// 非阻塞接收（测试 / 批量排空用）
    pub fn try_recv(&mut self) -> Option<NeuralSignal> {
        self.source.try_recv()
    }

    /// 订阅者积压的关键信号超限被熔断时为 `true`（此后不再有信号）
    pub fn is_overflowed(&self) -> bool {
        self.source.is_overflowed()
    }
}

/// 一条订阅路由：`kinds` 为空表示订阅全部信号
struct Route {
    kinds: Vec<SignalKind>,
    sink: SignalSink,
}

impl Route {
    fn matches(&self, kind: SignalKind) -> bool {
        self.kinds.is_empty() || self.kinds.contains(&kind)
    }
}

/// 路由控制器：按 [`SignalKind`] 把信号分发给多个订阅者
#[derive(Default)]
pub struct NeuralRouter {
    routes: Vec<Route>,
}

impl NeuralRouter {
    /// 创建空路由表
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册订阅者；`kinds` 为空表示订阅全部信号
    pub fn subscribe(&mut self, kinds: &[SignalKind]) -> NeuralSubscription {
        self.subscribe_with_capacity(kinds, MAX_PENDING_SIGNALS)
    }

    /// 指定关键信号积压上限注册订阅者（熔断测试用）
    pub(crate) fn subscribe_with_capacity(
        &mut self,
        kinds: &[SignalKind],
        capacity: usize,
    ) -> NeuralSubscription {
        let (sink, source) = mailbox::channel(capacity);
        self.routes.push(Route {
            kinds: kinds.to_vec(),
            sink,
        });
        NeuralSubscription { source }
    }

    /// 当前订阅者数量
    pub fn subscriber_count(&self) -> usize {
        self.routes.len()
    }

    /// 分发一条信号给所有匹配的订阅者（同步、永不阻塞）
    ///
    /// 增量在各自邮箱内合并；关键信号无损直到达到该订阅者上限后熔断；
    /// 读端已消失的订阅者会被清理。终态投递后清空路由表。
    pub fn dispatch(&mut self, signal: NeuralSignal) {
        let kind = signal.kind();
        let terminal = kind.is_terminal();
        let mut dead = Vec::new();
        for (idx, route) in self.routes.iter().enumerate() {
            if !route.matches(kind) {
                continue;
            }
            if !route.sink.push(signal.clone()) {
                dead.push(idx);
            }
        }
        for idx in dead.into_iter().rev() {
            self.routes.remove(idx);
        }
        if terminal {
            self.routes.clear();
        }
    }
}

#[cfg(test)]
#[path = "router_tests.rs"]
mod tests;
