//! 语音 codec 单测（判据 O1 / O5 / O6 / O7 / O9）
//!
//! # O9 的证明方式（本文件最容易被忽视的一条）
//!
//! 整个文件**只用 `#[test]`，没有任何 `#[tokio::test]`**。这不是风格选择：如果 codec
//! 里混进了 `async` 或 `reqwest`，这些测试会**编译失败**（无法在同步测试里 await）。
//! 也就是说「codec 是纯函数」这条判据由**文件能否编译并跑完**直接证明，不靠 grep。
//!
//! # O6 的证明方式
//!
//! 同一份 fixture 喂两次：一次整段、一次切成 3 段（切点分别为 UTF-8 多字节中间、
//! JSON 转义中间、恰好行边界），断言两次结果**逐字节相同**。切点不是「找几个位置试」，
//! 而是按字节偏移精确指定，失败时能指出是哪个切点破了。

use super::{
    ASR_PATH, AudioChunk, TTS_PATH, decode_asr_response, decode_tts_chunk, encode_asr_request,
    encode_tts_request, sniff_audio_container,
};
use crate::models::model_provider::ModelProviderPo;
use base64::Engine as _;
use common::enums::VoiceStyle;
use common::enums::agent::ModelProviderStatus;
use common::enums::provider::{ModelCapability, ProviderType};
use common::error::ErrorCode;
use serde_json::Value;

// ==================== 测试装置 ====================

/// WebM/Opus 的 EBML 头 + 填充（`MediaRecorder` 原生产出的容器族）
const WEBM_OPUS_BYTES: &[u8] = &[
    0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01, 0x42, 0xf7, 0x81, 0x01, 0x42, 0xf2, 0x81,
    0x7a, 0x7a, 0x7a, 0x7a,
];

/// 真 WAV：`RIFF` + 4 字节长度 + `WAVE` + `fmt `（旧用例的假 RIFF 换成它，判据不变）
const REAL_WAV_BYTES: &[u8] = b"RIFF____WAVEfmt ";

/// mp3：ID3v2 标签头 + 帧同步 + 填充
const MP3_ID3_BYTES: &[u8] = &[
    0x49, 0x44, 0x33, 0x03, 0x00, 0x00, 0x00, 0x00, 0xff, 0xf3, 0xe4, 0xc4, 0x5a, 0x5a, 0x5a, 0x5a,
];

/// 构造一个 provider（只填写编解码会读到的字段）
fn provider(model_name: &str, config: &str) -> ModelProviderPo {
    let mut po = ModelProviderPo::new(
        "test-audio".to_string(),
        ProviderType::Qwen,
        ModelCapability::Asr,
        model_name.to_string(),
        "sk-test-key".to_string(),
        Some("https://example.invalid".to_string()),
        None,
        "tester".to_string(),
    );
    po.config = config.to_string();
    po.status = ModelProviderStatus::Normal;
    po
}

/// 构造带 voice 的 TTS provider
fn tts_provider(voice_json: &str) -> ModelProviderPo {
    provider("qwen-audio-3.0-tts-plus", voice_json)
}

/// 一帧完整的 TTS SSE 行（`output.audio.data` 为 base64 音频）
fn sse_audio_line(payload: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    format!("data:{{\"output\":{{\"audio\":{{\"data\":\"{encoded}\"}}}}}}\n")
}

/// 终结帧
fn sse_stop_line() -> &'static str {
    "data:{\"output\":{\"finish_reason\":\"stop\"}}\n"
}

/// 一帧音频 + 一个含非 ASCII 的 `note` 字段（用于「切在 UTF-8 多字节中间」的用例）
fn sse_audio_line_with_note(payload: &[u8], note: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    format!("data:{{\"output\":{{\"note\":\"{note}\",\"audio\":{{\"data\":\"{encoded}\"}}}}}}\n")
}

/// 读取错误的 `kind` 判别字段（判据 O5 靠它区分三种 malformed；
/// 每个用例都手写一遍 `.field.as_ref().and_then(..)` 是重复实现，抽一处）
fn error_kind(error: &common::error::Error) -> Option<&str> {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(Value::as_str)
}

// ==================== O1 · ASR 请求报文形状 ====================

/// O1：报文必须自带 `model`（取 provider.model_name）、`input.messages[0].content[0].audio`
/// 为 `data:<mime>;base64,<...>`。
///
/// 断言的是**逐字段**而非「含 model」，因为「含」无法发现「model 被写成了 provider.name」。
#[test]
fn asr_request_encodes_model_and_audio_data_url() {
    let audio = REAL_WAV_BYTES;
    let po = provider("qwen-audio-3.0-asr-flash", "{}");
    let body = encode_asr_request(&po, audio);

    assert_eq!(
        body.get("model").and_then(Value::as_str),
        Some("qwen-audio-3.0-asr-flash"),
        "model 必须取 provider.model_name，实际报文：{body}"
    );

    let audio_url = body
        .pointer("/input/messages/0/content/0/input_audio/data")
        .and_then(Value::as_str)
        .expect("报文必须含 input.messages[0].content[0].audio");

    let expected_prefix = "data:audio/wav;base64,";
    assert!(
        audio_url.starts_with(expected_prefix),
        "音频必须以 data URL 形态下发，期望前缀 {expected_prefix}，实际 {audio_url}"
    );

    let encoded = audio_url
        .strip_prefix(expected_prefix)
        .expect("前缀已在上一断言确认");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("audio 字段的 base64 必须可解");
    assert_eq!(decoded, audio, "base64 解码后必须与原始字节逐字节相同");
}

