//! 浏览器音频接线：**本模块是全前端唯一碰 `web_sys` 音频 API 的地方**（判据 P7）
//!
//! # 为什么单独拆一个文件
//!
//! `AudioContext` / `getUserMedia` / `MediaRecorder` 在 host（native）上**能编译
//! 但一调用就 panic**（`cannot call wasm-bindgen imported functions on non-wasm targets`）。
//! 把它们与判定逻辑（VAD / 回声 / 队列）分开，才能既让判定在 host 上真跑单测
//! （判据 P8），又不把真机接线降级成没人写的空壳。
//!
//! # 本期接线的边界
//!
//! - **只做**：把麦克风接进 `AnalyserNode` 算能量、把 `AudioChunk` 解成
//!   `AudioBuffer` 排队播放、`stop()` 立即断、按 `timeslice` 切片上行。
//! - **不做**：AEC（回声消除）、音量、进度条、淡入淡出 —— 见设计文档 §7 不做清单。
//!
//! # 未标定的两处
//!
//! VAD 能量阈值与回声 300ms 窗口都是**起点值不是校准结论**，真机阈值标定归
//! 联调阶段（§九.5「联调待补-3」，P-57 硬件校准红线）。

use common::api::voice::AudioChunk;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
    AnalyserNode, AudioBuffer, AudioBufferSourceNode, AudioContext, CanvasRenderingContext2d,
    DisplayMediaStreamConstraints, GainNode, HtmlCanvasElement, HtmlVideoElement, MediaRecorder,
    MediaRecorderOptions, MediaStream, MediaStreamAudioSourceNode, MediaStreamTrack,
};

use super::player::PlayQueue;

/// 采集分片时长（毫秒）：按这个间隔把 `MediaRecorder` 的 blob 切片上行。
///
/// 250ms 是「VAD 判停能在 300ms 内反应」与「单片不要太小导致请求爆炸」之间的折中。
pub const RECORDER_TIMESLICE_MS: i32 = 250;

/// 音频接线错误
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    /// 浏览器对象构造失败（Web Audio 不可用 / 已被系统限制）
    AudioContextUnavailable(String),
    /// 麦克风授权被拒或设备不可用
    MicrophoneUnavailable(String),
    /// createMediaStreamSource / createAnalyser / connect 失败
    GraphBuildFailed(String),
    /// AudioContext 解码音频失败（多为分片不完整）
    DecodeFailed(String),
    /// MediaRecorder 启动失败
    RecorderStartFailed(String),
    /// MediaRecorder 停止失败
    RecorderStopFailed(String),
    /// 读取录制好的音频数据失败
    ClipCollectFailed(String),
    /// 摄像头授权被拒或设备不可用（视觉采集一路）
    CameraUnavailable(String),
    /// 共享屏幕被拒 / 不可用 / 用户取消选择
    ScreenUnavailable(String),
    /// 抽帧器搭建失败（创建 video/canvas 元素或拿到 2d 上下文失败）
    FramePumpFailed(String),
    /// 单帧抓取失败（drawImage / toBlob 失败）
    FrameGrabFailed(String),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AudioContextUnavailable(m) => write!(f, "AudioContext 不可用：{m}"),
            Self::MicrophoneUnavailable(m) => write!(f, "麦克风不可用：{m}"),
            Self::GraphBuildFailed(m) => write!(f, "音频图构建失败：{m}"),
            Self::DecodeFailed(m) => write!(f, "音频解码失败：{m}"),
            Self::RecorderStartFailed(m) => write!(f, "采集器启动失败：{m}"),
            Self::RecorderStopFailed(m) => write!(f, "采集器停止失败：{m}"),
            Self::ClipCollectFailed(m) => write!(f, "音频数据读取失败：{m}"),
            Self::CameraUnavailable(m) => write!(f, "摄像头不可用：{m}"),
            Self::ScreenUnavailable(m) => write!(f, "共享屏幕不可用：{m}"),
            Self::FramePumpFailed(m) => write!(f, "抽帧器搭建失败：{m}"),
            Self::FrameGrabFailed(m) => write!(f, "抽帧失败：{m}"),
        }
    }
}

/// `JsValue` → 可读错误串（浏览器抛的多是 `DOMException`，`as_string` 拿不到时退回 Debug）
fn js_err(e: impl Into<JsValue>) -> String {
    let v: JsValue = e.into();
    v.as_string().unwrap_or_else(|| format!("{v:?}"))
}

// ─────────────────────────── 播放器 ───────────────────────────

/// 播放器：队列 + `AudioBufferSourceNode` 薄驱动。
///
/// 队列语义全在 [`PlayQueue`]（纯数据结构，可单测）；本结构只负责
/// 「把队首那块喂给浏览器」和「打断时立刻 stop」。
///
/// # A14 / A15：排程不叠音 + 真实 ended 计态（2026-12-31 v2 修订）
///
/// - 每块按 `AudioContext` 时钟顺序排程（`start(when = 上一块结束点)`），不再
///   「解码完就立刻 `start()`」—— 旧写法会让同一句的多块同时出声；
/// - `scheduled` 记住本轮**所有**已排程 source（正在播的 + 排在未来的），
///   `clear()` 一并 `stop()` —— 只停 `current` 会漏掉已排程未到点的源；
/// - 在播态由每块 source 的 `onended` 维护 `live` 计数：队列出空不等于播完
///   （最后一块出队后仍在响），只按「队列剩几块」判 `tts_playing` 会提前转静默。
pub struct Player {
    ctx: AudioContext,
    queue: PlayQueue,
    /// 本轮已排程、尚未被 `clear()` 停掉的 source（正在播 + 排在未来的 when）。
    /// 在播计数归零时清空（都已 ended）。
    scheduled: Vec<AudioBufferSourceNode>,
    /// 真实在播计数：`install_decoded` 加一，每块 source 的 `onended` 减一。
    /// `clear()` 换成一个新计数器（旧回调只减旧计数器，不会误扣新一轮）。
    live: std::rc::Rc<std::cell::Cell<u32>>,
    /// 排程游标：下一块的 `when` 不早于它（= 上一块的结束时刻，AudioContext 时钟秒）
    next_start_at: f64,
    /// 输出增益节点（五期 C8 声音开关）：`source → gain → destination`。
    ///
    /// ⚠️ 这里是**唯一**能让下行「本地无声但播放继续」的落点：把 gain 设 0.0
    /// 而不是 `clear()`，队列与正在播的 source 全部保留 —— 关声不丢块、不打断。
    gain: GainNode,
    /// 当前是否静音（与 `gain` 的实际取值同源，不另存第二份真值）
    muted: bool,
    /// 打断代数：`clear()` 每次自增。异步解码跨 await 回来时代数已变 ⇒ 丢弃 buffer
    /// 不起播（旧实现把 `RefMut` 跨 await 持有，打断拿不到借用只能跳过本帧；现在
    /// 借用不再跨 await，用代数把「解码期间被打断」这件事显式判定掉）。
    /// A16：下行消费者也读它识别「期间发生过打断」，据此丢弃同一句的迟到帧。
    generation: u64,
}

