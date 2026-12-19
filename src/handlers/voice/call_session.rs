//! Handler: `GET /api/v1/voice/call/ws` —— 语音通话 WS 会话（C5）
//!
//! # 为什么落在 handler 层，而不是 `pkg::ws`
//!
//! `pkg/ws/mod.rs` 模块文档明写「**不含任何业务语义**」（不知道飞书 / 联邦）。而
//! `call_id` / `project_id` / `task_id` 是 C4 在 **handler 层**造出来的概念
//! （`call.rs:78` 的 `call_id` 恒等于通话任务 ID）。把它们塞进 `pkg::ws` 就是往
//! 通用组件里灌业务语义，下一个用户（图像 / 视频 WS）会被迫继承通话概念。
//!
//! 先例：`handlers/organization/links/federation_ws.rs:76` 也是「handler 层实现
//! `WsServerHandler`，upgrade 闭包内 new 一份」——本单与它同形。
//!
//! # 服务端自持终止条件（红线 1）
//!
//! 切句的三个终止条件**全部由服务端判定**，不依赖客户端说「说完了」：
//!
//! | 兜底 | 阈值 | 判据 |
//! |---|---|---|
//! | 最大缓冲时长 | 30 s | `now_ms - seg_started_ms >= 30_000` |
//! | 最大字节数 | 5 MB | `buffer.len() >= 5 * 1024 * 1024` |
//! | 连续有声 | 20 s | `now_ms - vad_started_ms >= 20_000` |
//!
//! 三条都是**懒检查**：只在帧入口判（不引入 tokio 定时器）。理由是定时器会造出第二个
//! 时钟源，让「注入 `now_ms`」这条离线可测性纪律同时失效。代价已如实登记为已知边界：
//! 客户端停发后不会自己切，靠 `on_closed` 的尾部 flush 兜（R9 A-6 裁定取「尽力切」）。
//!
//! # 段边界：只认新 EBML 魔数
//!
//! ⚠️ **禁止**用 Cluster ID `1f 43 b6 75` 当段边界。2026-12-13 实测（真 WebM，
//! 107,814 B）：`1a 45 df a3` 整文件只出现 **1 次**（offset 0），`1f 43 b6 75`
//! 出现 **6 次**。用 Cluster ID 在 timeslice 形态下会切出 6 个假边界——单测自造帧
//! 全绿、真机全瞎。段边界只认 `1a 45 df a3`，且**排除缓冲偏移 0**：那是段自己的
//! EBML Header，不是「下一段开始了」。
//!
//! 实证：`ffmpeg -f segment -reset_timestamps 1` 产出的每片自包含 WebM，
//! `magic_count == 1` 且**位于第 0 字节**。不排除偏移 0，每段自己就判出一个边界，
//! 上游调用数直接翻倍。
//!
//! # 段首守门：未知容器一律不许送 ASR
//!
//! `sniff_audio_container` 的哨兵 `("unknown", _)` 命中 ⇒ **不调上游**、落
//! `asr_segment_skipped reason=unknown_container bytes=N` 的 warn、继续下一段。
//!
//! 这条与分支判定**正交**：无论客户端每段自包含（网页端）还是单一连续采集（移动端
//! 降级），未知容器都在本侧被拦下。分支 1（服务端切 timeslice）判死的根因正是它——
//! 孤立 Cluster 首字节 `1f 43 b6 75` 不命中任何魔数 ⇒ 本侧在**发出前**就会把
//! `format="unknown"` 写进协议必填字段 ⇒ 下游接不接受根本不构成变量。
//!
//! # 残余缓冲也有上界（R9 A-2）
//!
//! 强制切段之后剩下的字节若不以魔数开头，它就是「等下一个 Header 的残余」：
//! 等到了就丢掉残余、从魔数起开新段；**等不到也走同一套 30 s / 5 MB 判定，超限即丢弃
//! 并 `warn` 留痕（不计数、不调上游）**。理由：必然被判 unknown 的调用无价值，且会
//! 污染 C5-4 的计数。这正是「C6 未实现 vad_end 后重启采集」时的真机形态。
//!
//! # interim / final 两段式
//!
//! C3 已裁定 `stream=true` 不通 ⇒ interim 由服务端在整段 ASR 返回后拆两发：
//!
//! ```text
//! {"kind":"transcript","segment":1,"call":1,"provisional":true, "text":"..."}  ← 可能被替换
//! {"kind":"transcript","segment":1,"call":1,"provisional":false,"text":"..."}  ← 终稿
//! ```
//!
//! 契约（R1 写死）：**interim 0..N 次 + final 恰 1 次，final 之后不得再出现 interim**。
//! `provisional` 是给前端区分「预告」与「终稿」的判别字段——将来接真流式时前端不必
//! 返工，靠的就是它现在就有值。
//!
//! **只有 final 落 message**；interim 零落库、零注入。落库点唯一（两入口共用
//! `asr` 模块里那个函数，本单只把它提权成 crate 可见，不复制实现）。
//!
//! # 音频帧走二进制
//!
//! 音频字节只走 `WsServerHandler::on_binary`（C1 的二进制通路），**不做文本内联编码**。
//! 控制帧走 `on_frame` 的严格键集解码（`decode_control_frame_bytes` 是唯一
//! enforcement point）。两条通路在类型层就分开：控制帧三变体全空字段，字节在类型
//! 定义层无从出现。
//!
//! # vad 一帧两消费，顺序固定（R7-B）
//!
//! ① 先 `bridge.handle_control_frame` 保既有 `vad_*` 计数语义零回退
//! ② 再交本会话判切点。桥侧与会话侧**互不短路**：`handle_control_frame` 返回
//! `ControlOutcome` 而非 `Result`（没有 `Err` 可吞），本侧判定只依赖帧种类与注入时钟。
//! `decode_control_frame_bytes` 失败仍走既有 `Err` 路径留痕，不因本会话要消费而吞错。
//!
//! # `on_closed` 的尾部 flush（R9 A-6 终裁）
//!
//! 取「**尽力切 + 调一次 ASR + 落库一次**」一支，不取「直接丢弃」：detached spawn 会让
//! 单测抓不到尾部 flush，证据链断，代价大于收益。三条约束同时成立才允许直 await：
//! ① 单次、无重试、无循环；② 落库失败只 `warn` 不重试；③ 其中不得 `send_binary`。
//! 本实现进一步收紧：**尾部 flush 完全不发帧**——`server.rs:143` 的 `tx.close().await`
//! 先于 `:146` 的 `on_closed()`，写端已关，发也发不出去，只会制造假 warn 噪音。
//!
//! # 幂等（挂断双触发，R9 A-9）
//!
//! 权威挂断是 `on_closed()` + HTTP `/voice/call/end`，二者可能双触发。本会话用
//! `ended: AtomicBool` 做一次性收尾：第二次 `on_closed` 直接返回，不做第二次上游调用。
//! `already_ended` **不进响应体**——不动 C4 刚定的 `CallEndResponse` 契约，也不新建
//! 进程内 Registry。

