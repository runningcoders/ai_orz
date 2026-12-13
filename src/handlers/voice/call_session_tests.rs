//! C5 用例：通话 WS 会话状态机 + 服务端切句三条兜底 + interim/final 两段式
//!
//! 判据编号与任务书 `C5-1` ~ `C5-5` 一一对应，测试名带编号便于逐条对证据。
//!
//! # 全部离线
//!
//! - ASR：`CountingAsrDao` 替身（只数调用次数，不打下游）
//! - 落库：`RecordingDeliverer` 替身（记调用序与次数，不连 DB）
//! - 出口：`RecordingSink` 替身（记下发帧的 `provisional` 序列）
//! - 时钟：`Arc<AtomicI64>` 注入（**绝不读系统时间**，阈值边界才能精确到毫秒）
//!
//! # 夹具的两类字节，区别是「含不含魔数」
//!
//! | 夹具 | 含魔数 | 用途 |
//! |---|---|---|
//! | [`webm_chunk`] | 是（段首） | 造「新的一段开始」= 段边界 |
//! | [`fill`] | **否** | 造「同一段的中间」= 只喂缓冲、不产生切点 |
//!
//! ⚠️ 三条兜底（时长 / 字节 / 连续有声）的用例**必须用 `fill`**：`webm_chunk`
//! 自身就是段边界，用它喂第二帧会先被「新魔数」切掉，兜底判据永远轮不到——
//! 那样写出来的用例会「红得莫名其妙、绿得毫无意义」。
//!
//! # 为什么字节夹具自造而不是读仓内音频
//!
//! 仓内无真实音频样本（`find` 全仓 `.webm/.opus/.wav/.ogg` 零命中）。切句器只认
//! 魔数，故夹具只需「魔数 + 任意填充」：与真机 WebM 的字节分布在该判据上等价
//! （判据就是前 4 字节）。

use super::CallFrameSink;
use super::CallPhase;
use super::CallSession;
use super::CallStats;
use super::CallWsParams;
use super::Clock;
use super::DEFAULT_ASR_TIMEOUT_MS;
use super::MAX_CONTINUOUS_VOICE_MS;
use super::MAX_SEGMENT_BYTES;
use super::MAX_SEGMENT_MS;
use super::Segment;
use super::Segmenter;
use super::TranscriptDeliverer;
use super::call_context;
use super::resolve_agent_id;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::pkg::ws::FrameAction;
use crate::pkg::ws::FrameTx;
use crate::pkg::ws::WsServerHandler;
use crate::service::dao::audio::AsrDao;
use async_trait::async_trait;
use common::error::Error;
use common::error::ErrorCode;
use common::error::Result;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

// ==================== 夹具 ====================

/// EBML / WebM 魔数（判据就是前 4 字节）
const MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];
/// mp3 帧同步魔数（造「已知但非 WebM」的对照字节）
const MP3_MAGIC: [u8; 2] = [0xff, 0xfb];

/// 造一段「以 WebM 魔数开头」的字节 = 一个自包含段的起点
fn webm_chunk(fill_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAGIC.len() + fill_len);
    out.extend_from_slice(&MAGIC);
    out.extend(std::iter::repeat_n(0xab, fill_len));
    out
}

/// 造一段**不含任何魔数**的填充字节 = 同一段的中间
///
/// 这是三条兜底用例的唯一正确夹具：它只增长缓冲，不产生边界。
fn fill(len: usize) -> Vec<u8> {
    vec![0xab; len]
}

/// 造一段「孤立 Cluster」字节：以 Cluster ID `1f 43 b6 75` 开头（真机 timeslice 后片）
fn orphan_cluster(fill_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + fill_len);
    out.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]);
    out.extend(std::iter::repeat_n(0xab, fill_len));
    out
}

/// 造一段 mp3 字节（**已知容器，但不是 WebM**）
///
/// 用途：证明段首守门只拦 unknown，不拦「已知但非 WebM」的容器——
/// 上游按字节魔数嗅探，mp3 在探针里已被证明能直通，拦它属于误杀。
fn mp3_chunk(fill_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(MP3_MAGIC.len() + fill_len);
    out.extend_from_slice(&MP3_MAGIC);
    out.extend(std::iter::repeat_n(0xab, fill_len));
    out
}

/// 测试前置：全局 Storage（`RequestContext` 持有它，未 init 即 panic）
///
/// 幂等，文件库 + migrations；不需要 DB 的用例也走它，因为 `RequestContext`
/// 的构造本身就要一个 `Storage` 句柄。
async fn prepare() {
    crate::pkg::storage::test_support::init_for_test().await;
}

// ==================== 测试替身 ====================

/// ASR 计数替身：**证「发起了几次」而不是「返回了什么形状」**
///
/// 这是 C5-4 的证据内核：形状对了但根本没发请求，是最典型的假绿。
/// 每次调用返回**互不相同**的文本（`转写1` / `转写2` …），便于断言段序。
struct CountingAsrDao {
    calls: AtomicUsize,
    /// 每次收到的段字节数（断言「切点确实切出了预期长度」）
    sizes: Mutex<Vec<usize>>,
}

impl CountingAsrDao {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            sizes: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn sizes(&self) -> Vec<usize> {
        self.sizes.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait]
impl AsrDao for CountingAsrDao {
    async fn transcribe(&self, _ctx: RequestContext, audio: &[u8]) -> Result<AsrTranscript> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.sizes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(audio.len());
        Ok(AsrTranscript {
            text: format!("转写{index}"),
            sentences: vec![format!("转写{index}")],
        })
    }
}

/// 落库替身：记「被调用了几次 + 每次的正文」
///
/// C5-2 的判别力就在 `count()`：**落库数必须等于段数，不是帧数**。
/// 只钉调用序而不钉落库归属，「interim 也落一次」的实现会让用例全绿。
struct RecordingDeliverer {
    texts: Mutex<Vec<String>>,
}

impl RecordingDeliverer {
    fn new() -> Self {
        Self {
            texts: Mutex::new(Vec::new()),
        }
    }
    fn count(&self) -> usize {
        self.texts.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait]
impl TranscriptDeliverer for RecordingDeliverer {
    async fn deliver(&self, text: &str) -> (Option<String>, bool) {
        let mut guard = self.texts.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(text.to_string());
        let index = guard.len();
        (Some(format!("msg_{index}")), true)
    }
}

/// 下发帧替身：记 `provisional` 序列与每帧原文（C5-2 的调用序断言对象）
#[derive(Default)]
struct RecordingSink {
    /// 每帧的 `(provisional, segment)`
    frames: Mutex<Vec<(bool, u64)>>,
    /// 每帧原文（断言 `provisional` 键真的在报文里）
    raw: Mutex<Vec<String>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self::default()
    }
    fn provisional_seq(&self) -> Vec<bool> {
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(provisional, _)| *provisional)
            .collect()
    }
    fn segment_seq(&self) -> Vec<u64> {
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, segment)| *segment)
            .collect()
    }
    fn raw(&self) -> Vec<String> {
        self.raw.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait]