impl Player {
    /// 建一个接到扬声器的播放器
    /// ⚠️ **本函数不 resume `AudioContext`**（2026-12-13 技术负责人裁定）。
    ///
    /// Chrome 的 autoplay 策略下 `AudioContext` 创建即 `suspended`，不 `resume()`
    /// 就不出声。但 resume **必须发生在用户手势的调用栈内**才可靠，而本函数的
    /// 调用点不止手势路径。若在这里静默 resume：① 失败后无人知晓，`state` 仍是
    /// `suspended` 而调用方以为已解锁；② 排「点了没声」时会先怀疑 gain 接线，
    /// 实际根因在 context —— 两套真相。
    ///
    /// ⇒ 解锁由调用方在手势路径显式调 [`Self::resume_in_gesture`]，`state()` 读数
    /// 因此始终反映真实解锁状态。
    pub fn new() -> Result<Self, RuntimeError> {
        let ctx =
            AudioContext::new().map_err(|e| RuntimeError::AudioContextUnavailable(js_err(e)))?;
        // gain 现在就建好并接上 destination：这样装 source 时只需 source→gain，
        // 开关声音不必重建音频图，也就不可能在某次切换时漏接一段音频。
        let gain = ctx
            .create_gain()
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        gain.connect_with_audio_node(&ctx.destination())
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        gain.gain().set_value(1.0);
        Ok(Self {
            ctx,
            queue: PlayQueue::new(),
            scheduled: Vec::new(),
            live: std::rc::Rc::new(std::cell::Cell::new(0)),
            next_start_at: 0.0,
            gain,
            muted: false,
            generation: 0,
        })
    }

    /// 在手势路径解锁 `AudioContext`（await 一次）。
    ///
    /// 返回 `bool`：`true` = 已 running，`false` = 仍在 suspended。
    /// **返回值必须被消费**（记日志 / 显示提示），不许 `let _ =` 丢掉 ——
    /// 解锁失败若不落痕，就会变成「门禁全绿但不出声」。
    ///
    /// ⚠️ 失败**不阻断启动**：麦克风与上行链路与能否出声无关，静音运行
    /// 也比整条通话起不来强。调用方据返回值只决定「要不要提示」。
    pub async fn resume_in_gesture(&self) -> bool {
        let promise = match self.ctx.resume() {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %js_err(e), "AudioContext.resume() 调用失败");
                return false;
            }
        };
        match wasm_bindgen_futures::JsFuture::from(promise).await {
            Ok(_) => {
                let state = self.ctx.state();
                let running = state == web_sys::AudioContextState::Running;
                tracing::debug!(?state, running, "AudioContext 解锁结果");
                running
            }
            Err(e) => {
                tracing::warn!(error = %js_err(e), "AudioContext.resume() 被拒（多半缺用户手势）");
                false
            }
        }
    }

    /// 当前 `AudioContext` 状态（诊断「点了没声」：suspended ⇒ 根因在解锁，
    /// 不在这里就是 gain 接线）
    pub fn context_state(&self) -> web_sys::AudioContextState {
        self.ctx.state()
    }

    /// 音频 context 是否已解锁（`running`）。`suspended` 时收到 speech 要提示用户
    /// 「点一下页面以解锁声音」（A17）—— 既不静默无声也不卡死。
    pub fn is_unlocked(&self) -> bool {
        self.ctx.state() == web_sys::AudioContextState::Running
    }

    /// 打断代数（A16 迟到帧边界读它：值变了 = 期间发生过一次 `clear()`）
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 声音开关：`true` = 静音，`false` = 正常出声。
    ///
    /// **只改 gain，不碰队列与在播源** —— 这就是 AC4「下行不中断、不丢块」的
    /// 实现口径：静音期间 `queued()` 与播放计数必须连续。
    /// 返回切换后的静音态（与内部字段同源）。
    pub fn set_output_muted(&mut self, muted: bool) -> bool {
        self.gain.gain().set_value(if muted { 0.0 } else { 1.0 });
        self.muted = muted;
        tracing::debug!(muted, "下行输出增益已切换");
        muted
    }

    /// 当前是否静音
    pub fn is_output_muted(&self) -> bool {
        self.muted
    }

    /// 队列入队；返回 `false` 表示是终结帧（不入队，只表示流结束）
    pub fn push(&mut self, chunk: AudioChunk) -> bool {
        self.queue.push(chunk)
    }

    /// 队首那块的序号（**不取出**，只用于打断时报账）
    pub fn peek_seq(&self) -> Option<u32> {
        self.queue.peek().map(|c| c.seq)
    }

    /// 队列里还剩几块（不含已出队、正在播/待播的 source）
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// 空闲判定：队列空**且**真实在播计数为 0（A15：最后一块出队后仍在响）
    pub fn is_idle(&self) -> bool {
        self.queue.is_empty() && self.live.get() == 0
    }

    /// 是否正在出声或有待播块 —— 以 `onended` 维护的真实在播计数为准（A15）
    pub fn is_playing(&self) -> bool {
        !self.queue.is_empty() || self.live.get() > 0
    }

    /// 第一段（同步）：出队一块并快照播放所需句柄 —— **不 await、不跨借用**。
    ///
    /// 返回 `None` 表示队列已空。返回的 [`PendingPlayback`] 自己持有
    /// `AudioContext` / `GainNode` 的克隆（web-sys 句柄是 `Clone` 的 JS 引用），
    /// 因此 [`PendingPlayback::decode`] 的 `await` **不碰 `Player`** —— 这正是
    /// 修掉「`RefMut` 跨 `decodeAudioData` await 持有」的结构性改动：解码期间
    /// 渲染体取 `try_borrow` 必成功，`clear()`（打断）也拿得到借用。
    pub fn begin_next(&mut self) -> Option<PendingPlayback> {
        let chunk = self.queue.next()?;
        Some(PendingPlayback {
            ctx: self.ctx.clone(),
            gain: self.gain.clone(),
            bytes: chunk.bytes,
            generation: self.generation,
        })
    }

    /// 为「整句串接重试」（A13）构造一份**不经队列**的待解码载荷：
    /// 复用同一条「无借用 decode → 同步装 source」通道，不引入第二条解码路径。
    pub fn pending_bytes(&self, bytes: Vec<u8>) -> PendingPlayback {
        PendingPlayback {
            ctx: self.ctx.clone(),
            gain: self.gain.clone(),
            bytes,
            generation: self.generation,
        }
    }

    /// 第二段（同步）：把已解码的 buffer 装成 source，**按 AudioContext 时钟顺序排程**。
    ///
    /// - 返回 `Ok(false)` 表示解码期间发生过打断（generation 已变）⇒ 丢弃不起播
    ///   （打断后仍把旧块放出来 = 人耳听到「打断没用」）；
    /// - 起播点 `when = max(上一块结束点, 当前时钟)`（A14）：同一句的多块顺次咬合，
    ///   不叠音；`onended` 回调把 `live` 减一（A15：真实在播状态）。
    pub fn install_decoded(&mut self, decoded: DecodedPlayback) -> Result<bool, RuntimeError> {
        if decoded.generation != self.generation {
            tracing::debug!(
                decoded_generation = decoded.generation,
                generation = self.generation,
                "解码期间已打断：丢弃该块不起播"
            );
            return Ok(false);
        }
        // 上一批已全部 ended ⇒ 句柄可释放（避免 source 列表随通话时长无限增长）
        if self.live.get() == 0 && !self.scheduled.is_empty() {
            self.scheduled.clear();
        }
        let source = self
            .ctx
            .create_buffer_source()
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        source.set_buffer(Some(&decoded.buffer));
        // 接 gain 而不是直接接 destination（五期 C8 声音开关的唯一接线点）。
        // gain 本身已常驻接在 destination 上（见 `Player::new`），所以这一行
        // 既不重建图也不改任何状态：改一次静态接线，换来运行时可静音。
        source
            .connect_with_audio_node(&decoded.gain)
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        // A14：排程到上一块的结束点上（首块或已断档时 = 当前时钟），不叠音
        let now = self.ctx.current_time();
        let start_at = self.next_start_at.max(now);
        let started = if start_at > now {
            source.start_with_when(start_at)
        } else {
            source.start()
        };
        started.map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        self.next_start_at = start_at + decoded.buffer.duration();

        // A15：真实在播计数 —— install 加一，ended 减一（不看「队列剩几块」）
        let live = std::rc::Rc::clone(&self.live);
        live.set(live.get().saturating_add(1));
        let onended = wasm_bindgen::closure::Closure::once_into_js(move || {
            live.set(live.get().saturating_sub(1));
        });
        // 走 AudioScheduledSourceNode 的 set_onended（AudioBufferSourceNode 上的同名
        // 方法被 web-sys 标 deprecated，但绑定的是同一个 JS 属性）
        let scheduled: &web_sys::AudioScheduledSourceNode = source.unchecked_ref();
        web_sys::AudioScheduledSourceNode::set_onended(
            scheduled,
            Some(onended.unchecked_ref::<js_sys::Function>()),
        );
        self.scheduled.push(source);
        Ok(true)
    }

    /// **L0 打断**：立刻停 + 清空队列，**无淡出**。
    ///
    /// `stop()` 是同步的、没有过渡 —— 正是设计文档 §5「不留尾音」要的效果。
    /// 若这里改成渐弱（`gain.linear_ramp_to_value_at_time`），人耳仍会听到
    /// 「还在说」，打断就不再像打断。
    ///
    /// A14：停掉**全部**已排程源（正在播的 + 排在未来的 when），不只正在播那块。
    /// 返回被丢弃的排队块数（不含已出队/已排程的那几块），供上报。
    pub fn clear(&mut self) -> usize {
        // 打断代数自增：正在 await 解码的块回来时看到代数变了 ⇒ 丢弃不起播
        self.generation = self.generation.wrapping_add(1);
        // A14：停掉全部已排程源（含已排程未到点的）—— 旧实现只停 current，
        // 排程在未来的源到点仍会出声。「已停止的 source 再 stop 会抛
        // InvalidStateError」：这里丢弃错误是**有意的**（打断语义是「确保静音」）。
        #[allow(deprecated)] // web-sys 把 stop 标 deprecated（建议 AudioScheduledSourceNode），
        // 但打断要的就是「同步一步停」，不引转换层
        for source in self.scheduled.drain(..) {
            let _ = source.stop();
        }
        // A15：换一个新计数器 —— 旧 source 的 onended 只减旧计数器，不会误扣新一轮
        self.live = std::rc::Rc::new(std::cell::Cell::new(0));
        self.next_start_at = 0.0;
        self.queue.clear()
    }

    /// 底层 AudioContext（需要采样率等参数时用）
    pub fn context(&self) -> &AudioContext {
        &self.ctx
    }
}

