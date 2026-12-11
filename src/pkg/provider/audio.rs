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
//! # 一次 transcribe / synthesize 的分步
//!
//! - 步 0：协议校验（红线 1）—— ASR/TTS 只承载 DashScope 原生族，配错在发字节前判死；
//! - 步 1：base_url 校验（红线 3）—— 无缺省兜底，失败时 transport 一次都不调用；
//! - 步 2：codec 组报文（纯函数）；
//! - 步 3：transport 发包（唯一 IO 点，带预算守卫）；
//! - 步 4：状态码判定（非 2xx 带 status 返回）；
//! - 步 5：codec 解码（含 SSE 半包重组、seq 按流序重编、截断帧检测）。
//!
//! 判据落位：**O1** 报文形状 / **O2** base_url 不兜底 / **O3** 超时 / **O4** 非 200 /
//! **O5** malformed 解码 / **O7** voice 必填 / **O8** 空文本零请求。

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::adapter::audio::{
    ASR_PATH, AsrTranscript, AudioChunk, TTS_PATH, decode_asr_response, decode_tts_chunk,
    encode_asr_request, encode_tts_request,
};
use crate::pkg::provider::audio_transport::{
    AudioHttpBody, AudioHttpRequest, AudioHttpResponse, AudioTransport,
};
use common::enums::{AudioProtocol, ModelCapability};
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde_json::Value;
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