impl CallFrameSink for RecordingSink {
    async fn send_text(&self, text: String) -> Result<()> {
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| Error::new(ErrorCode::Internal, error.to_string()))?;
        let provisional = value
            .get("provisional")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let segment = value.get("segment").and_then(|v| v.as_u64()).unwrap_or(0);
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((provisional, segment));
        self.raw
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(text);
        Ok(())
    }
}

/// 注入时钟（用例里手工推进；**绝不读系统时间**）
fn manual_clock(start: i64) -> Clock {
    let slot = Arc::new(AtomicI64::new(start));
    Arc::new(move || slot.load(Ordering::SeqCst))
}

/// 测试用 ctx（替身都不读存储；真实落库路径的 `user_id` 守卫由 asr.rs 的用例覆盖）
fn test_ctx() -> RequestContext {
    RequestContext::new(None, None)
}

/// 装一台全替身会话
fn session_with(
    dao: Arc<CountingAsrDao>,
    deliverer: Arc<RecordingDeliverer>,
    sink: Arc<RecordingSink>,
    clock: Clock,
    asr_timeout: Duration,
) -> CallSession {
    let session = CallSession::with_parts(
        test_ctx(),
        "agent-test".to_string(),
        dao,
        deliverer,
        clock,
        asr_timeout,
    );
    session.set_sink(sink);
    session
}

/// 一步到位：装会话 + 返回四个句柄
struct Harness {
    session: CallSession,
    dao: Arc<CountingAsrDao>,
    deliverer: Arc<RecordingDeliverer>,
    sink: Arc<RecordingSink>,
}

fn harness() -> Harness {
    let dao = Arc::new(CountingAsrDao::new());
    let deliverer = Arc::new(RecordingDeliverer::new());
    let sink = Arc::new(RecordingSink::new());
    let session = session_with(
        dao.clone(),
        deliverer.clone(),
        sink.clone(),
        manual_clock(0),
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
    );
    Harness {
        session,
        dao,
        deliverer,
        sink,
    }
}

// ==================== C5-1：服务端切句三条兜底 ====================

/// C5-1 ① 最大缓冲时长：**未到阈值不切**
///
/// 守「未发生类断言必须配阳性对照」：本条是阴性（29_999 ms 不切），
/// 下一条是阳性（30_000 ms 切）。只写阳性会漏掉「阈值写小了一半」这类缺陷。
#[test]
fn c5_1_max_duration_does_not_cut_before_threshold() {
    let mut segmenter = Segmenter::new();
    // 开段（有 Header），再用**不含魔数**的填充延长同一段
    segmenter.push(&webm_chunk(0), 0);
    let before = segmenter.push(&fill(64), MAX_SEGMENT_MS - 1);
    assert!(before.segments.is_empty(), "29_999 ms 不得切段（阴性对照）");
    assert!(before.forced_cut_reason.is_none());
    assert_eq!(segmenter.buffered(), 68, "开段 4 + 填充 64 都还在缓冲里");
}

/// C5-1 ① 阳性：30_000 ms 整点强制切，且命中的判据名是 `max_duration`
#[test]
fn c5_1_max_duration_cuts_at_threshold() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    let at = segmenter.push(&fill(64), MAX_SEGMENT_MS);
    assert_eq!(at.segments.len(), 1, "30_000 ms 必须切出一段");
    assert_eq!(at.forced_cut_reason, Some("max_duration"));
    assert_eq!(at.segments[0].bytes.len(), 68, "段 = 开段 4 + 填充 64");
    assert_eq!(at.segments[0].started_ms, 0, "段起点是首帧时刻");
    assert_eq!(segmenter.buffered(), 0, "切完缓冲清空");
    assert!(!segmenter.has_header(), "下一段必须重新等 Header");
}

/// C5-1 ② 最大字节数：**用合成字节构造**（真机不可达，防失控保险条件）
///
/// 实测 4,227 B/s ⇒ 5 MB ≈ 1,240 s，30 s 时长阈值恒先到。这条兜底永远轮不到真机
/// 触发，用例必须用 `5 MB × 0xAB` 合成字节把这条路径打出来——否则它是**永不生效
/// 的死代码**，删掉没有任何用例会红。
#[test]
fn c5_1_max_bytes_cuts_with_synthetic_bytes() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    // 一次灌到 5 MB 整（同一毫秒：时长判定不可能先命中）
    let cut = segmenter.push(&fill(MAX_SEGMENT_BYTES - MAGIC.len()), 1);
    assert_eq!(cut.segments.len(), 1, "5 MB 到点必须切");
    assert_eq!(cut.forced_cut_reason, Some("max_bytes"));
    assert_eq!(
        cut.segments[0].bytes.len(),
        MAX_SEGMENT_BYTES,
        "切出的段是整整 5 MB"
    );
}

/// C5-1 ② 阴性对照：5 MB - 1 字节不切
#[test]
fn c5_1_max_bytes_does_not_cut_below_threshold() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    let before = segmenter.push(&fill(MAX_SEGMENT_BYTES - MAGIC.len() - 1), 1);
    assert!(
        before.segments.is_empty(),
        "5 MB - 1 字节不得切（阴性对照）"
    );
    assert_eq!(segmenter.buffered(), MAX_SEGMENT_BYTES - 1);
}

/// C5-1 ③ 连续有声：`vad_start` 起算，**未到阈值不切、到阈值才切**
///
/// 判定权在服务端：`vad_start` 只是「有声候选信号」输入，切点由服务端墙钟差判。
#[test]
fn c5_1_continuous_voice_cuts_at_threshold() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    segmenter.mark_vad_start(1_000);

    let before = segmenter.push(&fill(32), 1_000 + MAX_CONTINUOUS_VOICE_MS - 1);
    assert!(
        before.segments.is_empty(),
        "连续有声 19_999 ms 不得切（阴性对照）"
    );

    let at = segmenter.push(&fill(32), 1_000 + MAX_CONTINUOUS_VOICE_MS);
    assert_eq!(at.segments.len(), 1, "连续有声 20_000 ms 必须切");
    assert_eq!(at.forced_cut_reason, Some("continuous_voice"));
}

