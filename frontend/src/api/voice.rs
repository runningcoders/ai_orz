//! 语音两条网络通道：**TTS 下行流解析** + **ASR 上行请求构造**。
//!
//! # 为什么解析与订阅分家
//!
//! 本文件**一行浏览器 API 都不碰**：帧解析、容器断言、请求体构造全是纯函数，
//! 于是 `cargo test`（host target）能真跑断言，而真正的 `EventSource` 接线留在
//! [`crate::components::voice::runtime`]。判据（AC-F1 / AC-F3）要的是「用注入的
//! 帧序列断言形状对不对」，不是「连上真端点」——后者无法在门禁里复现。
//!
//! # 后端还没有语音 HTTP 端点
//!
//! 实勘 `src/handlers/` 只有 a2a / finance / health / hr / organization / project /
//! system / user，**没有 voice / tts / asr**。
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
//! ② 真端点上行（服务端无 `/api/v1/voice/asr`，结构性阻塞）。
//! 只写「未实测」三个字不区分这两处，下一个人会拿它去重建一层容器收敛。
//!
//! # AC-F3：报文形状归属 —— 这是**临时占位**，不是本仓前端契约
//!
//! `upload_asr` 打的是**本仓自己的** `ASR_UPLOAD_PATH`，不是厂商端点；但请求体由
//! `build_asr_request` 构造，产的是 DashScope 厂商报文形状。而服务端
//! `/api/v1/voice/asr` **尚不存在**（见上），形状无从约定。
//!
//! ⇒ 本形状是**未定契约的临时占位**：照抄厂商协议，**端点落地时以服务端契约为准**，
//! 前端这一段可整块替换。它**不是**「协议要求」，也**不是**前端固定契约。
//!
//! 落点纪律（选 AC-F3 (a)：保留但降级为暂定）：
//!
//! - doc 明确写「临时占位」，不写「协议要求」；
//! - 单测只断言到「含容器声明 + base64 载荷」这一层，**不断言整棵 JSON 树**
//!   ——否则日后端点一定契约，这条测试立刻变成阻碍；
//! - `sniff_container` + `AsrUpload` **保留不动**：那是本侧对自己采集字节的断言，
//!   归属正当，与服务端契约无关。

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
    pub fn new(bytes: Vec<u8>) -> Result<Self, VoiceNetError> {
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
        })
    }
}

/// 构造 ASR 上行请求体（纯函数，无 IO）。
///
/// 报文形状与后端 `src/pkg/adapter/audio.rs::encode_asr_request` **逐字段同构**：
///
/// ```json
/// { "model": "<model_name>",
///   "input": { "messages": [ { "role": "user",
///     "content": [ { "type": "input_audio",
///                    "input_audio": { "data": "data:audio/webm;codecs=opus;base64,<...>" } } ] } ] },
///   "parameters": { "format": "webm" } }
/// ```
///
/// ⚠️ **这份形状是未定契约的临时占位，不是本仓前端的固定契约，也不是「协议要求」。**
/// 服务端 `/api/v1/voice/asr` 尚不存在（见模块文档），上下行形状无从约定；本形状照抄
/// DashScope 厂商协议，**端点落地时以服务端契约为准**，前端这一段可整块替换。
///
/// `parameters.format` 恒下发、取值只来自 `AsrUpload::format`：这是**本占位形状的
/// 自洽性**要求（mime 与 format 两处独立写死必然漂移成一条静默错误请求），
/// 不是对下游协议的承诺。
pub fn build_asr_request(model: &str, upload: &AsrUpload) -> Value {
    let encoded = BASE64.encode(&upload.bytes);
    serde_json::json!({
        "model": model,
        "input": {
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "input_audio",
                    "input_audio": {
                        "data": format!("data:{};base64,{}", upload.mime, encoded),
                    },
                }],
            }],
        },
        "parameters": {
            "format": upload.format,
        },
    })
}

/// TTS 流地址：**由上游注入，不在这里硬编**。
///
/// 后端目前没有语音 HTTP 端点（实勘见模块文档），所以本类型只承载「地址是什么」，
/// 不假设它存在。空 URL 表示「本会话没有 TTS 流」，订阅层据此保持关闭。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VoiceStreamEndpoint {
    /// 完事地址（含查询参数）；空表示未启用
    pub url: String,
}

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
pub const TTS_STREAM_PATH: &str = "/api/v1/voice/tts/stream";

/// 上行 ASR 的路径（同上）
pub const ASR_UPLOAD_PATH: &str = "/api/v1/voice/asr";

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

