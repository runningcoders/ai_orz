//! Run 级取消令牌

use std::fmt;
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

/// 手写 `Debug`：令牌常挂在 [`SomaRun`](super::run::SomaRun) 上（`derive(Debug)`），
/// 只输出「是否已取消」，不暴露 `watch` 内部形态。
impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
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
