//! 语音 gateway 单测（判据 O1 / O2 / O3 / O4 / O7 / O8）
//!
//! # 为什么这些用例必须是 `#[tokio::test]`，而 codec 的必须是 `#[test]`
//!
//! gateway 的方法签名是 `async fn`（它要 await transport），所以这里需要 runtime；
//! codec 的签名不含 `async`（判据 O9），所以那边**一个 `#[tokio::test]` 都不能有**。
//! 两个文件对 `#[test]` / `#[tokio::test]` 的选择本身就是判据的证据形态：
//! 若哪天有人把 IO 混进 codec，`audio_tests.rs`（codec 侧）会编译不过。
//!
//! # 替身为什么必须记 request 而不只记次数
//!
//! 只记次数的替身无法发现「请求打到了错误的 base_url」——而那正是红线 3 要防的
//! 静默错误（设计 §2.5）。所以 [`FakeTransport`] 同时记录 `calls` 与 `requests`。

use super::probe::{probe_asr_with, probe_tts_with};
use super::{AsrDao, AsrDaoImpl, AsrProbe, TtsDao, TtsDaoImpl};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::{ASR_PATH, TTS_PATH};
use crate::pkg::provider::audio_transport::{
    AudioHttpBody, AudioHttpRequest, AudioHttpResponse, AudioTransport, is_timeout_error,
};
use async_trait::async_trait;
use common::enums::VoiceStyle;
use common::enums::agent::ModelProviderStatus;
use common::enums::provider::{ModelCapability, ProviderType};
use common::error::{ErrorCode, Result};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ==================== 测试替身 ====================

/// 预置的响应形态
#[derive(Debug, Clone)]
enum FakeOutcome {
    /// 立即返回给定响应
    Respond(AudioHttpResponse),
    /// 永不返回（用于 O3 超时断言）
    Hang,
}

/// 记录型 transport 替身：`calls` 计数 + `requests` 原样保存
#[derive(Debug)]
struct FakeTransport {
    calls: AtomicUsize,
    requests: Mutex<Vec<AudioHttpRequest>>,
    outcomes: Mutex<Vec<FakeOutcome>>,
}

impl FakeTransport {
    /// 按预置序列构造（每次 `send` 取下一个 outcome；用尽则返回 500）
    fn new(outcomes: Vec<FakeOutcome>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            outcomes: Mutex::new(outcomes),
        })
    }

    /// 已经发出去几次
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// 取出全部已发送请求（克隆）
    fn requests(&self) -> Vec<AudioHttpRequest> {
        self.requests.lock().expect("requests 锁未中毒").clone()
    }
}

#[async_trait]
impl AudioTransport for FakeTransport {
    async fn send(&self, req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().expect("requests 锁未中毒").push(req);
        let outcome = {
            let mut outcomes = self.outcomes.lock().expect("outcomes 锁未中毒");
            if outcomes.is_empty() {
                FakeOutcome::Respond(AudioHttpResponse {
                    status: 500,
                    body: b"fake exhausted".to_vec(),
                })
            } else {
                outcomes.remove(0)
            }
        };
        match outcome {
            FakeOutcome::Respond(response) => Ok(response),
            // 「永不返回」：用 pending future 模拟真实的挂死。判据 O3 要求网关自带
            // 预算守卫——没有守卫时这条用例会挂死整个测试进程（正是缺陷形态）。
            //
            // 用 `pending::<T>()` 而不是 `loop {}`：前者是「合法但永不就绪的 future」，
            // 后者会让 tokio 的 worker 空转占满 CPU，干扰并行跑的其它用例。
            FakeOutcome::Hang => std::future::pending::<Result<AudioHttpResponse>>().await,
        }
    }
}

/// 读取错误的 `kind` 判别字段（多个用例共用，避免各写一遍链式取值）
fn error_kind(error: &common::error::Error) -> Option<&str> {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(Value::as_str)
}

// ==================== provider 构造 ====================