/// 播放第一段的产物：一块待解码音频 + 解码所需句柄快照（**不持有 `Player` 借用**）。
pub struct PendingPlayback {
    ctx: AudioContext,
    gain: GainNode,
    bytes: Vec<u8>,
    generation: u64,
}

impl PendingPlayback {
    /// 异步解码（`decodeAudioData`）。**本 await 期间不持有任何 `RefCell` 借用。**
    pub async fn decode(self) -> Result<DecodedPlayback, RuntimeError> {
        let array = js_sys::Uint8Array::from(self.bytes.as_slice());
        let buffer = wasm_bindgen_futures::JsFuture::from(
            self.ctx
                .decode_audio_data(&array.buffer())
                .map_err(|e| RuntimeError::DecodeFailed(js_err(e)))?,
        )
        .await
        .map_err(|e| RuntimeError::DecodeFailed(js_err(e)))?;
        let buffer = buffer
            .dyn_into::<AudioBuffer>()
            .map_err(|e| RuntimeError::DecodeFailed(js_err(e)))?;
        Ok(DecodedPlayback {
            buffer,
            gain: self.gain,
            generation: self.generation,
        })
    }
}

/// 已解码产物：交给 [`Player::install_decoded`] 同步装 source。
pub struct DecodedPlayback {
    buffer: AudioBuffer,
    gain: GainNode,
    generation: u64,
}

/// 播放器借用纪律的契约面（`play_chunk` 的 host 单测靠它：假播放入口在
/// decode 的 await 点上探 `try_borrow` 必须成功）。
///
/// 三段方法都是**同步**的：实现方不得在其中 await —— 这条纪律由
/// [`play_chunk`] 的调用形态保证（每个方法各自包在独立块里，块结束即释放借用）。
pub trait PlaybackSeam {
    /// 第一段产物类型（脱离借用后用于 decode）
    type Pending;
    /// 第二段产物类型（decode 结果）
    type Decoded;

    /// 同步窗口①：入队一块并取队首（不得 await）
    fn enqueue_and_take(&mut self, chunk: AudioChunk) -> Option<Self::Pending>;
    /// 同步窗口②：装入解码结果（打断代数不符时丢弃，返回 `Ok(false)`）
    fn install_decoded(&mut self, decoded: Self::Decoded) -> Result<bool, RuntimeError>;
    /// 队列里还剩几块
    fn queued_len(&self) -> usize;
}

impl PlaybackSeam for Player {
    type Pending = PendingPlayback;
    type Decoded = DecodedPlayback;

    fn enqueue_and_take(&mut self, chunk: AudioChunk) -> Option<PendingPlayback> {
        let accepted = self.push(chunk);
        debug_assert!(accepted, "非终结帧必须被 Player 接收入队");
        self.begin_next()
    }

    fn install_decoded(&mut self, decoded: DecodedPlayback) -> Result<bool, RuntimeError> {
        Player::install_decoded(self, decoded)
    }

    fn queued_len(&self) -> usize {
        self.queued()
    }
}

// ─────────────────────────── 采集器 ───────────────────────────

/// 麦克风采集：`getUserMedia` + `AnalyserNode`（能量）+ `MediaRecorder`（上行分片）
pub struct MicCapture {
    stream: MediaStream,
    analyser: AnalyserNode,
    /// 能量读数缓冲（复用同一块，避免每帧分配）
    energy_buf: Vec<f32>,
    recorder: Option<MediaRecorder>,
    /// 当前 MediaRecorder 的 `ondataavailable` 闭包句柄。
    ///
    /// ⚠️ 五期 C6 之前这里是 `cb.forget()`（注释写「本组件生命周期内不回收」）。
    /// 那条前提**已被 vad_end 重启打破**：每次重启都是**第二个** recorder +
    /// **第二个** Closure，旧闭包不会自己死，会继续把旧段字节递给同一个
    /// `on_slice` —— 表现是**跨段污染**（新段里混进旧段尾巴），比「只有首段可
    /// 转写」更难查。
    ///
    /// 所以现在**持有**句柄、重启前先 `set_ondataavailable(None)` 显式解绑再
    /// drop 它（drop 即回收，不再 forget）。
    ondata: Option<Closure<dyn FnMut(web_sys::BlobEvent)>>,
    /// 段号：每次 `start_recorder` 自增。两段字节交错时，日志里的段号能看出来。
    segment: u32,
    /// 轨道是否已 stop（幂等闸：`release_tracks` 与 `Drop` 可能先后各调一次）
    tracks_released: bool,
    /// 必须持有：一旦 drop，`create_media_stream_source` 建立的连接会被回收
    _source: MediaStreamAudioSourceNode,
}

impl MicCapture {
    /// 请求麦克风并接好分析图。
    ///
    /// ⚠️ 必须在**用户手势**里调用（浏览器权限 / autoplay 策略要求），
    /// 在 `use_effect` 里静默调用会被拒。
    pub async fn start(ctx: &AudioContext) -> Result<Self, RuntimeError> {
        let window = web_sys::window()
            .ok_or_else(|| RuntimeError::MicrophoneUnavailable("无 window".to_string()))?;
        let devices = window
            .navigator()
            .media_devices()
            .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?;

        let constraints = web_sys::MediaStreamConstraints::new();
        constraints.set_audio(&JsValue::from_bool(true));
        // 本期不做视频链路：显式关掉，避免浏览器顺带申请摄像头权限吓人
        constraints.set_video(&JsValue::from_bool(false));

        // 返回类型是 js_sys::Promise；靠类型推断交给 JsFuture，不必在源码里具名
        let stream = wasm_bindgen_futures::JsFuture::from(
            devices
                .get_user_media_with_constraints(&constraints)
                .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?,
        )
        .await
        .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?
        .dyn_into::<MediaStream>()
        .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?;

        let source = ctx
            .create_media_stream_source(&stream)
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        let analyser = ctx
            .create_analyser()
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        // 128 点足够算 RMS，且每帧开销极小
        analyser.set_fft_size(128);
        source
            .connect_with_audio_node(&analyser)
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;

        // ⚠️ 麦克风**不接 destination**：一接就会自己听自己，形成正反馈啸叫
        Ok(Self {
            stream,
            analyser,
            energy_buf: vec![0.0; 128],
            recorder: None,
            ondata: None,
            segment: 0,
            tracks_released: false,
            _source: source,
        })
    }

