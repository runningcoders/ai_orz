//! 语音出站协议编解码（唯一翻译点：**纯函数，零 IO**）
//!
//! # 分层边界（双轴解耦的最内层）
//!
//! ```text
//! AsrDao / TtsDao (trait, service/dao/audio)   ← 业务层：耳朵 / 嘴巴两条业务线
//!   └─ AsrProvider / TtsProvider (pkg/provider) ← 协议层：按 provider 分发 + 组包发包解码
//!       ├─ AudioTransport (pkg/provider)       ← 通用基建，测试替身注入点 B
//!       └─ 本模块（codec，纯函数）              ← 单测直接打，无需替身、无需 tokio
//! ```
//!
//! 本模块**只做字节 ↔ 结构的翻译**：
//! - 无 `async`、无 `reqwest`、无 `tokio::time`、无 `std::fs`、无全局时钟；
//! - 断言方式是「给定输入 → 断言输出结构」，与网络无关（判据 O9：本模块的单测
//!   一律 `#[test]`，**不用** `#[tokio::test]`——不需要任何 runtime 就能跑）。
//!
//! # 「半包」为什么必须按字节切、不能按 `str` 切（判据 O6）
//!
//! 流式 TTS 响应是 SSE：一行一帧。传输层交给我们的字节块边界是**任意**的——可能
//! 切在 UTF-8 多字节字符中间（中文一个字 3 字节）、切在 JSON 转义序列中间、
//! 也可能恰好切在行边界。所以 [`decode_tts_chunk`] 的 `carry` 是 **`Vec<u8>`**，
//! 只按 ASCII `\n`（0x0A）判定行结束：
//!
//! - `\n` 不可能出现在 UTF-8 多字节序列内部 ⇒ 一条「完整行」必然是合法 UTF-8，
//!   按 `str` 解析不会因半包而失败；
//! - 未满一行的字节原样留在 `carry`，下次续上 ⇒ 重组结果与一次性喂入**逐字节相同**。
//!
//! 若把 `carry` 写成 `String` 并在每次 `from_utf8` 失败时丢弃/替换，切在多字节中间的
//! 那一块会被静默毁掉——音频流不会报错，只会「听起来中间有杂音」，最难查的那一类。
//!
//! # 外部协议事实（方案 v1.1 §九，文档实读；本模块只编码其形状）
//!
//! - ASR 非实时：`POST {base}/api/v1/services/aigc/multimodal-generation/generation`，
//!   ≤5 分钟 / ≤2GB，返回 `output.text` / `output.sentence[].text`；
//! - TTS：`POST {base}/api/v1/services/audio/tts/SpeechSynthesizer`，`input.voice` **必填**，
//!   流式响应 `output.audio.data`（base64 音频块），终结帧 `output.finish_reason=stop`。
//!
//! **三套语音 base_url 域完全不同**（Token Plan / 按量付费 / 实时 WS 三者互不相通），
//! 故本模块**不内建任何默认域名**：`base_url` 的必填校验在 gateway 层（判据 O2），
//! 缺了就一个字节都不发出去。

use crate::models::model_provider::ModelProviderPo;
use base64::Engine as _;
use common::enums::{ProviderType, VoiceStyle};
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde_json::{Value, json};

// ==================== 错误构造（本模块唯一构造点） ====================
//
// 为什么不用 `err!` 的 inline `field: {..}` 分支：该分支展开为 `field.into()`，
// 而 `ErrorField` 未实现 `From<serde_json::Value>`，**编译不过**。
// 统一走下面两个 helper 还有一个更要紧的好处：`kind` 判别字段只有一条写入路径。
// 判据 O5 要求「三种 malformed 各自独立可断言」，靠的就是 `field.kind` 的取值；
// 若每处各写一遍 setter，迟早出现拼写不一致而测试仍然绿的情况。

/// 构造带 `kind` 判别字段的错误
fn kind_error(kind: &str, code: ErrorCode, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(code, message).with_field(field)
}

/// 构造带 `kind` 判别字段 + source 链的错误
fn kind_error_with_source<E>(kind: &str, code: ErrorCode, message: String, source: E) -> Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    kind_error(kind, code, message).with_source(source)
}