/// 构造 provider；`base_url` 由参数决定（`None` / 空白用于 O2）
fn provider(capability: ModelCapability, base_url: Option<&str>, config: &str) -> ModelProviderPo {
    let mut po = ModelProviderPo::new(
        "test-audio".to_string(),
        ProviderType::Qwen,
        capability,
        "qwen-audio-3.0-asr-flash".to_string(),
        "sk-test-key".to_string(),
        base_url.map(str::to_string),
        None,
        "tester".to_string(),
    );
    po.config = config.to_string();
    po.status = ModelProviderStatus::Normal;
    po
}

/// 可用的 ASR provider（**显式声明原生族协议**：语音能力的协议无缺省，见红线 2）
fn asr_provider() -> ModelProviderPo {
    provider(
        ModelCapability::Asr,
        Some("https://asr.example.invalid"),
        r#"{}"#,
    )
}

/// 可用的 TTS provider（带 voice + 显式原生族协议）
fn tts_provider() -> ModelProviderPo {
    provider(
        ModelCapability::Tts,
        Some("https://tts.example.invalid"),
        r#"{"voice":"Cherry"}"#,
    )
}

/// 成功的 ASR 响应字节
///
/// 用 `str` 再 `.as_bytes()` 而不是 `br"..."`：`br""` 字面量**只允许 ASCII**，
/// 响应里必然有中文（转写文本），所以字节字面量在这里根本写不出来。
fn asr_ok_body() -> Vec<u8> {
    r#"{"output":{"text":"我先查一下。","sentence":[{"text":"我先查一下。"}]}}"#
        .as_bytes()
        .to_vec()
}

/// 成功的 TTS 响应字节（一个音频块 + 终结帧）
fn tts_ok_body() -> Vec<u8> {
    use base64::Engine as _;
    let audio = base64::engine::general_purpose::STANDARD.encode([0x49u8, 0x44, 0x33]);
    format!(
        "data:{{\"output\":{{\"audio\":{{\"data\":\"{audio}\"}}}}}}\ndata:{{\"output\":{{\"finish_reason\":\"stop\"}}}}\n"
    )
    .into_bytes()
}

// ==================== O1 · ASR 报文形状（含 calls()==1） ====================

/// O1：`calls()==1` + `url == base_url + ASR_PATH` + `Authorization: Bearer <key>` +
/// `body["model"] == provider.model_name`
#[tokio::test]
async fn asr_request_shape_is_exactly_expected() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: asr_ok_body(),
    })]);
    let po = asr_provider();
    let gateway = AsrDaoImpl::new(po.clone(), fake.clone());

    let transcript = gateway
        .transcribe(test_ctx(), b"fake-wav")
        .await
        .expect("必须成功");
    assert_eq!(transcript.text, "我先查一下。");

    // 恰好发了一次（不是 ≥1）
    assert_eq!(fake.calls(), 1, "一次 transcribe 只能发一个请求");

    let requests = fake.requests();
    let request = requests.first().expect("必须记录到请求");
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.url,
        format!("{}{ASR_PATH}", "https://asr.example.invalid"),
        "URL 必须是 base_url + ASR_PATH，不得有多余或缺失的斜杠"
    );

    let authorization = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.as_str());
    assert_eq!(
        authorization,
        Some("Bearer sk-test-key"),
        "必须带 Bearer 鉴权头，实际 headers={:?}",
        request.headers
    );

    let body = match &request.body {
        AudioHttpBody::Json(value) => value.clone(),
        other => panic!("ASR 必须用 JSON 请求体，实际 {other:?}"),
    };
    assert_eq!(
        body.get("model").and_then(Value::as_str),
        Some("qwen-audio-3.0-asr-flash"),
        "body.model 必须等于 provider.model_name"
    );
    assert!(
        body.pointer("/input/messages/0/content/0/input_audio/data")
            .is_some(),
        "body 必须含音频 data URL，实际 {body}"
    );
}

/// O1 收尾：ASR 成功路径下 `base_url` 的尾部斜杠被吸收，不产生双斜杠
#[tokio::test]
async fn asr_url_absorbs_trailing_slash_in_base_url() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: asr_ok_body(),
    })]);
    let po = provider(
        ModelCapability::Asr,
        Some("https://asr.example.invalid/"),
        r#"{}"#,
    );
    let gateway = AsrDaoImpl::new(po, fake.clone());
    gateway
        .transcribe(test_ctx(), b"x")
        .await
        .expect("必须成功");

    let url = fake.requests()[0].url.clone();
    assert!(
        !url.contains("//api/"),
        "base_url 尾斜杠必须被吸收，实际 {url}"
    );
}

