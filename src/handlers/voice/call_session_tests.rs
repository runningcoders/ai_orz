//! 通话 WS 管道 + 耳切句/ASR 状态机用例（T9 迁移版）
//!
//! T9 把切句 / 停顿判定 / ASR / interim-final 帧搬进了耳器官
//! （`soma_business::voice`，`Lane::Voice` 常驻会话）；`call_session.rs` 退化成
//! WS 薄管道（`CallWsPipe`）。本文件随落点迁移：
//!
//! - **纯切句器**（`Segmenter`）用例逐字保留（判据未变，只是从 handler 搬到了耳）；
//! - **段级状态机**用例改打 `VoiceEarSlot`（`push_audio` → `consume_segment`）；
//! - **WS 入口**用例改打 `CallWsPipe`（收帧 → 转进耳专属有界通道）；
//! - 源码级断言改口径：转写不再直接落 message（WS 通话链路 0 处 `deliver_transcript*`），
//!   超时分支的留痕断言瞄向新落点 `voice/state.rs`。
//!
//! # 全部离线
//!
//! - ASR：`CountingAsrDao` 替身（只数调用次数，不打下游）
//! - 出口：`RecordingSink` 替身（记下发帧的 `provisional` 序列）
//! - 时钟：纯值参数（**绝不读系统时间**，阈值边界才能精确到毫秒）

use super::CallWsParams;
use super::CallWsPipe;
use super::call_context;
use super::resolve_agent_id;
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::AsrTranscript;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::pkg::ws::FrameAction;
use crate::pkg::ws::FrameTx;
use crate::pkg::ws::WsServerHandler;
use crate::service::dao::audio::AsrDao;
use crate::service::domain::runtime::soma_business::voice::{
    CallFrameSink, CallPhase, CallStats, DEFAULT_ASR_TIMEOUT_MS, MAX_CONTINUOUS_VOICE_MS,
    MAX_SEGMENT_BYTES, MAX_SEGMENT_MS, Segment, Segmenter, VoiceEarSlot, VoiceInput,
};
use async_trait::async_trait;
use common::error::Error;
use common::error::ErrorCode;
use common::error::Result;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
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
fn mp3_chunk(fill_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(MP3_MAGIC.len() + fill_len);
    out.extend_from_slice(&MP3_MAGIC);
    out.extend(std::iter::repeat_n(0xab, fill_len));
    out
}

/// 测试前置：全局 Storage（`RequestContext` 持有它，未 init 即 panic）
async fn prepare() {
    crate::pkg::storage::test_support::init_for_test().await;
}

// ==================== 测试替身 ====================

/// ASR 计数替身：每次调用返回互不相同的文本（`转写1` / `转写2` …），便于断言段序
struct CountingAsrDao {
    calls: AtomicUsize,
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

/// 下发帧替身：记 `provisional` 序列与每帧原文
#[derive(Default)]
struct RecordingSink {
    frames: Mutex<Vec<(bool, u64)>>,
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

/// 测试用 ctx（替身都不读存储）
fn test_ctx() -> RequestContext {
    RequestContext::new(None, None)
}

/// 一台“耳槽位 + 写端句柄 + 计数 ASR + 记录出口”的全替身
struct Harness {
    slot: Arc<VoiceEarSlot>,
    dao: Arc<CountingAsrDao>,
    sink: Arc<RecordingSink>,
}

fn harness() -> Harness {
    let dao = Arc::new(CountingAsrDao::new());
    let sink = Arc::new(RecordingSink::new());
    let (slot, _handle) = VoiceEarSlot::new(
        "voice-test",
        test_ctx(),
        dao.clone(),
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    slot.set_sink(sink.clone());
    Harness { slot, dao, sink }
}

impl Harness {
    /// 推一帧并消费切出来的全部段（`emit_frames = true`，与通话期一致）
    async fn push_and_consume(&self, bytes: &[u8], now_ms: i64) -> usize {
        let segments = self.slot.push_audio(bytes, now_ms);
        let count = segments.len();
        for segment in segments {
            self.slot.consume_segment(segment, true).await;
        }
        count
    }
}

// ==================== C5-1：服务端切句三条兜底（Segmenter 原判据） ====================

#[test]
fn c5_1_max_duration_does_not_cut_before_threshold() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    let before = segmenter.push(&fill(64), MAX_SEGMENT_MS - 1);
    assert!(before.segments.is_empty(), "29_999 ms 不得切段（阴性对照）");
    assert!(before.forced_cut_reason.is_none());
    assert_eq!(segmenter.buffered(), 68, "开段 4 + 填充 64 都还在缓冲里");
}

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

#[test]
fn c5_1_max_bytes_cuts_with_synthetic_bytes() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(0), 0);
    let cut = segmenter.push(&fill(MAX_SEGMENT_BYTES - MAGIC.len()), 1);
    assert_eq!(cut.segments.len(), 1, "5 MB 到点必须切");
    assert_eq!(cut.forced_cut_reason, Some("max_bytes"));
    assert_eq!(
        cut.segments[0].bytes.len(),
        MAX_SEGMENT_BYTES,
        "切出的段是整整 5 MB"
    );
}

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

