//! 语音两条网络通道：**TTS 下行流解析** + **ASR 上行请求构造**。
//!
//! # 为什么解析与订阅分家
//!
//! 本文件**一行浏览器 API 都不碰**：帧解析、容器断言、请求体构造全是纯函数，
//! 于是 `cargo test`（host target）能真跑断言，而真正的 `EventSource` 接线留在
//! [`crate::components::voice::runtime`]。判据（AC-F1 / AC-F3）要的是「用注入的
//! 帧序列断言形状对不对」，不是「连上真端点」——后者无法在门禁里复现。
//!
//! # 后端语音端点：契约已定稿，实现由 B1 单并行落地
//!
//! 实勘 `src/handlers/` 目前只有 a2a / finance / health / hr / organization / project /
//! system / user —— **代码里还没有 voice 模块**。但两条路由的**契约已定稿**
//! （2026-12-12，见下「AC-F3」节），B1 单正在实现同一份口径。
//!
//! ⇒ 措辞分清楚：**契约已定，实现未合并**。不要把「端点还没上线」写成「形状还没定」，
//! 那会让下一个人以为可以随便改报文。
//!
//! 两条语音路由字符串**集中收在常量里**（`TTS_STREAM_PATH` / `ASR_UPLOAD_PATH`），
//! 不散落在调用点：端点落地时只改这两处。同时流地址允许上游注入
//! （`VoiceStreamEndpoint`），解析层只管「拿到一帧 data 怎么办」——端点落地时
//! 前端不需要改解析逻辑。
//!
//! # AC-F0：采集侧容器固定 + 魔数断言（2026-12-12 二次裁定后的口径）
//!
//! 先记一条**已作废的旧口径**，避免后人再按它动手：本单早期版本曾要求「改
//! `src/pkg/adapter/audio.rs` 的 `ASR_AUDIO_MIME` / `ASR_AUDIO_FORMAT`，并在编码
//! 入口收敛固定容器」。该要求在 2026-12-12 二次裁定中**整体作废** —— 落点写错了，
//! `src/` 那半边移入后端单（AC-B9）。**本文件是采集侧，不是收敛层**：不要在这里
//! 重建「入口收敛固定容器」那套架构，也不要据此再建转码层。
//!
//! ## 依据（单变量探针：只换字节、不换声明）
//!
//! 同端点、同报文、同声明（`parameters.format="wav"` + `data:audio/wav;base64,…`）：
//! mp3 字节（ID3，63,451 B）→ 200；WebM/Opus 字节（EBML `1a45dfa39f428681`，19,953 B）
//! → 200，body **逐字节同长 3,421 B**、转写**逐字相同**（2026-12-11 实测，
//! 见知识节点 `kn_01a266b3ade67a9288329ba3b7e04955`）。
//! ⇒ **声明不参与解码决策，下游按字节魔数嗅探。**
//!
//! 由此得出一条本文件的纪律：**不拦 mime 值本身**。拦「mime 必须等于 audio/wav」
//! 会拦下已证明能直通的合法 WebM —— 那是把已测通的路径重新堵死。
//!
//! 措辞收一格，别写更强：WebM/Opus **容器族**已实测直通（ffmpeg 转码样本）；
//! `MediaRecorder` **原生**字节尚未单独跑过 —— 同族同魔数，风险已由「阻塞」降为
//! 「联调一行日志即可闭合」，**不是「已完全验掉」**。
//!
//! ## 本文件做的事（三条，全在采集侧）
//!
//! 1. **采集容器固定** 为 `ASR_CONTAINER_MIME`（WebM/Opus，浏览器稳定可得的语音容器），
//!    声明与字节同源：`parameters.format` 由 `ASR_FORMAT` 从 mime 子类型唯一派生，
//!    不独立配置（两处独立写死必然漂移）。
//! 2. **上行前魔数嗅探断言**：用 `AsrUpload::new` 构造上传单元，必须通过
//!    `sniff_container` 的魔数校验（EBML / RIFF / OggS / MP3 同步头）才能构造成功。
//!    **字节形态与自己的声明不一致**时报 `VoiceNetError::ContainerMismatch`
//!    （含 declared / looked_like / 字节数三个字段），拒绝上行。
//! 3. **空片单独归因** 为 `VoiceNetError::EmptyAudio`，不混进「错配」——
//!    `MediaRecorder` 停止时会补发一片空的，混在一起会把真信号淹掉。
//!
//! ⚠️ 第 2 条检的是「**声明 vs 字节不一致**」，不是「WAV 不合法」。WAV 本身完全合法，
//! 它只是不能被声明成 webm；它在这里是「一个与声明不符的字节形态」的样本，
//! 不是被禁用的格式。
//!
//! 第 2 条真正的价值不是防「我们自己写错 mime」，而是防 **`MediaRecorder` 静默回退**：
//! `set_mime_type("audio/webm;codecs=opus")` 在 Safari 等不支持该组合的浏览器上
//! 不保证生效，可能悄悄改产 MP4/AAC 而声明仍写着 webm。这个偏差**只有采集侧能在
//! 请求发出前发现** —— 服务端拿到字节时它已成既定事实，故后端只留痕不拦截
//! （观测权判据：谁能在错误发生前发现它，谁就该拦）。
//!
//! ⚠️ **上游待改项（真实），但不能据此推出「未实测」**：后端常量仍是 `wav`
//! （`src/pkg/adapter/audio.rs`，属后端单，本单边界外：停手条件「需要动后端 `src/` → 停」）。
//! 前端把容器收成 `webm` 之后，两侧声明会**更明显地表里不一**
//! —— 这是事实；本文件只保证**前端不会把容器搞错**，并让这个错配在构造期可见。
//!
//! **但「声明 wav、字节 webm」这一格不是「未实测」**（2026-12-11 单变量探针，
//! 同端点、同报文、同声明 `parameters.format="wav"`，只换字节）：
//! mp3（ID3，63,451 B）与 WebM/Opus（EBML，19,953 B）**都返 200**，body 逐字节同长 3,421 B、
//! 转写逐字相同 ⇒ 声明**不参与**解码决策，下游按字节魔数嗅探
//! （证据节点 `kn_01a266b3ade67a9288329ba3b7e04955`）。
//! 真正仍「未单独跑」的只有两处，**别混为一谈**：
//! ① `MediaRecorder` **原生**字节（同族同魔数，联调一行日志即可闭合）
//! ② **真端点上行（2026-12-13 已解除阻塞）**：服务端 `/api/v1/voice/asr` 已落地并注册路由
//!    （`src/handlers/voice/asr.rs` + `router.rs` 的 `/voice` nest），本侧采集的 WebM/Opus 字节
//!    在服务端按魔数嗅探、声明不参与解码。仍只能说「结构性阻塞已解除」，**不等于**
//!    「MediaRecorder 原生字节已在真端点跑通」——那一条仍是待验格（同族同魔数）。
//! 只写「未实测」三个字不区分这两处，下一个人会拿它去重建一层容器收敛。
//!
//! # AC-F3：报文形状 —— **服务端契约已定稿（2026-12-12），不再是临时占位**
//!
//! ⚠️ 本节此前写的是「照抄 DashScope 厂商协议、端点落地时以服务端契约为准、可整块
//! 替换」。那段口径**已作废**：契约已由技术负责人定稿（B1 单在实现同一份口径），
//! 报文形状不再是「未定」。
//!
//! ## `POST /api/v1/voice/asr` 请求（**中立形状，删掉厂商那套**）
//!
//! ```json
//! { "audio_base64": "...", "declared_format": "webm",
//!   "declared_mime": "audio/webm;codecs=opus" }
//! ```
//!
//! 三个键各司其职，**没有一个来自厂商协议**：
//!
//! - `audio_base64` — 裸 base64，**不带 `data:` URI 前缀**（前缀是厂商报文的习惯）
//! - `declared_format` — 容器族名，由 [`ASR_FORMAT`] 派生（与 mime 同源，不独立配置）
//! - `declared_mime` — 采集容器 MIME，即 [`ASR_CONTAINER_MIME`]
//!
//! **`model` 参数已取消**：服务端按 capability（`ModelCapability::Asr`）自己挑
//! provider，前端不该替它选模型。前端那个「空模型名占位常量」随之整块删除。
//!
//! ## 响应（走本仓 `ApiResponse` 信封，字段在 `data` 里）
//!
//! ```json
//! { "text": "...", "sentences": [...], "provider_id": "...", "model_name": "...",
//!   "bytes": 19953, "magic16": "1a45dfa39f428681" }
//! ```
//!
//! ⇒ 解析路径是 `data.text`，**不是**厂商的 `output.text`。`provider_id` /
//! `model_name` / `bytes` / `magic16` 是服务端给的可诊断字段（「谁答的、多大、
//! 实际字节长什么样」），前端至少要把 `text` 取对，其余留给诊断。
//!
//! ## `GET /api/v1/voice/tts/stream?text=<urlencoded>`
//!
//! SSE `data: {"audio":"<base64>","seq":n,"last":bool}` —— **与 [`parse_tts_frame`]
//! 逐字段一致，解析层一行不用改**。改动只在调用侧：`fetch_tts_stream` 现在带
//! `text` 查询参数（此前无参）。
//!
//! ## 仍然保留的两条纪律
//!
//! - [`sniff_container`] + [`AsrUpload`] **保留不动**：那是本侧对自己采集字节的断言，
//!   归属正当，与服务端契约无关（判据：谁能在错误发生前发现它，谁就该拦）；
//! - 单测断言到「三个顶层键 + 载荷可还原」这一层，**同时断言不含厂商字段**
//!   （`input` / `messages` / `content` / `parameters`）—— 那是 F1-4 的机器判据。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use common::api::voice::AudioChunk;
use serde_json::Value;