/// ASR 路径（相对 `base_url`，由 provider 显式配置域名，本模块不内建默认值）
pub const ASR_PATH: &str = "/api/v1/services/aigc/multimodal-generation/generation";
/// TTS 路径（同上；三套语音端点域互不相同，无缺省兜底）
pub const TTS_PATH: &str = "/api/v1/services/audio/tts/SpeechSynthesizer";
/// TTS 下行音频格式（mp3：前端 `decodeAudioData` 原生支持，无需额外解码器）
///
/// ⚠️ **联调待补**：采样率/声道与前端解码器的匹配由联调阶段实测确认（设计 §9.5
/// [联调待补-2]）。本值不是「已校准」结论。
pub const TTS_AUDIO_FORMAT: &str = "mp3";
/// TTS 下行音频 MIME（与 [`TTS_AUDIO_FORMAT`] 同源的 mp3 媒体类型；落附件时使用）
pub const TTS_AUDIO_MIME: &str = "audio/mpeg";
/// TTS 下行采样率（Hz）
pub const TTS_SAMPLE_RATE: u32 = 24_000;

/// ASR 转写结果（gateway 返回值；`sentences` 保留上游分句，供后续按句播报）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrTranscript {
    /// 整段转写文本（已 trim，非空）
    pub text: String,
    /// 上游给出的分句文本（按序、已 trim、跳过空片）
    pub sentences: Vec<String>,
}

/// TTS 音频块（流式响应的一帧解码结果）
///
/// 定义已上移至 `common::api::voice::AudioChunk`——它是**前后端共享的播放单元契约**
/// （与 `SpeechSegment` 同族：一个是文本播放单元，一个是音频播放单元）。前端只依赖
/// `common`、不依赖主 crate，契约留在此处会让前端只能镜像出同形结构。
/// 此处 `pub use` 保持本模块既有导入路径与全部调用点零改动（gateway 签名、判据 O1~O11 不受影响）。
pub use common::api::voice::AudioChunk;

/// 从字节魔数判定 ASR 上行音频的容器：返回 `(format, mime)`（纯函数，零 IO）
///
/// 两个返回值同出一处判定：`format` 填报文 `parameters.format`，`mime` 填 data URL 的
/// mediatype。调用方只消费结论，不需要（也不允许）自己再判一次容器。
///
/// # 为什么要从字节推导
///
/// 2026-12-11 单变量探针（真凭据、真端点 `qwen-audio-3.0-asr-flash`）：**同端点、同报文、
/// 同声明**（`parameters.format="wav"` + `data:audio/wav;base64,…`），**只换字节**——
///
/// | 上行字节 | 容器魔数 | HTTP | 响应体 | 转写 |
/// |---|---|---|---|---|
/// | mp3（ID3v2，63,451 B） | `49 44 33` | 200 | 3,421 B | 正确 |
/// | WebM/Opus（EBML，19,953 B） | `1a 45 df a3` | 200 | **同样 3,421 B**（逐字节同长） | **逐字相同** |
///
/// ⇒ 下游当时**按字节魔数嗅探**，不看声明（证据节点
/// `kn_01a266b3ade67a9288329ba3b7e04955`《协议声明 ≠ 解码依据》）。那笔账的问题是
/// 「能跑通靠一个没写进任何对外契约的实现细节」——厂商哪天改成校验声明，线上就是静默失败。
/// 所以声明改由本函数从字节推导：报文自洽，不再依赖对方的宽容。
///
/// # 判据（全部落在前 12 字节内，逐条前缀比对、命中即返回）
///
/// - WebM/EBML：`1a 45 df a3`
/// - MP3：`ID3`（`49 44 33`，ID3v2 标签头）或帧同步 `ff f3` / `ff fb`
/// - WAV：`RIFF`（`52 49 46 46`）**且**偏移 8..12 是 `WAVE`（`57 41 56 45`）——
///   两段都要，只认 `RIFF` 会把其它 RIFF 容器（AVI 等）误判成 wav
/// - OGG：`OggS`（`4f 67 67 53`）
/// - 其余 → 哨兵 `("unknown", "application/octet-stream")`
///
/// # 未知字节不许当 wav
///
/// 兜底是哨兵，不是 wav——猜成 wav 是「把猜错写死进报文」。也不能返回 `("", "")`：
/// `data:;base64,…` 按 RFC 2397 不是畸形，而是**合法但撒谎**（缺 mediatype 时默认
/// `text/plain;charset=US-ASCII`，等于声明「这是文本」）。哨兵让报文自洽且可诊断。
///
/// # 留痕不在这里
///
/// 本函数零 IO、不打日志（判据 O9：codec 连 runtime 都不需要）。未知容器在
/// `pkg::provider::audio::transcribe` 的既有 INFO 里以 `declared_format=unknown` 可见。
#[must_use]
pub fn sniff_audio_container(bytes: &[u8]) -> (&'static str, &'static str) {
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return ("webm", "audio/webm;codecs=opus");
    }
    if bytes.starts_with(b"ID3")
        || bytes.starts_with(&[0xff, 0xf3])
        || bytes.starts_with(&[0xff, 0xfb])
    {
        return ("mp3", "audio/mpeg");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return ("wav", "audio/wav");
    }
    if bytes.starts_with(b"OggS") {
        return ("ogg", "audio/ogg");
    }
    ("unknown", "application/octet-stream")
}