/// 解析 provider 的出站协议（唯一取值入口，红线 1）
///
/// 协议必须来自显式配置，不从 `base_url` 字符串推断。语音能力缺省即 `ConfigInvalid`。
/// 把「config 解析失败」与「协议字段缺失」收敛成同一个可判别错误
/// （`field.kind == "missing_protocol"`）。
pub(crate) fn resolve_protocol(
    provider: &ModelProviderPo,
    capability: ModelCapability,
    capability_label: &str,
) -> Result<AudioProtocol> {
    match provider.config().resolve_protocol(capability) {
        Ok(protocol) => Ok(protocol),
        Err(message) => Err(kind_error(
            "missing_protocol",
            ErrorCode::ConfigInvalid,
            format!("{capability_label}：{message}"),
        )),
    }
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

/// 把 transport 返回的状态码判成成功 / 失败（判据 O4：错误必须含 status）
fn ensure_success_status(response: &AudioHttpResponse, operation: &str) -> Result<()> {
    if (200..300).contains(&response.status) {
        return Ok(());
    }
    const SNIPPET_MAX_CHARS: usize = 512;
    let snippet = String::from_utf8_lossy(&response.body);
    let snippet: String = snippet.chars().take(SNIPPET_MAX_CHARS).collect();

    let mut error = kind_error(
        "non_success_status",
        ErrorCode::ThirdPartyError,
        format!("语音{operation}失败：下游返回 HTTP {}", response.status),
    );
    if let Some(field) = error.field.as_mut() {
        field.insert("status".to_string(), Value::from(response.status));
        field.insert(
            "operation".to_string(),
            Value::String(operation.to_string()),
        );
        field.insert("body".to_string(), Value::String(snippet));
    }
    Err(error)
}

/// 协议与能力不匹配的统一错误（红线 1 的可判定出口，不做软降级）
fn protocol_mismatch(
    capability_label: &str,
    configured: AudioProtocol,
    required: AudioProtocol,
) -> Error {
    let mut error = kind_error(
        "protocol_mismatch",
        ErrorCode::ConfigInvalid,
        format!(
            "{capability_label} 配置的协议是 {configured}，但该能力的报文形状只有 \
             {required} 一族支持；请改选协议或换一条 provider"
        ),
    );
    if let Some(field) = error.field.as_mut() {
        field.insert(
            "configured".to_string(),
            Value::String(configured.to_string()),
        );
        field.insert("required".to_string(), Value::String(required.to_string()));
    }
    error
}

// ==================== 协议实现：ASR ====================

/// DashScope 原生 ASR：一段音频字节 → 一段文本
pub(crate) async fn transcribe(
    transport: &dyn AudioTransport,
    provider: &ModelProviderPo,
    audio: &[u8],
) -> Result<AsrTranscript> {
    // 步 0：红线 1 —— 协议必须显式且必须是原生族
    let protocol = resolve_protocol(provider, ModelCapability::Asr, "ASR")?;
    if protocol != AudioProtocol::DashScopeNative {
        return Err(protocol_mismatch(
            "ASR",
            protocol,
            AudioProtocol::DashScopeNative,
        ));
    }

    // 步 1：红线 3 —— base_url 必填，transport 一次都不会被调用
    let base_url = resolve_base_url(provider, "ASR")?;

    // 步 2：纯函数组报文
    let body = encode_asr_request(provider, audio);

    // 步 3：唯一 IO 点（带预算守卫）
    let request = AudioHttpRequest {
        method: "POST",
        url: format!("{base_url}{ASR_PATH}"),
        headers: build_headers(provider),
        body: AudioHttpBody::Json(body),
    };
    let response = send_with_timeout(transport, request, resolve_timeout(provider), "识别").await?;

    // 步 4：状态码判定（O4）
    ensure_success_status(&response, "识别")?;

    // 步 5：解码（O5）
    decode_asr_response(&response.body)
}

// ==================== 协议实现：TTS ====================

/// DashScope 原生 TTS：一段文本 → 音频块序列
///
/// 空文本早退（O8）在这里做：`Ok(vec![])` 而非 `Err`，调用方在未说话时不该收到异常。
pub(crate) async fn synthesize(
    transport: &dyn AudioTransport,
    provider: &ModelProviderPo,
    text: &str,
) -> Result<Vec<AudioChunk>> {
    // O8：空文本不调下游
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }

    // 步 0：红线 1
    let protocol = resolve_protocol(provider, ModelCapability::Tts, "TTS")?;
    if protocol != AudioProtocol::DashScopeNative {
        return Err(protocol_mismatch(
            "TTS",
            protocol,
            AudioProtocol::DashScopeNative,
        ));
    }

    // 步 1：红线 3
    let base_url = resolve_base_url(provider, "TTS")?;

    // 步 2：codec 组报文（voice 缺失在这里就 ConfigInvalid，判据 O7）
    let body = encode_tts_request(provider, text)?;

    // 步 3：唯一 IO 点
    let request = AudioHttpRequest {
        method: "POST",
        url: format!("{base_url}{TTS_PATH}"),
        headers: build_tts_headers(provider),
        body: AudioHttpBody::Json(body),
    };
    let response = send_with_timeout(transport, request, resolve_timeout(provider), "合成").await?;

    // 步 4：状态码判定
    ensure_success_status(&response, "合成")?;

    // 步 5：解码 + SSE 半包重组
    let mut carry: Vec<u8> = Vec::new();
    let mut chunks = decode_tts_chunk(&response.body, &mut carry)?;

    // 尾部残帧：响应已完整结束却留下半行 ⇒ 流被截断，显式报错而非静默丢弃
    let residual = String::from_utf8_lossy(&carry).trim().to_string();
    if !residual.is_empty() {
        let mut error = kind_error(
            "truncated_stream",
            ErrorCode::ThirdPartyError,
            "TTS 流式响应在完整响应结束时仍残留未完成的帧".to_string(),
        );
        if let Some(field) = error.field.as_mut() {
            field.insert("residual".to_string(), Value::String(residual));
        }
        return Err(error);
    }

    // seq 按流序重编：codec 的 decode_tts_chunk 是纯函数、seq 恒为 0 占位，
    // 真实序号必须按流序赋值，否则前端播放队列拿到的全是 seq=0（音频块乱序）。
    for (index, chunk) in chunks.iter_mut().enumerate() {
        chunk.seq = u32::try_from(index).unwrap_or(u32::MAX);
    }
    Ok(chunks)
}