/// 采集容器 MIME（**固定项，不是配置项**）。
///
/// 为什么是 WebM/Opus 而不是后端要的 WAV：`MediaRecorder` 的产出容器由浏览器决定，
/// WAV 不在任何主流浏览器的 `isTypeSupported` 白名单里。选一个「浏览器产得出、且
/// 语音编码够省」的组合，把「声明」与「字节」钉死成同一个来源，比让 format 跟着
/// 传入字节漂移要安全——后者正是本单要消灭的缺陷形态。
pub const ASR_CONTAINER_MIME: &str = "audio/webm;codecs=opus";

/// `parameters.format` 的取值：由 [`ASR_CONTAINER_MIME`] 派生的容器族名。
///
/// **不独立配置**：mime 与 format 两处独立写死，必然漂移（mime 写 webm、format
/// 写 wav 就是一条静默错误请求）。后端 `encode_asr_request` 的同名常量也是这个
/// 纪律，两侧口径一致。
pub const ASR_FORMAT: &str = "webm";

/// WebM 的 EBML 魔数（`1A 45 DF A3`）
const WEBM_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
/// WAV 的 RIFF 头（`RIFF`）
const WAV_MAGIC: &[u8; 4] = b"RIFF";
/// Ogg 的 `OggS`
const OGG_MAGIC: &[u8; 4] = b"OggS";
/// 裸 MP3 帧同步头的高 11 位
const MP3_FRAME_SYNC: u8 = 0xFF;

/// 语音网络通道错误。
///
/// 做成枚举而不是字符串：字符串错误无法被测试逐条区分，也就回答不了
/// 「这条判据到底有没有守住」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceNetError {
    /// 声明容器与字节实际形态不一致（**AC-F0 的拦截点**）
    ContainerMismatch {
        /// 我们声称的容器（如 `audio/webm;codecs=opus`）
        declared: String,
        /// 实际嗅探到的形态（如 `wav`，或 `unknown`）
        looked_like: String,
        /// 已收到的字节数（用于区分「空片」与「真错配」）
        got: usize,
    },
    /// 音频字节为空（空片不该上行：省一次必然失败的请求）
    EmptyAudio,
    /// 帧不是合法 JSON
    FrameNotJson(String),
    /// 帧 JSON 里缺 `audio` 字段或类型不对
    FrameMissingAudio(String),
    /// 帧里的 base64 解不开
    BadBase64(String),
    /// ASR 响应不是定稿契约的形状（信封缺 `data.text`，或 `data` 不是对象）
    BadAsrResponse(String),
    /// 控制帧响应形状不符（缺 `disposition`，或取值不在四态之内）
    BadControlResponse(String),
    /// 控制帧请求已发出但失败（网络 / 网关 / 后端拒绝）
    ControlRequestFailed(String),
    /// `agent_id` 为空（收件人未知）：**前端侧就地拒绝，一个字节都不发**
    ///
    /// 与后端 `missing_agent_id`（`kind_error`）**同因不同层**：后端必填已经落地，
    /// 前端发空串只是把一次必然失败的往返换成一次本地错误。判据 F3-1 的反向用例。
    MissingAgentId,
}

impl std::fmt::Display for VoiceNetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ContainerMismatch {
                declared,
                looked_like,
                got,
            } => write!(
                f,
                "音频容器错配：声明 {declared}，实测字节像 {looked_like}（{got} 字节）；\
                 拒绝上行，避免「声明 wav、字节 webm」这类静默错误请求"
            ),
            Self::EmptyAudio => write!(f, "音频字节为空：空片不上行"),
            Self::FrameNotJson(m) => write!(f, "TTS 帧不是合法 JSON：{m}"),
            Self::FrameMissingAudio(m) => write!(f, "TTS 帧缺少 audio 字段：{m}"),
            Self::BadBase64(m) => write!(f, "TTS 帧 base64 解码失败：{m}"),
            Self::BadAsrResponse(m) => write!(f, "ASR 响应形状不符定稿契约：{m}"),
            Self::BadControlResponse(m) => write!(f, "控制帧响应形状不符定稿契约：{m}"),
            Self::ControlRequestFailed(m) => write!(f, "控制帧上行失败：{m}"),
            Self::MissingAgentId => write!(
                f,
                "agent_id 为空：这段语音说给谁不明确，拒绝上行（后端必填，发空只会换一个 400）"
            ),
        }
    }
}

impl std::error::Error for VoiceNetError {}

/// 按魔数嗅探容器族名（只回答「像什么」，不回答「合不合法」）。
///
/// 返回 `webm` / `wav` / `ogg` / `mp3` / `unknown`。判据是**前 4 字节**：
/// 语音场景不会出现需要更深层解析才能分类的容器。
pub fn sniff_container(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 4 {
        if bytes[..4] == WEBM_MAGIC {
            return "webm";
        }
        if &bytes[..4] == WAV_MAGIC {
            return "wav";
        }
        if &bytes[..4] == OGG_MAGIC {
            return "ogg";
        }
        if bytes[0] == MP3_FRAME_SYNC && (bytes[1] & 0xE0) == 0xE0 {
            return "mp3";
        }
    }
    "unknown"
}

/// 一次 ASR 上行单元：**容器声明与字节在构造期绑定**。
///
/// 这是 AC-F0「不让 format 跟任意字节走」的落点——拿不到 `AsrUpload` 就发不出请求，
/// 而拿到它的唯一途径是先过魔数校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrUpload {
    /// 声明的 MIME（恒为 [`ASR_CONTAINER_MIME`]）
    pub mime: &'static str,
    /// `parameters.format`（恒为 [`ASR_FORMAT`]，与 mime 同源派生）
    pub format: &'static str,
    /// 音频字节
    pub bytes: Vec<u8>,
    /// **收件 Agent**（这段语音说给谁听）
    ///
    /// 与后端 `AsrRequest.agent_id` **同为必填**（B3 已把后端做成必填，缺则
    /// `kind_error("missing_agent_id")`）。放在 `AsrUpload` 而不是当
    /// `build_asr_request` 的第二个参数：容器断言与收件人断言是**同一类
    /// 「发出前必须成立的前提」**，合成一个构造期就能保证的事，比让调用方
    /// 记得多传一个参数可靠。
    pub agent_id: String,
    /// **通话上下文** `(project_id, task_id)`：通话模式（`call:` 场景）下由
    /// `/voice/call/start` 的响应回填，转写消息落在本次通话任务名下并注入反射通路。
    ///
    /// 后端 `AsrRequest.project_id / task_id` 是可选成对字段；半绑定（只传一侧）
    /// 一律按未指定处理——这里在 [`with_call_context`](Self::with_call_context)
    /// 时就收敛成 `None`，不把悬空的半绑定发出去。
    pub call_context: Option<(String, String)>,
}

impl AsrUpload {
    /// 构造上行单元：**先断言容器，再接受字节**。
    ///
    /// 失败时的错误长这样（这是验收 AC-F0 要的「断言失败时的错误长什么样」）：
    ///
    /// ```text
    /// 音频容器错配：声明 audio/webm;codecs=opus，实测字节像 wav（44 字节）；
    /// 拒绝上行，避免「声明 wav、字节 webm」这类静默错误请求
    /// ```
    pub fn new(bytes: Vec<u8>, agent_id: impl Into<String>) -> Result<Self, VoiceNetError> {
        // 收件人先判：它比音频格式更「契约层」——字节错了是这次请求错，
        // 收件人空了是这条通道的语义不成立。与后端 `handle_asr_with` 同序。
        let agent_id = agent_id.into();
        let agent_id = agent_id.trim().to_string();
        if agent_id.is_empty() {
            return Err(VoiceNetError::MissingAgentId);
        }
        if bytes.is_empty() {
            // 空片是 MediaRecorder 停止时补发的那一片，不是「错配」，单独给错误
            return Err(VoiceNetError::EmptyAudio);
        }
        let looked_like = sniff_container(&bytes);
        // 声明的容器族名从 MIME 里切出来：`audio/webm;codecs=opus` → `webm`
        let declared_family = ASR_CONTAINER_MIME
            .split('/')
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .unwrap_or("");
        if looked_like != declared_family {
            return Err(VoiceNetError::ContainerMismatch {
                declared: ASR_CONTAINER_MIME.to_string(),
                looked_like: looked_like.to_string(),
                got: bytes.len(),
            });
        }
        Ok(Self {
            mime: ASR_CONTAINER_MIME,
            format: ASR_FORMAT,
            bytes,
            agent_id,
            call_context: None,
        })
    }

    /// 带上通话上下文（成对生效）：两侧都非空才记下，空白 / 缺一侧视同未指定。
    pub fn with_call_context(mut self, project_id: &str, task_id: &str) -> Self {
        let project_id = project_id.trim();
        let task_id = task_id.trim();
        if !project_id.is_empty() && !task_id.is_empty() {
            self.call_context = Some((project_id.to_string(), task_id.to_string()));
        }
        self
    }
}