// ==================== O2 · 三套 base_url 不兜底（红线 3） ====================

/// O2：`base_url` 为 `None` → `ConfigInvalid` **且 `calls()==0`**
///
/// 关键在第二个断言：用**计数器**证明「一个字节都没发出去」，
/// 而不是「错误是 ConfigInvalid 所以大概没发」。
#[tokio::test]
async fn asr_missing_base_url_is_config_invalid_and_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    let po = provider(ModelCapability::Asr, None, r#"{}"#);
    let gateway = AsrDaoImpl::new(po, fake.clone());

    let error = gateway
        .transcribe(test_ctx(), b"x")
        .await
        .expect_err("缺 base_url 必须报错");
    assert_eq!(
        error.code,
        ErrorCode::ConfigInvalid,
        "必须是 ConfigInvalid，实际 {error:?}"
    );
    assert_eq!(fake.calls(), 0, "校验失败时不得发出任何请求");
}

/// O2：`base_url` 为纯空白 → 同上（空白不是「有值」）
#[tokio::test]
async fn asr_blank_base_url_is_config_invalid_and_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    let po = provider(ModelCapability::Asr, Some("   "), r#"{}"#);
    let gateway = AsrDaoImpl::new(po, fake.clone());

    let error = gateway
        .transcribe(test_ctx(), b"x")
        .await
        .expect_err("空白 base_url 必须报错");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(fake.calls(), 0);
}

/// O2：TTS 侧同样不兜底（三套端点都要守住，不是只守 ASR）
#[tokio::test]
async fn tts_missing_base_url_is_config_invalid_and_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    let po = provider(ModelCapability::Tts, None, r#"{"voice":"Cherry"}"#);
    let gateway = TtsDaoImpl::new(po, fake.clone());

    let error = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect_err("缺 base_url 必须报错");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(fake.calls(), 0);
}

// ==================== O3 · 超时 ====================

/// O3：注入「永不返回」的 transport → 网关必须在预算内返回，且错误可判别为超时
///
/// 预算来自 `config.timeout_ms`（这里设 50ms，让用例毫秒级结束）。
/// 断言分两段：
/// 1. **确实在预算附近返回**（不是永远挂着）——用 `tokio::time::timeout` 在外层兜住，
///    超时即判失败，避免缺陷实现把整个测试进程挂死；
/// 2. 错误是**超时专用可判别类**，不是泛化 IO 错误。
#[tokio::test]
async fn asr_times_out_with_dedicated_error_variant() {
    let fake = FakeTransport::new(vec![FakeOutcome::Hang]);
    let po = provider(
        ModelCapability::Asr,
        Some("https://asr.example.invalid"),
        r#"{"timeout_ms":50}"#,
    );
    let gateway = AsrDaoImpl::new(po, fake.clone());

    let outer = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        gateway.transcribe(test_ctx(), b"x"),
    )
    .await;
    let result = outer.expect("网关必须自带超时守卫；这里超时说明守卫缺失（缺陷形态）");
    let error = result.expect_err("挂死的下游必须报超时");

    assert!(
        is_timeout_error(&error),
        "必须是超时专用可判别类（field.kind == timeout），实际 {error:?}"
    );
    assert_eq!(fake.calls(), 1, "超时发生在请求已发出之后");
}

/// O3：TTS 侧同样有预算守卫
#[tokio::test]
async fn tts_times_out_with_dedicated_error_variant() {
    let fake = FakeTransport::new(vec![FakeOutcome::Hang]);
    let po = provider(
        ModelCapability::Tts,
        Some("https://tts.example.invalid"),
        r#"{"voice":"Cherry","timeout_ms":50}"#,
    );
    let gateway = TtsDaoImpl::new(po, fake.clone());

    let outer = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        gateway.synthesize(test_ctx(), "你好"),
    )
    .await;
    let result = outer.expect("网关必须自带超时守卫");
    let error = result.expect_err("挂死的下游必须报超时");
    assert!(is_timeout_error(&error), "实际 {error:?}");
}