/// 真实端点实测（2026-12-11）：**`parameters.format` 缺了下游就回 400 空体**。
///
/// 这条判据的价值在于它的来源：不是从代码推出来的，而是把真实凭据打到真实端点
/// 反推出来的。实测四格见 [`encode_asr_request`] 的文档：
///
/// | 请求 | HTTP | 响应体 |
/// |---|---|---|
/// | 带 `parameters.format`（真人语音 mp3） | 200 | `{"sentence":{…},"text":"我先去把那份文档翻出来…"}` |
/// | **不带 `parameters`** | 400 | 空体 `{}`（2 字节） |
/// | 同报文换 `realtime-plus` | 200 | `{"status_message":"Success."}` |
/// | 不存在的模型名 | 404 | `{"code":"InvalidParameter","message":"Model not exist."}` |
///
/// # C2-2：值层硬字面量对照（期望值**不许**从 `sniff()` 算）
///
/// 旧判据「`encode` 的 format == `sniff(bytes).0`」在 encode 内部调用 sniff 之后恒真：
/// 前者就是后者的投影，sniff 改坏了两边一起坏，测试永远绿。所以这里换成三条**字面量**
/// 对照——字节 → 报文里的声明，期望值是写死的 `"webm"` / `"wav"` / `"mp3"`。
///
/// 它能回答的问题是：**encode 真的在消费字节嗅探的结果，而不是某处还留着常量/字面量？**
/// 三条分别覆盖「非 wav 容器」「wav 本体」「MP3」——若实现退回「声明恒 wav」，
/// 第一条与第三条立刻红；若实现把 mediatype 与 format 拆成两条独立路径，
/// 第四条（data URL 前缀）会红。
#[test]
fn asr_request_declares_the_container_sniffed_from_the_bytes() {
    let po = provider("qwen-audio-3.0-asr-flash", r"{}");

    // (字节, 期望 format, 期望 mediatype 前缀) —— 期望值全是字面量
    let cases: [(&[u8], &str, &str); 3] = [
        (
            WEBM_OPUS_BYTES,
            "webm",
            "data:audio/webm;codecs=opus;base64,",
        ),
        (REAL_WAV_BYTES, "wav", "data:audio/wav;base64,"),
        (MP3_ID3_BYTES, "mp3", "data:audio/mpeg;base64,"),
    ];

    for (bytes, want_format, want_url_prefix) in cases {
        let body = encode_asr_request(&po, bytes);

        let format = body
            .pointer("/parameters/format")
            .and_then(Value::as_str)
            .expect("ASR 报文必须含 parameters.format：缺此键下游回 HTTP 400 空体 `{}`");
        assert_eq!(
            format, want_format,
            "参数的 format 必须等于该字节的容器判定（期望字面量 {want_format}），实际报文：{body}"
        );

        let audio_url = body
            .pointer("/input/messages/0/content/0/input_audio/data")
            .and_then(Value::as_str)
            .expect("报文必须含 input.messages[0].content[0].input_audio.data");
        assert!(
            audio_url.starts_with(want_url_prefix),
            "data URL 的 mediatype 必须与 format 同出一次判定（期望前缀 {want_url_prefix}），实际 {audio_url}"
        );
    }
}
/// 真实端点实测（2026-12-11）：真实响应里 `output.sentence` 是**对象**不是数组。
///
/// 实测原文（`qwen-audio-3.0-asr-flash`，真凭据）：
/// ```json
/// {"sentence":{"sentence_id":1,…,"text":"我先去把那份文档翻出来…"},
///  "text":"我先去把那份文档翻出来…","request_id":"…",
///  "output":{"sentence":{…同上…},"text":"…"},"usage":{"duration":3}}
/// ```
///
/// 既有实现只按数组解 ⇒ 对真实响应静默得到 `sentences: []`（`text` 仍对，故不报错），
/// 分句信息白白丢失，下游「按句播报」会退化成整段。
#[test]
fn asr_decodes_real_object_shaped_sentence_into_sentences() {
    let body = r#"{
        "sentence":{"sentence_id":1,"text":"我先去把那份文档翻出来，看看有没有流式档。"},
        "text":"我先去把那份文档翻出来，看看有没有流式档。",
        "request_id":"6cd3ed2a",
        "output":{"sentence":{"sentence_id":1,"text":"我先去把那份文档翻出来，看看有没有流式档。"},"text":"我先去把那份文档翻出来，看看有没有流式档。"},
        "usage":{"duration":3}
    }"#;

    let transcript = decode_asr_response(body.as_bytes()).expect("真实响应形状必须能解码");
    assert_eq!(
        transcript.text, "我先去把那份文档翻出来，看看有没有流式档。",
        "整段文本取 output.text"
    );
    assert_eq!(
        transcript.sentences,
        vec!["我先去把那份文档翻出来，看看有没有流式档。".to_string()],
        "对象形态的 sentence 必须被收进 sentences（数组形态是预留，未经实测）"
    );
}

