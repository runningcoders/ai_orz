//! 语音五官 · 前端媒体层（二期 V3）
//!
//! # 一句话职责
//!
//! 把「麦克风能量」「TTS 播放队列」「L0 打断」装配成一条**本地闭环**，并对
//! **不做 AEC** 带来的回声风险做定性处理（打标上报，不打断）。
//!
//! # 文件分工（分层的意义就在这里）
//!
//! | 文件 | 内容 | host 上可单测 |
//! |---|---|---|
//! | [`player`] | 播放队列 `PlayQueue`（`VecDeque<AudioChunk>`） | ✅ 全部 |
//! | [`vad`] | `VadState::feed(energy, now_ms) -> Option<VadEvent>` 纯状态机 | ✅ 全部 |
//! | [`recorder`] | 采集状态机 + 回声判定器 | ✅ 全部 |
//! | [`runtime`] | `AudioContext` / `getUserMedia` / `MediaRecorder` 的唯一落点 | ❌ 需真机 |
//! | 本文件 | [`VoiceBus`] 装配 + L0 时序 + `<VoicePanel />` 真接线 | ✅ 总线部分 |
//!
//! 判据 P7 由此成立：`web_sys` 音频 API 只出现在 `runtime.rs`；页面组件只引
//! `<VoicePanel />`，`grep AudioContext` 在页面文件零命中。
//!
//! # L0 打断的零延迟承诺（红线 1）
//!
//! [`VoiceBus::on_energy_frame`] **同步**产出 [`BusAction`]，由调用方就地执行：
//! `StopPlaying` → `AudioBufferSourceNode.stop()`（同步、无过渡），
//! `SendBargeIn` → 把一帧**无正文无字节**的控制信号交给上行通道。
//! 整条链路**不 await 任何服务端响应**——服务端的 `finish-task` / `directive=cancel`
//! 是收到 barge_in **之后**的事（V4），前端不等它。
//!
//! # 红线 2 的落点
//!
//! [`BargeInFrame`] 只有 `session_id` 与 `at_ms` 两个标量，**没有任何音频字节字段**。
//! 这不是「约定不塞」，是类型上塞不进去。
//!
//! # 为什么模块级允许 `dead_code`
//!
//! 本模块交付的是**媒体层 API**，其中播放下行（[`runtime::Player::push`] /
//! `play_next`）的调用方是 TTS 流消费侧、打断上行（`SendBargeIn`）的调用方是 V4
//! 的控制面接线，二者都在本单范围之外（任务书：「不写服务端 ASR/TTS 调用」「不写
//! 转写落 message」）。API 已被 [`VoicePanel`] 装配到运行路径上，但**服务端侧的
//! 两端尚未接上**，故部分方法暂时无调用点——这是本期交付边界，不是遗漏。
// 2026-12-11 收尾轮：模块级 `#![allow(dead_code)]` **仍保留，但已如实收窄**。
//
// 本轮已经把「点开启就能用」的那半条接上了：`<VoicePanel />` 现在真正持有
// `runtime::Player`（不再丢弃句柄）、真的 `MicCapture::start()`、并由
// `ENERGY_TICK_MS` 循环驱动 `VoiceBus::on_energy_frame` 就地执行
// `StopPlaying`。停止按钮会释放 `MediaStream` 并清空播放队列。
// 未接线的 API 从 25 条降到 **10 条**，逐条登记如下（不是「遗漏」，是明确的范围边界）：
//
// | 未接线项 | 阻塞在什么 |
// |---|---|
// | `PlayQueue::{push,next,len,is_empty,peek}` | 没有「服务端 TTS 流 → 前端」的推送通道 |
// | `runtime::Player::{push,queued,is_idle,play_next}` | 同上 |
// | `runtime::MicCapture::{start_recorder,stop_recorder,stream}` | 没有「前端音频 → 服务端 ASR」的上行通道 |
// | `runtime::RECORDER_TIMESLICE_MS` | 随 `start_recorder` 未接线 |
// | `RuntimeError::{DecodeFailed,RecorderStartFailed}` | 只在上述两条通道的错误路径上构造 |
// | `VadState::speaking` | 仅供 UI 显示「正在说话」，本期未展开 |
// | `VoiceBus::set_tts_playing` | 由 TTS 流消费侧在「开始播/播完」时调用，随通道缺失 |
// | `BusSink` / `dispatch_actions` | 是为「把动作交给外部 sink」准备的抽象；本轮改为在组件内就地分发 |
//
// 即：**本地闭环保留、两端的网络通道仍缺**。这不是「判据全绿」的同义词，
// 也不能被读成「语音已经能用了」。