use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::sniff_audio_container;
use crate::pkg::adapter::audio_control::AudioControlFrame;
use crate::pkg::adapter::audio_control::decode_control_frame_bytes;
use crate::pkg::ws::FrameAction;
use crate::pkg::ws::FrameTx;
use crate::pkg::ws::WsServerHandler;
use crate::service::dao::audio::AsrDao;
use crate::service::domain::runtime::reflex_audio_bridge::ReflexAudioBridge;
use async_trait::async_trait;
use axum::Extension;
use axum::Json;
use axum::extract::Query;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use common::api::ApiResponse;
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::timeout;

/// 单段最大缓冲时长（毫秒）：到点强制切（服务端自持，不依赖客户端）
pub const MAX_SEGMENT_MS: i64 = 30_000;

/// `on_closed` 内单次 ASR 调用的显式短超时上界（R16-3）
///
/// # 为什么必须有上界
///
/// `on_closed` 由 `pkg::ws::serve` 收尾段**直接 await**（`server.rs:146`，无任何外层超时），
/// 而 `consume_segment` 会打一次真上游。没有上界 ⇒ 上游挂死即把 `serve` 的返回路径
/// 一起挂死。`DEFAULT_AUDIO_TIMEOUT_MS`（30 s）是**传输层**超时，不是**收尾预算**，
/// 两者不是同一件事（`kn_01a269334dde7a01ab986c5ecee311f4`：超时语义随消费形态分裂）。
///
/// # 15 s 这个数怎么来的（2026-12-13 真端点实测）
///
/// 单次 ASR 耗时跨度 **0.26 s ~ 11.72 s**（九格探针，18 次调用）。15 s ≈ 最慢一次的
/// 1.28 倍；取 8 s 会被 11.72 s 那次真击穿。⇒ `serve` 返回被阻塞的最坏时长
/// ≈ **15 s + 一次落库耗时**。
///
/// # 为什么是构造参数而不是硬编码
///
/// 硬编码常量 = 不可测的常量：用例无法把 15 s 压到 50 ms，超时分支就永远走不到、
/// 「超时后仍置终态位」这条断言无处安放。⇒ 字段注入，生产传本常量，用例注任意值。
pub const DEFAULT_ASR_TIMEOUT_MS: u64 = 15_000;
/// 单段最大字节数：到点强制切。
///
/// ⚠️ **真机不可达，是防失控保险条件**：2026-12-13 实测 4,227 B/s ⇒ 5 MB ≈ 1,240 s，
/// 30 s 时长阈值恒先到。保留它是为了防「时长判定被绕过 / 巨帧一次性灌入」这类失控形态。
pub const MAX_SEGMENT_BYTES: usize = 5 * 1024 * 1024;
/// 连续有声阈值（毫秒）：`vad_start` 到当前帧的服务端墙钟跨度超它即强制切
///
/// ⚠️ 语义退化已如实登记：这是**服务端墙钟跨度**，不是逐帧 VAD 概率累计。
pub const MAX_CONTINUOUS_VOICE_MS: i64 = 20_000;

/// EBML / WebM 魔数（段边界**唯一**判据）
const EBML_MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// 会话状态（状态机；`Ended` 为终态）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    /// 空闲（无在飞段）
    Idle,
    /// 收音频中（缓冲有内容）
    Listening,
    /// 等上游转写
    Thinking,
    /// 下发转写（interim / final）
    Speaking,
    /// 挂断终态
    Ended,
}

impl CallPhase {
    /// 日志 / 断言用的取值
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listening => "listening",
            Self::Thinking => "thinking",
            Self::Speaking => "speaking",
            Self::Ended => "ended",
        }
    }
}

/// 切出的一段音频
#[derive(Debug, Clone)]
pub struct Segment {
    /// 段字节
    pub bytes: Vec<u8>,
    /// 段起点（服务端注入时钟毫秒）
    pub started_ms: i64,
}