    /// 读一帧能量（RMS），返回 0.0~1.0。
    ///
    /// 用**时间域**波形而不是频域：`getByteFrequencyData` 的刻度是 dB 映射，
    /// 拿它当阈值判据要额外做对数换算，反而更难标定。
    pub fn read_energy(&mut self) -> f32 {
        self.analyser
            .get_float_time_domain_data(&mut self.energy_buf);
        let sum: f32 = self.energy_buf.iter().map(|v| v * v).sum();
        (sum / self.energy_buf.len() as f32).sqrt()
    }

    /// 启动分片采集；每片的**真实字节**通过回调交给上行通道。
    ///
    /// `Blob.array_buffer()` 是异步的，所以走 `spawn_local`：切片到达后读成
    /// `Vec<u8>` 再回调。⚠️ 本期**只切分、不封装协议**——真正的 ASR 请求体
    /// 构造在 V2 的 gateway，这里交出裸字节。
    pub fn start_recorder(
        &mut self,
        on_slice: impl Fn(Vec<u8>) + 'static,
    ) -> Result<(), RuntimeError> {
        // 再解绑一次（幂等）：R10-1 的「先摘旧闭包再装新闭包」由**结构**保证，
        // 不依赖调用方记不记得在 start 之前调过 detach。
        self.detach_recorder();
        let options = MediaRecorderOptions::new();
        // 采集容器**收敛为一个固定来源**（AC-F0）：`api::voice::ASR_CONTAINER_MIME`。
        // 这里不再就地写字面量——就地写会与上行侧的断言各说各话，
        // 而「mime 写 webm、format 写 wav」正是本单要消灭的缺陷形态。
        options.set_mime_type(crate::api::voice::ASR_CONTAINER_MIME);
        let recorder =
            MediaRecorder::new_with_media_stream_and_media_recorder_options(&self.stream, &options)
                .map_err(|e| RuntimeError::RecorderStartFailed(js_err(e)))?;
        // ondataavailable 会被多次调用 ⇒ 闭包必须 FnMut，回调本体只能用 Rc 共享出去
        let on_slice = std::rc::Rc::new(on_slice);
        let cb = Closure::<dyn FnMut(web_sys::BlobEvent)>::new(move |ev: web_sys::BlobEvent| {
            let Some(blob) = ev.data() else {
                return;
            };
            // 空片（如 stop() 时补发的那一片）直接丢，省一次无意义的请求
            if blob.size() <= 0.0 {
                return;
            }
            let on_slice = std::rc::Rc::clone(&on_slice);
            wasm_bindgen_futures::spawn_local(async move {
                if let Ok(buf) = wasm_bindgen_futures::JsFuture::from(blob.array_buffer()).await {
                    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                    on_slice(bytes);
                }
            });
        });
        recorder.set_ondataavailable(Some(cb.as_ref().unchecked_ref()));

        recorder
            .start_with_time_slice(RECORDER_TIMESLICE_MS)
            .map_err(|e| RuntimeError::RecorderStartFailed(js_err(e)))?;
        self.recorder = Some(recorder);
        // 句柄由本结构持有（不 `forget`）：重启时先解绑再 drop，见 `ondata` 字段注释
        self.ondata = Some(cb);
        self.segment = self.segment.saturating_add(1);
        // 段号进日志：两段字节若交错，这里的段号会把它们区分开（R10-3 的观测手段）
        tracing::debug!(segment = self.segment, "采集器已启动（新段）");
        Ok(())
    }

    /// 当前段号（从 1 开始；0 表示还没启动过）
    pub fn segment(&self) -> u32 {
        self.segment
    }

    /// 显式停止采集（用户关麦 / 离开页面 / **vad_end 重启前**）。**L0 打断不走这里**（判据 P5）
    ///
    /// ⚠️ 这里**既不 take 也不解绑**：`MediaRecorder.stop()` 会补发一片尾片，
    /// 那片**属于正在结束的这一段**（R10-2 的裁定），必须照常走 `on_slice`
    /// 推上去 —— take 掉 recorder 会把它连同回调一起丢掉。
    ///
    /// 解绑与回收都在 [`Self::detach_recorder`] 里，由调用方在「尾片已推完」
    /// 之后显式调（`vad_end` 的完整顺序见 `mod.rs` 能量循环注释）。
    pub fn stop_recorder(&mut self) {
        if let Some(rec) = self.recorder.as_ref() {
            let _ = rec.stop();
            tracing::debug!(segment = self.segment, "采集器停止（等待尾片）");
        }
    }

    /// 解绑并回收旧闭包（R10-1）：**先 `set_ondataavailable(None)` 再 drop**。
    ///
    /// ⚠️ 上一版这里是空操作：`stop_recorder()` 已经 `self.recorder.take()`，
    /// 于是 `self.recorder.as_ref()` 恒 `None`，那句 `set_ondataavailable(None)`
    /// 永不执行 —— 注释在描述一个不存在的动作（验收 Should fix 1）。
    /// 现在 recorder 一直到本函数才被 take/drop，解绑与回收都真的发生。
    ///
    /// 幂等：没在采集时调用是 no-op。
    pub fn detach_recorder(&mut self) {
        if let Some(rec) = self.recorder.as_ref() {
            // 真解绑：旧闭包从 recorder 上摘掉，不会再把旧段字节递给 on_slice
            rec.set_ondataavailable(None);
        }
        let dropped_recorder = self.recorder.take().is_some();
        let dropped_cb = self.ondata.take().is_some();
        if dropped_recorder || dropped_cb {
            tracing::debug!(
                segment = self.segment,
                dropped_recorder,
                dropped_cb,
                "采集器旧 recorder / 闭包已解绑并回收"
            );
        }
    }

    /// 麦克风开关（五期 C8）：`true` = 收音，`false` = 静音。
    ///
    /// 走**轨道级** `MediaStreamTrack::set_enabled`，不重启 `MediaRecorder`、
    /// 不产生新段号、不动 `start_recorder` 的闭包 —— 关掉再打开不需要重连，
    /// 段号也不跳变。
    ///
    /// ⚠️ **已知边界（有意选择，不是缺陷）**：`enabled=false` 后
    /// `MediaRecorder` **仍会按 timeslice 吐分片**，只是分片里是静音数据
    /// （**不是零字节**，所以 `start_recorder` 里那条 `blob.size() <= 0.0`
    /// 过滤拦不住它）。服务端会收到静音段，但 VAD 判静音不会产出 final 转写。
    /// 换来的是「关了再开不用重连、不产生段号跳变」。
    ///
    /// 返回是否成功设到了至少一条音频轨（`false` = 流里没有音频轨，或全部
    /// `dyn_into` 失败 —— 此时开关在 UI 上必须显示失败，不许假装已静音）。
    ///
    /// 未真机验证：轨道级静音的实际生效时机与浏览器实现相关，本模块内所有
    /// 媒体调用都需真机联调确认。
    pub fn set_mic_enabled(&mut self, enabled: bool) -> bool {
        let tracks = self.stream.get_audio_tracks();
        let mut applied = 0usize;
        for i in 0..tracks.length() {
            // `js_sys::Array::get` 越界返回 `undefined` 而不是 `Option`，
            // 所以「取不到」表现为 `dyn_into` 失败 —— 两者合并成一条 continue。
            let Ok(track) = tracks.get(i).dyn_into::<MediaStreamTrack>() else {
                continue;
            };
            track.set_enabled(enabled);
            applied += 1;
        }
        if applied == 0 {
            tracing::warn!(enabled, "麦克风开关：流里没有可用音频轨");
        } else {
            tracing::debug!(enabled, applied, "麦克风开关已切换（轨道级，未重启采集器）");
        }
        applied > 0
    }