#![allow(dead_code)]

pub mod player;
pub mod recorder;
pub mod runtime;
pub mod vad;

// 播放队列经 `voice::player::PlayQueue` 路径引用（不作模块级 re-export：
// 它的使用者是 TTS 流消费侧，属 V2/V4 范围，本期无调用点）
pub use recorder::{EchoDetector, EchoMark, Recorder, RecorderState};
pub use vad::{VadConfig, VadEvent, VadState};

use dioxus::prelude::*;

/// 能量采样节拍（毫秒）。100ms 对齐 `AnalyserNode` 的常规轮询，也保证 150ms 的
/// VAD 开口窗口至少能采到 2 个点（更慢就会漏掉短促插话）。
pub const ENERGY_TICK_MS: u32 = 100;

/// L0 打断控制帧（红线 2：**无正文、无字节**）
///
/// 只带「哪个会话」「什么时候」。上行由 V4 负责转成
/// `SensorSignal::new("audio", "barge_in", ...)`，前端不产 SensorSignal。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BargeInFrame {
    /// 会话 ID（V4 按它定位该会话的 TTS 连接）
    pub session_id: String,
    /// 事件时刻（毫秒）
    pub at_ms: i64,
}

/// 总线产出的动作：由调用方**就地同步**执行（全本地、不 await）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusAction {
    /// 用户开口
    VadStart,
    /// 用户停顿
    VadStop,
    /// 停掉当前播放（对应 `AudioBufferSourceNode.stop()`，**不做淡出**）
    StopPlaying,
    /// 发出 barge_in 控制帧
    SendBargeIn(BargeInFrame),
    /// 回声打标（**不产生** `SendBargeIn`）
    EchoObserved(EchoMark),
}

/// 打断策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VoicePolicy {
    /// TTS 播放期间，是否允许真实音频能量打断播放。
    ///
    /// **默认 `false`，原因必须记住**：本期不做 AEC，外放时扬声器的声音会被麦克风
    /// 收回，与「用户插话」在能量上同构、无法区分。若默认放开，外放场景下 TTS 会
    /// 自己把自己打断（误打断率接近 100%），比不打断更糟。
    ///
    /// 所以默认策略是「播放期间的高能量先按回声嫌疑处理」：只打标上报、不打断。
    /// 代价是**外放时 TTS 播放中插话会被抑制**——这是本期明确的取舍，不是遗漏
    /// （设计文档 §7 不做清单第 1 条）。
    ///
    /// 何时可以置 `true`：戴耳机（麦克风收不到扬声器）或接入 AEC 后。但「耳机检测 /
    /// AEC 有效性」都需要真实设备标定，归联调阶段（§九.5「联调待补-3」，P-57 红线）。
    pub interrupt_during_tts: bool,
}

/// L0 语音打断总线：把 VAD / 回声判定 / 采集状态 / 播放控制串成一条时序。
///
/// 纯逻辑（零浏览器 API），因此 P4 / P5 可以在 host 上真跑单测。
pub struct VoiceBus {
    vad: VadState,
    echo: EchoDetector,
    recorder: Recorder,
    policy: VoicePolicy,
    /// 打断次数（判据 P4 的 `assert_eq!(barge_in_count, 0)` 读它）
    barge_in_count: u32,
    /// 回声标记次数（红线 4 要求「计数上报」）
    echo_count: u32,
    /// TTS 是否正在播放（由播放层回调写入）
    tts_playing: bool,
    /// 会话 ID（打断帧里要带）
    session_id: String,
}