#[test]
fn r9_a1_new_magic_is_boundary_but_offset_zero_is_not() {
    let mut segmenter = Segmenter::new();
    let mut two = webm_chunk(16);
    two.extend_from_slice(&webm_chunk(24));
    let out = segmenter.push(&two, 0);
    assert_eq!(out.segments.len(), 1, "只应切出一段（第二个魔数才是边界）");
    assert_eq!(out.segments[0].bytes.len(), 20, "第一段 = 4 + 16");
    assert_eq!(segmenter.buffered(), 28, "第二段留在缓冲里 = 4 + 24");
    assert!(segmenter.has_header(), "残余本身以魔数开头");
}

#[test]
fn r9_a1_cluster_id_is_never_a_boundary() {
    let mut segmenter = Segmenter::new();
    let mut chunk = webm_chunk(8);
    for _ in 0..3 {
        chunk.extend_from_slice(&orphan_cluster(8));
    }
    let out = segmenter.push(&chunk, 0);
    assert!(
        out.segments.is_empty(),
        "Cluster ID 不是段边界 ⇒ 一个切点都不该有"
    );
}

#[test]
fn r9_a1_magic_split_across_frames_is_detected() {
    let mut segmenter = Segmenter::new();
    segmenter.push(&webm_chunk(8), 0);
    let first = segmenter.push(&MAGIC[..2], 10);
    assert!(first.segments.is_empty(), "魔数还不完整，不该切");
    let second = segmenter.push(&[MAGIC[2], MAGIC[3], 0xab], 20);
    assert_eq!(second.segments.len(), 1, "补齐 4 字节后必须认出边界");
    assert_eq!(second.segments[0].bytes.len(), 12, "第一段 = 4 + 8");
}

// ==================== C5-2：interim / final 两段式（改打 VoiceEarSlot） ====================

/// 一段终稿只产出一次「终稿文本」（interim 只是帧、不是 Utterance）
#[tokio::test]
async fn c5_2_interim_precedes_final_and_returns_final_text_once() {
    prepare().await;
    let h = harness();

    let mut two = webm_chunk(16);
    two.extend_from_slice(&webm_chunk(16));
    let segments = h.slot.push_audio(&two, 0);
    assert_eq!(segments.len(), 1, "第一个魔数是切点，切出一段");
    let text = h
        .slot
        .consume_segment(segments.into_iter().next().unwrap(), true)
        .await;

    assert_eq!(h.dao.calls(), 1, "一段只发起一次上游调用");
    assert_eq!(
        h.sink.provisional_seq(),
        vec![true, false],
        "调用序必须 == [interim, final]"
    );
    let raw = h.sink.raw();
    assert_eq!(raw.len(), 2);
    assert!(raw[0].contains("\"provisional\":true"), "首帧是预告");
    assert!(raw[1].contains("\"provisional\":false"), "次帧是终稿");
    assert_eq!(text.as_deref(), Some("转写1"), "终稿文本 = 本段 ASR 结果");
}