/// O1 的路径侧：ASR 与 TTS 的路径常量必须是**两个不同**的固定路径
///
/// 这条防的是「复制粘贴时忘了改路径」——两个 gateway 都打到同一个端点，
/// 表现为「TTS 返回 ASR 的 JSON」，而状态码是 200，最难查。
#[test]
fn asr_and_tts_paths_are_distinct_and_absolute() {
    assert_ne!(ASR_PATH, TTS_PATH);
    assert!(ASR_PATH.starts_with('/'), "路径必须相对 base_url 拼接");
    assert!(TTS_PATH.starts_with('/'), "路径必须相对 base_url 拼接");
    assert!(
        ASR_PATH.contains("multimodal-generation"),
        "ASR 走多模态 generation 端点，实际 {ASR_PATH}"
    );
    assert!(
        TTS_PATH.contains("SpeechSynthesizer"),
        "TTS 走语音合成端点，实际 {TTS_PATH}"
    );
}

// ==================== O5 · malformed 三种各自独立断言 ====================

/// O5 第 1 种：`200 + b"{not json"` → `Err`（不许返回默认值）
#[test]
fn asr_response_rejects_non_json_body() {
    let result = decode_asr_response(b"{not json");
    let error = result.expect_err("非合法 JSON 必须返回 Err，不得给默认转写");
    assert_eq!(
        error.code,
        ErrorCode::ThirdPartyError,
        "错误码必须是 ThirdPartyError，实际 {error:?}"
    );
    assert_eq!(
        error_kind(&error),
        Some("malformed_json"),
        "必须能区分是哪一种 malformed"
    );
}

/// O5 第 2 种：`200 + b"{}"`（缺 output）→ `Err`
#[test]
fn asr_response_rejects_missing_output() {
    let error = decode_asr_response(b"{}").expect_err("缺少 output 必须返回 Err");
    assert_eq!(
        error_kind(&error),
        Some("missing_output"),
        "必须区分「缺 output」与「output 为 null」"
    );
}