/// 构造 ASR 上行请求体（纯函数，无 IO）。
///
/// 服务端契约定稿形状（2026-12-12，见模块文档 AC-F3）——**三个键，全是中立语义**：
///
/// ```json
/// { "audio_base64": "<裸 base64>", "declared_format": "webm",
///   "declared_mime": "audio/webm;codecs=opus" }
/// ```
///
/// ⚠️ 与上一版的三处差异，每一处都是**契约变更而非风格偏好**：
///
/// 1. **载荷不带 `data:` URI 前缀**。前缀是浏览器/厂商报文的惯例，服务端只要字节；
///    带着前缀进去，服务端要么剥要么报错，多一层解析就多一处漂移点。
/// 2. **`declared_format` 与 `declared_mime` 分开传**。它们同源（都从
///    [`ASR_CONTAINER_MIME`] 派生）但**服务端需要两个都能读到**：判据是「声明 vs
///    字节是否一致」，只有 mime 无法回答「format 说的和 mime 说的是不是一回事」。
/// 3. **没有 `model`**。服务端按 capability 自己挑 provider（`ModelCapability::Asr`）；
///    前端硬塞一个模型名等于替后端做选路，且必然与后端能力矩阵漂移。
///
/// 传进来的只能是 [`AsrUpload`]——它保证「声明与字节一致」已经在构造期被验过。
pub fn build_asr_request(upload: &AsrUpload) -> Value {
    let encoded = BASE64.encode(&upload.bytes);
    let mut body = serde_json::json!({
        "audio_base64": encoded,
        "declared_format": upload.format,
        "declared_mime": upload.mime,
        // 收件人：后端 `AsrRequest.agent_id` 必填（HTTP 路径上没有第二个来源）。
        // 只加这一个键——契约宽度由后端定，不许顺手加 `model` / `format` 之类。
        "agent_id": upload.agent_id,
    });
    // 通话上下文：仅当成对存在时追加（无上下文的老形状保持恰好四键）
    if let (Some((project_id, task_id)), Some(obj)) = (&upload.call_context, body.as_object_mut()) {
        obj.insert("project_id".to_string(), Value::String(project_id.clone()));
        obj.insert("task_id".to_string(), Value::String(task_id.clone()));
    }
    body
}

/// ASR 定稿响应里前端**真正消费**的部分。
///
/// 全部字段都是 `Option` 或带默认，理由：`text` 之外的四个（`provider_id` /
/// `model_name` / `bytes` / `magic16`）是服务端给的**可诊断字段**——用来回答
/// 「谁答的、多大、实际字节长什么样」。它们缺失时不该让整次转写失败，
/// 但 `text` 缺失就是真失败（契约里它必有）。
///
/// ⚠️ 不再有「厂商 `output.text` 兼容分支」：契约定稿后就是 `data.text`，
/// 留兼容分支等于给错误的旧形状续命。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AsrTranscript {
    /// 转写文本（契约必有；缺失即 [`VoiceNetError::BadAsrResponse`]）
    pub text: String,
    /// 服务端挑的 provider（诊断用）
    pub provider_id: Option<String>,
    /// 服务端用的模型名（诊断用）
    pub model_name: Option<String>,
    /// 服务端收到的字节数（诊断用，用于与前端发送长度对账）
    pub bytes: Option<u64>,
    /// 服务端嗅探到的前 16 字节魔数（诊断用，用于回答「声明 vs 字节」）
    pub magic16: Option<String>,
    /// 转写落库后那条 message 的 id；`None` = 没落库（空转写 / 无发送人）
    ///
    /// B3 新增。**缺失时必须默认 `None` 而不是报错**：后端可能先于前端上线，
    /// 旧版后端不返回这两个字段是正常形态，不该让整次转写失败。
    pub message_id: Option<String>,
    /// 这条消息是否具备快通道直投的全部前置条件（B3 新增）
    ///
    /// ⚠️ 语义边界（后端 `asr.rs` 原文）：`true` 表示**前置条件全命中**，
    /// **不表示**投递已成功；「注入未成功」≠「消息丢失」。
    /// 缺失时默认 `false` —— 不许当成解析失败。
    pub injected: bool,
}

/// 解析 ASR 定稿响应（纯函数，无 IO）。
///
/// 输入是 `api_post_json_raw` 拿到的**整包 JSON**，形状为
/// `{ "code": 0, "message": "...", "data": { "text": "...", ... } }`。
/// 这里手动拆 `data` 而不是走 `api_post` 的原因：请求体是中立的定稿形状、
/// 响应走本仓信封 —— 一个函数里两套编码，用通用 helper 只会让两边都不像。
///
/// 错误只有一种：`data` 缺失 / 不是对象 / `text` 不是字符串。
pub fn parse_asr_response(raw: &Value) -> Result<AsrTranscript, VoiceNetError> {
    let data = raw.get("data").and_then(Value::as_object).ok_or_else(|| {
        VoiceNetError::BadAsrResponse(format!("信封缺 data 对象：{}", preview(raw)))
    })?;

    let text = data
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            VoiceNetError::BadAsrResponse(format!("data.text 缺失或非字符串：{}", preview(raw)))
        })?
        .to_string();

    let str_field = |key: &str| data.get(key).and_then(Value::as_str).map(|s| s.to_string());

    Ok(AsrTranscript {
        text,
        provider_id: str_field("provider_id"),
        model_name: str_field("model_name"),
        bytes: data.get("bytes").and_then(Value::as_u64),
        magic16: str_field("magic16"),
        message_id: str_field("message_id"),
        // 只认真正的 JSON `true`：`as_bool()` 对字符串 "true" / 数字 1 都返回 None，
        // 落到 `unwrap_or(false)` —— 畸形值一律视为「未注入」，宁少报不多报。
        injected: data
            .get("injected")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// 把响应 JSON 压成单行预览（错误信息里带上，才追得动是哪一次请求）。
fn preview(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() <= 200 {
        s
    } else {
        format!("{}…", s.chars().take(200).collect::<String>())
    }
}

/// 拼 TTS 流的完整 URL：`<endpoint>?text=<urlencoded>&agent_id=<urlencoded>`。
///
/// 端点已经带查询串时用 `&` 接（`VoiceStreamEndpoint` 允许上游注入含参地址）。
/// `agent_id` 非空时必带：后端按它寻址该 Agent 的语音会话（嘴巴绑定的模型与
/// 打断状态按 Agent 隔离），缺省会落到无 Agent 上下文的共享键。
///
/// 为什么自带 `percent_encode_component` 而不是复用 `api::auth` 那个：那是**私有**
/// 函数（`fn`，不是 `pub fn`），跨模块用不了；把它提成 `pub` 会让「认证模块的内部
/// 工具」变成公共 API，改它就要顾虑语音侧——耦合方向反了。这里只有 12 行，
/// 复制比提权便宜，且判据更硬：行为由本文件的单测钉住。
#[allow(dead_code)] // A6 后前端不再拉 HTTP TTS 流（Agent 声音走 WS `speech` 帧）；保留解析层 + 单测
pub fn tts_stream_url(endpoint_url: &str, text: &str, agent_id: &str) -> String {
    let encoded_text = percent_encode_component(text);
    let sep = if endpoint_url.contains('?') { '&' } else { '?' };
    let agent_id = agent_id.trim();
    if agent_id.is_empty() {
        format!("{endpoint_url}{sep}text={encoded_text}")
    } else {
        format!(
            "{endpoint_url}{sep}text={encoded_text}&agent_id={}",
            percent_encode_component(agent_id)
        )
    }
}

/// RFC 3986 component 编码：unreserved 之外全部百分号转义。
///
/// 语音文本几乎必然含中文与标点（逗号、问号、`&`、`#`），不编码会把 `?text=`
/// 截断成前半句——那是「听起来少了半句话」这类最难查的缺陷。
#[allow(dead_code)] // 见 tts_stream_url：A6 后仅测试与控制帧 URL 用到
fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// TTS 流地址：**由上游注入，不在这里硬编**。
///
/// 后端目前没有语音 HTTP 端点（实勘见模块文档），所以本类型只承载「地址是什么」，
/// 不假设它存在。空 URL 表示「本会话没有 TTS 流」，订阅层据此保持关闭。
#[allow(dead_code)] // A6 后前端不再订阅 HTTP TTS 流（见 tts_stream_url）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VoiceStreamEndpoint {
    /// 完事地址（含查询参数）；空表示未启用
    pub url: String,
}

#[allow(dead_code)] // A6 后前端不再订阅 HTTP TTS 流（见 tts_stream_url）
impl VoiceStreamEndpoint {
    /// 由地址构造
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into() }
    }

    /// 是否已配置（空地址不订阅）
    pub fn is_enabled(&self) -> bool {
        !self.url.trim().is_empty()
    }
}