impl VoiceBus {
    /// 用默认参数构造
    pub fn new(session_id: impl Into<String>) -> Self {
        Self::with(VadConfig::default(), VoicePolicy::default(), session_id)
    }

    /// 用显式参数构造（联调阶段调阈值 / 开打断时用）
    pub fn with(config: VadConfig, policy: VoicePolicy, session_id: impl Into<String>) -> Self {
        Self {
            vad: VadState::new(config),
            echo: EchoDetector::new(config.threshold, recorder::DEFAULT_ECHO_MIN_MS),
            recorder: Recorder::new(),
            policy,
            barge_in_count: 0,
            echo_count: 0,
            tts_playing: false,
            session_id: session_id.into(),
        }
    }

    /// 采集开始时调（真机 `getUserMedia` 成功后）
    pub fn start_capture(&mut self) {
        self.recorder.start();
    }

    /// 采集停止时调（用户点「停止」/ 麦克风被释放）
    ///
    /// 与 `start_capture` 对称存在：没有它，`recorder_state()` 会永远停在
    /// `Recording`，UI 上「停止」后仍显示「采集中」——状态机与真实设备状态
    /// 脱节，是比缺失功能更难查的一类缺陷。
    ///
    /// 同时清空 VAD 与回声检测器的计时：停止期间的时间流逝不该被算进
    /// 「持续说话」或「回声嫌疑」的窗口里。
    pub fn stop_capture(&mut self) {
        self.recorder.stop();
        // VadState 无 reset（它是有状态的开口/闭口计数器）：整体重建等价于清零，
        // 且不会留下「停止时正处于 speaking」的残留状态。
        self.vad = VadState::new(*self.vad.config());
        self.echo = EchoDetector::new(self.vad.config().threshold, recorder::DEFAULT_ECHO_MIN_MS);
        self.tts_playing = false;
    }

    /// 采集器当前状态（判据 P5 读它）
    pub fn recorder_state(&self) -> RecorderState {
        self.recorder.state()
    }

    /// 打断次数
    pub fn barge_in_count(&self) -> u32 {
        self.barge_in_count
    }

    /// 回声打标次数（红线 4 的「计数上报」）
    pub fn echo_count(&self) -> u32 {
        self.echo_count
    }

    /// 播放层告知「开始播 / 播完了」
    pub fn set_tts_playing(&mut self, playing: bool) {
        self.tts_playing = playing;
        if !playing {
            // 播放结束后不再有回声嫌疑：重建检测器清掉计时，
            // 避免把随后的真实说话误标成回声。
            self.echo =
                EchoDetector::new(self.vad.config().threshold, recorder::DEFAULT_ECHO_MIN_MS);
        }
    }

    /// 喂一帧麦克风能量（**每帧一次**，由 `AnalyserNode` 采样循环驱动）。
    ///
    /// 返回本帧需要执行的动作序列（多数帧为空；只有边沿那几帧非空）。
    pub fn on_energy_frame(&mut self, energy: f32, now_ms: i64) -> Vec<BusAction> {
        let mut actions = Vec::new();

        // ① 回声嫌疑优先判定：播放中 + 超阈值 → 计时；超过 300ms → 打标（不打断）
        if self.tts_playing
            && let Some(mark) = self.echo.observe(true, energy, now_ms)
        {
            self.echo_count = self.echo_count.saturating_add(1);
            actions.push(BusAction::EchoObserved(mark));
        }

        // ② VAD 边沿
        if let Some(event) = self.vad.feed(energy, now_ms) {
            match event {
                VadEvent::Start => {
                    actions.push(BusAction::VadStart);
                    actions.extend(self.on_vad_start(now_ms));
                }
                VadEvent::Stop => actions.push(BusAction::VadStop),
            }
        }

        actions
    }

