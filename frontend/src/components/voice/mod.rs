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
//! `SendBargeIn` / `VadStart` / `VadStop` → 交给 [`ControlUplink`] **异步**上行。
//! 整条链路**不 await 任何服务端响应**——服务端的 `finish-task` / `directive=cancel`
//! 是收到 barge_in **之后**的事，前端不等它（打断不请求许可）。
//!
//! # 2026-12-12 F2：控制帧上行已真接
//!
//! 此前 `send_barge_in` **只打一行日志**（「上行由 V4 控制面承担」），打断在
//! 前端是半截的。现在它经 [`HttpControlUplink`] 真发
//! `POST /api/v1/voice/control`，报文**严格只有 `{"kind":"…"}` 一个键**
//! （后端 `decode_control_frame` 的键集恒等于 `{kind}`，多一键即 400）。
//!
//! 时序口径（红线 1）：`stop_playing()` 在 `dispatch_actions` 里**先跑完**，
//! 上行是 `spawn_local` 出去的 fire-and-forget —— 上行慢不会让停声慢。
//!
//! ## 一处**语义升级**（不是范围外顺手改，是派单明确要求）
//!
//! `VadStart` / `VadStop` 此前在 `dispatch_actions` 里是空实现，注释写
//! 「VAD 边沿是观测不是副作用」。现在它们**也上行**（后端的 `vad_starts()` /
//! `vad_ends()` 计数器就是等这个），但**仍然不触发本地打断**——打断只由
//! `SendBargeIn` 触发，那条路径前面已经排好了 `StopPlaying`。
//!
//! # 红线 2 的落点
//!
//! [`BargeInFrame`] 只有 `session_id` 与 `at_ms` 两个标量，**没有任何音频字节字段**，
//! 且这两个标量**只进本地日志、不进上行报文**（报文只发 `kind`）。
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
//! | `PlayQueue::{push,next,len,is_empty}` | `runtime::Player::begin_next`（出队一块）/ `clear` / `queued`；`stream::PlaybackDriver` 的 `feed` / `next_chunk` / `enqueued` / `is_finished`（旧 HTTP TTS 流路径，A6 后仅测试用） |
//! | `PlayQueue::peek` | 经 `runtime::Player::peek_seq` 间接消费：打断时用它报出「被丢掉的第一块 seq」，只看队首不取出 |
//! | `runtime::Player::{push,queued,is_idle,begin_next,install_decoded}` | 下行通道（A6）：WS `speech` 帧 → `play_one`（`play_chunk` 两段式：同步取块 → 无借用 decode → 同步装 source）→ `queued()` 回写 `VoiceBus::set_tts_playing` |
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
//! ## 2026-12-31 语音回归修复（A 定格 / C 无声）口径变更
//!
//! - `play_one` 不再跨 `decodeAudioData` await 持 `RefMut`（改两段式，见 [`play_chunk`]）：
//!   旧写法在解码 await 期间任何一次重渲染走到渲染体 `player.borrow()` 就
//!   `already mutably borrowed` panic，被 dioxus 0.7 `catch_unwind` 吞成组件定格。
//! - 下行 `transcript` 帧只做字幕（`subtitle` 信号），**不再送 HTTP TTS 复读**；
//!   Agent 声音走 WS `speech` 帧（`call::pump_downlink` → [`play_one`]）。
//! - `fetch_tts_stream` / `speak_text` 链路已从生产拆除（`api::voice` 的 TTS 流解析层
//!   保留为 `#[allow(dead_code)]`，`TTS_STREAM_PATH` 字面量被后端测试 include_str! 钉住）。
//!
//! ⚠️ 但**「接线完成」不等于「跑通了」**，两档必须分开读（**2026-12-13 校准**）：
//! 服务端两个端点**都已存在并注册**（`POST /api/v1/voice/asr`、`GET /api/v1/voice/tts/stream`，
//! 见 `src/handlers/voice/` 与 `router.rs` 的 `/voice` nest），所以「服务端缺端点」这条
//! 结构性阻塞**已解除**。仍有两格是待验而非已验：①浏览器侧 `decodeAudioData` 未真机验证；
//! ②`MediaRecorder` **原生**字节未在真端点跑过（服务端按魔数嗅探，同族同魔数，
//! 联调打一行日志即可闭合）。细节见 `api::voice` 与 `stream` 的模块文档，
//! 别把「顺序对」读成「真的播了」。
pub mod call;
pub mod capture;
pub mod player;
pub mod recorder;
pub mod runtime;
pub mod stream;
pub mod vad;
pub mod vision;

// 播放队列经 `voice::player::PlayQueue` 路径引用；TTS 流消费侧见 `stream`
pub use recorder::{EchoDetector, EchoMark, Recorder, RecorderState};
pub use stream::PlaybackDriver;
pub use vad::{VadConfig, VadEvent, VadState};

use crate::api::voice::ControlKind;
use dioxus::prelude::*;

/// 能量采样节拍（毫秒）。100ms 对齐 `AnalyserNode` 的常规轮询，也保证 150ms 的
/// VAD 开口窗口至少能采到 2 个点（更慢就会漏掉短促插话）。
pub const ENERGY_TICK_MS: u32 = 100;

/// `MediaRecorder.stop()` → `start()` 之间的等待（毫秒）。
///
/// `stop()` 是**排队异步**的：紧接着 `new MediaRecorder` + `start` 时旧的可能还没
/// 真停，两段字节会交错——后果比「只有首段可转写」更糟（服务端会切出畸形段）。
/// 所以 `vad_end` 之后的顺序是 `stop()` → 等两个 settle → `detach_recorder()`
/// → `start()`。这个值是**起点不是标定结论**：真机上若仍观察到交错（段号日志），
/// 调大它即可，不需要改代码路径。
// 只在 wasm 档被用（host 档没有 MediaRecorder，也就没有重启顺序可言）
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const RESTART_SETTLE_MS: u32 = 50;

/// L0 打断的**本地**留痕（红线 2：无正文、无字节）
///
/// ⚠️ 2026-12-12 F2 起口径变了：这两个字段只用于**本地日志**，
/// **不进上行报文**——线上只发 `{"kind":"barge_in"}` 一个键。后端
/// `decode_control_frame` 把键集收紧成严格等于 `{kind}`，多带一个 `session_id`
/// 就换来一次 400（`unexpected_control_frame_field`）。
///
/// 仍然成立的部分：前端**不产 SensorSignal**，打断是控制面的一条 HTTP 帧，
/// 不是刺激通道里的信号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BargeInFrame {
    /// 会话 ID（**只用于本地日志**；报文里不发，后端无消费方且会 400）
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

    /// 当前是否在播（A15：由播放层按真实 `onended` 计数同步写入，非「队列剩几块」）
    pub fn is_tts_playing(&self) -> bool {
        self.tts_playing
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
    /// 停掉当前播放（**同步**，红线 1）
    fn stop_playing(&mut self);
    /// 发出 barge_in 控制帧（`frame` 只用于本地日志，不进报文）
    fn send_barge_in(&mut self, frame: &BargeInFrame);
    /// 发出非打断类控制帧（`vad_start` / `vad_end`）
    ///
    /// 与 `send_barge_in` 分开而不是共用一个 `kind` 参数：`barge_in` 前面必须
    /// 紧挨着一次 `stop_playing`，两条路径的**时序契约不同**。合并成一个方法会让
    /// 「VAD 边沿也顺带停播」这种错在签名上看起来合理。
    fn send_control(&mut self, kind: ControlKind);
}

/// 控制帧上行通道（**唯一出口**）
///
/// 抽成 trait 的原因与 [`BusSink`] 同：让「有没有真的发出去」变成可计数的
/// 断言，而不是「日志里有没有这句话」。host 测试里换成假实现数调用次数，
/// 真实现（[`HttpControlUplink`]）只在 wasm 里跑。
pub trait ControlUplink {
    /// 送出一条控制帧。**fire-and-forget**：调用方不等结果、也不看结果。
    fn dispatch(&mut self, kind: ControlKind);
}

/// 真上行：`spawn_local` + `post_control_frame`，失败落 `notice`、绝不吞。
///
/// 为什么是 fire-and-forget 而不是 `async fn`：打断的第一要素是「立刻停声」，
/// `stop_playing()` 在调用本方法**之前**已经同步执行完了。如果这里返回一个
/// future 交给调用方 await，那么「上行慢」就会变成「停声慢」——红线 1 不许。
struct HttpControlUplink {
    /// 与 TTS/ASR 失败共用的提示通道
    notice: Signal<Option<String>>,
    /// 控制帧目标 Agent（query 寻址，后端按 Agent 隔离语音会话 / 打断状态）
    agent_id: String,
}

impl ControlUplink for HttpControlUplink {
    fn dispatch(&mut self, kind: ControlKind) {
        let mut notice = self.notice;
        let agent_id = self.agent_id.clone();
        wasm_bindgen_futures::spawn_local(async move {
            match crate::api::voice::post_control_frame(kind, &agent_id).await {
                // 分叉只按 `is_normal()` 判：`ignored_not_enabled` 是配置异常
                // （后端语音会话根本没开，打断与 VAD 计数全都不生效），其余三态
                // 都是正常。不提示的话，界面看起来一切正常，只是什么都不做——
                // 本仓最烦的一类缺陷。
                //
                // 用 `is_normal()` 而不是直接 match 那个变体：将来后端加第五态时，
                // 未知取值会默认落到「异常」侧被看见，不会被静默当正常吞掉。
                Ok(disposition) if !disposition.is_normal() => notice.set(Some(format!(
                    "控制帧 {} 未生效：后端语音会话未开启（{disposition:?}）",
                    kind.as_str()
                ))),
                Ok(disposition) => {
                    tracing::debug!(kind = kind.as_str(), ?disposition, "控制帧上行已受理");
                }
                // 上行失败不许吞（与 TTS/ASR 失败的呈现一致）
                Err(e) => notice.set(Some(format!("控制帧上行失败：{e}"))),
            }
        });
    }
}

/// 执行总线产出的动作序列
pub fn dispatch_actions(actions: &[BusAction], sink: &mut impl BusSink) {
    for action in actions {
        match action {
            BusAction::StopPlaying => sink.stop_playing(),
            BusAction::SendBargeIn(frame) => sink.send_barge_in(frame),
            // ⚠️ 2026-12-12 **语义升级**（F2）：VAD 边沿此前在这里是空实现，
            // 注释写「是观测不是副作用」——那让后端的 `vad_starts()` / `vad_ends()`
            // 计数器永远为 0，等于两个计数器白建。
            //
            // 现在的口径：**边沿也上行**（后端的计数器就是等这个），但**仍然不触发
            // 本地打断**——`VadStart` 只发控制帧，`stop_playing` 不在这里被调用，
            // 打断只由 `SendBargeIn` 触发（那条路径前面已经排好了 `StopPlaying`）。
            //
            // 换句话说：观测事实进了控制面，判定权还在 `VoiceBus::on_vad_start`。
            BusAction::VadStart => sink.send_control(ControlKind::VadStart),
            BusAction::VadStop => sink.send_control(ControlKind::VadEnd),
            // 回声标记仍是**纯观测**：绝不转成任何控制帧（P4 的
            // `barge_in_count == 0` 保护）。本单只加 VAD 上行，不改这条判定。
            BusAction::EchoObserved(_) => {}
        }
    }
}

/// 播一块的**借用纪律唯一实现**（[`play_one`] 是它的薄封装）。
///
/// # 为什么是两段式（2026-12-31 定格缺陷的结构性修复）
///
/// 旧写法 `let mut p = player.borrow_mut(); p.push(chunk); p.play_next().await?;`
/// 把 `RefMut` 跨 `decodeAudioData` 的 await 持有 —— 期间任何一次重渲染
/// （1s ticker / bus.write / notice.set 都会）走到渲染体的 `player.borrow()`
/// 就是 `already mutably borrowed` panic；dioxus 0.7 `catch_unwind` 在 wasm 上把
/// 渲染 panic 吞成 `Element::Err(CapturedPanic)`，表现就是「整个面板永久定格」。
///
/// 现在拆成三个窗口，**await 全程不持有任何 `RefCell` 借用**：
/// 1. 同步窗口①：`borrow_mut` → 入队 + 出队一块（`enqueue_and_take`）→ 块结束即释放；
/// 2. 无借用窗口：`decode().await`（`decodeAudioData`）；
/// 3. 同步窗口②：`borrow_mut` → `install_decoded`（打断代数不符则丢弃不起播）→ `queued_len`。
async fn play_chunk<S, D, Fut>(
    shared: &std::rc::Rc<std::cell::RefCell<S>>,
    chunk: common::api::voice::AudioChunk,
    decode: D,
) -> Result<usize, runtime::RuntimeError>
where
    S: runtime::PlaybackSeam,
    D: FnOnce(S::Pending) -> Fut,
    Fut: std::future::Future<Output = Result<S::Decoded, runtime::RuntimeError>>,
{
    // 窗口①：不可含 await（块结束即释放借用）
    let pending = {
        let mut p = shared.borrow_mut();
        p.enqueue_and_take(chunk)
    };
    let Some(pending) = pending else {
        return Ok(shared.borrow().queued_len());
    };
    // 无借用窗口：decodeAudioData 的 await 期间 `try_borrow` 必然成功
    let decoded = decode(pending).await?;
    // 窗口②：同步装 source 起播
    let mut p = shared.borrow_mut();
    p.install_decoded(decoded)?;
    Ok(p.queued_len())
}

/// 播一块（下行通道的单块驱动）：[`play_chunk`] 的具体化 ——
/// `PendingPlayback::decode` 就是真实的 `decodeAudioData`。
async fn play_one(
    player: &std::rc::Rc<std::cell::RefCell<runtime::Player>>,
    chunk: common::api::voice::AudioChunk,
) -> Result<usize, runtime::RuntimeError> {
    play_chunk(player, chunk, runtime::PendingPlayback::decode).await
}

/// 组件级 [`BusSink`]：把总线动作落到真实的播放器上。
///
/// 单独成结构而不是就地写 `match`，是为了让 [`dispatch_actions`] 有**唯一出口**：
/// 将来总线新增动作时，编译器会在这里提示「有未处理的分支」，而不是
/// 在某个组件里被 `_ => {}` 静默吞掉。
struct PanelSink {
    player: Option<std::rc::Rc<std::cell::RefCell<runtime::Player>>>,
    /// 控制帧上行通道（真实现：`spawn_local` + HTTP）
    uplink: HttpControlUplink,
    /// 通话模式下的 WS 上行路由（有它就优先走 WS：通话期间控制帧属于这条会话，
    /// 走 `/voice/control` 会落到另一条上下文上）
    #[cfg(target_arch = "wasm32")]
    ws: Option<std::rc::Rc<std::cell::RefCell<call::UplinkRouter<call::WebSocketSink>>>>,
}

impl PanelSink {
    /// 控制帧的**唯一分流点**：有 WS 走 WS，否则走 HTTP
    fn dispatch_control(&mut self, kind: ControlKind) {
        #[cfg(target_arch = "wasm32")]
        if let Some(ws) = self.ws.as_ref() {
            ws.borrow_mut().send_control(kind);
            return;
        }
        self.uplink.dispatch(kind);
    }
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
        // 本地留痕：`session_id` / `at_ms` **只进日志、不进报文**（后端键集恒等于
        // `{kind}`，多一个字段就是 400）。
        tracing::debug!(
            session_id = %frame.session_id,
            at_ms = frame.at_ms,
            "L0 打断：停声已同步完成，控制帧转异步上行"
        );
        // 上行是第 2 步，且**不 await**：`stop_playing` 在 dispatch 里已经先跑完了。
        self.dispatch_control(ControlKind::BargeIn);
    }

    fn send_control(&mut self, kind: ControlKind) {
        // VAD 边沿：只上行，不碰播放器（本地不打断）
        tracing::debug!(kind = kind.as_str(), "VAD 边沿：控制帧转异步上行");
        self.dispatch_control(kind);
    }
}

// ─────────────────── 五期 C6：通话链路的三个 helper ───────────────────