/// 解析**一帧** TTS SSE 的 `data` 负载，产出一条 [`AudioChunk`]。
///
/// 线上帧形状（base64 承载字节，避免 JSON 数字数组 3~4 倍膨胀）：
///
/// ```json
/// { "audio": "<base64>", "seq": 3, "last": false }
/// ```
///
/// 解析后构造的正是 `common::api::voice::AudioChunk`——**同一个类型，不是前端镜像**。
/// 前后端能对同一份契约断言，红线「前端消费的就是后端产出的那一个」在类型层面成立。
///
/// 终结帧（`last == true`）也照常产出，`bytes` 为空：**由队列拒收**，不由解析层
/// 私自吞掉——否则「流到底有没有说结束」在解析层就丢失了。
#[allow(dead_code)] // A6 后前端不再订阅 HTTP TTS 流（见 tts_stream_url）
pub fn parse_tts_frame(data: &str) -> Result<AudioChunk, VoiceNetError> {
    let value: Value =
        serde_json::from_str(data).map_err(|e| VoiceNetError::FrameNotJson(e.to_string()))?;

    let audio = value.get("audio").and_then(Value::as_str).ok_or_else(|| {
        VoiceNetError::FrameMissingAudio(format!("缺少字符串 audio 字段：{data}"))
    })?;

    let bytes = BASE64
        .decode(audio)
        .map_err(|e| VoiceNetError::BadBase64(e.to_string()))?;

    let seq = value.get("seq").and_then(Value::as_u64).unwrap_or(0) as u32;
    let last = value.get("last").and_then(Value::as_bool).unwrap_or(false);

    Ok(AudioChunk { bytes, seq, last })
}

/// 解析一段可能包含**多帧**的 SSE 负载（`data:` 行可能被合并投递）。
///
/// 按行切分，跳过空行与 `event:` / `id:` / 注释行（`:` 开头）——这几类在真实
/// SSE 里都会出现，且都不携带音频。每行去掉 `data:` 前缀后交给
/// [`parse_tts_frame`]。
///
/// 单帧解析失败**不吞掉整段**：返回已成功解析的块 + 首条错误，调用方可以
/// 「先播能播的，再把错误上报」——一条坏帧不该让整轮语音静音。
#[allow(dead_code)] // A6 后前端不再订阅 HTTP TTS 流（见 tts_stream_url）
pub fn parse_tts_stream(payload: &str) -> (Vec<AudioChunk>, Option<VoiceNetError>) {
    let mut chunks = Vec::new();
    for line in payload.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if line.starts_with("event:") || line.starts_with("id:") || line.starts_with("retry:") {
            continue;
        }
        let body = match line.strip_prefix("data:") {
            Some(rest) => rest.trim(),
            // 没有 `data:` 前缀时按裸 JSON 处理：便于单测与「上游已剥离前缀」的场景
            None => line,
        };
        if body.is_empty() || body == "[DONE]" {
            continue;
        }
        match parse_tts_frame(body) {
            Ok(chunk) => chunks.push(chunk),
            Err(e) => return (chunks, Some(e)),
        }
    }
    (chunks, None)
}
// ─────────────── 真实网络调用（F1 / F3 的接线端） ───────────────

/// 订阅 TTS 流的路径（**后端尚未实现，见模块文档**）。
///
/// 单独抽成常量而不是散落在调用点：端点落地时只改这一处，而且
/// 「这条路径目前不存在」这件事在代码里是显式的，不是被猜出来的。
// A6 后前端生产路径不再调它；但字面量被后端 `src/handlers/voice/voice_tests.rs`
// 以 include_str! 逐字钉住（「前端常量与后端路由一致」），不可删。
#[allow(dead_code)]
pub const TTS_STREAM_PATH: &str = "/api/v1/voice/tts/stream";

/// 上行 ASR 的路径（同上）
pub const ASR_UPLOAD_PATH: &str = "/api/v1/voice/asr";

/// 上行控制帧的路径（`barge_in` / `vad_start` / `vad_end`）
pub const CONTROL_PATH: &str = "/api/v1/voice/control";

/// 控制帧 `kind` 的三个判别值。
///
/// **逐字**对齐后端 `pkg::adapter::audio_control` 的 `CONTROL_KIND_*` 常量
/// （`audio_control.rs:45/47/49`）：后端 `decode_control_frame` 用 `match kind`
/// 逐字比对，任何一个字母不同都会变成 `unknown_control_frame` 的 400。
///
/// 顺序即后端声明的顺序，便于双向 grep 对照（判据 F2-1）。
pub const CONTROL_KIND_BARGE_IN: &str = "barge_in";
/// 见 [`CONTROL_KIND_BARGE_IN`]
pub const CONTROL_KIND_VAD_START: &str = "vad_start";
/// 见 [`CONTROL_KIND_BARGE_IN`]
pub const CONTROL_KIND_VAD_END: &str = "vad_end";

/// 上行失败的两条路径：本地拦截 vs 网络/网关
///
/// 不派生 `PartialEq`：`ApiError` 未实现它（它是网络层既有类型，不在本单
/// 能改的范围），而为了测试方便去改公共错误类型的 derive 是本末倒置。
/// 需要判别分支时用 `matches!`，那是本仓既有写法。
#[derive(Debug, Clone)]
pub enum AsrUploadError {
    /// 本地就被拦住（容器错配 / 空片）——**请求未发出**
    Local(VoiceNetError),
    /// 已发出，网络或网关失败
    Network(crate::api::ApiError),
}

impl std::fmt::Display for AsrUploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(e) => write!(f, "{e}"),
            Self::Network(e) => write!(f, "ASR 上行失败：{e}"),
        }
    }
}

impl From<VoiceNetError> for AsrUploadError {
    fn from(e: VoiceNetError) -> Self {
        Self::Local(e)
    }
}

/// 上行前的**完整准备**：字节 + 收件人 → 请求体。纯函数，无 IO。
///
/// # 为什么要单独抽这一层（F3-4 的接缝）
///
/// [`upload_asr`] 是 `async` 且真发网络请求，host 侧测不了它。若把
/// 「构造 `AsrUpload` → 构造请求体」这两步写在 `upload_asr` 内部，那么
/// 「调用方给的 `agent_id` 有没有真进到报文里」就**没有任何断言能覆盖**——
/// 实测过：把 `upload_asr` 内部改成丢弃 `agent_id`（传 `String::new()`），
/// 全量 597 条测试**全绿**。判据形同虚设。
///
/// 抽成纯函数后，F3-4 是一条计数断言：
/// `prepare_asr_body(bytes, "agent-x")` 产出的 JSON 里 `agent_id == "agent-x"`。
/// 断链会立刻红，不依赖日志、不依赖 wasm 运行时。
pub fn prepare_asr_body(
    audio_bytes: Vec<u8>,
    agent_id: impl Into<String>,
    call_context: Option<(&str, &str)>,
) -> Result<Value, VoiceNetError> {
    let mut upload = AsrUpload::new(audio_bytes, agent_id)?;
    if let Some((project_id, task_id)) = call_context {
        upload = upload.with_call_context(project_id, task_id);
    }
    Ok(build_asr_request(&upload))
}

/// 把 ASR 字节上行到服务端，返回**解析好的转写结果**（信封已拆）。
///
/// 这是 [`build_asr_request`] 的**唯一真实调用方**——AC-F0 的容器断言在这里
/// 是必经之路：`upload` 只能由 [`AsrUpload::new`] 产出，拿不到就发不出去。
///
/// 失败分两类，都带着可诊断信息：
/// - 容器错配 → [`AsrUploadError::Local`]（**请求根本没发出去**）
/// - 网关/网络错误 → [`AsrUploadError::Network`]（含 path / status / body 预览）
/// - 响应形状不对 → [`AsrUploadError::Local`]（`VoiceNetError::BadAsrResponse`）
pub async fn upload_asr(
    audio_bytes: Vec<u8>,
    agent_id: impl Into<String>,
    call_context: Option<(&str, &str)>,
) -> Result<AsrTranscript, AsrUploadError> {
    // ①② 断言 + 构报文走**同一个纯函数接缝**：这样「收件人有没有真进报文」
    // 在 host 侧可被断言覆盖（理由见 [`prepare_asr_body`]）。
    // 任何一步失败都在发请求之前返回 ⇒ 一个字节都不发。
    let body = prepare_asr_body(audio_bytes, agent_id, call_context)?;
    // ③ 发出去（请求体不是本仓信封，响应用信封 ⇒ 手动拆 `data`）
    let raw = crate::api::api_post_json_raw(ASR_UPLOAD_PATH, &body)
        .await
        .map_err(AsrUploadError::Network)?;
    // ④ 从信封里取 data 再解析（形状判定与拆包都在纯函数里，可 host 测试）
    Ok(parse_asr_response(&raw)?)
}

/// 一次性拉取 TTS 流的全部帧（**非流式**，用于当前后端形态）。
///
/// 为什么不是 `EventSource`：用 `EventSource` 订阅一条尚未上线的路径只会得到一个
/// 立即重连的死循环，且它无法中止。这里走「普通 GET 拿文本 → 交给
/// [`parse_tts_stream`]」——解析完全一致，等换成真流式订阅时**解析层一行不用改**
/// （这正是把解析拆成纯函数的目的）。
///
/// `text` 是**要合成的文本**，拼成 `?text=<urlencoded>`（契约定稿后端点必须带参；
/// 此前无参调用拿不到内容）。空 `text` 不发请求：那只会得到一个「合成空串」的
/// 无意义往返。
#[allow(dead_code)] // A6 后生产不调用：Agent 声音走通话 WS 的 `speech` 帧（call::pump_downlink）
pub async fn fetch_tts_stream(
    endpoint: &VoiceStreamEndpoint,
    text: &str,
    agent_id: &str,
) -> Result<Vec<AudioChunk>, VoiceNetError> {
    if !endpoint.is_enabled() || text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let url = crate::api::voice::tts_stream_url(&endpoint.url, text, agent_id);
    let body = crate::api::api_get_text(&url)
        .await
        .map_err(|e| VoiceNetError::FrameNotJson(format!("拉取 TTS 流失败：{e}")))?;
    let (chunks, err) = parse_tts_stream(&body);
    match err {
        Some(e) => Err(e),
        None => Ok(chunks),
    }
}
// ─────────────── 控制帧上行（F2：barge_in / vad_start / vad_end） ───────────────
//
// 契约由后端 `pkg::adapter::audio_control::decode_control_frame` **单点**定义：
// 键集严格等于 `{kind}`，多一键即 400（`unexpected_control_frame_field`）。
// 前端在这里只做两件事：把枚举拼成那一个键、把 `disposition` 读回来。
// **不许为了「更完整」扩字段**——契约宽度归后端解码器，前端只对齐。

