//! Run 收件箱：双队列（无损优先 + 可覆盖），有界、保序、非阻塞写入
//!
//! 一个 Run 一个收件箱、单消费者（会话）。写入侧永不等待：
//! - [`Delivery::Lossless`] 进优先队列（工具结果、控制信号）：不覆盖已有条目，
//!   满时返回 [`InboxPush::Rejected`] 并计数，由中枢告知投递方，绝不静默丢弃；
//! - [`Delivery::Latest`] 进普通队列（外部输入、帧批）：满时覆盖最旧一条并计数，
//!   让慢会话只保留最新、不反压中枢。
//!
//! 消费顺序：优先队列整体先于普通队列出队；两队列各自保序。

use super::signal::Delivery;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// 写入结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxPush {
    /// 已入队
    Queued,
    /// 已满，覆盖了普通队列最旧一条后入队
    DroppedOldest,
    /// 无损队列已满，未入队（不覆盖已有信号）
    Rejected,
    /// 收件箱已关闭，未入队
    Closed,
}

struct InboxInner<S> {
    state: Mutex<InboxState<S>>,
    notify: Notify,
}

struct InboxState<S> {
    /// 无损队列：优先消费，满则拒绝
    priority: VecDeque<S>,
    /// 普通队列：满则覆盖最旧
    regular: VecDeque<S>,
    regular_capacity: usize,
    lossless_capacity: usize,
    closed: bool,
    overflowed: u64,
    rejected: u64,
    /// 会话经 `recv` / `try_recv` 真实取走的信号条数（`drain` 不计：那是中枢在
    /// 会话返回后回收剩余信号，不是会话消费）。用于识别「零消费会话」——
    /// 它会触发中枢 re-submit 自激（见 `system.rs` 的 `MAX_ZERO_CONSUME_RESUBMIT_STREAK`）。
    consumed: u64,
}

impl<S> InboxState<S> {
    fn pop_next(&mut self) -> Option<S> {
        let popped = self
            .priority
            .pop_front()
            .or_else(|| self.regular.pop_front());
        if popped.is_some() {
            self.consumed += 1;
        }
        popped
    }

    fn is_empty(&self) -> bool {
        self.priority.is_empty() && self.regular.is_empty()
    }
}

/// 有界收件箱句柄（写侧 / 读侧共享同一实例；会话侧单消费者）
pub struct RunInbox<S> {
    inner: Arc<InboxInner<S>>,
}

impl<S> Clone for RunInbox<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<S: Send> RunInbox<S> {
    /// 创建收件箱（普通队列 / 无损队列容量至少为 1）
    pub(crate) fn new(regular_capacity: usize, lossless_capacity: usize) -> Self {
        let regular_capacity = regular_capacity.max(1);
        let lossless_capacity = lossless_capacity.max(1);
        Self {
            inner: Arc::new(InboxInner {
                state: Mutex::new(InboxState {
                    priority: VecDeque::with_capacity(lossless_capacity),
                    regular: VecDeque::with_capacity(regular_capacity),
                    regular_capacity,
                    lossless_capacity,
                    closed: false,
                    overflowed: 0,
                    rejected: 0,
                    consumed: 0,
                }),
                notify: Notify::new(),
            }),
        }
    }

    /// 非阻塞写入：按信号声明的投递策略选择队列
    ///
    /// - `Lossless`：满时返回 [`InboxPush::Rejected`]，不覆盖已有信号；
    /// - `Latest`：满时覆盖普通队列最旧一条，返回 [`InboxPush::DroppedOldest`]。
    pub fn push(&self, signal: S, delivery: Delivery) -> InboxPush {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return InboxPush::Closed;
        }
        let outcome = match delivery {
            Delivery::Lossless => {
                if state.priority.len() >= state.lossless_capacity {
                    state.rejected += 1;
                    return InboxPush::Rejected;
                }
                state.priority.push_back(signal);
                InboxPush::Queued
            }
            Delivery::Latest => {
                let dropped = if state.regular.len() >= state.regular_capacity {
                    state.regular.pop_front();
                    state.overflowed += 1;
                    true
                } else {
                    false
                };
                state.regular.push_back(signal);
                if dropped {
                    InboxPush::DroppedOldest
                } else {
                    InboxPush::Queued
                }
            }
        };
        drop(state);
        self.inner.notify.notify_one();
        outcome
    }

    /// 非阻塞取一条（无损队列优先）
    pub fn try_recv(&self) -> Option<S> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pop_next()
    }

    /// 取出当前全部排队信号（无损队列在前，各自保序）
    pub fn drain(&self) -> Vec<S> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<S> = state.priority.drain(..).collect();
        out.extend(state.regular.drain(..));
        out
    }

    /// 等待下一条信号；收件箱关闭且排空后返回 `None`
    pub async fn recv(&self) -> Option<S> {
        loop {
            {
                let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(signal) = state.pop_next() {
                    return Some(signal);
                }
                if state.closed {
                    return None;
                }
            }
            self.inner.notify.notified().await;
        }
    }

    /// 关闭收件箱：唤醒等待者，后续 `push` 返回 [`InboxPush::Closed`]
    pub fn close(&self) {
        {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
        }
        // 单消费者下使用 notify_one：无等待者时留下 permit，避免丢唤醒
        self.inner.notify.notify_one();
    }

    /// 是否已关闭
    pub fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    /// 当前排队总长度（无损 + 普通）
    pub fn len(&self) -> usize {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.priority.len() + state.regular.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.is_empty()
    }

    /// 普通队列累计覆盖最旧的次数
    pub fn overflowed(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .overflowed
    }

    /// 无损队列累计拒绝入队的次数
    pub fn rejected(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rejected
    }

    /// 会话经 `recv` / `try_recv` 真实消费的信号条数（`drain` 不计）
    ///
    /// 中枢在会话返回后对比「消费数是否增长」识别零消费会话（它会触发
    /// re-submit 自激），见 `system.rs::MAX_ZERO_CONSUME_RESUBMIT_STREAK`。
    pub fn consumed(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .consumed
    }
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
