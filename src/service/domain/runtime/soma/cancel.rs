//! Run 级取消令牌

use std::sync::Arc;
use tokio::sync::watch;

struct CancelInner {
    tx: watch::Sender<bool>,
    rx: watch::Receiver<bool>,
}

/// 可克隆的取消原语：`cancel` 即时翻位并唤醒所有 `cancelled()` 等待者
///
/// 取消不占信号队列，是独立于收件箱的即时控制通道；翻位后不可逆。
#[derive(Clone)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

impl CancelToken {
    /// 创建未取消的令牌
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            inner: Arc::new(CancelInner { tx, rx }),
        }
    }

    /// 翻转取消位（幂等）
    pub fn cancel(&self) {
        let _ = self.inner.tx.send(true);
    }

    /// 是否已取消
    pub fn is_cancelled(&self) -> bool {
        *self.inner.rx.borrow()
    }

    /// 等待取消（已取消则立即返回）
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut rx = self.inner.rx.clone();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "cancel_tests.rs"]
mod tests;