/// 文本帧出口
///
/// 抽象成 trait 而不是直接持 `Arc<dyn FrameTx>`：`on_connected` 才拿到 tx，
/// 会话构造时还没有；更要紧的是**离线单测要能记录调用序**（C5-2 的判据载体）。
#[async_trait]
pub trait CallFrameSink: Send + Sync {
    /// 发一帧文本；`Err` 表示写端已关 / 发送失败（调用方只留痕，不重试）
    async fn send_text(&self, text: String) -> Result<()>;
}

/// 生产实现：转发到 `pkg::ws` 的帧句柄
struct FrameTxSink {
    tx: Arc<dyn FrameTx>,
}

#[async_trait]
impl CallFrameSink for FrameTxSink {
    async fn send_text(&self, text: String) -> Result<()> {
        self.tx.send_text(text).await
    }
}

/// 落库出口（**唯一**落库路径的抽象）
///
/// 生产实现直接调 `asr` 模块里那个 `pub(crate)` 函数（两入口共用同一函数，不造第二处
/// 落库点）。抽象它的唯一理由是离线可测：C5-2 要断言的「interim 之后 message 数 == 0；
/// final 之后 == 1」在无 DB 的用例里只能靠替身计数表达。
#[async_trait]
pub trait TranscriptDeliverer: Send + Sync {
    /// 落一条转写；返回 `(message_id, injected)`
    async fn deliver(&self, text: &str) -> (Option<String>, bool);
}

/// 生产实现：转发到 `asr` 模块的共用落库函数
struct BridgeDeliverer {
    bridge: Option<Arc<ReflexAudioBridge>>,
    ctx: RequestContext,
    agent_id: String,
    call_context: Option<(String, String)>,
}

#[async_trait]
impl TranscriptDeliverer for BridgeDeliverer {
    async fn deliver(&self, text: &str) -> (Option<String>, bool) {
        super::asr::deliver_transcript_message(
            self.bridge.as_deref(),
            &self.ctx,
            &self.agent_id,
            text,
            self.call_context.as_ref(),
        )
        .await
    }
}

/// 会话计数（C5-1 / C5-4 的断言对象）
#[derive(Debug, Default)]
pub struct CallStats {
    /// 收到的二进制帧数
    frames_in: AtomicUsize,
    /// 收到的音频字节数
    bytes_in: AtomicUsize,
    /// 判出的切点段数（含被守门跳过的段）
    segments_cut: AtomicUsize,
    /// 因未知容器被跳过的段数（不计数上游调用）
    segments_skipped: AtomicUsize,
    /// 真正发起的上游 ASR 调用次数（C5-4 的唯一口径）
    asr_calls: AtomicUsize,
    /// 残余缓冲超限被丢弃的次数（不计数上游调用）
    residual_dropped: AtomicUsize,
}

impl CallStats {
    /// 收到的二进制帧数
    pub fn frames_in(&self) -> usize {
        self.frames_in.load(Ordering::SeqCst)
    }
    /// 收到的音频字节数
    pub fn bytes_in(&self) -> usize {
        self.bytes_in.load(Ordering::SeqCst)
    }
    /// 判出的切点段数
    pub fn segments_cut(&self) -> usize {
        self.segments_cut.load(Ordering::SeqCst)
    }
    /// 被守门跳过的段数
    pub fn segments_skipped(&self) -> usize {
        self.segments_skipped.load(Ordering::SeqCst)
    }
    /// 上游 ASR 调用次数
    pub fn asr_calls(&self) -> usize {
        self.asr_calls.load(Ordering::SeqCst)
    }
    /// 残余超限丢弃次数
    pub fn residual_dropped(&self) -> usize {
        self.residual_dropped.load(Ordering::SeqCst)
    }
}

/// 一次 `push` 的切分结果（**纯数据**：切句器零 IO、零日志，留痕由调用方按这里的
/// 判据名落，保证「判定」与「观测」不混在一个纯函数里）
///
/// `pub(crate)` 而非私有：`Segmenter::push` 是 crate 内可用的切句入口，
/// 返回类型必须同可见性，否则 rustc 报 `private_interfaces`。
pub(crate) struct CutOutcome {
    /// 本轮切出的完整段
    pub(crate) segments: Vec<Segment>,
    /// 本轮被丢弃的残余字节数（>0 ⇒ 调用方要落 warn，不调上游）
    pub(crate) dropped_residual_bytes: usize,
    /// 残余被丢弃的判据名（`max_bytes` / `max_duration` / `prefix_fragment`），无丢弃时为 `None`
    pub(crate) dropped_residual_reason: Option<&'static str>,
    /// 本次强制切段命中的判据名（`max_bytes` / `max_duration` / `continuous_voice`）
    pub(crate) forced_cut_reason: Option<&'static str>,
}

/// 切句缓冲（纯同步、零 IO；**锁内只跑它**）
pub struct Segmenter {
    /// 未切走的字节
    buffer: Vec<u8>,
    /// 下次扫描魔数的起点（跨帧拼接用：魔数可能被帧边界切断）
    next_search_from: usize,
    /// `buffer` 起点是否为段 Header（`true` = 可送 ASR；`false` = 等下一个魔数的残余）
    has_header: bool,
    /// 当前段起点（服务端时钟）
    seg_started_ms: Option<i64>,
    /// `vad_start` 时刻（连续有声判据起点）
    vad_started_ms: Option<i64>,
}