// ==================== O4 · 非 200 ====================

/// O4：`status=500` + 任意 body → `Err` 含 status，**且不 panic**
#[tokio::test]
async fn asr_non_200_returns_error_with_status() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 500,
        body: b"internal error, not json at all".to_vec(),
    })]);
    let gateway = AsrDaoImpl::new(asr_provider(), fake.clone());

    let error = gateway
        .transcribe(test_ctx(), b"x")
        .await
        .expect_err("500 必须报错");
    assert_eq!(
        error
            .field
            .as_ref()
            .and_then(|f| f.get("status"))
            .and_then(Value::as_u64),
        Some(500),
        "错误必须带 status，否则联调时无法判断是一次性故障还是路径错了。实际 {error:?}"
    );
    assert!(
        error.msg.contains("500"),
        "人类可读消息也应含状态码，实际 {}",
        error.msg
    );
}

/// O4：TTS 侧非 200 同样带 status
#[tokio::test]
async fn tts_non_200_returns_error_with_status() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 503,
        body: b"busy".to_vec(),
    })]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    let error = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect_err("503 必须报错");
    assert_eq!(
        error
            .field
            .as_ref()
            .and_then(|f| f.get("status"))
            .and_then(Value::as_u64),
        Some(503)
    );
}

/// 标准音色风格经 DAO 透传到协议层：请求体 `input.voice` 为翻译后的下游音色
///
/// 证明「业务层标准配置 → 协议层翻译」链路在 DAO 处没有断：DAO 不解析音色标识，
/// 只把 `VoiceStyle` 下传，由协议层翻译成具体参数。
#[tokio::test]
async fn tts_dao_translates_standard_voice_style_into_request() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: tts_ok_body(),
    })]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone())
        .with_voice_style(Some(VoiceStyle::GentleFemale));
    gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect("带标准音色档位应成功");
    assert_eq!(gateway.voice_style(), Some(VoiceStyle::GentleFemale));

    let requests = fake.requests();
    let request = requests.first().expect("必须记录到请求");
    let body = match &request.body {
        AudioHttpBody::Json(value) => value.clone(),
        other => panic!("TTS 必须用 JSON 请求体，实际 {other:?}"),
    };
    assert_eq!(
        body.pointer("/input/voice").and_then(Value::as_str),
        Some("Serena"),
        "GentleFemale 应翻译为 Serena，实际 {body}"
    );
}

/// O4 边界：`2xx` 分支必须真的走通（防止「把所有状态都当失败」被上面两条满足）
#[tokio::test]
async fn success_status_2xx_path_is_actually_taken() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: asr_ok_body(),
    })]);
    let gateway = AsrDaoImpl::new(asr_provider(), fake.clone());
    assert!(gateway.transcribe(test_ctx(), b"x").await.is_ok());
}

// ==================== O8 · 空 speech 不调 TTS ====================

/// O8：`synthesize("")` → `calls()==0`，返回 `Ok(空块列表)`
///
/// 三个断言缺一不可：不是 `Err`（否则每条无语音回复都留假告警）、
/// 不发请求（否则白打一次下游）、块列表为空。
#[tokio::test]
async fn tts_empty_text_returns_ok_empty_and_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    let chunks = gateway
        .synthesize(test_ctx(), "")
        .await
        .expect("空文本不是错误");
    assert!(chunks.is_empty(), "空文本必须返回空块列表");
    assert_eq!(fake.calls(), 0, "空文本不得发出任何请求");
}

/// O8 补充：纯空白文本与空串同等对待（避免「一个空格就打一次下游」）
#[tokio::test]
async fn tts_whitespace_only_text_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    let chunks = gateway
        .synthesize(test_ctx(), "  \n\t ")
        .await
        .expect("空白文本不是错误");
    assert!(chunks.is_empty());
    assert_eq!(fake.calls(), 0);
}

// ==================== TTS 正向路径 · 流式块与 seq 重编 ====================

