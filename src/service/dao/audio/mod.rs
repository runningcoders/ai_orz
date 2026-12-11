//! 语音出站 gateway（业务侧唯一入口）
//!
//! # 三层切分里的「业务层」
//!
//! ```text
//! AudioGateway (本模块 trait)      ← domain / reflex 只认这个，不认识 HTTP 与 JSON 字段名
//!   ├─ codec  pkg::adapter::audio  ← 纯函数，零 IO（单测无需 tokio）
//!   └─ transport::AudioTransport   ← trait，唯一真实现 ReqwestAudioTransport
//! ```
//!
//! # 为什么业务层必须只认 trait
//!
//! 二期「逻辑先行」的核心断言是「**没发生**」：没发请求、没调 TTS、没打到错误域名。
//! 这些只能用**计数器**证明（设计 §2.6），而计数器要求调用方拿得到替身——
//! 所以 gateway 必须能接受任意 `AudioTransport`，而不能自己 `new` 一个真客户端。
//!
//! # 一个 trait 两个方向，两个实例各承担一边
//!
//! `AudioGateway` 同时声明 `transcribe` / `synthesize`（业务侧的统一入口形态），但
//! 「耳朵」与「嘴巴」是两条**能力不同**的 provider 记录（`capability=Asr` / `Tts`，
//! 各有自己的 `base_url` / `model_name` / `config.voice`），一个实例不可能同时是两者。
//! 因此 [`asr::AsrGateway`] 与 [`tts::TtsGateway`] 各自实现本 trait：
//!
//! - 自己那一向：真实现；
//! - 另一向：`UnsupportedOperation`，且**在触达 transport 之前**返回。
//!
//! 选运行时错误而不是把它拆成两个 trait，理由是可证伪的：provider 的 `capability`
//! 是**数据**不是类型，把 Tts provider 传给 `AsrGateway` 在类型上完全合法；
//! 此时一个带 `kind` 判别字段的显式错误，比「这个 trait 我实现不了」更能定位问题。
//! 另一个方向（拆两个 trait）会让 V4 手里需要两个不同 trait 的对象，且无法用
//! `Arc<dyn ...>` 统一持有——本期没有这个收益。
//!
//! # 本模块**不做**什么（越界即停手，见任务书）
//!
//! - 不做播放 / 队列 / 打断决策（V3 前端 + V4 接线）；
//! - 不做整段 `output.audio.url` 分支（只做流式 `output.audio.data`，设计 §八.6）；
//! - 不碰 `reflex` / `decide`（ASR/TTS 绝不进决定沙箱，红线 1）；
//! - 不产出 `SensorSignal`（音频字节绝不进信号，红线 2）。

pub mod asr;
pub mod transport;
pub mod tts;

#[cfg(test)]
#[path = "audio_tests.rs"]
mod audio_tests;

pub use asr::AsrGateway;
pub use transport::{
    AudioHttpBody, AudioHttpRequest, AudioHttpResponse, AudioTransport, ReqwestAudioTransport,
    is_timeout_error,
};
pub use tts::TtsGateway;

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::adapter::audio::{AsrTranscript, AudioChunk};
use async_trait::async_trait;
use common::enums::{AudioProtocol, ModelCapability};
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde_json::Value;
use std::time::Duration;

/// 语音出站默认超时（毫秒）
///
/// 取值理由：ASR 上行是「整段音频 → 一次转写」；TTS 是流式但本层聚合成一次响应。
/// 30s 是出站通用档（与 `pkg::http::presets::outbound` 同档），
/// 可在 provider `config.timeout_ms` 上逐模型覆盖（`resolve_timeout`）。
pub const DEFAULT_AUDIO_TIMEOUT_MS: u64 = 30_000;

/// 语音出站 gateway（业务侧唯一入口）
///
/// 两个方法各自蕴含「校验 → 组报文 → 发送 → 解码」四步，任一步失败即返回 `Err`；
/// **校验失败时一个字节都没发出去**（判据 O2/O7 的 `calls() == 0`）。
#[async_trait]
pub trait AudioGateway: Send + Sync {
    /// 语音识别：一段音频字节 → 一段文本
    async fn transcribe(&self, audio: &[u8]) -> Result<AsrTranscript>;