impl Segmenter {
    /// 新建（空缓冲）
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            next_search_from: 0,
            has_header: false,
            seg_started_ms: None,
            vad_started_ms: None,
        }
    }

    /// 当前缓冲字节数（内部与用例共用）
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// 缓冲起点是否为可送 ASR 的段 Header
    pub fn has_header(&self) -> bool {
        self.has_header
    }

    /// 记一次 `vad_start`（连续有声判据起点）
    pub fn mark_vad_start(&mut self, now_ms: i64) {
        self.vad_started_ms = Some(now_ms);
    }

    /// 记一次 `vad_end`（连续有声判据终点；**不切段**）
    pub fn mark_vad_end(&mut self) {
        self.vad_started_ms = None;
    }

    /// 追加字节并判切点（锁内唯一入口）
    ///
    /// 四步，顺序固定：
    /// 1. **残余等 Header**：缓冲没有 Header 时只在出现魔数后才开段（魔数前的碎片丢弃）
    /// 2. **新魔数 = 段边界**（跨帧拼接，排除缓冲偏移 0 那次命中）
    /// 3. **三条兜底强制切**（字节 / 时长 / 连续有声）
    /// 4. **残余上界**：等不到下一个魔数的残余也走同一套阈值，超限丢弃
    ///
    /// ⚠️ 本函数**零日志、零 IO**：命中哪条判据由 [`CutOutcome`] 的 reason 字段回给
    /// 调用方，由它在锁外留痕。「判定」与「观测」分开，纯函数才能被穷举断言。
    pub(crate) fn push(&mut self, bytes: &[u8], now_ms: i64) -> CutOutcome {
        let mut segments = Vec::new();
        let mut dropped_residual_bytes = 0usize;
        let mut dropped_residual_reason: Option<&'static str> = None;
        let mut forced_cut_reason: Option<&'static str> = None;

        if bytes.is_empty() {
            return CutOutcome {
                segments,
                dropped_residual_bytes,
                dropped_residual_reason,
                forced_cut_reason,
            };
        }
        self.buffer.extend_from_slice(bytes);

        // ── 1) 缓冲没有 Header：等魔数；魔数前的字节是本段之前的碎片 ──
        if !self.has_header {
            match find_ebml_magic(&self.buffer, 0) {
                Some(0) => {
                    self.has_header = true;
                    self.seg_started_ms = Some(now_ms);
                    self.next_search_from = EBML_MAGIC.len();
                }
                Some(index) => {
                    // `index` 字节碎片丢弃：它没有 Header，送上游必被判 unknown
                    dropped_residual_bytes = index;
                    dropped_residual_reason = Some("prefix_fragment");
                    self.buffer.drain(..index);
                    self.has_header = true;
                    self.seg_started_ms = Some(now_ms);
                    self.next_search_from = EBML_MAGIC.len();
                }
                None => {
                    // 还没等到 Header：残余上界（步骤 4）在下面统一判
                    self.seg_started_ms.get_or_insert(now_ms);
                    self.next_search_from = self.buffer.len().saturating_sub(EBML_MAGIC.len() - 1);
                }
            }
        }

        // ── 2) 新魔数 = 段边界 ──
        //
        // ⚠️ **没有 `Some(0)` 分支，而且不能有**：缓冲偏移 0 恒等于本段自己的
        // EBML Header（步骤 1 保证 `has_header == true` 时 buffer 必以魔数开头），
        // 它**不是**「下一段开始了」。所以扫描起点从 `next_search_from` 起，
        // 而那个值在所有写入路径上都 >= `EBML_MAGIC.len()`（见步骤 1 的两个赋值点
        // 与下方递推），偏移 0 结构性地进不了扫描范围。
        //
        // 2026-12-13 缺陷注入实测：加一条 `Some(0) => from = 4` 的显式守卫，
        // 35 条用例全绿 —— 它没有独立判别力（不可达分支），属**守卫重叠**（与
        // `next_search_from` 的初值互为兜底）。故删除：守卫唯一的形态才能被注入打红。
        if self.has_header {
            let mut from = self.next_search_from;
            loop {
                match find_ebml_magic(&self.buffer, from) {
                    Some(index) => {
                        let head: Vec<u8> = self.buffer.drain(..index).collect();
                        segments.push(Segment {
                            bytes: head,
                            started_ms: self.seg_started_ms.unwrap_or(now_ms),
                        });
                        // 残余起点就是新段的 Header ⇒ 从 4 起继续找，保证前进、不死循环
                        self.has_header = true;
                        self.seg_started_ms = Some(now_ms);
                        self.next_search_from = EBML_MAGIC.len();
                        from = EBML_MAGIC.len();
                    }
                    None => {
                        // 留 3 字节尾巴：魔数可能被帧边界切断，下一帧要能接上
                        self.next_search_from =
                            self.buffer.len().saturating_sub(EBML_MAGIC.len() - 1);
                        break;
                    }
                }
            }
        }

        // ── 3) 三条兜底：到阈值强制切（只在缓冲有 Header 时可切） ──
        if self.has_header
            && let Some(reason) = self.force_cut_reason(now_ms)
        {
            let started = self.seg_started_ms.unwrap_or(now_ms);
            let bytes = std::mem::take(&mut self.buffer);
            segments.push(Segment {
                bytes,
                started_ms: started,
            });
            forced_cut_reason = Some(reason);
            // 强制切之后缓冲清空：下一段必须重新等到魔数才开
            self.has_header = false;
            self.seg_started_ms = None;
            self.next_search_from = 0;
            self.vad_started_ms = None;
        }

        // ── 4) 残余上界：等不到下一个魔数的残余也走同一套阈值，超限丢弃 ──
        if !self.has_header
            && !self.buffer.is_empty()
            && let Some(reason) = self.residual_overflow_reason(now_ms)
        {
            dropped_residual_bytes += self.buffer.len();
            dropped_residual_reason = Some(reason);
            self.buffer.clear();
            self.seg_started_ms = None;
            self.next_search_from = 0;
        }

        CutOutcome {
            segments,
            dropped_residual_bytes,
            dropped_residual_reason,
            forced_cut_reason,
        }
    }

    /// 三条兜底是否已到阈值（返回命中的判据名，日志用；**无 `_ =>` 兜底**）
    fn force_cut_reason(&self, now_ms: i64) -> Option<&'static str> {
        if self.buffer.is_empty() {
            return None;
        }
        if self.buffer.len() >= MAX_SEGMENT_BYTES {
            return Some("max_bytes");
        }
        if let Some(started) = self.seg_started_ms
            && now_ms.saturating_sub(started) >= MAX_SEGMENT_MS
        {
            return Some("max_duration");
        }
        if let Some(vad_started) = self.vad_started_ms
            && now_ms.saturating_sub(vad_started) >= MAX_CONTINUOUS_VOICE_MS
        {
            return Some("continuous_voice");
        }
        None
    }

    /// 残余上界（与三条兜底同一套阈值，但**不计数、不调上游**）
    fn residual_overflow_reason(&self, now_ms: i64) -> Option<&'static str> {
        if self.buffer.len() >= MAX_SEGMENT_BYTES {
            return Some("max_bytes");
        }
        if let Some(started) = self.seg_started_ms
            && now_ms.saturating_sub(started) >= MAX_SEGMENT_MS
        {
            return Some("max_duration");
        }
        None
    }

    /// 取走残余（`on_closed` 的尽力切）；**没有 Header 的残余不返回**（送上游必失败）
    pub fn take_tail(&mut self) -> Option<Segment> {
        if self.buffer.is_empty() || !self.has_header {
            return None;
        }
        let started = self.seg_started_ms.unwrap_or(0);
        self.has_header = false;
        self.seg_started_ms = None;
        self.next_search_from = 0;
        Some(Segment {
            bytes: std::mem::take(&mut self.buffer),
            started_ms: started,
        })
    }
}