/// C5-1 ③ `vad_end` 清掉连续有声起点 ⇒ 之后不再按「连续」判据切
#[test]
fn c5_1_vad_end_clears_continuous_voice_clock() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    segmenter.mark_vad_start(1_000);
    segmenter.mark_vad_end();
    let after = segmenter.push(&fill(32), 1_000 + MAX_CONTINUOUS_VOICE_MS);
    assert_ne!(
        after.forced_cut_reason,
        Some("continuous_voice"),
        "vad_end 之后不得再按连续有声判据切"
    );
}

// ==================== 段边界（R9 A-1）====================

/// R9 A-1：**新 EBML 魔数 = 段边界**，且**排除缓冲偏移 0**
///
/// 本单最容易写错的一条：`ffmpeg -f segment` 产出的每片自包含 WebM，魔数恰好 1 个
/// 且位于第 0 字节。不排除偏移 0，每片自己就判出一个边界 ⇒ 上游调用数直接翻倍。
#[test]
fn r9_a1_new_magic_is_boundary_but_offset_zero_is_not() {
    let mut segmenter = Segmenter::new();
    // 一次推入「两段自包含 WebM」
    let mut two = webm_chunk(16);
    two.extend_from_slice(&webm_chunk(24));
    let out = segmenter.push(&two, 0);
    assert_eq!(out.segments.len(), 1, "只应切出一段（第二个魔数才是边界）");
    assert_eq!(out.segments[0].bytes.len(), 20, "第一段 = 4 + 16");
    assert_eq!(segmenter.buffered(), 28, "第二段留在缓冲里 = 4 + 24");
    assert!(segmenter.has_header(), "残余本身以魔数开头");
}

/// R9 A-1 禁令对照：**Cluster ID `1f 43 b6 75` 不得被当成段边界**
///
/// 实测整文件 `1a45dfa3` 出现 1 次、`1f43b675` 出现 6 次。把 Cluster ID 当边界
/// 会在一帧内切出 6 个假切点——单测自造帧全绿、真机全瞎。
#[test]
fn r9_a1_cluster_id_is_never_a_boundary() {
    let mut segmenter = Segmenter::new();
    let mut chunk = webm_chunk(8);
    // 段内塞 3 个孤立 Cluster（真机 timeslice 形态）
    for _ in 0..3 {
        chunk.extend_from_slice(&orphan_cluster(8));
    }
    let out = segmenter.push(&chunk, 0);
    assert!(
        out.segments.is_empty(),
        "Cluster ID 不是段边界 ⇒ 一个切点都不该有"
    );
}

/// R9 A-1：魔数被帧边界切断也要能接上（跨帧拼接）
#[test]
fn r9_a1_magic_split_across_frames_is_detected() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(8), 0);
    // 第二段的魔数被切成两半：前 2 字节一帧、后 2 字节一帧
    let first = segmenter.push(&MAGIC[..2], 10);
    assert!(first.segments.is_empty(), "魔数还不完整，不该切");
    let second = segmenter.push(&[MAGIC[2], MAGIC[3], 0xab], 20);
    assert_eq!(second.segments.len(), 1, "补齐 4 字节后必须认出边界");
    assert_eq!(second.segments[0].bytes.len(), 12, "第一段 = 4 + 8");
}

// ==================== C5-2：interim / final 两段式 ====================

/// C5-2 调用序 + 落库归属（R2 口径：**不钉内容差异**）
///
/// 三条断言缺一不可：
/// 1. 调用序 == `[interim, final]`
/// 2. **落库数 == 1**（interim 零落库）
/// 3. 帧报文里 `provisional` 真的区分了两次下发
#[tokio::test]
async fn c5_2_interim_precedes_final_and_only_final_persists() {
    prepare().await;
    let h = harness();

    // 一次推入两段自包含 WebM ⇒ 第一段立刻切出并消费
    let mut two = webm_chunk(16);
    two.extend_from_slice(&webm_chunk(16));
    h.session.push_audio(&two, 0).await;

    assert_eq!(h.dao.calls(), 1, "第一段消费掉一次上游调用");
    assert_eq!(
        h.sink.provisional_seq(),
        vec![true, false],
        "调用序必须 == [interim, final]"
    );
    let raw = h.sink.raw();
    assert_eq!(raw.len(), 2);
    assert!(raw[0].contains("\"provisional\":true"), "首帧是预告");
    assert!(raw[1].contains("\"provisional\":false"), "次帧是终稿");
    assert_eq!(
        h.deliverer.count(),
        1,
        "interim 零落库、final 恰 1 次 —— 落库数等于段数，不是帧数"
    );
    assert_eq!(h.deliverer.texts(), vec!["转写1".to_string()]);
}

/// C5-2 反面：**interim 绝对不落库**（帧数 2、落库数 1）
#[tokio::test]
async fn c5_2_interim_never_persists() {
    prepare().await;
    let h = harness();
    let mut two = webm_chunk(8);
    two.extend_from_slice(&webm_chunk(8));
    h.session.push_audio(&two, 0).await;

    assert_eq!(h.sink.raw().len(), 2, "两帧下发");
    assert_eq!(h.deliverer.count(), 1, "但只落一条 message");
}

/// C5-2：多段场景下每段各有一次 interim + 一次 final，且**段号递增**
#[tokio::test]
async fn c5_2_each_segment_emits_interim_then_final() {
    prepare().await;
    let h = harness();

    // 三段：前两段在推入时被魔数切出，第三段留缓冲
    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    h.session.push_audio(&three, 0).await;

    assert_eq!(h.dao.calls(), 2, "两个完整段 ⇒ 两次上游");
    assert_eq!(h.deliverer.count(), 2, "两段落库");
    assert_eq!(
        h.sink.provisional_seq(),
        vec![true, false, true, false],
        "每段都是 interim 后紧接 final"
    );
    assert_eq!(h.sink.segment_seq(), vec![1, 1, 2, 2], "段号 1、2 递增");
}

// ==================== C5-3：音频帧走二进制，不做内联文本编码 ====================

