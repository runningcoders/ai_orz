//! 语音活动检测（VAD）判停：**纯状态机，零浏览器 API**
//!
//! # 为什么要把它抽出来
//!
//! 浏览器侧真正干活的是 `AnalyserNode`（读波形、算能量），但「多少能量算开口、
//! 持续多久才算真的开口」这套判定是**业务语义**，和大把的 wasm 绑定无关。
//! 把它做成纯状态机以后：
//!
//! - 可以在 host target 上跑单测（判据 P3 / P8：不 `new AudioContext`）；
//! - 阈值与窗口是可注入的配置，联调阶段只改配置不改判定逻辑；
//! - 缺陷注入可以直接构造能量序列，不需要对着真麦克风喊话。
//!
//! # 边界口径（设计文档 v2.1 §4.2）
//!
//! 判 start 的窗口是「能量超阈值**持续 ≥ 150ms**」——注意是**达到** 150ms 即判开口
//! （`>=`），与 speech 判据里「静默**超过** 2 秒才违规」的 `>` 口径方向相反，
//! 两处都是有意的，不要互相「对齐」。
//!
//! 判 stop 的窗口 [`DEFAULT_MIN_SILENCE_MS`] 取 300ms：说话中的自然停顿（换气、
//! 词间顿）通常短于它，取更大的值会让人以为「说完了」而系统还在等。
//!
//! # 一次开口只产出一个事件
//!
//! `feed` 返回的是**边沿**事件（`Start` / `Stop`），不是电平。持续超标能量
//! 只会在跨过窗口的那一帧返回一次 `Start`，之后一直返回 `None`，直到静默
//! 窗口走满才返回一次 `Stop`。上层不必自己去重。

/// 默认能量阈值（`AnalyserNode` 时间域波形算出的 RMS）。
///
/// ⚠️ 这个值是**未标定的起点**，不是校准结论：真实阈值必须用真扬声器 + 真麦克风
/// 标定（设计文档 §九.5「联调待补-3」，P-57 硬件校准红线）。写死它只是为了
/// 让判定逻辑可以先跑起来。
pub const DEFAULT_THRESHOLD: f32 = 0.05;

/// 判「开口」需要能量持续超标的时长（毫秒）
pub const DEFAULT_MIN_SPEECH_MS: i64 = 150;

/// 判「说完」需要能量持续低于阈值的时长（毫秒）
pub const DEFAULT_MIN_SILENCE_MS: i64 = 300;

/// VAD 产出的边沿事件
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadEvent {
    /// 用户开口（能量超阈值持续满窗口）
    Start,
    /// 用户停顿（能量低于阈值持续满窗口）
    Stop,
}

/// VAD 判定参数
#[derive(Debug, Clone, Copy)]
pub struct VadConfig {
    /// 能量阈值（RMS）
    pub threshold: f32,
    /// 判开口的最短持续时长（毫秒）
    pub min_speech_ms: i64,
    /// 判停顿的最短持续时长（毫秒）
    pub min_silence_ms: i64,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_THRESHOLD,
            min_speech_ms: DEFAULT_MIN_SPEECH_MS,
            min_silence_ms: DEFAULT_MIN_SILENCE_MS,
        }
    }
}

/// VAD 状态机。
///
/// 时间由调用方注入（`now_ms`），**状态机自己不取时钟**——这是判据 P8 的
/// 结构前提：一旦内部调用 `js_sys::Date::now()`，host 上的单测就会直接 panic
/// （仓内 `time_range_picker` 已踩过同一坑）。
#[derive(Debug)]
pub struct VadState {
    config: VadConfig,
    /// 当前是否处于「用户正在说话」态
    speaking: bool,
    /// 本轮连续超阈值的起点（未超标时为 `None`）
    loud_since_ms: Option<i64>,
    /// 本轮连续静默的起点（未静默时为 `None`）
    quiet_since_ms: Option<i64>,
}

impl Default for VadState {
    fn default() -> Self {
        Self::new(VadConfig::default())
    }
}

impl VadState {
    /// 用给定参数构造
    pub fn new(config: VadConfig) -> Self {
        Self {
            config,
            speaking: false,
            loud_since_ms: None,
            quiet_since_ms: None,
        }
    }

    /// 当前是否判定为「正在说话」
    pub fn speaking(&self) -> bool {
        self.speaking
    }

    /// 生效参数（联调阶段用来把实际阈值打到界面上，避免「以为改过其实没生效」）
    pub fn config(&self) -> &VadConfig {
        &self.config
    }

    /// 喂一帧能量，返回本帧是否跨过边沿。
    ///
    /// `now_ms` 必须是单调递增的毫秒时间戳；同一时刻重复喂入不会推进窗口。
    pub fn feed(&mut self, energy: f32, now_ms: i64) -> Option<VadEvent> {
        let loud = energy >= self.config.threshold;
        if self.speaking {
            self.on_speaking(loud, now_ms)
        } else {
            self.on_silent(loud, now_ms)
        }
    }

    /// 未开口态：只看连续超标时长够不够
    fn on_silent(&mut self, loud: bool, now_ms: i64) -> Option<VadEvent> {
        if !loud {
            // 中途掉下去 → 本轮作废，重新计时（不能累加零碎片段）
            self.loud_since_ms = None;
            return None;
        }
        match self.loud_since_ms {
            None => {
                self.loud_since_ms = Some(now_ms);
                None
            }
            Some(since) => {
                if now_ms - since >= self.config.min_speech_ms {
                    self.loud_since_ms = None;
                    self.quiet_since_ms = None;
                    self.speaking = true;
                    Some(VadEvent::Start)
                } else {
                    None
                }
            }
        }
    }

