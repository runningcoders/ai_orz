//! 语音出站传输层：**唯一真连处**（二期设计 §2.2 三层切分的最外层）
//!
//! # 为什么是 trait 而不是直接写 reqwest
//!
//! 判据 O2/O3/O4/O8 全部要求证明「**发出去几次、报文长什么样、没发出去时一次都没发**」。
//! 直接写 `reqwest::Client` 的话，这些断言只能靠真网络或全局 mock，成本高且不可靠。
//! 把「发一个 HTTP 请求」收成一个 trait 后，测试侧注入记录型替身
//! （`calls: AtomicUsize` + `requests: Mutex<Vec<AudioHttpRequest>>`），生产侧只有
//! [`ReqwestAudioTransport`] 一个真实现。
//!
//! # 红线（本模块是它们唯一的落点）
//!
//! - **O11 HTTP 客户端统一入口**：客户端由 `crate::pkg::http::build_client` 构建，
//!   本文件不出现 `reqwest::Client::builder()`——超时/UA/代理等语义由基建统一兜住。
//! - **P-06 禁 unwrap/expect**：构建失败返回 `Result`，由调用方决定降级还是上报。
//! - 本模块属 `pkg/provider`（协议层基建），**不依赖 service 层任何模块**
//!   （分层红线，方向只允许 `domain → dal → dao → pkg`）。

use crate::pkg::http::{HttpClientOptions, build_client};
use async_trait::async_trait;
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde_json::Value;
use std::time::Duration;

// ==================== 错误构造（本模块唯一构造点） ====================
//
// 不用 `err!` 的 inline `field: {..}` 分支：该分支展开为 `field.into()`，
// 而 `ErrorField` 未实现 `From<serde_json::Value>`，编译不过。

/// 构造带 `kind` 判别字段的错误
fn kind_error(kind: &str, code: ErrorCode, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(code, message).with_field(field)
}

/// 构造带 `kind` + source 链的错误
fn kind_error_with_source<E>(kind: &str, code: ErrorCode, message: String, source: E) -> Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    kind_error(kind, code, message).with_source(source)
}

/// 超时判别字段值（与 `provider::audio::send_with_timeout` 同值，收敛点见 [`is_timeout_error`]）
const KIND_TIMEOUT: &str = "timeout";

/// 出站请求体：JSON（ASR/TTS 都是 JSON 上行）或原始字节（预留给将来的 multipart 上行）
#[derive(Debug, Clone)]
pub enum AudioHttpBody {
    /// JSON 请求体
    Json(Value),
    /// 原始字节请求体
    Bytes(Vec<u8>),
}

/// 出站请求（结构而非 `reqwest::Request`：替身要能原样保存并逐字段断言）
///
/// `headers` 是 `Vec` 而不是 `HashMap`：**顺序稳定**，断言 `headers` 时不会因哈希序随机。
#[derive(Debug, Clone)]
pub struct AudioHttpRequest {
    /// HTTP 方法（当前只有 `"POST"`）
    pub method: &'static str,
    /// 完整 URL（= `base_url` + 路径常量）
    pub url: String,
    /// 请求头（有序）
    pub headers: Vec<(String, String)>,
    /// 请求体
    pub body: AudioHttpBody,
}

/// 出站响应（只保留业务需要的两部分）
#[derive(Debug, Clone)]
pub struct AudioHttpResponse {
    /// HTTP 状态码
    pub status: u16,
    /// 响应体原始字节（**不在这里解码**：解码是 codec 的职责）
    pub body: Vec<u8>,
}

/// 语音出站传输 trait
///
/// 实现者只负责「把请求发出去、把状态码与字节拿回来」；**任何 JSON / SSE / base64
/// 语义都在 codec 层**（`pkg::adapter::audio`）。这条分工让 codec 的单测完全不需要
/// tokio runtime（判据 O9）。
#[async_trait]
pub trait AudioTransport: Send + Sync + std::fmt::Debug {
    /// 发送一个请求并等待完整响应
    async fn send(&self, req: AudioHttpRequest) -> Result<AudioHttpResponse>;
}