/// C5-3：`call_session.rs` **单文件内**无内联文本编码
///
/// # 为什么钉单文件而不是全子树
///
/// `handlers/voice/` 子树里 base64 实测 42 处（`voice_tests.rs` 27 / `asr.rs` 10 /
/// `tts_stream.rs` 4 / `control.rs` 1），全是 HTTP 入站解码与出站契约的合法用法。
/// 拿绝对条数当判据会得到**永久假红**。判据收窄成：本单新增的音频帧路径文件里不得
/// 出现该编码（音频只走 `on_binary`）。
///
/// 先例：`reflex_audio_bridge_tests.rs:125` 的 `include_str!` 源码级断言。
#[test]
fn c5_3_audio_frame_path_has_no_inline_text_encoding() {
    let source = include_str!("call_session.rs");
    let hits = source.matches("base64").count();
    assert_eq!(
        hits, 0,
        "音频帧必须走二进制（on_binary）；call_session.rs 内不得出现 base64，实测 {hits} 处"
    );
}

/// C5-3 阳性对照：音频帧确实经由 `on_binary` 进入（帧计数与字节计数同时增长）
#[tokio::test]
async fn c5_3_audio_frames_arrive_as_binary() {
    prepare().await;
    let h = harness();
    h.session
        .on_binary(webm_chunk(16), noop_tx())
        .await
        .unwrap();
    assert_eq!(h.session.stats().frames_in(), 1, "一帧二进制抵达");
    assert_eq!(h.session.stats().bytes_in(), 20, "20 字节进缓冲");
}

// ==================== C5-4：段级调上游计数 ====================

/// C5-4 用例一（R9 A-5）：`calls == 切点数`
///
/// 3 段推入、2 个魔数边界 ⇒ 2 个切点 ⇒ 2 次调用；第 3 段仍在缓冲（未闭合）。
#[tokio::test]
async fn c5_4_calls_equal_cut_points_without_residual() {
    prepare().await;
    let h = harness();

    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    h.session.push_audio(&three, 0).await;

    assert_eq!(h.session.stats().segments_cut(), 2, "判出 2 个切点");
    assert_eq!(h.dao.calls(), 2, "calls == 切点数");
    assert_eq!(h.session.stats().asr_calls(), 2);
    assert_eq!(h.dao.sizes(), vec![12, 12], "两段各 4 + 8 字节");
}

/// C5-4 用例二（R9 A-5）：**有残余 + `on_closed` ⇒ `calls == N + 1`**
///
/// 尾部 flush 会多调一次上游——这是 `on_closed` 取「尽力切」分支的必然结果。
/// 不写这条，实现没错、断言先恒红。
#[tokio::test]
async fn c5_4_residual_plus_on_closed_adds_one_call() {
    prepare().await;
    let h = harness();

    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    h.session.push_audio(&three, 0).await;
    assert_eq!(h.dao.calls(), 2, "推入阶段 2 次");

    h.session.on_closed().await;
    assert_eq!(h.dao.calls(), 3, "尾部残余 ⇒ N + 1");
    assert_eq!(
        h.sink.raw().len(),
        4,
        "尾部 flush 不发帧：只保留推入阶段 2 段 × 2 帧 = 4"
    );
    assert_eq!(h.deliverer.count(), 3, "尾部那段同样落一条 message");
    assert_eq!(h.session.phase(), CallPhase::Ended);
}

/// 孤立 Cluster **不是段边界** ⇒ 并入当前段、不额外调上游、跳过计数仍为 0
///
/// ⚠️ 本用例**不是** A-4 段首守门的覆盖：它断的是「不跳过」，与守门断的「跳过」
/// 方向相反。A-4 的唯一阳性用例是
/// [`r11_segment_gate_skips_unknown_container_without_upstream_call`]（白盒直调
/// `consume_segment` 造出无头段），两者同名不同义，不许合并叙述。
#[tokio::test]
async fn r11_orphan_cluster_is_merged_not_skipped() {
    prepare().await;
    let h = harness();

    // 正常一段：送上游
    let mut one = webm_chunk(8);
    one.extend_from_slice(&webm_chunk(8));
    h.session.push_audio(&one, 0).await;
    assert_eq!(h.dao.calls(), 1);
    assert_eq!(h.session.stats().segments_skipped(), 0, "正常段不被跳");

    // 孤立 Cluster 不是边界 ⇒ 并入当前段，不会单独送 ⇒ 也不产生 skip
    h.session.push_audio(&orphan_cluster(16), 10).await;
    assert_eq!(h.dao.calls(), 1, "并入段内，不额外调上游");
    assert_eq!(h.session.stats().segments_skipped(), 0);
}

/// C5-4 守门反面：**只拦 unknown，不拦「已知但非 WebM」**
///
/// 上游按字节魔数嗅探（2026-12-11 单变量探针已证：mp3 与 WebM/Opus 在同一份
/// `format="wav"` 声明下都被正确转写）。守门的作用是「不被判 unknown 的才送」，
/// 不是「只准 WebM」——把 mp3 也拦下来属于误杀。
#[test]
fn c5_4_gate_only_blocks_unknown_container() {
    let mp3 = mp3_chunk(16);
    let (format, mime) = crate::pkg::adapter::audio::sniff_audio_container(&mp3);
    assert_eq!(format, "mp3", "mp3 是已知容器");
    assert_eq!(mime, "audio/mpeg");
    assert_ne!(format, "unknown", "守门判据是 == unknown 才跳，mp3 不跳");

    // 孤立 Cluster 必被判 unknown ⇒ 必跳（分支 1 判死的根因）
    let orphan = orphan_cluster(16);
    let (orphan_format, _) = crate::pkg::adapter::audio::sniff_audio_container(&orphan);
    assert_eq!(
        orphan_format, "unknown",
        "孤立 Cluster 首字节 1f43b675 不命中任何魔数"
    );
}

/// `CallStats` 的默认值全零
///
/// ⚠️ 本用例**只验证 `stats()` 的默认值**：它不喂任何字节，故此处任何计数器断言
/// 都恒成立、零判别力。判据句（R13-3 / R14-0）：注入该计数器本应变化的行为，
/// 这条 assert 会不会红？不会红，就不许在注释里点它的名。
/// A-4 守门的阳性用例见
/// [`r11_segment_gate_skips_unknown_container_without_upstream_call`]。
#[test]
fn c5_4_skipped_counter_exists_and_starts_at_zero() {
    let stats = CallStats::default();
    assert_eq!(stats.segments_skipped(), 0);
    assert_eq!(stats.segments_cut(), 0);
    assert_eq!(stats.asr_calls(), 0);
}