/// 消费通话 WS 下行帧：**`speech` → 播放；`transcript` → 只做字幕**（A6）。
///
/// 旧链路把 `transcript`（用户转写）送 `fetch_tts_stream` 复读 —— 方向错了：
/// 服务端 T9 之后 `emit_transcript` 发的是**用户**说的话，Agent 的声音走
/// `{"kind":"speech","sentence","audio","seq","last"}`（`voice/output.rs:499-510`）。
/// 编排本身在 [`call::pump_downlink`]（host 单测跑的就是这份代码），这里只做注入：
/// 字幕写 `subtitle` 信号，每一块 speech 音频交给 [`play_one`]，整句串接重试走
/// 同一条「无借用 decode → 同步装 source」通道（[`play_bytes`]）。
///
/// 单飞是天然的：`pump_downlink` 串行 await `on_speech`，同一时刻只有一条
/// `play_one` 在跑（旧版 `RefMut` 跨 await 的并发风险已由两段式借用纪律消除）。
///
/// A17：收到 speech 时 `AudioContext` 仍是 `suspended`（autoplay 未解锁）⇒ 落
/// notice「点一下页面以解锁声音」，不静默无声也不卡住（挂断按钮照常可用）。
async fn consume_downlink(
    receiver: futures_channel::mpsc::UnboundedReceiver<String>,
    player: std::rc::Rc<std::cell::RefCell<runtime::Player>>,
    mut bus: Signal<VoiceBus>,
    notice: Signal<Option<String>>,
    mut subtitle: Signal<Option<String>>,
    stop: std::rc::Rc<std::cell::Cell<bool>>,
) {
    let boundary_player = std::rc::Rc::clone(&player);
    // 上一次读到的代数：`try_borrow` 偶发失败时沿用它（回落 0 会被误判成「代数变了」
    // 而误丢正常句）。代数只在 `clear()` 时单调自增，沿用旧值只会晚一拍发现打断。
    let last_generation = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let boundary = move || {
        if let Ok(p) = boundary_player.try_borrow() {
            let g = p.generation();
            last_generation.set(g);
            g
        } else {
            last_generation.get()
        }
    };
    let player_for_speech = std::rc::Rc::clone(&player);
    let player_for_retry = std::rc::Rc::clone(&player);
    let stats = call::pump_downlink(
        receiver,
        boundary,
        move |frame: call::TranscriptFrame| {
            // transcript 只做字幕（interim / final 都刷最新一行），**绝不送 TTS**
            if !frame.text.trim().is_empty() {
                subtitle.set(Some(frame.text));
            }
        },
        move |frame: call::SpeechFrame| {
            let player = std::rc::Rc::clone(&player_for_speech);
            let mut bus = bus;
            let mut notice = notice;
            let stop = std::rc::Rc::clone(&stop);
            async move {
                if stop.get() {
                    return true;
                }
                // A17：解锁态检查（只提示、不阻断：播放照常尝试）
                let unlocked = player.try_borrow().map(|p| p.is_unlocked()).unwrap_or(true);
                if !unlocked {
                    notice.set(Some("声音尚未解锁：点一下页面以解锁声音".to_string()));
                }
                match play_one(&player, frame.chunk).await {
                    Ok(_) => {
                        // A15：播放态由真实的「在播计数 + 队列」决定（不是「队列剩 0」）
                        let playing = player
                            .try_borrow()
                            .map(|p| p.is_playing())
                            .unwrap_or(false);
                        bus.write().set_tts_playing(playing);
                        true
                    }
                    Err(e) => {
                        // 本块解码失败：不立刻报错，交给句尾整句串接重试（A13）
                        tracing::warn!(error = %e, sentence = frame.sentence, "speech 块解码失败，等句尾整句重试");
                        false
                    }
                }
            }
        },
        move |bytes: Vec<u8>| {
            let player = std::rc::Rc::clone(&player_for_retry);
            let mut notice = notice;
            async move {
                // A13：整句串接重试一次（同一条 play_chunk 通道，不经队列）
                let pending = match player.try_borrow() {
                    Ok(p) => p.pending_bytes(bytes),
                    Err(_) => {
                        notice.set(Some("语音播放失败：播放器正忙，已跳过一句".to_string()));
                        return false;
                    }
                };
                let decoded = pending.decode().await;
                let applied = match decoded {
                    Ok(decoded) => match player.try_borrow_mut() {
                        Ok(mut p) => p.install_decoded(decoded),
                        Err(_) => {
                            notice.set(Some("语音播放失败：播放器正忙，已跳过一句".to_string()));
                            return false;
                        }
                    },
                    Err(e) => Err(e),
                };
                match applied {
                    Ok(true) => {
                        let playing = player
                            .try_borrow()
                            .map(|p| p.is_playing())
                            .unwrap_or(false);
                        bus.write().set_tts_playing(playing);
                        true
                    }
                    Ok(false) => true, // 已打断：丢弃不算失败
                    Err(e) => {
                        notice.set(Some(format!("语音播放失败（已跳过一句）：{e}")));
                        false
                    }
                }
            }
        },
    )
    .await;
    bus.write().set_tts_playing(false);
    tracing::debug!(
        speeches = stats.speeches,
        sentence_ends = stats.sentence_ends,
        transcriptions = stats.transcriptions,
        unknown = stats.unknown,
        stale = stats.stale,
        deferred = stats.deferred,
        retried = stats.retried,
        skipped = stats.skipped,
        "通话下行编排结束（speech → 播放；transcript → 字幕；未知帧计数不再静默丢）"
    );
}

/// 视觉下行帧消费（v2.1 §10）：判 `ORZV` 魔数 + kind，**v1 不出图**。
///
/// 解析走纯逻辑 [`vision::parse_downlink`]（host 单测覆盖同一份代码）：
/// - `Cloud`（0x01 云端画面）→ 计数（**预留**：不实现出图）；
/// - `UnknownKind` / `Malformed`（长度 < 5 / 魔数不符）→ 丢弃 + 计数，**不 panic**。
///
/// 与音频上行完全无关：视觉走二进制帧的上行侧在 [`run_vision_pump`]，
/// 本函数只消费**下行**（服务端今天为零调用，通道先接好）。
async fn consume_downlink_binary(
    mut receiver: futures_channel::mpsc::UnboundedReceiver<Vec<u8>>,
) -> vision::DownlinkStats {
    let mut stats = vision::DownlinkStats::default();
    while let Ok(bytes) = receiver.recv().await {
        stats.record(vision::parse_downlink(&bytes));
    }
    tracing::debug!(
        cloud = stats.cloud_frames,
        unknown = stats.unknown_kind,
        malformed = stats.malformed,
        "视觉下行帧消费结束（ORZV 解析；v1 只计数、不出图）"
    );
    stats
}

/// 上行路由的具体 socket 类型：浏览器档是真 `WebSocket`，其余档是 `NullSocket`
/// （不建连、但类型一致，所以上层代码只有一套）。
#[cfg(target_arch = "wasm32")]
type WsRouter = call::UplinkRouter<call::WebSocketSink>;
#[cfg(not(target_arch = "wasm32"))]
type WsRouter = call::UplinkRouter<call::NullSocket>;

/// 通话 WS 的业务句柄（上行路由 + 下行文本流）。
///
/// 回调 Closure / 连接对象已下沉到 [`crate::hooks::use_web_socket`] 基建，
/// 由 hook 的 `UseWebSocket` 随组件生命周期持有 —— 这里不再需要「守卫」类型。
type CallWsHandles = (
    std::rc::Rc<std::cell::RefCell<WsRouter>>,
    futures_channel::mpsc::UnboundedReceiver<String>,
    // 下行二进制帧（ORZV 视觉帧，v2.1 §10）：与文本帧同一条 onmessage 分流
    futures_channel::mpsc::UnboundedReceiver<Vec<u8>>,
);

/// 建立通话 WS 并就绪上行路由。
///
/// 返回 `(上行路由, 下行文本 receiver)`。握手失败分两类提示（R9-2 / R16）：
/// URL 都建不出来（origin 不可用）与握手被拒（多半是登录过期）。
///
/// 非浏览器目标恒返回 `None`：`WebSocket` 在 host 上构造即 panic，那里没有通话能力。
#[cfg(target_arch = "wasm32")]
fn connect_call_ws(
    params: &call::CallWsParams,
    mut notice: Signal<Option<String>>,
    mut ws: crate::hooks::UseWebSocket,
    on_close: EventHandler<crate::hooks::WsCloseKind>,
) -> Option<CallWsHandles> {
    let origin = current_api_base();
    let url = match call::build_call_ws_url(&origin, params) {
        Ok(url) => url,
        Err(e) => {
            // origin 为 "null"（sandbox iframe / file:）：不是网络错误，也别重试
            notice.set(Some(e.to_string()));
            return None;
        }
    };
    tracing::debug!(%url, "通话 WS 握手开始");

    // 握手失败文案由基建回调给出（R9-2 / R16）：登录过期导致的 302 不写「网络异常」。
    let error_cb = EventHandler::new(move |_| {
        notice.set(Some(call::HANDSHAKE_REJECTED_NOTICE.to_string()));
    });
    let callbacks = crate::hooks::WsCallbacks {
        on_error: Some(error_cb),
        on_close: Some(on_close),
    };

    match ws.open(&url, callbacks, true) {
        Ok(opened) => {
            let sink = call::WebSocketSink::new(opened.socket);
            Some((
                std::rc::Rc::new(std::cell::RefCell::new(call::UplinkRouter::new(sink))),
                opened.receiver,
                opened.binary_receiver,
            ))
        }
        Err(e) => {
            notice.set(Some(format!(
                "{}（{}）",
                call::HANDSHAKE_REJECTED_NOTICE,
                e.message()
            )));
            None
        }
    }
}

/// 非浏览器目标：没有 `WebSocket`，恒无通话通道。
///
/// 保留同签名是为了让上层「拨号 → 建 WS → 开采集」的编排**只有一份**；
/// host 档在这里返回 `None`，上层自然退回 HTTP ASR 上行。
#[cfg(not(target_arch = "wasm32"))]
fn connect_call_ws(
    _params: &call::CallWsParams,
    _notice: Signal<Option<String>>,
    _ws: crate::hooks::UseWebSocket,
    _on_close: EventHandler<crate::hooks::WsCloseKind>,
) -> Option<CallWsHandles> {
    None
}

/// 当前同源地址（`config::current_config().api_base_url`）
#[cfg(target_arch = "wasm32")]
fn current_api_base() -> String {
    crate::config::current_config().api_base_url.clone()
}

/// 收麦克风：停采集器 → 等尾片 settle → drop（`MicCapture::drop` → `release_tracks`
/// → `stop_stream_tracks`）。`stop_all` / `on_ws_close` / `use_drop` 三条收尾路径共用。
///
/// # 顺序（F2：不丢尾片，与 `vad_end` 重启同款纪律）
///
/// 1. `stop_recorder()` —— 触发补发尾片（R10-2：尾片属于正在结束的那一段，
///    必须照常经 `on_slice` 推上去）；
/// 2. 等 `RESTART_SETTLE_MS` —— 尾片的 `ondataavailable` → `blob.array_buffer()`
///    微任务跑完（`ondata` 闭包仍由 `capture` 持有）；
/// 3. `drop(capture)` —— `MicCapture::drop` → `release_tracks()` →
///    `stop_stream_tracks(&self.stream)`，轨道 `stop()` 后浏览器才熄灭麦克风指示灯。
///
/// 若在第 1 步同一同步块里就停轨，轨道立刻 `ended`，尾片可能被截断。
///
/// # 为什么先 `take()` 出 Signal 再延迟 drop
///
/// 若把 `mic.set(None)` 延后到 settle 之后，50ms 内新开的一通通话会被旧收尾的
/// `set(None)` 清掉（串扰）。take 出来交给本函数的 detached `spawn_local` 自己
/// 持有、settle 后 drop，signal 立刻归 `None` 且不影响新通话。
///
/// `spawn_local` 而非 `spawn`：组件卸载（`use_drop`）路径里后者的 future 已被取消。
fn release_mic_after_tail(capture: Option<runtime::MicCapture>) {
    let Some(mut capture) = capture else {
        return;
    };
    if capture.stream().active() {
        capture.stop_recorder();
    } else {
        tracing::warn!("释放麦克风时 MediaStream 已非 active（可能被浏览器回收）");
    }
    wasm_bindgen_futures::spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(RESTART_SETTLE_MS).await;
        drop(capture);
    });
}

/// 立即停视觉采集（摄像头 / 共享屏幕）：状态机回 `Idle` → 取走句柄并停掉所有
/// video 轨 → UI 摄像头 / 共享屏幕两路回关态。幂等：重复调用不 panic、不重复 stop。
///
/// # 与 `release_mic_after_tail` 的差别（为什么这里不等）
///
/// 视觉没有尾片要 settle，挂断时必须在**同一帧**就停轨（摄像头 / 屏幕共享的
/// 指示灯不许等麦克风 tail 的 `RESTART_SETTLE_MS`）。`VisionCapture::release_tracks`
/// 自带 `tracks_released` 幂等闸（照 `MicCapture` 范式），`Drop` 也走同一个函数。
///
/// 媒体键四态（方案 v2 §2 的四态表）：关 / 开 / 请求中 / 不可用
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKeyState {
    Off,
    On,
    Requesting,
    Unavailable,
}

/// 视觉键的状态派生：**以状态机为准**（`Active(source)` 才算开），
/// 避免「controls 显示已开、其实轨道早就断了」的假开态。
fn vision_key_state(source: capture::CaptureSource, state: capture::CaptureState) -> MediaKeyState {
    use capture::CaptureState;
    match state {
        CaptureState::Active(s) if s == source => MediaKeyState::On,
        CaptureState::Requesting(s) if s == source => MediaKeyState::Requesting,
        // 另一路正在请求中（互斥）：这一路此刻不可用
        CaptureState::Requesting(_) => MediaKeyState::Unavailable,
        _ => MediaKeyState::Off,
    }
}

/// 媒体键的 Tailwind class（四态，方案 v2 §2 原表）
fn media_key_class(state: MediaKeyState) -> &'static str {
    match state {
        MediaKeyState::On => {
            "rounded-lg border border-emerald-600/70 bg-emerald-600/15 text-emerald-300 hover:bg-emerald-600/25 py-2 flex flex-col items-center gap-0.5"
        }
        MediaKeyState::Requesting => {
            "rounded-lg border border-zinc-600/70 bg-zinc-800/60 text-zinc-400 hover:bg-zinc-700/60 py-2 flex flex-col items-center gap-0.5 opacity-60 cursor-not-allowed"
        }
        MediaKeyState::Off | MediaKeyState::Unavailable => {
            "rounded-lg border border-zinc-600/70 bg-zinc-800/60 text-zinc-400 hover:bg-zinc-700/60 py-2 flex flex-col items-center gap-0.5"
        }
    }
}

/// 请求中 / 不可用 → 按钮 disabled（不许连点拉起第二路 Promise）
fn media_key_disabled(state: MediaKeyState) -> bool {
    matches!(
        state,
        MediaKeyState::Requesting | MediaKeyState::Unavailable
    )
}

/// 麦克风键两行文案（emoji, 名称）
fn mic_key_label(on: bool) -> (&'static str, &'static str) {
    if on {
        ("🎤", "麦克风")
    } else {
        ("🔇", "麦克风")
    }
}

/// 声音键两行文案（emoji, 名称）
fn speaker_key_label(on: bool) -> (&'static str, &'static str) {
    if on {
        ("🔊", "声音")
    } else {
        ("🔈", "声音")
    }
}

/// 视觉键两行文案（四态表：关/开/请求中/不可用）
fn vision_key_label(
    source: capture::CaptureSource,
    state: MediaKeyState,
) -> (&'static str, &'static str) {
    use capture::CaptureSource;
    match (source, state) {
        (CaptureSource::Camera, MediaKeyState::Requesting) => ("⏳", "授权中"),
        (CaptureSource::Screen, MediaKeyState::Requesting) => ("⏳", "选择中"),
        (CaptureSource::Camera, MediaKeyState::On) => ("📹", "摄像头"),
        (CaptureSource::Camera, _) => ("📷", "摄像头"),
        (CaptureSource::Screen, MediaKeyState::On) => ("🖥️", "共享中"),
        (CaptureSource::Screen, _) => ("🖥️", "共享屏幕"),
    }
}

/// # 三条来源共用这一条收尾
///
/// 1. 点「关闭」按钮（`toggle_camera` / `toggle_screen` 的关方向）；
/// 2. 浏览器「停止共享」系统条 / 设备拔出 → `track.onended` → `on_ended` 回调；
/// 3. 挂断 / `release_mic_after_tail` 三调用点 / `use_drop` 的收尾。
fn release_vision(
    mut vision: Signal<Option<runtime::VisionCapture>>,
    mut controls: Signal<call::CallControls>,
    mut machine: Signal<capture::CaptureMachine>,
    mut pump: Signal<Option<std::rc::Rc<std::cell::RefCell<vision::FrameScheduler>>>>,
) {
    // 同帧停抽帧（幂等）：take 出调度器 → stop；抽帧循环下一拍见 !is_running 自断。
    // 与视轨释放同一同步块：挂断 / 点关闭 / track.onended 三条路径都走这里。
    if let Some(scheduler) = pump.write().take() {
        scheduler.borrow_mut().stop();
    }
    machine.write().on_stopped();
    if let Some(mut v) = vision.write().take() {
        v.release_tracks();
    }
    controls.write().set_camera_on(false);
    controls.write().set_screen_on(false);
}

