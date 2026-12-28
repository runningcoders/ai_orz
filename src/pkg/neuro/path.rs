//! 神经通路：上层与协议层之间的一对双向通道
//!
//! 上层调用 [`NeuralPath::split`] 拿到 [`NeuralEndpoint`]（发控制、收信号），
//! 把 [`NeuralExecutor`] 交给协议层（读控制、回填信号）。
//! 下行信号走 `mailbox`：写入侧永不阻塞、增量合并、关键信号无损；
//! 执行端可拆为 [`NeuralControlRx`] 与 [`NeuralSignalTx`] 两个独立句柄，
//! 让协议层在读取消控制的同时回填信号，互不争用借用。

use super::mailbox::{self, MAX_PENDING_SIGNALS, SignalSink, SignalSource};
use super::signal::{NeuralControl, NeuralSignal};
use tokio::sync::mpsc;

/// 双向通路：一次性拆成上层端与执行端
pub struct NeuralPath;

impl NeuralPath {
    /// 创建并拆成一对双向通道（下行邮箱关键信号上限取默认值）
    pub fn split() -> (NeuralEndpoint, NeuralExecutor) {
        Self::split_with_capacity(MAX_PENDING_SIGNALS)
    }

    /// 指定关键信号积压上限（压测 / 熔断路径测试用）
    pub(crate) fn split_with_capacity(capacity: usize) -> (NeuralEndpoint, NeuralExecutor) {
        let (control_tx, control_rx) = mpsc::channel(4);
        let (signal_tx, signal_rx) = mailbox::channel(capacity);
        (
            NeuralEndpoint {
                control_tx,
                signal_rx,
            },
            NeuralExecutor {
                control_rx: NeuralControlRx(control_rx),
                signal_tx: NeuralSignalTx { sink: signal_tx },
            },
        )
    }
}

/// 上层端：下发控制信号、接收回填信号
pub struct NeuralEndpoint {
    control_tx: mpsc::Sender<NeuralControl>,
    signal_rx: SignalSource,
}

impl NeuralEndpoint {
    /// 下发一条控制信号；控制通道关闭时返回 `Err`
    pub async fn send_control(
        &self,
        control: NeuralControl,
    ) -> Result<(), mpsc::error::SendError<NeuralControl>> {
        self.control_tx.send(control).await
    }

    /// 请求立即中断在飞处理
    pub async fn cancel(&self) -> Result<(), mpsc::error::SendError<NeuralControl>> {
        self.send_control(NeuralControl::Cancel).await
    }

    /// 取一份控制信号发送句柄（供外部看门狗 / 多源取消使用）
    pub fn control_sender(&self) -> mpsc::Sender<NeuralControl> {
        self.control_tx.clone()
    }

    /// 接收下一条神经信号；执行端已关闭且排空后返回 `None`
    pub async fn recv_signal(&mut self) -> Option<NeuralSignal> {
        self.signal_rx.recv().await
    }
}

/// 协议层控制接收端：读取上层下发的控制信号
pub struct NeuralControlRx(mpsc::Receiver<NeuralControl>);

impl NeuralControlRx {
    /// 读取下一条控制信号；上层已 drop 控制端时返回 `None`
    pub async fn recv(&mut self) -> Option<NeuralControl> {
        self.0.recv().await
    }

    /// 关闭控制接收端（终态发出后调用，使后续控制下发立即失败）
    pub fn close(&mut self) {
        self.0.close();
    }
}

/// 协议层信号发送端：可 Clone，写入永不阻塞，供流式消费回调独立持有
#[derive(Clone)]
pub struct NeuralSignalTx {
    sink: SignalSink,
}

impl NeuralSignalTx {
    /// 回填展示增量；相邻增量自动合并，不会丢字
    pub fn emit_delta(&self, content: String, reasoning_content: String) {
        if content.is_empty() && reasoning_content.is_empty() {
            return;
        }
        let _ = self.sink.push(NeuralSignal::Delta {
            content,
            reasoning_content,
        });
    }

    /// 回填阶段信号（如 `Started` / `ToolCallReady`）；无损保序，除非邮箱已关闭/熔断
    pub fn emit_stage(&self, signal: NeuralSignal) {
        if signal.is_terminal() || signal.is_droppable() {
            return;
        }
        let _ = self.sink.push(signal);
    }

    /// 回填终态；恰好一次，发出后所有后续写入一律拒绝
    pub fn emit_terminal(&self, signal: NeuralSignal) -> bool {
        if !signal.is_terminal() {
            return false;
        }
        self.sink.push(signal)
    }

    /// 是否已写入终态（或写端已全部释放）
    pub fn is_closed(&self) -> bool {
        self.sink.is_closed()
    }
}

/// 协议层执行端：读取控制信号、回填神经信号
pub struct NeuralExecutor {
    control_rx: NeuralControlRx,
    signal_tx: NeuralSignalTx,
}

impl NeuralExecutor {
    /// 拆成两个独立句柄（读控制与发信号可同时借用）
    pub fn into_parts(self) -> (NeuralControlRx, NeuralSignalTx) {
        (self.control_rx, self.signal_tx)
    }

    /// 读取下一条控制信号；上层已 drop 控制端时返回 `None`
    pub async fn recv_control(&mut self) -> Option<NeuralControl> {
        self.control_rx.recv().await
    }

    /// 取信号发送端句柄
    pub fn signal_tx(&self) -> &NeuralSignalTx {
        &self.signal_tx
    }

    /// 关闭控制接收端
    pub fn close_control(&mut self) {
        self.control_rx.close();
    }

    /// 同步回填展示增量
    pub fn emit_delta(&self, content: String, reasoning_content: String) {
        self.signal_tx.emit_delta(content, reasoning_content);
    }

    /// 同步回填一条信号：增量为合并写入，阶段无损，终态恰好一次并关闭控制端
    pub fn emit(&mut self, signal: NeuralSignal) -> bool {
        if signal.is_terminal() {
            self.control_rx.close();
            return self.signal_tx.emit_terminal(signal);
        }
        if let NeuralSignal::Delta {
            content,
            reasoning_content,
        } = signal
        {
            self.signal_tx.emit_delta(content, reasoning_content);
            return true;
        }
        self.signal_tx.emit_stage(signal);
        true
    }
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