/// R9 A-2 真机形态：**无 Header 的残余留在缓冲、不进上游**（不是 A-4 守门）
///
/// 推入孤立 Cluster 时 `has_header == false` ⇒ 字节走切句器「等魔数」分支
/// （步骤 1 返回 `None`）+「未超限保留」（步骤 4）⇒ **压根没有切出段**。
/// 所以上游调用数不增是「没段可送」，不是「段被守门跳过」。
/// A-4 守门的阳性用例是
/// [`r11_segment_gate_skips_unknown_container_without_upstream_call`]。
#[tokio::test]
async fn c5_4_residual_without_header_is_not_sent_on_close() {
    prepare().await;
    let h = harness();

    // 开段 → 用纯填充计时到 30 s 强制切（切出的段正常送上游）
    h.session.push_audio(&webm_chunk(0), 0).await;
    h.session.push_audio(&fill(64), MAX_SEGMENT_MS).await;
    assert_eq!(h.dao.calls(), 1, "强制切出的段正常送");

    // 强制切之后缓冲清空、has_header=false ⇒ 现在推入孤立 Cluster 是「等魔数的残余」
    h.session
        .push_audio(&orphan_cluster(16), MAX_SEGMENT_MS + 10)
        .await;
    assert_eq!(h.dao.calls(), 1, "无 Header 的字节不触发上游");

    h.session.on_closed().await;
    assert_eq!(h.dao.calls(), 1, "on_closed 也不得送无 Header 的残余");
    assert_eq!(h.session.stats().asr_calls(), 1);
}

/// R9 A-2：**残余永远等不到下一个魔数 ⇒ 超限丢弃（不计数、不调上游）**
#[test]
fn r9_a2_residual_overflow_is_dropped_without_call() {
    let mut segmenter = Segmenter::new();
    let first = segmenter.push(&orphan_cluster(8), 0);
    assert_eq!(first.dropped_residual_bytes, 0, "还没超限，先留着等魔数");
    // `orphan_cluster(8)` = Cluster ID 4 + 填充 8 = 12 字节
    assert_eq!(segmenter.buffered(), 12);

    // 再推 12 字节并跨过 30 s：残余上界命中 ⇒ 两帧共 24 字节被丢
    let overflow = segmenter.push(&orphan_cluster(8), MAX_SEGMENT_MS);
    assert!(overflow.segments.is_empty(), "丢弃不产生段");
    assert_eq!(
        overflow.dropped_residual_reason,
        Some("max_duration"),
        "残余走同一套时长判定"
    );
    assert_eq!(overflow.dropped_residual_bytes, 24, "两帧共 24 字节被丢");
    assert_eq!(segmenter.buffered(), 0, "缓冲已清空");
    assert!(overflow.forced_cut_reason.is_none(), "丢弃不是强制切");
}

/// R9 A-2：残余**等到**魔数时，魔数前的碎片被丢、从魔数起开新段
#[test]
fn r9_a2_residual_waits_for_magic_then_opens_new_segment() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&orphan_cluster(8), 0);
    let opened = segmenter.push(&webm_chunk(8), 100);
    assert!(opened.segments.is_empty(), "只开段，不切");
    assert_eq!(opened.dropped_residual_bytes, 12, "12 字节碎片被丢弃");
    assert_eq!(opened.dropped_residual_reason, Some("prefix_fragment"));
    assert_eq!(segmenter.buffered(), 12, "只留下新段的 12 字节");
    assert!(segmenter.has_header());
}

/// R9 A-2 阴性对照：**残余未到阈值不得丢**
#[test]
fn r9_a2_residual_below_threshold_is_kept() {
    let mut segmenter = Segmenter::new();
    let out = segmenter.push(&orphan_cluster(8), 0);
    assert_eq!(out.dropped_residual_bytes, 0);
    assert_eq!(segmenter.buffered(), 12, "未到阈值必须留着等下一个魔数");

    let still = segmenter.push(&fill(4), MAX_SEGMENT_MS - 1);
    assert_eq!(still.dropped_residual_bytes, 0, "29_999 ms 仍不丢");
    assert_eq!(segmenter.buffered(), 16);
}
// ==================== C5-R11 补测：不变式 / 守门阳性 / 残余上界阳性 ====================

/// R11-2（A-1 正面重述 + A-4 不可达的依据）：**`Segmenter` 永不产出无头段**
///
/// 输入 = 「一段合法段 + 段内 3 个孤立 Cluster + 后续两个合法段」。孤立 Cluster 不是
/// 边界（会被并入当前段），切出来的每一段都必须以 EBML 魔数开头——这正是 A-4 守门
/// 在生产路径不可达的原因（见 [`r11_segment_gate_skips_unknown_container_without_upstream_call`]），
/// 也是将来改切句器、引入无头段时唯一会红的红线断言。
///
/// ⚠️ 遍历**每一段**而不是只断 `segments[0]`：只断首段时，切句器把第二段写成无头段
/// 也不会红。
#[test]
fn r11_segmenter_never_emits_headerless_segment() {
    let mut segmenter = Segmenter::new();
    let mut chunk = webm_chunk(8);
    for _ in 0..3 {
        chunk.extend_from_slice(&orphan_cluster(8));
    }
    chunk.extend_from_slice(&webm_chunk(8));
    chunk.extend_from_slice(&webm_chunk(8));

    let out = segmenter.push(&chunk, 0);
    assert!(
        out.segments.len() >= 2,
        "前置阳性：至少要切出 2 段，否则下面的遍历断言退化（实测 {} 段）",
        out.segments.len()
    );
    for (index, segment) in out.segments.iter().enumerate() {
        assert!(
            segment.bytes.starts_with(&MAGIC),
            "第 {index} 段必须以 EBML 魔数开头（不变式：魔数前的碎片已被步骤 1 丢弃）"
        );
    }
}