/// 构造 ASR 请求报文（纯函数，无校验、无 IO）
///
/// `base_url` 的必填校验**不在这里**：本函数签名不返回 `Result`，而「缺 base_url 就
/// 一个字节都不发」由 gateway 在调用本函数之前判定（判据 O2 要求 `calls() == 0`，
/// 即校验必须发生在 transport 之前）。
///
/// # 声明从字节推导（本函数是唯一的容器判定点）
///
/// `parameters.format` 与 data URL 的 mediatype **都**来自 [`sniff_audio_container`]：
/// 报文里的声明恒等于该字节的容器判定结果，不存在第二条赋值路径（没有常量、没有
/// provider 层二次判定）。
///
/// | 上行字节 | 报出的 `format` | 报出的 mediatype |
/// |---|---|---|
/// | WebM/EBML `1a 45 df a3` | `webm` | `audio/webm;codecs=opus` |
/// | mp3（`ID3` 或帧同步 `ff f3` / `ff fb`） | `mp3` | `audio/mpeg` |
/// | `RIFF`+`WAVE` | `wav` | `audio/wav` |
/// | `OggS` | `ogg` | `audio/ogg` |
/// | 其它 | `unknown` | `application/octet-stream` |
///
/// # 为什么 `parameters.format` 必须下发（不是「可选优化」）
///
/// 2026-12-11 真实端点实测（`qwen-audio-3.0-asr-flash`，Token Plan）：
///
/// | 请求 | HTTP | 响应体 |
/// |---|---|---|
/// | 带 `parameters.format`（真人语音 mp3） | **200** | `{"sentence":{...},"text":"我先去把那份文档翻出来…","output":{...},"usage":{"duration":3}}` |
/// | **完全不带 `parameters`** | 400 | **空体 `{}`**（2 字节） |
/// | 同报文同音频，换 `realtime-plus` | 200 | `{"status_message":"Success.","status_name":"Success"}` |
/// | 不存在的模型名 | 404 | `{"code":"InvalidParameter","message":"Model not exist."}` |
///
/// 结论：**400 空体的唯一成因是缺 `parameters.format`**，不是套餐未开通。
/// 上一轮把「同端点 realtime-plus 返 200」读成「asr-flash 未开通」是误判——
/// realtime-plus 对 `input_audio` 根本不做事，它回 200 只证明端点可达。
///
/// 故该键恒下发：[`sniff_audio_container`] 对任何输入都有返回值（含未知哨兵），
/// 不存在「漏填」这条路径。
///
/// 报文形状（dashscope 多模态 generation 口径）：
/// ```json
/// { "model": "<provider.model_name>",
///   "input": { "messages": [ { "role": "user",
///     "content": [ { "type": "input_audio",
///                    "input_audio": { "data": "data:<mediatype>;base64,<...>" } } ] } ] },
///   "parameters": { "format": "<format>" } }
/// ```
pub fn encode_asr_request(provider: &ModelProviderPo, audio_bytes: &[u8]) -> Value {
    let (declared_format, declared_mime) = sniff_audio_container(audio_bytes);
    let encoded = base64::engine::general_purpose::STANDARD.encode(audio_bytes);
    json!({
        "model": provider.model_name,
        "input": {
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "input_audio",
                    "input_audio": {
                        "data": format!("data:{declared_mime};base64,{encoded}"),
                    },
                }],
            }],
        },
        // 协议必填：缺此键下游回 400 空体（见本文档「为什么 parameters.format 必须下发」）。
        "parameters": {
            "format": declared_format,
        },
    })
}

