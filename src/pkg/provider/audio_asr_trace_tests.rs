//! ASR 入站留痕 + 拦截边界的单测（判据 B9）
//!
//! # 本文件要钉死的三件事（顺序即重要性）
//!
//! 1. **四个留痕字段一个不许少**：`model` / 声明 `format` / 内容字节数 / 前 16 字节 hex 魔数。
//!    这条日志不是调试便利，是「声明与真实字节长期不一致」这笔债的**唯一发现路径**
//!    ——厂商哪天改成校验声明，只有它能让人一眼看出「我们声明 wav、字节其实不是」。
//! 2. **拦截边界跟直觉相反**：只拦「内容字节为 0」，**绝不拦 mime / 容器类型**。
//!    2026-12-11 单变量探针已证下游按字节魔数嗅探（mp3 与 WebM/Opus 在同一份
//!    `format="wav"` 声明下都被正确转写）⇒ 拦声明值会拦下刚被证明能直通的合法 WebM。
//!    本文件里 `non_wav_bytes_are_not_rejected` 就是这条的守卫。
//! 3. **留痕不改变下发报文**：日志是旁路，报文形状由 codec 单测守（`adapter::audio_tests`）。
//!
//! # 为什么单独一个测试文件、且用 `#[test]` + 手搓 runtime
//!
//! 捕获 `tracing` 只能靠 **thread-local** subscriber（`tracing::subscriber::with_default`）；
//! `#[tokio::test]` 的 future 由测试框架驱动，日志不一定落在断言所在本线程。
//! 所以照仓内既有配方（`runtime/cerebellum_log_tests.rs`）：普通 `#[test]` 里
//! `block_on` 一个 `current_thread` runtime，全程不碰 `set_global_default` ⇒
//! 其它测试文件在别的线程照走进程全局缺省，互不污染。
//!
//! 被测路径 `transcribe` 内部**无 `tokio::spawn`**（`send_with_timeout` 是直接 await），
//! future 全程在本线程 poll，日志必然落在捕获器里。

use super::*;
use crate::models::model_provider::ModelProviderPo;
use async_trait::async_trait;
use common::enums::agent::ModelProviderStatus;
use common::enums::provider::{ModelCapability, ProviderType};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ==================== 捕获器（照抄 cerebellum_log_tests 的配方） ====================

/// 把 `tracing` 输出收进内存缓冲
#[derive(Clone, Default)]
struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl CaptureWriter {
    fn text(&self) -> String {
        let buf = self.0.lock().expect("capture lock");
        String::from_utf8_lossy(buf.as_slice()).into_owned()
    }

    /// 只取含目标关键字的行——不断日志总数（并行/顺序变化会让总数抖动）
    fn lines_with(&self, needle: &str) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| line.contains(needle))
            .map(|line| line.to_string())
            .collect()
    }
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_subscriber(writer: CaptureWriter) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish()
}

/// 手搓 `current_thread` runtime：`#[tokio::test]` 内不能 block_on
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime")
        .block_on(fut)
}

/// 断言失败时打印的诊断片段（不把整个缓冲塞进 panic message）
fn head(text: &str) -> String {
    match text.char_indices().nth(1500) {
        Some((idx, _)) => format!("{}…", &text[..idx]),
        None => text.to_string(),
    }
}

// ==================== 替身 ====================

/// 只计数、返回一段固定 ASR 响应的替身（本文件不测解码，只测「发没发」）
#[derive(Debug)]
struct CountingTransport {
    calls: AtomicUsize,
    bodies: Mutex<Vec<AudioHttpRequest>>,
}

impl CountingTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            bodies: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<AudioHttpRequest> {
        self.bodies.lock().expect("bodies 锁未中毒").clone()
    }
}

#[async_trait]
impl AudioTransport for CountingTransport {
    async fn send(&self, req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.bodies.lock().expect("bodies 锁未中毒").push(req);
        Ok(AudioHttpResponse {
            status: 200,
            body: br#"{"output":{"text":"ok","sentence":{"text":"ok"}}}"#.to_vec(),
        })
    }
}

fn asr_provider() -> ModelProviderPo {
    let mut po = ModelProviderPo::new(
        "test-asr-trace".to_string(),
        ProviderType::Qwen,
        ModelCapability::Asr,
        "qwen-audio-3.0-asr-flash".to_string(),
        "sk-test-key".to_string(),
        Some("https://asr.example.invalid".to_string()),
        None,
        "tester".to_string(),
    );
    po.config = r#"{"timeout_ms":2000}"#.to_string();
    po.status = ModelProviderStatus::Normal;
    po
}

/// 固定响应替身：让状态码与响应体由用例指定（`CountingTransport` 恒回 200 成功体）
#[derive(Debug)]
struct FixedResponseTransport {
    status: u16,
    body: Vec<u8>,
}