impl Default for Segmenter {
    fn default() -> Self {
        Self::new()
    }
}

/// 在 `buf` 中从 `from` 起找 EBML 魔数
fn find_ebml_magic(buf: &[u8], from: usize) -> Option<usize> {
    if buf.len() < EBML_MAGIC.len() {
        return None;
    }
    let mut index = from;
    while index + EBML_MAGIC.len() <= buf.len() {
        if buf[index..index + EBML_MAGIC.len()] == EBML_MAGIC {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// 注入时钟（**禁止会话自己读系统时间**：离线可测性的唯一前提）
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// 通话 WS 会话（一份 handler 持一台状态机；每次 upgrade 闭包内 new 一份）
pub struct CallSession {
    /// 状态机 + 切句缓冲。
    ///
    /// ⚠️ 必须是 `std::sync::Mutex`：`on_frame` / `on_binary` 签名都是 `&self`
    /// （`server.rs:43` / `:56`），且 handler 由 `Arc<dyn>` 持有、多任务并发调用。
    /// **guard 绝不跨 await**——锁内只做纯同步的「追加 + 切点 + 取走」，出锁后再 await
    /// 上游与落库（`MutexGuard: !Send`，跨 await 直接编译失败）。
    segmenter: Mutex<Segmenter>,
    /// 当前阶段
    phase: Mutex<CallPhase>,
    /// 文本帧出口（`on_connected` 时注入）
    sink: Mutex<Option<Arc<dyn CallFrameSink>>>,
    /// 落库出口
    deliverer: Arc<dyn TranscriptDeliverer>,
    /// ASR DAO（生产按 `capability=Asr` 选路）
    dao: Arc<dyn AsrDao>,
    /// 请求上下文（落库需要真实 user_id）
    ctx: RequestContext,
    /// 通话对象 Agent
    agent_id: String,
    /// 语音桥（控制帧计数 + 落库入口；装配失败时为 `None`）
    bridge: Option<Arc<ReflexAudioBridge>>,
    /// 注入时钟
    clock: Clock,
    /// `on_closed` 内单次 ASR 的上界（R16-3；生产 `DEFAULT_ASR_TIMEOUT_MS`，用例可注 50 ms）
    asr_timeout: Duration,
    /// 计数
    stats: Arc<CallStats>,
    /// 收尾一次性闸门（挂断双触发的幂等载体）
    ended: AtomicBool,
}

impl CallSession {
    /// 完整构造（生产与用例共用一条，避免两份初始化漂移）
    pub fn new(
        ctx: RequestContext,
        agent_id: String,
        call_context: Option<(String, String)>,
        dao: Arc<dyn AsrDao>,
        bridge: Option<Arc<ReflexAudioBridge>>,
        clock: Clock,
        asr_timeout: Duration,
    ) -> Self {
        let deliverer: Arc<dyn TranscriptDeliverer> = Arc::new(BridgeDeliverer {
            bridge: bridge.clone(),
            ctx: ctx.clone(),
            agent_id: agent_id.clone(),
            call_context,
        });
        Self {
            segmenter: Mutex::new(Segmenter::new()),
            phase: Mutex::new(CallPhase::Idle),
            sink: Mutex::new(None),
            deliverer,
            dao,
            ctx,
            agent_id,
            bridge,
            clock,
            asr_timeout,
            stats: Arc::new(CallStats::default()),
            ended: AtomicBool::new(false),
        }
    }

    /// 用例构造：注入替身落库出口（无需桥 / 无需 DB）
    pub fn with_parts(
        ctx: RequestContext,
        agent_id: String,
        dao: Arc<dyn AsrDao>,
        deliverer: Arc<dyn TranscriptDeliverer>,
        clock: Clock,
        asr_timeout: Duration,
    ) -> Self {
        Self {
            segmenter: Mutex::new(Segmenter::new()),
            phase: Mutex::new(CallPhase::Idle),
            sink: Mutex::new(None),
            deliverer,
            dao,
            ctx,
            agent_id,
            bridge: None,
            clock,
            asr_timeout,
            stats: Arc::new(CallStats::default()),
            ended: AtomicBool::new(false),
        }
    }

    /// 注入文本帧出口（`on_connected` 与用例共用）
    pub fn set_sink(&self, sink: Arc<dyn CallFrameSink>) {
        let mut guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(sink);
    }

    /// 计数快照
    pub fn stats(&self) -> &Arc<CallStats> {
        &self.stats
    }

    /// 当前阶段
    pub fn phase(&self) -> CallPhase {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_phase(&self, phase: CallPhase) {
        let mut guard = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        *guard = phase;
    }

    /// 现在几点（唯一时钟读取点）
    fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    /// 收尾闸门：`true` = 本次是首次收尾（幂等）
    fn mark_ended(&self) -> bool {
        !self.ended.swap(true, Ordering::SeqCst)
    }

    /// 处理一帧音频字节（**唯一入口**：`on_binary` 与用例都走它）
    ///
    /// 锁内只做「追加 + 切点 + 取走段」，出锁后再 await 上游——`std::sync::Mutex`
    /// guard 不跨 await 的结构性保证。
    pub async fn push_audio(&self, bytes: &[u8], now_ms: i64) {
        if bytes.is_empty() {
            return;
        }
        self.stats.frames_in.fetch_add(1, Ordering::SeqCst);
        self.stats.bytes_in.fetch_add(bytes.len(), Ordering::SeqCst);

        let outcome = {
            let mut guard = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(bytes, now_ms)
        };

        // 留痕按判据分档（**判定与观测分离**：切句器只回判据名，日志在这里落）：
        // - `prefix_fragment`：强制切点之后的碎片，属正常形态，debug 即可
        // - `max_bytes` / `max_duration`：残余真的等不到下一个魔数，warn（这是真机形态）
        if let Some(reason) = outcome.dropped_residual_reason {
            self.stats.residual_dropped.fetch_add(1, Ordering::SeqCst);
            if reason == "prefix_fragment" {
                log_debug!(
                    &self.ctx,
                    "voice_call_prefix_fragment_dropped",
                    agent_id = %self.agent_id,
                    bytes = outcome.dropped_residual_bytes,
                    "切点前的碎片已丢弃（无容器 Header，送上游必判 unknown）"
                );
            } else {
                log_warn!(
                    &self.ctx,
                    "voice_call_residual_dropped",
                    agent_id = %self.agent_id,
                    reason = reason,
                    bytes = outcome.dropped_residual_bytes,
                    "残余缓冲超限被丢弃：等不到下一个容器魔数，不计数、不调上游"
                );
            }
        }
        if let Some(reason) = outcome.forced_cut_reason {
            log_info!(
                &self.ctx,
                "voice_call_segment_forced",
                agent_id = %self.agent_id,
                reason = reason,
                bytes = outcome
                    .segments
                    .last()
                    .map(|segment| segment.bytes.len())
                    .unwrap_or(0),
                "服务端自持兜底触发：到阈值强制切段"
            );
        }

        if outcome.segments.is_empty() {
            self.set_phase(CallPhase::Listening);
            return;
        }
        for segment in outcome.segments {
            self.consume_segment(segment, true).await;
        }
    }

    /// 处理一条控制帧（**先桥后会话**：既有 `vad_*` 计数语义零回退）
    ///
    /// 顺序固定（R7-B）：① `bridge.handle_control_frame` ② 本会话判切点。
    /// 两侧互不短路：桥返回 `ControlOutcome`（没有 `Err` 可吞），本侧只看帧种类与时钟。
    pub fn handle_control(&self, frame: AudioControlFrame, now_ms: i64) {
        if let Some(bridge) = self.bridge.as_ref() {
            // ① 既有计数 / 取消语义：一个字符不改
            let _ = bridge.handle_control_frame(frame);
        }
        // ② 本会话：只有 vad_* 参与切点判定，barge_in 与切句无关
        let mut guard = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
        match frame {
            AudioControlFrame::VadStart => guard.mark_vad_start(now_ms),
            AudioControlFrame::VadEnd => guard.mark_vad_end(),
            AudioControlFrame::BargeIn => {}
        }
    }

    /// 消费一段：段首守门 → 调上游 → interim / final → 落库
    ///
    /// `emit_frames == false` 用于 `on_closed` 的尾部 flush：连接已断，发帧只会制造
    /// 假 warn 噪音（写端已关）。**任何路径都不发二进制帧**。
    async fn consume_segment(&self, segment: Segment, emit_frames: bool) {
        if segment.bytes.is_empty() {
            return;
        }
        let segments_cut = self.stats.segments_cut.fetch_add(1, Ordering::SeqCst) + 1;

        // ── 段首守门（R9 A-4）：未知容器一律不许送 ASR ──
        let (format, _mime) = sniff_audio_container(&segment.bytes);
        if format == "unknown" {
            self.stats.segments_skipped.fetch_add(1, Ordering::SeqCst);
            log_warn!(
                &self.ctx,
                "asr_segment_skipped",
                agent_id = %self.agent_id,
                reason = "unknown_container",
                bytes = segment.bytes.len(),
                started_ms = segment.started_ms,
                "段被跳过：段首字节不命中任何已知容器魔数（本侧在发出前就会声明 format=unknown）"
            );
            self.set_phase(CallPhase::Listening);
            return;
        }

        self.set_phase(CallPhase::Thinking);
        let call_index = self.stats.asr_calls.fetch_add(1, Ordering::SeqCst) + 1;

        // ── 显式短超时上界（R16-3）：`on_closed` 直 await 本函数，不许无界 ──
        // 生产 15 s（`DEFAULT_ASR_TIMEOUT_MS`），用例可注 50 ms 走超时分支。
        // 超时**不重试**（与原错误分支同口径：重放会掩盖真实故障），且终态位照置。
        let transcribe = timeout(
            self.asr_timeout,
            self.dao.transcribe(self.ctx.clone(), &segment.bytes),
        )
        .await;
        match transcribe {
            Ok(Ok(transcript)) => {
                self.set_phase(CallPhase::Speaking);
                if emit_frames {
                    // interim 先发（可能被替换），final 后发（终稿）。
                    // 顺序是 R1 钉死的契约：interim 0..N 次 + final 恰 1 次。
                    self.emit_transcript(segments_cut, call_index, &transcript.text, true)
                        .await;
                    self.emit_transcript(segments_cut, call_index, &transcript.text, false)
                        .await;
                }
                // **只有 final 落 message**；interim 零落库零注入
                let (message_id, injected) = self.deliverer.deliver(&transcript.text).await;
                log_info!(
                    &self.ctx,
                    "voice_call_segment_transcribed",
                    agent_id = %self.agent_id,
                    segment = segments_cut,
                    call = call_index,
                    bytes = segment.bytes.len(),
                    declared_format = format,
                    message_id = ?message_id,
                    injected = injected,
                    "通话段转写完成并落 message"
                );
                self.set_phase(CallPhase::Idle);
            }
            Ok(Err(error)) => {
                // 单次、无重试：上游失败只留痕，段不重放（重放会掩盖真实故障）
                log_warn!(
                    &self.ctx,
                    "voice_call_segment_transcribe_failed",
                    agent_id = %self.agent_id,
                    segment = segments_cut,
                    call = call_index,
                    bytes = segment.bytes.len(),
                    err = %error,
                    "通话段转写失败（不重试）"
                );
                self.set_phase(CallPhase::Idle);
            }
            Err(_elapsed) => {
                // 超时：与失败同口径——不重试、只留痕一次、不落库、不卡住收尾路径。
                log_warn!(
                    &self.ctx,
                    "voice_call_segment_transcribe_timeout",
                    agent_id = %self.agent_id,
                    segment = segments_cut,
                    call = call_index,
                    bytes = segment.bytes.len(),
                    timeout_ms = self.asr_timeout.as_millis(),
                    "通话段转写超时（不重试；serve 收尾最坏阻塞由此上界截断）"
                );
                self.set_phase(CallPhase::Idle);
            }
        }
    }

    /// 下发一帧转写（`provisional` 区分预告 / 终稿）
    async fn emit_transcript(&self, segment: usize, call: usize, text: &str, provisional: bool) {
        let payload = json!({
            "kind": "transcript",
            "segment": segment,
            "call": call,
            "provisional": provisional,
            "text": text,
        });
        let sink = {
            let guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(sink) = sink else {
            return;
        };
        if let Err(error) = sink.send_text(payload.to_string()).await {
            log_warn!(
                &self.ctx,
                "voice_call_frame_send_failed",
                agent_id = %self.agent_id,
                provisional = provisional,
                err = %error,
                "通话转写帧发送失败（写端已关，仅留痕不重试）"
            );
        }
    }

    /// 取走残余（`on_closed` 专用）
    fn take_tail(&self) -> Option<Segment> {
        let mut guard = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
        guard.take_tail()
    }
}

#[async_trait]
impl WsServerHandler for CallSession {
    fn name(&self) -> &str {
        "voice-call"
    }

    async fn on_connected(&self, tx: Arc<dyn FrameTx>) {
        self.set_sink(Arc::new(FrameTxSink { tx }));
        log_info!(
            &self.ctx,
            "voice_call_session_opened",
            agent_id = %self.agent_id,
            phase = self.phase().as_str(),
            "通话 WS 会话已建立"
        );
    }

    /// 文本帧 = 控制帧（严格键集解码，安全边界唯一 enforcement point）
    async fn on_frame(&self, text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
        let frame = match decode_control_frame_bytes(text.as_bytes()) {
            Ok(frame) => frame,
            Err(error) => {
                // 不吞错、不静默降级：未知 kind / 多余字段一律走既有 Err 路径留痕。
                // 连接照常继续（断连与否不由本方法决定）。
                log_warn!(
                    &self.ctx,
                    "voice_call_control_frame_rejected",
                    agent_id = %self.agent_id,
                    err = %error,
                    "通话控制帧被拒（严格键集：安全边界只有 decode_control_frame 一处）"
                );
                return FrameAction::Continue;
            }
        };
        let now_ms = self.now_ms();
        self.handle_control(frame, now_ms);
        FrameAction::Continue
    }

    /// 二进制帧 = 音频字节（C1 通路，不做文本内联编码）
    async fn on_binary(&self, bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
        if self.ended.load(Ordering::SeqCst) {
            return Ok(());
        }
        let now_ms = self.now_ms();
        self.push_audio(&bytes, now_ms).await;
        Ok(())
    }

    /// 连接关闭：尽力切 + 调一次 ASR + 落库一次（不重试、不发二进制、不发帧）
    ///
    /// 幂等：挂断双触发（`on_closed` + HTTP `/call/end`）时第二次直接返回，
    /// 不做第二次上游调用。尾部 flush **不发任何帧**（写端已由 `serve` 关闭）。
    async fn on_closed(&self) {
        if !self.mark_ended() {
            log_info!(
                &self.ctx,
                "voice_call_close_already_ended",
                agent_id = %self.agent_id,
                "通话收尾已执行过（挂断双触发），本次不做第二次上游调用"
            );
            return;
        }
        let tail = self.take_tail();
        if let Some(tail) = tail {
            log_info!(
                &self.ctx,
                "voice_call_tail_flush",
                agent_id = %self.agent_id,
                bytes = tail.bytes.len(),
                "连接关闭：残余缓冲尽力切为一段并调一次上游"
            );
            self.consume_segment(tail, false).await;
        }
        self.set_phase(CallPhase::Ended);
        log_info!(
            &self.ctx,
            "voice_call_session_closed",
            agent_id = %self.agent_id,
            segments_cut = self.stats.segments_cut(),
            segments_skipped = self.stats.segments_skipped(),
            asr_calls = self.stats.asr_calls(),
            residual_dropped = self.stats.residual_dropped(),
            "通话 WS 会话结束"
        );
    }
}

/// WS 握手查询参数
///
/// # 为什么走查询串而不是首帧 JSON
///
/// WS 握手无法带 body；而通话上下文必须在**建会话时**就位（先于任何音频帧）。
/// 用首帧约定会造出「会话已建立但上下文未定」的中间态，那段时间到达的音频无处归属。
/// C4 `/call/start` 的返回值原样回填即可（`project_id` / `task_id`）。
#[derive(Debug, Clone, Deserialize)]
pub struct CallWsParams {
    /// 通话对象 Agent（必填；`ctx.agent_id` 在 HTTP / WS 路径上恒为 `None`）
    #[serde(default)]
    pub agent_id: Option<String>,
    /// C4 `/call/start` 返回的项目 ID
    #[serde(default)]
    pub project_id: Option<String>,
    /// C4 `/call/start` 返回的通话任务 ID（= `call_id`）
    #[serde(default)]
    pub task_id: Option<String>,
}

/// 构造带 `kind` 判别字段的错误（与 `asr::kind_error` 同形）
fn kind_error(kind: &str, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert("kind".to_string(), Value::String(kind.to_string()));
    Error::new(ErrorCode::InvalidRequest, message).with_field(field)
}

/// 从查询串取 Agent ID（缺失 / 空串 / 纯空白一律 `missing_agent_id`）
pub fn resolve_agent_id(raw: Option<&str>) -> Result<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            kind_error(
                "missing_agent_id",
                "缺少 agent_id：通话必须指明打给哪个 Agent".to_string(),
            )
        })
}

/// 通话上下文收敛（半绑定按未指定处理，与 `asr::call_context` 同语义）
pub fn call_context(params: &CallWsParams) -> Option<(String, String)> {
    match (params.project_id.as_deref(), params.task_id.as_deref()) {
        (Some(project_id), Some(task_id))
            if !project_id.trim().is_empty() && !task_id.trim().is_empty() =>
        {
            Some((project_id.to_string(), task_id.to_string()))
        }
        _ => None,
    }
}

/// axum handler: `GET /api/v1/voice/call/ws`
///
/// 鉴权已由外层 `jwt_auth_middleware` + `request_context_middleware` 完成
/// （挂在 `protected_routes` 内，与 voice 其余五条路由同层）。
pub async fn call_ws_handler(
    ws: WebSocketUpgrade,
    Extension(ctx): Extension<RequestContext>,
    Query(params): Query<CallWsParams>,
) -> Response {
    let agent_id = match resolve_agent_id(params.agent_id.as_deref()) {
        Ok(agent_id) => agent_id,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiResponse::<()>::error(400, error.msg)),
            )
                .into_response();
        }
    };
    let context = call_context(&params);
    ws.on_upgrade(move |socket| async move {
        // 两个装配点都在 upgrade 闭包内 await 一次（不是每帧）：
        // ASR DAO 按 capability=Asr 选路（查库），桥按 capability=Tts 选路（查库）。
        let (dao, _meta) = match super::asr::build_dao(&ctx, &agent_id).await {
            Ok(pair) => pair,
            Err(error) => {
                log_warn!(
                    &ctx,
                    "voice_call_ws_dao_unavailable",
                    agent_id = %agent_id,
                    err = %error,
                    "通话 WS 无法装配 ASR DAO，会话不建立"
                );
                return;
            }
        };
        // 桥装配失败不阻断通话（与 `asr_handler` 同一降级口径）：转写仍有价值，
        // 丢了文本比丢一次落库更糟。
        let bridge = match super::bridge(&ctx, &agent_id).await {
            Ok(bridge) => Some(bridge),
            Err(error) => {
                log_warn!(
                    &ctx,
                    "voice_call_ws_bridge_unavailable",
                    agent_id = %agent_id,
                    err = %error,
                    "语音桥装配失败：本次通话只转写、不落 message"
                );
                None
            }
        };
        let clock: Clock = Arc::new(|| chrono::Utc::now().timestamp_millis());
        let session = CallSession::new(
            ctx.clone(),
            agent_id,
            context,
            dao,
            bridge,
            clock,
            Duration::from_millis(DEFAULT_ASR_TIMEOUT_MS),
        );
        crate::pkg::ws::serve_server(socket, Arc::new(session)).await;
    })
}

#[cfg(test)]
#[path = "call_session_tests.rs"]
mod call_session_tests;
