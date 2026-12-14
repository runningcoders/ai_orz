//! 麦克风采集状态机 + 回声打标（**纯逻辑部分，零浏览器 API**）
//!
//! # 两件事，别混
//!
//! | 职责 | 归谁 |
//! |---|---|
//! | 「麦克风开着还是关了」 | [`Recorder`]（状态机，本文件） |
//! | 「这段高能量是不是 TTS 的回声」 | [`EchoDetector`]（判据，本文件） |
//!
//! 真正的 `getUserMedia` / `MediaRecorder` / `AnalyserNode` 调用在
//! [`super::runtime`]，本文件一行浏览器 API 都不碰 —— 这是判据 P8 的结构前提。
//!
//! # 回声为什么必须「打标但不打断」
//!
//! 本期**不做 AEC**（设计文档 §7 不做清单第 1 条）。不做 AEC 的直接后果是：
//! TTS 外放时，扬声器的声音会被麦克风收回来，在能量上与「用户正在插话」
//! **完全同构、无法区分**——这正是 AEC 存在的意义。
//!
//! 所以我们对这类信号只能做定性处理，不许留白，也不许假装解决了：
//!
//! - **打标**：持续超阈值超过 [`DEFAULT_ECHO_MIN_MS`] → 产出 [`EchoMark`] 并计数上报，
//!   让联调阶段能量化「外放误打断率」；
//! - **不打断**：标记**绝不**转成 `barge_in`（判据 P4 的 `barge_in_count == 0`）。
//!
//! 必然的取舍（**必须承认，不能藏**）：TTS 播放期间的高能量一律先按回声嫌疑处理，
//! 因此**外放时 TTS 播放中插话打断会被抑制**。戴耳机时麦克风收不到扬声器，
//! 理论上可以放开，但「耳机检测 + 放开打断」需要真实标定才能定，归联调阶段
//! （§九.5「联调待补-3」，P-57 硬件校准红线）。

/// 判回声需要能量持续超阈值多久（毫秒）。设计文档 §7 定的是**超过 300ms**。
pub const DEFAULT_ECHO_MIN_MS: i64 = 300;

/// 采集器状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderState {
    /// 未启动（没有 getUserMedia，没有麦克风流）
    Idle,
    /// 正在采集
    Recording,
}

/// 采集状态机。
///
/// **只有** [`Recorder::stop`] 能让它离开 `Recording`。L0 打断**不是**闭麦指令——
/// 用户打断是为了接着说，此时闭麦等于把要说的第一句吞掉（判据 P5）。
#[derive(Debug)]
pub struct Recorder {
    state: RecorderState,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    /// 未启动态
    pub fn new() -> Self {
        Self {
            state: RecorderState::Idle,
        }
    }

    /// 当前状态
    pub fn state(&self) -> RecorderState {
        self.state
    }

    /// 开始采集
    pub fn start(&mut self) {
        self.state = RecorderState::Recording;
    }

    /// 显式停止采集（用户主动关麦 / 离开页面时才调）
    pub fn stop(&mut self) {
        self.state = RecorderState::Idle;
    }

    /// L0 打断发生时的钩子：**故意做成不改变状态**。
    ///
    /// 写成独立方法而不是「什么都不写」，是为了让「打断≠闭麦」这条约束有
    /// 一个可被单测钉住的落点——将来若有人手滑在这里加 `self.stop()`，P5 会红。
    pub fn on_barge_in(&mut self) {
        // 不闭麦：打断后要立刻继续听用户说话
    }
}

/// 一次回声打标的产出
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EchoMark {
    /// 本次持续超阈值已有多久（毫秒），用于上报强度分布
    pub elapsed_ms: i64,
}

/// 回声判定器。
///
/// 只在「TTS 正在播放」且「能量超阈值」两个条件同时成立时计时；任一不成立
/// 立即清零重计——所以「播放结束后用户正常说话」不会被误标成回声。
#[derive(Debug)]
pub struct EchoDetector {
    threshold: f32,
    min_duration_ms: i64,
    /// 本轮连续超阈值的起点
    loud_since_ms: Option<i64>,
}

impl Default for EchoDetector {
    fn default() -> Self {
        Self::new(DEFAULT_THRESHOLD_FOR_ECHO, DEFAULT_ECHO_MIN_MS)
    }
}

/// 回声判定用的默认阈值：与 VAD 共用同一个起点值（同一路麦克风能量）。
///
/// ⚠️ 未标定，同 VAD 阈值一样属联调待补-3。
pub const DEFAULT_THRESHOLD_FOR_ECHO: f32 = 0.05;

impl EchoDetector {
    /// 用给定参数构造
    pub fn new(threshold: f32, min_duration_ms: i64) -> Self {
        Self {
            threshold,
            min_duration_ms,
            loud_since_ms: None,
        }
    }