/// 视觉抽帧上行循环（浏览器落点）：到期 → 抽一帧 JPEG → 拼 `[ORZV][kind]` → 走
/// `UplinkRouter::push_vision_frame`（同一条 `send_binary` 出口）。
///
/// 节拍由纯逻辑 [`vision::FrameScheduler`] 决定（默认 3s/帧、一处可调）；
/// 停止由 [`release_vision`] 调 `scheduler.stop()` 同帧生效（循环下一拍见
/// `!is_running` 或换代即退出，不重复抽帧）。
///
/// - 摄像头与屏幕**同一路**：只有 `kind`（0x02 / 0x03）随活跃源变；
/// - 没有通话 WS（`ws_router` 为空）时**不抽帧**（无出口可发，空抽是浪费）；
/// - `grab_jpeg` 返回 `None`（视频未出帧 / 上一拍在飞）→ 本拍跳过。
fn spawn_vision_pump(
    vision: Signal<Option<runtime::VisionCapture>>,
    mut pump: Signal<Option<std::rc::Rc<std::cell::RefCell<vision::FrameScheduler>>>>,
    ws_router: Signal<Option<std::rc::Rc<std::cell::RefCell<WsRouter>>>>,
    capture_machine: Signal<capture::CaptureMachine>,
) {
    let scheduler = std::rc::Rc::new(std::cell::RefCell::new(vision::FrameScheduler::new(
        vision::DEFAULT_VISION_POLICY,
    )));
    scheduler.borrow_mut().start(js_sys::Date::now() as u64);
    let generation = scheduler.borrow().generation();
    pump.set(Some(std::rc::Rc::clone(&scheduler)));
    tracing::info!(
        interval_ms = scheduler.borrow().interval_ms(),
        "视觉抽帧节拍启动（默认 3s/帧）"
    );
    wasm_bindgen_futures::spawn_local(async move {
        let mut frame_pump: Option<runtime::VisionFramePump> = None;
        loop {
            gloo_timers::future::TimeoutFuture::new(vision::SCHEDULER_TICK_MS).await;
            // 停 / 换代 → 本循环退出（同帧停抽帧：stop() 已由 release_vision 做过）
            let alive = scheduler
                .try_borrow()
                .map(|s| s.is_running() && s.generation() == generation)
                .unwrap_or(false);
            if !alive {
                break;
            }
            // 活跃源（摄像头 / 屏幕；None = 没在采）
            let active = capture_machine.try_read().ok().and_then(|m| m.active());
            let due = {
                let Ok(mut s) = scheduler.try_borrow_mut() else {
                    continue;
                };
                vision::poll_due_frame(&mut s, js_sys::Date::now() as u64, active)
            };
            let Some(kind) = due else { continue };
            let Some(source) = active else { continue };
            // 没有通话 WS 出口不抽帧
            let router = ws_router.try_read().ok().and_then(|r| r.clone());
            let Some(router) = router else { continue };
            if frame_pump.is_none() {
                let stream = vision
                    .try_read()
                    .ok()
                    .and_then(|v| v.as_ref().map(|vc| vc.stream().clone()));
                let Some(stream) = stream else { continue };
                match runtime::VisionFramePump::attach(&stream, source) {
                    Ok(attached) => frame_pump = Some(attached),
                    Err(e) => {
                        tracing::warn!(error = %e, "视觉抽帧器搭建失败，本拍跳过");
                        continue;
                    }
                }
            }
            let Some(pump_ref) = frame_pump.as_ref() else {
                continue;
            };
            let jpeg = match pump_ref.grab_jpeg().await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "视觉抽帧失败，本拍跳过");
                    continue;
                }
            };
            // 抽帧是 await 点（toBlob + array_buffer 要几十毫秒）：等的这段时间里
            // 很可能已经挂断 / 停止共享 / 换代（release_vision → stop()）。复查一次，
            // 已停就不许把这一帧再送上行 —— 否则「停止共享」后还会漏出一帧（隐私边界）。
            let still_alive = scheduler
                .try_borrow()
                .map(|s| s.is_running() && s.generation() == generation)
                .unwrap_or(false);
            if !still_alive {
                break;
            }
            // 变化门控接口位（v2.2 §3：默认 None = 固定节拍全通；开 MAD 时在这挂）
            let policy = scheduler
                .try_borrow()
                .map(|s| s.policy())
                .unwrap_or(vision::DEFAULT_VISION_POLICY);
            if !policy.gate_allows(&jpeg) {
                continue;
            }
            if let Ok(mut r) = router.try_borrow_mut() {
                match r.push_vision_frame(kind, &jpeg) {
                    call::VisionUplinkOutcome::Sent { bytes } => tracing::info!(
                        kind = kind.wire_byte(),
                        source = pump_ref.source().label(),
                        bytes,
                        "[ORZV][0x{:02X}] 视觉帧已上行",
                        kind.wire_byte()
                    ),
                    other => tracing::warn!(
                        kind = kind.wire_byte(),
                        outcome = ?other,
                        "视觉帧未上行（丢弃计数）"
                    ),
                }
            }
        }
        tracing::info!("视觉抽帧循环结束（已停止）");
    });
}

// ═══════════ 五期 C8：启动链（一次手势完成整链，返回值必被消费） ═══════════

/// 启动链终态。
///
/// # 为什么要有这个类型（不是装饰）
///
/// 五期 C6 那轮 `SpeakGate` 的三分 API 就是因返回值被 `let _ =` 丢弃而静默
/// 卡死的：纯逻辑层单测全绿，编排层一句话都念不出来。同一个形态不许重演。
///
/// 所以整链抽成 [`run_start_chain`] 之后，**每个出口都返回一个变体**，调用方
/// 必须把它写进信号 + 打日志。结构上不存在「启动了但没人知道结果」的路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    /// 整链走完；`call_active` = 通话 WS 是否真建立（false = 退回 HTTP 上行）
    Started { call_active: bool },
    /// 播放器建不起来（`AudioContext` 不可用）
    PlayerFailed(String),
    /// 麦克风被拒 / 不可用（含浏览器权限策略拒绝 —— 最常见的一条）
    MicFailed(String),
    /// 拨号失败（含 409 `switch_required`；**永不重试**）
    DialFailed(String),
    /// 播放器与麦克风都好，但采集器起不来
    RecorderFailed(String),
}

impl StartOutcome {
    /// 是否完整启动（UI 据此决定要不要显示「开始通话」主按钮）
    pub fn is_started(&self) -> bool {
        matches!(self, Self::Started { .. })
    }

    /// 给人看的一句话（失败原因走这里，**不静默**）
    pub fn describe(&self) -> String {
        match self {
            Self::Started { call_active } => {
                if *call_active {
                    "通话已建立".to_string()
                } else {
                    "语音已开启（通话通道未建立，退回 HTTP 上行）".to_string()
                }
            }
            Self::PlayerFailed(m)
            | Self::MicFailed(m)
            | Self::DialFailed(m)
            | Self::RecorderFailed(m) => m.clone(),
        }
    }
}

/// 启动链：**建播放器 → 解锁 context → 申请麦克风 → 拨号 → 建 WS → 开采集**。
///
/// # 必须在用户手势的调用栈里跑（AC1）
///
/// `MicCapture::start` 内部是 `getUserMedia`，浏览器要求它发生在用户手势内。
/// 因此本函数**只被「开始通话」按钮调用**，绝不挂在 `use_effect` 上做自动拨号：
/// `call/start` 会新建任务并把 Agent 切进 reflex，误入 call 场景就会留下
/// 空通话任务与悬空专注态 —— 那比「什么都没发生」严重得多。
///
/// # 返回值
///
/// 每个出口都返回 [`StartOutcome`]，调用方必须消费（见该类型的注释）。
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
async fn run_start_chain(
    panel_agent: String,
    mut bus: Signal<VoiceBus>,
    mut notice: Signal<Option<String>>,
    mut player: Signal<Option<std::rc::Rc<std::cell::RefCell<runtime::Player>>>>,
    mut mic: Signal<Option<runtime::MicCapture>>,
    vision: Signal<Option<runtime::VisionCapture>>,
    vision_pump: Signal<Option<std::rc::Rc<std::cell::RefCell<vision::FrameScheduler>>>>,
    capture_machine: Signal<capture::CaptureMachine>,
    vision_controls: Signal<call::CallControls>,
    mut running: Signal<bool>,
    ticker_stop: std::rc::Rc<std::cell::Cell<bool>>,
    mut dialer: Signal<call::Dialer>,
    mut ws_router: Signal<Option<std::rc::Rc<std::cell::RefCell<WsRouter>>>>,
    ws: crate::hooks::UseWebSocket,
    subtitle: Signal<Option<String>>,
    mut badge: Signal<call::CallBadge>,
    stop_all: std::rc::Rc<std::cell::RefCell<dyn FnMut()>>,
    // 只在 wasm 档的能量循环里被写（vad_end 重启决策）；host 档该块整体
    // 被 cfg 掉，所以这里会出现「声明了但没使用」——与本文件 RESTART_SETTLE_MS
    // 同款处理，不是漏接线。
    #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut, unused_variables))]
    mut restart_policy: Signal<call::RecorderRestartPolicy>,
    // P0-1 / F1：通话结束（WS 断线）时通知页面壳清掉 URL 的 `call:` 后缀。
    on_call_ended: Option<EventHandler<()>>,
    // P0-5：拨号在飞 × 离场收尾的共享判据（`Rc<RefCell<DialFlight>>`，组件卸载后
    // 落地的 detached 任务仍持有同一份）
    dial_flight: std::rc::Rc<std::cell::RefCell<call::DialFlight>>,
) -> StartOutcome {
    let created = match runtime::Player::new() {
        Ok(created) => created,
        Err(e) => {
            let message = format!("播放器初始化失败：{e}");
            notice.set(Some(message.clone()));
            return StartOutcome::PlayerFailed(message);
        }
    };

    // 解锁只在**这条手势路径**里做一次（`Player::new()` 内刻意不做，见那里的注释）。
    // 失败只记日志 + 提示，**不阻断**：麦克风与上行链路与能不能出声无关，
    // 静音运行也比整条通话起不来强。
    if !created.resume_in_gesture().await {
        tracing::warn!(
            state = ?created.context_state(),
            "AudioContext 未能解锁：TTS 可能本地无声（麦克风与上行不受影响）"
        );
    }

    let context = created.context().clone();
    let capture = match runtime::MicCapture::start(&context).await {
        Ok(capture) => capture,
        Err(e) => {
            let message = format!("麦克风不可用：{e}");
            notice.set(Some(message.clone()));
            return StartOutcome::MicFailed(message);
        }
    };

    player.set(Some(std::rc::Rc::new(std::cell::RefCell::new(created))));
    mic.set(Some(capture));
    bus.write().start_capture();
    running.set(true);
    notice.set(None);

    // ── 拨号 → 建 WS（尽力）→ 开采集 ──
    //
    // 顺序不是随便排的：WS 握手 URL 的 query 要带 `project_id` / `task_id`，
    // 这两个值只能从 `/call/start` 的响应里来。
    //
    // **一套代码两种结局**（不写两份）：
    // - 拨号 + 握手都成功 ⇒ 通话模式：音频推 WS 二进制帧、控制帧也走 WS；
    // - 拨号失败 / 握手失败 ⇒ 退回既有 HTTP ASR 上行，通话能力不可用但语音没瞎。
    let stream_player =
        std::rc::Rc::clone(player.read().as_ref().expect("播放器刚设置过，必然存在"));
    let stream_ticker_stop = std::rc::Rc::clone(&ticker_stop);
    let upstream_agent = panel_agent.clone();
    let mut call_active = false;

    if dialer.write().begin_dial() {
        // 一进拨号就清徽标：否则会出现「状态是新通话、徽标还是已挂断」的双真相
        badge.write().sync_with(dialer.read().state());
        // P0-5：拨号在飞登记（离场侧 use_drop / stop_all / hang_up 读得到）
        dial_flight.borrow_mut().begin();
        // P0-5：`/call/start` 的落地必须 detached —— 卸载会 drop 本链 future
        // （dioxus `remove_scope` → `remove_task`），inline await 会把成功结果
        // 一起丢掉 ⇒ 后端已 enter_reflex，前端却没人补 `/call/end`。
        // 所以：请求 + 落地放在 `spawn_local` 里，结果用 oneshot 回传本链。
        let (start_tx, start_rx) =
            futures_channel::oneshot::channel::<Result<call::CallStartOk, call::CallError>>();
        let flight_for_land = std::rc::Rc::clone(&dial_flight);
        let agent_for_land = upstream_agent.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = call::http_call_start(&agent_for_land).await;
            let abandon_after_ok = match &result {
                Ok(_) => flight_for_land.borrow_mut().land_ok(),
                Err(_) => {
                    flight_for_land.borrow_mut().land_err();
                    false
                }
            };
            if abandon_after_ok {
                // 已离场：链已卸载（或即将退出）⇒ 由这里补发 /call/end，不残留 reflex
                if let Err(e) = call::http_call_end(&agent_for_land).await {
                    tracing::warn!(error = ?e, "拨号中离场后补发挂断失败");
                }
                return;
            }
            // 结果回传链路（链已卸载 → 发送失败，无副作用）
            let _ = start_tx.send(result);
        });
        let start_result = match start_rx.await {
            Ok(result) => result,
            // P0-5：已离场放弃（落地方补发 /call/end 后直接返回，不回传结果）
            Err(_) => {
                (stop_all.borrow_mut())();
                running.set(false);
                return StartOutcome::DialFailed(call::DIAL_ABANDONED.to_string());
            }
        };
        match start_result {
            Ok(ok) => {
                // P0-5：已离场（离场方已补发 /call/end）⇒ 不进入 Connected
                if !dial_flight.borrow_mut().claim_ok() {
                    (stop_all.borrow_mut())();
                    running.set(false);
                    return StartOutcome::DialFailed(call::DIAL_ABANDONED.to_string());
                }
                dialer.write().complete_dial(Ok(ok));
                badge.write().sync_with(dialer.read().state());
            }
            Err(call::CallError::Conflict) => {
                // 撞冲突：只提示、**零重试**、不发挂断（C6-4 / R8）
                dialer.write().complete_dial(Err(call::CallError::Conflict));
                let message = dialer
                    .read()
                    .notice()
                    .map(str::to_string)
                    .unwrap_or_else(|| "拨号冲突：该 Agent 正在专注中".to_string());
                notice.set(Some(message.clone()));
                (stop_all.borrow_mut())();
                running.set(false);
                return StartOutcome::DialFailed(message);
            }
            Err(e) => {
                dialer.write().complete_dial(Err(e));
                let message = dialer
                    .read()
                    .notice()
                    .map(str::to_string)
                    .unwrap_or_else(|| "拨号失败".to_string());
                notice.set(Some(message.clone()));
                (stop_all.borrow_mut())();
                running.set(false);
                return StartOutcome::DialFailed(message);
            }
        }
    }
    let binding = dialer
        .read()
        .call_binding()
        .map(|(p, t)| (p.to_string(), t.to_string()));

    if let Some((project_id, task_id)) = binding {
        let params = call::CallWsParams::new(upstream_agent.clone()).with_call(project_id, task_id);

        // 被动断线收尾（onclose）：本地归位 + 通知后端，避免停在「假通话」。
        //
        // 主动挂断时基建的 `close()` 先解绑 onclose 回调，本闭包根本不会执行
        // —— 因此这里不必区分「主动 / 被动」，天然不重入（时序纪律见基建文档）。
        // Signal 都是 Copy，复制进闭包不影响外层继续使用。
        let mut dc_dialer = dialer;
        let mut dc_ws_router = ws_router;
        let mut dc_badge = badge;
        let mut dc_running = running;
        let mut dc_notice = notice;
        let mut dc_bus = bus;
        let mut dc_mic = mic;
        let dc_vision = vision;
        let dc_vision_pump = vision_pump;
        let dc_vision_controls = vision_controls;
        let dc_capture_machine = capture_machine;
        let dc_ticker = std::rc::Rc::clone(&ticker_stop);
        let dc_agent = upstream_agent.clone();
        let on_ws_close = EventHandler::new(move |kind: crate::hooks::WsCloseKind| {
            // 收尾两种关闭都要做：握手失败时拨号 / 采集 / 计时都已启动，
            // 跳过收尾就是「假通话」。区别只在文案——见下方 close_notice_on_disconnect。
            //
            // 只有 Connected 才需通知后端：Dialing 阶段 WS 还没建，到不了这里。
            if dc_dialer.read().is_connected() {
                dc_dialer.write().complete_hang_up(Ok(()));
                let agent = dc_agent.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    if let Err(e) = call::http_call_end(&agent).await {
                        tracing::warn!(error = ?e, "断线后通知后端结束通话失败");
                    }
                    // P0-1 / F1：WS 断线 = 通话结束 → 通知页面壳清掉 URL 的 `call:` 后缀
                    if let Some(on_call_ended) = on_call_ended {
                        on_call_ended.call(());
                    }
                });
            }
            dc_ticker.set(true);
            dc_bus.write().stop_capture();
            // 视觉同帧停轨（先于麦克风 tail）
            release_vision(
                dc_vision,
                dc_vision_controls,
                dc_capture_machine,
                dc_vision_pump,
            );
            // F1：被动断线同样走统一收口（停采集器 → 等尾片 settle → 释放轨道）
            let capture = dc_mic.write().take();
            release_mic_after_tail(capture);
            dc_ws_router.set(None);
            dc_badge.write().mark_hang_up("连接已断开");
            // R9-2：从未 OPEN 的握手失败，on_error 已写好「登录过期」具体文案，
            // 这里不得覆盖；连上后掉线才写泛化「可重新拨号」。
            if let Some(text) =
                call::close_notice_on_disconnect(kind == crate::hooks::WsCloseKind::HandshakeFailed)
            {
                dc_notice.set(Some(text.to_string()));
            }
            dc_running.set(false);
        });

        match connect_call_ws(&params, notice, ws, on_ws_close) {
            Some((router, receiver, binary_receiver)) => {
                call_active = true;
                ws_router.set(Some(std::rc::Rc::clone(&router)));
                // 下行帧消费：`speech` → 播放（A6）；`transcript` → 只做字幕。
                // 编排在 `call::pump_downlink`（host 单测覆盖同一份代码），
                // 这里只注入「播一块」与「刷一行字幕」。
                spawn(consume_downlink(
                    receiver,
                    std::rc::Rc::clone(&stream_player),
                    bus,
                    notice,
                    subtitle,
                    std::rc::Rc::clone(&stream_ticker_stop),
                ));
                // 视觉下行帧（ORZV，v2.1 §10）：判魔数 + kind，只计数，**v1 不出图**。
                spawn(async move {
                    consume_downlink_binary(binary_receiver).await;
                });
            }
            None => {
                // 握手建不起来：本地不能停在「以为在通话」
                call_active = false;
            }
        }
    }

    // 上行分流：通话中音频**只**走 WS 二进制帧；没接通话时退回 HTTP ASR。
    // 退回 HTTP 时也要带上本次通话的成对上下文（`/call/start` 已返回）：
    // 通话模式下直到挂断/离场，语音消息都必须落通话任务，不能掉回默认对话。
    let call_context_for_asr = dialer
        .read()
        .call_binding()
        .map(|(p, t)| (p.to_string(), t.to_string()));
    if let Some(capture) = mic.write().as_mut() {
        let router_for_uplink = ws_router.read().clone();
        let mut notice_uplink = notice;
        let agent_for_uplink = upstream_agent.clone();
        let started = capture.start_recorder(move |bytes| {
            if let Some(router) = router_for_uplink.as_ref() {
                // 音频只走 `push_audio`（二进制帧）；控制帧只走
                // `send_control`（文本帧）——类型上就不可能混（红线 2）
                router.borrow_mut().push_audio(&bytes);
                return;
            }
            // 非通话：既有 HTTP ASR 路径保持可用（那条链路仍然是活的）
            let upstream_agent = agent_for_uplink.clone();
            let mut notice = notice_uplink;
            let call_context = call_context_for_asr.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let ctx = call_context.as_ref().map(|(p, t)| (p.as_str(), t.as_str()));
                match crate::api::voice::upload_asr(bytes, upstream_agent, ctx).await {
                    Ok(transcript) => {
                        let text = transcript.text.trim().to_string();
                        if !text.is_empty() {
                            let landed = match transcript.message_id.as_deref() {
                                Some(id) => format!("已落消息 {id}"),
                                None => "未落消息（无发送人 / 空转写）".to_string(),
                            };
                            notice.set(Some(format!("转写：{text}（{landed}）")));
                        }
                    }
                    Err(e) => notice.set(Some(format!("上行被拦：{e}"))),
                }
            });
        });
        if let Err(e) = started {
            let message = format!("采集器启动失败：{e}");
            notice_uplink.set(Some(message.clone()));
            return StartOutcome::RecorderFailed(message);
        }
    }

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
                let mut guard = mic.write();
                let Some(capture) = guard.as_mut() else {
                    break;
                };
                capture.read_energy()
            };
            let now_ms = js_sys::Date::now() as i64;
            let actions = bus.write().on_energy_frame(energy, now_ms);

            // ── 五期 C6-R1：vad_end ⇒ 重启采集，让每段自带 EBML Header ──
            //
            // 顺序保证（R10-3）：
            //   ① `stop_recorder()` —— 触发补发尾片；
            //   ② `TimeoutFuture` 让尾片回执跑完（尾片归**正在结束的那一段**）；
            //   ③ `detach_recorder()` —— 解绑并回收旧闭包（否则旧闭包继续活着
            //      抢同一个 `on_slice`，跨段污染，R10-1）；
            //   ④ 再 `start_recorder()` —— 此时旧 recorder 已真停，新段自成一体。
            #[cfg(target_arch = "wasm32")]
            for action in &actions {
                let event = match action {
                    BusAction::VadStart => Some(vad::VadEvent::Start),
                    BusAction::VadStop => Some(vad::VadEvent::Stop),
                    _ => None,
                };
                let Some(event) = event else { continue };
                let decision = restart_policy.write().on_vad_event(event);
                let call::RecorderAction::Restart { previous_open } = decision else {
                    continue;
                };
                tracing::debug!(previous_open, "vad_end：重启采集（新段自带 EBML Header）");
                gloo_timers::future::TimeoutFuture::new(RESTART_SETTLE_MS).await;
                if let Some(capture) = mic.write().as_mut() {
                    capture.stop_recorder();
                }
                gloo_timers::future::TimeoutFuture::new(RESTART_SETTLE_MS).await;
                match ws_router.read().clone() {
                    Some(router) => {
                        let router_for_slice = std::rc::Rc::clone(&router);
                        if let Some(capture) = mic.write().as_mut() {
                            capture.detach_recorder();
                            let started = capture.start_recorder(move |bytes| {
                                router_for_slice.borrow_mut().push_audio(&bytes);
                            });
                            if let Err(e) = started {
                                notice.set(Some(format!("采集器重启失败：{e}")));
                            }
                        }
                    }
                    None => {
                        if let Some(capture) = mic.write().as_mut() {
                            capture.detach_recorder();
                        }
                    }
                }
            }

            // 经 `dispatch_actions` 统一分发：动作消费逻辑只此一份，
            // 不会出现「总线加了新动作、组件忘了处理」的静默漏接。
            let mut sink = PanelSink {
                player: player.read().clone(),
                uplink: HttpControlUplink {
                    notice,
                    agent_id: upstream_agent.clone(),
                },
                // 通话中控制帧走 WS（与上行音频同一条会话）；非 wasm 档没有该字段
                #[cfg(target_arch = "wasm32")]
                ws: ws_router.read().clone(),
            };
            dispatch_actions(&actions, &mut sink);
        }
    });

    StartOutcome::Started { call_active }
}