/// 多段：每段各有一次 interim + 一次 final，段号递增
#[tokio::test]
async fn c5_2_each_segment_emits_interim_then_final_with_increasing_segment_seq() {
    prepare().await;
    let h = harness();

    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    let segments = h.slot.push_audio(&three, 0);
    assert_eq!(segments.len(), 2, "两个魔数边界 = 两个切点");
    for segment in segments {
        let text = h.slot.consume_segment(segment, true).await;
        assert!(text.is_some());
    }

    assert_eq!(h.dao.calls(), 2, "两个完整段 ⇒ 两次上游");
    assert_eq!(
        h.sink.provisional_seq(),
        vec![true, false, true, false],
        "每段都是 interim 后紧接 final"
    );
    assert_eq!(h.sink.segment_seq(), vec![1, 1, 2, 2], "段号 1、2 递增");
}

// ==================== C5-3：音频帧走二进制，不做内联文本编码 ====================

#[test]
fn c5_3_audio_frame_path_has_no_inline_text_encoding() {
    let source = include_str!("call_session.rs");
    let hits = source.matches("base64").count();
    assert_eq!(
        hits, 0,
        "音频帧必须走二进制（on_binary）；call_session.rs 内不得出现 base64，实测 {hits} 处"
    );
}

/// 阳性对照：WS 管道把二进制帧原样送进耳专属通道（不是文本通道）
#[tokio::test]
async fn c5_3_audio_frames_arrive_as_binary_on_ear_channel() {
    prepare().await;
    let dao = Arc::new(CountingAsrDao::new());
    let (slot, handle) = VoiceEarSlot::new(
        "voice-1",
        test_ctx(),
        dao,
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    let mut rx = slot.take_receiver().expect("读端只取一次");
    let pipe = CallWsPipe::new(
        test_ctx(),
        "agent-1".to_string(),
        handle,
        None,
        Arc::new(|| 0),
    );
    pipe.on_binary(webm_chunk(16), noop_tx()).await.unwrap();

    match rx.recv().await {
        Some(VoiceInput::Audio { bytes, now_ms }) => {
            assert_eq!(bytes.len(), 20, "二进制帧原样过通道（4 魔数 + 16 填充）");
            assert_eq!(now_ms, 0);
        }
        _ => panic!("期望 VoiceInput::Audio，实际不是"),
    }
}

// ==================== C5-4：段级调上游计数 ====================

#[tokio::test]
async fn c5_4_calls_equal_cut_points_without_residual() {
    prepare().await;
    let h = harness();

    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    let consumed = h.push_and_consume(&three, 0).await;

    assert_eq!(consumed, 2, "判出 2 个切点");
    assert_eq!(h.slot.stats().segments_cut(), 2);
    assert_eq!(h.dao.calls(), 2, "calls == 切点数");
    assert_eq!(h.slot.stats().asr_calls(), 2);
    assert_eq!(h.dao.sizes(), vec![12, 12], "两段各 4 + 8 字节");
}

#[tokio::test]
async fn c5_4_tail_flush_adds_one_call_and_does_not_emit_frames() {
    prepare().await;
    let h = harness();

    let mut three = webm_chunk(8);
    three.extend_from_slice(&webm_chunk(8));
    three.extend_from_slice(&webm_chunk(8));
    h.push_and_consume(&three, 0).await;
    assert_eq!(h.dao.calls(), 2, "推入阶段 2 次");

    let tail = h.slot.take_tail().expect("残余应能取走");
    let text = h.slot.consume_segment(tail, false).await;
    assert_eq!(h.dao.calls(), 3, "尾部残余 ⇒ N + 1");
    assert_eq!(text.as_deref(), Some("转写3"));
    assert_eq!(
        h.sink.raw().len(),
        4,
        "尾部 flush 不发帧：只保留推入阶段 2 段 × 2 帧 = 4"
    );
    h.slot.set_phase(CallPhase::Ended);
    assert_eq!(h.slot.phase(), CallPhase::Ended);
}

#[tokio::test]
async fn r11_orphan_cluster_is_merged_not_skipped() {
    prepare().await;
    let h = harness();

    let mut one = webm_chunk(8);
    one.extend_from_slice(&webm_chunk(8));
    h.push_and_consume(&one, 0).await;
    assert_eq!(h.dao.calls(), 1);
    assert_eq!(h.slot.stats().segments_skipped(), 0, "正常段不被跳");

    // 孤立 Cluster 不是边界 ⇒ 并入当前段，不会单独送 ⇒ 也不产生 skip
    h.push_and_consume(&orphan_cluster(16), 10).await;
    assert_eq!(h.dao.calls(), 1, "并入段内，不额外调上游");
    assert_eq!(h.slot.stats().segments_skipped(), 0);
}

#[test]
fn c5_4_gate_only_blocks_unknown_container() {
    let mp3 = mp3_chunk(16);
    let (format, mime) = crate::pkg::adapter::audio::sniff_audio_container(&mp3);
    assert_eq!(format, "mp3", "mp3 是已知容器");
    assert_eq!(mime, "audio/mpeg");
    assert_ne!(format, "unknown", "守门判据是 == unknown 才跳，mp3 不跳");

    let orphan = orphan_cluster(16);
    let (orphan_format, _) = crate::pkg::adapter::audio::sniff_audio_container(&orphan);
    assert_eq!(
        orphan_format, "unknown",
        "孤立 Cluster 首字节 1f43b675 不命中任何魔数"
    );
}

#[test]
fn c5_4_skipped_counter_exists_and_starts_at_zero() {
    let stats = CallStats::default();
    assert_eq!(stats.segments_skipped(), 0);
    assert_eq!(stats.segments_cut(), 0);
    assert_eq!(stats.asr_calls(), 0);
}

#[tokio::test]
async fn c5_4_residual_without_header_is_not_sent_on_close() {
    prepare().await;
    let h = harness();

    h.push_and_consume(&webm_chunk(0), 0).await;
    h.push_and_consume(&fill(64), MAX_SEGMENT_MS).await;
    assert_eq!(h.dao.calls(), 1, "强制切出的段正常送");

    h.slot.push_audio(&orphan_cluster(16), MAX_SEGMENT_MS + 10);
    assert_eq!(h.dao.calls(), 1, "无 Header 的字节不触发上游");

    // 无 Header 的残余 take_tail 为 None（不可送上游）
    assert!(h.slot.take_tail().is_none(), "无 Header 残余不构成段");
    assert_eq!(h.slot.stats().asr_calls(), 1);
}

// ==================== R9 A-2 / R11：残余与守门 ====================

#[test]
fn r9_a2_residual_overflow_is_dropped_without_call() {
    let mut segmenter = Segmenter::new();
    let first = segmenter.push(&orphan_cluster(8), 0);
    assert_eq!(first.dropped_residual_bytes, 0, "还没超限，先留着等魔数");
    assert_eq!(segmenter.buffered(), 12);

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
        "前置阳性：至少要切出 2 段，实测 {} 段",
        out.segments.len()
    );
    for (index, segment) in out.segments.iter().enumerate() {
        assert!(
            segment.bytes.starts_with(&MAGIC),
            "第 {index} 段必须以 EBML 魔数开头"
        );
    }
}