/// 控制帧种类
///
/// 做成枚举而不是 `&str`：报文里那个字符串是**契约**，不是自由文本。枚举让
/// 「拼错一个字母」在编译期就不可能；`&str` 版本只会在运行期换来一次 400。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    /// 用户打断（VAD 判定「用户在说话」后立即上报）
    BargeIn,
    /// 语音起点
    VadStart,
    /// 语音终点
    VadEnd,
}

impl ControlKind {
    /// 线上判别值（恒等于后端 `CONTROL_KIND_*` 常量的字面量）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BargeIn => CONTROL_KIND_BARGE_IN,
            Self::VadStart => CONTROL_KIND_VAD_START,
            Self::VadEnd => CONTROL_KIND_VAD_END,
        }
    }
}

/// 控制帧的处置结果（**四态**）
///
/// 与后端 `ControlDisposition`（三变体 `Ignored / Cancelled / Counted`）**不是**
/// 同一口径：线上把 `Ignored` 拆成两态——`ignored_not_enabled` 是**配置异常**
/// （语音会话没开，打断与 VAD 计数全都不生效，必须让人看见），`ignored_idle` 是
/// **正常**（机器没在说话，打断自然落空）。
///
/// 合并成一态会让「后端根本没开」看起来和「正常落空」一模一样，而那是本仓最烦的
/// 一类缺陷：一切正常，只是什么都不做。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlDisposition {
    /// 后端语音会话未开启 → **异常**
    IgnoredNotEnabled,
    /// 后端没有在飞的合成 → 正常
    IgnoredIdle,
    /// 真的停住了在飞合成
    Cancelled,
    /// 仅计数留痕（`vad_start` / `vad_end`）
    Counted,
}

impl ControlDisposition {
    /// 线上取值 → 枚举；**未知值返回 `None`，不静默降级**
    ///
    /// 不降级的理由：多出一个没见过的取值，说明后端契约变了。把它当「正常」会
    /// 让契约漂移彻底静音；报错至少能在 notice 里看见一次。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ignored_not_enabled" => Some(Self::IgnoredNotEnabled),
            "ignored_idle" => Some(Self::IgnoredIdle),
            "cancelled" => Some(Self::Cancelled),
            "counted" => Some(Self::Counted),
            _ => None,
        }
    }

    /// 是否属于「正常」（`ignored_not_enabled` 之外的三态）
    pub fn is_normal(self) -> bool {
        self != Self::IgnoredNotEnabled
    }
}

/// 构造控制帧请求体：**顶层键恒等于 `{kind}`**
///
/// 这是报文形状的**唯一构造点**，所以「多一个键」在结构上只可能发生在这里
/// —— 判据「顶层键数 == 1」因此是完整的，不是抽样。
pub fn build_control_request(kind: ControlKind) -> Value {
    serde_json::json!({ "kind": kind.as_str() })
}

/// 解析控制帧响应 —— **只认一种形状：本仓 `ApiResponse` 信封**
///
/// ```json
/// { "data": { "disposition": "ignored_not_enabled" | "ignored_idle" | "cancelled" | "counted" } }
/// ```
///
/// # 为什么不再兼容裸 `{"disposition":…}`
///
/// 上一版两种形状都认（先 `data.disposition`、再顶层 `disposition`），理由是
/// 「B1 的 handler 还没落地，形状无实测依据」。**依据现在有了**：B1 的
/// `handlers/voice/control.rs:control_handler` 返回
/// `Json<ApiResponse<ControlResponse>>`，即信封形状是定稿契约。
///
/// 宽容度留着不是「兼容」，是**把契约漂移伪装成还能用**：后端哪天真的改成裸形状，
/// 双形状解析会安静地继续通过，没人会发现两边已经不一致。收窄到一处以后，
/// 形状一变就是一次 `BadControlResponse`，联调当场看得见。
pub fn parse_control_response(raw: &Value) -> Result<ControlDisposition, VoiceNetError> {
    let disposition = raw
        .get("data")
        .and_then(|data| data.get("disposition"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            VoiceNetError::BadControlResponse(format!("信封缺 data.disposition：{}", preview(raw)))
        })?;
    ControlDisposition::parse(disposition).ok_or_else(|| {
        VoiceNetError::BadControlResponse(format!(
            "disposition 不在四态之内（{disposition}）：{}",
            preview(raw)
        ))
    })
}

/// 控制帧地址：`/control?agent_id=<urlencoded>`（`agent_id` 走 query，不碰 body）
///
/// body 的键集必须恒等于 `{kind}`，所以寻址信息只能放查询串。后端
/// `ControlQuery { agent_id }` 按它定位该 Agent 的语音会话（打断目标按 Agent 隔离）。
pub fn control_url(agent_id: &str) -> String {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() {
        CONTROL_PATH.to_string()
    } else {
        format!(
            "{CONTROL_PATH}?agent_id={}",
            percent_encode_component(agent_id)
        )
    }
}