    /// L0 核心时序：**vad start → player.clear() → 发 barge_in**（全本地、不等服务端）
    fn on_vad_start(&mut self, now_ms: i64) -> Vec<BusAction> {
        if !self.tts_playing {
            // 没在说话就没有可打断的对象，不必发控制帧
            return Vec::new();
        }
        if !self.policy.interrupt_during_tts {
            // 默认路径：不做 AEC ⇒ 播放期间的高能量按回声嫌疑处理，只打标不打断
            return Vec::new();
        }
        // 允许打断：立刻停播 + 发一帧控制信号；**不闭麦**（打断是为了接着说）
        self.recorder.on_barge_in();
        self.barge_in_count = self.barge_in_count.saturating_add(1);
        vec![
            BusAction::StopPlaying,
            BusAction::SendBargeIn(BargeInFrame {
                session_id: self.session_id.clone(),
                at_ms: now_ms,
            }),
        ]
    }
}

/// 把 [`BusAction`] 落到真实副作用上的适配器。
///
/// 拆成 trait 是为了让总线单测不碰浏览器：测试里换成只记调用的假实现，
/// 就能断言「StopPlaying 确实被消费了」，而不需要 `new AudioContext`（判据 P8）。
pub trait BusSink {
    /// 停掉当前播放
    fn stop_playing(&mut self);
    /// 发出 barge_in 控制帧（V4 侧接线；本单只保证它被调用）
    fn send_barge_in(&mut self, frame: &BargeInFrame);
}

/// 执行总线产出的动作序列
pub fn dispatch_actions(actions: &[BusAction], sink: &mut impl BusSink) {
    for action in actions {
        match action {
            BusAction::StopPlaying => sink.stop_playing(),
            BusAction::SendBargeIn(frame) => sink.send_barge_in(frame),
            // VAD 边沿与回声标记是**观测**，不是副作用：调用方按需记日志/上报，
            // 这里刻意不做事——尤其不得在这里触发任何打断。
            BusAction::VadStart | BusAction::VadStop | BusAction::EchoObserved(_) => {}
        }
    }
}