/// 正向：成功的 200 流式响应 → 音频块按流序 `seq=0,1,...`，终结帧 `last=true`
///
/// 这条守的是 codec 的「`seq` 恒 0 占位」约定：真实序号必须由 gateway 重编。
/// 若 gateway 忘了重编，前端播放队列拿到的全是 `seq=0`。
#[tokio::test]
async fn tts_success_renumbers_seq_and_marks_last_frame() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: tts_ok_body(),
    })]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    let chunks = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect("必须成功");
    assert_eq!(chunks.len(), 2, "一个音频块 + 一个终结帧");
    assert_eq!(chunks[0].seq, 0);
    assert_eq!(chunks[1].seq, 1);
    assert_eq!(chunks[0].bytes, vec![0x49u8, 0x44, 0x33]);
    assert!(!chunks[0].last);
    assert!(chunks[1].last);
    assert_eq!(
        fake.requests()[0].url,
        format!("{}{TTS_PATH}", "https://tts.example.invalid"),
        "TTS URL 必须是 base_url + TTS_PATH"
    );
}

/// 反向：响应体在完整结束处留下半行 → `Err`（流被截断，不许静默少一段音频）
#[tokio::test]
async fn tts_truncated_stream_is_an_error() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: b"data:{\"output\":{\"finish_reason\":\"stop\"}}".to_vec(), // 缺尾部换行
    })]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    let error = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect_err("截断的流必须报错");
    assert_eq!(error_kind(&error), Some("truncated_stream"));
}

// ==================== O7 · TTS voice 必填（gateway 侧 calls()==0） ====================
//
// 为什么这两条必须落在这里而不是 codec 侧（`src/pkg/adapter/audio_tests.rs`）：
// codec 侧文件里**没有 transport 计数器**，`calls()==0` 在物理上写不出来。
// 判据原文要求的是「不发出畸形请求」，唯一能证明「没发出去」的证据是替身计数器，
// 故落点是 dao 侧；codec 侧的 `tts_request_requires_voice` / `_rejects_blank_voice`
// 只证明「返回 ConfigInvalid」，不足以单独代表「一个字节都没发」。
//
// 与 O2 同一纪律：`calls()==0` 是断言，不是推理（不能写「因为早退所以自然为 0」）。

/// O7：`config.voice` 缺失 → `ConfigInvalid` **且 `calls()==0`**（不发出畸形请求）
#[tokio::test]
async fn tts_missing_voice_is_config_invalid_and_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    // 注意：base_url 是合法的——本条只让 voice 一个变量缺失。
    // 若 base_url 也一起缺，错误会先被 O2 的校验拦下，就证明不了 voice 这条路径。
    let po = provider(
        ModelCapability::Tts,
        Some("https://tts.example.invalid"),
        r#"{}"#,
    );
    let gateway = TtsDaoImpl::new(po, fake.clone());

    let error = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect_err("voice 缺失必须报错");
    assert_eq!(
        error.code,
        ErrorCode::ConfigInvalid,
        "必须是 ConfigInvalid，实际 {error:?}"
    );
    assert_eq!(fake.calls(), 0, "voice 校验失败时不得发出任何请求");
}

/// O7：`config.voice` 为纯空白 → 同上（空白不是「有值」，与 O2 对 base_url 的口径一致）
#[tokio::test]
async fn tts_blank_voice_is_config_invalid_and_sends_nothing() {
    let fake = FakeTransport::new(vec![]);
    let po = provider(
        ModelCapability::Tts,
        Some("https://tts.example.invalid"),
        r#"{"voice":"   "}"#,
    );
    let gateway = TtsDaoImpl::new(po, fake.clone());

    let error = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect_err("空白 voice 必须报错");
    assert_eq!(
        error.code,
        ErrorCode::ConfigInvalid,
        "必须是 ConfigInvalid，实际 {error:?}"
    );
    assert_eq!(fake.calls(), 0, "voice 校验失败时不得发出任何请求");
}