    /// 底层流（调试 / 后续接 AEC 时用）
    pub fn stream(&self) -> &MediaStream {
        &self.stream
    }

    /// 停掉流里的全部音频轨（释放麦克风占用与浏览器录音指示）。**幂等**：已释放过是 no-op。
    ///
    /// ⚠️ 调用时序（F1/F2）：`stop_recorder()` 会补发一片尾片（R10-2），那片属于
    /// 正在结束的那一段，必须等它经 `on_slice` 推完**之后**才调这里 —— 立刻停轨
    /// 会让轨道 `ended`，尾片可能被截断。收口顺序见 `mod.rs::release_mic_after_tail`。
    pub fn release_tracks(&mut self) {
        if self.tracks_released {
            return;
        }
        self.tracks_released = true;
        stop_stream_tracks(&self.stream);
        tracing::debug!(
            segment = self.segment,
            "麦克风轨道已 stop（释放浏览器录音指示）"
        );
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        // 兜底：任何路径丢弃 `MicCapture` 都释放轨道（此前没有 Drop ⇒ 挂断后指示灯常亮）
        self.release_tracks();
    }
}

// ─────────────────────────── 视觉采集（摄像头 / 共享屏幕） ───────────────────────────

/// 视觉采集句柄（摄像头或共享屏幕，一路；同时最多一路）。
///
/// 范式与 `MicCapture` 同构：显式 `release_tracks()` + `tracks_released` 幂等闸 +
/// `impl Drop` 兜底（Drop 走**同一个** `release_tracks`）。
/// 与麦克风不同：视觉**没有尾片要等**，释放必须立即（挂断同帧），
/// 不挂在 `release_mic_after_tail` 的 `RESTART_SETTLE_MS` 之后。
///
/// 全部浏览器 API 只在本文件（判据 P8：`capture.rs` 只放纯逻辑状态机）。
pub struct VisionCapture {
    stream: MediaStream,
    source: super::capture::CaptureSource,
    tracks_released: bool,
    /// 所有 video track 共用的 `ended` 回调持有者（不 forget：句柄丢弃即释放）
    onended: Option<Closure<dyn FnMut()>>,
}

impl VisionCapture {
    /// 开启摄像头（`getUserMedia({ video: true, audio: false })`）。
    ///
    /// ⚠️ 必须在**用户手势**（click）里调用：浏览器权限策略要求。
    /// `on_ended` 在浏览器侧挂起摄像头 / 拔出设备时触发（每条 video track 都挂）。
    pub async fn start_camera(on_ended: impl Fn() + 'static) -> Result<Self, RuntimeError> {
        let window = web_sys::window()
            .ok_or_else(|| RuntimeError::CameraUnavailable("无 window".to_string()))?;
        let devices = window
            .navigator()
            .media_devices()
            .map_err(|e| RuntimeError::CameraUnavailable(js_err(e)))?;
        let constraints = web_sys::MediaStreamConstraints::new();
        constraints.set_audio(&JsValue::from_bool(false));
        constraints.set_video(&JsValue::from_bool(true));
        let stream = wasm_bindgen_futures::JsFuture::from(
            devices
                .get_user_media_with_constraints(&constraints)
                .map_err(|e| RuntimeError::CameraUnavailable(js_err(e)))?,
        )
        .await
        .map_err(|e| RuntimeError::CameraUnavailable(js_err(e)))?
        .dyn_into::<MediaStream>()
        .map_err(|e| RuntimeError::CameraUnavailable(js_err(e)))?;
        Ok(Self::attach(
            stream,
            super::capture::CaptureSource::Camera,
            on_ended,
        ))
    }

    /// 开启屏幕共享（`getDisplayMedia({ video: true })`）。
    ///
    /// ⚠️ `getDisplayMedia` 必须在**用户手势**内直接调用（不能先 await 别的异步）。
    /// 用户点浏览器「停止共享」系统条时由 `track.onended` 通知。
    pub async fn start_screen(on_ended: impl Fn() + 'static) -> Result<Self, RuntimeError> {
        let window = web_sys::window()
            .ok_or_else(|| RuntimeError::ScreenUnavailable("无 window".to_string()))?;
        let devices = window
            .navigator()
            .media_devices()
            .map_err(|e| RuntimeError::ScreenUnavailable(js_err(e)))?;
        let constraints = DisplayMediaStreamConstraints::new();
        constraints.set_video(&JsValue::from_bool(true));
        let stream = wasm_bindgen_futures::JsFuture::from(
            devices
                .get_display_media_with_constraints(&constraints)
                .map_err(|e| RuntimeError::ScreenUnavailable(js_err(e)))?,
        )
        .await
        .map_err(|e| RuntimeError::ScreenUnavailable(js_err(e)))?
        .dyn_into::<MediaStream>()
        .map_err(|e| RuntimeError::ScreenUnavailable(js_err(e)))?;
        Ok(Self::attach(
            stream,
            super::capture::CaptureSource::Screen,
            on_ended,
        ))
    }

    /// 拿到流后给每条 video track 挂 `ended` 回调（浏览器停止共享 / 设备拔出）。
    fn attach(
        stream: MediaStream,
        source: super::capture::CaptureSource,
        on_ended: impl Fn() + 'static,
    ) -> Self {
        let cb: Closure<dyn FnMut()> = Closure::new(on_ended);
        let tracks = stream.get_video_tracks();
        for i in 0..tracks.length() {
            if let Ok(track) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
                track.set_onended(Some(cb.as_ref().unchecked_ref()));
            }
        }
        Self {
            stream,
            source,
            tracks_released: false,
            onended: Some(cb),
        }
    }

    /// 采集中的流（抽帧器挂 `<video srcObject>` 用）
    pub fn stream(&self) -> &MediaStream {
        &self.stream
    }

    /// 停掉流里的全部 video track（释放摄像头 / 共享屏幕占用）。**幂等**：已释放过是 no-op。
    ///
    /// 先摘 `onended` 回调再 stop —— 否则 stop 触发的 `ended` 事件会回调状态机，
    /// 走一遍多余的收尾（虽然幂等，但会把「主动关闭」和「浏览器侧结束」混在一起）。
    pub fn release_tracks(&mut self) {
        if self.tracks_released {
            return;
        }
        self.tracks_released = true;
        let tracks = self.stream.get_video_tracks();
        for i in 0..tracks.length() {
            if let Ok(track) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
                track.set_onended(None);
            }
        }
        self.onended = None;
        stop_video_tracks(&self.stream);
        tracing::debug!(
            source = self.source.label(),
            "视觉轨道已 stop（摄像头 / 共享屏幕已断开）"
        );
    }
}

impl Drop for VisionCapture {
    fn drop(&mut self) {
        // 兜底：任何路径丢弃 `VisionCapture` 都释放轨道（与 MicCapture 同构）
        self.release_tracks();
    }
}

// ─────────────────────────── 视觉抽帧（canvas 640×360 → JPEG q0.5） ───────────────────────────

/// 抽帧输出尺寸：640×360 降采样（v2.1 §6 一级压缩）
pub const VISION_FRAME_WIDTH: u32 = 640;
/// 抽帧输出尺寸：640×360 降采样（v2.1 §6 一级压缩）
pub const VISION_FRAME_HEIGHT: u32 = 360;
/// JPEG 编码质量（`toBlob('image/jpeg', 0.5)` 的 0.5）
pub const VISION_JPEG_QUALITY: f64 = 0.5;

