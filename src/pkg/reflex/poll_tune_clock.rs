//! 关键帧触发的小脑 poll 调参节流时钟（会话内私有句柄，不进全局表）。
//!
//! 用法：domain 判定本帧是**变化帧或判定帧**后才调 [`ReflexPollTuneClock::tick`]；
//! 抽样帧（普通规则集直返、无变化、无需反思）根本不问小脑——高频对局里这类帧
//! 占绝大多数，若按采样间隔兜底仍会持续制造 LLM 往返。
//!
//! 触发门槛与 1 分钟最小间隔都必须由调用方/本句柄共同守住：一次小脑调用是 LLM
//! 往返，poll 调参本身不能比游戏动作还贵。间隔取分钟级，是因为调参只在「阶段切换」
//! 时才有价值，每分钟一次足以覆盖；高频心跳帧不应触发。

use super::poll_tuning::{
    DEFAULT_POLL_TUNE_MIN_GAP_MS, MAX_POLL_TUNE_GAP_MS, MIN_POLL_TUNE_GAP_MS,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 默认判断间隔：1 分钟。产物 `poll_tune.min_gap_ms` 可覆盖。
pub const POLL_TUNE_KEY_FRAME_INTERVAL: Duration =
    Duration::from_millis(DEFAULT_POLL_TUNE_MIN_GAP_MS);

#[derive(Debug)]
pub struct ReflexPollTuneClock {
    last: Arc<Mutex<Option<Instant>>>,
}

/// `ReflexTraceContext` 派生 `PartialEq/Eq`：时钟按句柄身份比较（与变化检测器同口径）。
impl PartialEq for ReflexPollTuneClock {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.last, &other.last)
    }
}

impl Eq for ReflexPollTuneClock {}

impl Default for ReflexPollTuneClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ReflexPollTuneClock {
    pub fn new() -> Self {
        Self {
            last: Arc::new(Mutex::new(None)),
        }
    }

    /// 本次是否放行调参判断。**只对需要判的场景 / 帧调用**，抽样帧不调。
    ///
    /// 首帧恒放行（进入场景时先定一次节奏）；之后在 `min_gap_ms` 内不再判——
    /// 「两次判断不能过近」，避免高频变化每秒制造一次 LLM 往返或反复改间隔。
    /// 传产物声明的间隔，钳到 [5s, 10min]；不传走默认 1 分钟。
    pub fn tick_with(&self, min_gap_ms: Option<u64>) -> bool {
        let gap = min_gap_ms
            .unwrap_or(DEFAULT_POLL_TUNE_MIN_GAP_MS)
            .clamp(MIN_POLL_TUNE_GAP_MS, MAX_POLL_TUNE_GAP_MS);
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let due = guard.is_none_or(|last| now.duration_since(last) >= Duration::from_millis(gap));
        if due {
            *guard = Some(now);
        }
        due
    }

    /// 默认间隔（1 分钟）的判断闸。
    pub fn tick(&self) -> bool {
        self.tick_with(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_tick_always_due() {
        let clock = ReflexPollTuneClock::new();
        assert!(clock.tick());
        assert!(!clock.tick(), "首帧后立即问小脑不该再放行");
    }

    #[test]
    fn key_frames_still_throttled_by_one_minute() {
        let clock = ReflexPollTuneClock::new();
        assert!(clock.tick(), "首帧放行并立基线");
        assert!(!clock.tick(), "1 分钟未到，即使连续变化帧也不问小脑");
    }

    #[test]
    fn interval_matches_design() {
        assert_eq!(POLL_TUNE_KEY_FRAME_INTERVAL, Duration::from_secs(60));
    }
}