/// 语音状态条（挂在专注模式会话区）
///
/// 只做两件事：**看得见状态**（采集开没开 / 回声标了几次 / 打断了几次）与
/// **开/关采集**。真机音频接线在 [`runtime`]，本组件只引类型。
#[component]
pub fn VoicePanel() -> Element {
    let mut bus = use_signal(|| VoiceBus::new(String::new()));
    let mut running = use_signal(|| false);
    let notice = use_signal(|| Option::<String>::None);
    // 播放器与采集器必须**跨渲染持有**：`Player` 一旦 drop，AudioContext 与
    // 已排队的音源会被回收（听感表现为「点了开启但一句都放不出来」）。
    // V3 交付时这里把句柄丢给 `_player` 直接丢弃，正是「判据全绿但不出声」
    // 的前端对应物。用 `use_signal` 持句柄，`Rc` 让采集与播放共享同一 context。
    let mut player =
        use_signal(|| Option::<std::rc::Rc<std::cell::RefCell<runtime::Player>>>::None);
    let mut mic = use_signal(|| Option::<runtime::MicCapture>::None);
    // 能量采样循环的停止标志：置 true 后下一帧自行 break。
    // 不用 Coroutine/句柄持有：spawn 出去的 future 无法从外部 drop，
    // 用共享原子标志是唯一可靠且可跨渲染保持的停止手段。
    let ticker_stop = use_signal(|| std::rc::Rc::new(std::cell::Cell::new(false)));

    let mut stop_all = move || {
        // 先置停止标志，避免停止后还有一帧能量推进状态机
        ticker_stop.read().set(true);
        bus.write().stop_capture();
        if let Some(shared) = player.write().take() {
            // 清空排队中尚未播放的块：不清的话停止后仍会继续出声
            shared.borrow_mut().clear();
        }
        // MicCapture drop 会释放 MediaStream（浏览器随后关闭麦克风指示灯）
        mic.set(None);
    };

    let toggle = move |_| {
        let next = !*running.read();
        if !next {
            stop_all();
            running.set(false);
            return;
        }
        let mut running = running;
        let mut notice = notice;
        let mut player = player;
        let mut mic = mic;
        let ticker_stop = ticker_stop.read().clone();
        // 新一轮开启前清掉上一轮的停止标志，否则循环一进来就退出
        ticker_stop.set(false);
        spawn(async move {
            // AudioContext 必须在用户手势的调用栈内创建（浏览器策略），
            // spawn 出来仍然保留手势上下文，但失败要如实显示而不是静默。
            let created = match runtime::Player::new() {
                Ok(player) => player,
                Err(e) => {
                    notice.set(Some(format!("播放器初始化失败：{e}")));
                    return;
                }
            };

            // 麦克风同样受手势策略约束，必须在这里启动。
            // 拿不到麦克风就不进入「采集中」——谎报运行中比直接报错更糟。
            let context = created.context().clone();
            let capture = match runtime::MicCapture::start(&context).await {
                Ok(capture) => capture,
                Err(e) => {
                    notice.set(Some(format!("麦克风不可用：{e}")));
                    return;
                }
            };

            player.set(Some(std::rc::Rc::new(std::cell::RefCell::new(created))));
            mic.set(Some(capture));
            bus.write().start_capture();
            running.set(true);
            notice.set(None);

            // 能量采样循环：每 ENERGY_TICK_MS 读一帧 RMS 推进 VAD 状态机，
            // 并把产出的动作**就地同步执行**（红线 1：不等服务端）。
            spawn(async move {
                loop {
                    gloo_timers::future::TimeoutFuture::new(ENERGY_TICK_MS).await;
                    if ticker_stop.get() {
                        break;
                    }

                    // 用块作用域把 `mic` 的写守卫限制在这里：它若跨越下面的
                    // `bus.write()`，两次可变借用会在同一语句区域内共存，
                    // 编译器会判定「临时值在借用期间被 drop」。
                    let energy = {
                        // 守卫必须先绑定到具名变量：`mic.write().as_mut()` 的
                        // 临时守卫会在语句结束时释放，而 `capture` 还要继续用
                        // ——编译器会判「临时值在借用期间被 drop」。
                        let mut guard = mic.write();
                        let Some(capture) = guard.as_mut() else {
                            break;
                        };
                        capture.read_energy()
                    };
                    let now_ms = js_sys::Date::now() as i64;
                    let actions = bus.write().on_energy_frame(energy, now_ms);

                    for action in actions {
                        match action {
                            BusAction::StopPlaying => {
                                if let Some(shared) = player.read().as_ref() {
                                    shared.borrow_mut().clear();
                                }
                            }
                            // 上行控制帧在本组件不发送：控制面走 V4 自建直连入口，
                            // 前端只负责「本地立刻停声」，不产 SensorSignal（红线 2）。
                            BusAction::SendBargeIn(_) => {}
                            BusAction::VadStart | BusAction::VadStop => {}
                            BusAction::EchoObserved(_) => {}
                        }
                    }
                }
            });
        });
    };

    let state_label = match bus.read().recorder_state() {
        RecorderState::Idle => "未采集",
        RecorderState::Recording => "采集中",
    };

    rsx! {
        div { class: "flex items-center gap-2 rounded-lg px-3 py-1.5 text-xs text-zinc-400 border border-zinc-700/60 bg-zinc-900/60",
            span { class: "font-medium text-zinc-300", "语音" }
            span { "{state_label}" }
            span { title: "TTS 播放期间被判为回声嫌疑并打标的次数", "回声 {bus.read().echo_count()}" }
            span { title: "本地 L0 打断触发次数", "打断 {bus.read().barge_in_count()}" }
            button {
                class: "ml-1 rounded px-2 py-0.5 border border-zinc-600 hover:border-zinc-400 hover:text-zinc-200",
                onclick: toggle,
                if *running.read() { "停止" } else { "开启" }
            }
            if let Some(msg) = notice.read().as_ref() {
                span { class: "text-amber-400", "{msg}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIGH: f32 = 0.9;

    /// 记录副作用的假 sink：用它断言「动作确实被消费」而不碰任何浏览器 API
    struct RecordingSink {
        stops: u32,
        frames: Vec<BargeInFrame>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                stops: 0,
                frames: Vec::new(),
            }
        }
    }

    impl BusSink for RecordingSink {
        fn stop_playing(&mut self) {
            self.stops += 1;
        }

        fn send_barge_in(&mut self, frame: &BargeInFrame) {
            self.frames.push(frame.clone());
        }
    }

    fn run_high(bus: &mut VoiceBus, times: &[i64]) -> Vec<BusAction> {
        let mut actions = Vec::new();
        for &t in times {
            actions.extend(bus.on_energy_frame(HIGH, t));
        }
        actions
    }

    /// 判据 P4 主干：**同一条用例里先断言标记存在、再断言打断计数为 0**。
    ///
    /// 拆成两条用例会出现「标记那条绿了、计数那条因为压根没走进打标分支也绿了」
    /// 的假绿（V2 那轮踩过同类形态）。
    #[test]
    fn p4_echo_is_marked_but_never_triggers_barge_in() {
        let mut bus = VoiceBus::new("sess-test");
        bus.start_capture();
        bus.set_tts_playing(true);

        let actions = run_high(&mut bus, &[0, 100, 200, 300, 400, 500]);
        let marks = actions
            .iter()
            .filter(|a| matches!(a, BusAction::EchoObserved(_)))
            .count();

        // ① 先证「打标确实发生了」——不然后半句毫无意义
        assert_eq!(
            marks, 1,
            "TTS 播放中高能量 500ms 必须产出回声标记：{actions:?}"
        );
        assert_eq!(bus.echo_count(), 1, "回声计数应同步 +1（红线 4 要求上报）");
        // ② 再证「没据此打断」
        assert_eq!(
            bus.barge_in_count(),
            0,
            "回声标记绝不得转成 barge_in（红线 4）"
        );
    }

    /// P4 加强：整段过程**一帧 SendBargeIn 都没出现过**（不只看计数），
    /// 且经 sink 落地后确实没有停止播放的副作用。
    #[test]
    fn p4_no_barge_in_frame_emitted_while_echo_suspected() {
        let mut bus = VoiceBus::new("sess-test");
        bus.set_tts_playing(true);
        let mut sink = RecordingSink::new();

        let mut frames = 0;
        for t in (0..=1_000).step_by(100) {
            let actions = bus.on_energy_frame(HIGH, t);
            frames += actions
                .iter()
                .filter(|a| matches!(a, BusAction::SendBargeIn(_)))
                .count();
            dispatch_actions(&actions, &mut sink);
        }

        assert_eq!(frames, 0, "默认策略下不得发出任何 barge_in 帧");
        assert_eq!(sink.frames.len(), 0, "sink 侧同样不得收到打断帧");
        assert_eq!(sink.stops, 0, "回声嫌疑不得停播（否则等于变相打断）");
        assert!(bus.echo_count() >= 1, "但回声必须被标出来（否则等于留白）");
    }

    /// 判据 P5：barge_in 触发后采集器仍是 Recording。
    ///
    /// 用「戴耳机 / 已标定」的策略（`interrupt_during_tts = true`）走到打断分支，
    /// 这样打断是**真的发生了**，P5 才有意义。
    #[test]
    fn p5_recorder_still_recording_after_real_barge_in() {
        let policy = VoicePolicy {
            interrupt_during_tts: true,
        };
        let mut bus = VoiceBus::with(VadConfig::default(), policy, "sess-test");
        bus.start_capture();
        bus.set_tts_playing(true);

        let actions = run_high(&mut bus, &[0, 100, 200]);
        let mut sink = RecordingSink::new();
        dispatch_actions(&actions, &mut sink);

        assert_eq!(sink.stops, 1, "允许打断时必须先停播（不留尾音）");
        assert_eq!(sink.frames.len(), 1, "允许打断时必须发出 barge_in 帧");
        assert_eq!(bus.barge_in_count(), 1);
        // 红线 2：控制帧只有两个标量，没有任何音频字节字段
        assert_eq!(sink.frames[0].session_id, "sess-test");
        assert_eq!(sink.frames[0].at_ms, 200);
        assert_eq!(
            bus.recorder_state(),
            RecorderState::Recording,
            "打断后不得闭麦：用户打断是为了接着说（P5）"
        );
    }

    /// L0 时序断言：StopPlaying **必须排在** SendBargeIn 之前
    #[test]
    fn l0_stop_playing_precedes_barge_in() {
        let policy = VoicePolicy {
            interrupt_during_tts: true,
        };
        let mut bus = VoiceBus::with(VadConfig::default(), policy, "s");
        bus.set_tts_playing(true);
        let actions = run_high(&mut bus, &[0, 100, 200]);

        let stop_idx = actions
            .iter()
            .position(|a| *a == BusAction::StopPlaying)
            .expect("应有停播动作");
        let barge_idx = actions
            .iter()
            .position(|a| matches!(a, BusAction::SendBargeIn(_)))
            .expect("应有打断帧");
        assert!(stop_idx < barge_idx, "先停播再发帧：{actions:?}");
    }

    /// 没在播放时，开口不该产生任何打断动作（没有可打断的对象）
    #[test]
    fn vad_start_without_playback_emits_no_barge_in() {
        let policy = VoicePolicy {
            interrupt_during_tts: true,
        };
        let mut bus = VoiceBus::with(VadConfig::default(), policy, "s");
        let actions = run_high(&mut bus, &[0, 100, 200]);

        assert!(actions.contains(&BusAction::VadStart));
        assert_eq!(bus.barge_in_count(), 0, "没在说话就没有打断对象");
    }

    /// 播放结束后不再打回声标：随后的真实说话不能被误标
    #[test]
    fn echo_detection_stops_when_playback_ends() {
        let mut bus = VoiceBus::new("s");
        bus.set_tts_playing(true);
        run_high(&mut bus, &[0, 100, 200]);
        bus.set_tts_playing(false);

        let before = bus.echo_count();
        run_high(&mut bus, &[300, 400, 500, 600, 700]);
        assert_eq!(bus.echo_count(), before, "播放结束后不得继续打回声标");
    }

    /// 一次完整来回：开口 → 停顿 → 再开口，采集器整段不闭麦
    #[test]
    fn capture_survives_multiple_turns() {
        let policy = VoicePolicy {
            interrupt_during_tts: true,
        };
        let mut bus = VoiceBus::with(VadConfig::default(), policy, "s");
        bus.start_capture();
        bus.set_tts_playing(true);

        let mut sink = RecordingSink::new();
        dispatch_actions(&run_high(&mut bus, &[0, 200]), &mut sink);
        // 停顿：300ms 静默窗口
        for t in [300, 400, 600] {
            let actions = bus.on_energy_frame(0.001, t);
            dispatch_actions(&actions, &mut sink);
        }
        // 第二次开口
        dispatch_actions(&run_high(&mut bus, &[700, 900]), &mut sink);

        assert_eq!(bus.barge_in_count(), 2, "两次开口各打断一次");
        assert_eq!(
            bus.recorder_state(),
            RecorderState::Recording,
            "多轮之后仍在采集"
        );
    }
}
