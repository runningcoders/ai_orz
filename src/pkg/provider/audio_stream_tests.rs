//! TTS 流式下行的单测（判据 B1 / B2 / B3 / B4）
//!
//! # 这些用例守的是哪几件「聚合路径证明不了」的事
//!
//! 1. **空闲超时 ≠ 整条流超时**：`send_with_timeout` 包住整次调用，拿去包流就会变成
//!    「整条语音必须在预算内合成完」。本文件里 `slow_but_steady_stream_is_not_idle_timeout`
//!    是一条**总耗时远超预算**却必须成功的用例——它是「实现没有退化成总超时」的唯一证据。
//! 2. **块数与字节数是可观测判据**：8 块 / 52411 字节来自真端点一次实打（见任务书），
//!    断言它而不是「HTTP 200」。
//! 3. **尾部残帧必须作为流的错误项**：流结束时留半行等于音频被截断，不许静默。
//!
//! # 替身为什么不复用 DAO 侧那个 `FakeTransport`
//!
//! DAO 侧替身只实现 `send`（聚合），它走流式靠的是 trait 的默认实现——**只有当块边界
//! 恰好等于「整段响应」时才成立**。真实 `bytes_stream()` 的块边界是任意的，所以这里
//! 另建一个能控制「分几段、每段间隔多久、以及是否永久卡住」的替身。

use super::*;
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::provider::audio_transport::{AudioHttpStream, is_timeout_error};
use async_trait::async_trait;
use base64::Engine as _;
use common::enums::agent::ModelProviderStatus;
use common::enums::provider::{ModelCapability, ProviderType};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ==================== 测试装置 ====================

/// 一个字节段的「到达形态」
#[derive(Debug, Clone)]
enum Segment {
    /// 等待给定延时后交出这些字节
    Bytes(Duration, Vec<u8>),
    /// 等待给定延时后**永不就绪**（模拟下游卡住 / 连接挂着不吐数据）
    Hang(Duration),
}

/// 按预置段序列产出字节流；`Hang` 之后的段不会到达
fn segment_stream(segments: Vec<Segment>) -> AudioByteStream {
    Box::pin(futures_util::stream::unfold(
        std::collections::VecDeque::from(segments),
        |mut queue| async move {
            match queue.pop_front()? {
                Segment::Bytes(delay, bytes) => {
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    Some((Ok(bytes), queue))
                }
                Segment::Hang(delay) => {
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    std::future::pending::<()>().await;
                    // 上一行永不就绪；下面的 `None` 只为让类型推断闭合
                    #[allow(unreachable_code)]
                    None
                }
            }
        },
    ))
}

/// 流式替身：预置状态码 + 预置字节流，并记录发出去几次、请求长什么样
struct FakeStreamTransport {
    status: u16,
    body: Mutex<Option<AudioByteStream>>,
    hold_headers: bool,
    calls: AtomicUsize,
    requests: Mutex<Vec<AudioHttpRequest>>,
}

impl std::fmt::Debug for FakeStreamTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeStreamTransport")
            .field("status", &self.status)
            .field("calls", &self.calls())
            .finish()
    }
}