    /// 喂一帧能量，返回本次是否**新**判出一枚回声标记。
    ///
    /// 「新」的含义：判出后把起点推进到当前帧，因此需要再持续满一个窗口
    /// 才会再报一次。**不是每帧刷屏**——否则一次 3 秒回声能报 30 条，
    /// 上报计数会失去意义。
    pub fn observe(&mut self, tts_playing: bool, energy: f32, now_ms: i64) -> Option<EchoMark> {
        if !tts_playing || energy < self.threshold {
            self.loud_since_ms = None;
            return None;
        }
        match self.loud_since_ms {
            None => {
                self.loud_since_ms = Some(now_ms);
                None
            }
            Some(since) => {
                let elapsed_ms = now_ms - since;
                if elapsed_ms > self.min_duration_ms {
                    self.loud_since_ms = Some(now_ms);
                    Some(EchoMark { elapsed_ms })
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

    const LOW: f32 = 0.001;
    const HIGH: f32 = 0.9;

    /// barge_in 之后采集器必须仍在 Recording（判据 P5 的纯逻辑半边）
    #[test]
    fn p5_recorder_keeps_recording_after_barge_in() {
        let mut rec = Recorder::new();
        assert_eq!(rec.state(), RecorderState::Idle);
        rec.start();
        assert_eq!(rec.state(), RecorderState::Recording);

        rec.on_barge_in();

        assert_eq!(
            rec.state(),
            RecorderState::Recording,
            "打断不得闭麦：用户打断是为了接着说"
        );
    }

    /// 只有显式 stop 才离开 Recording
    #[test]
    fn only_explicit_stop_leaves_recording() {
        let mut rec = Recorder::new();
        rec.start();
        rec.on_barge_in();
        rec.on_barge_in();
        assert_eq!(rec.state(), RecorderState::Recording);
        rec.stop();
        assert_eq!(rec.state(), RecorderState::Idle);
    }

    /// 判据 P4 的判定器半边：TTS 播放中 + 高能量 500ms → 必须产出回声标记
    #[test]
    fn p4_echo_mark_produced_when_tts_playing_and_loud() {
        let mut det = EchoDetector::default();
        let mut marks = Vec::new();
        for t in [0i64, 100, 200, 300, 400, 500] {
            if let Some(m) = det.observe(true, HIGH, t) {
                marks.push(m);
            }
        }
        assert_eq!(marks.len(), 1, "500ms 内应恰好产出 1 枚标记：{marks:?}");
        assert!(
            marks[0].elapsed_ms > DEFAULT_ECHO_MIN_MS,
            "标记只在**超过** 300ms 后产出，实际 {}ms",
            marks[0].elapsed_ms
        );
    }

    /// 300ms 恰好不为回声（口径是「超过」不是「达到」），301 才算
    #[test]
    fn echo_window_is_strictly_greater_than_300ms() {
        let mut det = EchoDetector::default();
        assert_eq!(det.observe(true, HIGH, 0), None);
        assert_eq!(det.observe(true, HIGH, 300), None, "恰好 300ms 不算回声");
        assert!(
            det.observe(true, HIGH, 301).is_some(),
            "301ms 超过窗口 → 必须打标"
        );
    }

    /// TTS 没在播放：同样能量序列**一个标记都不能出**。
    /// 否则用户正常说话会被当成回声，统计全废。
    #[test]
    fn no_echo_mark_when_tts_not_playing() {
        let mut det = EchoDetector::default();
        for t in [0i64, 100, 200, 300, 400, 500, 1_000] {
            assert_eq!(
                det.observe(false, HIGH, t),
                None,
                "TTS 未播放时不得打回声标"
            );
        }
    }

    /// 播放中途停止 / 能量回落 → 计时清零，不残留到下一轮
    #[test]
    fn echo_timer_resets_on_quiet_or_playback_end() {
        let mut det = EchoDetector::default();
        assert_eq!(det.observe(true, HIGH, 0), None);
        assert_eq!(det.observe(true, HIGH, 200), None);
        // 能量掉下去 → 清零
        assert_eq!(det.observe(true, LOW, 300), None);
        // 重新计时，不能凭之前的 200ms 就直接打标
        assert_eq!(det.observe(true, HIGH, 400), None);
        assert_eq!(det.observe(true, HIGH, 650), None, "400→650 只有 250ms");
        assert!(det.observe(true, HIGH, 750).is_some(), "400→750 超过 300ms");
    }

    /// 长时间回声不会每帧报一条（否则计数被刷爆）
    #[test]
    fn long_echo_reports_per_window_not_per_frame() {
        let mut det = EchoDetector::default();
        let mut count = 0;
        for t in (0..=2_000).step_by(100) {
            if det.observe(true, HIGH, t).is_some() {
                count += 1;
            }
        }
        // 2 秒 / 300ms 窗口 ≈ 6 次量级；关键是远小于 21 帧
        assert!(
            (1..=7).contains(&count),
            "2 秒持续回声应报少量窗口级次数，实际 {count}"
        );
    }
}