    /// 语音合成：一段文本 → 音频块序列
    ///
    /// 空文本**不调下游**，直接返回空块序列（判据 O8：不是 `Err`，也不是发一次空请求）。
    async fn synthesize(&self, text: &str) -> Result<Vec<AudioChunk>>;
}

// ==================== 错误构造（本模块唯一构造点） ====================
//
// 不用 `err!` 的 inline `field: {..}` 分支：该分支展开为 `field.into()`，而
// `ErrorField` 未实现 `From<serde_json::Value>`，编译不过。统一走本 helper 的好处是
// **`kind` 判别字段只有一条写入路径**——判据 O2/O3/O4 都靠 `field.kind` 区分形态，
// 若每处各写一遍 setter，迟早出现拼写不一致而测试仍绿的情况。

/// 构造带 `kind` 判别字段的错误
pub(crate) fn kind_error(kind: &str, code: ErrorCode, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(code, message).with_field(field)
}

/// 解析 provider 的 base_url（**红线 3：三套语音端点全显式必填，无缺省兜底**）
///
/// # 为什么不能给默认域名
///
/// Token Plan 套餐、按量付费、实时 WS 三者的 host / 路径 / 协议**全不同**
/// （方案 v1.1 §九）。给任何一个默认值，缺配置时都会「静默打到错误地址」——
/// 请求能发出去、可能还会返回 200，只是结果全错。这类错误在语音链路上表现为
/// 「听不清 / 念错话」，比直接报错难查十倍，所以此处必须硬失败。
///
/// 空白字符串与 `None` 同等对待：`"   "` 拼出来的 URL 是 `"   /api/..."`，
/// 它不会在本层报错，而是要靠 DNS 失败——那时已经没有「哪条配置错了」的线索。
/// 解析 provider 的出站协议（**唯一取值入口**，红线 1）
///
/// 协议必须来自显式配置，不从 `base_url` 字符串推断。缺省按能力取默认值，
/// 语音能力缺省即 `ConfigInvalid`（见 [`ModelProviderConfig::resolve_protocol`]）。
///
/// 本函数把「config 解析失败」与「协议字段缺失」收敛成同一个可判别错误
/// （`field.kind == "missing_protocol"`）：两者对调用方是同一件事——这条 provider
/// 无法判定该走哪族端点，请求一个字节都不能发出去。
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

/// 把用户填的 `base_url` 归一成**语音原生端点根**。
///
/// # 为什么需要归一（2026-12-11 真实端点实测）
///
/// 语音端点是 DashScope **原生**口径 `{host}/api/v1/services/...`，
/// 而同一个 host 的对话模型走的是 OpenAI 兼容口径 `{host}/compatible-mode/v1`。
/// 用户在模型供应商页填 base_url 时，往往直接复用同 host 的兼容地址
/// （本次两条音频配置都填了 `.../compatible-mode/v1`），拼出来就是
/// `.../compatible-mode/v1/api/v1/services/...`：
///
/// - TTS 报 `InvalidParameter: url error, please check url`
/// - ASR 直接返回空体 `{}`（HTTP 400，响应体是两个字面量花括号）
///
/// 两种报错都**不指向根因**，排查成本极高。故在此处剥掉已知的兼容后缀，
/// 让「填兼容地址」也能工作——这是**兼容性归一，不是缺省兜底**：
/// 空白 base_url 仍然硬失败（红线 3 不变），只是合法 base_url 的
/// 两种等价写法都被接受。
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

/// 解析 provider 的请求超时（`config.timeout_ms` 优先，缺省走 [`DEFAULT_AUDIO_TIMEOUT_MS`]）
///
/// `Some(0)` 视为未配置：零超时会让客户端立刻放弃，属配置手滑而非意图。
pub(crate) fn resolve_timeout(provider: &ModelProviderPo) -> Duration {
    let configured = match provider.config().timeout_ms {
        Some(ms) if ms > 0 => ms,
        _ => DEFAULT_AUDIO_TIMEOUT_MS,
    };
    Duration::from_millis(configured)
}