/// 视觉抽帧器的浏览器落点：**摄像头与屏幕同一路** —— 一个隐藏 `<video>` 挂
/// `VisionCapture` 的 stream，一个 640×360 的 `<canvas>` 把当前帧重画再压 JPEG。
///
/// 节拍（什么时候抽、抽完上不上行）是纯逻辑 [`super::vision::FrameScheduler`] 的事；
/// 本结构只回答「**现在抽一帧**」这一件事：返回 JPEG 字节（或 `None` = 视频还没出帧）。
///
/// 全部浏览器 API（`<video>` / `<canvas>` / `toBlob` / `ArrayBuffer`）只在本文件；
/// 浏览器 API 只在此文件（判据 P8）。
pub struct VisionFramePump {
    video: HtmlVideoElement,
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    source: super::capture::CaptureSource,
    /// 上一拍还在跑（toBlob + array_buffer 未回）→ 本拍跳过，不叠抽帧
    in_flight: std::cell::Cell<bool>,
}

/// 抽帧在飞闸门的 RAII 复位（任何出口都把 `in_flight` 放回 false）
struct InFlightReset<'a>(&'a std::cell::Cell<bool>);
impl Drop for InFlightReset<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl VisionFramePump {
    /// 在流上搭抽帧器（必须在拿到 stream 之后、同一处调用）。
    ///
    /// `<video>` 不进 DOM：设 `muted + autoplay + playsinline`，`srcObject = stream`
    /// 后 `play()`（结果忽略 —— 自动播放策略对 muted video 放行；失败时后续
    /// `grab_jpeg` 会因 `ready_state < 2` 返回 `None`，不会抛错）。
    pub fn attach(
        stream: &MediaStream,
        source: super::capture::CaptureSource,
    ) -> Result<Self, RuntimeError> {
        let window = web_sys::window()
            .ok_or_else(|| RuntimeError::FramePumpFailed("无 window".to_string()))?;
        let document = window
            .document()
            .ok_or_else(|| RuntimeError::FramePumpFailed("无 document".to_string()))?;

        let video = document
            .create_element("video")
            .map_err(|e| {
                RuntimeError::FramePumpFailed(format!("createElement(video): {}", js_err(e)))
            })?
            .dyn_into::<HtmlVideoElement>()
            .map_err(|e| RuntimeError::FramePumpFailed(format!("video 类型不符: {}", js_err(e))))?;
        video.set_autoplay(true);
        video.set_muted(true);
        {
            // 父类方法走 AsRef（web-sys 的 extends 会生成 AsRef<Element>）
            let el: &web_sys::Element = video.as_ref();
            let _ = el.set_attribute("playsinline", "");
            let _ = el.set_attribute("style", "display:none");
        }
        let media: &web_sys::HtmlMediaElement = video.as_ref();
        media.set_src_object(Some(stream));
        let _ = media.play();

        let canvas = document
            .create_element("canvas")
            .map_err(|e| {
                RuntimeError::FramePumpFailed(format!("createElement(canvas): {}", js_err(e)))
            })?
            .dyn_into::<HtmlCanvasElement>()
            .map_err(|e| {
                RuntimeError::FramePumpFailed(format!("canvas 类型不符: {}", js_err(e)))
            })?;
        canvas.set_width(VISION_FRAME_WIDTH);
        canvas.set_height(VISION_FRAME_HEIGHT);
        let ctx = canvas
            .get_context("2d")
            .map_err(|e| RuntimeError::FramePumpFailed(format!("getContext(2d): {}", js_err(e))))?
            .ok_or_else(|| RuntimeError::FramePumpFailed("2d 上下文为空".to_string()))?
            .dyn_into::<CanvasRenderingContext2d>()
            .map_err(|e| {
                RuntimeError::FramePumpFailed(format!("2d 上下文类型不符: {}", js_err(e)))
            })?;

        Ok(Self {
            video,
            canvas,
            ctx,
            source,
            in_flight: std::cell::Cell::new(false),
        })
    }

    /// 这路抽帧器对应的采集源（摄像头 / 屏幕）
    pub fn source(&self) -> super::capture::CaptureSource {
        self.source
    }

    /// 抽一帧：把 `<video>` 当前画面画进 640×360 的 canvas → `toBlob('image/jpeg', 0.5)`
    /// → `ArrayBuffer` → 字节。`Ok(None)` = 视频还没出帧（`ready_state < 2` /
    /// `videoWidth == 0`）或上一拍还在飞（不叠抽）。
    pub async fn grab_jpeg(&self) -> Result<Option<Vec<u8>>, RuntimeError> {
        if self.in_flight.replace(true) {
            return Ok(None);
        }
        let _reset = InFlightReset(&self.in_flight);

        let media: &web_sys::HtmlMediaElement = self.video.as_ref();
        if media.ready_state() < 2 || self.video.video_width() == 0 {
            return Ok(None);
        }
        CanvasRenderingContext2d::draw_image_with_html_video_element_and_dw_and_dh(
            &self.ctx,
            &self.video,
            0.0,
            0.0,
            VISION_FRAME_WIDTH as f64,
            VISION_FRAME_HEIGHT as f64,
        )
        .map_err(|e| RuntimeError::FrameGrabFailed(format!("drawImage: {}", js_err(e))))?;

        let blob = self.to_blob_jpeg().await?;
        let buf = wasm_bindgen_futures::JsFuture::from(blob.array_buffer())
            .await
            .map_err(|e| RuntimeError::FrameGrabFailed(format!("array_buffer: {}", js_err(e))))?;
        Ok(Some(js_sys::Uint8Array::new(&buf).to_vec()))
    }

    /// `canvas.toBlob(cb, 'image/jpeg', 0.5)` 包成 Promise。
    ///
    /// 第三参按 WebIDL 是**数字**（`unrestricted double` quality），不是
    /// `{ quality }` 选项对象 —— 传对象会被静默忽略，编码回落到浏览器默认
    /// 质量 0.92（帧体积约 3 倍）。故这里直传 `JsValue::from_f64(...)`。
    ///
    /// `toBlob` 失败时浏览器回调 `cb(null)` —— 我们 `resolve(null)`，由调用方
    /// 判 `is_instance_of::<Blob>()` 转成错误（不静默当空帧上行）。
    async fn to_blob_jpeg(&self) -> Result<web_sys::Blob, RuntimeError> {
        let canvas = self.canvas.clone();
        let promise = js_sys::Promise::new(&mut |resolve, _reject| {
            let cb = wasm_bindgen::closure::Closure::once_into_js(move |blob: JsValue| {
                let _ = resolve.call1(&JsValue::NULL, &blob);
            });
            // 第三参是数字 quality（不是 { quality } 对象）：传对象会被忽略。
            let _ = canvas.to_blob_with_type_and_encoder_options(
                cb.unchecked_ref::<js_sys::Function>(),
                "image/jpeg",
                &JsValue::from_f64(VISION_JPEG_QUALITY),
            );
        });
        let value = wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(|e| RuntimeError::FrameGrabFailed(format!("toBlob: {}", js_err(e))))?;
        if !value.is_instance_of::<web_sys::Blob>() {
            return Err(RuntimeError::FrameGrabFailed(
                "toBlob 返回 null（JPEG 编码失败）".to_string(),
            ));
        }
        Ok(value.unchecked_into::<web_sys::Blob>())
    }
}

// ─────────────────────────── 语音消息整段录制 ───────────────────────────