/// 解析 ASR 响应字节（含 malformed 全部分支，判据 O5：**绝不返回默认值**）
///
/// 逐分支显式回答（无 `_ =>` 兜底）：
/// 1. 非合法 JSON（如 `{not json`）→ `Err`
/// 2. 缺 `output` 键（如 `{}`）→ `Err`
/// 3. `output` 为 `null` → `Err`
/// 4. `output.text` 缺失 / 非字符串 / trim 后为空 → `Err`
/// 5. 成功 → `AsrTranscript { text, sentences }`
///
/// 分支 4 的「空文本」不给 `Ok(text: "")`：空转写对上层无意义，且会让
/// V4 把一条空消息落库（W1 断言「正文等于转写文本」时静默通过）。
pub fn decode_asr_response(bytes: &[u8]) -> Result<AsrTranscript> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| {
        kind_error_with_source(
            "malformed_json",
            ErrorCode::ThirdPartyError,
            "ASR 响应不是合法 JSON".to_string(),
            e,
        )
    })?;

    let output = value.get("output").ok_or_else(|| {
        kind_error(
            "missing_output",
            ErrorCode::ThirdPartyError,
            "ASR 响应缺少 output 字段".to_string(),
        )
    })?;

    if output.is_null() {
        return Err(kind_error(
            "null_output",
            ErrorCode::ThirdPartyError,
            "ASR 响应 output 为 null".to_string(),
        ));
    }

    let text = output
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() {
        return Err(kind_error(
            "empty_text",
            ErrorCode::ThirdPartyError,
            "ASR 响应文本为空".to_string(),
        ));
    }

    // `output.sentence` 在真实响应里是**对象**（单句形态），不是数组：
    // 2026-12-11 实测 `qwen-audio-3.0-asr-flash` 返回
    // `{"output":{"sentence":{"sentence_id":1,...,"text":"…"},"text":"…"},"usage":{...}}`，
    // 且同内容在顶层还复制了一份 `sentence` / `text`。
    // 既有实现只按数组解，对真实响应会静默得到 `sentences: []`（text 仍对，
    // 故不报错）——分句信息白白丢失，下游「按句播报」会退化成整段。
    // 两种形态都接受：对象=单句，数组=多句（多句形态未经实测，属预留）。
    let sentences = match output.get("sentence") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Some(Value::Object(_)) => output
            .get("sentence")
            .and_then(|s| s.get("text"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    Ok(AsrTranscript {
        text: text.to_string(),
        sentences,
    })
}

/// 标准音色风格 → DashScope 原生族 `input.voice` 音色参数
///
/// 业务层只认语义档位（`VoiceStyle`），具体音色标识只出现在协议层的这张翻译表里。
/// 当前仅覆盖 DashScope（Qwen）TTS 的常见音色；未列出的厂商返回 `None`，
/// 由 [`resolve_tts_voice`] 回落模型默认音色。
///
/// ⚠️ **新增 TTS 厂商时必须同步扩展本表与 `resolve_tts_voice` 的 `match`**
/// （`pkg::provider::tts_provider` 分发表新增实现的同时补音色映射），否则上层
/// 标准档位对新产品静默回落模型默认。单测
/// `every_tts_provider_maps_standard_voice_style` 会逐个核对支持 TTS 的厂商防漏配。
fn dashscope_voice_for(style: VoiceStyle) -> &'static str {
    match style {
        VoiceStyle::GentleFemale => "Serena",
        VoiceStyle::LivelyFemale => "Cherry",
        VoiceStyle::SweetFemale => "Chelsie",
        VoiceStyle::WarmMale => "Ethan",
    }
}

/// 把业务层标准音色档位翻译为下游 `input.voice`
///
/// 优先级：
/// 1. 有标准档位且当前厂商有映射 → 映射音色（切模型/兜底默认模型时业务配置仍可翻译）；
/// 2. 否则回落 provider 配置的模型默认音色 `config.voice`（模型版本系必填参数）；
/// 3. 两者皆空 → `None`（由 [`encode_tts_request`] 报 `ConfigInvalid`，判据 O7）。
///
/// 按厂商分发：当前只有 `Qwen`（DashScope 原生族）有映射表；新增 TTS 厂商时
/// 在此 `match` 增加分支并配对应音色翻译表（与 `tts_provider` 同步扩展）。
pub fn resolve_tts_voice(
    provider: &ModelProviderPo,
    voice_style: Option<VoiceStyle>,
) -> Option<String> {
    let mapped = match (provider.provider_type, voice_style) {
        (ProviderType::Qwen, Some(style)) => Some(dashscope_voice_for(style)),
        _ => None,
    };
    mapped.map(str::to_string).or_else(|| {
        provider
            .config()
            .voice
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    })
}