/// 语音状态条（挂在专注模式会话区）
///
/// 只做两件事：**看得见状态**（采集开没开 / 回声标了几次 / 打断了几次）与
/// **开/关采集**。真机音频接线在 [`runtime`]，本组件只引类型。
#[component]
pub fn VoicePanel(
    agent_id: String,
    /// 跳转到本次通话任务（`Some` 时面板显示「任务 xxx」并可点）。
    /// 由页面壳注入 `WorkspaceView::TaskDetail`，本组件不碰路由类型。
    on_navigate: Option<EventHandler<String>>,
    /// 通话结束回调：挂断成功 / WS 断线（`http_call_end` 之后）/ 停止语音后调用一次。
    /// 页面壳用它清掉 URL 的 `call:` 场景后缀（P0-1 / F1）——本组件不碰路由类型。
    on_call_ended: Option<EventHandler<()>>,
    /// `true` = 嵌在左下角消息输入区（Call 场景，取代文字输入框）；
    /// `false` = 右上浮层（Focus 场景，保留文字输入）。
    /// 只决定外观容器，不碰通话逻辑——同一套状态机两种摆放。
    embedded: bool,
) -> Element {
    // `session_id` **刻意不复用 `agent_id`**（F3 块一第 3 条的判断结论）：
    // `VoiceBus::with(config, policy, session_id)` 的 session 语义是「这一次
    // 通话/专注会话」，而 `agent_id` 是「说给谁」——同一个 Agent 可以开很多次
    // 会话，把两者钉成同一个值会让「换会话」变成「换收件人」。
    // 当前 `session_id` 只进本地日志（`barge_in` 的 `tracing::debug!`），不进
    // 任何报文（`decode_control_frame` 键集严格等于 `{kind}`），所以此刻复用
    // 与不复用在**行为上不可区分**；正因为不可区分，才更该按语义分开写，
    // 免得将来 session 真被消费时才发现两个概念被焊在一起。
    // ⇒ 保持 `String::new()` 不动，`agent_id` 单独传进上行。
    let mut bus = use_signal(|| VoiceBus::new(String::new()));
    let mut running = use_signal(|| false);
    let notice = use_signal(|| Option::<String>::None);
    // 下行字幕：transcript 帧只刷这一行，**不再送 TTS 复读**（A6）
    let subtitle = use_signal(|| Option::<String>::None);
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
    let vision = use_signal(|| Option::<runtime::VisionCapture>::None);
    // 抽帧节拍器（纯逻辑 FrameScheduler）：在视觉采集 on_ok 时启动，
    // release_vision 里 take + stop 同帧停抽帧（幂等）。
    let vision_pump =
        use_signal(|| Option::<std::rc::Rc<std::cell::RefCell<vision::FrameScheduler>>>::None);
    let capture_machine = use_signal(capture::CaptureMachine::new);
    let mut controls = use_signal(call::CallControls::new);
    // 能量采样循环的停止标志：置 true 后下一帧自行 break。
    // 不用 Coroutine/句柄持有：spawn 出去的 future 无法从外部 drop，
    // 用共享原子标志是唯一可靠且可跨渲染保持的停止手段。
    let ticker_stop = use_signal(|| std::rc::Rc::new(std::cell::Cell::new(false)));
    // ── 五期 C6：通话接线 ──
    // 拨号器是纯决策 + 计数（`call::Dialer`），IO 在 spawn 里做；
    // WS 上行路由跨渲染持有（控制帧与音频帧都从它出去）。
    let dialer = use_signal(call::Dialer::new);
    // P0-5：拨号在飞的共享判据（`Rc<RefCell<>>` 而不是 Signal —— 组件卸载后
    // Signal 归 scope 所有会失效，而 detached 的 `http_call_start` 落地任务
    // 还要继续持有它做「是否已离场放弃」的判定）。
    let dial_flight =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(call::DialFlight::new())));
    // 上行路由：wasm 档用真 socket，host 档恒 `None`（NullSocket 永不建连）。
    // 两档**同一份类型**，代码路径不因 cfg 分裂。
    let ws_router = use_signal(|| Option::<std::rc::Rc<std::cell::RefCell<WsRouter>>>::None);
    // WS 连接生命周期由基建 hook 托管（Closure 持有 / 下行 channel / 幂等关闭）。
    // 挂断 / 停止时调 `close()`，组件卸载自动兜底关闭——业务不再碰 Closure。
    let ws = crate::hooks::use_web_socket();
    // 采集重启策略：生产默认标准档（vad_end 重启采集）。降级档只换这一个开关。
    // 本层只读档位标签并把句柄交给启动链；`.write()` 全在 `run_start_chain`
    // 的 wasm 分支里，所以这里不需要 `mut`。
    let restart_policy = use_signal(call::RecorderRestartPolicy::production);

    // ── 离开场景 = 挂断（AMan 2026-12-15 口径：退出 = 先挂断再离场）──
    //
    // 标题行「退出」、切席位、退出专注页都会让本面板卸载。此时若这通电话**已接通**，
    // 必须补发一次 `/call/end`：WS 断开只让后端做 ASR 尾片收尾（`call_session` 的
    // `on_closed`），**不会**退出反射会话 —— 不补这一步，界面走了但 Agent 仍留在
    // 「没人在听、还在自己跑」的假通话里。
    //
    // 判据用拨号器自己的 `begin_hang_up()`：只有 `Connected` 才返回 `true`，
    // 因此「只是进了通话场景、没拨号」不会误停 Agent 本来就在跑的专注会话。
    // 顺序与面板「挂断」一致：先同步断开 WS（解绑 onclose），再通知后端 —— 否则后端
    // 主动关连可能先触发前端 onclose 的「断线收尾」，把一次主动离场误报成掉线。
    // 用 `spawn_local` 而非 `spawn`：后者随组件 scope 取消，卸载时请求会被丢在半路。
    {
        let mut dialer = dialer;
        let mut ws = ws;
        let mut mic_unmount = mic;
        let vision_unmount = vision;
        let vision_pump_unmount = vision_pump;
        let capture_machine_unmount = capture_machine;
        let controls_unmount = controls;
        let unmount_agent = agent_id.clone();
        // P0-5：Dialing 期卸载 —— 拨号请求还在飞（`http_call_start` 的落地任务
        // 是 detached 的，卸载后仍会跑完）；这里打「放弃」标，成功落地时由落地侧
        // 补发 `/call/end`（失败落地不补，见 `DialFlight::land_err`）。
        let dial_flight_unmount = std::rc::Rc::clone(&dial_flight);
        use_drop(move || {
            // F1：卸载 = 挂断 —— 麦克风必须无条件收（不管有没有拨号成功：采着音没接通
            // 就退出同样要释放轨道）。放在拨号判据的早退**之前**，否则「刚进通话场景
            // 就退出」会把麦克风留在常亮。
            // 视觉采集同帧停轨（先于麦克风 tail，且早于下方拨号判据的早退）
            release_vision(
                vision_unmount,
                controls_unmount,
                capture_machine_unmount,
                vision_pump_unmount,
            );
            let capture = mic_unmount.write().take();
            release_mic_after_tail(capture);
            // P0-5：Dialing 期卸载 → `abandon()` 打「放弃」标（Pending：等落地侧补发）；
            // `Now` = 结果已成功落地但链路还没消费 → 现在就补发（与 Connected 的挂断
            // 走同一个 spawn_local 出口）。
            let abandoned_now =
                dial_flight_unmount.borrow_mut().abandon() == call::DialAbandon::Now;
            if !dialer.write().begin_hang_up() && !abandoned_now {
                return;
            }
            ws.close();
            wasm_bindgen_futures::spawn_local(async move {
                if let Err(e) = call::http_call_end(&unmount_agent).await {
                    tracing::warn!(error = ?e, "离开通话场景时通知后端结束通话失败");
                }
            });
        });
    }

    let agent_id_for_hangup = agent_id.clone();
    // P0-5：stop_all 闭包用同一份拨号在飞判据（`Rc` 克隆进闭包）
    let dial_flight_for_stop = std::rc::Rc::clone(&dial_flight);
    let stop_all: std::rc::Rc<std::cell::RefCell<dyn FnMut()>> =
        std::rc::Rc::new(std::cell::RefCell::new(move || {
            // Signal 是 Copy：闭包里复制一份，不把外层变量整体 move 走，
            // 否则 `stop_all` 会退化成 FnOnce（每次点击都编译不过）。
            let mut dialer_sig = dialer;
            let mut ws_sig = ws_router;
            let mut ws_hook = ws;
            // 先置停止标志，避免停止后还有一帧能量推进状态机
            ticker_stop.read().set(true);
            // 挂断：只有接通了才发 `/call/end`（未接通不发，见 `Dialer::begin_hang_up`）。
            // 这里同步取「要不要发」的决策，HTTP 在 spawn 里 fire-and-forget。
            if dialer_sig.write().begin_hang_up() {
                // 与挂断同款：HTTP 往返前先同步断开 WS，避免后端关连触发 onclose
                // 的「断线收尾」覆盖「停止语音」语义。基建 close() 同时释放 Closure
                // 与 sender，下行消费 task 自然收尾。
                ws_sig.set(None);
                ws_hook.close();
                let agent_for_hangup = agent_id_for_hangup.clone();
                let mut dialer_for_hangup = dialer_sig;
                wasm_bindgen_futures::spawn_local(async move {
                    let result = call::http_call_end(&agent_for_hangup).await;
                    dialer_for_hangup
                        .write()
                        .complete_hang_up(result.map_err(|e| {
                            tracing::warn!(error = ?e, "挂断请求失败");
                            e
                        }));
                    // P0-1 / F1：停止语音 = 通话结束 → 通知页面壳清掉 URL 的 `call:` 后缀
                    if let Some(on_call_ended) = on_call_ended {
                        on_call_ended.call(());
                    }
                });
            } else {
                // P0-5：Dialing 期停止 —— 打「放弃」标，落地成功由落地侧补发 /call/end；
                // `Now` = 结果已落地但链路未消费 → 这里立即补发（不新增 on_call_ended 调用）
                if dial_flight_for_stop.borrow_mut().abandon() == call::DialAbandon::Now {
                    let agent_for_abandon = agent_id_for_hangup.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        if let Err(e) = call::http_call_end(&agent_for_abandon).await {
                            tracing::warn!(error = ?e, "取消拨号后补发挂断失败");
                        }
                    });
                }
            }
            bus.write().stop_capture();
            // F1：停止语音 = 收麦克风。take 出 capture 交给统一收口（停采集器 →
            // 等尾片 settle → drop → 停轨），三条收尾路径（stop_all / on_ws_close /
            // use_drop）共用同一份，不再各自只 stop_recorder 或只 `mic.set(None)`。
            // 视觉采集同帧停轨（先于麦克风 tail：不允许等 tail 的 settle）
            release_vision(vision, controls, capture_machine, vision_pump);
            let capture = mic.write().take();
            release_mic_after_tail(capture);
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
            // 麦克风已由上面的 `release_mic_after_tail` 收口：真正停轨发生在
            // `MicCapture::drop` → `release_tracks()` → `stop_stream_tracks` 里
            // （浏览器据此关闭麦克风指示灯）。只把 Signal 置 `None` 是不够的——
            // 那仅释放 Rust 句柄，JS 侧仍被持有的 track 不会自己 stop。
        }));

    // ── 五期 C8：启动链抽成独立函数 + 面板本地控制态 ──
    //
    // `stop_all` 保留（停止/挂断共用）；启动侧改由下面的 `start_call` 调
    // `run_start_chain`，链路本体与 UI 事件彻底分开 —— 面板不再持有一条
    // 400 行的内联异步链，也就不会出现「改 UI 顺手改坏启动顺序」。
    let mut badge = use_signal(call::CallBadge::new);
    let mut elapsed = use_signal(|| 0u64);
    let mut start_outcome = use_signal(|| Option::<StartOutcome>::None);
    // 启动乐观闸门：点击入口**同步**置位，堵住「手势 → 两个 await →
    // running.set(true)」之间的重入窗口。`running` 要过 `resume_in_gesture` 与
    // `MicCapture::start`（麦克风授权弹窗可能停在后者很久）才置位，单靠它会让
    // 连点建出两套 Player / 采集 / 能量 ticker（`begin_dial` 只挡住重复 HTTP）。
    let mut starting = use_signal(|| false);

    // 「开始通话」主按钮：**一次手势完成整链**（AC1）。
    //
    // ⚠️ 这是唯一启动入口。不进 `use_effect`、不做自动拨号 —— 见
    // `run_start_chain` 的文档注释（`call/start` 会建任务 + 切 reflex）。
    // `move` 闭包只能捕获一次 `agent_id`：启动链与挂断各需一份，所以提前克隆。
    let agent_for_start = agent_id.clone();
    let start_call = {
        let stop_all = std::rc::Rc::clone(&stop_all);
        let dial_flight_for_start = std::rc::Rc::clone(&dial_flight);
        move |_| {
            // 启动中：吞掉重复点击（含授权弹窗期间的连点），不重入启动链。
            if *starting.read() {
                return;
            }
            let next = !*running.read();
            if !next {
                (stop_all.borrow_mut())();
                running.set(false);
                return;
            }
            starting.set(true);
            let mut running = running;
            let mut start_gate = starting;
            let notice = notice;
            let player = player;
            let mic = mic;
            let vision = vision;
            let capture_machine = capture_machine;
            let ticker_stop = ticker_stop.read().clone();
            let panel_agent = agent_for_start.clone();
            let stop_all_for_start = std::rc::Rc::clone(&stop_all);
            let dial_flight_chain = std::rc::Rc::clone(&dial_flight_for_start);
            // 新一轮开启前清掉上一轮的停止标志，否则循环一进来就退出
            ticker_stop.set(false);
            // 新通话的开关必须是默认全开 + 徽标清空：
            // 「上一轮静音被带进新通话」比「忘记关麦」更难查。
            controls.set(call::CallControls::new());
            badge.set(call::CallBadge::new());
            elapsed.set(0);
            start_outcome.set(None);
            spawn(async move {
                let outcome = run_start_chain(
                    panel_agent,
                    bus,
                    notice,
                    player,
                    mic,
                    vision,
                    vision_pump,
                    capture_machine,
                    controls,
                    running,
                    ticker_stop,
                    dialer,
                    ws_router,
                    ws,
                    subtitle,
                    badge,
                    stop_all_for_start,
                    restart_policy,
                    on_call_ended,
                    dial_flight_chain,
                )
                .await;
                // 启动链结束即放行闸门（成功 / 失败都放行；成功态由 running 接管）。
                start_gate.set(false);
                // **返回值必须被消费**（C6 的 `let _ =` 教训）：终态落信号，
                // 失败原因已经由链路内部写进 `notice`，这里只记一条结构化日志。
                tracing::debug!(
                    started = outcome.is_started(),
                    outcome = ?outcome,
                    "启动链终态"
                );
                if !outcome.is_started() {
                    running.set(false);
                }
                start_outcome.set(Some(outcome));
            });
        }
    };

    // ── 派生读数（面板 + 诊断行共用）──
    let state_label = match bus.read().recorder_state() {
        RecorderState::Idle => "未采集",
        RecorderState::Recording => "采集中",
    };
    let speak_label = if bus.read().is_speaking() {
        "说"
    } else {
        "静"
    };

    // ⚠️ 渲染期**只用 `try_borrow`**：另一侧（`push_audio` 回调 / 下行 `play_one`）
    // 若恰好在同一帧里持有该 RefCell，裸 `borrow()` 会 panic —— dioxus 0.7 在 wasm
    // 上把渲染 panic 吞成 `Element::Err(CapturedPanic)`，面板就此永久定格。
    // 取不到借用只是这一帧读数回落 (0,0)，下一帧重渲染自然恢复。
    let ws_uplink_counts = ws_router
        .read()
        .as_ref()
        .and_then(|r| {
            let router = r.try_borrow().ok()?;
            Some((router.audio_frames(), router.control_frames()))
        })
        .unwrap_or((0, 0));
    let mic_segment = mic
        .read()
        .as_ref()
        .map(runtime::MicCapture::segment)
        .unwrap_or(0);
    let recorder_mode_label = if restart_policy.read().restart_on_vad_end() {
        "标准档"
    } else {
        "降级档"
    };

    let dial_state = dialer.read().state().clone();
    let dial_state_label = match &dial_state {
        call::DialState::Idle => "未通话",
        call::DialState::Dialing => "拨号中",
        call::DialState::Connected { .. } => "通话中",
    };
    let is_connected = matches!(dial_state, call::DialState::Connected { .. });
    let is_dialing = matches!(dial_state, call::DialState::Dialing);
    let call_binding = dialer
        .read()
        .call_binding()
        .map(|(p, t)| (p.to_string(), t.to_string()));
    let controls_now = *controls.read();
    // 视觉采集状态机快照（四态渲染用；读一次，渲染期不再 borrow）
    let capture_state = capture_machine.read().state();
    let camera_key_state = vision_key_state(capture::CaptureSource::Camera, capture_state);
    let screen_key_state = vision_key_state(capture::CaptureSource::Screen, capture_state);
    // 下行静音态**优先从播放器读**（GainNode 真值），但渲染期绝不裸 `borrow()`：
    // 解码异步窗口（`decodeAudioData`）虽已不再持有 `RefMut`，仍用 `try_borrow`
    // 兜底 —— 取不到时回落 `controls_now.speaker_on()` 镜像，任何情况下都不 panic。
    // 开关点击走同步路径（`toggle_speaker`），该窗口内 gain 不会被改，回落值不失真。
    let output_muted = player
        .read()
        .as_ref()
        .and_then(|p| p.try_borrow().ok().map(|p| p.is_output_muted()))
        .unwrap_or(!controls_now.speaker_on());
    let badge_label = badge.read().label().map(str::to_string);
    let duration_label = call::format_call_duration(*elapsed.read());
    let outcome_label = start_outcome
        .read()
        .as_ref()
        .filter(|o| !o.is_started())
        .map(|o| o.describe());

    // 时长 ticker：走通用基建 `use_ticker`（单例 use_future + 卸载取消）。
    //
    // ⚠️ 此前这里在渲染函数体内 `if is_connected { spawn(loop) }`：
    // `elapsed.set()` 触发重渲染，重渲染又 spawn 一条新的无限循环，形成正反馈。
    // 实测一通几分钟的通话把 elapsed 推到 8:47:38 并把主线程拖到假死（左侧
    // 消息因此上不了屏）。周期循环现由基建统一托管，业务只留「每秒推进」这段
    // 纯逻辑 —— 结构上杜绝重复 spawn，不靠调用方"记得别在渲染体里 spawn"。
    //
    // 非 Connected 态不 break：`advance_elapsed` 在 Idle/Dialing 下恒归零，
    // 同一 ticker 继续服务下一通通话，不残留旧读数。
    let tick_dialer = dialer;
    let mut tick_elapsed = elapsed;
    crate::hooks::use_ticker(1_000, move || {
        let state = tick_dialer.read().state().clone();
        let current = *tick_elapsed.read();
        tick_elapsed.set(call::advance_elapsed(&state, current));
    });

    // A15：播放态的权威读数是播放器的真实在播计数（每块 source 的 `onended`
    // 维护），不是「队列剩 0」—— 最后一块出队后仍在响。每 500ms 把真实态同步进
    // `VoiceBus::tts_playing`（回声保护与打断判定读它）；只在变化时写，避免无谓重渲染。
    // 读播放器走 `try_borrow`（渲染/周期回调一律不裸 borrow）：取不到就跳过本拍。
    let tick_player = player;
    let mut tick_bus = bus;
    crate::hooks::use_ticker(500, move || {
        let playing = tick_player
            .read()
            .as_ref()
            .and_then(|p| p.try_borrow().ok().map(|p| p.is_playing()))
            .unwrap_or(false);
        if tick_bus.peek().is_tts_playing() != playing {
            tick_bus.write().set_tts_playing(playing);
        }
    });

    // 控制按钮：麦克风 / 声音 / 挂断
    let mut controls_mic = controls;
    let mut mic_for_toggle = mic;
    let mut notice_for_mic = notice;
    let toggle_mic = move |_| {
        let now_on = controls_mic.write().toggle_mic();
        let applied = mic_for_toggle
            .write()
            .as_mut()
            .map(|c| c.set_mic_enabled(now_on))
            .unwrap_or(false);
        if !applied && !now_on {
            // 设不到轨道 = 麦克风没真的静音，不许在 UI 上假装已关
            notice_for_mic.set(Some("麦克风开关未能生效：没有可用音频轨".to_string()));
        }
    };

    let mut controls_speaker = controls;
    let mut player_for_mute = player;
    let mut notice_for_speaker = notice;
    let toggle_speaker = move |_| {
        let now_on = controls_speaker.write().toggle_speaker();
        match player_for_mute.write().as_ref() {
            Some(shared) => {
                // 静音只改 gain，不碰队列与正在播的 source（AC4：不丢块、不打断）
                shared.borrow_mut().set_output_muted(!now_on);
            }
            None => notice_for_speaker.set(Some("声音开关：播放器尚未建立".to_string())),
        }
    };

    // 视觉采集开关（摄像头 / 共享屏幕）：
    // - **互斥**：同一时刻最多一路（开这一路前先用同一条 `release_vision` 停掉另一路）
    // - **设不到轨道不许在 UI 上假装已开**（照 `toggle_mic` 的纪律）：授权被拒 /
    //   采集失败 / 迟到的回调都必须把期望态回滚回关态并落 notice。
    // - 关方向、浏览器「停止共享」系统条（track.onended）、挂断收尾**共用同一条**
    //   `release_vision`（状态机 Idle + stop 所有轨 + UI 回关态）。
    let mut controls_camera = controls;
    let vision_for_camera = vision;
    let mut machine_for_camera = capture_machine;
    let pump_for_camera = vision_pump;
    let mut notice_for_camera = notice;
    let toggle_camera = move |_| {
        // 互斥：共享屏幕还开着 → 先幂等停掉它（同时把两路期望态清零）
        if controls_camera.read().screen_on() {
            release_vision(
                vision_for_camera,
                controls_camera,
                machine_for_camera,
                pump_for_camera,
            );
        }
        let now_on = controls_camera.write().toggle_camera();
        if !now_on {
            // 关：与 track.onended / 挂断走同一条收尾
            release_vision(
                vision_for_camera,
                controls_camera,
                machine_for_camera,
                pump_for_camera,
            );
            return;
        }
        if machine_for_camera
            .write()
            .begin(capture::CaptureSource::Camera)
            .is_none()
        {
            // 状态机不是 Idle（另一路在请求中 / 已在采集）→ 不接受这次 begin，回滚不假装
            controls_camera.write().set_camera_on(false);
            notice_for_camera.set(Some("摄像头开启失败：视觉采集正忙".to_string()));
            return;
        }
        // 用户手势内直接发起（getUserMedia 需要手势上下文）
        let mut controls_async = controls_camera;
        let mut vision_async = vision_for_camera;
        let mut machine_async = machine_for_camera;
        let pump_async = pump_for_camera;
        let ws_router_for_pump = ws_router;
        let mut notice_async = notice_for_camera;
        let machine_for_ended = machine_for_camera;
        let pump_for_ended = pump_for_camera;
        let on_ended = move || {
            // 迟到的旧流 onended 不许打死新一路：只在「当前正是摄像头在采」时收尾
            if machine_for_ended.read().active() == Some(capture::CaptureSource::Camera) {
                release_vision(
                    vision_for_camera,
                    controls_camera,
                    machine_for_ended,
                    pump_for_ended,
                );
            }
        };
        wasm_bindgen_futures::spawn_local(async move {
            match runtime::VisionCapture::start_camera(on_ended).await {
                Ok(mut vc) => {
                    if machine_async.read().requesting() == Some(capture::CaptureSource::Camera) {
                        vision_async.set(Some(vc));
                        machine_async.write().on_ok(capture::CaptureSource::Camera);
                        controls_async.write().set_camera_on(true);
                        // 节拍启动：on_ok 这一刻起开始抽帧（默认 3s/帧）
                        spawn_vision_pump(
                            vision_async,
                            pump_async,
                            ws_router_for_pump,
                            machine_async,
                        );
                    } else {
                        // 迟到的成功（已挂断 / 已切换）→ 立刻停轨，不假装开
                        vc.release_tracks();
                    }
                }
                Err(e) => {
                    if machine_async.read().requesting() == Some(capture::CaptureSource::Camera) {
                        machine_async
                            .write()
                            .on_fail(capture::CaptureSource::Camera);
                        controls_async.write().set_camera_on(false);
                        notice_async.set(Some(format!("摄像头开启失败：{e}")));
                    }
                }
            }
        });
    };

    let mut controls_screen = controls;
    let vision_for_screen = vision;
    let mut machine_for_screen = capture_machine;
    let pump_for_screen = vision_pump;
    let mut notice_for_screen = notice;
    let toggle_screen = move |_| {
        if controls_screen.read().camera_on() {
            release_vision(
                vision_for_screen,
                controls_screen,
                machine_for_screen,
                pump_for_screen,
            );
        }
        let now_on = controls_screen.write().toggle_screen();
        if !now_on {
            release_vision(
                vision_for_screen,
                controls_screen,
                machine_for_screen,
                pump_for_screen,
            );
            return;
        }
        if machine_for_screen
            .write()
            .begin(capture::CaptureSource::Screen)
            .is_none()
        {
            controls_screen.write().set_screen_on(false);
            notice_for_screen.set(Some("共享屏幕开启失败：视觉采集正忙".to_string()));
            return;
        }
        let mut controls_async = controls_screen;
        let mut vision_async = vision_for_screen;
        let mut machine_async = machine_for_screen;
        let pump_async = pump_for_screen;
        let ws_router_for_pump = ws_router;
        let mut notice_async = notice_for_screen;
        let machine_for_ended = machine_for_screen;
        let pump_for_ended = pump_for_screen;
        let on_ended = move || {
            if machine_for_ended.read().active() == Some(capture::CaptureSource::Screen) {
                release_vision(
                    vision_for_screen,
                    controls_screen,
                    machine_for_ended,
                    pump_for_ended,
                );
            }
        };
        wasm_bindgen_futures::spawn_local(async move {
            match runtime::VisionCapture::start_screen(on_ended).await {
                Ok(mut vc) => {
                    if machine_async.read().requesting() == Some(capture::CaptureSource::Screen) {
                        vision_async.set(Some(vc));
                        machine_async.write().on_ok(capture::CaptureSource::Screen);
                        controls_async.write().set_screen_on(true);
                        spawn_vision_pump(
                            vision_for_screen,
                            pump_async,
                            ws_router_for_pump,
                            machine_async,
                        );
                    } else {
                        vc.release_tracks();
                    }
                }
                Err(e) => {
                    if machine_async.read().requesting() == Some(capture::CaptureSource::Screen) {
                        machine_async
                            .write()
                            .on_fail(capture::CaptureSource::Screen);
                        controls_async.write().set_screen_on(false);
                        notice_async.set(Some(format!("共享屏幕开启失败：{e}")));
                    }
                }
            }
        });
    };

    // 挂断：**独立于停止采集**（AC2）。走 `stop_all` 会连播放器一起收掉，
    // 所以这里不复用它 —— 挂断只结束通话、保留本地语音能力。
    let mut dialer_for_hangup = dialer;
    let mut ws_for_hangup = ws_router;
    let mut ws_hook_for_hangup = ws;
    let badge_for_hangup = badge;
    let elapsed_for_hangup = elapsed;
    let running_for_hangup = running;
    let controls_for_hangup = controls;
    let mut notice_for_hangup = notice;
    let agent_for_hangup = agent_id.clone();
    let dial_flight_hangup = std::rc::Rc::clone(&dial_flight);
    let player_for_hangup = player;
    let mut bus_for_hangup = bus;
    let vision_for_hangup = vision;
    let vision_pump_for_hangup = vision_pump;
    let capture_machine_for_hangup = capture_machine;
    let hang_up = move |_| {
        let should_send = dialer_for_hangup.write().begin_hang_up();
        let agent = agent_for_hangup.clone();
        let mut dialer_after = dialer_for_hangup;
        let mut badge_after = badge_for_hangup;
        let mut elapsed_after = elapsed_for_hangup;
        let mut running_after = running_for_hangup;
        let mut controls_after = controls_for_hangup;
        let mut notice_after = notice_for_hangup;
        // A19：挂断必须**立即停声**（由 `clear()` 承担：停掉全部已排程源 + 清队列 +
        // 打断代数自增 ⇒ 在途解码的块回来也不会再起播）。
        // `borrow_mut()` 在本事件处理里是安全的：`play_chunk` 的借用窗口全是同步块
        // （不再跨 await），JS 单线程下不会与事件回调交错。
        if let Some(shared) = player_for_hangup.read().as_ref() {
            // `try_borrow_mut` 而非 `borrow_mut`：理论上此刻无人持借用（借用不再跨
            // await），但事件回调里宁可退一档也不许 panic 打死整个面板。
            match shared.try_borrow_mut() {
                Ok(mut p) => {
                    let dropped = p.clear();
                    tracing::debug!(dropped, "挂断：已立即停声并清空播放队列");
                }
                Err(_) => tracing::warn!("挂断：播放器正被占用，未能立即停声"),
            }
        }
        bus_for_hangup.write().set_tts_playing(false);
        // AMan 2027-01-01 强化口径：挂断**同帧**停视觉采集（不挂在麦克风 tail 之后）。
        // 两个分支（should_send 真/假）都覆盖，幂等。
        release_vision(
            vision_for_hangup,
            controls_for_hangup,
            capture_machine_for_hangup,
            vision_pump_for_hangup,
        );
        if should_send {
            // ⚠️ 在 HTTP 往返**之前**同步断开 WS：先丢上行 router，再调基建
            // close()（解绑 onclose / drop sender / ws.close）。这样后端收到
            // /call/end 主动关连时前端已无 onclose 回调 —— "断线收尾"不会与
            // "挂断收尾"重复跑。基建 close() 幂等且同时释放 sender，下行消费
            // task 的 recv() 返回 None 自然收尾（不再泄漏）。
            ws_for_hangup.set(None);
            ws_hook_for_hangup.close();
            elapsed_after.set(0);
            controls_after.write().reset();
            running_after.set(false);
            spawn(async move {
                let result = call::http_call_end(&agent).await;
                let failed = result.is_err();
                dialer_after.write().complete_hang_up(result.map_err(|e| {
                    tracing::warn!(error = ?e, "挂断请求失败");
                    e
                }));
                // 徽标与状态同一处推进：先 sync（Idle 下不清），再 mark
                badge_after.write().sync_with(dialer_after.read().state());
                if failed {
                    let msg = dialer_after
                        .read()
                        .notice()
                        .map(str::to_string)
                        .unwrap_or_else(|| "挂断失败".to_string());
                    notice_after.set(Some(msg.clone()));
                    badge_after
                        .write()
                        .mark_hang_up(format!("{msg}（本地已断开）"));
                } else {
                    badge_after.write().mark_hang_up("已挂断");
                    // P0-1 / F1：挂断成功 = 通话结束 → 通知页面壳清掉 URL 的 `call:` 后缀
                    // （只改 URL、不 reload；本组件不碰路由类型）。
                    if let Some(on_call_ended) = on_call_ended {
                        on_call_ended.call(());
                    }
                }
            });
        } else {
            match dial_flight_hangup.borrow_mut().abandon() {
                // P0-5：Dialing 期挂断 —— 打「放弃」标；`call_start` 成功落地时由
                // 落地侧补发 `/call/end`，失败/未回则不误发。
                call::DialAbandon::Pending => {
                    notice_for_hangup.set(Some("已取消拨号".to_string()));
                }
                // P0-5：结果已成功落地但链路未消费 → 现在就补发 /call/end
                call::DialAbandon::Now => {
                    let agent_for_abandon = agent_for_hangup.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        if let Err(e) = call::http_call_end(&agent_for_abandon).await {
                            tracing::warn!(error = ?e, "取消拨号后补发挂断失败");
                        }
                    });
                    notice_for_hangup.set(Some("已取消拨号".to_string()));
                }
                call::DialAbandon::None => {
                    notice_for_hangup.set(Some("当前不在通话中".to_string()));
                }
            }
        }
    };

    // 容器外观：内嵌档占满输入区宽度、去掉浮层阴影；浮层档维持原 22rem 卡片。
    // 两档共用同一份面板内容与状态机，差异**只在容器 class**。
    let panel_class = if embedded {
        "w-full rounded-xl border border-zinc-700/70 bg-base-100/95 p-4 flex flex-col gap-3 text-base-content"
    } else {
        "w-[22rem] rounded-xl border border-zinc-700/70 bg-zinc-900/85 shadow-xl backdrop-blur-sm p-4 flex flex-col gap-3 text-zinc-300"
    };

    rsx! {
        div { class: panel_class,

            // ── 头部：状态 + 时长 ──
            div { class: "flex items-center justify-between",
                div { class: "flex items-center gap-2",
                    span {
                        class: if is_connected {
                            "inline-block w-2 h-2 rounded-full bg-emerald-400"
                        } else if is_dialing {
                            "inline-block w-2 h-2 rounded-full bg-amber-400 animate-pulse"
                        } else {
                            "inline-block w-2 h-2 rounded-full bg-zinc-500"
                        },
                    }
                    span { class: "text-sm font-medium text-zinc-100", "{dial_state_label}" }
                }
                span { class: "font-mono text-sm text-zinc-300", "{duration_label}" }
            }

            // ── 下行字幕（transcript 帧只做字幕，不送 TTS）──
            if let Some(text) = subtitle.read().as_ref() {
                div { class: "rounded-lg border border-zinc-700/60 bg-zinc-800/50 px-3 py-1.5 text-xs text-zinc-300",
                    "{text}"
                }
            }

            // ── 已挂断徽标（展示层事实，与 DialState 联动清空）──
            if let Some(label) = badge_label {
                div { class: "rounded-lg border border-zinc-600/60 bg-zinc-800/60 px-3 py-1.5 text-xs text-zinc-400",
                    "{label}"
                }
            }

            // ── 主按钮：一次手势完成整链（唯一启动入口）──
            if *starting.read() {
                // 授权弹窗期间给出明确的「启动中」反馈，杜绝连点重入。
                button {
                    class: "w-full rounded-lg bg-emerald-800/60 text-emerald-100/70 text-base font-medium py-3 cursor-wait",
                    disabled: true,
                    "启动中…"
                }
            } else if !*running.read() {
                button {
                    class: "w-full rounded-lg bg-emerald-600 hover:bg-emerald-500 text-white text-base font-medium py-3 transition-colors",
                    onclick: start_call,
                    "开始通话"
                }
            } else {
                // ── 控制面板（方案 v2 §2）：媒体组 4 键一行 + 挂断独立整行 ──
                // 只改内容区 grid；两档容器（`panel_class`）与组件边界不动。
                div { class: "flex flex-col gap-2",
                    div { class: "grid grid-cols-4 gap-2",
                        button {
                            class: media_key_class(if controls_now.mic_on() { MediaKeyState::On } else { MediaKeyState::Off }),
                            aria_pressed: "{controls_now.mic_on()}",
                            onclick: toggle_mic,
                            span { class: "text-sm leading-none", {mic_key_label(controls_now.mic_on()).0} }
                            span { class: "text-[11px] leading-tight", {mic_key_label(controls_now.mic_on()).1} }
                        }
                        button {
                            class: media_key_class(if controls_now.speaker_on() { MediaKeyState::On } else { MediaKeyState::Off }),
                            aria_pressed: "{controls_now.speaker_on()}",
                            onclick: toggle_speaker,
                            span { class: "text-sm leading-none", {speaker_key_label(controls_now.speaker_on()).0} }
                            span { class: "text-[11px] leading-tight", {speaker_key_label(controls_now.speaker_on()).1} }
                        }
                        button {
                            class: media_key_class(camera_key_state),
                            aria_pressed: "{controls_now.camera_on()}",
                            disabled: media_key_disabled(camera_key_state),
                            onclick: toggle_camera,
                            span { class: "text-sm leading-none", {vision_key_label(capture::CaptureSource::Camera, camera_key_state).0} }
                            span { class: "text-[11px] leading-tight", {vision_key_label(capture::CaptureSource::Camera, camera_key_state).1} }
                        }
                        button {
                            class: media_key_class(screen_key_state),
                            aria_pressed: "{controls_now.screen_on()}",
                            disabled: media_key_disabled(screen_key_state),
                            onclick: toggle_screen,
                            span { class: "text-sm leading-none", {vision_key_label(capture::CaptureSource::Screen, screen_key_state).0} }
                            span { class: "text-[11px] leading-tight", {vision_key_label(capture::CaptureSource::Screen, screen_key_state).1} }
                        }
                    }
                    button {
                        class: "w-full rounded-lg border border-rose-600/70 bg-rose-600/15 py-2 text-xs text-rose-300 hover:bg-rose-600/25",
                        onclick: hang_up,
                        "挂断"
                    }
                }
            }

            // ── 当前绑定任务（可点跳转）──
            if let Some((project_id, task_id)) = call_binding.clone() {
                button {
                    class: "truncate rounded-lg border border-zinc-700/60 bg-zinc-800/50 px-3 py-1.5 text-left text-xs text-sky-300 hover:bg-zinc-700/50",
                    title: "打开本次通话任务",
                    onclick: move |_| {
                        if let Some(on_navigate) = on_navigate {
                            on_navigate.call(task_id.clone());
                        }
                    },
                    "任务 {task_id}"
                    span { class: "ml-1 text-zinc-500", "（{project_id}）" }
                }
            }

            // ── 失败原因 / 提示（三条失败路径都在这里可见）──
            if let Some(msg) = outcome_label.as_ref() {
                div { class: "rounded-lg border border-rose-700/60 bg-rose-950/40 px-3 py-2 text-xs text-rose-300",
                    "{msg}"
                }
            } else if let Some(msg) = notice.read().as_ref() {
                div { class: "rounded-lg border border-amber-700/60 bg-amber-950/30 px-3 py-2 text-xs text-amber-300",
                    "{msg}"
                }
            }

            // ── 诊断行：回声/打断计数、上行帧、段号、档位 ──
            // 与面板同屏但视觉降级：排「推帧有没有真出去」时这几项是唯一读数。
            div { class: "flex flex-wrap items-center gap-x-2 gap-y-1 border-t border-zinc-800 pt-2 text-[11px] text-zinc-500",
                span { "{state_label}" }
                span { "{speak_label}" }
                span { title: "TTS 播放期间被判为回声嫌疑并打标的次数", "回声 {bus.read().echo_count()}" }
                span { title: "本地 L0 打断触发次数", "打断 {bus.read().barge_in_count()}" }
                span { title: "上行二进制帧（音频）/ 文本帧（控制）计数",
                    "上行 {ws_uplink_counts.0}/{ws_uplink_counts.1}" }
                span { title: "采集段号：vad_end 重启后递增，两段交错时能看出来",
                    "段 {mic_segment}" }
                span { title: "采集档位：标准档 = vad_end 重启采集；降级档 = 单一连续采集",
                    "{recorder_mode_label}" }
                // 出声态读的是 `GainNode` 的真实取值（经 `is_output_muted`），
                // 不是本地开关的期望值——「点了声音开但还是静音」必须能看出来。
                span { title: "下行输出：读的是 GainNode 实际增益态，不是开关期望值",
                    if output_muted { "下行静音" } else { "下行出声" } }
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
        /// VAD 边沿上行的控制帧（`vad_start` / `vad_end`）
        controls: Vec<ControlKind>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                stops: 0,
                frames: Vec::new(),
                controls: Vec::new(),
            }
        }
    }

    /// 「谁先谁后」的记录型 sink（F2-3 的顺序断言载体）。
    ///
    /// 只用计数无法回答「停声在上行之前」——两次计数都为 1 时，反过来跑也成立。
    /// 所以这里把两类事件按发生顺序压进同一个 `Vec`，顺序断言才有意义。
    ///
    /// `uplink_fails` 用来模拟「上行会失败」：它**不影响** `stop_playing` 的记录，
    /// 这正是要证明的东西——停声不依赖上行结果。
    struct OrderedSink {
        events: Vec<&'static str>,
        uplink_fails: bool,
        /// 假装上行失败的次数（记录后被丢弃，模拟 fire-and-forget 的失败）
        failed_uploads: u32,
    }

    impl OrderedSink {
        fn new(uplink_fails: bool) -> Self {
            Self {
                events: Vec::new(),
                uplink_fails,
                failed_uploads: 0,
            }
        }
    }

    impl BusSink for OrderedSink {
        fn stop_playing(&mut self) {
            self.events.push("stop");
        }

        fn send_barge_in(&mut self, _frame: &BargeInFrame) {
            self.events.push("barge_in");
            if self.uplink_fails {
                // 上行失败**只影响自己**：不 panic、不回滚、不影响已记录的 stop
                self.failed_uploads += 1;
            }
        }

        fn send_control(&mut self, kind: ControlKind) {
            match kind {
                ControlKind::VadStart => self.events.push("vad_start"),
                ControlKind::VadEnd => self.events.push("vad_end"),
                ControlKind::BargeIn => self.events.push("barge_in"),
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

        fn send_control(&mut self, kind: ControlKind) {
            self.controls.push(kind);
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

    // ─────────────── F2：控制帧真上行 ───────────────
    //
    // ⚠️ 这里断言的是**上游计数**，不是日志文本。host target 上 `spawn_local`
    // 与 fetch 都不可用，所以真 HTTP 无法在单测里跑；能测的是「总线是否真的把
    // 一条控制帧交给了上行通道」——`ControlUplink` / `BusSink` 就是为这件事
    // 抽出来的接缝。真 HTTP 那一跳由 `api::voice::post_control_frame` 的
    // 单测（报文形状）+ 联调覆盖。

    /// F2-2：打断确实走到了上行**恰好一次**（计数断言，不是日志断言）
    #[test]
    fn f2_2_barge_in_reaches_uplink_exactly_once() {
        let policy = VoicePolicy {
            interrupt_during_tts: true,
        };
        let mut bus = VoiceBus::with(VadConfig::default(), policy, "sess-f2");
        bus.start_capture();
        bus.set_tts_playing(true);

        let actions = run_high(&mut bus, &[0, 100, 200]);
        let mut sink = OrderedSink::new(false);
        dispatch_actions(&actions, &mut sink);

        let barge_uploads = sink.events.iter().filter(|e| **e == "barge_in").count();
        assert_eq!(
            barge_uploads, 1,
            "一次 L0 打断必须恰好上行一条控制帧：{:?}",
            sink.events
        );
        assert_eq!(bus.barge_in_count(), 1, "本地计数同步 +1");
    }

    /// F2-3：**停声在前、上行在后**，且上行失败不影响已完成的停声。
    ///
    /// 这是红线 1 的可证伪形态：如果哪天有人把上行改成 `await` 再停声，
    /// 事件顺序会变成 `[barge_in, stop]` 甚至只剩 `[barge_in]`，这条立刻红。
    #[test]
    fn f2_3_stop_precedes_uplink_and_upload_failure_does_not_block_stop() {
        let policy = VoicePolicy {
            interrupt_during_tts: true,
        };
        let mut bus = VoiceBus::with(VadConfig::default(), policy, "sess-f2");
        bus.set_tts_playing(true);

        let actions = run_high(&mut bus, &[0, 100, 200]);
        // 让上行「失败」：若停声依赖上行结果，`stop` 就不会出现或会排在后面
        let mut sink = OrderedSink::new(true);
        dispatch_actions(&actions, &mut sink);

        // 序列里还会有 `vad_start`：开口边沿本身就要上行（F2-5 的语义升级），
        // 它排在 stop 之前是**正确的**——VAD 边沿由 VAD 判定产生，与是否打断无关。
        // 这里要证的是 F2-3 本身：`stop` 必须出现在 `barge_in` **之前**。
        let stop_idx = sink
            .events
            .iter()
            .position(|e| *e == "stop")
            .expect("停声必须发生（上行失败不得影响它）");
        let barge_idx = sink
            .events
            .iter()
            .position(|e| *e == "barge_in")
            .expect("打断帧必须上行");
        assert!(
            stop_idx < barge_idx,
            "顺序必须是「先同步停声、再异步上行」：{:?}",
            sink.events
        );
        assert_eq!(sink.failed_uploads, 1, "上行失败的记录也要留痕，不吞");
    }

    /// F2-5 ①：VAD 起点边沿现在会上行 `vad_start`
    #[test]
    fn f2_5_vad_start_is_uploaded() {
        let mut bus = VoiceBus::new("sess-f2");
        bus.start_capture();
        // 不置 tts_playing：没有可打断对象，但**边沿仍要上行**
        let actions = run_high(&mut bus, &[0, 100, 200]);
        assert!(
            actions.contains(&BusAction::VadStart),
            "应有 vad start 边沿"
        );

        let mut sink = RecordingSink::new();
        dispatch_actions(&actions, &mut sink);

        assert_eq!(
            sink.controls,
            vec![ControlKind::VadStart],
            "VAD 起点必须上行 vad_start（后端 vad_starts() 计数等这个）"
        );
    }

    /// F2-5 ②：VAD 终点边沿会上行 `vad_end`，且**本地不触发打断**
    #[test]
    fn f2_5_vad_end_is_uploaded_without_local_interrupt() {
        let mut bus = VoiceBus::new("sess-f2");
        bus.start_capture();

        let mut sink = RecordingSink::new();
        // 开口（会上行 vad_start）
        dispatch_actions(&run_high(&mut bus, &[0, 200]), &mut sink);
        // 静默默认窗口 300ms → 产出 vad stop 边沿
        for t in [300, 400, 700] {
            let actions = bus.on_energy_frame(0.001, t);
            dispatch_actions(&actions, &mut sink);
        }

        assert_eq!(
            sink.controls,
            vec![ControlKind::VadStart, ControlKind::VadEnd],
            "开口与停顿各上行一条，顺序即发生顺序"
        );
        // 语义不变的部分：VAD 边沿**不**触发本地打断
        assert_eq!(sink.stops, 0, "VAD 边沿不得停播（本地不打断）");
        assert!(sink.frames.is_empty(), "VAD 边沿不得产出 barge_in 帧");
        assert_eq!(bus.barge_in_count(), 0, "本地打断计数保持 0");
    }

    /// F2-4 复核（本单未改回声判定，但要求它仍绿）：回声标记**不**上行任何控制帧。
    ///
    /// 与既有 `p4_*` 用例的分工：那两条守总线侧的 `barge_in_count`，这条守
    /// **上行侧**——即使将来有人在 `dispatch_actions` 里给 `EchoObserved` 加分支，
    /// 也会在这里红。
    #[test]
    fn f2_4_echo_never_reaches_any_uplink() {
        let mut bus = VoiceBus::new("sess-f2");
        bus.set_tts_playing(true);
        let mut sink = RecordingSink::new();

        for t in (0..=1_000).step_by(100) {
            let actions = bus.on_energy_frame(HIGH, t);
            dispatch_actions(&actions, &mut sink);
        }

        assert!(bus.echo_count() >= 1, "回声必须先真的被标出来");
        assert!(
            sink.frames.is_empty(),
            "回声不得上行 barge_in：{:?}",
            sink.frames
        );
        assert_eq!(sink.stops, 0, "回声不得停播");
        // ⚠️ 显式登记一条**已知且有意保留**的观测事实（不是漏掉）：
        // TTS 播放期间的高能量，除了打回声标，VAD 自己也会判出一次开口边沿，
        // 于是会上行一条 `vad_start`。两个判定互相独立：
        //   - 回声检测回答「这段高能量是不是机器自己的声音」→ 只打标，不打断；
        //   - VAD 回答「现在有没有人在说」→ 边沿上行（F2-5 要求）。
        // 本单只加上行、不改判定，所以这条边沿照传。它的代价是后端的
        // `vad_starts()` 会被回声污染——已作为待裁项写进交付说明，不在本单擅改。
        assert_eq!(
            sink.controls,
            vec![ControlKind::VadStart],
            "回声期间 VAD 仍会判一次开口边沿并上行（已知、有意保留；待裁项）"
        );
    }

    /// 退出通话 = 先挂断再离场（AMan 2026-12-15 拍板）：面板卸载时必须按拨号器判据
    /// 补发 `/call/end`，且请求不能挂在会随组件销毁而取消的 `spawn` 上。
    ///
    /// 漏发这一步的代价：WS 断开只做 ASR 尾片收尾（`call_session::on_closed`），
    /// **不退出反射会话** —— 界面走了，Agent 还在「没人在听却自己跑」的假通话里。
    #[test]
    fn unmount_hangs_up_when_the_call_was_connected() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("if !dialer.write().begin_hang_up()")
            .expect("卸载兜底必须以拨号器的 Connected 判据为准（未拨号不得发 /call/end）");
        // 窗口 1250：锚点到断言目标之间夹着一段设计口径注释。不够就加宽，
        // 不许靠删注释迁就断言。用 get(..) 字符安全切片：中文按字节硬切会 panic。
        let block = prod.get(at..(at + 1_250).min(prod.len())).unwrap_or(prod);
        assert!(
            block.contains("call::http_call_end(&unmount_agent)"),
            "卸载兜底必须真的通知后端结束通话"
        );
        assert!(
            block.contains("wasm_bindgen_futures::spawn_local"),
            "必须用 spawn_local：组件内 spawn 会随卸载取消，请求被丢在半路"
        );
        // 顺序口径与面板「挂断」一致：先断 WS（解绑 onclose），再发 HTTP
        let close_at = block.find("ws.close()").expect("卸载兜底必须先同步断开 WS");
        let http_at = block
            .find("wasm_bindgen_futures::spawn_local")
            .expect("上面已断言");
        assert!(
            close_at < http_at,
            "必须先断开 WS 再通知后端：否则后端关连触发的 onclose 会把主动离场误报成掉线"
        );
    }

    /// P0-1 / F1：通话结束三出口（挂断成功 / WS 断线 / 停止语音）必须上报
    /// `on_call_ended`（页面壳用它清掉 URL 的 `call:` 场景后缀）。
    ///
    /// 断的是「真的调用了，且在正确的分支/时序里」：三处都在 `http_call_end`
    /// 之后（先通知后端结束通话，再清 URL），且挂断**失败**分支不调用
    /// （失败走「本地已断开」徽标，不当作通话已结束）。
    #[test]
    fn call_ended_is_reported_on_three_exits() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");

        // ① 挂断成功分支：徽标写「已挂断」的同一分支里调用一次
        let hang_at = prod
            .find("badge_after.write().mark_hang_up(\"已挂断\");")
            .expect("挂断成功分支必须写「已挂断」徽标");
        let hang_block = prod
            .get(hang_at..(hang_at + 500).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            hang_block.contains("on_call_ended.call(())"),
            "挂断成功必须上报 on_call_ended（清 URL 的 call: 后缀）"
        );
        // 失败分支（「本地已断开」）不得调用
        let fail_at = prod
            .find(".mark_hang_up(format!(\"{msg}（本地已断开）\"));")
            .expect("挂断失败分支必须保留「本地已断开」徽标");
        let fail_block = prod
            .get(fail_at..(fail_at + 300).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            !fail_block.contains("on_call_ended.call(())"),
            "挂断失败不当作通话已结束，不得上报 on_call_ended（口径：成功分支）"
        );

        // ② WS 断线：http_call_end 之后调用（同一 spawn_local 里、之后）
        let ws_at = prod
            .find("断线后通知后端结束通话失败")
            .expect("WS 断线收尾的 http_call_end 必须在场");
        let ws_block = prod
            .get(ws_at..(ws_at + 500).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            ws_block.contains("on_call_ended.call(())"),
            "WS 断线（http_call_end 之后）必须上报 on_call_ended"
        );

        // ③ 停止语音（stop_all）：http_call_end 之后调用
        let stop_at = prod
            .find("let result = call::http_call_end(&agent_for_hangup).await;")
            .expect("stop_all 的 http_call_end 必须在场");
        let stop_block = prod
            .get(stop_at..(stop_at + 600).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            stop_block.contains("on_call_ended.call(())"),
            "stop_all 停止语音（http_call_end 之后）必须上报 on_call_ended"
        );

        // 三处合计恰好三次调用（不多不少——每一处都要起效）
        assert_eq!(
            prod.matches("on_call_ended.call(())").count(),
            3,
            "on_call_ended 必须恰好三处上报（挂断成功 / WS 断线 / stop_all）"
        );
    }

    /// P0-1 / F1：`VoicePanel` 必须有 `on_call_ended` 这个可选 prop（页面壳才能注入），
    /// 且经 `run_start_chain` 透传到 WS 断线回调（否则断线路径拿不到它）。
    #[test]
    fn voice_panel_exposes_on_call_ended_and_forwards_to_start_chain() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("on_call_ended: Option<EventHandler<()>>,"),
            "VoicePanel 必须暴露 on_call_ended prop"
        );
        assert!(
            prod.contains("on_call_ended: Option<EventHandler<()>>,"),
            "run_start_chain 必须接住 on_call_ended 并透传给 on_ws_close"
        );
        // 调用侧：start_call 的 run_start_chain(...) 实参里带 on_call_ended
        let at = prod
            .find("let outcome = run_start_chain(")
            .expect("run_start_chain 的调用点必须在场");
        let call_block = prod.get(at..(at + 1_200).min(prod.len())).unwrap_or(prod);
        assert!(
            call_block.contains("on_call_ended,"),
            "start_call 必须把 on_call_ended 传给 run_start_chain"
        );
    }

    // ── A1/A2：播放借用纪律（2026-12-31 通话页定格缺陷的守卫） ──

    /// 假播放器（host，不碰 web_sys）：只记「装了什么」，借用纪律由调用方探针验。
    #[derive(Default)]
    struct FakeSeam {
        installed: Vec<u32>,
    }

    struct FakePending(u32);
    struct FakeDecoded(u32);

    impl runtime::PlaybackSeam for FakeSeam {
        type Pending = FakePending;
        type Decoded = FakeDecoded;

        fn enqueue_and_take(
            &mut self,
            chunk: common::api::voice::AudioChunk,
        ) -> Option<FakePending> {
            if chunk.last {
                return None;
            }
            Some(FakePending(chunk.seq))
        }

        fn install_decoded(&mut self, decoded: FakeDecoded) -> Result<bool, runtime::RuntimeError> {
            self.installed.push(decoded.0);
            Ok(true)
        }

        fn queued_len(&self) -> usize {
            self.installed.len()
        }
    }

    /// 最小 block_on（假 trait 全部立即就绪，不会 Pending）。
    fn poll_now<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut fut = Box::pin(fut);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("测例 future 不应 pending"),
        }
    }

    /// A1/A3：`play_chunk` 在 `decode().await` 期间**不持有任何 RefCell 借用**。
    ///
    /// 断的是「`RefMut` 跨 `decodeAudioData` await 持有」的旧病灶（`voice/mod.rs:410-426`
    /// 旧 `play_one`）：若把实现改回「decode 前 `borrow_mut()` 并保持到 await 之后」，
    /// 本用例 decode 闭包里的 `try_borrow()` 探针会变 false → 断言红。
    /// （旧写法下渲染体 `borrow()` 同时会命中 `already mutably borrowed` panic → 面板定格。）
    #[test]
    fn a1_play_chunk_holds_no_refcell_borrow_across_decode_await() {
        let shared = std::rc::Rc::new(std::cell::RefCell::new(FakeSeam::default()));
        let probe = std::rc::Rc::new(std::cell::Cell::new(false));
        let shared_for_decode = std::rc::Rc::clone(&shared);
        let probe_for_decode = std::rc::Rc::clone(&probe);
        let chunk = common::api::voice::AudioChunk {
            bytes: vec![1, 2, 3],
            seq: 7,
            last: false,
        };
        let res = poll_now(play_chunk(
            &shared,
            chunk,
            move |pending: FakePending| async move {
                // await 点上必须能 try_borrow：没有跨 await 的 RefMut 持有
                probe_for_decode.set(shared_for_decode.try_borrow().is_ok());
                Ok::<FakeDecoded, runtime::RuntimeError>(FakeDecoded(pending.0))
            },
        ));
        assert_eq!(res, Ok(1));
        assert!(
            probe.get(),
            "decode await 期间仍持有 RefMut（旧 play_one 形态）→ 渲染期 borrow 会 panic"
        );
        assert_eq!(shared.borrow().installed, vec![7], "解码结果必须被装入起播");
    }

    /// A1：`last=true` 的句终结帧不入队、不 decode，`queued_len` 原样返回。
    #[test]
    fn a1_play_chunk_ignores_terminator_frame() {
        let shared = std::rc::Rc::new(std::cell::RefCell::new(FakeSeam::default()));
        let chunk = common::api::voice::AudioChunk {
            bytes: Vec::new(),
            seq: 9,
            last: true,
        };
        let res = poll_now(play_chunk(
            &shared,
            chunk,
            move |_: FakePending| async move {
                panic!("终结帧不得进入 decode");
                #[allow(unreachable_code)]
                Ok::<FakeDecoded, runtime::RuntimeError>(FakeDecoded(0))
            },
        ));
        assert_eq!(res, Ok(0));
        assert!(shared.borrow().installed.is_empty());
    }

    /// A1/A2 源码守卫：生产区不得再出现 `await_holding_refcell_ref`（旧豁免已删），
    /// 渲染体 `output_muted` 必须走 `try_borrow`，不得裸 `p.borrow().is_output_muted()`。
    #[test]
    fn a2_render_never_bare_borrows_player() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            !prod.contains("await_holding_refcell_ref"),
            "play_one 不得靠 #[allow(await_holding_refcell_ref)] 跨 await 持 RefMut"
        );
        assert!(
            !prod.contains("p.borrow().is_output_muted()"),
            "渲染体不得裸 borrow 播放器（应 try_borrow，取不到回落 controls 镜像）"
        );
        assert!(
            prod.contains("try_borrow().ok().map(|p| p.is_output_muted())"),
            "渲染体 output_muted 必须用 try_borrow 读播放器"
        );
        // WS 计数读数（渲染期）同样改成 try_borrow
        assert!(
            prod.contains("let router = r.try_borrow().ok()?;"),
            "渲染期读 ws_router 必须用 try_borrow"
        );
    }

    /// A6 接线守卫：run_start_chain 的下行消费必须是 `consume_downlink`（speech→播放，
    /// transcript→字幕），不得回退成旧的 `consume_transcripts` / `speak_text` 链路。
    #[test]
    fn a6_downlink_consumer_is_speech_not_transcript_tts() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("spawn(consume_downlink("),
            "下行消费必须接 consume_downlink"
        );
        assert!(
            !prod.contains("fn speak_text(") && !prod.contains("fetch_tts_stream("),
            "不得回退「把用户转写送 TTS 复读」的旧链路"
        );
        assert!(
            prod.contains("call::pump_downlink("),
            "编排必须是 call::pump_downlink"
        );
        assert!(
            prod.contains("subtitle.set(Some(frame.text));"),
            "transcript 只回写字幕"
        );
    }

    /// A17：收到 speech 时 `AudioContext` 仍 suspended ⇒ 落可见 notice
    /// （「点一下页面以解锁声音」），不静默无声也不阻断播放/挂断。
    /// A15：`tts_playing` 必须由播放器真实在播态（onended 计数）同步，不得只看队列。
    /// A19：挂断必须立即停声（clear()）；打断策略默认语义（回声保护优先）不动。
    #[test]
    fn a15_a17_a19_voice_panel_wires_unlock_notice_real_playing_and_hangup_clear() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("is_unlocked()"),
            "A17：收到 speech 必须检查 AudioContext 解锁态"
        );
        assert!(
            prod.contains("点一下页面以解锁声音"),
            "A17：未解锁必须给可见提示（不静默无声）"
        );
        assert!(
            prod.contains("p.is_playing()"),
            "A15：播放态必须读播放器真实在播计数（is_playing = 队列非空或 onended 计数>0）"
        );
        assert!(
            prod.contains("挂断：已立即停声并清空播放队列"),
            "A19：挂断必须立即 stop 声音（由 clear() 承担）"
        );
        // 打断策略默认语义未动：interrupt_during_tts 默认 false（回声保护优先）
        assert!(
            prod.contains("pub interrupt_during_tts: bool")
                && prod.contains("#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]"),
            "A19：VoicePolicy 默认 derive 不变（interrupt_during_tts 默认 false）"
        );
        assert!(
            !prod.contains("检测到声音就停播"),
            "A19：不得新增「检测到声音就停播」"
        );
    }

    /// F1/F2：三条收尾路径（stop_all / on_ws_close / use_drop）统一走
    /// `release_mic_after_tail`：停采集器 → 等尾片 settle（RESTART_SETTLE_MS）→
    /// drop（`MicCapture::drop` → `release_tracks` → `stop_stream_tracks`）。
    ///
    /// 断的是三件具体的事：① 停轨不早于尾片 settle（否则用户最后一句话被截断）；
    /// ② 三条路径都真的走到统一收口（不是只有 `mic.set(None)`）；
    /// ③ 那句错的「MicCapture drop 会释放 MediaStream」注释不再存在。
    #[test]
    fn f1_three_finish_paths_release_mic_after_tail_settle() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");

        let fn_at = prod
            .find("fn release_mic_after_tail(")
            .expect("必须存在统一收口函数 release_mic_after_tail");
        let fn_block = prod
            .get(fn_at..(fn_at + 1_400).min(prod.len()))
            .unwrap_or(prod);
        // 顺序：stop_recorder（触发尾片）→ settle → drop（drop 才停轨）
        let stop_at = fn_block
            .find("capture.stop_recorder()")
            .expect("统一收口里必须 stop_recorder()（触发补发尾片）");
        let settle_at = fn_block
            .find("TimeoutFuture::new(RESTART_SETTLE_MS).await")
            .expect("统一收口里必须等 RESTART_SETTLE_MS 的 settle（与 vad_end 同款）");
        let drop_at = fn_block
            .find("drop(capture)")
            .expect("settle 之后必须 drop(capture) 触发 MicCapture::drop → 停轨");
        assert!(
            stop_at < settle_at && settle_at < drop_at,
            "顺序必须是 stop_recorder → 等 settle → drop；早于 settle 停轨会截断尾片"
        );

        // 三条收尾路径各调一次（合计恰好 3 处调用点）
        assert_eq!(
            prod.matches("release_mic_after_tail(capture)").count(),
            3,
            "stop_all / on_ws_close / use_drop 三条收尾路径必须各走一次统一收口"
        );

        // use_drop：收麦克风必须在挂断判据早退之前（未接通就退出也要停轨）
        let ud_at = prod
            .find("use_drop(move || {")
            .expect("use_drop 收尾路径必须在场");
        // 窗口 3000 字节：锚点到早退判据之间夹着中文注释块（中文 3 字节/字，
        // 窗口不够就加宽，不许靠删注释迁就断言）
        let ud_block = head_bytes(&prod[ud_at..], 3_000);
        let rel_at = ud_block
            .find("release_mic_after_tail(capture)")
            .expect("use_drop 必须走统一收口收麦克风");
        let early_at = ud_block
            .find("if !dialer.write().begin_hang_up() && !abandoned_now {")
            .expect("use_drop 的挂断判据早退必须在场");
        assert!(
            rel_at < early_at,
            "use_drop 收麦克风必须放在挂断判据早退之前（拨号中/未接通退出同样要停轨）"
        );

        // 错注释与只 set(None) 的旧写法都不许再出现
        assert!(
            !prod.contains("MicCapture drop 会释放 MediaStream"),
            "stop_all 那句错注释（drop 就释放 MediaStream）必须改对"
        );
        // 断言的是「代码形态」（带分号）：注释里提到 `mic.set(None)` 做对比是允许的
        assert!(
            !prod.contains("mic.set(None);"),
            "不得只靠 mic.set(None) 收尾——必须经 release_mic_after_tail 真正停轨"
        );
    }

    /// 方案 v2 §7 收尾断言（视觉侧）：**挂断同帧断视觉**，且四条收尾路径都覆盖视觉释放。
    ///
    /// 断的是五件具体的事：
    /// ① 挂断闭包里 `release_vision(` 在 `set_tts_playing(false);` 之后、`if should_send {` 之前
    ///    （两个分支都覆盖，且**早于**麦克风 tail 的 `release_mic_after_tail` —— tail 只管语音尾巴）；
    /// ② 每个 `release_mic_after_tail(capture);` **前面** 600 字节内都有 `release_vision(`
    ///    （视觉释放先于麦克风 tail，不许挂在 tail 之后；600 而非 300 是因为加了
    ///    `vision_pump` 第 4 参后 rustfmt 把调用展开成 6 行 ≈ 200B）；
    /// ③ `use_drop` 里的视觉释放同样早于挂断判据早退；
    /// ④ 面板已改成 4 键一行 + 挂断独立整行，旧 `grid-cols-3` 不再出现；
    /// ⑤ 四态 helper 与幂等收口函数都在场（不是把收尾散落在各处）。
    /// 取前缀至多 `max_bytes` 字节，且必然停在字符边界上（中文 3 字节/字）。
    fn head_bytes(s: &str, max_bytes: usize) -> &str {
        let mut end = max_bytes.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }

    #[test]
    fn v2_vision_finish_paths_release_vision_now() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");

        // ⑤ 幂等收口函数 + 四态 helper 必须在场
        assert!(
            prod.contains("fn release_vision("),
            "必须有统一视觉收口函数 release_vision（幂等：重复调用无副作用）"
        );
        assert!(
            prod.contains("fn vision_key_state("),
            "必须有四态判定 helper vision_key_state（以状态机为准）"
        );
        assert!(
            prod.contains("fn media_key_class("),
            "必须有四态样式 helper media_key_class"
        );
        assert!(
            prod.contains("fn media_key_disabled("),
            "必须有四态禁用判定 helper media_key_disabled"
        );
        assert!(
            prod.contains("fn vision_key_label("),
            "必须有四态文案 helper vision_key_label"
        );
        // 收口函数体内必须真的停轨（不是只改状态位）
        let rv_at = prod
            .find("fn release_vision(")
            .expect("release_vision 必须在场");
        let rv_block = head_bytes(&prod[rv_at..], 1_200);
        assert!(
            rv_block.contains("on_stopped()"),
            "release_vision 必须把状态机切回 Idle（on_stopped）"
        );
        assert!(
            rv_block.contains("release_tracks()"),
            "release_vision 必须真的停轨（release_tracks）"
        );
        assert!(
            rv_block.contains("set_camera_on(false)") && rv_block.contains("set_screen_on(false)"),
            "release_vision 必须把两路视觉开关都复位回关态"
        );

        // ①②③ 收尾路径覆盖：调用点计数 + 每个 tail 点后紧跟视觉释放
        let rv_calls = prod.matches("release_vision(").count();
        assert!(
            rv_calls >= 10,
            "release_vision 调用点应 >= 10（3 tail 点 + 挂断同帧 + 互斥先手 x2 + 关方向 x2 + 异步 on_ended x2），实际 {rv_calls}"
        );
        assert_eq!(
            prod.matches("release_mic_after_tail(capture)").count(),
            3,
            "麦克风 tail 收口仍是三条路径各一次（不得新增/回退 #58 机制）"
        );
        let mut cursor = 0usize;
        let mut seen = 0usize;
        while let Some(rel) = prod[cursor..].find("release_mic_after_tail(capture);") {
            let abs = cursor + rel;
            // AMan 2027-01-01 强化口径：视觉释放必须在麦克风 tail **之前**
            // （不得挂在 release_mic_after_tail 之后 —— tail 只管语音尾片）。
            // 按字节距离断：tail 收口点之前 600 字节内必须出现 release_vision(。
            // （T3 加 vision_pump 第 4 参后 rustfmt 把调用展开为 6 行 ≈ 200B，窗口 300→600，
            //  只放大窗口、不删断言，语义仍是「视觉释放必须先于麦克风 tail」。）
            let start = abs.saturating_sub(600);
            let mut win_start = start;
            while win_start < abs && !prod.is_char_boundary(win_start) {
                win_start += 1;
            }
            let tail_before = &prod[win_start..abs];
            assert!(
                tail_before.contains("release_vision("),
                "每个 release_mic_after_tail(capture); 之前 600 字节内必须有 release_vision(（第 {} 处，偏移 {abs}）",
                seen + 1
            );
            seen += 1;
            cursor = abs + "release_mic_after_tail(capture);".len();
        }
        assert_eq!(seen, 3, "必须扫到恰好 3 个麦克风 tail 收口点");

        // ① 挂断：同帧断视觉（在 set_tts_playing(false) 之后、if should_send 之前）
        let ha_at = prod
            .find("let hang_up = move |_| {")
            .expect("挂断闭包必须在场");
        let ha_block = head_bytes(&prod[ha_at..], 6_000);
        let tts_at = ha_block
            .find("set_tts_playing(false);")
            .expect("挂断闭包里必须 set_tts_playing(false)");
        let vis_at = ha_block
            .find("release_vision(")
            .expect("挂断闭包里必须同帧调 release_vision（视觉采集同帧收尾）");
        assert!(
            head_bytes(&ha_block[vis_at..], 240).contains("vision_for_hangup"),
            "挂断闭包里这次 release_vision 必须传 vision_for_hangup（视觉句柄信号）"
        );
        let send_at = ha_block
            .find("if should_send {")
            .expect("挂断闭包里必须有 if should_send { 分支");
        assert!(
            tts_at < vis_at && vis_at < send_at,
            "顺序必须是 set_tts_playing(false) → release_vision → if should_send（挂断动作内同帧停视觉，不得等到麦克风 tail）"
        );

        // ③ use_drop：视觉释放早于挂断判据早退
        let ud_at = prod
            .find("use_drop(move || {")
            .expect("use_drop 收尾路径必须在场");
        let ud_block = head_bytes(&prod[ud_at..], 3_000);
        let ud_vis = ud_block
            .find("release_vision(")
            .expect("use_drop 必须覆盖视觉释放");
        let ud_early = ud_block
            .find("if !dialer.write().begin_hang_up() && !abandoned_now {")
            .expect("use_drop 的挂断判据早退必须在场");
        assert!(
            ud_vis < ud_early,
            "use_drop 视觉释放必须放在挂断判据早退之前（拨号中/未接通退出同样要停轨）"
        );

        // ④ 面板重排：4 键一行 + 挂断独立整行，旧 3 列 grid 不再出现
        assert!(
            prod.contains("grid grid-cols-4 gap-2"),
            "面板媒体组必须是 4 键一行（grid grid-cols-4 gap-2）"
        );
        assert!(
            !prod.contains("grid grid-cols-3 gap-2"),
            "旧的三键一行 grid grid-cols-3 gap-2 必须已删除"
        );
        for needle in [
            "📷",
            "📹",
            "⏳",
            "授权中",
            "选择中",
            "🖥️",
            "共享中",
            "w-full rounded-lg border border-rose-600/70",
        ] {
            assert!(
                prod.contains(needle),
                "面板四态文案/挂断整行缺少必备片段：{needle}"
            );
        }
    }

    /// 四态判定的纯逻辑单测（断的是：四态映射与 Tailwind class 跟方案 v2 §2 表格一致）。
    #[test]
    fn v2_media_key_state_and_class_follow_spec() {
        use capture::{CaptureSource, CaptureState};

        // Idle → 两路都是 Off
        assert_eq!(
            vision_key_state(CaptureSource::Camera, CaptureState::Idle),
            MediaKeyState::Off
        );
        assert_eq!(
            vision_key_state(CaptureSource::Screen, CaptureState::Idle),
            MediaKeyState::Off
        );
        // Active(Camera) → 摄像头 On、屏幕 Off
        assert_eq!(
            vision_key_state(
                CaptureSource::Camera,
                CaptureState::Active(CaptureSource::Camera)
            ),
            MediaKeyState::On
        );
        assert_eq!(
            vision_key_state(
                CaptureSource::Screen,
                CaptureState::Active(CaptureSource::Camera)
            ),
            MediaKeyState::Off
        );
        // Requesting(Screen) → 屏幕 Requesting、摄像头 Unavailable（互斥：同一时刻只许一路）
        assert_eq!(
            vision_key_state(
                CaptureSource::Screen,
                CaptureState::Requesting(CaptureSource::Screen)
            ),
            MediaKeyState::Requesting
        );
        assert_eq!(
            vision_key_state(
                CaptureSource::Camera,
                CaptureState::Requesting(CaptureSource::Screen)
            ),
            MediaKeyState::Unavailable
        );

        // 禁用态：只有 Requesting / Unavailable 禁用
        assert!(!media_key_disabled(MediaKeyState::Off));
        assert!(!media_key_disabled(MediaKeyState::On));
        assert!(media_key_disabled(MediaKeyState::Requesting));
        assert!(media_key_disabled(MediaKeyState::Unavailable));

        // class：开态 emerald、关态 zinc、请求中带 opacity-60 + cursor-not-allowed
        let on = media_key_class(MediaKeyState::On);
        assert!(
            on.contains("border-emerald-600/70") && on.contains("bg-emerald-600/15"),
            "开态必须是 emerald 描边"
        );
        assert!(
            on.contains("flex flex-col items-center gap-0.5"),
            "四态共用两行结构（flex flex-col items-center gap-0.5）"
        );
        let off = media_key_class(MediaKeyState::Off);
        assert!(
            off.contains("border-zinc-600/70") && off.contains("text-zinc-400"),
            "关态必须是 zinc 描边"
        );
        assert!(
            !off.contains("cursor-not-allowed"),
            "关态不该带 cursor-not-allowed"
        );
        let req = media_key_class(MediaKeyState::Requesting);
        assert!(
            req.contains("opacity-60") && req.contains("cursor-not-allowed"),
            "请求中必须 disabled 外观（opacity-60 + cursor-not-allowed）"
        );
        assert_eq!(
            media_key_class(MediaKeyState::Unavailable),
            off,
            "不可用态外观与关态一致（差异在 disabled 上）"
        );

        // 文案：四态
        assert_eq!(
            vision_key_label(CaptureSource::Camera, MediaKeyState::Off),
            ("📷", "摄像头")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Camera, MediaKeyState::On),
            ("📹", "摄像头")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Camera, MediaKeyState::Requesting),
            ("⏳", "授权中")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Camera, MediaKeyState::Unavailable),
            ("📷", "摄像头")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Screen, MediaKeyState::Off),
            ("🖥️", "共享屏幕")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Screen, MediaKeyState::On),
            ("🖥️", "共享中")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Screen, MediaKeyState::Requesting),
            ("⏳", "选择中")
        );
        assert_eq!(
            vision_key_label(CaptureSource::Screen, MediaKeyState::Unavailable),
            ("🖥️", "共享屏幕")
        );

        // 麦克风 / 声音文案
        assert_eq!(mic_key_label(true), ("🎤", "麦克风"));
        assert_eq!(mic_key_label(false), ("🔇", "麦克风"));
        assert_eq!(speaker_key_label(true), ("🔊", "声音"));
        assert_eq!(speaker_key_label(false), ("🔈", "声音"));
    }

    /// v2.1 §6/§8 上行链路断言：抽帧循环在 `grab_jpeg` **await 之后**必须复查一次
    /// 「调度器还在跑、还是同一代」，已停就不许把这一帧再送上行。
    ///
    /// 断的是：结束共享 / 挂断发生在抽帧在飞那几十毫秒里时，不会漏出一帧
    /// （隐私边界：停止之后不再有画面出网）。
    #[test]
    fn v21_vision_pump_rechecks_stopped_after_grab_await() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");

        let at = prod
            .find("fn spawn_vision_pump(")
            .expect("spawn_vision_pump 必须在场");
        // 窗口取 6000 字节：循环从节拍 await → grab_jpeg await → 复查 → 上行
        let block = head_bytes(&prod[at..], 6_000);
        let grab = block
            .find("grab_jpeg().await")
            .expect("抽帧循环里必须 await grab_jpeg()");
        let send = block
            .find("push_vision_frame(")
            .expect("抽帧循环里必须调 push_vision_frame(");
        let recheck = block
            .find("still_alive")
            .expect("grab_jpeg await 之后必须复查调度器是否已停（still_alive）");
        assert!(
            grab < recheck && recheck < send,
            "顺序必须是 grab_jpeg().await → 复查 still_alive → push_vision_frame（停后不漏帧）"
        );
        assert!(
            block[recheck..send].contains("is_running()")
                && block[recheck..send].contains("generation()"),
            "复查必须同时看 is_running() 与 generation()（换代 / 停止都算死）"
        );

        // 同帧停抽帧：release_vision 里 scheduler.stop() 必须早于 release_tracks()
        let rv = prod
            .find("fn release_vision(")
            .expect("release_vision 必须在场");
        let rv_block = head_bytes(&prod[rv..], 1_200);
        let stop_at = rv_block
            .find("borrow_mut().stop()")
            .expect("release_vision 必须 stop 抽帧调度器（同帧停抽帧）");
        let tracks_at = rv_block
            .find("release_tracks()")
            .expect("release_vision 必须 release_tracks()");
        assert!(
            stop_at < tracks_at,
            "必须先把抽帧调度器 stop 掉（同帧停抽帧），再去停轨"
        );
        // 幂等：stop() 由 take() 出来的句柄调（第二次 take 得 None，不重复清）
        assert!(
            rv_block.contains("pump.write().take()"),
            "release_vision 必须用 pump.write().take() 拿调度器（幂等：重复停不 panic）"
        );
    }
}