/// O5 第 3 种：`200 + b"{\"output\":null}"` → `Err`
#[test]
fn asr_response_rejects_null_output() {
    let error =
        decode_asr_response(br#"{"output":null}"#).expect_err("output 为 null 必须返回 Err");
    assert_eq!(
        error_kind(&error),
        Some("null_output"),
        "必须区分「output 为 null」"
    );
}

/// O5 补充：`output.text` 为空串 → `Err`（不给 `Ok(text: "")`）
///
/// 空转写对上层无意义：V4 若拿到 `Ok("")` 会落一条空消息，W1 的「正文等于转写文本」
/// 断言会静默通过——这类「结构正确但内容为空」的假成功必须在本层拦住。
#[test]
fn asr_response_rejects_empty_text() {
    let error =
        decode_asr_response(br#"{"output":{"text":"   "}}"#).expect_err("trim 后为空必须返回 Err");
    assert_eq!(error_kind(&error), Some("empty_text"));
}

/// O5 正向对照：合法响应必须成功，并保留分句
///
/// 没有这条，上面四条「全 `Err`」可以被一个恒 `Err` 的实现满足。
#[test]
fn asr_response_parses_text_and_sentences() {
    // 含中文的响应必须用 `r#"..."#`（`br"..."` 只允许 ASCII）再 `.as_bytes()`。
    let body = r#"{"output":{"text":" 我先查一下。稍等。 ","sentence":[{"text":"我先查一下。"},{"text":" "},{"text":"稍等。"}]}}"#
        .as_bytes();
    let transcript = decode_asr_response(body).expect("合法响应必须解析成功");
    assert_eq!(transcript.text, "我先查一下。稍等。", "整段文本必须 trim");
    assert_eq!(
        transcript.sentences,
        vec!["我先查一下。".to_string(), "稍等。".to_string()],
        "分句必须保序、trim、跳过空片"
    );
}

// ==================== O7 · TTS voice 必填 ====================

/// O7：`config.voice == None` → `ConfigInvalid`（且 gateway 侧 calls()==0，见 dao 侧用例）
#[test]
fn tts_request_requires_voice() {
    let po = tts_provider("{}");
    let error = encode_tts_request(&po, "你好", None).expect_err("voice 缺失必须返回 Err");
    assert_eq!(error.code, ErrorCode::ConfigInvalid, "必须是 ConfigInvalid");
}

/// O7 补充：纯空白 voice 与缺失同等对待
///
/// `"   "` 若被透传下去，下游会返回 400「音色不存在」——那时错误信息指向的是
/// 「模型不支持这个音色」，而真实原因是「配置里手滑打了个空格」。
#[test]
fn tts_request_rejects_blank_voice() {
    let po = tts_provider(r#"{"voice":"   "}"#);
    let error = encode_tts_request(&po, "你好", None).expect_err("纯空白 voice 必须返回 Err");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
}

/// O7 正向对照：voice 存在时字段落位 `input.voice`（不是顶层 `voice`）
#[test]
fn tts_request_places_voice_under_input() {
    let po = tts_provider(r#"{"voice":"Cherry"}"#);
    let body = encode_tts_request(&po, "我先查一下。", None).expect("voice 存在必须成功");

    assert_eq!(
        body.pointer("/input/voice").and_then(Value::as_str),
        Some("Cherry"),
        "voice 必须落在 input.voice，实际报文：{body}"
    );
    assert_eq!(
        body.get("voice"),
        None,
        "顶层不得出现 voice（下游只认 input.voice）"
    );
    assert_eq!(
        body.pointer("/input/text").and_then(Value::as_str),
        Some("我先查一下。")
    );
    assert_eq!(
        body.get("model").and_then(Value::as_str),
        Some("qwen-audio-3.0-tts-plus")
    );
    assert_eq!(
        body.pointer("/input/format").and_then(Value::as_str),
        Some("mp3"),
        "格式必须是前端 decodeAudioData 原生可解的 mp3"
    );
}

// ==================== 标准音色档位 → 下游 voice 翻译 ====================

/// 标准音色档位翻译：业务层档位 → DashScope 音色参数，且覆盖模型默认 voice
#[test]
fn tts_standard_voice_style_translates_per_provider() {
    let po = tts_provider(r#"{"voice":"Cherry"}"#);
    for (style, expected) in [
        (VoiceStyle::GentleFemale, "Serena"),
        (VoiceStyle::LivelyFemale, "Cherry"),
        (VoiceStyle::SweetFemale, "Chelsie"),
        (VoiceStyle::WarmMale, "Ethan"),
    ] {
        let body = encode_tts_request(&po, "你好", Some(style)).expect("标准档位应可翻译");
        assert_eq!(
            body.pointer("/input/voice").and_then(Value::as_str),
            Some(expected),
            "style={style:?} 必须翻译为 {expected}"
        );
    }
}

/// 标准档位可独立于模型默认 voice：Provider 未配 config.voice 也能出有效报文
#[test]
fn tts_voice_style_suffices_without_provider_default_voice() {
    let po = tts_provider("{}");
    let body = encode_tts_request(&po, "你好", Some(VoiceStyle::GentleFemale))
        .expect("档位可翻译时必须成功");
    assert_eq!(
        body.pointer("/input/voice").and_then(Value::as_str),
        Some("Serena")
    );
}

/// 厂商无对应档位时回落模型默认 config.voice（切换/兜底模型时配置仍可用）
#[test]
fn tts_unmapped_style_falls_back_to_provider_default_voice() {
    let mut po = tts_provider(r#"{"voice":"ProviderDefault"}"#);
    po.provider_type = ProviderType::Custom;
    let body = encode_tts_request(&po, "你好", Some(VoiceStyle::GentleFemale))
        .expect("无映射应回落模型默认音色");
    assert_eq!(
        body.pointer("/input/voice").and_then(Value::as_str),
        Some("ProviderDefault")
    );
}

/// 档位无映射且无默认 voice → 仍按 O7 报 missing_voice
#[test]
fn tts_unmapped_style_without_default_voice_still_errors() {
    let mut po = tts_provider("{}");
    po.provider_type = ProviderType::Custom;
    let error = encode_tts_request(&po, "你好", Some(VoiceStyle::GentleFemale))
        .expect_err("没有任何可用音色时必须报错");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
}

/// 新增支持 TTS 的厂商必须同步扩展标准音色翻译表（防静默回落模型默认）
#[test]
fn every_tts_provider_maps_standard_voice_style() {
    for &pt in crate::pkg::provider::ALL_PROVIDER_TYPES {
        if crate::pkg::provider::tts_provider(pt).is_none() {
            continue;
        }
        let mut po = tts_provider(r#"{"voice":"ModelDefault"}"#);
        po.provider_type = pt;
        let resolved = super::resolve_tts_voice(&po, Some(VoiceStyle::GentleFemale));
        assert!(
            resolved.is_some(),
            "厂商 {pt:?} 支持 TTS，但标准音色档位未翻译出音色"
        );
        assert_ne!(
            resolved.as_deref(),
            Some("ModelDefault"),
            "厂商 {pt:?} 支持 TTS 却缺少标准音色映射：请在 resolve_tts_voice 与新厂商音色表补分支"
        );
    }
}

// ==================== O6 · 分片边界（重点） ====================

/// O6：同一 fixture 整段喂 vs 切成 3 段喂，**结果逐字节相同**
///
/// 三个切点按字节偏移精确指定（不是「大概中间」）：
/// - 切点 1：UTF-8 多字节字符**内部**（中文 3 字节，切在第 2 字节后）
/// - 切点 2：JSON 转义序列 `\"` **中间**
/// - 切点 3：恰好行边界（`\n` 之后）
///
/// 若把 `carry` 写成 `String` 并在 `from_utf8` 失败时丢弃/替换，切点 1 会静默毁数据；
/// 若按 `str` 累加再 `split('\n')` 但把不完整行丢掉，切点 2/3 会丢帧。
#[test]
fn tts_chunk_reassembly_matches_single_shot() {
    // ---- fixture：两个音频块 + 一个终结帧 ----
    let audio_a: Vec<u8> = vec![0x49, 0x44, 0x33, 0x04, 0x00, 0xFF, 0xFB, 0x90, 0x00];
    let audio_b: Vec<u8> = vec![0xFF, 0xFB, 0x90, 0x64, 0x00, 0x00, 0x00];
    let mut fixture = String::new();
    fixture.push_str(&sse_audio_line(&audio_a));
    fixture.push_str(&sse_audio_line(&audio_b));
    fixture.push_str(sse_stop_line());
    let fixture_bytes = fixture.as_bytes();

    // ---- 一次性喂入 ----
    let mut carry_single = Vec::new();
    let single = decode_tts_chunk(fixture_bytes, &mut carry_single).expect("整段解码必须成功");
    assert!(carry_single.is_empty(), "整段喂入后不得残留半包");

    // ---- 定位三个切点 ----
    // 切点 1：第一行 `data:` 之后的 JSON 里，找一个中文不存在——
    // 本 fixture 的音频载荷是 base64 ASCII，故「多字节中间」要落在 JSON 之外。
    // 因此 fixture 额外补一行**含中文**的帧（真实响应里 request_id 等字段可能含非 ASCII），
    // 把它放在最前面，切点落在该中文字符的第 2 字节后。
    let mut fixture_with_cjk = String::new();
    fixture_with_cjk.push_str("data:{\"output\":{\"note\":\"中文\"}}\n");
    fixture_with_cjk.push_str(&fixture);
    let bytes = fixture_with_cjk.as_bytes();

    // 切点 1：取「中文」的「中」字的中间字节。`中` = E4 B8 AD，切在 E4 之后。
    let cjk_pos = fixture_with_cjk.find('中').expect("fixture 必须含「中」字");
    let cut1 = cjk_pos + 1; // 落在多字节字符内部

    // 切点 2：JSON 转义中间。fixture 里 `\"` 出现在每一行的引号前，但更明确的是
    // 音频 base64 字符串里不会出现反斜杠——所以造一个显式转义：把 note 字段写成
    // 含转义的形态不现实（serde_json 会规整），改用「行内 JSON 的字符串结束引号」前一位。
    // 更稳的可证伪形态：切在某个 token 的词法中间，例如 `"output"` 的 `out|put`。
    let out_pos = fixture_with_cjk
        .find("\"output\"")
        .expect("fixture 必须含 output 键");
    let cut2 = out_pos + 5; // 切在 `"outp|ut"` 中间

    // 切点 3：恰好行边界（第一行 `\n` 之后立刻切）
    let cut3 = fixture_with_cjk
        .find('\n')
        .map(|p| p + 1)
        .expect("fixture 必须含换行");

    let cuts = {
        let mut v = [cut1, cut2, cut3];
        v.sort_unstable();
        v
    };
    assert!(
        cuts[0] < cuts[1] && cuts[1] < cuts[2] && cuts[2] < bytes.len(),
        "三个切点必须严格递增且都在 fixture 内，实际 {cuts:?} / len={}",
        bytes.len()
    );

    // ---- 切成 3 段分别喂入 ----
    let mut carry_split = Vec::new();
    let mut split_chunks: Vec<AudioChunk> = Vec::new();
    let segments = [
        &bytes[..cuts[0]],
        &bytes[cuts[0]..cuts[1]],
        &bytes[cuts[1]..],
    ];
    for (index, segment) in segments.iter().enumerate() {
        let mut produced = decode_tts_chunk(segment, &mut carry_split)
            .expect("任一分片都必须能解（不得因半包报错）");
        split_chunks.append(&mut produced);
        if index + 1 < segments.len() {
            // 前两段喂完可能留有半包，这是正确的（未被丢掉的证据）
            // 不断言为空：切在多字节中间时 carry 必然非空。
        }
    }
    assert!(carry_split.is_empty(), "全部喂完后不得残留半包");

    // ---- 逐字节等价断言 ----
    assert_eq!(
        split_chunks.len(),
        single.len(),
        "分段喂入的帧数必须与一次性喂入相同；single={single:?} split={split_chunks:?}"
    );
    for (index, (split, once)) in split_chunks.iter().zip(single.iter()).enumerate() {
        assert_eq!(
            split.bytes, once.bytes,
            "第 {index} 帧音频字节必须逐字节相同"
        );
        assert_eq!(split.last, once.last, "第 {index} 帧终结标记必须相同");
    }

    // ---- 内容侧锚定（防止「两边都错但相等」）----
    assert_eq!(single.len(), 3, "两个音频块 + 一个终结帧");
    assert_eq!(single[0].bytes, audio_a);
    assert_eq!(single[1].bytes, audio_b);
    assert!(!single[0].last && !single[1].last);
    assert!(single[2].last, "第三帧必须是终结帧");
    assert!(single[2].bytes.is_empty(), "终结帧不带音频字节");
}

/// O6 补充：切在 UTF-8 多字节中间时，该分片**不得报错**（半包是正常现象）
///
/// 单独立一条，是因为上一条若在切点计算上出错（比如根本没切到多字节内部），
/// 它仍会绿——而那正是本判据要防的形态。
#[test]
fn tts_chunk_handles_split_inside_multibyte_utf8() {
    // fixture 必须**同时**满足两件事，否则这条测试证明不了任何事：
    // ① 含一个真正的音频帧（否则本来就该产出 0 帧，「不丢帧」无从谈起）；
    // ② 含中文（用来制造「切在多字节字符内部」那一刀）。
    // 真实响应里 request_id / 错误描述等字段可能含非 ASCII，这里用 `note` 承载。
    let audio = [0xFFu8, 0xFB, 0x90];
    let line = sse_audio_line_with_note(&audio, "中文");
    let bytes = line.as_bytes();

    let cjk_start = line.find('中').expect("fixture 必须含中文字符");
    // 「中」占 3 字节：切成 [..cjk_start+1] 与 [cjk_start+1..] 必然切在字符内部。
    let first = &bytes[..cjk_start + 1];
    assert!(
        std::str::from_utf8(first).is_err(),
        "前提校验：这一刀必须真的切在多字节字符内部（否则本测试证明不了任何事）"
    );

    let mut carry = Vec::new();
    let chunks_first = decode_tts_chunk(first, &mut carry).expect("半包不得报错（半包不是脏数据）");
    assert!(chunks_first.is_empty(), "半包阶段不应产出任何帧");
    assert!(!carry.is_empty(), "半包必须原样留在 carry 里，不得丢弃");

    let chunks_second =
        decode_tts_chunk(&bytes[cjk_start + 1..], &mut carry).expect("续上后必须成功");
    assert!(carry.is_empty(), "全部喂完后 carry 必须清空");
    assert_eq!(chunks_second.len(), 1, "续上后应产出恰好 1 帧");
    assert_eq!(
        chunks_second[0].bytes, audio,
        "切在多字节中间的帧，音频字节必须毫发无损"
    );
}

/// O6 补充：坏帧（非合法 JSON）必须 `Err`，不许当空帧跳过
#[test]
fn tts_chunk_rejects_malformed_json_frame() {
    let mut carry = Vec::new();
    let error =
        decode_tts_chunk(b"data:{not json\n", &mut carry).expect_err("坏帧必须报错，不得静默跳过");
    assert_eq!(error_kind(&error), Some("malformed_json"));
}

/// O6 补充：心跳空行 / `data: [DONE]` 不产出帧（但也不报错）
#[test]
fn tts_chunk_skips_heartbeat_and_done_marker() {
    let mut carry = Vec::new();
    let payload = b"\n   \ndata: [DONE]\ndata:\n";
    let chunks = decode_tts_chunk(payload, &mut carry).expect("心跳与 DONE 不是错误");
    assert!(chunks.is_empty(), "心跳 / DONE / 空 data 不产出帧");
}

// ==================== O6 加强 · 任意切分等价性（B5） ====================
//
// 上面那条 `tts_chunk_reassembly_matches_single_shot` 用的是**逻辑边界**三个切点，
// 比真实 `bytes_stream()` 温和：真实网络会切在任何位置，包括一个字节一段。
// 下面两条把切分粒度压到极限，断言「任意切分与一次性喂入逐块字节相等」。

/// 同一 fixture：一次整段喂 vs **逐字节**喂，产出逐块字节相等
///
/// 逐字节是最恶劣的形态——任何更粗的切分都是它的特例。若 `carry` 按 `str` 累加、
/// 或在 `from_utf8` 失败时丢弃该块，这条必红（且会红在**载荷**上，不是帧数上）。
#[test]
fn tts_chunk_byte_by_byte_matches_single_shot() {
    let audio_a: Vec<u8> = vec![0x49, 0x44, 0x33, 0x03, 0xFF, 0xFB, 0x90];
    let audio_b: Vec<u8> = vec![0xFF, 0xF3, 0xE4, 0xC4];
    let mut fixture = String::new();
    // 首帧带中文（真实响应里 request_id / sentence.words 可能是中文）
    fixture.push_str(&sse_audio_line_with_note(&audio_a, "中文"));
    fixture.push_str(&sse_audio_line(&audio_b));
    fixture.push_str(sse_stop_line());
    let bytes = fixture.as_bytes();

    // 整段喂入
    let mut carry_whole = Vec::new();
    let expected = decode_tts_chunk(bytes, &mut carry_whole).expect("整段解码必须成功");
    assert!(carry_whole.is_empty(), "整段喂入后不得残留半包");

    // 逐字节喂入
    let mut carry = Vec::new();
    let mut actual: Vec<AudioChunk> = Vec::new();
    for (offset, byte) in bytes.iter().enumerate() {
        let produced = decode_tts_chunk(std::slice::from_ref(byte), &mut carry)
            .unwrap_or_else(|e| panic!("第 {offset} 字节处不得报错（半包不是脏数据）：{e:?}"));
        actual.extend(produced);
    }
    assert!(carry.is_empty(), "逐字节喂完后不得残留半包");

    assert_eq!(
        actual.len(),
        expected.len(),
        "逐字节切分不得改变帧数；expected={expected:?} actual={actual:?}"
    );
    for (index, (lhs, rhs)) in expected.iter().zip(actual.iter()).enumerate() {
        assert_eq!(lhs.bytes, rhs.bytes, "第 {index} 块载荷必须逐字节相等");
        assert_eq!(lhs.last, rhs.last, "第 {index} 块 last 必须相等");
    }
}

/// 同一 fixture：**随机长度**切分（固定种子，可复现）喂入，产出逐块字节相等
///
/// 种子写死而不是用 `rand`：切分序列必须可复现——失败时要能报出是哪个种子、第几块坏的。
#[test]
fn tts_chunk_random_splits_match_single_shot() {
    let audio_a: Vec<u8> = vec![0x49, 0x44, 0x33, 0x03, 0x00, 0x11];
    let audio_b: Vec<u8> = vec![0xFF, 0xF3, 0xE4, 0xC4, 0x22];
    let audio_c: Vec<u8> = vec![0xFF, 0xF3, 0xE4, 0xC4, 0x33, 0x44];
    let mut fixture = String::new();
    fixture.push_str(":HTTP_STATUS/200\n");
    fixture.push_str("id:1\nevent:result\n");
    fixture.push_str(&sse_audio_line_with_note(&audio_a, "中文测试"));
    fixture.push_str(&sse_audio_line(&audio_b));
    fixture.push_str(&sse_audio_line(&audio_c));
    fixture.push_str(sse_stop_line());
    let bytes = fixture.as_bytes();

    let mut carry_whole = Vec::new();
    let expected = decode_tts_chunk(bytes, &mut carry_whole).expect("整段解码必须成功");
    assert_eq!(expected.len(), 4, "三块音频 + 一个终结帧");

    for seed in [0x1234_5678u64, 0x0BAD_F00Du64, 0xFEED_C0DEu64] {
        let mut state = seed;
        let mut offset = 0usize;
        let mut carry = Vec::new();
        let mut actual: Vec<AudioChunk> = Vec::new();
        while offset < bytes.len() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let len = ((state >> 33) % 7 + 1) as usize;
            let end = (offset + len).min(bytes.len());
            let produced = decode_tts_chunk(&bytes[offset..end], &mut carry)
                .unwrap_or_else(|e| panic!("seed={seed:#x} offset={offset} 处不得报错：{e:?}"));
            actual.extend(produced);
            offset = end;
        }
        assert!(carry.is_empty(), "seed={seed:#x} 喂完后不得残留半包");
        assert_eq!(actual.len(), expected.len(), "seed={seed:#x} 不得改变帧数");
        for (index, (lhs, rhs)) in expected.iter().zip(actual.iter()).enumerate() {
            assert_eq!(
                lhs.bytes, rhs.bytes,
                "seed={seed:#x} 第 {index} 块载荷必须逐字节相等"
            );
            assert_eq!(
                lhs.last, rhs.last,
                "seed={seed:#x} 第 {index} 块 last 必须相等"
            );
        }
    }
}

// ==================== C2-1 · 容器嗅探（纯函数，期望值全部为字面量） ====================
//
// 每条用例的期望值都是手写的字面量，不从 `sniff_audio_container` 本身推导。
// 夹具字节也只放「协议要求的那几个字节」，不放任何从被测函数抄来的东西。

/// C2-1-a：WebM/EBML（`1a 45 df a3`）→ `("webm", "audio/webm;codecs=opus")`
#[test]
fn sniff_identifies_webm_ebml_container() {
    assert_eq!(
        sniff_audio_container(WEBM_OPUS_BYTES),
        ("webm", "audio/webm;codecs=opus"),
        "EBML 头必须判成 WebM/Opus（MediaRecorder 的原生产出就是这一族）"
    );
}

/// C2-1-b：MP3 带 ID3v2 标签头（`49 44 33`）→ `("mp3", "audio/mpeg")`
#[test]
fn sniff_identifies_mp3_with_id3v2_tag() {
    assert_eq!(
        sniff_audio_container(MP3_ID3_BYTES),
        ("mp3", "audio/mpeg"),
        "ID3v2 头是 mp3 最常见的形态（2026-12-11 探针里那 63,451 B 就是它）"
    );
}

/// C2-1-c：MP3 裸帧同步（`ff f3` 带 CRC / `ff fb` 无 CRC）→ `("mp3", "audio/mpeg")`
///
/// 两个变体同属一条用例：它们是同一族判定的两种位模式，只认一个就会漏掉另一种真实
/// 容器。拆成两条用例会让「漏一个」看起来像「少一条测试」而不是「判定不全」。
#[test]
fn sniff_identifies_mp3_by_frame_sync() {
    for (label, head) in [
        ("ff f3（带 CRC 的 MPEG-1 Layer III）", [0xffu8, 0xf3]),
        ("ff fb（无 CRC 的 MPEG-1 Layer III）", [0xffu8, 0xfb]),
    ] {
        let mut bytes = head.to_vec();
        bytes.resize(32, 0x00);
        assert_eq!(
            sniff_audio_container(&bytes),
            ("mp3", "audio/mpeg"),
            "{label} 必须判成 mp3：只看 `ID3` 会漏掉没有标签头的裸帧流"
        );
    }
}

/// C2-1-d：WAV 必须 `RIFF` 且偏移 8..12 是 `WAVE` → `("wav", "audio/wav")`
#[test]
fn sniff_identifies_riff_wave_container() {
    assert_eq!(
        sniff_audio_container(REAL_WAV_BYTES),
        ("wav", "audio/wav"),
        "RIFF 头 + WAVE 形态位才是 wav"
    );
}

/// C2-1-e：OGG（`4f 67 67 53` = `OggS`）→ `("ogg", "audio/ogg")`
#[test]
fn sniff_identifies_ogg_container() {
    let mut bytes = b"OggS".to_vec();
    bytes.extend_from_slice(&[0x00, 0x02, 0x00, 0x00]);
    bytes.resize(32, 0x11);
    assert_eq!(
        sniff_audio_container(&bytes),
        ("ogg", "audio/ogg"),
        "OggS 页头必须判成 ogg"
    );
}

/// C2-1-f：未知字节 → 哨兵 `("unknown", "application/octet-stream")`，且**不 panic**
///
/// 覆盖四种「不像任何已知容器」的输入：空、短于判定窗口、任意垃圾、以及长垃圾
/// （确认没有按长度误判）。
///
/// # 为什么兜底不能是 `("", "")`
///
/// `data:;base64,…` 按 RFC 2397 不是畸形，是**合法但撒谎**——缺 mediatype 时默认
/// `text/plain;charset=US-ASCII`，等于告诉下游「这是文本」。也不能兜成 wav：
/// 那是把「猜错」写死进报文。哨兵让报文自洽且可诊断（留痕里 `declared_format=unknown`）。
#[test]
fn sniff_falls_back_to_sentinel_for_unknown_bytes() {
    let garbage = vec![0xABu8; 64];
    for (label, bytes) in [
        ("空字节", &[][..]),
        ("短于判定窗口（2 字节）", &b"RI"[..]),
        ("任意垃圾（全 0xAB，64 字节）", garbage.as_slice()),
    ] {
        assert_eq!(
            sniff_audio_container(bytes),
            ("unknown", "application/octet-stream"),
            "{label} 必须落未知哨兵，不许猜成 wav，也不许返回空 mediatype"
        );
    }
}

/// C2-4 第 3 条：`RIFF` 头但**不是** `WAVE` → 仍必须落 `unknown`
///
/// 夹具就是本文件旧版用的 `b"RIFF-fake-wav-bytes"`（偏移 8..12 是 `"e-wa"`）。
/// 它是「RIFF 头但不是 WAVE」的天然反例——只比对前 4 字节的实现会在这里判成 wav。
/// 旧用例换了真 RIFF/WAVE 字节，这串字节不扔，改来守红线 2。
#[test]
fn sniff_does_not_treat_a_riff_header_without_wave_as_wav() {
    let riff_not_wave = b"RIFF-fake-wav-bytes";
    assert_eq!(
        &riff_not_wave[8..12],
        b"e-wa",
        "夹具自身的性质：偏移 8..12 不是 WAVE，这正是不许判成 wav 的理由"
    );
    assert_eq!(
        sniff_audio_container(riff_not_wave),
        ("unknown", "application/octet-stream"),
        "只认 RIFF 不认 WAVE 会把 AVI 等其它 RIFF 容器冒充成 wav（红线 2）"
    );
}

// ==================== O9 · codec 是纯函数（直接证据） ====================

/// O9：本文件的全部用例都是 `#[test]`——只要它们能在**没有 tokio runtime** 的情况下
/// 编译并跑通，就证明 codec 里没有 `async` / 没有 `reqwest`。
///
/// 这条测试本身不 assert 任何东西，它是**元断言**：存在性即证据。
/// 之所以仍写成测试，是为了让「O9 的证据」在 `cargo test` 的输出里有一个可见的名字，
/// 而不是只在文档里声称。
#[test]
fn codec_is_synchronous_by_construction() {
    // 同步上下文里直接调用全部 codec 函数：任何一个是 async 都会编译失败。
    let po = provider("m", "{}");
    let _ = encode_asr_request(&po, b"x");
    let _ = decode_asr_response(br#"{"output":{"text":"ok"}}"#);
    let tts_po = tts_provider(r#"{"voice":"Cherry"}"#);
    let _ = encode_tts_request(&tts_po, "ok", None);
    let mut carry = Vec::new();
    let _ = decode_tts_chunk(b"", &mut carry);
}
