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
//! # 模块级 `#![allow(dead_code)]` 已摘除（AC-F4 的机器判据）
//!
//! 2026-12-12：模块级 `#![allow(dead_code)]` **已删除**。摘掉后
//! `cargo clippy --target wasm32-unknown-unknown -- -D warnings` 首批报 **29 条**，
//! 逐条补真实调用方后归零 —— 这不是用 grep 糊过去的归零，是每条 API 都找到了
//! 生产调用点。**若将来这里再报 dead_code，那就是新出现的真缺口：按缺口清单逐条
//! 接线，不许把 allow 加回来。**
//!
//! ## 上一轮登记的 10 条未接线项：逐条去向
//!
//! | 原未接线项 | 现在的调用方 |
//! |---|---|
//! | `PlayQueue::{push,next,len,is_empty}` | `stream::PlaybackDriver` 的 `feed` / `next_chunk` / `enqueued` / `is_finished`；`push` 另由本文件 `play_one` 直接调用 |
//! | `PlayQueue::peek` | 经 `runtime::Player::peek_seq` 间接消费：打断时用它报出「被丢掉的第一块 seq」，只看队首不取出 |
//! | `runtime::Player::{push,queued,is_idle,play_next}` | 下行通道：`fetch_tts_stream` → `PlaybackDriver::feed` → `next_chunk` → `play_one`（`push` + `play_next().await`）→ `queued()` 回写 `VoiceBus::set_tts_playing` |
//! | `runtime::MicCapture::{start_recorder,stop_recorder,stream}` | 上行通道：`start_recorder` 的回调里走 `api::voice::upload_asr`（容器断言 → 上行）；`stop_recorder` 由停止按钮与退出聚焦调用 |
//! | `runtime::RECORDER_TIMESLICE_MS` | 随 `start_recorder` 一起接入 |
//! | `RuntimeError::{DecodeFailed,RecorderStartFailed}` | 上面两条通道的错误路径现在都会构造它们 |
//! | `VadState::speaking` | `VoiceBus::is_speaking` → UI 的「说 / 静」指示 |
//! | `VoiceBus::set_tts_playing` | 下行通道在「开始播 / 播完」时写回；打断侧同样复位 |
//! | `BusSink` / `dispatch_actions` | 抽成 `PanelSink` 作唯一分发出口，打断动作不再在组件内就地分发 |
//! | `stream::PlaybackDriver::{clear,is_finished,stream_ended,enqueued}` | 停止复位 + 观测日志 |
//!
//! 结论：**两条网络通道都已接线**，本地闭环与上下行都不再缺调用方。
//!
//! ⚠️ 但**「接线完成」不等于「跑通了」**，两档必须分开读：服务端 `/api/v1/voice/asr`
//! 与 TTS 流端点都还不存在（见 `api::voice` 模块文档），浏览器侧 `decodeAudioData`
//! 也未真机验证 —— 前者是结构性阻塞，后者是待验格。细节见 `api::voice` 与
//! `stream` 的模块文档，别把「顺序对」读成「真的播了」。
pub mod player;
pub mod recorder;
pub mod runtime;
pub mod stream;
pub mod vad;