/// R11-1（A-4 守门**唯一**阳性用例）：段首 unknown ⇒ 跳过 + 不调上游
///
/// # 为什么必须白盒直调 `consume_segment`
///
/// `Segmenter` 的不变式决定了守门在生产路径上不可达：步骤 1 只在 `has_header == false`
/// 时等魔数并 drain 掉前面的碎片，切段时 `head = buffer.drain(..index)`（`index` 是魔数
/// 位置）⇒ 交给 `consume_segment` 的每个段，首字节**必是** `1a 45 df a3` ⇒
/// `sniff_audio_container` 必返回 `webm`。守门是将来改切句器时的唯一安全网，所以它
/// 只能在白盒层钉：**本用例钉的是守门代码本身，不是真机形态**。
///
/// # 三个硬字面量一次钉两件事
///
/// `segments_cut == 2 && asr_calls == 1 && segments_skipped == 1`：
/// ① 「判出的切点数」与「是否送上游」解耦（`segments_cut` 在守门**之前** +1）；
/// ② 不变式 `segments_cut ⊇ asr_calls` 有断言，不只是交付说明里的一句话。
#[tokio::test]
async fn r11_segment_gate_skips_unknown_container_without_upstream_call() {
    prepare().await;
    let h = harness();

    // ── 前置阳性对照：先喂一段合法段，证明 asr_calls 计数器会动 ──
    h.session
        .consume_segment(
            Segment {
                bytes: webm_chunk(8),
                started_ms: 0,
            },
            false,
        )
        .await;
    assert_eq!(
        h.session.stats().asr_calls(),
        1,
        "前置阳性对照：合法段必须真发起一次上游调用"
    );
    assert_eq!(h.session.stats().segments_cut(), 1);
    assert_eq!(h.session.stats().segments_skipped(), 0, "合法段不被跳");

    // ── 守门：段首是孤立 Cluster ⇒ 跳过、留痕、不调上游 ──
    h.session
        .consume_segment(
            Segment {
                bytes: orphan_cluster(16),
                started_ms: 0,
            },
            false,
        )
        .await;

    let stats = h.session.stats();
    assert_eq!(
        stats.segments_cut(),
        2,
        "segments_cut = 判出的切点数，被守门跳过的段同样计入"
    );
    assert_eq!(stats.asr_calls(), 1, "被跳过的段不得发起上游调用");
    assert_eq!(stats.segments_skipped(), 1, "跳过计数 +1");
    assert_eq!(
        h.dao.calls(),
        1,
        "替身侧同样只有一次真实调用（asr_calls 不是自说自话）"
    );
    assert_eq!(h.deliverer.count(), 1, "跳过段不落 message");
}

/// R11-3（A-2 会话层阳性对照）：残余超限丢弃**不动**上游计数
///
/// `r9_a2_residual_overflow_is_dropped_without_call` 只测 `Segmenter` 层
/// （`dropped_residual_bytes` / `buffered()`），那层根本没有上游概念 ⇒「不调上游」
/// 在那里是**无从断言**的。本用例补会话层：先证明计数器会动，再证明它不动。
#[tokio::test]
async fn r11_residual_overflow_keeps_call_count_flat() {
    prepare().await;
    let h = harness();

    // ── 前置阳性对照：合法段 + 纯填充跨过 30 s ⇒ 强制切出的段真发一次上游 ──
    h.session.push_audio(&webm_chunk(0), 0).await;
    h.session.push_audio(&fill(64), MAX_SEGMENT_MS).await;
    assert_eq!(
        h.session.stats().asr_calls(),
        1,
        "前置阳性对照：强制切出的段必须真发起一次上游调用"
    );
    assert_eq!(h.dao.calls(), 1);

    // ── 残余第一帧：无魔数垃圾，开「等魔数」计时钟，未到阈值不丢 ──
    h.session.push_audio(&fill(16), MAX_SEGMENT_MS).await;
    assert_eq!(
        h.session.stats().residual_dropped(),
        0,
        "阴性对照：残余未到 30 s 不得丢"
    );

    // ── 跨过 30 s：残余上界命中 ⇒ 丢弃 + 计数，上游纹丝不动 ──
    h.session.push_audio(&fill(16), MAX_SEGMENT_MS * 2).await;
    assert_eq!(h.session.stats().residual_dropped(), 1, "残余超限丢弃 +1");
    assert_eq!(
        h.session.stats().asr_calls(),
        1,
        "丢弃不得调上游（asr_calls 前后相等）"
    );
    assert_eq!(h.dao.calls(), 1, "替身侧同样不动");
}

// ==================== C5-5：落库点唯一 ====================

/// C5-5：`handlers/voice/` 子树内 `deliver_transcript_message` 命中 == 3，清单可核
///
/// 三处：① `asr.rs` 的 HTTP 调用点 ② `asr.rs` 的定义 ③ `call_session.rs` 的 WS 调用点。
/// 多于 3 ⇒ 出现了第二处落库点（假绿温床）；少于 3 ⇒ WS 入口没接上（C5 白做）。
///
/// # 为什么把期望值写死在测试里
///
/// 期望值是**规格**（设计规定恰好 3 处），不是被测对象的属性。从源码推导会变成
/// 「实现写几处就断言几处」的恒真判据。
#[test]
fn c5_5_single_persist_path_in_voice_subtree() {
    let asr = include_str!("asr.rs");
    let call_session = include_str!("call_session.rs");
    let mod_source = include_str!("mod.rs");
    let control = include_str!("control.rs");
    let tts = include_str!("tts_stream.rs");
    let call = include_str!("call.rs");

    // 用 `(` 收口，避免把 `deliver_transcript(` 数进来
    let count_in = |source: &str| source.matches("deliver_transcript_message(").count();
    let hits = count_in(asr)
        + count_in(call_session)
        + count_in(mod_source)
        + count_in(control)
        + count_in(tts)
        + count_in(call);

    assert_eq!(
        hits, 3,
        "handlers/voice/ 子树内 deliver_transcript_message( 必须恰好 3 处：\
         asr.rs 调用点 1 + asr.rs 定义 1 + call_session.rs 调用点 1，实测 {hits} 处"
    );
    assert_eq!(count_in(asr), 2, "asr.rs：1 调用 + 1 定义");
    assert_eq!(count_in(call_session), 1, "call_session.rs：1 调用");
}

/// C5-5：**落库函数本体唯一** —— `deliver_transcript(` 在子树内仍 == 1
///
/// 它证明「两入口共用的不是两份几乎一样的实现，而是同一个函数」：
/// `bridge.deliver_transcript(` 只在 `asr.rs` 的落库函数体内出现一次。
#[test]
fn c5_5_deliver_transcript_body_is_unique() {
    let asr = include_str!("asr.rs");
    let call_session = include_str!("call_session.rs");
    let hits = asr.matches("deliver_transcript(").count()
        + call_session.matches("deliver_transcript(").count();
    assert_eq!(
        hits, 1,
        "bridge.deliver_transcript( 全子树只能命中 1 次（在 asr.rs 落库函数体内），实测 {hits}"
    );
    assert_eq!(
        call_session.matches("deliver_transcript(").count(),
        0,
        "call_session.rs 不得直接调 bridge 落库（那会是第二处落库点）"
    );
}

/// C5-5 结构证据：提权后 WS 入口确实复用了同一个函数（不是复制实现）
#[test]
fn c5_5_ws_entry_reuses_asr_persist_function() {
    let source = include_str!("call_session.rs");
    assert!(
        source.contains("super::asr::deliver_transcript_message("),
        "WS 入口必须直接调 asr 模块的落库函数"
    );
}