/// 上行一条控制帧，返回后端处置结果。
///
/// # 谁可以调它 / 必须怎么调
///
/// 只有 `components::voice` 的 `HttpControlUplink` 调它，且在 `spawn_local` 里调
/// —— **不 await 在播放/打断路径上**（红线 1：停声是同步的，上行是异步的）。
///
/// 本函数自己不知道调用者等不等它，所以「不阻塞」这条不能靠它保证，只能靠调用侧
/// 签名：那侧是 `fn dispatch(&mut self, kind) -> ()`，连等的机会都没有。
pub async fn post_control_frame(
    kind: ControlKind,
    agent_id: &str,
) -> Result<ControlDisposition, VoiceNetError> {
    let body = build_control_request(kind);
    let url = control_url(agent_id);
    let raw = crate::api::api_post_json_raw(&url, &body)
        .await
        .map_err(|e| {
            VoiceNetError::ControlRequestFailed(format!("{}（kind={}）", e, kind.as_str()))
        })?;
    parse_control_response(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用收件人 id（真实形态：`agents.id` 的 24 位小写十六进制）。
    ///
    /// 用一个**明显不是本文件里任何真实常量**的占位值：断言 `agent_id` 原样透传
    /// 时，若哪天有人把它写成硬编码常量，这条会红。
    const TEST_AGENT: &str = "000000006aae6de3bbb3f4d0";

    /// 造一段最小可辨识的 WebM 字节（EBML 头 + 任意载荷）
    /// WebM/Opus 字节样本：EBML 魔数 + 一段**足够长的正文**。
    ///
    /// 正文长度刻意不短：早先的样本只有 8 字节（魔数 4 + 4），导致「base64 载荷被
    /// 截断」这类缺陷无法被 `f3_asr_request_carries_container_declaration_and_payload`
    /// 抓住 —— 截到 8 字节等于没截，断言仍然是绿的。夹具短到无法证伪，等于没有断言。
    ///
    /// 正文用 `i as u8` 递增序列：各位置字节互不相同，任何位置被截断或错位都会
    /// 让「解回来是否等于原字节」这条逐字节比对失败。
    fn webm_bytes() -> Vec<u8> {
        let mut v = WEBM_MAGIC.to_vec();
        v.extend((0u8..120).map(|i| i.wrapping_mul(7).wrapping_add(13)));
        v
    }

    /// 造一段 WAV（RIFF 头）字节——用来证明断言**真的拦得住**
    fn wav_bytes() -> Vec<u8> {
        let mut v = WAV_MAGIC.to_vec();
        v.extend_from_slice(&[0u8; 40]);
        v
    }

    /// 递归收集 JSON 里所有字符串值 —— 供「只断言载荷、不绑定树形状」的检查用。
    ///
    /// 为什么不用 `body["input"]["messages"][0]...` 这类路径：树形状属厂商报文的
    /// 分支细节，服务端契约一落地就会变；测试绑在路径上等于给正确变更上锁。
    /// 定稿契约后它改做另一件同类的事：**全树扫描「有没有字符串又带 `data:` 前缀」**
    /// ——载荷去前缀是契约变更，不是风格偏好，必须有一条能证伪的用例钉住。
    fn collect_strings(v: &Value) -> Vec<String> {
        fn walk(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::String(s) => out.push(s.clone()),
                Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
                Value::Object(m) => m.values().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(v, &mut out);
        out
    }

    fn frame_json(audio_b64: &str, seq: u32, last: bool) -> String {
        format!(r#"{{"audio":"{audio_b64}","seq":{seq},"last":{last}}}"#)
    }

    // ───────────── AC-F0：容器收敛 ─────────────

    /// F0 正向：WebM 字节 + WebM 声明 → 构造成功，且 format 与 mime 同源
    #[test]
    fn f0_webm_bytes_pass_and_format_derives_from_mime() {
        let up = AsrUpload::new(webm_bytes(), TEST_AGENT).expect("WebM 字节应通过断言");
        assert_eq!(up.mime, ASR_CONTAINER_MIME);
        assert_eq!(up.format, ASR_FORMAT);
        // format 必须是 mime 的子类型：两处独立配置必然漂移
        let subtype = ASR_CONTAINER_MIME
            .split('/')
            .nth(1)
            .and_then(|r| r.split(';').next())
            .expect("MIME 必须是 audio/<subtype> 形态");
        assert_eq!(subtype, ASR_FORMAT, "format 必须与 MIME 子类型一致");
    }

    /// F0 反向（**关键**）：给 WAV 字节时必须被拦住。
    ///
    /// 这一条就是「前置 F0 的断言真的拦得住不匹配容器」的机器证据。
    /// 若这里变绿而没报错，说明断言退化成了空过。
    #[test]
    fn f0_wav_bytes_are_rejected_by_container_assertion() {
        let err = AsrUpload::new(wav_bytes(), TEST_AGENT).expect_err("WAV 字节冒充 WebM 必须被拒");
        match err {
            VoiceNetError::ContainerMismatch {
                declared,
                looked_like,
                got,
            } => {
                assert_eq!(declared, ASR_CONTAINER_MIME);
                assert_eq!(looked_like, "wav", "嗅探必须认出 RIFF 头");
                assert_eq!(got, 44);
            }
            other => panic!("错误形态不对：{other:?}"),
        }
        // 错误文本必须可诊断：既不吞成一句「失败」，也不暴露内部实现细节
        let text = AsrUpload::new(wav_bytes(), TEST_AGENT)
            .unwrap_err()
            .to_string();
        assert!(text.contains("音频容器错配"), "错误文本应指明错配：{text}");
        assert!(text.contains("webm"), "错误文本应含声明容器：{text}");
        assert!(text.contains("wav"), "错误文本应含实测形态：{text}");
    }

    /// 空片单独归因，不混进「错配」：否则 MediaRecorder 停止补发的那一片
    /// 会被当成容器缺陷上报，把真实错配信号淹掉。
    #[test]
    fn f0_empty_audio_is_a_distinct_error() {
        assert_eq!(
            AsrUpload::new(Vec::new(), TEST_AGENT).unwrap_err(),
            VoiceNetError::EmptyAudio
        );
    }

    /// 嗅探本身：四种容器各认一次，避免「只认 webm」的偏科实现
    #[test]
    fn sniff_recognizes_known_containers() {
        assert_eq!(sniff_container(&webm_bytes()), "webm");
        assert_eq!(sniff_container(&wav_bytes()), "wav");
        assert_eq!(sniff_container(b"OggS\x00\x00"), "ogg");
        assert_eq!(sniff_container(&[0xFF, 0xF3, 0x64, 0xC4]), "mp3");
        assert_eq!(sniff_container(&[0x00, 0x01]), "unknown");
    }

    // ───────────── AC-F3：ASR 上行请求体 ─────────────

    /// F3：给定音频字节 → 请求体**含容器声明 + base64 载荷**。
    ///
    /// 作用域刻意收窄到 AC-F3 (a) 允许的那一层：断言只落在与本侧采集字节直接
    /// 相关的两件事上（服务端端点与契约均已定稿，见模块头 AC-F3 节；此处收窄是
    /// **为了让断言只依赖本侧事实**，不是因为契约未定）——
    ///   ① 存在一段以 `data:<固定容器>;base64,` 起头的载荷（声明与字节同源）；
    ///   ② 该 base64 段能解回**原始字节**（没被截断/换表）。
    ///
    /// F1-4 + F3-1：请求体是**定稿契约的中立四键**，且**不含任何厂商字段**。
    ///
    /// 判据形态（红线 4：覆盖点改正向，不删）：
    /// 1. 顶层键集合**恰好**是
    ///    `{audio_base64, declared_format, declared_mime, agent_id}`
    ///    ——多一个键就红（`model` 回来也红），少一个也红（`agent_id` 掉了就红）；
    /// 2. 三个厂商字段 `input` / `content` / `parameters` 在整棵树里**零命中**
    ///    ——用递归收集键名，不到顶层就查，才拦得住「包一层再塞回去」；
    /// 3. 载荷可还原：`audio_base64` 解出来必须逐字节等于采集字节。
    ///
    /// 「`declared_format` 与容器同源」这条判据仍留在 `AsrUpload` 层
    /// （`f0_webm_bytes_pass_and_format_derives_from_mime`）——判据留在值上，
    /// 不靠树形状重复。
    #[test]
    fn f1_4_asr_request_is_neutral_shape_without_vendor_fields() {
        let up = AsrUpload::new(webm_bytes(), TEST_AGENT).unwrap();
        let body = build_asr_request(&up);

        // ① 顶层键恰好四个（F3-1：`agent_id` 是第四键，且非空）
        let obj = body.as_object().expect("请求体必须是 JSON 对象");
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "agent_id",
                "audio_base64",
                "declared_format",
                "declared_mime"
            ],
            "定稿契约的顶层键恰好这四个；多一个（如 model）或少一个（agent_id）都是契约漂移"
        );
        // F3-1 显式判据：`agent_id` 必须存在且非空（只判键数会被空串骗过）
        let agent = obj
            .get("agent_id")
            .and_then(Value::as_str)
            .expect("agent_id 必须存在且是字符串");
        assert_eq!(agent, TEST_AGENT, "agent_id 必须原样带上调用方给的收件人");
        assert!(!agent.trim().is_empty(), "agent_id 不得为空");

        // ② 三个厂商字段全树零命中
        let mut all_keys = Vec::new();
        fn collect_keys(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(m) => {
                    for (k, val) in m {
                        out.push(k.clone());
                        collect_keys(val, out);
                    }
                }
                Value::Array(a) => a.iter().for_each(|x| collect_keys(x, out)),
                _ => {}
            }
        }
        collect_keys(&body, &mut all_keys);
        for vendor in ["input", "messages", "content", "parameters", "model"] {
            assert!(
                !all_keys.iter().any(|k| k == vendor),
                "请求体不得再出现厂商字段 `{vendor}`（定稿契约是中立形状）"
            );
        }

        // ③ 声明字段与采集容器同源（值层判据，不靠树形状）
        assert_eq!(
            body.get("declared_format").and_then(Value::as_str),
            Some(ASR_FORMAT)
        );
        assert_eq!(
            body.get("declared_mime").and_then(Value::as_str),
            Some(ASR_CONTAINER_MIME)
        );

        // ④ 全树扫描：任何字符串都不得再带 `data:` 前缀。
        //    不只查顶层 `audio_base64` —— 有人把它嵌回某个新字段也能被这条抓住。
        assert!(
            !collect_strings(&body)
                .iter()
                .any(|s| s.starts_with("data:")),
            "请求体任何位置都不得再出现 data: URI 前缀"
        );

        // ⑤ 载荷是**裸 base64**（无 `data:` URI 前缀），且可逐字节还原
        let payload = body
            .get("audio_base64")
            .and_then(Value::as_str)
            .expect("audio_base64 必须是字符串");
        assert!(
            !payload.starts_with("data:"),
            "载荷不得再带 data: URI 前缀（那是厂商报文习惯，服务端只要字节）"
        );
        assert_eq!(
            BASE64.decode(payload).unwrap(),
            webm_bytes(),
            "base64 载荷必须能还原回原始采集字节"
        );
    }

    /// 通话上下文：成对才追加 `project_id` / `task_id`，缺一侧 / 空白一律不带。
    #[test]
    fn f1_4_asr_request_carries_paired_call_context_only() {
        let with_ctx = prepare_asr_body(webm_bytes(), TEST_AGENT, Some(("prj-1", "task-2")))
            .expect("合法输入应构造成功");
        assert_eq!(
            with_ctx.get("project_id").and_then(Value::as_str),
            Some("prj-1"),
            "通话模式拨号成功后应回填 project_id"
        );
        assert_eq!(
            with_ctx.get("task_id").and_then(Value::as_str),
            Some("task-2"),
            "通话模式拨号成功后应回填 task_id"
        );

        // 半绑定 / 空白：两侧都不出现（与后端 call_context 的成对口径一致）
        for ctx in [Some(("prj-1", "")), Some(("", "task-2")), Some((" ", " "))] {
            let body = prepare_asr_body(webm_bytes(), TEST_AGENT, ctx).expect("合法输入应构造成功");
            let obj = body.as_object().expect("请求体必须是 JSON 对象");
            assert!(
                !obj.contains_key("project_id") && !obj.contains_key("task_id"),
                "半绑定 / 空白上下文不得进报文（ctx={ctx:?}）"
            );
            assert_eq!(obj.len(), 4, "无上下文时顶层键仍恰好四个");
        }
    }

    // ───────────── F1-4 配套：响应解析 ─────────────

    /// 响应解析锁定 `data.text`（**不是**厂商的 `output.text`），并读出四个诊断字段。
    #[test]
    fn f1_4_asr_response_reads_text_from_envelope_data() {
        let raw = serde_json::json!({
            "code": 0,
            "message": "ok",
            "data": {
                "text": "你好，世界",
                "sentences": ["你好，", "世界"],
                "provider_id": "p1",
                "model_name": "m1",
                "bytes": 19953,
                "magic16": "1a45dfa39f428681"
            }
        });
        let t = parse_asr_response(&raw).expect("定稿形状必须解析成功");
        assert_eq!(t.text, "你好，世界");
        assert_eq!(t.provider_id.as_deref(), Some("p1"));
        assert_eq!(t.model_name.as_deref(), Some("m1"));
        assert_eq!(t.bytes, Some(19953));
        assert_eq!(t.magic16.as_deref(), Some("1a45dfa39f428681"));
    }

    /// 反证（证伪能力）：厂商旧形状 `{output:{text}}` **必须解析失败**。
    ///
    /// 这条是「不再兼容旧形状」的机器判据。若哪天有人为了「兼容」加回一条
    /// `pointer("/output/text")` 兜底，这条会红——那正是要拦的退化。
    #[test]
    fn f1_4_vendor_output_text_shape_is_rejected() {
        let vendor = serde_json::json!({ "output": { "text": "旧形状" } });
        match parse_asr_response(&vendor) {
            Err(VoiceNetError::BadAsrResponse(_)) => {}
            other => panic!("厂商旧形状必须被拒，实际：{other:?}"),
        }
        // 信封在但 text 缺失 → 同样拒
        let no_text = serde_json::json!({ "code": 0, "data": { "sentences": [] } });
        assert!(matches!(
            parse_asr_response(&no_text),
            Err(VoiceNetError::BadAsrResponse(_))
        ));
        // data 不是对象 → 同样拒
        let bad_data = serde_json::json!({ "code": 0, "data": 42 });
        assert!(matches!(
            parse_asr_response(&bad_data),
            Err(VoiceNetError::BadAsrResponse(_))
        ));

        // ⚠️ 上一条只证明「没有 data 时拒」，**证不了「text 从哪读」**：
        // 畸形的 vendor 形状在「信封必须含 data 对象」那一步就先被拦下了，
        // 于是哪怕把取值路径改回 `pointer("/output/text")` 也照样通过 —— 这是一条
        // 会盲目通过的口子（本轮缺陷注入 A6 实测抓到的）。
        //
        // 补一条能真正证伪的形状：**信封在、data 在、但 text 只在 output 里**。
        // 正确的实现必须拒（data.text 缺失）；读错路径的实现会返回成功 → 红。
        let text_only_in_output = serde_json::json!({
            "code": 0,
            "data": { "sentences": ["你好"] },
            "output": { "text": "厂商旧位置" }
        });
        match parse_asr_response(&text_only_in_output) {
            Err(VoiceNetError::BadAsrResponse(_)) => {}
            other => panic!(
                "text 只在 output 里、data 里没有时**必须拒**（取值路径只能是 data.text），实际：{other:?}"
            ),
        }
    }

    /// TTS 流 URL：`text` / `agent_id` 必须被 URL 编码，且端点自带查询串时用 `&` 接。
    ///
    /// 中文与标点不编码的后果是「只合成前半句」——这类缺陷在音频里极难定位，
    /// 所以这条断言必须钉在字符串层。`agent_id` 带上后后端按 Agent 寻址语音会话。
    #[test]
    fn tts_stream_url_percent_encodes_text_and_respects_existing_query() {
        assert_eq!(
            tts_stream_url("/api/v1/voice/tts/stream", "你好，世界", TEST_AGENT),
            format!(
                "/api/v1/voice/tts/stream?text=%E4%BD%A0%E5%A5%BD%EF%BC%8C%E4%B8%96%E7%95%8C&agent_id={TEST_AGENT}"
            )
        );
        // 会截断查询串的字符必须转义
        assert_eq!(
            tts_stream_url("/api/v1/voice/tts/stream", "a&b#c", "agent&x"),
            "/api/v1/voice/tts/stream?text=a%26b%23c&agent_id=agent%26x"
        );
        // 端点已带查询串 → 用 & 接，不重复 ?
        assert_eq!(
            tts_stream_url("/api/v1/voice/tts/stream?voice=v1", "hi", ""),
            "/api/v1/voice/tts/stream?voice=v1&text=hi"
        );
        // unreserved 字符保持原样（不做多余转义）
        assert_eq!(
            tts_stream_url("/x", "abcXYZ019-_.~", ""),
            "/x?text=abcXYZ019-_.~"
        );
    }

    /// 控制帧寻址：`agent_id` 只走 query，body 仍是严格的 `{kind}`
    #[test]
    fn control_url_puts_agent_id_in_query_and_keeps_body_single_key() {
        assert_eq!(control_url(""), CONTROL_PATH);
        assert_eq!(
            control_url(TEST_AGENT),
            format!("{CONTROL_PATH}?agent_id={TEST_AGENT}")
        );
        assert_eq!(control_url("a b"), format!("{CONTROL_PATH}?agent_id=a%20b"));
        let body = build_control_request(ControlKind::BargeIn);
        let keys: Vec<&str> = body
            .as_object()
            .expect("body 必须是对象")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["kind"], "控制帧 body 键集必须恒等于 {{kind}}");
    }

    /// F3 反证：**容器不匹配时根本构造不出请求**，所以不存在「带着错配发出去」的路径。
    #[test]
    fn f3_cannot_build_request_from_mismatched_container() {
        let upload = AsrUpload::new(wav_bytes(), TEST_AGENT);
        assert!(upload.is_err(), "错配容器拿不到 AsrUpload，也就发不出请求");
    }

    /// F3-1 反向：**收件人为空时前端就地拒绝，一个字节都不发**。
    ///
    /// 这条比正向更关键：后端已把 `agent_id` 做成必填（缺则
    /// `kind_error("missing_agent_id")`），前端若发空串只是把一次必然失败的
    /// 往返换成一次本地错误，还会在日志里留下一条「请求失败」的假信号。
    #[test]
    fn f3_1_empty_agent_id_is_rejected_before_any_request() {
        // 纯空白也必须拒：后端 `handle_asr_with` 用的是 `trim()` 后判空，
        // 前端若放行 `"   "`，两边口径就不一致了。
        for blank in ["", "   ", "\t", "\n  "] {
            assert_eq!(
                AsrUpload::new(webm_bytes(), blank).unwrap_err(),
                VoiceNetError::MissingAgentId,
                "空 / 纯空白 agent_id 必须被拒：{blank:?}"
            );
        }
        // 正向对照：非空时构造得出来，证明上面拒的是「空」而不是「全都拒」
        assert!(AsrUpload::new(webm_bytes(), TEST_AGENT).is_ok());
        // 错误文本要能自己说清为什么（诊断价值）
        let text = VoiceNetError::MissingAgentId.to_string();
        assert!(text.contains("agent_id"), "错误文本应点名 agent_id：{text}");
    }

    /// F3-4：`agent_id` 从调用方**一路透到报文里**（不是只在某一层存在）。
    ///
    /// # 这条断言是被一次真实缺陷注入逼出来的
    ///
    /// 第一版把「构造 upload → 构造报文」写在 `upload_asr` 内部，用
    /// `AsrUpload::new(bytes, String::new())` 把调用方的 `agent_id` 丢掉，
    /// **597 条测试全绿**——因为没有任何断言跨过那道 async 边界。
    /// 抽成 [`prepare_asr_body`] 之后，这条计数断言才真正覆盖住透传链。
    ///
    /// 判据形态照 F2-2 的接缝纪律：断言**值真的到了**，不是断言「某处打了日志」。
    #[test]
    fn f3_4_agent_id_reaches_the_request_body() {
        for agent in [
            "a1",
            "000000006aae6de3bbb3f4d0",
            "agent-with-unicode-智能体",
        ] {
            let body = prepare_asr_body(webm_bytes(), agent, None).expect("合法输入应构造成功");
            assert_eq!(
                body.get("agent_id").and_then(Value::as_str),
                Some(agent),
                "调用方给的 agent_id 必须原样出现在报文里（agent={agent}）"
            );
        }
        // 反向：空收件人在接缝处就被拒，且**拿不到报文**（不是拿到一个空键的报文）
        assert_eq!(
            prepare_asr_body(webm_bytes(), "", None).unwrap_err(),
            VoiceNetError::MissingAgentId,
            "空收件人必须在构造报文之前失败"
        );
        // 反向：容器错配同样拿不到报文（两个断言在同一接缝上，顺序无关紧要，都得拦）
        assert!(prepare_asr_body(wav_bytes(), TEST_AGENT, None).is_err());
    }

    /// F3-3：`message_id` / `injected` 解析 —— 带两字段
    #[test]
    fn f3_3_parse_transcript_with_landing_fields() {
        let raw = serde_json::json!({
            "code": 0,
            "data": {
                "text": "你好",
                "message_id": "msg_01a26a2f0d4e7912b6399b467c350c3a",
                "injected": true,
            }
        });
        let t = parse_asr_response(&raw).expect("形状正确应解析成功");
        assert_eq!(t.text, "你好");
        assert_eq!(
            t.message_id.as_deref(),
            Some("msg_01a26a2f0d4e7912b6399b467c350c3a")
        );
        assert!(t.injected);
    }

    /// F3-3：只带 `text` —— 两字段缺失时 `injected == false` 且**不报错**
    ///
    /// 这是「后端可能先于前端上线」的兼容判据：旧后端不返回这两个字段是
    /// 正常形态，不该让整次转写失败。
    #[test]
    fn f3_3_missing_landing_fields_default_to_not_injected() {
        let raw = serde_json::json!({ "code": 0, "data": { "text": "只有文本" } });
        let t = parse_asr_response(&raw).expect("缺两字段是兼容形态，不是解析失败");
        assert_eq!(t.text, "只有文本");
        assert_eq!(t.message_id, None);
        assert!(!t.injected, "缺失时默认 false，不许当成 true 或报错");
    }

    /// F3-3：畸形 `injected`（字符串 / 数字 / null）→ 一律 `false`，且不报错
    ///
    /// 宁少报不多报：`injected=true` 是「具备注入条件」的强断言，
    /// 畸形值不配得到它。
    #[test]
    fn f3_3_malformed_injected_is_false_not_an_error() {
        for bad in [
            serde_json::json!("true"),
            serde_json::json!(1),
            serde_json::json!(null),
            serde_json::json!({ "v": true }),
        ] {
            let raw = serde_json::json!({ "code": 0, "data": { "text": "x", "injected": bad } });
            let t = parse_asr_response(&raw)
                .unwrap_or_else(|e| panic!("畸形 injected 不该让整次转义失败：{e:?}，值={bad}"));
            assert!(!t.injected, "畸形 injected={bad} 必须落到 false");
        }
    }

    // ───────────── AC-F1：TTS 帧解析 ─────────────

    /// F1：单帧解析 → AudioChunk（bytes / seq / last 三字段对齐）
    #[test]
    fn f1_parse_single_frame_into_audio_chunk() {
        let raw = vec![0xAAu8, 0xBB, 0xCC];
        let b64 = BASE64.encode(&raw);
        let chunk = parse_tts_frame(&frame_json(&b64, 7, false)).expect("合法帧必须能解析");

        assert_eq!(chunk.bytes, raw, "base64 必须还原成原始字节");
        assert_eq!(chunk.seq, 7);
        assert!(!chunk.last);
    }

    /// F1：终结帧照常产出（`bytes` 空、`last` 真），不被解析层私自吞掉
    #[test]
    fn f1_terminator_frame_is_preserved_for_queue_to_reject() {
        let chunk = parse_tts_frame(&frame_json("", 12, true)).expect("终结帧必须能解析");
        assert!(chunk.bytes.is_empty());
        assert!(chunk.last);
        assert_eq!(chunk.seq, 12);
    }

    /// F1：多帧 SSE 负载逐帧解析，顺序与到达顺序一致（注入序列 == 解析序列）
    #[test]
    fn f1_parse_stream_keeps_arrival_order() {
        let payload = [
            format!("data: {}", frame_json(&BASE64.encode([1u8]), 0, false)),
            String::new(),
            ": keep-alive".to_string(),
            format!(
                "event: message\ndata: {}",
                frame_json(&BASE64.encode([2u8, 2]), 1, false)
            ),
            format!("data: {}", frame_json("", 2, true)),
        ]
        .join("\n");

        let (chunks, err) = parse_tts_stream(&payload);
        assert!(err.is_none(), "合法负载不该报错：{err:?}");
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].bytes, vec![1]);
        assert_eq!(chunks[1].bytes, vec![2, 2]);
        assert_eq!(chunks[2].seq, 2);
        assert!(chunks[2].last, "最后一帧必须是终结帧");
    }

    /// F1：坏帧不吞掉整段——已解析的块要留下，错误单独返回
    #[test]
    fn f1_bad_frame_does_not_discard_earlier_chunks() {
        let payload = format!(
            "data: {}\ndata: {{not-json}}\ndata: {}",
            frame_json(&BASE64.encode([9u8]), 0, false),
            frame_json(&BASE64.encode([8u8]), 1, false),
        );
        let (chunks, err) = parse_tts_stream(&payload);
        assert_eq!(chunks.len(), 1, "坏帧之前的块必须留下");
        assert!(matches!(err, Some(VoiceNetError::FrameNotJson(_))));
    }

    /// F1：缺 audio 字段 / base64 坏 都各自报准，不笼统说「解析失败」
    #[test]
    fn f1_missing_audio_and_bad_base64_are_distinguished() {
        assert!(matches!(
            parse_tts_frame(r#"{"seq":0,"last":false}"#),
            Err(VoiceNetError::FrameMissingAudio(_))
        ));
        assert!(matches!(
            parse_tts_frame(r#"{"audio":"!!!not-base64!!!","seq":0,"last":false}"#),
            Err(VoiceNetError::BadBase64(_))
        ));
    }

    /// F1：端点空地址 → 不订阅（避免为不存在的路由发请求）
    #[test]
    fn f1_endpoint_disabled_when_url_blank() {
        assert!(!VoiceStreamEndpoint::new("").is_enabled());
        assert!(!VoiceStreamEndpoint::new("   ").is_enabled());
        assert!(VoiceStreamEndpoint::new("/api/v1/voice/tts").is_enabled());
    }

    // ─────────────── F2：控制帧上行 ───────────────

    /// F2-1：三个 kind 的线上取值逐字钉死。
    ///
    /// 与后端常量的双向 grep 对照在交付说明里给（跨 crate 读不到源码，硬把
    /// `include_str!("../../../src/...")` 塞进前端测试会让 `frontend` 单独
    /// 构建时崩掉）——这里守的是「本侧不许被悄悄改字」。
    #[test]
    fn f2_1_control_kind_literals_are_frozen() {
        assert_eq!(ControlKind::BargeIn.as_str(), "barge_in");
        assert_eq!(ControlKind::VadStart.as_str(), "vad_start");
        assert_eq!(ControlKind::VadEnd.as_str(), "vad_end");
    }

    /// F2 补充断言（订正块新增）：请求体**顶层键只有一个** `kind`。
    ///
    /// 反向守：若哪天有人把作废的 `session_id` / `at_ms` 加回来，`keys().count()`
    /// 立刻从 1 变 3，这条会红。
    #[test]
    fn f2_control_request_body_has_exactly_one_top_level_key() {
        for kind in [
            ControlKind::BargeIn,
            ControlKind::VadStart,
            ControlKind::VadEnd,
        ] {
            let body = build_control_request(kind);
            let obj = body.as_object().expect("控制帧必须是 JSON 对象");
            assert_eq!(
                obj.keys().count(),
                1,
                "顶层键集必须恒等于 {{kind}}，实际：{body}"
            );
            assert_eq!(obj.get("kind").and_then(Value::as_str), Some(kind.as_str()));
            // 冗余但显式：订正块点名作废的两个字段，一个都不许回来
            assert!(!obj.contains_key("session_id"), "session_id 是作废的死字段");
            assert!(!obj.contains_key("at_ms"), "at_ms 是作废的死字段");
        }
    }

    /// 四态解析：**只认 `ApiResponse` 信封**（B1 handler 的定稿形状）
    #[test]
    fn f2_control_response_parses_four_dispositions() {
        let cases = [
            ("ignored_not_enabled", ControlDisposition::IgnoredNotEnabled),
            ("ignored_idle", ControlDisposition::IgnoredIdle),
            ("cancelled", ControlDisposition::Cancelled),
            ("counted", ControlDisposition::Counted),
        ];
        for (raw, expected) in cases {
            let enveloped = serde_json::json!({ "data": { "disposition": raw } });
            assert_eq!(
                parse_control_response(&enveloped).expect("信封形状必须能解析"),
                expected
            );
        }
        // 只有 ignored_not_enabled 是异常
        assert!(!ControlDisposition::IgnoredNotEnabled.is_normal());
        assert!(ControlDisposition::IgnoredIdle.is_normal());
        assert!(ControlDisposition::Cancelled.is_normal());
        assert!(ControlDisposition::Counted.is_normal());
    }

    /// 收窄的反向守：**裸 `{"disposition":…}` 必须报错**。
    ///
    /// 这条守的是「解析不许悄悄兼容两种形状」——兼容会把「后端换了形状」变成
    /// 一个看不见的事件。
    #[test]
    fn f2_bare_disposition_without_envelope_is_rejected() {
        let bare = serde_json::json!({ "disposition": "counted" });
        assert!(
            matches!(
                parse_control_response(&bare),
                Err(VoiceNetError::BadControlResponse(_))
            ),
            "缺 data 信封必须报错，不许兼容裸形状"
        );
    }

    /// 未知 disposition **报错不降级**：契约漂移必须看得见一次
    #[test]
    fn f2_unknown_disposition_is_rejected_not_downgraded() {
        let raw = serde_json::json!({ "data": { "disposition": "accepted" } });
        match parse_control_response(&raw) {
            Err(VoiceNetError::BadControlResponse(m)) => {
                assert!(m.contains("accepted"), "错误里要带原文才追得动：{m}")
            }
            other => panic!("未知 disposition 必须报错，实际：{other:?}"),
        }
    }

    /// 缺 disposition 也报同一类形状错（不与其他错误混为一谈）
    #[test]
    fn f2_control_response_missing_disposition_is_rejected() {
        let raw = serde_json::json!({ "data": { "accepted": true } });
        assert!(matches!(
            parse_control_response(&raw),
            Err(VoiceNetError::BadControlResponse(_))
        ));
    }
}
