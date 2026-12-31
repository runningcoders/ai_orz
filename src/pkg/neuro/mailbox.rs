//! 神经信号邮箱：无损、保序、合并增量、写入侧永不阻塞
//!
//! 传统「有界队列 + 满则丢弃/阻塞」在神经信号场景里两头都不可接受：
//! - 丢弃阶段信号（工具调用意图）或终态会破坏业务语义；
//! - 阻塞写入会把慢订阅者/慢消费端反压回模型读流，拖累整条链路。
//!
//! 本邮箱的契约：
//! 1. **写入侧永不等待**：`push` 只做一次短临界区操作，可同步调用；
//! 2. **增量合并而非丢弃**：相邻 `Delta` 合并成一条（文本按到达顺序拼接），
//!    条数受「关键信号数 + 1」约束，不会无界增长，也不会丢字；
//! 3. **阶段信号 / 终态无损保序**：与 `Delta` 共用同一条有序队列，终态之后拒绝一切写入
//!    （恰好一次终态）；若订阅者积压的关键信号超过上限，视为该订阅者故障并**熔断**
//!    （标记 overflowed 并关闭队列），不丢其它订阅者、不阻塞生产者；
//! 4. **内存上界**：关键信号 ≤ `capacity`，`Delta` 条目 ≤ 关键信号条目 + 1。

use super::signal::NeuralSignal;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// 单个订阅者允许积压的关键信号（阶段 + 终态）上限
pub(crate) const MAX_PENDING_SIGNALS: usize = 1024;

struct DeltaBuffer {
    content: String,
    reasoning: String,
}

enum Entry {
    Signal(NeuralSignal),
    Delta(DeltaBuffer),
}

impl Entry {
    fn into_signal(self) -> NeuralSignal {
        match self {
            Self::Signal(s) => s,
            Self::Delta(d) => NeuralSignal::Delta {
                content: d.content,
                reasoning_content: d.reasoning,
            },
        }
    }
}

struct State {
    entries: VecDeque<Entry>,
    pending_signals: usize,
    /// 终态已写入或全部写端已释放：读侧排空队列后返回 `None`
    closed: bool,
    /// 读侧已释放：写侧直接忽略，不再堆积
    consumer_gone: bool,
    /// 关键信号积压超限被熔断
    overflowed: bool,
}

struct Inner {
    state: Mutex<State>,
    notify: Notify,
    capacity: usize,
    producers: std::sync::atomic::AtomicUsize,
}

/// 写端：可克隆、永不阻塞。全部写端释放时自动关闭邮箱。
pub(crate) struct SignalSink {
    inner: Arc<Inner>,
}

impl Clone for SignalSink {
    fn clone(&self) -> Self {
        self.inner
            .producers
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Drop for SignalSink {
    fn drop(&mut self) {
        if self
            .inner
            .producers
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
            == 1
        {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            drop(state);
            self.inner.notify.notify_one();
        }
    }
}

impl SignalSink {
    /// 尝试写入一条信号；返回是否被接受（读端已消失 / 已终态 / 已熔断时拒绝）
    pub(crate) fn push(&self, signal: NeuralSignal) -> bool {
        let is_terminal = signal.is_terminal();
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.consumer_gone {
            return false;
        }
        if let NeuralSignal::Delta {
            content,
            reasoning_content,
        } = signal
        {
            // 增量合并到最后一条：队尾是 Delta 则追加文本，否则新开一条
            if let Some(Entry::Delta(buf)) = state.entries.back_mut() {
                buf.content.push_str(&content);
                buf.reasoning.push_str(&reasoning_content);
            } else {
                state.entries.push_back(Entry::Delta(DeltaBuffer {
                    content,
                    reasoning: reasoning_content,
                }));
            }
            drop(state);
            self.inner.notify.notify_one();
            return true;
        }
        // 关键信号（阶段 / 终态）无损：终态必须送达，阶段信号超限才熔断
        if !is_terminal && state.pending_signals >= self.inner.capacity {
            state.overflowed = true;
            state.closed = true;
            drop(state);
            self.inner.notify.notify_one();
            return false;
        }
        state.pending_signals += 1;
        if is_terminal {
            state.closed = true;
        }
        state.entries.push_back(Entry::Signal(signal));
        drop(state);
        self.inner.notify.notify_one();
        true
    }

    /// 写端是否已关闭（终态已写入 / 全部写端释放）
    pub(crate) fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }
}

/// 读端：单消费者，排空后若已关闭返回 `None`
pub(crate) struct SignalSource {
    inner: Arc<Inner>,
}

impl Drop for SignalSource {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.consumer_gone = true;
    }
}

impl SignalSource {
    fn pop(&self) -> Option<NeuralSignal> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.entries.pop_front()?;
        if matches!(entry, Entry::Signal(_)) {
            state.pending_signals = state.pending_signals.saturating_sub(1);
        }
        Some(entry.into_signal())
    }

    fn is_done(&self) -> bool {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed && state.entries.is_empty()
    }

    /// 阻塞读取下一条信号；邮箱关闭且排空后返回 `None`
    pub(crate) async fn recv(&mut self) -> Option<NeuralSignal> {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // 必须在检查状态前注册兴趣，避免检查与 await 之间丢唤醒
            notified.as_mut().enable();
            if let Some(signal) = self.pop() {
                return Some(signal);
            }
            if self.is_done() {
                return None;
            }
            notified.await;
        }
    }

    /// 非阻塞读取（测试 / 批量排空用）
    pub(crate) fn try_recv(&mut self) -> Option<NeuralSignal> {
        self.pop()
    }

    pub(crate) fn is_overflowed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .overflowed
    }

    /// 仅用于测试：当前待处理的条目数
    #[cfg(test)]
    pub(crate) fn pending_entries(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }
}

/// 创建一对邮箱；`capacity` 为关键信号积压上限（至少 1）
pub(crate) fn channel(capacity: usize) -> (SignalSink, SignalSource) {
    let inner = Arc::new(Inner {
        state: Mutex::new(State {
            entries: VecDeque::new(),
            pending_signals: 0,
            closed: false,
            consumer_gone: false,
            overflowed: false,
        }),
        notify: Notify::new(),
        capacity: capacity.max(1),
        producers: std::sync::atomic::AtomicUsize::new(1),
    });
    (
        SignalSink {
            inner: Arc::clone(&inner),
        },
        SignalSource { inner },
    )
}

#[cfg(test)]
#[path = "mailbox_tests.rs"]
mod tests;