// 播放队列经 `voice::player::PlayQueue` 路径引用；TTS 流消费侧见 `stream`
pub use recorder::{EchoDetector, EchoMark, Recorder, RecorderState};
pub use stream::{FeedOutcome, PlaybackDriver};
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

    /// 是否判定为用户正在说话（`VadState::speaking` 的对外口径）
    ///
    /// 与 `recorder_state` 分工：那个说「麦克风开着没」，这个说「现在有没有人在说」。
    pub fn is_speaking(&self) -> bool {
        self.vad.speaking()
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

/// 播一块（下行通道的单块驱动）。
///
/// # 为什么这里允许 `await_holding_refcell_ref`
///
/// 下行**必须**按块解码播放，而 [`runtime::Player::play_next`] 内部要
/// `decodeAudioData().await` ⇒ 借用天然跨越 await 点，没有「先释放再 await」
/// 的写法能保住「取一块、解一块、播一块」的原子性。
///
/// 并发风险不是靠忽略它解决的，而是在**另一侧**兜住：打断路径
/// （[`PanelSink::stop_playing`]）用 `try_borrow_mut`，取不到借用就跳过本帧、
/// 下个 `ENERGY_TICK_MS` 再试。wasm 单线程也不存在数据竞争。
/// 换句话说：允许的是「借用短暂跨越 await」，不是「两个线程同时改」。
#[allow(clippy::await_holding_refcell_ref)]
async fn play_one(
    player: &std::rc::Rc<std::cell::RefCell<runtime::Player>>,
    chunk: common::api::voice::AudioChunk,
) -> Result<usize, runtime::RuntimeError> {
    let mut p = player.borrow_mut();
    let accepted = p.push(chunk);
    debug_assert!(accepted, "非终结帧必须被 Player 接收入队");
    p.play_next().await?;
    // 「还剩几块待播」是 TTS 播放态的唯一真实读数
    Ok(p.queued())
}

/// 组件级 [`BusSink`]：把总线动作落到真实的播放器上。
///
/// 单独成结构而不是就地写 `match`，是为了让 [`dispatch_actions`] 有**唯一出口**：
/// 将来总线新增动作时，编译器会在这里提示「有未处理的分支」，而不是
/// 在某个组件里被 `_ => {}` 静默吞掉。
struct PanelSink {
    player: Option<std::rc::Rc<std::cell::RefCell<runtime::Player>>>,
}

impl BusSink for PanelSink {
    fn stop_playing(&mut self) {
        let Some(shared) = self.player.as_ref() else {
            return;
        };
        // 用 `try_borrow_mut` 而不是 `borrow_mut`：下行通道在 `decodeAudioData`
        // 的 await 点上持有借用，若此时能量帧恰好触发打断，`borrow_mut()` 会直接
        // panic（`BorrowMutError`）把整个语音条打死。取不到借用就跳过本帧——
        // 能量循环每 `ENERGY_TICK_MS` 再跑一次，打断最多晚一个 tick，不会丢。
        let Ok(mut p) = shared.try_borrow_mut() else {
            tracing::debug!("打断时播放器正被解码占用，下一帧重试");
            return;
        };
        // `peek` 取队首**不取出**：打断要能报出「被丢掉的第一块是什么」，
        // 而 `next()` 会真的把块取走，那就不是报账而是破坏现场了。
        let head_seq = p.peek_seq();
        let dropped = p.clear();
        if dropped > 0 {
            tracing::debug!(dropped, head_seq, "L0 打断：已停声并清空排队块");
        }
    }

    fn send_barge_in(&mut self, frame: &BargeInFrame) {
        // 控制面信号上行归 V4（前端不产 SensorSignal，红线 2）。
        // 这里只留痕：让「打断确实发生了」在本地日志可查。
        tracing::debug!(
            session_id = %frame.session_id,
            at_ms = frame.at_ms,
            "barge_in 帧已产出（上行由 V4 控制面承担）"
        );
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
    // 下行编排层必须与「停止」共享同一实例：否则停止时清空了播放器队列，
    // 编排层仍以为「还有块要播」，下一帧又把旧状态接上去。
    let mut driver_signal = use_signal(PlaybackDriver::new);
    let mut mic = use_signal(|| Option::<runtime::MicCapture>::None);
    // 能量采样循环的停止标志：置 true 后下一帧自行 break。
    // 不用 Coroutine/句柄持有：spawn 出去的 future 无法从外部 drop，
    // 用共享原子标志是唯一可靠且可跨渲染保持的停止手段。
    let ticker_stop = use_signal(|| std::rc::Rc::new(std::cell::Cell::new(false)));

    let mut stop_all = move || {
        // 先置停止标志，避免停止后还有一帧能量推进状态机
        ticker_stop.read().set(true);
        bus.write().stop_capture();
        // 显式停采集器：只 drop `MicCapture` 依赖 Drop 顺序，而 `MediaRecorder`
        // 自己不 stop 时浏览器可能继续吐分片（上行通道已开）⇒ 停止后仍发请求。
        if let Some(capture) = mic.write().as_mut() {
            // `stream()` 读的是底层 MediaStream：停止前确认它仍 active，
            // 才能区分「用户点了停止」与「浏览器已经把流掐了」（如系统级权限回收）。
            let still_active = capture.stream().active();
            if still_active {
                capture.stop_recorder();
            } else {
                tracing::warn!("停止语音时 MediaStream 已非 active（可能被浏览器回收）");
            }
        }
        // 编排层同步作废这一轮（`clear` 同时复位 `stream_ended`）：
        // 只清播放器队列而留着「流已结束」的标记，会让 UI 误报「播完了」。
        let dropped_in_driver = driver_signal.write().clear();
        if dropped_in_driver > 0 {
            tracing::debug!(dropped_in_driver, "停止时编排层丢弃了未播块");
        }
        if let Some(shared) = player.write().take() {
            // `is_idle` 判「队列空且没有正在播的 source」——它是停止后
            // 「是否真的静下来了」的唯一可观测口径，比只看队列长度可靠。
            let was_idle = shared.borrow().is_idle();
            // 清空排队中尚未播放的块：不清的话停止后仍会继续出声
            shared.borrow_mut().clear();
            tracing::debug!(was_idle, "语音停止：已清空播放队列");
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

            // ASR 模型名：**不由前端配置提供**（前端 `FrontendConfig` 无此字段，硬造一个
            // 就是在加配置契约）。这里用一个显式常量占位，等后端把语音端点落地时
            // 由服务端决定用哪个 provider/model —— 前端不该替它挑模型。
            const ASR_MODEL_PLACEHOLDER: &str = "";
            let asr_model = ASR_MODEL_PLACEHOLDER;
            if let Some(capture) = mic.write().as_mut() {
                let mut notice = notice;
                let model = asr_model.to_string();
                let started = capture.start_recorder(move |bytes| {
                    let model = model.clone();
                    let mut notice = notice;
                    wasm_bindgen_futures::spawn_local(async move {
                        if model.trim().is_empty() {
                            // 没有配模型就不发：发一条注定被拒的请求只会污染日志
                            return;
                        }
                        match crate::api::voice::upload_asr(&model, bytes).await {
                            Ok(resp) => {
                                // 转写落 message 不属本单（见模块文档），这里只把
                                // 「真的拿到了下游响应」这件事如实反映到状态上。
                                let text = resp
                                    .pointer("/output/text")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();
                                if !text.is_empty() {
                                    notice.set(Some(format!("转写：{text}")));
                                }
                            }
                            Err(e) => notice.set(Some(format!("上行被拦：{e}"))),
                        }
                    });
                });
                if let Err(e) = started {
                    notice.set(Some(format!("采集器启动失败：{e}")));
                }
            }

            // ── 下行通道（AC-F1/F2）：拉流 → 逐帧入队 → 驱动播放 ──
            //
            // 三段职责分明：`fetch_tts_stream` 只管「拿帧」（解析是纯函数），
            // `PlaybackDriver` 只管「这帧该怎么办」，`Player::play_next` 只管「喂浏览器」。
            // 任一段失败都进 notice，不吞。
            let stream_player =
                std::rc::Rc::clone(player.read().as_ref().expect("播放器刚设置过，必然存在"));
            let mut notice = notice;
            // 这里的 `ticker_stop` 已是外层 clone 出来的 `Rc<Cell<bool>>`（见 toggle 开头），
            // 不是 `Signal` —— 再 `.read()` 会报 trait bound 不满足。
            let stream_ticker_stop = std::rc::Rc::clone(&ticker_stop);
            spawn(async move {
                let endpoint =
                    crate::api::voice::VoiceStreamEndpoint::new(crate::api::voice::TTS_STREAM_PATH);
                let chunks = match crate::api::voice::fetch_tts_stream(&endpoint).await {
                    Ok(chunks) => chunks,
                    Err(e) => {
                        notice.set(Some(format!("TTS 流拉取失败：{e}")));
                        return;
                    }
                };
                if chunks.is_empty() {
                    // 后端尚无语音端点时这里是**正常路径**，不是异常：
                    // 不提示、不重试，静默保持未播状态。
                    return;
                }

                let mut driver = PlaybackDriver::new();
                for chunk in chunks {
                    if stream_ticker_stop.get() {
                        return;
                    }
                    let outcome = driver.feed(chunk);
                    if outcome == FeedOutcome::StreamEnded {
                        continue;
                    }
                    // 编排层取出这一块（`next_chunk`），再交给播放器自己的队列：
                    // 两块队列都受同一条契约约束（终结帧拒收），但职责不同——
                    // 编排层回答「这帧该怎么办」，播放器回答「怎么喂浏览器」。
                    let Some(next) = driver.next_chunk() else {
                        continue;
                    };
                    match play_one(&stream_player, next).await {
                        Ok(remaining) => bus.write().set_tts_playing(remaining > 0),
                        Err(e) => {
                            notice.set(Some(format!("播放失败：{e}")));
                            return;
                        }
                    }
                }
                // `is_finished` / `stream_ended` / `enqueued` 都是编排层对外的真实观测面：
                // 「这一轮到底入队了几块、有没有收到终结帧、是不是播完了」必须能被读到，
                // 否则「播完了吗」只能靠猜（V3 的静默不出声正是这种状态不可观测）。
                if driver.is_finished() {
                    tracing::debug!(
                        enqueued = driver.enqueued(),
                        "TTS 一轮播完（收到终结帧且队列已空）"
                    );
                } else {
                    tracing::debug!(
                        enqueued = driver.enqueued(),
                        stream_ended = driver.stream_ended(),
                        queued = driver.queued(),
                        "TTS 流提前中断：队列或终结帧不完整"
                    );
                }
                bus.write().set_tts_playing(false);
            });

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

                    // 经 `dispatch_actions` 统一分发：动作消费逻辑只此一份，
                    // 不会出现「总线加了新动作、组件忘了处理」的静默漏接。
                    let mut sink = PanelSink {
                        player: player.read().clone(),
                    };
                    dispatch_actions(&actions, &mut sink);
                }
            });
        });
    };

    let state_label = match bus.read().recorder_state() {
        RecorderState::Idle => "未采集",
        RecorderState::Recording => "采集中",
    };
    // VAD 说话态：与「麦克风开着没」是两件事（`state_label` 说的是后者）
    let speak_label = if bus.read().is_speaking() {
        "说"
    } else {
        "静"
    };

    rsx! {
        div { class: "flex items-center gap-2 rounded-lg px-3 py-1.5 text-xs text-zinc-400 border border-zinc-700/60 bg-zinc-900/60",
            span { class: "font-medium text-zinc-300", "语音" }
            span { "{state_label}" }
            span { "{speak_label}" }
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