// ==================== 真实端点契约（2026-12-11 实测固化） ====================
//
// 下面三组用例的期望值**不是**从代码推出来的，而是从真实端点的一次成功/失败
// 响应反推出来的。它们守的是「代码契约与真实 API 一致」，不是「代码自洽」。
// 这正是 V1~V5 判据全绿却端到端不出声的缺口所在：既有用例只断言我方报文，
// 没有一条断言我方报文与下游真实契约对得上。

/// 真实端点实测①：TTS 不带 `X-DashScope-SSE: enable` 时，下游只回
/// `output.audio.url`（OSS 预签名链接），`output.audio.data` 是空串。
/// 本模块按「整段 URL 分支不做」的既有裁定会解出 **0 块音频** —— 调用"成功"
/// 但一个字也放不出来。故流式开关必须是请求的组成部分。
#[tokio::test]
async fn tts_request_declares_sse_because_without_it_downstream_returns_no_bytes() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: tts_ok_body(),
    })]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect("必须成功");

    let requests = fake.requests();
    let request = requests.first().expect("必须记录到请求");
    let sse = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-dashscope-sse"))
        .map(|(_, value)| value.as_str());
    assert_eq!(
        sse,
        Some("enable"),
        "TTS 必须显式声明 SSE，否则下游只回 URL 不回字节，实际 headers={:?}",
        request.headers
    );
}

/// 真实端点实测②：用户填的 `base_url` 常复用同 host 的 OpenAI 兼容地址
/// （`.../compatible-mode/v1`）。语音端点是原生口径 `{host}/api/v1/services/...`，
/// 直接拼接会得到 `.../compatible-mode/v1/api/v1/services/...`，下游报
/// `InvalidParameter: url error`（TTS）／空体 400（ASR），都不指向根因。
/// 归一后两种写法等价，且**空白 base_url 仍然硬失败**（红线 3 不变）。
#[tokio::test]
async fn compat_suffix_in_base_url_is_normalized_not_double_prefixed() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: tts_ok_body(),
    })]);
    let po = provider(
        ModelCapability::Tts,
        Some("https://audio.example.invalid/compatible-mode/v1"),
        r#"{"voice":"longanhuan_v3.6"}"#,
    );
    let gateway = TtsDaoImpl::new(po, fake.clone());

    gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect("必须成功");

    let requests = fake.requests();
    let request = requests.first().expect("必须记录到请求");
    assert_eq!(
        request.url,
        format!("{}{TTS_PATH}", "https://audio.example.invalid"),
        "兼容后缀必须被剥掉，不得拼成 .../compatible-mode/v1/api/v1/..."
    );
    assert!(
        !request.url.contains("/compatible-mode/"),
        "URL 里不得残留兼容后缀，实际 {}",
        request.url
    );
}

/// 真实端点实测③：SSE 每帧由 `id:N` / `event:result` / `data:{...}` 多行组成。
/// 若把 `id:1` 当 payload 送进 JSON 解析，会报 `malformed_json` 把整条流判死。
/// 这里用真实响应形状（含 id/event/注释行）做端到端断言。
#[tokio::test]
async fn tts_decodes_real_sse_frame_shape_with_id_and_event_lines() {
    use base64::Engine as _;
    let audio = base64::engine::general_purpose::STANDARD.encode([0x49u8, 0x44, 0x33]);
    let body = format!(
        "id:1\nevent:result\n:HTTP_STATUS/200\ndata:{{\"output\":{{\"type\":\"sentence-begin\",\"audio\":{{\"data\":\"\"}}}}}}\n\
         id:2\nevent:result\ndata:{{\"output\":{{\"type\":\"sentence-synthesis\",\"audio\":{{\"data\":\"{audio}\"}}}}}}\n\
         id:3\nevent:result\ndata:{{\"output\":{{\"audio\":{{\"data\":\"\"}},\"finish_reason\":\"stop\"}}}}\n"
    )
    .into_bytes();

    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body,
    })]);
    let gateway = TtsDaoImpl::new(tts_provider(), fake.clone());

    let chunks = gateway
        .synthesize(test_ctx(), "你好")
        .await
        .expect("真实 SSE 形状必须能解码");

    // 空 data 帧不产块，只有那一帧真字节 + 终结帧
    assert_eq!(
        chunks.len(),
        2,
        "应产出 1 个音频块 + 1 个终结帧，实际 {chunks:?}"
    );
    assert_eq!(
        chunks[0].bytes,
        vec![0x49u8, 0x44, 0x33],
        "音频字节必须原样解出"
    );
    assert!(!chunks[0].last);
    assert!(chunks[1].last, "末帧必须是终结帧");
    assert!(chunks[1].bytes.is_empty(), "终结帧不载字节");
}