impl FixedResponseTransport {
    fn new(status: u16, body: Vec<u8>) -> Arc<Self> {
        Arc::new(Self { status, body })
    }
}

#[async_trait]
impl AudioTransport for FixedResponseTransport {
    async fn send(&self, _req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        Ok(AudioHttpResponse {
            status: self.status,
            body: self.body.clone(),
        })
    }
}

/// WebM/Opus 的 EBML 魔数 + 填充（**不是** wav）
fn webm_opus_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![
        0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01, 0x42, 0xf7, 0x81, 0x01, 0x42, 0xf2,
        0x81,
    ];
    while bytes.len() < len {
        bytes.push(0x7a);
    }
    bytes
}

// ==================== 400 空体：可诊断性（不是「没有线索」） ====================

/// 下游回 **2 字节 `{}`** 时，错误必须自带归因材料，而不是只留一个状态码
///
/// # 这条用例守的是什么
///
/// 2026-12-11 实测：ASR 缺 `parameters.format` 与「内容不是可识别语音」返回的是
/// **同一个** 400 空体。若出站侧只把 `status` 交出去，排障时「下游 400」与
/// 「下游 400 且毫无线索」在错误体上同形——这正是待办 4 要闭合的那一格。
///
/// 三条断言缺一不可：
/// 1. `body_state == "empty"` —— 把「读到了但是空的」变成一条可判断的事实，
///    与「诊断没做」区分开；
/// 2. `request_summary` 带上声明 format 与真实字节魔数 —— 空体场景下这是**唯一**
///    能二分「声明≠字节（我们自己的债）」与「内容不可识别（素材问题）」的材料；
/// 3. 错误消息里点明「响应体为空」—— 调用方在日志里看到的不能只是一句 `HTTP 400`。
#[test]
fn asr_empty_error_body_is_diagnosable() {
    let audio = webm_opus_bytes(64);
    let error = block_on(async {
        // 空体替身：status 400，body 是 2 字节 `{}`（与真实观测逐字节同形）
        let fake = FixedResponseTransport::new(400, b"{}".to_vec());
        let provider = asr_provider();
        transcribe(fake.as_ref(), &provider, &audio)
            .await
            .expect_err("400 必须返回 Err")
    });

    let field = error.field.as_ref().expect("错误必须带 field");

    assert_eq!(
        field.get("status").and_then(Value::as_u64),
        Some(400),
        "状态码必须原样带出，实际 {error:?}"
    );
    assert_eq!(
        field.get("body_state").and_then(Value::as_str),
        Some("empty"),
        "2 字节 `{{}}` 必须被判成 empty 而不是 present，实际 {error:?}"
    );

    let summary = field
        .get("request_summary")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // 声明值与被测音频的真实魔数都要在里面：任缺一个就二分不了
    assert!(
        summary.contains("declared_format=webm"),
        "request_summary 必须带声明 format（这些字节是 EBML 头 ⇒ webm），实际 {summary:?}"
    );
    assert!(
        summary.contains("magic16=1a45dfa39f4286810142f7810142f281"),
        "request_summary 必须带真实字节魔数（WebM/Opus EBML 头），实际 {summary:?}"
    );
    assert!(
        summary.contains("bytes=64"),
        "request_summary 必须带字节数，实际 {summary:?}"
    );

    assert!(
        error.msg.contains("响应体为空"),
        "空体必须自己说出来，实际消息 {:?}",
        error.msg
    );
}

/// 有诊断体的失败，`body_state` 必须是 `present`（防止上一条被「恒 empty」蒙对）
///
/// 与上一条组成对照组：只测空体的话，一个把所有响应都标成 `empty` 的实现也能全绿。
#[test]
fn non_empty_error_body_is_marked_present() {
    let audio = webm_opus_bytes(64);
    let error = block_on(async {
        let fake = FixedResponseTransport::new(
            411,
            br#"{"code":"InvalidParameter","message":"voice not supported"}"#.to_vec(),
        );
        let provider = asr_provider();
        transcribe(fake.as_ref(), &provider, &audio)
            .await
            .expect_err("411 必须返回 Err")
    });

    let field = error.field.as_ref().expect("错误必须带 field");
    assert_eq!(
        field.get("body_state").and_then(Value::as_str),
        Some("present"),
        "有正文时必须判成 present，实际 {error:?}"
    );
    assert!(
        field
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains("voice not supported"),
        "诊断体必须被带出来，实际 {error:?}"
    );
    assert!(
        !error.msg.contains("响应体为空"),
        "有正文时不得误报空体，实际消息 {:?}",
        error.msg
    );
}