/// 唯一真实现：`reqwest`
///
/// 客户端在构造时一次性建好（连接池复用），超时由 `build_client` 统一承载。
#[derive(Debug, Clone)]
pub struct ReqwestAudioTransport {
    client: reqwest::Client,
}

impl ReqwestAudioTransport {
    /// 按超时构建真实现
    ///
    /// # 超时语义（预算唯一，两处执行）
    ///
    /// 语音链路的超时是「一次转写 / 一次合成」的整体预算，来源唯一：
    /// provider `config.timeout_ms`（缺省 `DEFAULT_AUDIO_TIMEOUT_MS`）。
    ///
    /// 该预算在**两个**位置执行，且两处都归一到同一个可判别类
    /// （`field.kind == "timeout"`，见 [`is_timeout_error`]），因此不存在
    /// 「到底哪层先生效」的语义歧义：
    ///
    /// - 本客户端的 reqwest 超时（真实网络下的快速中止）；
    /// - 协议层的 `tokio::time::timeout` 守卫（**替身可测**的那一层，判据 O3 要求
    ///   「注入永不返回的 transport，也要在超时窗口内返回」，没有它就只能靠真网络）。
    pub fn new(timeout: Duration) -> Result<Self> {
        let options = HttpClientOptions::new().timeout(timeout);
        let client = build_client(&options).map_err(|e| {
            kind_error_with_source(
                "client_build",
                ErrorCode::ConfigInvalid,
                "构建语音出站 HTTP 客户端失败".to_string(),
                e,
            )
        })?;
        Ok(Self { client })
    }
}

#[async_trait]
impl AudioTransport for ReqwestAudioTransport {
    async fn send(&self, req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| {
            kind_error_with_source(
                "invalid_method",
                ErrorCode::ConfigInvalid,
                format!("语音出站请求方法非法：{}", req.method),
                e,
            )
        })?;
        let mut builder = self.client.request(method, req.url.as_str());
        for (name, value) in &req.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        builder = match req.body {
            AudioHttpBody::Json(value) => builder.json(&value),
            AudioHttpBody::Bytes(bytes) => builder.body(bytes),
        };

        let response = builder
            .send()
            .await
            .map_err(|e| classify_reqwest_error(&e))?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|e| {
            kind_error_with_source(
                "read_body",
                ErrorCode::NetworkError,
                format!("读取语音出站响应体失败（status={status}）"),
                e,
            )
        })?;
        Ok(AudioHttpResponse {
            status,
            body: body.to_vec(),
        })
    }
}

/// reqwest 错误分类：**超时必须是独立可判别的一类**（判据 O3）
///
/// # 为什么不直接返回 `IoError`
///
/// `ErrorCode` 没有 `Timeout` 变体，而新增变体属于 `common` 契约变更（本期 V2 范围
/// 不含 `common/`）。因此超时用 `NetworkError` + 结构化字段 `field.kind == "timeout"`
/// 表达，并由 [`is_timeout_error`] 收敛成**唯一判据函数**——上层与测试都不许自己再拼
/// 一遍字符串比较（同语义两处以上必须收敛成谓词）。
///
/// 分诊口径与 `dao/cerebellum/client.rs` / `dao/cortex/native/http.rs` 的
/// `e.is_timeout()` 一致。
pub(crate) fn classify_reqwest_error(e: &reqwest::Error) -> Error {
    // `&reqwest::Error` 的借用寿命短于 `'static`，无法直接作为 `with_source` 的来源
    // （`with_source` 要求 `'static`）。这里保留可读的错误链文本，形态与
    // `with_source` 的可观测信息一致：分类 kind + 原始描述。
    if e.is_timeout() {
        return kind_error(
            KIND_TIMEOUT,
            ErrorCode::NetworkError,
            format!("语音出站请求超时：{e}"),
        );
    }
    let kind = if e.is_connect() { "connect" } else { "request" };
    kind_error(
        kind,
        ErrorCode::NetworkError,
        format!("语音出站请求失败：{e}"),
    )
}

/// 超时错误判别（**唯一判据函数**；上层与测试都走这里，不各写一遍字符串比较）
pub fn is_timeout_error(error: &Error) -> bool {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(Value::as_str)
        == Some(KIND_TIMEOUT)
}