/// 段首 unknown ⇒ 跳过 + 不调上游（白盒直调 `consume_segment`）
#[tokio::test]
async fn r11_segment_gate_skips_unknown_container_without_upstream_call() {
    prepare().await;
    let h = harness();

    let ok = h
        .slot
        .consume_segment(
            Segment {
                bytes: webm_chunk(8),
                started_ms: 0,
            },
            false,
        )
        .await;
    assert_eq!(
        ok.as_deref(),
        Some("转写1"),
        "前置阳性：合法段真发起上游调用"
    );
    assert_eq!(h.slot.stats().asr_calls(), 1);
    assert_eq!(h.slot.stats().segments_cut(), 1);
    assert_eq!(h.slot.stats().segments_skipped(), 0);

    let skipped = h
        .slot
        .consume_segment(
            Segment {
                bytes: orphan_cluster(16),
                started_ms: 0,
            },
            false,
        )
        .await;
    assert!(skipped.is_none(), "被跳过的段不产出文本");

    let stats = h.slot.stats();
    assert_eq!(stats.segments_cut(), 2, "segments_cut = 判出的切点数");
    assert_eq!(stats.asr_calls(), 1, "被跳过的段不得发起上游调用");
    assert_eq!(stats.segments_skipped(), 1, "跳过计数 +1");
    assert_eq!(h.dao.calls(), 1, "替身侧同样只有一次真实调用");
}