// ==================== B9.2 · 四字段留痕（路线①：单测捕获 tracing） ====================

/// 构造上行报文时，**四个字段一个不许少**：`model` / 声明 `format` / 字节数 / 前 16 字节 hex 魔数
///
/// 断言方式：先证明捕获器本身有效（同一路径下其它日志也可能落进来），再逐字段断言。
/// 四个字段全部来自**业务输入派生值**，不是常量抄写：
/// - `model` 取自 provider（换 provider 就该变）
/// - `declared_format` 取自常量（与报文里 `parameters.format` 同源）
/// - `bytes` 是实测长度（换音频就该变）
/// - `magic16` 是实测前 16 字节的 hex（换容器就该变）
///
/// 只断「有日志」是不够的——日志里字段写错（例如 magic16 打成 base64）也会绿。
/// 所以这里对 `magic16` 断的是**完整 32 位 hex 串**，对 `bytes` 断的是精确数值。
#[test]
fn asr_request_traces_model_format_bytes_and_magic16() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());

    let audio = webm_opus_bytes(100);
    let expected_magic: String = audio.iter().take(16).map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        expected_magic, "1a45dfa39f4286810142f7810142f281",
        "测试自身的期望值必须与 EBML 头逐字节相符"
    );

    let (calls, request) = tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let fake = CountingTransport::new();
            let provider = asr_provider();
            let _ = transcribe(fake.as_ref(), &provider, &audio).await;
            (fake.calls(), fake.requests().into_iter().next())
        })
    });

    assert_eq!(calls, 1, "合法非空字节必须真的发出去（留痕不得变成拦截）");

    // 留痕是旁路：报文形状不受它影响，`parameters.format` 仍与常量同源
    let request = request.expect("必须真的发出一个请求");
    let AudioHttpBody::Json(body) = &request.body else {
        panic!("ASR 请求必须是 JSON body，实际 {:?}", request.body);
    };
    assert_eq!(
        body.pointer("/parameters/format").and_then(Value::as_str),
        Some("webm"),
        "报文里的 format 必须是这些字节（EBML 头）的容器判定结果，而不是某个常量"
    );
    assert!(
        request.url.ends_with(ASR_PATH),
        "ASR 必须打到自己的端点，实际 {}",
        request.url
    );

    let hits = writer.lines_with("asr_request");
    assert_eq!(
        hits.len(),
        1,
        "留痕必须恰打一次，实际捕获：\n{}",
        head(&writer.text())
    );
    let line = &hits[0];

    // 四个字段逐一断言（缺任何一个，下一个人就少一条二分线索）
    assert!(
        line.contains("model=qwen-audio-3.0-asr-flash"),
        "缺 model（或取错来源）：{line}"
    );
    assert!(
        line.contains("declared_format=webm"),
        "缺声明 format（这些字节是 EBML 头 ⇒ webm）：{line}"
    );
    assert!(
        line.contains("bytes=100"),
        "缺内容字节数（或数值不对）：{line}"
    );
    assert!(
        line.contains(&format!("magic16={expected_magic}")),
        "缺前 16 字节 hex 魔数（或格式不对，应为小写 hex）：{line}"
    );
}

/// 留痕的字段**随输入变**——不是把常量打了一遍
///
/// 反证：若实现把 `bytes` / `magic16` 写死（或打成常量），下面两次调用的输出会相同。
/// 这条与上一条互补：上一条断「字段齐备」，这一条断「字段确实来自观测」。
#[test]
fn asr_trace_fields_follow_the_actual_input() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());

    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let provider = asr_provider();
            let fake_a = CountingTransport::new();
            let _ = transcribe(fake_a.as_ref(), &provider, &webm_opus_bytes(37)).await;
            let fake_b = CountingTransport::new();
            let _ = transcribe(fake_b.as_ref(), &provider, b"RIFF____WAVEfmt ").await;
        })
    });

    let hits = writer.lines_with("asr_request");
    assert_eq!(hits.len(), 2, "两次调用两条留痕：{}", head(&writer.text()));
    assert!(
        hits[0].contains("bytes=37") && hits[0].contains("magic16=1a45dfa3"),
        "第一次应是 WebM/Opus 的 37 字节：{}",
        hits[0]
    );
    assert!(
        hits[1].contains("bytes=16") && hits[1].contains("magic16=52494646"),
        "第二次应是 RIFF 头的 16 字节（`52 49 46 46`）：{}",
        hits[1]
    );
    // 声明一侧**必须跟着字节变**：C2 之前声明恒 wav（那笔债），现在两次容器不同、
    // 声明也必须不同。这条是判据的正向升级，不是放松——若实现退回「声明恒 wav」，
    // 下面第 2 条立刻红。
    assert!(
        hits[0].contains("declared_format=webm"),
        "第一次是 EBML 头，声明必须是 webm：{}",
        hits[0]
    );
    assert!(
        hits[1].contains("declared_format=wav"),
        "第二次是 RIFF/WAVE 头，声明必须是 wav：{}",
        hits[1]
    );
    assert!(
        !hits[0].contains("declared_format=wav") && !hits[1].contains("declared_format=webm"),
        "两次声明不得互换或退化成同一个值（那就是「声明与字节脱钩」）：\n{}\n{}",
        hits[0],
        hits[1]
    );
}