// ==================== 连通性探测（probe）：结论型入口 ====================
//
// 这一组守的是「域层不碰 wire」：判据（有效载荷 / 空转写）在 DAO 内翻译成结论，
// 域层拿到的是 `TtsProbe` / `AsrProbe`，不再读 `error.field["kind"]`。

fn test_ctx() -> RequestContext {
    RequestContext::new(None, None)
}

/// TTS 成功：结论里带「块数 / 字节数 / 音色 / 模型名」，域层据此措辞
#[tokio::test]
async fn probe_tts_reports_payload_facts() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: tts_ok_body(),
    })]);
    let probe = probe_tts_with(&test_ctx(), fake.clone(), &tts_provider(), "你好")
        .await
        .expect("合成成功必须给出结论");

    assert_eq!(fake.calls(), 1);
    assert_eq!(probe.chunks, 2, "1 个音频块 + 1 个终结帧");
    assert_eq!(probe.bytes, 3, "ID3 三字节");
    assert_eq!(probe.voice, "Cherry");
    assert_eq!(probe.model_name, "qwen-audio-3.0-asr-flash");
}

/// TTS「HTTP 200 但零字节」必须被判成失败，且错误指向 voice/模型版本
///
/// 这是本项目「判据全绿却不出声」的根因形态：只看状态码会把坏配置判成健康。
#[tokio::test]
async fn probe_tts_rejects_http_200_with_zero_audio_bytes() {
    let body =
        b"data:{\"output\":{\"audio\":{\"data\":\"\"},\"finish_reason\":\"stop\"}}\n".to_vec();
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body,
    })]);
    let error = probe_tts_with(&test_ctx(), fake.clone(), &tts_provider(), "你好")
        .await
        .expect_err("零字节音频必须报错");
    assert_eq!(error.code, ErrorCode::ThirdPartyError);
    let message = format!("{error:?}");
    assert!(message.contains("0 字节"), "错误必须点明零字节：{message}");
    assert!(
        message.contains("voice"),
        "错误必须指向 voice 配置：{message}"
    );
}

/// ASR 转写成功：结论是字符数（中文按字符，不按字节）
#[tokio::test]
async fn probe_asr_counts_characters() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body: asr_ok_body(),
    })]);
    let probe = probe_asr_with(&test_ctx(), fake.clone(), &asr_provider())
        .await
        .expect("转写成功必须给出结论");
    assert_eq!(probe, AsrProbe::Transcribed { chars: 6 });
}

/// ASR 空转写 = **链路可达**（不是故障）：静音样本的正常结果
///
/// 与 `Err` 的区别正是「配置对不对」——这条断言替代了原先域层读 `kind` 的写法。
#[tokio::test]
async fn probe_asr_treats_empty_transcript_as_reachable() {
    let body = b"{\"output\":{\"text\":\"\"}}".to_vec();
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 200,
        body,
    })]);
    let probe = probe_asr_with(&test_ctx(), fake.clone(), &asr_provider())
        .await
        .expect("空转写不是错误");
    assert_eq!(probe, AsrProbe::ReachableButEmpty);
}

/// 鉴权失败仍然报错：不能把「所有失败」都当成可达
#[tokio::test]
async fn probe_asr_propagates_auth_failures() {
    let fake = FakeTransport::new(vec![FakeOutcome::Respond(AudioHttpResponse {
        status: 401,
        body: b"{\"code\":\"InvalidApiKey\"}".to_vec(),
    })]);
    let error = probe_asr_with(&test_ctx(), fake.clone(), &asr_provider())
        .await
        .expect_err("401 必须上抛");
    assert_eq!(error.code, ErrorCode::ThirdPartyError);
}
