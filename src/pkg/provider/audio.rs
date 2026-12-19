//! 语音协议实现（DashScope 原生族）：ASR/TTS 的纯协议编排
//!
//! # 分层位置
//!
//! ```text
//! service/dao/audio（业务层）   AsrDao / TtsDao ← 耳朵/嘴巴能力 trait，DAO 内部按 provider 分发
//!     │  传 &ModelProviderPo + &dyn AudioTransport
//!     ▼
//! pkg/provider/audio（本模块） ← 协议层：校验 → 组报文 → 发包 → 解码
//!     ├─ codec  pkg::adapter::audio（纯函数，零 IO）
//!     └─ transport  pkg::provider::audio_transport（唯一 IO 抽象）
//! ```
//!
//! 本模块**只做协议**：不认识业务调用方（reflex / finance），不持有 provider 配置
//! 与 transport 实例（都是参数传入）。业务归一化（选哪条 provider、注入哪个 transport）
//! 由 DAO 层承担；这里只保证「给定配置与字节，发出正确形状的报文并正确解码」——
//! 报文级归一化（空文本不发空请求、TTS `seq` 按流序重编）属协议自身语义，留在本层。
//!
//! # 流式下行（[`synthesize_stream`]）与聚合（[`synthesize`]）的关系
//!
//! 语音合成在协议上天然是流：下游一块一块吐 base64 音频，块之间可以间隔很久。
//! 因此本模块提供**两条**入口，且只有一条是新的：
//!
//! - [`synthesize_stream`]：返回**音频块流**。状态码与首块校验在返回前完成
//!   （失败立刻 `Err`，调用方拿到的流一定是「已确认 2xx」的），响应体逐块解码后
//!   逐块交出，**不把整条语音攒在内存里**；
//! - [`synthesize`]：既有聚合入口，签名与行为零变化，内部改为 collect 上面那条流。
//!
//! ## 超时：空闲计时，不是整条流总时长
//!
//! 这是流式改造里唯一一处**必须换掉**的语义。聚合路径的预算是「整次调用 30s」，
//! 直接套到流上会变成「整条语音必须在 30s 内合成完」——长语音（或下游稍慢）必然被误杀。
//! 本模块改用与 `pkg::http::presets::LLM_STREAM_IDLE_TIMEOUT` 同构的口径：
//!
//! - **块间空闲**：相邻两次「有字节到达」的间隔超过预算即判超时（预算来源仍是
//!   `config.timeout_ms`，缺省 [`DEFAULT_AUDIO_TIMEOUT_MS`]，与聚合路径同一份配置，
//!   不新增配置位）；**只要块持续到达就不会被判超时**，长语音不再被总时长误杀；
//! - **总量硬上限**：由流式 client 的 `MAX_TIMEOUT` 兜底（`audio_transport`），
//!   防「下游无限发块永不结束」。两者互不替代：空闲判「卡住」，硬上限判「不停」。
//!
//! ## 尾部残帧：必须作为**流的一个错误项**产出
//!
//! 聚合路径的残帧检查发生在「响应已完整读完」之后，可以 `return Err`。流式没有这个
//! 时机：流结束时若把半行留在 `carry` 里静默丢弃，被截断的语音会「听起来短了一截」
//! 而没有任何错误。所以残帧以 **`Some(Err(truncated_stream))` 的形式作为流的最后一个
//! 元素**交出（见 [`decode_tts_stream`]）——不是 `Drop` 里报错（`Drop` 无法把错误交给
//! 消费者，等于静默），也不是「结束就结束」。
//!
//! # 一次 transcribe / synthesize 的分步
//!
//! - 步 0：base_url 校验（红线 3）—— 无缺省兜底，失败时 transport 一次都不调用；
//! - 步 1：codec 组报文（纯函数）；
//! - 步 2：transport 发包（唯一 IO 点，带预算守卫）；
//! - 步 3：状态码判定（非 2xx 带 status 返回）；
//! - 步 4：codec 解码（含 SSE 半包重组、seq 按流序重编、截断帧检测）。
//!
//! 协议由 provider 决定：`DashScopeProvider` 即 DashScope 原生族（`/api/v1/services/...`），
//! 不需要额外配置位。另一个厂商若走不同报文形状，就新加一个 provider struct 并 override
//! 本模块对应方法，能力 DAO 与配置层都不用改。
//!
//! 判据落位：**O1** 报文形状 / **O2** base_url 不兜底 / **O3** 超时 / **O4** 非 200 /
//! **O5** malformed 解码 / **O7** voice 必填 / **O8** 空文本零请求。

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::adapter::audio::{
    ASR_PATH, AsrTranscript, AudioChunk, TTS_PATH, decode_asr_response, decode_tts_chunk,
    encode_asr_request, encode_tts_request,
};
use crate::pkg::provider::audio_transport::{
    AudioByteStream, AudioHttpBody, AudioHttpRequest, AudioHttpResponse, AudioHttpStream,
    AudioTransport,
};
use common::enums::VoiceStyle;
use common::error::{Error, ErrorCode, ErrorField, Result};
use futures_util::{Stream, StreamExt};
use serde_json::Value;
use std::collections::VecDeque;
use std::pin::Pin;
use std::time::Duration;

