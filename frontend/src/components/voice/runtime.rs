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
    AnalyserNode, AudioBuffer, AudioBufferSourceNode, AudioContext, GainNode, MediaRecorder,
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
pub struct Player {
    ctx: AudioContext,
    queue: PlayQueue,
    /// 正在发声的 source。打断时就是它被 `stop()`
    current: Option<AudioBufferSourceNode>,
    /// 输出增益节点（五期 C8 声音开关）：`source → gain → destination`。
    ///
    /// ⚠️ 这里是**唯一**能让下行「本地无声但播放继续」的落点：把 gain 设 0.0
    /// 而不是 `clear()`，队列与正在播的 source 全部保留 —— 关声不丢块、不打断。
    gain: GainNode,
    /// 当前是否静音（与 `gain` 的实际取值同源，不另存第二份真值）
    muted: bool,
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
        // gain 现在就建好并接上 destination：这样 `play_next` 只需 source→gain，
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
            current: None,
            gain,
            muted: false,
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

    /// 声音开关：`true` = 静音，`false` = 正常出声。
    ///
    /// **只改 gain，不碰队列与 current** —— 这就是 AC4「下行不中断、不丢块」
    /// 的实现口径：静音期间 `queued()` 与播放计数必须连续。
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

    /// 队列里还剩几块（不含正在播的那块——它在 `current` 里）
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// 空闲判定：队列空且没有正在播的 source
    pub fn is_idle(&self) -> bool {
        self.queue.is_empty() && self.current.is_none()
    }

    /// 播放队首一块（`decodeAudioData` 是异步的，因此这里是 async）。
    ///
    /// ⚠️ **打断路径绝不走这里**：打断不 await 解码、不等播放——那是
    /// [`Player::clear`]，同步一步到位的 `stop()`（红线 1 的零延迟）。
    pub async fn play_next(&mut self) -> Result<bool, RuntimeError> {
        let Some(chunk) = self.queue.next() else {
            return Ok(false);
        };
        let array = js_sys::Uint8Array::from(chunk.bytes.as_slice());
        let buffer = wasm_bindgen_futures::JsFuture::from(
            self.ctx
                .decode_audio_data(&array.buffer())
                .map_err(|e| RuntimeError::DecodeFailed(js_err(e)))?,
        )
        .await
        .map_err(|e| RuntimeError::DecodeFailed(js_err(e)))?
        .dyn_into::<AudioBuffer>()
        .map_err(|e| RuntimeError::DecodeFailed(js_err(e)))?;

        let source = self
            .ctx
            .create_buffer_source()
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        source.set_buffer(Some(&buffer));
        // 接 gain 而不是直接接 destination（五期 C8 声音开关的唯一接线点）。
        // gain 本身已常驻接在 destination 上（见 `Player::new`），所以这一行
        // 既不重建图也不改任何状态：改一次静态接线，换来运行时可静音。
        source
            .connect_with_audio_node(&self.gain)
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        // AudioScheduledSourceNode::start 由 AudioBufferSourceNode 转发
        source
            .start()
            .map_err(|e| RuntimeError::GraphBuildFailed(js_err(e)))?;
        self.current = Some(source);
        Ok(true)
    }

    /// **L0 打断**：立刻停 + 清空队列，**无淡出**。
    ///
    /// `stop()` 是同步的、没有过渡 —— 正是设计文档 §5「不留尾音」要的效果。
    /// 若这里改成渐弱（`gain.linear_ramp_to_value_at_time`），人耳仍会听到
    /// 「还在说」，打断就不再像打断。
    ///
    /// 返回被丢弃的排队块数（不含正在播的那块），供上报。
    pub fn clear(&mut self) -> usize {
        if let Some(source) = self.current.take() {
            // 已停止的 source 再 stop 会抛 InvalidStateError；这里丢弃错误是**有意的**：
            // 打断的语义是「确保静音」，本来就可能重复触发。
            #[allow(deprecated)] // web-sys 把 stop 标 deprecated（建议 AudioScheduledSourceNode），
            // 但打断要的就是「同步一步停」，不引转换层
            let _ = source.stop();
        }
        self.queue.clear()
    }

    /// 底层 AudioContext（需要采样率等参数时用）
    pub fn context(&self) -> &AudioContext {
        &self.ctx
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