// ==================== B9.3 · 拦截边界（只拦空字节） ====================

/// **空音频就地拒绝**：一个请求都不发（空音频不该浪费一次往返，也不该让下游回无法归因的 400）
#[tokio::test]
async fn empty_audio_is_rejected_before_transport() {
    let fake = CountingTransport::new();
    let provider = asr_provider();

    let result = transcribe(fake.as_ref(), &provider, &[]).await;
    let error = result.expect_err("空音频必须失败");
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    let kind = error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(Value::as_str);
    assert_eq!(kind, Some("empty_audio"), "判别值必须是可断言的 kind");
    assert_eq!(fake.calls(), 0, "空音频一个字节都不许发出去");
}

/// **非 wav 字节不许被拦**——这是与直觉相反的那一条，也是本文件最重要的守卫
///
/// WebM/Opus（EBML 头）与 mp3（ID3v2 头）在 2026-12-11 的探针里都被下游正确转写，
/// 且本侧声明恒为 `audio/wav`。若哪天有人「顺手加个 mime 校验」或「按魔数白名单拦」，
/// 合法字节会被拦在这里 —— 这条用例会立刻变红。
///
/// 判据不是「哪侧更严格更好」，而是**谁有观测权**：采集侧手里就有字节、能在错误发生前
/// 发现不一致；本侧拿到字节时偏差已成既定事实，拦截没有增益，只有误杀风险。
#[tokio::test]
async fn non_wav_bytes_are_not_rejected() {
    let provider = asr_provider();

    for (scene, bytes) in [
        ("WebM/Opus（EBML）", webm_opus_bytes(64)),
        ("mp3（ID3v2）", {
            let mut v = vec![0x49, 0x44, 0x33, 0x03, 0x00, 0x00, 0x00, 0x00];
            v.extend_from_slice(&[0xff, 0xf3, 0xe4, 0xc4]);
            v.resize(64, 0x5a);
            v
        }),
        ("OggS", {
            let mut v = vec![0x4f, 0x67, 0x67, 0x53, 0x00, 0x02];
            v.resize(32, 0x11);
            v
        }),
        ("完全不可识别（全 0xAB）", vec![0xAB; 48]),
    ] {
        let fake = CountingTransport::new();
        let result = transcribe(fake.as_ref(), &provider, &bytes).await;
        assert!(
            result.is_ok(),
            "{scene}：非 wav 字节不得被本侧拦下（下游按魔数嗅探，拦声明值会误杀合法容器）"
        );
        assert_eq!(fake.calls(), 1, "{scene}：必须真的发出去一次");
    }
}

/// 拦截与留痕是**两件分开的事**：空音频被拒时，留痕日志不该出现在「请求已构造」的语境里
///
/// 这条防的是「把拦截写在留痕之后」——那样日志会说「发了一个 0 字节请求」，
/// 与事实（一个都没发）相反，排查时会把方向带偏。
#[test]
fn rejected_empty_audio_leaves_no_request_trace() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());

    let calls = tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let fake = CountingTransport::new();
            let provider = asr_provider();
            let _ = transcribe(fake.as_ref(), &provider, &[]).await;
            fake.calls()
        })
    });

    assert_eq!(calls, 0, "空音频不得发出请求");
    assert!(
        writer.lines_with("asr_request").is_empty(),
        "被拒绝的请求不得打出「上行报文」留痕，否则日志与事实相反：\n{}",
        head(&writer.text())
    );
}

// ==================== 辅助：前 16 字节 hex ====================

/// 记录本文件对 `magic16_hex` 的直接期望（它是本文件的断言基准，故单独一条）
#[test]
fn magic16_hex_takes_at_most_16_bytes_lowercase() {
    assert_eq!(magic16_hex(&[]), "", "空输入返回空串");
    assert_eq!(
        magic16_hex(&[0x00, 0x0F, 0xFF]),
        "000fff",
        "不足 16 字节时取全部，小写、两位一字节、无分隔"
    );
    let long: Vec<u8> = (0u8..32).collect();
    assert_eq!(
        magic16_hex(&long),
        "000102030405060708090a0b0c0d0e0f",
        "超过 16 字节只取前 16，不得截断成半字节"
    );
}