/// 构造 TTS 请求报文（`voice` 缺失在此处就报 `ConfigInvalid`，判据 O7）
///
/// `voice_style` 是业务层标准音色档位：由 [`resolve_tts_voice`] 按厂商翻译成下游
/// 音色参数；未配置档位或当前厂商无映射时回落 `provider.config().voice`（模型默认
/// 音色，平台不复制音色清单，只做非空透传）。两者皆空才报 `missing_voice`。
///
/// 返回 `Err` 时调用方尚未触达 transport ⇒ 判据 O7 的 `calls() == 0` 自然成立。
pub fn encode_tts_request(
    provider: &ModelProviderPo,
    text: &str,
    voice_style: Option<VoiceStyle>,
) -> Result<Value> {
    let voice = resolve_tts_voice(provider, voice_style).ok_or_else(|| {
        kind_error(
            "missing_voice",
            ErrorCode::ConfigInvalid,
            "TTS 模型未配置可用音色：Agent 未指定标准音色风格，且 config.voice 为空\
             （音色清单在服务端，须与模型版本系匹配）"
                .to_string(),
        )
    })?;

    Ok(json!({
        "model": provider.model_name,
        "input": {
            "text": text,
            "voice": voice,
            "format": TTS_AUDIO_FORMAT,
            "sample_rate": TTS_SAMPLE_RATE,
        },
    }))
}

/// 解码 TTS 流式响应字节块（半包重组状态机，判据 O6）
///
/// # 输入 / 输出契约
///
/// - `bytes` 是**任意**切分的字节块（可以切在 UTF-8 多字节中间、JSON 中间、行边界）；
/// - `carry` 是跨调用的未完成行缓冲，**必须由调用方在多次调用间保持同一份**；
/// - 返回本次已完整的帧（可能为空）。
///
/// # 逐行规则（无 `_ =>` 兜底）
///
/// - 空行 / 纯空白 → 跳过（SSE 心跳）
/// - `data: [DONE]` 或 `data:` 后为空 → 跳过
/// - `output.finish_reason == "stop"` → 产出终结帧 `AudioChunk { bytes: [], last: true }`
/// - `output.audio.data` 存在 → base64 解码后产出 `last: false` 帧
/// - 其余合法 JSON 但无音频载荷（如仅 `request_id`）→ 跳过该行
///
/// 任何一行不是合法 UTF-8 / 不是合法 JSON / base64 非法 → `Err`（流被污染就停，
/// 不猜、不跳过、不把坏帧当空帧）。
pub fn decode_tts_chunk(bytes: &[u8], carry: &mut Vec<u8>) -> Result<Vec<AudioChunk>> {
    carry.extend_from_slice(bytes);

    let mut chunks = Vec::new();
    let mut consumed = 0usize;
    // 只按 ASCII `\n` 切行：`\n`(0x0A) 不会出现在 UTF-8 多字节序列内部，
    // 因此「已完整的一行」必然是合法 UTF-8（见模块文档）。
    while let Some(offset) = carry[consumed..].iter().position(|b| *b == b'\n') {
        let line_end = consumed + offset;
        let line = &carry[consumed..line_end];
        consumed = line_end + 1;
        if let Some(chunk) = decode_tts_line(line)? {
            chunks.push(chunk);
        }
    }
    if consumed > 0 {
        carry.drain(..consumed);
    }
    Ok(chunks)
}