/// 单段语音消息录制器（聊天输入区「语音消息」按钮用）。
///
/// 与 [`MicCapture`] 的分片上行不同：这里录的是**一整条语音消息**——不按
/// timeslice 切分，`stop()` 后把 `ondataavailable` 收到的块拼成完整
/// WebM/Opus（[`crate::api::voice::ASR_CONTAINER_MIME`]）字节，由调用方经普通
/// 附件上传接口上传并放进待发送列表（等用户点发送，不直接发消息）。
///
/// ⚠️ `start()` 必须在用户手势调用栈里发起（浏览器麦克风授权要求）。
pub struct ClipRecorder {
    stream: MediaStream,
    recorder: MediaRecorder,
    chunks: std::rc::Rc<std::cell::RefCell<Vec<web_sys::Blob>>>,
    /// `ondataavailable` 闭包句柄：结构持有（不 `forget`），Drop 时先解绑再回收
    _ondata: Option<wasm_bindgen::closure::Closure<dyn FnMut(web_sys::BlobEvent)>>,
    /// `stop` 事件闭包句柄（等尾块齐了才交付字节）
    _onstop: Option<wasm_bindgen::closure::Closure<dyn FnMut()>>,
}

impl ClipRecorder {
    /// 申请麦克风并启动整段录制
    pub async fn start() -> Result<Self, RuntimeError> {
        let window = web_sys::window()
            .ok_or_else(|| RuntimeError::MicrophoneUnavailable("无 window".to_string()))?;
        let devices = window
            .navigator()
            .media_devices()
            .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?;
        let constraints = web_sys::MediaStreamConstraints::new();
        constraints.set_audio(&JsValue::from_bool(true));
        // 语音消息只收音，显式关视频避免顺带申请摄像头权限
        constraints.set_video(&JsValue::from_bool(false));
        let stream = wasm_bindgen_futures::JsFuture::from(
            devices
                .get_user_media_with_constraints(&constraints)
                .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?,
        )
        .await
        .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?
        .dyn_into::<MediaStream>()
        .map_err(|e| RuntimeError::MicrophoneUnavailable(js_err(e)))?;

        let options = MediaRecorderOptions::new();
        // 与分片上行同一事实源（audio/webm;codecs=opus）：不能靠文件名后缀推断，
        // `.webm` 在 common::mime 里默认是 video/webm，会被后端归成视频附件
        options.set_mime_type(crate::api::voice::ASR_CONTAINER_MIME);
        let recorder = match MediaRecorder::new_with_media_stream_and_media_recorder_options(
            &stream, &options,
        ) {
            Ok(r) => r,
            Err(e) => {
                stop_stream_tracks(&stream);
                return Err(RuntimeError::RecorderStartFailed(js_err(e)));
            }
        };

        let chunks: std::rc::Rc<std::cell::RefCell<Vec<web_sys::Blob>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let chunks_cb = std::rc::Rc::clone(&chunks);
        let ondata = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::BlobEvent)>::new(
            move |ev: web_sys::BlobEvent| {
                // 空块（stop 时可能补发的空片）直接丢
                if let Some(blob) = ev.data()
                    && blob.size() > 0.0
                {
                    chunks_cb.borrow_mut().push(blob);
                }
            },
        );
        recorder.set_ondataavailable(Some(ondata.as_ref().unchecked_ref()));
        if let Err(e) = recorder.start() {
            recorder.set_ondataavailable(None);
            stop_stream_tracks(&stream);
            return Err(RuntimeError::RecorderStartFailed(js_err(e)));
        }
        Ok(Self {
            stream,
            recorder,
            chunks,
            _ondata: Some(ondata),
            _onstop: None,
        })
    }

    /// 结束录音并取回完整音频字节（WebM/Opus）。
    ///
    /// 必须等 `stop` 事件而不是 `stop()` 返回即读：`MediaRecorder` 在停止时才
    /// 补发最后一块 `dataavailable`，提前读会截断尾段。
    pub async fn stop_and_collect(mut self) -> Result<Vec<u8>, RuntimeError> {
        let (tx, rx) = futures_channel::oneshot::channel::<()>();
        let tx = std::cell::RefCell::new(Some(tx));
        let onstop = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(());
            }
        });
        self.recorder
            .set_onstop(Some(onstop.as_ref().unchecked_ref()));
        self._onstop = Some(onstop);
        if let Err(e) = self.recorder.stop() {
            return Err(RuntimeError::RecorderStopFailed(js_err(e)));
        }
        // 等尾块到达；发送端被丢（理论上不会）按无尾块继续，把已收块交出去
        let _ = rx.await;
        let chunks: Vec<web_sys::Blob> = self.chunks.borrow().clone();
        let mut bytes = Vec::new();
        for blob in chunks {
            let buf = wasm_bindgen_futures::JsFuture::from(blob.array_buffer())
                .await
                .map_err(|e| RuntimeError::ClipCollectFailed(js_err(e)))?;
            bytes.extend_from_slice(&js_sys::Uint8Array::new(&buf).to_vec());
        }
        Ok(bytes)
    }
}

impl Drop for ClipRecorder {
    fn drop(&mut self) {
        // 先摘回调再停：Drop 路径（卸载 / 取消）不应再往 chunks 写数据
        self.recorder.set_ondataavailable(None);
        self.recorder.set_onstop(None);
        let _ = self.recorder.stop();
        stop_stream_tracks(&self.stream);
    }
}