#[tokio::test]
async fn r11_residual_overflow_keeps_call_count_flat() {
    prepare().await;
    let h = harness();

    h.push_and_consume(&webm_chunk(0), 0).await;
    h.push_and_consume(&fill(64), MAX_SEGMENT_MS).await;
    assert_eq!(
        h.slot.stats().asr_calls(),
        1,
        "前置阳性：强制切出的段发一次上游"
    );
    assert_eq!(h.dao.calls(), 1);

    h.slot.push_audio(&fill(16), MAX_SEGMENT_MS);
    assert_eq!(h.slot.stats().residual_dropped(), 0, "残余未到 30 s 不得丢");

    h.slot.push_audio(&fill(16), MAX_SEGMENT_MS * 2);
    assert_eq!(h.slot.stats().residual_dropped(), 1, "残余超限丢弃 +1");
    assert_eq!(h.slot.stats().asr_calls(), 1, "丢弃不得调上游");
    assert_eq!(h.dao.calls(), 1);
}

// ==================== 阶段 / 控制帧 ====================

#[tokio::test]
async fn phase_reaches_ended_after_close_and_listening_on_audio() {
    prepare().await;
    let h = harness();

    assert_eq!(h.slot.phase(), CallPhase::Idle, "初始 idle");
    h.slot.push_audio(&webm_chunk(8), 0);
    assert_eq!(h.slot.phase(), CallPhase::Listening, "收帧后 listening");
    h.slot.set_phase(CallPhase::Ended);
    assert_eq!(h.slot.phase(), CallPhase::Ended, "挂断后 ended");
    assert_eq!(CallPhase::Thinking.as_str(), "thinking");
    assert_eq!(CallPhase::Speaking.as_str(), "speaking");
}

/// `vad_start` 经通道交给槽位 ⇒ 连续有声阈值生效
#[tokio::test]
async fn vad_start_control_marks_continuous_voice_clock() {
    prepare().await;
    let h = harness();
    h.slot.push_audio(&webm_chunk(0), 0);
    h.slot.handle_control(AudioControlFrame::VadStart, 1_000);
    h.push_and_consume(&fill(32), 1_000 + MAX_CONTINUOUS_VOICE_MS)
        .await;
    assert_eq!(h.dao.calls(), 1, "连续有声到阈值 ⇒ 切段并送上游");
}

// ==================== C5-5：转写不再直接落 message（口径随 T9 更新） ====================

/// T9 起：WS 通话链路的转写**不落 message**（变成 `Utterance` → 大脑 Final 提交点落两条）
///
/// 旧断言「子树内 `deliver_transcript_message(` 恰 3 处」随语义更新：通话链路 0 处，
/// `asr.rs` 仍是 HTTP 语音消息的唯一落库入口（1 调用 + 1 定义）。
#[test]
fn c5_5_voice_call_path_never_persists_transcript_directly() {
    let asr = include_str!("asr.rs");
    let call_session = include_str!("call_session.rs");
    let state = include_str!("../../service/domain/runtime/soma_business/voice/state.rs");
    let ear = include_str!("../../service/domain/runtime/soma_business/voice/ear.rs");

    let count_in = |source: &str| source.matches("deliver_transcript_message(").count();
    assert_eq!(
        count_in(call_session),
        0,
        "call_session.rs 不得落 transcript message"
    );
    assert_eq!(count_in(state), 0, "耳槽位不得落 transcript message");
    assert_eq!(count_in(ear), 0, "耳会话不得落 transcript message");
    assert_eq!(
        count_in(asr),
        2,
        "asr.rs：1 调用 + 1 定义（HTTP 语音消息入口不变）"
    );

    for source in [call_session, state, ear] {
        assert_eq!(
            source.matches("deliver_transcript(").count(),
            0,
            "通话链路不得直调桥的落库方法（转写只走 Utterance）"
        );
    }
}

/// WS 入口确实接到了耳（不是旧的 CallSession 状态机）
#[test]
fn c5_5_ws_entry_opens_voice_ear_and_forwards_frames() {
    let source = include_str!("call_session.rs");
    assert!(
        source.contains("open_voice_ear("),
        "WS 入口必须装配耳器官（open_voice_ear）"
    );
    assert!(
        source.contains("VoiceEarHandle"),
        "WS 入口持有耳写端句柄（音频经专属通道进耳）"
    );
    assert!(
        !source.contains("struct CallSession"),
        "旧 CallSession 状态机已迁入耳，不应留在 handler 层"
    );
}