/// 语音出站默认超时（毫秒）
///
/// 取值理由：ASR 上行是「整段音频 → 一次转写」；TTS 是流式但本层聚合成一次响应。
/// 30s 是出站通用档（与 `pkg::http::presets::outbound` 同档），
/// 可在 provider `config.timeout_ms` 上逐模型覆盖（[`resolve_timeout`]）。
pub const DEFAULT_AUDIO_TIMEOUT_MS: u64 = 30_000;

// ==================== 错误构造（本模块唯一构造点） ====================

/// 构造带 `kind` 判别字段的错误
///
/// 不用 `err!` 的 inline `field: {..}` 分支：该分支展开为 `field.into()`，而
/// `ErrorField` 未实现 `From<serde_json::Value>`，编译不过。统一走本 helper 的好处是
/// **`kind` 判别字段只有一条写入路径**——判据 O2/O3/O4 都靠 `field.kind` 区分形态。
fn kind_error(kind: &str, code: ErrorCode, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(code, message).with_field(field)
}

/// 解析 provider 的 base_url（红线 3：三套语音端点全显式必填，无缺省兜底）
pub(crate) fn resolve_base_url(
    provider: &ModelProviderPo,
    capability_label: &str,
) -> Result<String> {
    let base = provider
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .ok_or_else(|| {
            kind_error(
                "missing_base_url",
                ErrorCode::ConfigInvalid,
                format!(
                    "语音模型未配置 base_url：{capability_label} 端点必须显式填写\
                     （三套语音域名互不相同，无缺省兜底）"
                ),
            )
        })?;
    Ok(normalize_audio_base_url(base))
}

/// 把用户填的 `base_url` 归一成语音原生端点根（兼容性归一，不是缺省兜底）
///
/// 语音端点是 DashScope 原生口径 `{host}/api/v1/services/...`，同 host 的对话模型
/// 走 OpenAI 兼容口径 `{host}/compatible-mode/v1`。用户常直接复用兼容地址，拼出
/// `.../compatible-mode/v1/api/v1/services/...` 导致下游 400 空体且报错不指向根因。
fn normalize_audio_base_url(base: &str) -> String {
    const COMPAT_SUFFIXES: [&str; 2] = ["/compatible-mode/v1", "/compatible-mode"];
    let mut normalized = base.trim().trim_end_matches('/');
    for suffix in COMPAT_SUFFIXES {
        if let Some(stripped) = normalized.strip_suffix(suffix) {
            normalized = stripped.trim_end_matches('/');
            break;
        }
    }
    normalized.to_string()
}

/// 解析 provider 的请求超时（`config.timeout_ms` 优先，缺省走默认值）
///
/// `Some(0)` 视为未配置：零超时会让客户端立刻放弃，属配置手滑而非意图。
pub fn resolve_timeout(provider: &ModelProviderPo) -> Duration {
    let configured = match provider.config().timeout_ms {
        Some(ms) if ms > 0 => ms,
        _ => DEFAULT_AUDIO_TIMEOUT_MS,
    };
    Duration::from_millis(configured)
}