/// 解码单行 SSE 帧（`decode_tts_chunk` 的内部步骤，独立出来便于逐行断言）
fn decode_tts_line(line: &[u8]) -> Result<Option<AudioChunk>> {
    let raw = std::str::from_utf8(line).map_err(|e| {
        kind_error_with_source(
            "invalid_utf8",
            ErrorCode::ThirdPartyError,
            "TTS 流式帧不是合法 UTF-8".to_string(),
            e,
        )
    })?;

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    // SSE 的每一帧由多行组成：`id:N` / `event:result` / `:HTTP_STATUS/200`（注释行）
    // 与 `data:{...}`。本解析**只消费 data 行**，其余三种行一律跳过。
    //
    // 这段不是防御性冗余：真实端点（`qwen-audio-3.0-tts-plus`，SSE 开启）每帧就是
    // `id:` + `event:` + `data:` 三行，若把 `id:1` 当 payload 送进 `serde_json`，
    // 会直接报 `malformed_json` 把整条流判死。
    //
    // 裸 JSON 行（无任何 SSE 字段前缀）仍按既有契约当 payload 处理——既有替身
    // 与测试夹具大量使用该形态，属**保留的兼容路径**，不是新行为。
    if trimmed.starts_with(':') {
        return Ok(None);
    }
    if trimmed.starts_with("id:") || trimmed.starts_with("event:") || trimmed.starts_with("retry:")
    {
        return Ok(None);
    }
    let payload = trimmed
        .strip_prefix("data:")
        .map(str::trim)
        .unwrap_or(trimmed);
    if payload.is_empty() || payload == "[DONE]" {
        return Ok(None);
    }

    let value: Value = serde_json::from_str(payload).map_err(|e| {
        kind_error_with_source(
            "malformed_json",
            ErrorCode::ThirdPartyError,
            "TTS 流式帧不是合法 JSON".to_string(),
            e,
        )
    })?;

    let is_stop = value
        .get("output")
        .and_then(|output| output.get("finish_reason"))
        .and_then(Value::as_str)
        == Some("stop");
    if is_stop {
        return Ok(Some(AudioChunk {
            bytes: Vec::new(),
            seq: 0,
            last: true,
        }));
    }

    let data = value
        .get("output")
        .and_then(|output| output.get("audio"))
        .and_then(|audio| audio.get("data"))
        .and_then(Value::as_str);
    if let Some(encoded) = data {
        // 空 `data` 不是错误，也**不是音频块**：真实端点每句会先发一条
        // `sentence-begin`（带 `audio.data: ""` 与 `sentence.words`），那是
        // 句子起点播报，不载字节。若把空串解码成 `Vec::new()` 产出一帧，
        // 播放队列会收到空块——`decodeAudioData` 对空输入报错，或静默
        // 插入一段 0 秒空隙，两种都是「听着像卡了一下」的隐性故障。
        let trimmed_encoded = encoded.trim();
        if trimmed_encoded.is_empty() {
            return Ok(None);
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(trimmed_encoded)
            .map_err(|e| {
                kind_error_with_source(
                    "invalid_base64",
                    ErrorCode::ThirdPartyError,
                    "TTS 音频块不是合法 base64".to_string(),
                    e,
                )
            })?;
        return Ok(Some(AudioChunk {
            bytes,
            seq: 0,
            last: false,
        }));
    }

    Ok(None)
}

/// 真端点（`qwen-audio-3.0-tts-plus`，`X-DashScope-SSE: enable`）原始 SSE 报文，
/// **编译期内嵌**（`include_str!`，仓内先例 `src/config.rs` 的 `DEFAULT_CONFIG_EMBEDDED`）
///
/// # 来源（不可凭记忆重写，改动必须同步改这里的四个值）
///
/// - 抓取时间：2026-12-12 11:47
/// - 抓取文本：`我先去把那份文档翻出来，稍等一下。`
/// - 文件大小：**73,656 B**
/// - `sha256 = f9b9fd3afc1038784c96fd9a9fb6cfe819d91cd8c6c537f1a78e7e1ce6752ae8`
///
/// # 为什么入仓而不是「测试里手搓一份同形的」
///
/// 手搓夹具只能复现「我以为下游会发什么」。这份报文是下游**实际**发的东西：11 个
/// `data:` 帧（1 条 `sentence-begin` 空载荷 + 8 条 `sentence-synthesis` 载音频 +
/// 1 条 `sentence-end` 空载荷 + 1 条 `finish_reason=stop`），帧间还夹着
/// `id:` / `event:` / `:HTTP_STATUS/200` 三种非 payload 行。块数 8、总字节 52,411
/// 是**这份报文的性质**，不是断言里的常数——块数随文本长度变，见
/// `synthetic_13_block_sse_proves_assertion_is_not_bound_to_8`。
///
/// 唯一许可的用法：喂 [`decode_tts_chunk`] / `synthesize_stream`，断言其产出。
/// **不许**把这里的 8 / 52,411 抄进别的断言当基线。
#[cfg(test)]
pub(crate) const TTS_RAW_SSE_FIXTURE: &str =
    include_str!("testdata/tts-raw-sse-qwen-tts-plus-20261212.txt");

/// 上述 fixture 的 `sha256`（与文档注释同值；测试断言它，防有人改了 fixture 而不自知）
#[cfg(test)]
pub(crate) const TTS_RAW_SSE_FIXTURE_SHA256: &str =
    "f9b9fd3afc1038784c96fd9a9fb6cfe819d91cd8c6c537f1a78e7e1ce6752ae8";

#[cfg(test)]
#[path = "audio_tests.rs"]
mod audio_tests;