/// 停掉流里的音频轨（立即释放麦克风占用与浏览器录音指示）
fn stop_stream_tracks(stream: &MediaStream) {
    let tracks = stream.get_audio_tracks();
    for i in 0..tracks.length() {
        if let Ok(track) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

/// 停掉流里的视频轨（立即释放摄像头 / 屏幕共享）
fn stop_video_tracks(stream: &MediaStream) {
    let tracks = stream.get_video_tracks();
    for i in 0..tracks.length() {
        if let Ok(track) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    /// A14：播放器必须**按 AudioContext 时钟顺序排程**（`start_with_when(start_at)`，
    /// `start_at = next_start_at.max(now)`，`next_start_at = start_at + buffer.duration()`），
    /// 不得回退成「解码完就在当前时刻立刻 start()」（多块同句会同时出声）。
    /// A14：`clear()` 必须停掉**全部**已排程源（`self.scheduled.drain(..)`），
    /// 不得只停某一块（旧实现只 stop `current`，已排程未到点的源到点仍会出声）。
    /// A15：`is_idle` / 在播态必须以 `onended` 维护的 `live` 计数为准，
    /// 不得只看「队列剩 0」（最后一块出队后仍在响）。
    #[test]
    fn a14_a15_player_schedules_in_order_and_tracks_real_ended() {
        let prod = include_str!("runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            prod.contains("source.start_with_when(start_at)"),
            "多块必须按 when 顺序排程（不叠音）"
        );
        assert!(
            prod.contains("let start_at = self.next_start_at.max(now);"),
            "起播点 = 上一块结束点与当前时钟的较大者"
        );
        assert!(
            prod.contains("self.next_start_at = start_at + decoded.buffer.duration();"),
            "排程游标必须推进到本块结束时刻"
        );
        assert!(
            prod.contains("for source in self.scheduled.drain(..)"),
            "clear() 必须停掉全部已排程源（含已排程未到点的）"
        );
        assert!(
            prod.contains("set_onended(")
                && prod.contains("live.set(live.get().saturating_sub(1))"),
            "在播计数必须由每块 source 的 onended 维护"
        );
        assert!(
            prod.contains("self.queue.is_empty() && self.live.get() == 0"),
            "is_idle 必须以真实在播计数为准，而非仅队列长度"
        );
        assert!(
            prod.contains("!self.queue.is_empty() || self.live.get() > 0"),
            "is_playing 必须以真实在播计数为准（最后一块出队后仍在响）"
        );
    }

    /// F1：`MicCapture` 必须有停轨出口 —— `impl Drop` 兜底 + 显式 `release_tracks()`，
    /// 内部复用既有 `stop_stream_tracks(&self.stream)`，并有 `tracks_released` 幂等闸。
    /// 断的是「挂断后麦克风轨道真的被 stop」的结构前提（此前结构体连 Drop 都没有）。
    #[test]
    fn f1_mic_capture_releases_tracks_via_drop_and_release() {
        let prod = include_str!("runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            prod.contains("impl Drop for MicCapture"),
            "MicCapture 必须有 impl Drop 兜底释放麦克风轨道"
        );
        let drop_at = prod.find("impl Drop for MicCapture").expect("上面已断言");
        let drop_block = prod
            .get(drop_at..(drop_at + 300).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            drop_block.contains("self.release_tracks()"),
            "Drop 必须走 release_tracks()（同一份停轨实现 + 幂等闸）"
        );
        assert!(
            prod.contains("pub fn release_tracks(&mut self)"),
            "MicCapture 必须有显式停轨出口 release_tracks()"
        );
        let rel_at = prod
            .find("pub fn release_tracks(&mut self)")
            .expect("上面已断言");
        let rel_block = prod
            .get(rel_at..(rel_at + 500).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            rel_block.contains("stop_stream_tracks(&self.stream)"),
            "release_tracks 必须复用既有 stop_stream_tracks(&self.stream)（不另写一份停轨遍历）"
        );
        assert!(
            rel_block.contains("self.tracks_released") && rel_block.contains("return"),
            "release_tracks 必须有 tracks_released 幂等闸（重复调用不 panic）"
        );
        assert!(
            prod.contains("tracks_released: false"),
            "start() 构造的 MicCapture 必须把 tracks_released 初始化为 false"
        );
    }
}

#[cfg(test)]
mod tests_vision {
    use super::VISION_JPEG_QUALITY;

    /// 视觉采集句柄（VisionCapture）必须与 MicCapture 同构：
    /// 显式 release_tracks() + `tracks_released` 幂等闸 + `impl Drop` 走同一个 release 函数。
    /// 另断言：先摘 onended 回调再停轨（避免 stop 触发的 ended 回调把主动关闭和系统结束混起来）。
    #[test]
    fn v2_vision_capture_releases_video_tracks_via_drop_and_release() {
        let prod = include_str!("runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let vc_at = prod
            .find("pub struct VisionCapture")
            .expect("必须有 VisionCapture 结构体（视觉采集句柄）");
        let vc = prod.get(vc_at..).expect("切片必有效");

        // Drop 走同一个 release 函数
        let drop_at = vc
            .find("impl Drop for VisionCapture")
            .expect("VisionCapture 必须有 impl Drop 兜底释放视频轨道");
        let drop_block = vc.get(drop_at..(drop_at + 300).min(vc.len())).unwrap_or(vc);
        assert!(
            drop_block.contains("self.release_tracks()"),
            "Drop 必须走 release_tracks()（同一份停轨实现 + 幂等闸）"
        );

        // release_tracks：幂等闸 + 先摘回调再 stop
        let rel_at = vc
            .find("pub fn release_tracks(&mut self)")
            .expect("VisionCapture 必须有显式停轨出口 release_tracks()");
        let rel_block = vc.get(rel_at..(rel_at + 900).min(vc.len())).unwrap_or(vc);
        assert!(
            rel_block.contains("self.tracks_released") && rel_block.contains("return"),
            "release_tracks 必须有 tracks_released 幂等闸（重复调用不 panic、不重复 stop）"
        );
        assert!(
            rel_block.contains("stop_video_tracks(&self.stream)"),
            "release_tracks 必须停掉全部 video track（stop_video_tracks）"
        );
        let unhook_at = rel_block
            .find("set_onended(None)")
            .expect("release_tracks 必须先摘 onended 回调");
        let stop_at = rel_block
            .find("stop_video_tracks(&self.stream)")
            .expect("上面已断言");
        assert!(
            unhook_at < stop_at,
            "必须先摘 onended 回调再 stop（否则 stop 触发的 ended 会回调状态机）"
        );
        assert!(
            vc.contains("tracks_released: false"),
            "attach() 构造的 VisionCapture 必须把 tracks_released 初始化为 false"
        );

        // 浏览器 API 落点只在 runtime.rs：getUserMedia(video) / getDisplayMedia
        let cam_at = vc
            .find("pub async fn start_camera")
            .expect("必须有 start_camera（getUserMedia video）");
        let cam_block = vc.get(cam_at..(cam_at + 1400).min(vc.len())).unwrap_or(vc);
        assert!(
            cam_block.contains("set_audio(&JsValue::from_bool(false))")
                && cam_block.contains("set_video(&JsValue::from_bool(true))"),
            "start_camera 必须 getUserMedia({{video:true, audio:false}})"
        );
        assert!(
            vc.contains("get_display_media_with_constraints"),
            "start_screen 必须走 getDisplayMedia（共享屏幕）"
        );
        assert!(
            vc.contains("get_video_tracks()"),
            "必须遍历 video tracks 挂 onended / 停轨"
        );
        assert!(
            vc.contains("track.set_onended(Some("),
            "video track 必须挂 onended 回调（浏览器停止共享 / 设备拔出 → 状态机）"
        );
    }

    /// JPEG 质量必须真的生效：`HTMLCanvasElement.toBlob(cb, type, quality)` 的
    /// 第三参按 WebIDL 是**数字**（unrestricted double），传 `{ quality }`
    /// 选项对象会被静默忽略 → 编码回落浏览器默认 0.92（帧体积约 3 倍）。
    /// 曾把对象拼装写进来，被验收探针实测证伪（q0.5 34.3KB vs 对象/省略 98.6KB），
    /// 这条文字断言锁住「第三参是 `f64`」防止再写回对象。
    #[test]
    fn v22_vision_to_blob_passes_numeric_quality_not_options_object() {
        // 质量常量就是 0.5（验收标准 1：toBlob('image/jpeg', 0.5)）
        assert_eq!(VISION_JPEG_QUALITY, 0.5, "JPEG 质量必须为 0.5");

        let prod = include_str!("runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let at = prod
            .find("async fn to_blob_jpeg")
            .expect("必须有 to_blob_jpeg（canvas → JPEG Blob）");
        let rest = prod.get(at..).expect("at 必在字符边界（ASCII 字面量命中）");
        let want = rest.len().min(1400);
        // 中文 3 字节/字：窗口末尾回退到最近的字符边界，别切在字中间
        let end = (0..=want)
            .rev()
            .find(|&i| rest.is_char_boundary(i))
            .unwrap_or(0);
        let block = &rest[..end];

        assert!(
            block.contains("to_blob_with_type_and_encoder_options("),
            "必须走 to_blob_with_type_and_encoder_options 传 JPEG 质量"
        );
        assert!(block.contains("\"image/jpeg\""), "MIME 必须是 image/jpeg");
        assert!(
            block.contains("&JsValue::from_f64(VISION_JPEG_QUALITY)"),
            "第三参必须是数字 quality（JsValue::from_f64），WebIDL 上对象会被忽略"
        );

        // 反例锁：不得再把质量塞进 { quality } 选项对象
        assert!(
            !block.contains("js_sys::Object::new()"),
            "不得用 js_sys::Object 拼选项对象（toBlob 第三参不是字典）"
        );
        assert!(
            !block.contains("\"quality\""),
            "不得写 Reflect::set(..., \"quality\", ...) 这种对象拼装"
        );
        assert!(
            !block.contains("Reflect::set("),
            "to_blob_jpeg 内不得出现 Reflect::set（质量参数不是对象字段）"
        );
        assert!(
            !block.contains("options_value"),
            "不得再出现 options 拼装变量"
        );

        // 顺序：type 与 quality 都必须在调用实参里、quality 紧随其后
        let call_at = block
            .find("to_blob_with_type_and_encoder_options(")
            .expect("上面已断言");
        let call = block.get(call_at..).unwrap_or(block);
        let type_pos = call.find("\"image/jpeg\"").expect("上面已断言");
        let quality_pos = call
            .find("&JsValue::from_f64(VISION_JPEG_QUALITY)")
            .expect("上面已断言");
        assert!(
            type_pos < quality_pos,
            "实参顺序必须是 (cb, \"image/jpeg\", from_f64(quality))"
        );
    }
}
