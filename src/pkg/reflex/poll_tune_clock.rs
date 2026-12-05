//! 关键帧触发的小脑 poll 调参节流时钟（会话内私有句柄，不进全局表）。
//!
//! 用法：domain 判定本帧是**变化帧或判定帧**后才调 [`ReflexPollTuneClock::tick`]；
//! 抽样帧（普通规则集直返、无变化、无需反思）根本不问小脑——高频对局里这类帧
//! 占绝大多数，若按采样间隔兜底仍会持续制造 LLM 往返。
//!
//! 触发门槛与 1 秒最小间隔都必须由调用方/本句柄共同守住：一次小脑调用是 LLM
//! 往返，poll 调参本身不能比游戏动作还贵。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 关键帧（变化 / 判定）的小脑调参最小间隔。
pub const POLL_TUNE_KEY_FRAME_INTERVAL: Duration = Duration::from_secs(1);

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

    /// 本次是否放行小脑调参。**只对变化帧 / 判定帧调用**，抽样帧不调。
    ///
    /// 首帧恒放行（进入场景时先定一次节奏）；之后 1 秒内不再问，避免高频变化
    /// 把快通道拖成 LLM 往返。
    pub fn tick(&self) -> bool {
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let due = guard.is_none_or(|last| now.duration_since(last) >= POLL_TUNE_KEY_FRAME_INTERVAL);
        if due {
            *guard = Some(now);
        }
        due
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
    fn key_frames_still_throttled_by_one_second() {
        let clock = ReflexPollTuneClock::new();
        assert!(clock.tick(), "首帧放行并立基线");
        assert!(!clock.tick(), "1 秒未到，即使连续变化帧也不问小脑");
    }

    #[test]
    fn interval_matches_design() {
        assert_eq!(POLL_TUNE_KEY_FRAME_INTERVAL, Duration::from_secs(1));
    }
}