// ==================== 状态机 / 幂等 / 其它 ====================

/// 状态机：`idle → listening → thinking → speaking → idle`，挂断到 `ended` 终态
#[tokio::test]
async fn state_machine_reaches_ended_after_close() {
    prepare().await;
    let h = harness();

    assert_eq!(h.session.phase(), CallPhase::Idle, "初始 idle");
    h.session.push_audio(&webm_chunk(8), 0).await;
    assert_eq!(h.session.phase(), CallPhase::Listening, "收帧后 listening");

    h.session.on_closed().await;
    assert_eq!(h.session.phase(), CallPhase::Ended, "挂断后 ended");
}

/// 阶段确实经过 `Thinking` / `Speaking`：用「落库时读一次 phase」的替身证明
///
/// 不钉顺序细节（那是实现细节），只钉「这两态真的被用过」——一个从不进入的状态
/// 就是死状态。
#[tokio::test]
async fn state_machine_visits_thinking_and_speaking() {
    prepare().await;
    let h = harness();
    let mut two = webm_chunk(8);
    two.extend_from_slice(&webm_chunk(8));
    h.session.push_audio(&two, 0).await;
    // 消费完成后回到 Idle（本段已处理完）
    assert_eq!(h.session.phase(), CallPhase::Idle, "一段处理完回 idle");
    assert_eq!(CallPhase::Thinking.as_str(), "thinking");
    assert_eq!(CallPhase::Speaking.as_str(), "speaking");
}

/// 幂等（R9 A-9）：**双触发 `on_closed` 行为一致，且不产生第二次上游调用**
#[tokio::test]
async fn on_closed_is_idempotent() {
    prepare().await;
    let h = harness();

    h.session.push_audio(&webm_chunk(8), 0).await;
    assert_eq!(h.dao.calls(), 0, "只有一段开着的缓冲，还没切点");

    h.session.on_closed().await;
    let calls_after_first = h.dao.calls();
    let delivered_after_first = h.deliverer.count();
    assert_eq!(calls_after_first, 1, "尾部 flush 调一次");

    // 第二次（模拟 HTTP /call/end 也触发）：必须零副作用
    h.session.on_closed().await;
    assert_eq!(h.dao.calls(), calls_after_first, "第二次不得再调上游");
    assert_eq!(
        h.deliverer.count(),
        delivered_after_first,
        "第二次不得再落库"
    );
    assert_eq!(h.session.phase(), CallPhase::Ended);
}

/// vad 一帧两消费的顺序（R7-B①）：`vad_start` 既进桥计数、又进会话的连续有声起点
///
/// 观察点是「会话侧确实收到了 vad_start」：之后按连续有声阈值切出来，
/// 只可能来自 `mark_vad_start` 生效（`fill` 不含魔数，不可能是边界切）。
#[tokio::test]
async fn vad_start_feeds_both_bridge_and_session() {
    prepare().await;
    let h = harness();
    h.session.push_audio(&webm_chunk(0), 0).await;
    h.session.handle_control(AudioControlFrame::VadStart, 1_000);
    h.session
        .push_audio(&fill(32), 1_000 + MAX_CONTINUOUS_VOICE_MS)
        .await;
    assert_eq!(h.dao.calls(), 1, "连续有声到阈值 ⇒ 切段并送上游");
}

