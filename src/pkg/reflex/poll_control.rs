//! poll task 的节拍控制器：间隔热更新 + 可中断休眠 + 停机自检。
//!
//! ⚠️ 与 [`crate::pkg::aop::core::ProducerLoop`] 的区别：那个按 250ms 切片休眠，
//! 适合分钟级生产者；这里要支持 100ms 级的高频对局，250ms 切片会把间隔拖慢一档，
//! 所以用 `Notify` 做「配置变更立即唤醒」——旁路大脑改产物后，当前这次 sleep 立刻
//! 返回，下一拍就按新间隔跑，不用等旧间隔睡完。
//!
//! 生命周期：实例随会话创建、随会话销毁，不进全局表（runtime_data_bus 红线）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;

/// poll 节拍控制：调用方持 Arc，task 与宿主/监督者共享。
#[derive(Debug)]
pub struct PollControl {
    /// 当前生效间隔（毫秒）。0 = 未启用，task 不拉。
    interval_ms: AtomicU64,
    /// 停机标志：置位后 `sleep` 立即返回 false，task 退出。
    stopped: AtomicBool,
    /// 配置变更 / 停机时唤醒休眠中的 task。
    wake: Notify,
}

impl Default for PollControl {
    fn default() -> Self {
        Self::new()
    }
}

impl PollControl {
    pub fn new() -> Self {
        Self {
            interval_ms: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            wake: Notify::new(),
        }
    }

    /// 当前间隔（毫秒）；0 表示未启用。
    pub fn interval_ms(&self) -> u64 {
        self.interval_ms.load(Ordering::Acquire)
    }

    /// 更新间隔并唤醒休眠中的 task，让新间隔下一拍生效。
    /// 传 0 = 暂停拉取（task 转入长休眠等唤醒，不退出）。
    pub fn update_interval(&self, interval_ms: u64) {
        self.interval_ms.store(interval_ms, Ordering::Release);
        self.wake.notify_one();
    }

    /// 只唤醒休眠中的 task，不改间隔。策略就绪等外部条件变化时用。
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// 是否已停机。
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// 停机：置位 + 唤醒，task 在下一拍自检退出。
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    /// 可中断休眠。返回 `false` = 已停机，调用方应退出循环；
    /// 返回 `true` = 本拍时间到（或配置刚变更需重读），调用方重新读间隔再决定动作。
    ///
    /// ⚠️ 先注册 `notified()` 再判断：避免「更新发生在 sleep 之前却没被唤醒」的竞态——
    /// Notify 的 permit 会保留，即使 notify 先于 await，本次也会立即返回。
    pub async fn sleep(&self) -> bool {
        if self.is_stopped() {
            return false;
        }
        let interval = self.interval_ms();
        // 未启用时不忙轮询：挂长休眠等 update/stop 唤醒。
        let wait = if interval == 0 {
            Duration::from_secs(3600)
        } else {
            Duration::from_millis(interval)
        };

        let notified = self.wake.notified();
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(wait) => {}
        }

        !self.is_stopped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn sleeps_until_interval_elapses_without_change() {
        let ctl = PollControl::new();
        ctl.update_interval(120);
        // 吃掉 update 自身那次 notify，避免误唤醒本次 sleep。
        let _ = ctl.wake.notified().await;

        let started = std::time::Instant::now();
        assert!(ctl.sleep().await);
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "无变更时应按间隔休眠，不被提前唤醒"
        );
    }

    #[tokio::test]
    async fn update_wakes_sleeper() {
        let ctl = Arc::new(PollControl::new());
        ctl.update_interval(60_000);
        // 吃掉更新时那次 notify，再起一个长 sleep。
        let _ = ctl.wake.notified().await;

        let sleeper = Arc::clone(&ctl);
        let handle = tokio::spawn(async move { sleeper.sleep().await });

        tokio::time::sleep(Duration::from_millis(20)).await;
        ctl.update_interval(100);
        assert_eq!(ctl.interval_ms(), 100);

        let returned = tokio::time::timeout(Duration::from_millis(500), handle)
            .await
            .expect("配置变更应立即唤醒 sleeper")
            .expect("task 不 panic");
        assert!(returned, "非停机状态下唤醒返回 true");
    }

    #[tokio::test]
    async fn stop_wakes_sleeper_and_returns_false() {
        let ctl = Arc::new(PollControl::new());
        ctl.update_interval(60_000);
        let _ = ctl.wake.notified().await;

        let sleeper = Arc::clone(&ctl);
        let handle = tokio::spawn(async move { sleeper.sleep().await });

        tokio::time::sleep(Duration::from_millis(20)).await;
        ctl.stop();

        let returned = tokio::time::timeout(Duration::from_millis(500), handle)
            .await
            .expect("停机应立即唤醒 sleeper")
            .expect("task 不 panic");
        assert!(!returned, "停机状态下返回 false");
        assert!(ctl.is_stopped());
    }

    #[tokio::test]
    async fn zero_interval_does_not_busy_loop() {
        let ctl = Arc::new(PollControl::new());
        ctl.update_interval(0);
        let _ = ctl.wake.notified().await;
        let sleeper = Arc::clone(&ctl);
        let handle = tokio::spawn(async move { sleeper.sleep().await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_finished(), "未启用时应挂长休眠，不忙轮询");
        ctl.stop();
        assert!(!handle.await.expect("task 不 panic"));
    }
}