impl FakeStreamTransport {
    fn new(status: u16, segments: Vec<Segment>) -> Arc<Self> {
        Arc::new(Self {
            status,
            body: Mutex::new(Some(segment_stream(segments))),
            hold_headers: false,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }

    /// 永不返回响应头（用于证明「等响应头」也有预算守卫）
    fn hanging_headers() -> Arc<Self> {
        Arc::new(Self {
            status: 200,
            body: Mutex::new(None),
            hold_headers: true,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<AudioHttpRequest> {
        self.requests.lock().expect("requests 锁未中毒").clone()
    }
}

#[async_trait]
impl AudioTransport for FakeStreamTransport {
    async fn send(&self, _req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        // 本替身只用来打流式路径；聚合入口被调到说明用例写错了，直接判失败。
        panic!("FakeStreamTransport 不应被聚合路径调用");
    }

    async fn send_stream(&self, req: AudioHttpRequest) -> Result<AudioHttpStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().expect("requests 锁未中毒").push(req);
        if self.hold_headers {
            std::future::pending::<()>().await;
        }
        let body = self
            .body
            .lock()
            .expect("body 锁未中毒")
            .take()
            .expect("每个替身只允许被消费一次");
        Ok(AudioHttpStream {
            status: self.status,
            body,
        })
    }
}

/// 只实现 `send` 的替身：证明 trait 默认 `send_stream` 把聚合响应当「一块」交出
#[derive(Debug)]
struct AggregationOnlyTransport {
    response: AudioHttpResponse,
    calls: AtomicUsize,
}

impl AggregationOnlyTransport {
    fn new(status: u16, body: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            response: AudioHttpResponse { status, body },
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl AudioTransport for AggregationOnlyTransport {
    async fn send(&self, _req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.response.clone())
    }
}

/// TTS provider（voice 必填，取本轮实测可用的音色）
fn tts_provider(idle_ms: u64) -> ModelProviderPo {
    let mut po = ModelProviderPo::new(
        "test-audio-stream".to_string(),
        ProviderType::Qwen,
        ModelCapability::Tts,
        "qwen-audio-3.0-tts-plus".to_string(),
        "sk-test-key".to_string(),
        Some("https://tts.example.invalid".to_string()),
        None,
        "tester".to_string(),
    );
    po.config = format!(r#"{{"voice":"longanhuan_v3.6","timeout_ms":{idle_ms}}}"#);
    po.status = ModelProviderStatus::Normal;
    po
}

/// 读取错误的 `kind` 判别字段
fn error_kind(error: &common::error::Error) -> Option<&str> {
    error
        .field
        .as_ref()
        .and_then(|field| field.get("kind"))
        .and_then(Value::as_str)
}

/// SSE 音频帧（真实端点形态：`id` + `event` + `data` 三行）
fn sse_audio_frame(index: usize, payload: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
    format!(
        "id:{index}\nevent:result\ndata:{{\"output\":{{\"audio\":{{\"data\":\"{encoded}\"}}}}}}\n"
    )
}

/// SSE 句首帧（`audio.data` 为空串）：真实端点每句都会先发一条，**不载字节**
fn sse_sentence_begin(index: usize, words: &str) -> String {
    format!(
        "id:{index}\nevent:result\ndata:{{\"output\":{{\"audio\":{{\"data\":\"\"}},\"sentence\":{{\"words\":\"{words}\"}}}}}}\n"
    )
}

/// SSE 终结帧
fn sse_stop_frame(index: usize) -> String {
    format!("id:{index}\nevent:result\ndata:{{\"output\":{{\"finish_reason\":\"stop\"}}}}\n")
}

/// 真端点原始 SSE 报文（入仓 fixture，`include_str!` 编译期内嵌）
///
/// 来源 / 大小 / sha256 全部写在 [`crate::pkg::adapter::audio::TTS_RAW_SSE_FIXTURE`]
/// 的文档注释里——**这里不重复抄一遍数字**，否则就是第二个事实源。
const FIXTURE: &str = crate::pkg::adapter::audio::TTS_RAW_SSE_FIXTURE;
/// fixture 的 sha256（防有人改了文件而不自知）
const FIXTURE_SHA256: &str = crate::pkg::adapter::audio::TTS_RAW_SSE_FIXTURE_SHA256;

/// 把 fixture 整段当**一段**交付（一次性喂入）
fn fixture_segments_one_shot() -> Vec<Segment> {
    vec![Segment::Bytes(Duration::ZERO, FIXTURE.as_bytes().to_vec())]
}

/// 把 fixture 按**行边界**逐行交付（真实网络下的典型到达形态：
/// `bytes_stream()` 每次吐一到若干行，`data:` 与 `id:` 常常分属不同段）
fn fixture_segments_by_line() -> Vec<Segment> {
    FIXTURE
        .split_inclusive('\n')
        .map(|line| Segment::Bytes(Duration::ZERO, line.as_bytes().to_vec()))
        .collect()
}

/// **独立**从原始 SSE 文本里数出「带音频载荷的帧」——刻意不复用被测代码
///
/// 用 `decode_tts_chunk` 的输出当期望值就是自证（实现错了两边一起错，断言照样绿）。
/// 这里走另一条路径：按 `\n` 切行 → 只取 `data:` 行 → `serde_json` 解析 →
/// 取 `output.audio.data` → base64 解码。与生产解码器共享的只有「协议事实」
/// （帧里就是这么放的），不共享任何实现。
///
/// 返回 `(逐块字节数, 逐块字节)`；长度为 0 的 `audio.data`（`sentence-begin` /
/// `sentence-end` 那两条）与无 `audio` 键的帧（`finish_reason=stop`）都不算音频块。
fn independent_audio_frames(raw: &str) -> (Vec<usize>, Vec<Vec<u8>>) {
    let mut sizes = Vec::new();
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    for line in raw.split('\n') {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        let encoded = value
            .pointer("/output/audio/data")
            .and_then(Value::as_str)
            .unwrap_or("");
        if encoded.trim().is_empty() {
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .expect("fixture 里的 audio.data 必须是合法 base64");
        sizes.push(bytes.len());
        blocks.push(bytes);
    }
    (sizes, blocks)
}

/// 从块流里收齐全部元素；任何 `Err` 项都判失败（本文件的正常路径用例不该有错误项）
async fn collect_ok(mut stream: AudioChunkStream, scene: &str) -> Vec<AudioChunk> {
    let mut chunks: Vec<AudioChunk> = Vec::new();
    while let Some(item) = stream.next().await {
        chunks.push(item.unwrap_or_else(|e| panic!("{scene}：不得出现流内错误：{e:?}")));
    }
    chunks
}

// ==================== B3 · 可观测判据（块数 / 字节数 / seq / last） ====================

// ==================== B3 · 可观测判据（fixture 驱动） ====================

/// fixture 自校验：入仓文件的内容 sha256 必须等于文档注释里登记的值
///
/// 这条不是「测夹具」，是**测夹具没被悄悄改过**。AC-B3 的 8 块 / 52,411 两个数字
/// 的全部可信度都建立在「这是下游真实发来的那份报文」上；一旦有人为了让测试变绿
/// 而改 fixture，块数字段会一起骗人。sha256 是这条链的锚。
#[test]
fn fixture_content_matches_registered_sha256() {
    let actual = sha256::digest(FIXTURE.as_bytes());
    assert_eq!(
        actual, FIXTURE_SHA256,
        "入仓 fixture 已被改动（内容 sha256 不符）。若确为有意更新，必须同步改 \
         TTS_RAW_SSE_FIXTURE 的文档注释与 sha256 常量，并说明新报文的抓取条件"
    );
    assert_eq!(
        FIXTURE.len(),
        73_656,
        "fixture 字节数必须等于抓取时的 73,656 B"
    );
}

/// B3 主判据（**fixture 驱动，不含任何手打基线数字**）：
/// 喂真实报文 → 8 块音频 + 1 个终结帧，总字节 = 各块之和，`seq` 从 0 严格递增无跳号，
/// 末帧 `last == true` 且无载荷；**逐块字节与一次独立重解的结果相等**。
///
/// # 断言口径为什么这么写（2026-12-12 修订）
///
/// 原文写的是「块数 == 8、总字节 == 52411」。那组数只对
/// 「我先去把那份文档翻出来，稍等一下。」**这一条文本**成立——块数随文本长度变。
/// 把常数写进断言，测的是我手打的字，不是下游行为。现在的口径是：
///
/// - 「8 块」来自**这份报文自己**：先独立数一遍 `data:` 帧里 `output.audio.data`
///   非空的有几条，再断言下游产出的块数等于它（**自洽**，不是对常数）;
/// - 「总字节」同理：等于逐块 `bytes.len()` 之和（恒等式），并与独立 base64 重解的
///   结果逐块比对（**闭环**）。
///
/// 真正的「8」这个常数只出现在 `assert_eq!(audio_blocks.len(), 8)` 这一条里，
/// 而它旁边紧跟着一条「独立数出来的也必须是 8」——两者是不同的测量路径。
#[tokio::test]
async fn fixture_stream_yields_one_block_per_real_audio_frame() {
    // ① 独立数一遍：这份报文里到底有几个「带音频载荷的 data 帧」、每帧多少字节。
    //    刻意不复用被测代码（decode_tts_chunk）：用它的输出当期望值就是自证。
    let (expected_sizes, expected_blocks) = independent_audio_frames(FIXTURE);
    assert_eq!(
        expected_sizes,
        vec![7291, 8160, 7680, 15840, 8160, 2880, 960, 1440],
        "独立解析 fixture 得到的逐块字节数（若这条红了，是 fixture 变了，不是实现变了）"
    );

    let fake = FakeStreamTransport::new(200, fixture_segments_by_line());
    let provider = tts_provider(2_000);

    let stream = synthesize_stream(
        fake.as_ref(),
        &provider,
        "我先去把那份文档翻出来，稍等一下。",
        None,
    )
    .await
    .expect("流式入口必须成功（status=200）");
    let chunks = collect_ok(stream, "fixture 逐行喂入").await;

    // ② 块数 == 独立数出来的音频帧数（这份报文是 8）
    let audio_blocks: Vec<AudioChunk> = chunks.iter().filter(|c| !c.last).cloned().collect();
    let terminators: Vec<AudioChunk> = chunks.iter().filter(|c| c.last).cloned().collect();
    assert_eq!(
        audio_blocks.len(),
        expected_sizes.len(),
        "音频块数必须等于报文里带载荷的帧数（独立数得 {}）",
        expected_sizes.len()
    );
    assert_eq!(
        audio_blocks.len(),
        8,
        "这份 fixture 的音频帧数就是 8（是报文的性质，不是断言口径）"
    );

    // ③ 终结帧恰好一个、在最后、不载字节
    assert_eq!(terminators.len(), 1, "终结帧只允许出现一次");
    assert!(chunks.last().expect("非空").last, "终结帧必须在最后");
    assert!(terminators[0].bytes.is_empty(), "终结帧不得携带音频字节");

    // ④ 逐块载荷：与独立 base64 重解的结果逐字节相等（闭环，不是只看长度）
    for (index, (chunk, expected)) in audio_blocks.iter().zip(expected_blocks.iter()).enumerate() {
        assert_eq!(
            &chunk.bytes, expected,
            "第 {index} 块载荷必须与 fixture 独立重解的结果逐字节相等"
        );
    }

    // ⑤ 总字节 = 各块之和（恒等式），且等于独立重解之和
    let total: usize = audio_blocks.iter().map(|c| c.bytes.len()).sum();
    let expected_total: usize = expected_blocks.iter().map(Vec::len).sum();
    assert_eq!(total, expected_total, "总字节必须等于独立重解之和");
    assert_eq!(total, 52_411, "这份 fixture 的载音频字节总量就是 52,411");

    // ⑥ seq 由流式路径统一赋值：0..=8（8 块 + 1 终结帧），严格递增无跳号
    assert_eq!(
        chunks.iter().map(|c| c.seq).collect::<Vec<u32>>(),
        (0..=8u32).collect::<Vec<u32>>(),
        "seq 必须从 0 起严格递增无跳号"
    );

    // ⑦ 报文侧：SSE 开关必须在（无它下游只回 URL、audio.data 为空）
    let requests = fake.requests();
    assert_eq!(requests.len(), 1, "一次合成只发一个请求");
    assert_eq!(
        requests[0].url,
        "https://tts.example.invalid/api/v1/services/audio/tts/SpeechSynthesizer"
    );
    assert!(
        requests[0]
            .headers
            .iter()
            .any(|(name, value)| name == "X-DashScope-SSE" && value == "enable"),
        "流式必须带 X-DashScope-SSE: enable，实际 {:?}",
        requests[0].headers
    );
}

/// 同一份 fixture：**整段一次喂** vs **逐行喂**，产出逐块相等（含 `seq` 与 `last`）
///
/// 这条把「任意切分不改变结果」从 codec 层（AC-B5 的逐字节/随机切分）抬到
/// **生产路径**（`synthesize_stream` → `decode_tts_stream` → `decode_tts_chunk`）。
/// 真实 `bytes_stream()` 的块边界就是「有时一行、有时半行、有时几行」，不是整段。
#[tokio::test]
async fn fixture_line_split_matches_single_shot() {
    let provider = tts_provider(2_000);
    let text = "我先去把那份文档翻出来，稍等一下。";

    let whole = FakeStreamTransport::new(200, fixture_segments_one_shot());
    let expected = collect_ok(
        synthesize_stream(whole.as_ref(), &provider, text, None)
            .await
            .expect("整段喂入入口"),
        "整段喂入",
    )
    .await;

    let sliced = FakeStreamTransport::new(200, fixture_segments_by_line());
    let actual = collect_ok(
        synthesize_stream(sliced.as_ref(), &provider, text, None)
            .await
            .expect("逐行喂入入口"),
        "逐行喂入",
    )
    .await;

    assert_eq!(actual.len(), expected.len(), "切分不得改变帧数");
    for (index, (lhs, rhs)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(lhs.bytes, rhs.bytes, "第 {index} 帧载荷必须逐字节相等");
        assert_eq!(lhs.seq, rhs.seq, "第 {index} 帧 seq 必须相等");
        assert_eq!(lhs.last, rhs.last, "第 {index} 帧 last 必须相等");
    }
}

/// 同一份 fixture：**任意切分**（逐字节 / 三个固定种子的随机段长）喂入，产出逐块相等
///
/// # 与 `fixture_line_split_matches_single_shot` 的分工
///
/// 那条按**行边界**切——是真实网络最常见的形态，但不是最恶劣的。真实
/// `bytes_stream()` 可能把一个中文字符劈成两半、把 base64 串从中间断开。
/// 这条把切分粒度压到极限（一字节一段），并且额外跑三组伪随机段长，
/// 断言的全部是**生产路径**（`synthesize_stream`）的产出，不是 codec 单跑。
///
/// # 为什么不用 `rand`
///
/// 切分序列必须可复现：失败时要能报出「哪个种子、第几段」切坏的。线性同余发生器
/// 够用，种子写死。与 `random_length_splits_match_single_shot` 同源，但那条用的是
/// 3 块自造短报文，这条用的是 73,656 B 的真实报文——**分段数差两个数量级**，
/// 任何「只在少数切点上碰巧对」的实现会在这里露馅。
#[tokio::test]
async fn fixture_arbitrary_splits_match_single_shot() {
    let provider = tts_provider(2_000);
    let text = "我先去把那份文档翻出来，稍等一下。";
    let bytes = FIXTURE.as_bytes();

    // 基准：整段一次喂
    let whole = FakeStreamTransport::new(200, fixture_segments_one_shot());
    let expected = collect_ok(
        synthesize_stream(whole.as_ref(), &provider, text, None)
            .await
            .expect("整段喂入入口"),
        "整段喂入基准",
    )
    .await;
    assert!(!expected.is_empty(), "基准产出不得为空");

    // ① 逐字节：73,656 段，每段 1 字节
    let byte_segments: Vec<Segment> = bytes
        .iter()
        .map(|byte| Segment::Bytes(Duration::ZERO, vec![*byte]))
        .collect();
    assert_eq!(
        byte_segments.len(),
        bytes.len(),
        "逐字节切分的段数必须等于字节数"
    );
    let sliced = FakeStreamTransport::new(200, byte_segments);
    let actual = collect_ok(
        synthesize_stream(sliced.as_ref(), &provider, text, None)
            .await
            .expect("逐字节喂入入口"),
        "逐字节喂入",
    )
    .await;
    assert_chunks_equal(&actual, &expected, "逐字节切分");

    // ② 三组伪随机段长（1..=97 字节，覆盖各种「切在字段中间」的位置）
    for seed in [0x5DEECE66u64, 0x1234_5678u64, 0xFEED_FACEu64] {
        let mut state = seed;
        let mut offset = 0usize;
        let mut segments = Vec::new();
        while offset < bytes.len() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let len = ((state >> 33) % 97 + 1) as usize;
            let end = (offset + len).min(bytes.len());
            segments.push(Segment::Bytes(Duration::ZERO, bytes[offset..end].to_vec()));
            offset = end;
        }
        let sliced = FakeStreamTransport::new(200, segments);
        let actual = collect_ok(
            synthesize_stream(sliced.as_ref(), &provider, text, None)
                .await
                .expect("随机切分喂入入口"),
            "随机切分喂入",
        )
        .await;
        assert_chunks_equal(&actual, &expected, &format!("seed={seed:#x}"));
    }
}

/// 逐帧比对两个块流（载荷 / seq / last 三项全等）
fn assert_chunks_equal(actual: &[AudioChunk], expected: &[AudioChunk], scene: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{scene}：切分不得改变帧数（expected={} actual={}）",
        expected.len(),
        actual.len()
    );
    for (index, (lhs, rhs)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            lhs.bytes, rhs.bytes,
            "{scene}：第 {index} 帧载荷必须逐字节相等"
        );
        assert_eq!(lhs.seq, rhs.seq, "{scene}：第 {index} 帧 seq 必须相等");
        assert_eq!(lhs.last, rhs.last, "{scene}：第 {index} 帧 last 必须相等");
    }
}

/// **防魔数绑定**：合成一条 13 块的 SSE，断言 13 块 / 总字节 = 各块之和 / seq 严格递增
///
/// 它的作用**不是**验证下游行为（合成报文不来自下游），而是证明上面那条主判据
/// **不依赖 8 这个常数**：换一份块数不同的报文，同一套断言照样成立。
///
/// 13 块的字节数刻意两两不同且互不为倍数（`64 + index * 13`），
/// 每块首字节也带序号——这样「第 k 块被错配到第 j 块」会立刻在载荷断言上暴露，
/// 而不是因为两块内容恰好相同而假绿。
#[tokio::test]
async fn synthetic_13_block_sse_proves_assertion_is_not_bound_to_8() {
    const BLOCKS: usize = 13;
    let blocks: Vec<Vec<u8>> = (0..BLOCKS)
        .map(|index| {
            let size = 64 + index * 13;
            let mut block = Vec::with_capacity(size);
            // 块 0 伪装成 ID3v2 头，其余伪装成 MPEG-1 L3 帧同步头（与真实报文同形），
            // 后面每位都掺入块序号，保证 13 块两两不同。
            if index == 0 {
                block.extend_from_slice(&[0x49, 0x44, 0x33, 0x03]);
            } else {
                block.extend_from_slice(&[0xFF, 0xF3, 0xE4, 0xC4]);
            }
            while block.len() < size {
                block.push(
                    (index as u8)
                        .wrapping_mul(17)
                        .wrapping_add(block.len() as u8),
                );
            }
            block
        })
        .collect();
    let expected_total: usize = blocks.iter().map(Vec::len).sum();

    let mut frame = String::new();
    frame.push_str(":HTTP_STATUS/200\n");
    frame.push_str("id:1\nevent:result\ndata:{\"request_id\":\"req-synthetic-13\"}\n");
    frame.push_str(&sse_sentence_begin(2, "合成"));
    for (index, block) in blocks.iter().enumerate() {
        frame.push_str(&sse_audio_frame(index + 3, block));
    }
    frame.push_str(&sse_stop_frame(BLOCKS + 3));
    let segments: Vec<Segment> = frame
        .split_inclusive('\n')
        .map(|line| Segment::Bytes(Duration::ZERO, line.as_bytes().to_vec()))
        .collect();

    let fake = FakeStreamTransport::new(200, segments);
    let provider = tts_provider(2_000);
    let stream = synthesize_stream(fake.as_ref(), &provider, "合成用例", None)
        .await
        .expect("流式入口必须成功");
    let chunks = collect_ok(stream, "13 块合成报文").await;

    let audio_blocks: Vec<&AudioChunk> = chunks.iter().filter(|c| !c.last).collect();
    assert_eq!(audio_blocks.len(), BLOCKS, "块数必须等于 13，不是 8");
    assert_ne!(audio_blocks.len(), 8, "这条用例存在的意义：块数 ≠ 8");

    for (index, (chunk, expected)) in audio_blocks.iter().zip(blocks.iter()).enumerate() {
        assert_eq!(&chunk.bytes, expected, "第 {index} 块载荷必须逐字节相等");
    }

    let total: usize = audio_blocks.iter().map(|c| c.bytes.len()).sum();
    assert_eq!(total, expected_total, "总字节必须等于各块之和");

    assert_eq!(
        chunks.iter().map(|c| c.seq).collect::<Vec<u32>>(),
        (0..=(BLOCKS as u32)).collect::<Vec<u32>>(),
        "seq 必须 0..=13 严格递增无跳号"
    );
    assert!(chunks.last().expect("非空").last, "末帧必须是终结帧");
}

// ==================== B2 · 空闲超时（三态） ====================

/// B2 正向：块间空闲超过窗口 → 流内产出**超时类错误项**（可判别），且不挂死
#[tokio::test]
async fn idle_stream_returns_timeout_error_item() {
    // 块 0 立刻到，之后永久卡住；空闲预算 80ms
    let segments = vec![
        Segment::Bytes(
            Duration::ZERO,
            sse_audio_frame(1, b"first-block").into_bytes(),
        ),
        Segment::Hang(Duration::ZERO),
    ];
    let fake = FakeStreamTransport::new(200, segments);
    let provider = tts_provider(80);
    let mut stream = synthesize_stream(fake.as_ref(), &provider, "你好", None)
        .await
        .expect("首块已到达，入口必须成功");

    // 先拿到块 0（证明「卡住发生在首块之后」，不是根本没开始）
    let first = stream
        .next()
        .await
        .expect("块 0 必须产出")
        .expect("块 0 不是错误");
    assert_eq!(first.bytes, b"first-block".to_vec());
    assert_eq!(first.seq, 0);

    // 外层再兜一层：实现若缺空闲守卫，这条会 3s 后 panic 而不是永远挂着
    let item = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .expect("空闲超时必须生效：不能永远挂着等下游")
        .expect("超时必须以错误项出现，而不是静默结束");
    let error = item.expect_err("空闲超时必须返回 Err，实际拿到正常块");
    assert!(
        is_timeout_error(&error),
        "必须是超时专用可判别类（field.kind == timeout），实际 {error:?}"
    );
    assert_eq!(error_kind(&error), Some("timeout"));
    assert_eq!(
        error
            .field
            .as_ref()
            .and_then(|field| field.get("stage"))
            .and_then(Value::as_str),
        Some("stream_idle"),
        "必须能区分「块间空闲」与「等响应头」两种超时阶段"
    );

    // 错误之后流必须终止（不得再吐半条语音）
    assert!(stream.next().await.is_none(), "错误项之后流必须终止");
}

/// B2 反向（**本文件最重要的一条**）：慢但持续有块的流**不得**被判超时
///
/// 构造：空闲预算 300ms，每块间隔 100ms，共 6 块 ⇒ **总耗时约 600ms > 预算**。
/// 若把 `tokio::time::timeout` 套在整条流上（即退化回聚合语义），这条必红；
/// 只有「按块计时」才能通过。这正是 AC-B2 要求证明的那件事。
#[tokio::test]
async fn slow_but_steady_stream_is_not_idle_timeout() {
    const IDLE_MS: u64 = 300;
    const GAP: Duration = Duration::from_millis(100);
    let mut segments = Vec::new();
    for index in 0..6 {
        segments.push(Segment::Bytes(
            GAP,
            sse_audio_frame(index, &[index as u8; 16]).into_bytes(),
        ));
    }
    segments.push(Segment::Bytes(GAP, sse_stop_frame(6).into_bytes()));

    let fake = FakeStreamTransport::new(200, segments);
    let provider = tts_provider(IDLE_MS);

    let started = std::time::Instant::now();
    let mut stream = synthesize_stream(fake.as_ref(), &provider, "一段较长的语音", None)
        .await
        .expect("入口必须成功");

    let mut count = 0usize;
    let mut last_seen = false;
    while let Some(item) = stream.next().await {
        let chunk = item.expect("慢但持续的流不得被判超时");
        count += 1;
        last_seen |= chunk.last;
    }
    let elapsed = started.elapsed();

    assert_eq!(count, 7, "6 个音频块 + 1 个终结帧");
    assert!(last_seen, "必须收到终结帧");
    assert!(
        elapsed > Duration::from_millis(IDLE_MS),
        "用例自身的有效性前提：总耗时（{elapsed:?}）必须超过空闲预算（{IDLE_MS}ms），\
         否则证明不了「不是总超时」"
    );
}

/// B2 第三态：**等响应头**同样受预算约束（连接建立了但下游不回头）
#[tokio::test]
async fn awaiting_response_headers_is_bounded_by_idle_budget() {
    let fake = FakeStreamTransport::hanging_headers();
    let provider = tts_provider(80);

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        synthesize_stream(fake.as_ref(), &provider, "你好", None),
    )
    .await
    .expect("等响应头必须有预算守卫，不能永远挂着");

    // `expect_err` 要求 Ok 类型实现 Debug，而 `AudioChunkStream` 内含 `dyn Stream` 不满足，
    // 故这里只能用 `err().expect()`；clippy 的 err_expect 建议在此不可用。
    #[allow(clippy::err_expect)]
    let error = result.err().expect("拿不到响应头必须报错");
    assert!(is_timeout_error(&error), "实际 {error:?}");
    assert_eq!(
        error
            .field
            .as_ref()
            .and_then(|field| field.get("stage"))
            .and_then(Value::as_str),
        Some("await_headers"),
        "必须能与「块间空闲」区分开"
    );
    assert_eq!(fake.calls(), 1, "请求确实发出去了");
}

// ==================== B3 · 尾部残帧 / 传输中断 / 非 2xx ====================

/// 流结束时残留未完成帧 → **流内错误项**（`truncated_stream`），不是静默丢尾
#[tokio::test]
async fn truncated_tail_becomes_error_item_not_silent_drop() {
    // 一条完整音频帧 + 一条**没有换行收尾**的 JSON（连接在此被切断）
    let mut payload = String::new();
    payload.push_str(&sse_audio_frame(1, b"block-a"));
    payload.push_str("data:{\"output\":{\"audio\":{\"data\":\"aGVsbG8=\"}}");
    let fake = FakeStreamTransport::new(
        200,
        vec![Segment::Bytes(Duration::ZERO, payload.into_bytes())],
    );
    let provider = tts_provider(2_000);

    let mut stream = synthesize_stream(fake.as_ref(), &provider, "你好", None)
        .await
        .expect("入口必须成功");
    let mut items: Vec<Result<AudioChunk>> = Vec::new();
    while let Some(item) = stream.next().await {
        items.push(item);
    }

    assert_eq!(items.len(), 2, "一个正常块 + 一个错误项，实际 {items:?}");
    assert!(items[0].is_ok(), "第一项必须是正常块");
    let error = items[1]
        .as_ref()
        .expect_err("残帧必须以错误项出现，而不是静默丢弃");
    assert_eq!(
        error_kind(error),
        Some("truncated_stream"),
        "实际 {error:?}"
    );
}

/// 传输中断（流内 `Err`）→ 原样上抛，且流终止
#[tokio::test]
async fn transport_error_item_propagates_and_terminates() {
    let fake = Arc::new(BrokenStreamTransport);
    let provider = tts_provider(2_000);

    let mut stream = synthesize_stream(fake.as_ref(), &provider, "你好", None)
        .await
        .expect("状态码已确认 2xx，入口成功");
    let error = stream
        .next()
        .await
        .expect("必须产出一项")
        .expect_err("传输中断必须报错");
    assert_eq!(error_kind(&error), Some("connect"));
    assert!(stream.next().await.is_none(), "错误项之后流必须终止");
}

/// 只产出「传输错误」的替身
#[derive(Debug)]
struct BrokenStreamTransport;

#[async_trait]
impl AudioTransport for BrokenStreamTransport {
    async fn send(&self, _req: AudioHttpRequest) -> Result<AudioHttpResponse> {
        panic!("不应走聚合路径");
    }

    async fn send_stream(&self, _req: AudioHttpRequest) -> Result<AudioHttpStream> {
        Ok(AudioHttpStream {
            status: 200,
            body: Box::pin(futures_util::stream::once(async {
                Err(kind_error(
                    "connect",
                    ErrorCode::NetworkError,
                    "语音出站请求失败：连接被重置".to_string(),
                ))
            })),
        })
    }
}

/// 非 2xx：`synthesize_stream` 在**交出任何块之前**就失败，错误形状与聚合路径同构（含 status）
#[tokio::test]
async fn non_success_status_fails_before_any_block() {
    let body = b"{\"code\":\"InvalidParameter\",\"message\":\"voice not supported\"}".to_vec();
    let fake = FakeStreamTransport::new(411, vec![Segment::Bytes(Duration::ZERO, body)]);
    let provider = tts_provider(2_000);

    let result = synthesize_stream(fake.as_ref(), &provider, "你好", None).await;
    #[allow(clippy::err_expect)]
    let error = result.err().expect("411 必须在交出块之前失败");
    assert_eq!(
        error
            .field
            .as_ref()
            .and_then(|field| field.get("status"))
            .and_then(Value::as_u64),
        Some(411),
        "错误必须带 status，实际 {error:?}"
    );
    // 诊断体：非 200 的 body 往往是唯一能定位根因的东西（411 音色不匹配就走这条）
    let snippet = error
        .field
        .as_ref()
        .and_then(|field| field.get("body"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        snippet.contains("voice not supported"),
        "诊断体必须被带出来，实际 {snippet:?}"
    );
}

// ==================== B4 · 聚合入口是流式的消费者（零行为漂移） ====================

/// 聚合入口把流 collect 成 `Vec`：块数 / 字节 / `seq` 与流式路径完全一致
#[tokio::test]
async fn aggregate_synthesize_collects_the_same_stream() {
    let (expected_sizes, expected_blocks) = independent_audio_frames(FIXTURE);
    let fake = FakeStreamTransport::new(200, fixture_segments_by_line());
    let provider = tts_provider(2_000);

    let chunks = synthesize(
        fake.as_ref(),
        &provider,
        "我先去把那份文档翻出来，稍等一下。",
        None,
    )
    .await
    .expect("聚合入口必须成功");

    assert_eq!(
        chunks.len(),
        expected_sizes.len() + 1,
        "音频块数 + 1 个终结帧"
    );
    let total: usize = chunks.iter().map(|chunk| chunk.bytes.len()).sum();
    let expected_total: usize = expected_blocks.iter().map(Vec::len).sum();
    assert_eq!(total, expected_total, "聚合与流式必须是同一份字节");
    assert_eq!(
        chunks.iter().map(|chunk| chunk.seq).collect::<Vec<u32>>(),
        (0..=expected_sizes.len() as u32).collect::<Vec<u32>>(),
        "seq 由流式路径统一赋值，聚合侧不得二次重编"
    );
    assert!(chunks.last().expect("非空").last, "末帧必须是终结帧");
}

/// 聚合入口遇到流内错误 → 整次调用 `Err`（不得返回半截 `Vec`）
#[tokio::test]
async fn aggregate_synthesize_fails_on_stream_error() {
    let mut payload = String::new();
    payload.push_str(&sse_audio_frame(1, b"block-a"));
    payload.push_str("data:{\"output\":{\"audio\":{\"data\":\"aGVsbG8=\"}}");
    let fake = FakeStreamTransport::new(
        200,
        vec![Segment::Bytes(Duration::ZERO, payload.into_bytes())],
    );
    let provider = tts_provider(2_000);

    let result = synthesize(fake.as_ref(), &provider, "你好", None).await;
    #[allow(clippy::err_expect)]
    let error = result.err().expect("残帧必须让聚合入口整体失败");
    assert_eq!(error_kind(&error), Some("truncated_stream"));
}

/// 空文本：`synthesize_stream` 返回**空流**且零请求（O8 在流式路径同样成立）
#[tokio::test]
async fn empty_text_yields_empty_stream_and_sends_nothing() {
    let fake = FakeStreamTransport::new(200, vec![]);
    let provider = tts_provider(2_000);

    let mut stream = synthesize_stream(fake.as_ref(), &provider, "  \n\t ", None)
        .await
        .expect("空文本不是错误");
    assert!(stream.next().await.is_none(), "空文本必须返回空流");
    assert_eq!(fake.calls(), 0, "空文本不得发出任何请求");
}

/// voice 缺失：流式入口在**触达 transport 之前**失败（O7 在流式路径同样成立）
#[tokio::test]
async fn missing_voice_fails_before_transport() {
    let fake = FakeStreamTransport::new(200, vec![]);
    let mut provider = tts_provider(2_000);
    provider.config = r#"{"timeout_ms":2000}"#.to_string();

    let result = synthesize_stream(fake.as_ref(), &provider, "你好", None).await;
    #[allow(clippy::err_expect)]
    let error = result.err().expect("voice 缺失必须失败");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(error_kind(&error), Some("missing_voice"));
    assert_eq!(fake.calls(), 0, "校验失败时一个字节都不许发出去");
}

// ==================== B1 · 默认实现的边界（只实现 send 的替身沿流式路径可用） ====================

/// 只实现 `send` 的替身：默认 `send_stream` 把聚合响应当**一块**交出
///
/// 这条用例的作用是把「默认实现」这件事**显式化**：DAO 侧既有替身之所以在流式路径上
/// 还能用，靠的就是它。同时它也是块边界鲁棒性的下限——真实网络会切得更碎（见下一条）。
#[tokio::test]
async fn default_send_stream_wraps_aggregate_response_as_one_block() {
    let mut body = String::new();
    body.push_str(&sse_audio_frame(1, b"block-a"));
    body.push_str(&sse_audio_frame(2, b"block-b"));
    body.push_str(&sse_stop_frame(3));
    let fake = AggregationOnlyTransport::new(200, body.into_bytes());
    let provider = tts_provider(2_000);

    let mut stream = synthesize_stream(fake.as_ref(), &provider, "你好", None)
        .await
        .expect("默认实现必须可用");
    let mut chunks = Vec::new();
    while let Some(item) = stream.next().await {
        chunks.push(item.expect("不得报错"));
    }
    assert_eq!(chunks.len(), 3, "两个音频块 + 终结帧");
    assert_eq!(chunks[0].bytes, b"block-a".to_vec());
    assert_eq!(chunks[1].bytes, b"block-b".to_vec());
    assert!(chunks[2].last);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1, "只调了一次 send");
}

/// **逐字节切分**：同一份响应被切成「一个字节一段」喂入，产出与一次性喂入**逐块相等**
///
/// 这是 `bytes_stream()` 最恶劣的切分形态（真实网络不会这么碎，但任何更粗的切分
/// 都是它的特例）。若 `carry` 在流内被重建、或按 `str` 累加，这条必红。
#[tokio::test]
async fn byte_by_byte_stream_matches_single_shot() {
    let mut payload = String::new();
    payload.push_str(&sse_sentence_begin(1, "中文"));
    payload.push_str(&sse_audio_frame(2, &[0x49, 0x44, 0x33, 0x03, 0xFF]));
    payload.push_str(&sse_audio_frame(3, &[0xFF, 0xF3, 0xE4, 0xC4]));
    payload.push_str(&sse_stop_frame(4));
    let bytes = payload.into_bytes();
    let provider = tts_provider(2_000);

    // 整段一次喂入
    let whole = FakeStreamTransport::new(200, vec![Segment::Bytes(Duration::ZERO, bytes.clone())]);
    let mut whole_stream = synthesize_stream(whole.as_ref(), &provider, "你好", None)
        .await
        .expect("整段喂入");
    let mut expected: Vec<AudioChunk> = Vec::new();
    while let Some(item) = whole_stream.next().await {
        expected.push(item.expect("整段喂入不得报错"));
    }

    // 逐字节喂入（每字节一段）
    let segments: Vec<Segment> = bytes
        .iter()
        .map(|byte| Segment::Bytes(Duration::ZERO, vec![*byte]))
        .collect();
    let sliced = FakeStreamTransport::new(200, segments);
    let mut sliced_stream = synthesize_stream(sliced.as_ref(), &provider, "你好", None)
        .await
        .expect("逐字节喂入");
    let mut actual: Vec<AudioChunk> = Vec::new();
    while let Some(item) = sliced_stream.next().await {
        actual.push(item.expect("逐字节喂入不得报错（半包不是脏数据）"));
    }

    assert_eq!(
        actual.len(),
        expected.len(),
        "逐字节切分不得改变块数；expected={expected:?} actual={actual:?}"
    );
    for (index, (lhs, rhs)) in expected.iter().zip(actual.iter()).enumerate() {
        assert_eq!(lhs.bytes, rhs.bytes, "第 {index} 块载荷必须逐字节相等");
        assert_eq!(lhs.seq, rhs.seq, "第 {index} 块 seq 必须相等");
        assert_eq!(lhs.last, rhs.last, "第 {index} 块 last 必须相等");
    }
}

/// **乱序长度切分**：用固定种子的伪随机长度切段，产出仍与一次性喂入逐块相等
///
/// 不用 `rand`：切分序列必须**可复现**——失败时要能报出是第几段切坏的。
/// 这里用线性同余发生器，种子写死。
#[tokio::test]
async fn random_length_splits_match_single_shot() {
    let mut payload = String::new();
    payload.push_str(":HTTP_STATUS/200\n");
    payload.push_str(&sse_sentence_begin(1, "中文测试"));
    payload.push_str(&sse_audio_frame(2, &[0x49, 0x44, 0x33, 0x03, 0x00, 0x11]));
    payload.push_str(&sse_audio_frame(3, &[0xFF, 0xF3, 0xE4, 0xC4, 0x22]));
    payload.push_str(&sse_audio_frame(4, &[0xFF, 0xF3, 0xE4, 0xC4, 0x33, 0x44]));
    payload.push_str(&sse_stop_frame(5));
    let bytes = payload.into_bytes();
    let provider = tts_provider(2_000);

    let whole = FakeStreamTransport::new(200, vec![Segment::Bytes(Duration::ZERO, bytes.clone())]);
    let mut whole_stream = synthesize_stream(whole.as_ref(), &provider, "你好", None)
        .await
        .expect("整段喂入");
    let mut expected: Vec<AudioChunk> = Vec::new();
    while let Some(item) = whole_stream.next().await {
        expected.push(item.expect("整段喂入不得报错"));
    }

    // 三个固定种子各切一遍：1..=7 字节的伪随机段长
    for seed in [0x1234_5678u64, 0x0BAD_F00Du64, 0xFEED_C0DEu64] {
        let mut state = seed;
        let mut offset = 0usize;
        let mut segments = Vec::new();
        while offset < bytes.len() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let len = ((state >> 33) % 7 + 1) as usize;
            let end = (offset + len).min(bytes.len());
            segments.push(Segment::Bytes(Duration::ZERO, bytes[offset..end].to_vec()));
            offset = end;
        }

        let sliced = FakeStreamTransport::new(200, segments);
        let mut sliced_stream = synthesize_stream(sliced.as_ref(), &provider, "你好", None)
            .await
            .expect("随机切分喂入");
        let mut actual: Vec<AudioChunk> = Vec::new();
        while let Some(item) = sliced_stream.next().await {
            actual.push(item.expect("随机切分不得报错"));
        }

        assert_eq!(
            actual.len(),
            expected.len(),
            "seed={seed:#x} 切分不得改变块数"
        );
        for (index, (lhs, rhs)) in expected.iter().zip(actual.iter()).enumerate() {
            assert_eq!(
                lhs.bytes, rhs.bytes,
                "seed={seed:#x} 第 {index} 块载荷必须逐字节相等"
            );
            assert_eq!(
                lhs.seq, rhs.seq,
                "seed={seed:#x} 第 {index} 块 seq 必须相等"
            );
            assert_eq!(
                lhs.last, rhs.last,
                "seed={seed:#x} 第 {index} 块 last 必须相等"
            );
        }
    }
}