/// 带超时预算地执行一次 transport 发送（判据 O3 的**可离线断言**落点）
///
/// 为什么网关必须自带守卫：真实实现里 reqwest 客户端虽然也有超时，但那是「真网络才会
/// 触发的路径」，测试替身根本不经过 reqwest。判据 O3 要求「注入永不返回的 transport，
/// 断言在超时窗口内返回且错误可判别」——只有在网关这一层套预算，这条断言才成立。
///
/// 超时错误与 [`transport::classify_reqwest_error`] 归一到同一可判别类
/// （`field.kind == "timeout"`），上层只需 [`is_timeout_error`] 一个判据函数。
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
///
/// `Authorization: Bearer <api_key>` 是 dashscope 的通用鉴权形态；`api_key` 为空时
/// **不在这里报错**——空 key 会由下游 401 打回，而本模块不承担凭据有效性判定
/// （判据 O2 只要求 `base_url` 必填）。
pub(crate) fn build_headers(provider: &ModelProviderPo) -> Vec<(String, String)> {
    vec![
        (
            "Authorization".to_string(),
            format!("Bearer {}", provider.api_key),
        ),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

/// 语音下行请求头（TTS 专用）：在通用头基础上追加**流式开关**。
///
/// # 为什么必需（2026-12-11 真实端点实测）
///
/// `qwen-audio-3.0-tts-plus` 走 `/api/v1/services/audio/tts/SpeechSynthesizer` 时：
///
/// - **不带** `X-DashScope-SSE: enable` → 返回一次性 JSON，音频只给
///   `output.audio.url`（OSS 预签名链接），`output.audio.data` 是**空串**。
///   本模块按「整段 URL 分支不做」的既有裁定，解码会拿到 0 块音频——
///   表现为「调用成功但一个字也放不出来」。
/// - **带**则返回 SSE：逐帧 `event:result`，每帧
///   `output.audio.data` 是**真正的 base64 音频字节**，正是
///   [`decode_tts_chunk`] 期望的形态。
///
/// 因此「流式」不是优化项而是**本链路能否出声的前提**，必须在传输层显式声明，
/// 不能依赖下游默认值。
pub(crate) fn build_tts_headers(provider: &ModelProviderPo) -> Vec<(String, String)> {
    let mut headers = build_headers(provider);
    headers.push(("X-DashScope-SSE".to_string(), "enable".to_string()));
    headers
}

/// 把 transport 返回的状态码判成成功 / 失败（判据 O4：错误必须**含 status**）
///
/// 只接受 `2xx`。非 2xx 一律 `Err`，且把 status 与响应体前若干字符一起带进 `field`——
/// 「只报 500 不报为什么」的日志在联调时等于没有。
pub(crate) fn ensure_success_status(response: &AudioHttpResponse, operation: &str) -> Result<()> {
    if (200..300).contains(&response.status) {
        return Ok(());
    }
    // 响应体可能是二进制 / 超长：截断到可读长度，避免把整段脏字节塞进日志。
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

/// 协议与能力不匹配的统一错误（红线 1 的**可判定**出口）
///
/// 为什么不是「软降级到该能力支持的协议」：降级会让用户在界面上选了 A、
/// 系统却按 B 发出去，且下游往往仍回 2xx（例如把语音报文打进兼容族端点，
/// 有时能拿到一个与音频无关的 200），表现为「配置改了没反应」这种最难查的形态。
/// 显式报错 + 两个协议名都带上，才能让排障一步到位。
pub(crate) fn protocol_mismatch(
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

/// 反向能力调用的统一错误（见模块文档「一个 trait 两个方向」）
pub(crate) fn unsupported_direction(instance: &str, requested: &str) -> Error {
    let mut error = kind_error(
        "unsupported_direction",
        ErrorCode::UnsupportedOperation,
        format!("{instance} 实例不承载 {requested} 能力（provider capability 不匹配）"),
    );
    if let Some(field) = error.field.as_mut() {
        field.insert("instance".to_string(), Value::String(instance.to_string()));
        field.insert(
            "requested".to_string(),
            Value::String(requested.to_string()),
        );
    }
    error
}