/// 带超时预算地执行一次 transport 发送（判据 O3 的可离线断言落点）
///
/// 替身可测的那一层预算守卫：注入永不返回的 transport，也要在窗口内返回。
pub(crate) async fn send_with_timeout(
    transport: &dyn AudioTransport,
    request: AudioHttpRequest,
    timeout: Duration,
    operation: &str,
) -> Result<AudioHttpResponse> {
    match tokio::time::timeout(timeout, transport.send(request)).await {
        Ok(result) => result,
        Err(_) => {
            let mut error = kind_error(
                "timeout",
                ErrorCode::NetworkError,
                format!("语音{operation}超时（预算 {}ms）", timeout.as_millis()),
            );
            if let Some(field) = error.field.as_mut() {
                field.insert(
                    "operation".to_string(),
                    Value::String(operation.to_string()),
                );
                field.insert(
                    "timeout_ms".to_string(),
                    Value::from(timeout.as_millis() as u64),
                );
            }
            Err(error)
        }
    }
}

/// 组装出站请求头：鉴权 + JSON 内容类型
fn build_headers(provider: &ModelProviderPo) -> Vec<(String, String)> {
    vec![
        (
            "Authorization".to_string(),
            format!("Bearer {}", provider.api_key),
        ),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

/// TTS 下行请求头：在通用头基础上追加流式开关（无它下游只回 URL、audio.data 为空）
fn build_tts_headers(provider: &ModelProviderPo) -> Vec<(String, String)> {
    let mut headers = build_headers(provider);
    headers.push(("X-DashScope-SSE".to_string(), "enable".to_string()));
    headers
}

/// 诊断体是否「没有信息」——**不是**「字节数为 0」
///
/// 真实观测（2026-12-11）：ASR 缺 `parameters.format` 与「内容不是可识别语音」
/// 返回的是 **2 字节 `{}`**，即「一个字段都没有的空 JSON 对象」，而不是零字节。
/// 若按 `body.is_empty()` 判空，这两类最需要归因的失败会被判成「有诊断体」，
/// 排障时看到的仍是 `body: "{}"` —— 等于没有线索。
///
/// 故判据取「解码后没有任何可用字段」：
/// - 零字节 / 纯空白；
/// - 字面量 `{}`、`null`（含其前后的空白）。
///
/// 只看 `has-content` 不看具体错误码：下游换了错误体形状（例如 `{"code":""}`）
/// 时本函数应保持「有内容」而不去猜，宁可多带一段原文也不误判成空。
fn diagnostic_body_is_contentless(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed == "{}" || trimmed == "null"
}

/// 把 transport 返回的状态码判成成功 / 失败（判据 O4：错误必须含 status）
///
/// # 空诊断体是可诊断的，不是「没有信息」
///
/// 下游有一类失败回的是 **2 字节 `{}`**：2026-12-11 实测，ASR 缺 `parameters.format`
/// 与「内容不是可识别语音」返回的是同一个空 JSON，TTS 音色不匹配则回 411 带正文。
/// 只看 `status=400` 无法区分这两类，出站侧若把 `body` 写成空串，排障时就只剩
/// 「下游 400」这一条无指向的结论。
///
/// 故本函数对空诊断体做两件事：
/// 1. `body_state` 显式标出「读到了但为空」还是「读到了内容」，让「空体」本身成为
///    一条可判断的事实，而不是看起来像「诊断没做」；
/// 2. 把调用方给的请求摘要（`request_summary`，如 ASR 的 `model/format/bytes/magic16`）
///    挂在错误上——空体场景下它是**唯一**能归因的东西：声明 format 与真实字节魔数
///    一对比，立刻能二分「声明≠字节（我们自己的债）」与「内容不可识别（素材问题）」。
///
/// 入参用 `&str` 而不是闭包：调用点已经算好这些值（`transcribe` 里为日志也算过一次），
/// 传字符串零成本；闭包会把「何时计算」变成隐蔽分支。
fn ensure_success_status(
    response: &AudioHttpResponse,
    operation: &str,
    request_summary: &str,
) -> Result<()> {
    if (200..300).contains(&response.status) {
        return Ok(());
    }
    const SNIPPET_MAX_CHARS: usize = 512;
    let snippet = String::from_utf8_lossy(&response.body);
    let snippet: String = snippet.chars().take(SNIPPET_MAX_CHARS).collect();

    let mut error = kind_error(
        "non_success_status",
        ErrorCode::ThirdPartyError,
        if diagnostic_body_is_contentless(&response.body) {
            // 空体必须自己说出来：否则「下游 400」与「下游 400 且没有任何线索」同形
            format!(
                "语音{operation}失败：下游返回 HTTP {} 且响应体为空（无下游线索，按 request_summary 归因）",
                response.status
            )
        } else {
            format!("语音{operation}失败：下游返回 HTTP {}", response.status)
        },
    );
    if let Some(field) = error.field.as_mut() {
        field.insert("status".to_string(), Value::from(response.status));
        field.insert(
            "operation".to_string(),
            Value::String(operation.to_string()),
        );
        field.insert(
            "body_state".to_string(),
            Value::String(
                if diagnostic_body_is_contentless(&response.body) {
                    "empty"
                } else {
                    "present"
                }
                .to_string(),
            ),
        );
        field.insert("body".to_string(), Value::String(snippet));
        field.insert(
            "request_summary".to_string(),
            Value::String(request_summary.to_string()),
        );
    }
    Err(error)
}

// ==================== 协议实现：ASR ====================

/// 取字节流前 16 字节的 hex 形态（不足 16 字节就取全部；空输入返回 `""`）
///
/// # 为什么是前 16 字节而不是更多
///
/// 需要判别的容器族魔数全部落在前 8 字节内：ID3v2 `49 44 33`、EBML `1a 45 df a3`、
/// RIFF `52 49 46 46`（wav）、OggS `4f 67 67 53`。取 16 是留一档给「同族里再分型」
/// （例如 MP4 的 `ftyp` 品牌在偏移 4~12）。再长就是日志噪音，且不适合贴进工单。
///
/// # ⚠️ 本函数是 magic16 格式化的唯一实现
///
/// 两个消费方共用它：① 本文件的 ASR 入站留痕日志（`transcribe` 里算 `magic16=`）；
/// ② `voice/asr` 响应体的 `magic16` 可诊断字段。**禁止第二份 hex 格式化实现**——
/// 两处必然漂移，而漂移的那天没人知道哪份是真的。
///
/// 提成 `pub(crate)` 而不是搬到 `pkg::adapter::audio`：搬家的收益只是「位置更顺」，
/// 成本是连测试 import 一起动，不划算；`pkg::` 是共享基建层，handler 直接 use
/// 不构成四层边界的破坏。
pub(crate) fn magic16_hex(audio: &[u8]) -> String {
    let mut out = String::with_capacity(32);
    for byte in audio.iter().take(16) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// DashScope 原生 ASR：一段音频字节 → 一段文本
pub(crate) async fn transcribe(
    transport: &dyn AudioTransport,
    provider: &ModelProviderPo,
    audio: &[u8],
) -> Result<AsrTranscript> {
    // 步 -1：空音频就地拒绝——不浪费一次请求，也不让下游回一个无法归因的 400。
    //
    // 这是本侧**唯一**的拦截，边界由 AC-B9.3 钉死：**只拦「内容字节为 0」**。
    // 绝不拦 mime / 容器类型——2026-12-11 单变量探针已证下游按字节魔数嗅探
    // （mp3 与 WebM/Opus 在同一份 `format="wav"` 声明下都被正确转写），
    // 拦声明值会拦下刚被证明能直通的合法 WebM。判据是「谁有观测权」：
    // 采集侧手里就有字节，能在错误发生前发现不一致，代价为零；本侧拿到字节时
    // 偏差已成既定事实，此时拦截没有增益，只有误杀风险。
    if audio.is_empty() {
        let mut error = kind_error(
            "empty_audio",
            ErrorCode::InvalidRequest,
            "ASR 上行音频为空（0 字节），未发出请求".to_string(),
        );
        if let Some(field) = error.field.as_mut() {
            field.insert(
                "model".to_string(),
                Value::String(provider.model_name.clone()),
            );
            field.insert("bytes".to_string(), Value::from(0u64));
        }
        return Err(error);
    }

    // 步 0：红线 3 —— base_url 必填，transport 一次都不会被调用
    let base_url = resolve_base_url(provider, "ASR")?;

    // 步 1：纯函数组报文
    let body = encode_asr_request(provider, audio);

    // 声明的唯一真值读回：报文里的 `parameters.format` 就是本侧对外声称的容器，
    // 留痕与错误上下文都消费这一个值——不另开记录通道（两条通道现在同源，
    // 将来改报文忘改留痕就会静默漂移）。
    let declared_format = body
        .pointer("/parameters/format")
        .and_then(Value::as_str)
        .expect("encode_asr_request 恒下发 parameters.format（协议必填，O1 守）")
        .to_owned();

    // 步 1.5：**入站留痕**（只记录，不拦截）——四个字段一个不少。
    //
    // 位置刻意选在「报文已构造、请求尚未发出」这一刻：它记录的正是**即将上行**的
    // 那份内容（`body` 里的 `data` 就是 `audio` 的 base64），而不是更早的入参快照。
    //
    // 为什么非做不可：`declared_format` 现在从报文回读（声明由 `sniff_audio_container`
    // 从字节推导，报文是唯一真值），它与 `magic16` 是**同一条字节链上的两次观测**。
    // 两者对不上 ⇒ 要么嗅探没覆盖到这种容器（回归），要么字节在链路上被改写；
    // 两者一致而下游仍 400 ⇒ 问题在内容（采样率 / 编码 profile），不在声明。
    // 这条日志就是二分「我们发错了」与「素材不行」的第一手材料，也是本侧唯一上行留痕。
    //
    // 级别取 INFO 而不是 DEBUG：它是故障排查的第一手证据，生产默认级别必须可见。
    // 字段用内联 `key=value` 而不是结构化 `tracing` 字段：仓内日志统一走
    // `log_info!`（CODE_STANDARDS §八），且这四个值要能被 `grep` 直接捞出来贴进工单。
    log_info!(
        "asr_request model={} declared_format={} bytes={} magic16={}",
        provider.model_name,
        declared_format,
        audio.len(),
        magic16_hex(audio)
    );

    // 步 2：唯一 IO 点（带预算守卫）
    let request = AudioHttpRequest {
        method: "POST",
        url: format!("{base_url}{ASR_PATH}"),
        headers: build_headers(provider),
        body: AudioHttpBody::Json(body),
    };
    let response = send_with_timeout(transport, request, resolve_timeout(provider), "识别").await?;

    // 步 3：状态码判定（O4）
    ensure_success_status(
        &response,
        "识别",
        &format!(
            "model={} declared_format={} bytes={} magic16={}",
            provider.model_name,
            declared_format,
            audio.len(),
            magic16_hex(audio)
        ),
    )?;

    // 步 4：解码（O5）
    decode_asr_response(&response.body)
}

// ==================== 协议实现：TTS ====================

/// 音频块流：**逐块到达**的 [`AudioChunk`]，`Err` 表示该次下行失败
///
/// 契约要点（前端播放队列直接依赖这三条）：
/// - `seq` 从 0 起**严格递增、无跳号**（本模块赋值，codec 的占位 0 不算数）；
/// - 终结帧 `last == true` 且 `bytes` 为空，只出现一次、一定在最后；
/// - 任何错误（空闲超时 / 传输中断 / 报文污染 / 尾部残帧）都以 `Err` 项产出，
///   **不会**混进 `Ok` 块里被当成正常结束。
pub type AudioChunkStream = Pin<Box<dyn Stream<Item = Result<AudioChunk>> + Send>>;

/// 构造一次「块间空闲超时」错误（与聚合路径同 kind，收敛判据 [`crate::pkg::provider::audio_transport::is_timeout_error`]）
fn stream_idle_timeout_error(idle: Duration) -> Error {
    let mut error = kind_error(
        "timeout",
        ErrorCode::NetworkError,
        format!("语音合成流空闲超时（{}ms 内无新数据）", idle.as_millis()),
    );
    if let Some(field) = error.field.as_mut() {
        field.insert("operation".to_string(), Value::String("合成".to_string()));
        field.insert(
            "timeout_ms".to_string(),
            Value::from(idle.as_millis() as u64),
        );
        field.insert(
            "stage".to_string(),
            Value::String("stream_idle".to_string()),
        );
    }
    error
}

/// 构造「尾部残帧」错误（流已结束却留下未完成的帧 ⇒ 被截断）
fn truncated_stream_error(residual: &str) -> Error {
    let mut error = kind_error(
        "truncated_stream",
        ErrorCode::ThirdPartyError,
        "TTS 流式响应在流结束时仍残留未完成的帧".to_string(),
    );
    if let Some(field) = error.field.as_mut() {
        field.insert("residual".to_string(), Value::String(residual.to_string()));
    }
    error
}

/// 非 2xx 时的诊断体：把流读到可读片段为止（**best effort**，读不到也不影响主错误）
///
/// 为什么要读：非 200 的错误体往往是唯一能定位根因的东西（缺 format 的 400、
/// 音色不匹配的 411 都在 body 里）。状态码已先到，故主错误不依赖本函数是否成功。
const DIAGNOSTIC_BODY_MAX_BYTES: usize = 64 * 1024;

async fn drain_for_diagnosis(mut body: AudioByteStream, idle: Duration) -> Vec<u8> {
    let mut collected: Vec<u8> = Vec::new();
    // 读完 / 传输中断 / 诊断等待超时：三种都停手（`while let` 只继续「真拿到字节」这一支），
    // 就地返回已拿到的片段——诊断体是 best effort，读不到也不影响主错误。
    while let Ok(Some(Ok(bytes))) = tokio::time::timeout(idle, body.next()).await {
        collected.extend_from_slice(&bytes);
        if collected.len() >= DIAGNOSTIC_BODY_MAX_BYTES {
            break;
        }
    }
    collected
}

/// 把一个字节流解码成块流（**流式路径的 codec 适配层**）
///
/// # 三条不可省的纪律
///
/// 1. **`carry` 全程只有一份**：它属于本流的状态（放在 `unfold` 的 state 里），
///    不随块 `new` 一次。每次 `new` 都会把上一块的半行丢掉，表现为「偶尔少一句」。
/// 2. **尾部残帧必须作为流的错误项**：见模块文档。`Drop` 里报错等于不报错。
/// 3. **错误项之后立刻终止**：置 `finished` 后下一次 `poll` 返回 `None`，
///    不继续消费下游（避免「出错后还吐了半条语音」这种更难查的形态）。
///
/// `decode_tts_chunk` 一行未改：它本来就是按**任意字节切分**设计的 carry 状态机，
/// 流式只是终于把它放到「真实任意切分」的生产路径上。
fn decode_tts_stream(byte_stream: AudioByteStream, idle: Duration) -> AudioChunkStream {
    struct State {
        inner: AudioByteStream,
        carry: Vec<u8>,
        pending: VecDeque<AudioChunk>,
        next_seq: u32,
        idle: Duration,
        finished: bool,
    }

    let state = State {
        inner: byte_stream,
        carry: Vec::new(),
        pending: VecDeque::new(),
        next_seq: 0,
        idle,
        finished: false,
    };

    Box::pin(futures_util::stream::unfold(state, |mut st| async move {
        loop {
            // ① 已解码出的块优先交出（一次喂入可能解出多帧）
            if let Some(mut chunk) = st.pending.pop_front() {
                // seq 按流序重编：codec 的 seq 恒为 0 占位，真实序号只能在这里赋值
                chunk.seq = st.next_seq;
                st.next_seq = st.next_seq.saturating_add(1);
                return Some((Ok(chunk), st));
            }
            if st.finished {
                return None;
            }
            // ② 等下一段字节——**只计这一段的等待时间**，不是整条流的总时长
            match tokio::time::timeout(st.idle, st.inner.next()).await {
                Err(_) => {
                    st.finished = true;
                    return Some((Err(stream_idle_timeout_error(st.idle)), st));
                }
                Ok(None) => {
                    st.finished = true;
                    let residual = String::from_utf8_lossy(&st.carry).trim().to_string();
                    if residual.is_empty() {
                        return None;
                    }
                    return Some((Err(truncated_stream_error(&residual)), st));
                }
                Ok(Some(Err(error))) => {
                    st.finished = true;
                    return Some((Err(error), st));
                }
                Ok(Some(Ok(bytes))) => match decode_tts_chunk(&bytes, &mut st.carry) {
                    Ok(chunks) => st.pending.extend(chunks),
                    Err(error) => {
                        st.finished = true;
                        return Some((Err(error), st));
                    }
                },
            }
        }
    }))
}

/// DashScope 原生 TTS（流式）：一段文本 → **音频块流**
///
/// # 返回语义（调用方唯一需要知道的两件事）
///
/// - 返回 `Err` ⇒ **一个块的流都没交出去**：base_url 缺失、voice 缺失、拿响应头超时、
///   非 2xx、连接都没建立——全在这一步失败（与聚合路径的「校验失败时零请求」同构）。
/// - 返回 `Ok(stream)` ⇒ 状态码已确认 2xx，后续的块与错误**都在流里**。
///
/// # 与 [`send_with_timeout`] 的分工（不改它，也不绕它）
///
/// `send_with_timeout` 的语义是「整次调用一个预算」，ASR 仍在依赖它（一次转写就是一次
/// 完整往返），**一行都不动**。本函数不调用它，而是自己按**块**计时：包住的是
/// `send_stream` 取响应头那一次 await 与之后每一次 `next()`，不包整条流。
pub(crate) async fn synthesize_stream(
    transport: &dyn AudioTransport,
    provider: &ModelProviderPo,
    text: &str,
    voice_style: Option<VoiceStyle>,
) -> Result<AudioChunkStream> {
    // O8：空文本不调下游（返回空流，不是 Err）
    if text.trim().is_empty() {
        return Ok(Box::pin(futures_util::stream::empty()));
    }

    // 步 0：红线 3 —— base_url 必填，transport 一次都不会被调用
    let base_url = resolve_base_url(provider, "TTS")?;

    // 步 1：codec 组报文（协议层把标准音色档位翻译为下游 voice，缺失报 ConfigInvalid，判据 O7）
    let body = encode_tts_request(provider, text, voice_style)?;

    let request = AudioHttpRequest {
        method: "POST",
        url: format!("{base_url}{TTS_PATH}"),
        headers: build_tts_headers(provider),
        body: AudioHttpBody::Json(body),
    };

    // 空闲预算与聚合路径同源（config.timeout_ms → 缺省 30s）：不新增配置位，
    // 也不会出现「同一 provider 两条路径两个预算」的漂移。
    let idle = resolve_timeout(provider);

    // 步 2：唯一 IO 点。这里包住的只是「拿到响应头」这一次 await，
    // 不是整条流——body 的读取由 decode_tts_stream 逐块计时。
    let response = match tokio::time::timeout(idle, transport.send_stream(request)).await {
        Ok(result) => result?,
        Err(_) => {
            let mut error = stream_idle_timeout_error(idle);
            if let Some(field) = error.field.as_mut() {
                field.insert(
                    "stage".to_string(),
                    Value::String("await_headers".to_string()),
                );
            }
            return Err(error);
        }
    };

    // 步 3：状态码判定（非 2xx 先把诊断体读出来，再交给同一个判定函数——错误形状与
    // 聚合路径逐字段一致，调用方不需要区分「这次是流式还是聚合」）
    //
    // 这里必须早退：`response.body` 是 `Pin<Box<dyn Stream>>`（不可 Copy），
    // 一旦在 if 里被移走，后面那行就编译不过。
    let AudioHttpStream { status, body } = response;
    if !(200..300).contains(&status) {
        let body = drain_for_diagnosis(body, idle).await;
        ensure_success_status(
            &AudioHttpResponse { status, body },
            "合成",
            &format!(
                "model={} voice={} text_chars={}",
                provider.model_name,
                provider.config().voice.as_deref().unwrap_or("<unset>"),
                text.chars().count()
            ),
        )?;
        // 理论上不可达（ensure_success_status 对非 2xx 必 Err）；写成显式返回而不是
        // `unreachable!()`，是为了让「未来有人把 2xx 判定改宽」时这里退化成 200 空流
        // 而不是 panic。
        return Ok(Box::pin(futures_util::stream::empty()));
    }

    // 步 4：逐块解码（seq 递增 / 尾部残帧显式报错，都在 decode_tts_stream 里）
    Ok(decode_tts_stream(body, idle))
}

/// DashScope 原生 TTS（聚合）：一段文本 → 音频块序列
///
/// 空文本早退（O8）在这里做：`Ok(vec![])` 而非 `Err`，调用方在未说话时不该收到异常。
///
/// # 本函数是 [`synthesize_stream`] 的消费者
///
/// 签名与行为**零变化**（`TtsDao::synthesize` 的对外契约依赖它）：内部把块流 collect
/// 成 `Vec`，任一错误项立即上抛。这样「流式」只有一条实现，「聚合」不再有第二套
/// 解码/残帧/seq 逻辑——同一语义只写一遍，是这次改写唯一的理由。
pub(crate) async fn synthesize(
    transport: &dyn AudioTransport,
    provider: &ModelProviderPo,
    text: &str,
    voice_style: Option<VoiceStyle>,
) -> Result<Vec<AudioChunk>> {
    let mut stream = synthesize_stream(transport, provider, text, voice_style).await?;
    let mut chunks: Vec<AudioChunk> = Vec::new();
    while let Some(item) = stream.next().await {
        chunks.push(item?);
    }
    Ok(chunks)
}

#[cfg(test)]
#[path = "audio_stream_tests.rs"]
mod audio_stream_tests;

#[cfg(test)]
#[path = "audio_asr_trace_tests.rs"]
mod audio_asr_trace_tests;