// ==================== 参数解析 / 错误形状 ====================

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

// ==================== WS 管道（CallWsPipe）====================

/// 控制帧严格键集：解码失败不吞错、且**不转发给耳**
#[tokio::test]
async fn control_frame_decode_error_is_not_swallowed_and_not_forwarded() {
    prepare().await;
    let dao = Arc::new(CountingAsrDao::new());
    let (slot, handle) = VoiceEarSlot::new(
        "voice-1",
        test_ctx(),
        dao,
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    let mut rx = slot.take_receiver().expect("读端只取一次");
    let pipe = CallWsPipe::new(
        test_ctx(),
        "agent-1".to_string(),
        handle,
        None,
        Arc::new(|| 0),
    );

    let action = pipe
        .on_frame(r#"{"kind":"hangup"}"#.to_string(), noop_tx())
        .await;
    assert_eq!(action, FrameAction::Continue, "连接继续");
    pipe.on_frame(
        r#"{"kind":"vad_start","data_base64":"SUQz"}"#.to_string(),
        noop_tx(),
    )
    .await;
    assert!(
        rx.try_recv().is_err(),
        "被拒的控制帧不得转发给耳（严格键集是唯一 enforcement point）"
    );

    // 阳性对照：合法帧确实进通道
    pipe.on_frame(r#"{"kind":"vad_start"}"#.to_string(), noop_tx())
        .await;
    match rx.try_recv() {
        Ok(VoiceInput::Control { frame, .. }) => {
            assert_eq!(frame, AudioControlFrame::VadStart)
        }
        _ => panic!("合法控制帧应转发到耳"),
    }
}

/// 挂断：`on_closed` 向耳发 `Close`，且幂等（第二次不重复发）
#[tokio::test]
async fn on_closed_sends_close_once_and_is_idempotent() {
    prepare().await;
    let dao = Arc::new(CountingAsrDao::new());
    let (slot, handle) = VoiceEarSlot::new(
        "voice-1",
        test_ctx(),
        dao,
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    let mut rx = slot.take_receiver().expect("读端只取一次");
    // 注入「已被新通话顶替」的读取口：本用例只打「Close 发一次 + 幂等」，
    // 不触 reflex 退出（那条在 voice_tests.rs 的 sqlx 用例里打）。
    let pipe = CallWsPipe::new(
        test_ctx(),
        "agent-1".to_string(),
        handle,
        None,
        Arc::new(|| 0),
    )
    .with_current_voice_probe(Arc::new(|_| Some("voice-new".to_string())));

    pipe.on_closed().await;
    assert!(
        matches!(rx.try_recv(), Ok(VoiceInput::Close)),
        "第一次必发 Close"
    );
    pipe.on_closed().await;
    assert!(rx.try_recv().is_err(), "第二次幂等：不得重复发 Close");

    // 关闭后的二进制帧直接丢弃（不再进通道）
    pipe.on_binary(webm_chunk(8), noop_tx()).await.unwrap();
    assert!(rx.try_recv().is_err(), "已挂断后音频帧不再转发");
}

/// `on_connected` 注入文本帧出口（SetSink 进通道）
#[tokio::test]
async fn on_connected_injects_frame_sink_into_ear() {
    prepare().await;
    let dao = Arc::new(CountingAsrDao::new());
    let (slot, handle) = VoiceEarSlot::new(
        "voice-1",
        test_ctx(),
        dao,
        Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        8,
    );
    let mut rx = slot.take_receiver().expect("读端只取一次");
    let pipe = CallWsPipe::new(
        test_ctx(),
        "agent-1".to_string(),
        handle,
        None,
        Arc::new(|| 0),
    );
    pipe.on_connected(noop_tx()).await;
    assert!(
        matches!(rx.try_recv(), Ok(VoiceInput::SetSink(_))),
        "on_connected 注入 sink"
    );
}

// ==================== 空帧出口替身 ====================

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

// ==================== R16-3：ASR 超时上界（改打 VoiceEarSlot + 新落点源码断言） ====================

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

/// R16-3：`consume_segment` 的上游调用有显式短超时上界；超时后不产出文本、终态位照置
#[tokio::test]
async fn r16_3_asr_timeout_returns_fast_and_yields_no_text() {
    prepare().await;
    let dao = Arc::new(NeverReturningAsrDao::new());
    let (slot, _handle) = VoiceEarSlot::new(
        "voice-1",
        test_ctx(),
        dao.clone(),
        Duration::from_millis(50),
        8,
    );

    // 尾段（唯一要送上游的那一段）
    slot.push_audio(&webm_chunk(8), 0);
    let tail = slot.take_tail().expect("残余可切为尾段");
    assert_eq!(slot.stats().asr_calls(), 0, "前置：尚未发起上游调用");

    let started = std::time::Instant::now();
    let text = tokio::time::timeout(Duration::from_secs(5), slot.consume_segment(tail, false))
        .await
        .expect("consume_segment 必须在 5 s 看门狗内返回：返回不了 = 超时上界没生效");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "注入 50 ms 应立即返回，实测 {elapsed:?}（若接近 15 s ⇒ asr_timeout 没走构造参数）"
    );
    assert!(text.is_none(), "超时不产出文本（不产出 Utterance）");
    assert_eq!(dao.calls(), 1, "只发起一次上游调用（不重试）");
    assert_eq!(slot.stats().asr_calls(), 1);
    assert_eq!(
        slot.phase(),
        CallPhase::Idle,
        "超时后回到 Idle（终态位由会话置）"
    );
}

/// R16-3 续：超时分支的留痕与「不产出 / 不重试」在源码层可核（落点已迁到 `voice/state.rs`）
#[test]
fn r16_3_timeout_branch_logs_once_and_does_not_persist() {
    let src = include_str!("../../service/domain/runtime/soma_business/voice/state.rs");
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
        "超时分支必须恰打一次日志（加第二条留痕要显式改这条断言）"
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

// ==================== F2：WS 断开收尾 reflex 的判据（纯函数 + 源码接线） ====================

/// F2-B2 判据真值表：只有「未作废 + 当前锚对上」才算本次通话仍在生效
#[test]
fn f2_call_still_current_truth_table() {
    use super::call_still_current;

    // 正常现场：槽位未作废、当前在途 voice_id 就是本次
    assert!(call_still_current("v1", false, Some("v1")));
    // 无在途槽位（OrganismHost 无实例）：残留 reflex 正是要清的对象
    assert!(call_still_current("v1", false, None));
    // 被新通话顶替（当前在途是另一个 voice_id）
    assert!(!call_still_current("v1", false, Some("v2")));
    // 槽位已 retired（被顶替 / 作废；同一 voice_id 重连也走这条）
    assert!(!call_still_current("v1", true, Some("v1")));
    assert!(!call_still_current("v1", true, None));
}

/// F2 源码接线：`on_closed` 里必须真的调了 reflex 退出，且 `ear.close()` 失败不再早退
#[test]
fn f2_on_closed_calls_exit_reflex_and_does_not_early_return_on_close_error() {
    let source = include_str!("call_session.rs");
    assert!(
        source.contains("voice_call_ws_closed_exit_reflex"),
        "收尾留痕事件名必须可 grep（带 changed / superseded 字段）"
    );
    assert!(
        source.contains("domain().exit_reflex("),
        "WS 断开必须走 domain().exit_reflex（幂等源唯一）"
    );

    let start = source
        .find("async fn on_closed(&self)")
        .expect("on_closed 必须存在");
    let body = &source[start..];
    let close_err = body
        .find("Err(error) => log_warn!(")
        .expect("ear.close 失败分支必须存在");
    let exit_call = body
        .find("self.exit_reflex_on_close(&voice_id).await")
        .expect("ear.close 之后必须调用 reflex 收尾");
    assert!(
        exit_call > close_err,
        "reflex 收尾必须在 ear.close 失败分支之后（顺序：先 Close，再清 reflex）"
    );
    // 失败分支到 reflex 收尾之间不得出现 `return`（早退会让 reflex 残留）
    assert!(
        !body[close_err..exit_call].contains("return"),
        "ear.close 失败分支不得 return 早退（耳已退出恰是要清 reflex 的现场）"
    );
}
