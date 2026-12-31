//! 语音段切句器（耳器官的「听」的句法层）
//!
//! 自 `handlers/voice/call_session.rs` 迁入（原 `Segmenter` / `Segment` /
//! `CutOutcome` / `find_ebml_magic` 与三个阈值常量，逐字保留判据与注释）。
//! 切句器是**纯同步、零 IO、零日志**的：命中哪条判据由 [`CutOutcome`] 的
//! reason 字段回给调用方，由它在锁外留痕——「判定」与「观测」分开，纯函数
//! 才能被穷举断言。
//!
//! 三条服务端自持兜底（红线 1，不依赖客户端说「说完了」）：
//!
//! | 兜底 | 阈值 | 判据 |
//! |---|---|---|
//! | 最大缓冲时长 | 30 s | `now_ms - seg_started_ms >= 30_000` |
//! | 最大字节数 | 5 MB | `buffer.len() >= 5 * 1024 * 1024` |
//! | 连续有声 | 20 s | `now_ms - vad_started_ms >= 20_000` |
//!
//! 三条都是**懒检查**：只在帧入口判（不引入 tokio 定时器）。段边界只认新
//! EBML 魔数 `1a 45 df a3`（**排除缓冲偏移 0**）；Cluster ID `1f 43 b6 75`
//! 永远不是边界。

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