/// 把 ASR 字节上行到服务端，返回下游原始响应 JSON。
///
/// 这是 [`build_asr_request`] 的**唯一真实调用方**——AC-F0 的容器断言在这里
/// 是必经之路：`upload` 只能由 [`AsrUpload::new`] 产出，拿不到就发不出去。
///
/// 失败分两类，都带着可诊断信息：
/// - 容器错配 → [`AsrUploadError::Local`]（**请求根本没发出去**）
/// - 网关/网络错误 → [`AsrUploadError::Network`]（含 path / status / body 预览）
pub async fn upload_asr(
    model: &str,
    audio_bytes: Vec<u8>,
) -> Result<serde_json::Value, AsrUploadError> {
    // ① 容器断言先于任何网络动作：错配的字节一个都不发
    let upload = AsrUpload::new(audio_bytes)?;
    // ② 报文按下游协议形状构造（不走本仓 ApiResponse 信封）
    let body = build_asr_request(model, &upload);
    // ③ 发出去
    crate::api::api_post_json_raw(ASR_UPLOAD_PATH, &body)
        .await
        .map_err(AsrUploadError::Network)
}

/// 一次性拉取 TTS 流的全部帧（**非流式**，用于当前后端形态）。
///
/// 为什么不是 `EventSource`：后端还没有语音 HTTP 端点，也没有 SSE 路由，
/// 用 `EventSource` 订阅一条不存在的路径只会得到一个立即重连的死循环。
/// 这里走「普通 GET 拿文本 → 交给 [`parse_tts_stream`]」——两者的解析完全一致，
/// 等后端把流式端点做出来，把本函数换成 `use_event_source` 即可，
/// **解析层一行不用改**（这正是把解析拆成纯函数的目的）。
pub async fn fetch_tts_stream(
    endpoint: &VoiceStreamEndpoint,
) -> Result<Vec<AudioChunk>, VoiceNetError> {
    if !endpoint.is_enabled() {
        return Ok(Vec::new());
    }
    let text = crate::api::api_get_text(&endpoint.url)
        .await
        .map_err(|e| VoiceNetError::FrameNotJson(format!("拉取 TTS 流失败：{e}")))?;
    let (chunks, err) = parse_tts_stream(&text);
    match err {
        Some(e) => Err(e),
        None => Ok(chunks),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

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
    /// 分支细节，服务端契约落地就会变；测试绑在路径上等于给正确变更上锁。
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
        let up = AsrUpload::new(webm_bytes()).expect("WebM 字节应通过断言");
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
        let err = AsrUpload::new(wav_bytes()).expect_err("WAV 字节冒充 WebM 必须被拒");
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
        let text = AsrUpload::new(wav_bytes()).unwrap_err().to_string();
        assert!(text.contains("音频容器错配"), "错误文本应指明错配：{text}");
        assert!(text.contains("webm"), "错误文本应含声明容器：{text}");
        assert!(text.contains("wav"), "错误文本应含实测形态：{text}");
    }

    /// 空片单独归因，不混进「错配」：否则 MediaRecorder 停止补发的那一片
    /// 会被当成容器缺陷上报，把真实错配信号淹掉。
    #[test]
    fn f0_empty_audio_is_a_distinct_error() {
        assert_eq!(
            AsrUpload::new(Vec::new()).unwrap_err(),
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
    /// 作用域刻意收窄到 AC-F3 (a) 允许的那一层：本形状是未定契约的**临时占位**
    /// （服务端 `/api/v1/voice/asr` 尚不存在），所以只断言两件与本侧采集字节直接
    /// 相关的事 ——
    ///   ① 存在一段以 `data:<固定容器>;base64,` 起头的载荷（声明与字节同源）；
    ///   ② 该 base64 段能解回**原始字节**（没被截断/换表）。
    ///
    /// **不**断言 `model` / `role` / `type` / `parameters.format` 的 JSON 树路径：
    /// 那是厂商报文的分支形状，服务端契约一落地就会变，锁死它等于用测试挡住正确变更。
    /// 载荷定位也不写树路径，而是递归收集所有字符串 —— 测试不绑定形状。
    ///
    /// 「`parameters.format` 与容器同源」这条判据**没有丢**，它改在 `AsrUpload` 层
    /// 断言（见 `f0_webm_bytes_pass_and_format_derives_from_mime`）：
    /// 判据留在值上，不留在树形状上。
    #[test]
    fn f3_asr_request_carries_container_declaration_and_payload() {
        let up = AsrUpload::new(webm_bytes()).unwrap();
        let body = build_asr_request("qwen-audio-3.0-asr-flash", &up);

        let prefix = format!("data:{};base64,", ASR_CONTAINER_MIME);
        let data = collect_strings(&body)
            .into_iter()
            .find(|s| s.starts_with(prefix.as_str()))
            .unwrap_or_else(|| panic!("请求体里必须有一段以 {prefix} 起头的载荷"));

        // ② base64 部分必须能还原回原始字节（防止编码被截断/换表）
        let payload = data
            .split_once("base64,")
            .expect("必须是 base64 data URI")
            .1;
        assert_eq!(
            BASE64.decode(payload).unwrap(),
            webm_bytes(),
            "base64 载荷必须能还原回原始采集字节"
        );
    }

    /// F3 反证：**容器不匹配时根本构造不出请求**，所以不存在「带着错配发出去」的路径。
    #[test]
    fn f3_cannot_build_request_from_mismatched_container() {
        let upload = AsrUpload::new(wav_bytes());
        assert!(upload.is_err(), "错配容器拿不到 AsrUpload，也就发不出请求");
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
}