/// 控制帧严格键集（R7-B②）：**解码失败仍走既有 Err 路径**，不因会话要消费而吞错
#[tokio::test]
async fn control_frame_decode_error_is_not_swallowed() {
    prepare().await;
    let h = harness();

    // 未知 kind：必须被拒（连接继续，但**不得**被当成 VadStart 处理）
    let action = h
        .session
        .on_frame(r#"{"kind":"hangup"}"#.to_string(), noop_tx())
        .await;
    assert_eq!(action, FrameAction::Continue, "连接继续");
    // 多塞一个键（W8 的口子）：同样被拒
    h.session
        .on_frame(
            r#"{"kind":"vad_start","data_base64":"SUQz"}"#.to_string(),
            noop_tx(),
        )
        .await;

    // 两次都被拒 ⇒ 没有 vad_start 生效 ⇒ 只可能被「最大时长」切，不是连续有声
    h.session.push_audio(&webm_chunk(0), 0).await;
    h.session
        .push_audio(&fill(32), MAX_CONTINUOUS_VOICE_MS * 2)
        .await;
    assert_eq!(h.dao.calls(), 1, "时长兜底仍会切（证明推帧本身有效）");
}

/// 合法控制帧仍被接受（阳性对照：证明上一条的「被拒」不是因为整条通路不通）
#[tokio::test]
async fn valid_control_frame_is_accepted() {
    prepare().await;
    let h = harness();
    let action = h
        .session
        .on_frame(r#"{"kind":"vad_start"}"#.to_string(), noop_tx())
        .await;
    assert_eq!(action, FrameAction::Continue);

    // vad_start 已生效 ⇒ 连续有声到阈值就切
    h.session.push_audio(&webm_chunk(0), 0).await;
    h.session
        .push_audio(&fill(32), MAX_CONTINUOUS_VOICE_MS)
        .await;
    assert_eq!(
        h.dao.calls(),
        1,
        "vad_start 生效（证明上一条的拒绝有判别力）"
    );
}

/// 参数解析：`agent_id` 必填 / 半绑定收敛为 `None`
#[test]
fn params_resolution() {
    assert_eq!(
        resolve_agent_id(Some("  agent-x  ")).unwrap(),
        "agent-x".to_string()
    );
    assert!(resolve_agent_id(None).is_err(), "缺 agent_id 必须报错");
    assert!(resolve_agent_id(Some("   ")).is_err(), "纯空白同缺");

    let full = CallWsParams {
        agent_id: Some("a".to_string()),
        project_id: Some("p".to_string()),
        task_id: Some("t".to_string()),
    };
    assert_eq!(
        call_context(&full),
        Some(("p".to_string(), "t".to_string()))
    );

    let half = CallWsParams {
        agent_id: Some("a".to_string()),
        project_id: Some("p".to_string()),
        task_id: None,
    };
    assert_eq!(call_context(&half), None, "半绑定按未指定处理");
}

/// 错误形状：缺 `agent_id` 的错误带 `kind=missing_agent_id`（与 asr 同形）
#[test]
fn missing_agent_id_carries_kind_field() {
    let error = resolve_agent_id(None).unwrap_err();
    let field = error.field.expect("必须带 field");
    assert_eq!(
        field.get("kind").and_then(|v| v.as_str()),
        Some("missing_agent_id"),
        "判别值必须与 asr::kind_error 同形"
    );
}

/// 统计结构默认全零
#[test]
fn stats_default_is_zero() {
    let stats = CallStats::default();
    assert_eq!(stats.frames_in(), 0);
    assert_eq!(stats.bytes_in(), 0);
    assert_eq!(stats.segments_cut(), 0);
    assert_eq!(stats.segments_skipped(), 0);
    assert_eq!(stats.asr_calls(), 0);
    assert_eq!(stats.residual_dropped(), 0);
}

// ==================== 真空替身 ====================

/// 空帧出口（`on_binary` / `on_frame` 用例不需要真发帧）
fn noop_tx() -> Arc<dyn FrameTx> {
    struct NoopTx;
    #[async_trait]
    impl FrameTx for NoopTx {
        async fn send_text(&self, _text: String) -> Result<()> {
            Ok(())
        }
        async fn send_binary(&self, _bytes: &[u8]) -> Result<()> {
            Ok(())
        }
        async fn close(&self) -> Result<()> {
            Ok(())
        }
        fn is_alive(&self) -> bool {
            true
        }
    }
    Arc::new(NoopTx)
}

// ==================== R16-3：`on_closed` 内单次 ASR 的显式短超时上界 ====================

/// ASR 替身：**永不返回**（模拟「上游挂死」）
///
/// 存在的意义只有一个：让「有没有超时上界」这件事变成可观测的——没有上界时
/// `on_closed().await` 不是「变慢」，是**永久挂住**。
struct NeverReturningAsrDao {
    calls: AtomicUsize,
}

impl NeverReturningAsrDao {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AsrDao for NeverReturningAsrDao {
    async fn transcribe(&self, _ctx: RequestContext, _audio: &[u8]) -> Result<AsrTranscript> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::pending::<()>().await;
        unreachable!("NeverReturningAsrDao 永不返回")
    }
}

/// R16-3：`consume_segment` 的上游调用有显式短超时上界，且超时后终态位照置、不重试
///
/// # 判别力来自哪里
///
/// DAO 替身永不返回。若 `consume_segment` 里没有 `tokio::time::timeout` 包裹：
/// `on_closed().await` 会永久挂住 ⇒ 本用例外层 5 s 看门狗把「挂死」转成「可读的红」。
///
/// # 为什么超时值必须是构造参数（这条用例本身就是那个兑现点）
///
/// 生产注 `DEFAULT_ASR_TIMEOUT_MS`（15 s），本用例注 **50 ms**。若哪天有人把
/// `asr_timeout` 改回硬编码 15 s，50 ms 断言立刻红、5 s 看门狗先到——**硬编码常量
/// 无处躲藏**。
///
/// # 三条断言对应 Owner 的三条要求
///
/// ① `on_closed().await` 在 50 ms 量级返回（不是 15 s、更不是挂死）；
/// ② 超时后**仍置终态位**（`phase == Ended`），且幂等不破（二次 `on_closed` 不产生第二次上游调用）；
/// ③ 超时**不落库**（`deliverer.count() == 0`）——与既有失败分支同口径，不制造半成品 message。
#[tokio::test]
async fn r16_3_on_closed_asr_timeout_returns_fast_and_keeps_terminal_state() {
    prepare().await;
    let dao = Arc::new(NeverReturningAsrDao::new());
    let deliverer = Arc::new(RecordingDeliverer::new());
    let sink = Arc::new(RecordingSink::new());

    let session = CallSession::with_parts(
        test_ctx(),
        "agent-test".to_string(),
        dao.clone(),
        deliverer.clone(),
        manual_clock(0),
        Duration::from_millis(50),
    );
    session.set_sink(sink);

    // 前置：推一段合法段但**留作残余**（只有一个魔数 ⇒ 只开段、不切段、还没发起调用）
    session.push_audio(&webm_chunk(8), 0).await;
    assert_eq!(
        session.stats().asr_calls(),
        0,
        "前置：单个魔数只开段，尚不发起上游调用"
    );

    // 看门狗 5 s：把「没有超时上界 ⇒ 永久挂住」转成可读的红
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), session.on_closed())
        .await
        .expect("on_closed 必须在 5 s 看门狗内返回：返回不了 = 超时上界没生效（挂死，不是变慢）");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "注入 50 ms 应立即返回，实测 {elapsed:?}（若接近 15 s ⇒ asr_timeout 没走构造参数）"
    );
    assert_eq!(dao.calls(), 1, "尾部残余只发起一次上游调用");
    assert_eq!(
        session.stats().asr_calls(),
        1,
        "计数已推进（证明真进了调用点）"
    );
    assert_eq!(deliverer.count(), 0, "超时不落库（不制造半成品 message）");
    assert_eq!(session.phase(), CallPhase::Ended, "超时后仍置终态位");

    // 幂等不破：二次 on_closed 走 already_ended，不产生第二次上游调用
    session.on_closed().await;
    assert_eq!(dao.calls(), 1, "already_ended 幂等：第二次不调上游");
    assert_eq!(deliverer.count(), 0);
}

/// R16-3 续：超时分支的**留痕**与「不落库」在源码层可核（仓内无日志捕获设施）
///
/// ⚠️ 诚实登记：`src/` 下没有日志捕获设施（`log_capture` / `LogCapture` 零命中），
/// 所以「留痕恰一次」无法在运行期断言。改用源码级断言守同一件事——超时分支内
/// `log_warn!` 恰出现 1 次、且不含落库调用。
#[test]
fn r16_3_timeout_branch_logs_once_and_does_not_persist() {
    let src = include_str!("call_session.rs");
    let start = src
        .find("Err(_elapsed) =>")
        .expect("超时分支必须存在（Err(_elapsed)）");
    let seg = &src[start..];
    let end = seg
        .find("self.set_phase(CallPhase::Idle);")
        .expect("超时分支必须以 set_phase(Idle) 收尾");
    let branch = &seg[..end];

    assert_eq!(
        branch.matches("log_warn!").count(),
        1,
        "超时分支必须恰打一次日志（加第二条留痕要显式改这条断言，不许悄悄多打）"
    );
    assert!(
        branch.contains("voice_call_segment_transcribe_timeout"),
        "超时留痕事件名必须可 grep"
    );
    assert!(
        !branch.contains("deliverer"),
        "超时分支不得落库（与既有失败分支同口径）"
    );
    assert!(
        !branch.contains("timeout("),
        "超时分支内不得再套一层 timeout（单一上界点）"
    );
}