    /// 已开口态：只看连续静默时长够不够
    fn on_speaking(&mut self, loud: bool, now_ms: i64) -> Option<VadEvent> {
        if loud {
            self.quiet_since_ms = None;
            return None;
        }
        match self.quiet_since_ms {
            None => {
                self.quiet_since_ms = Some(now_ms);
                None
            }
            Some(since) => {
                if now_ms - since >= self.config.min_silence_ms {
                    self.quiet_since_ms = None;
                    self.loud_since_ms = None;
                    self.speaking = false;
                    Some(VadEvent::Stop)
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 判据里的「低能量」与「高能量」：都远离阈值，避免踩在边界上测出偶然绿
    const LOW: f32 = 0.001;
    const HIGH: f32 = 0.9;
    /// 帧步长 100ms（与 `AnalyserNode` 采样循环的默认节拍一致）
    const STEP_MS: i64 = 100;

    fn feed_series(vad: &mut VadState, energy: f32, frames: usize, mut now: i64) -> Vec<VadEvent> {
        let mut events = Vec::new();
        for _ in 0..frames {
            if let Some(e) = vad.feed(energy, now) {
                events.push(e);
            }
            now += STEP_MS;
        }
        events
    }

    /// 判据 P3 主用例：`[低×10, 高×5, 低×10]` → **恰好** 1 个 start + 1 个 stop。
    ///
    /// 用 `assert_eq!` 到具体条数，不是 `>=`：条数多一个就说明状态没去重
    /// （比如每帧都报 start），那是会真的把上层打成连续打断的缺陷。
    #[test]
    fn p3_mixed_energy_series_yields_exactly_one_start_and_one_stop() {
        let mut vad = VadState::default();
        let mut now = 1_000i64;
        let mut events = Vec::new();

        events.extend(feed_series(&mut vad, LOW, 10, now));
        now += STEP_MS * 10;
        events.extend(feed_series(&mut vad, HIGH, 5, now));
        now += STEP_MS * 5;
        events.extend(feed_series(&mut vad, LOW, 10, now));

        let starts = events.iter().filter(|e| **e == VadEvent::Start).count();
        let stops = events.iter().filter(|e| **e == VadEvent::Stop).count();
        assert_eq!(starts, 1, "开口事件必须恰好 1 次，实际序列 {events:?}");
        assert_eq!(stops, 1, "停顿事件必须恰好 1 次，实际序列 {events:?}");
        assert_eq!(events.len(), 2, "总共只能有 2 个边沿事件，实际 {events:?}");
        assert!(!vad.speaking(), "走完整段后应回到未开口态");
    }

    /// 判据 P3 反例：高能量只有 1 帧（100ms）→ **0 个事件**。
    ///
    /// 这一条是「未达持续窗口」的守卫：如果实现把「单帧超标」当开口，
    /// 咳嗽一声、椅子响一下都会触发一次打断。
    #[test]
    fn p3_single_loud_frame_yields_no_event() {
        let mut vad = VadState::default();
        assert_eq!(vad.feed(HIGH, 1_000), None);
        assert!(!vad.speaking());
    }

    /// 150ms 窗口是「达到即判」：两帧连续（100ms）不够，三帧（200ms）够。
    /// 这条把 150 这个数字钉在测试里，防止有人顺手改成 300 而无人察觉。
    #[test]
    fn start_window_is_reached_at_150ms_not_200() {
        let mut vad = VadState::default();
        assert_eq!(vad.feed(HIGH, 0), None);
        assert_eq!(vad.feed(HIGH, 100), None, "100ms < 150ms，不得开口");
        assert_eq!(
            vad.feed(HIGH, 150),
            Some(VadEvent::Start),
            "恰好 150ms 应判开口（口径是 ≥ 不是 >）"
        );
    }

    /// 中途掉回低能量会作废本轮计时：碎片化的「滴滴答答」不该被累加成一个开口。
    #[test]
    fn interrupted_loud_burst_restarts_the_window() {
        let mut vad = VadState::default();
        assert_eq!(vad.feed(HIGH, 0), None);
        assert_eq!(vad.feed(LOW, 100), None, "掉下去 → 本轮作废");
        assert_eq!(vad.feed(HIGH, 200), None, "重新从 200 起算");
        assert_eq!(vad.feed(HIGH, 300), None, "300-200=100ms < 150ms");
        assert_eq!(vad.feed(HIGH, 400), Some(VadEvent::Start));
    }

    /// 未开口 → 开口 → 停顿 → 再开口：状态机必须能反复循环，不是一次性。
    #[test]
    fn state_machine_cycles_between_turns() {
        let mut vad = VadState::default();
        assert_eq!(vad.feed(HIGH, 0), None);
        assert_eq!(vad.feed(HIGH, 200), Some(VadEvent::Start));
        // 静默从 300 起算：300 / 400 都还没走满 300ms 窗口
        assert_eq!(vad.feed(LOW, 300), None);
        assert_eq!(vad.feed(LOW, 400), None);
        assert_eq!(vad.feed(LOW, 550), None, "300→550 只有 250ms");
        assert_eq!(vad.feed(LOW, 600), Some(VadEvent::Stop), "300ms 静默后判停");
        assert!(!vad.speaking());
        assert_eq!(vad.feed(HIGH, 1_000), None);
        assert_eq!(
            vad.feed(HIGH, 1_200),
            Some(VadEvent::Start),
            "第二轮同样成立"
        );
        assert!(vad.speaking());
    }
}
