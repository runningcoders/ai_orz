//! 反射抽样的会话级节流时钟。
//!
//! 高频刺激下「每帧写摘要 / 每帧推 SSE」会把 IO 与出口流量打满，普通直返帧
//! 按时间间隔抽样即可证明快通道还活着。⚠️ 判定在会话内只做一次，结果随
//! `ReflexTraceContext` 同时供 trace 落盘与 SSE 输出消费，避免两边口径错位。

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 普通直返帧的抽样间隔：每 3 秒最多抽 1 帧。
pub const REFLEX_SAMPLE_INTERVAL: Duration = Duration::from_secs(3);

/// 会话内共享的节流时钟：距上次命中达到间隔才放行，并刷新起点。
#[derive(Debug)]
pub struct ReflexSampleClock {
    last: Mutex<Option<Instant>>,
}

impl Default for ReflexSampleClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ReflexSampleClock {
    pub fn new() -> Self {
        Self {
            last: Mutex::new(None),
        }
    }

    /// 本次决策是否命中抽样窗口。首帧恒命中（避免刚进入时长时间无心跳）。
    pub fn tick(&self) -> bool {
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let due = guard.is_none_or(|last| now.duration_since(last) >= REFLEX_SAMPLE_INTERVAL);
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
    fn first_tick_hits_then_throttles_until_interval() {
        let clock = ReflexSampleClock::new();
        assert!(clock.tick(), "首帧应恒命中，避免进入后长时间无心跳");
        assert!(!clock.tick(), "间隔内不得重复命中");
        assert!(!clock.tick());
    }

    #[test]
    fn interval_is_three_seconds() {
        assert_eq!(REFLEX_SAMPLE_INTERVAL, Duration::from_secs(3));
    }
}
