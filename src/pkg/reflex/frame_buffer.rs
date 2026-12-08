//! 反射会话内关键帧缓存：按会话缓存一批recent帧，供小脑/大脑拼装上下文。
//!
//! # 为什么只在内存
//! 关键帧本身已经通过 `TraceSink`（即写即落盘）与 SSE 输出留痕；这里再缓存一份
//! 是为了让**下一次判断**能看到「刚才发生了什么」——动作切换、kind 突变、
//! poll 调参与待反思标记构成因果链，只看当前一帧会误判阶段。
//!
//! 生命周期严格跟随会话：句柄由 `ReflexSession` 持有并克隆给 executor/trace，
//! 不进全局表、不序列化进 trace 行（`#[serde(skip)]`）。超过 [`KEY_FRAME_LIMIT`]
//! 丢最旧的一帧，内存占用有上限，不随对局时长无限增长。
//!
//! ⚠️ **缓存上限 ≠ 进 prompt 条数**：缓存存原文（内存廉价），渲染进上下文时按
//! 模型容量预算分档裁剪，实际下发的帧数远小于缓存上限。两者刻意解耦。
//!
//! # 信息保留口径（2026-12-07 改：整帧保留）
//! 人/Agent 玩游戏是「最近信息 + 历史关键」共同决策。渲染时**从最新帧往前整帧收纳**，
//! 预算不够就停，更早的帧**整帧丢弃**——绝不把载荷截一半塞进上下文。否则大多数帧
//! 都变成缺损帧，复盘时反而看不出「当时的局面」，那还不如不拍。
//! - 帧内结构仍按「骨架 → 辅助判据 → 载荷」分层（见 [`ReflexFrameTier`]），
//!   但分层只用于**完整行**的渲染口径，不再按距离降档裁剪；
//! - 相对时间以**最新帧的 `at_ms` 为 T0**（不是 `now()`），同一次渲染逐字节稳定。
//!
//! ⚠️ 帧内只存**结构化摘要 + 载荷原文**，正文不在入缓存时按字符硬截；
//! 渲染进上下文时按模型推荐容量换算的总预算决定「留几帧」，不裁单帧内容。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::decision::{ReflexDecision, ReflexFrameKind};
use super::signal::SensorSignal;
use crate::pkg::tokens::{estimate_tokens, truncate_to_tokens};

/// 会话内缓存的关键帧上限（时间正序，超出丢最旧）。
///
/// 只约束内存占用，**不是**进 prompt / trace 的条数——后者由 [`ReflexFramePlan`]
/// 按容量预算从最新帧往前整帧收纳。64 帧覆盖约 3 分钟的 3 秒采样帧 / 更长时间的
/// 变化帧序列；每帧只存结构化摘要 + 载荷原文，内存量级为几十 KB，安全。
pub const KEY_FRAME_LIMIT: usize = 64;

/// trace 详情落盘的关键帧 token 上限：每次判定都同步写盘，不能把 64 帧完整载荷
/// 无界写进 JSONL。按同一套「整帧收纳」规则留最近若干帧，更早的只记条数不展开。
pub(crate) const TRACE_DETAIL_KEY_TOKENS: usize = 1200;
/// 普通帧流水在 trace 详情里的 token 上限（5 秒窗口按既有等距抽样覆盖首尾）。
pub(crate) const TRACE_DETAIL_RECENT_TOKENS: usize = 512;

/// 历史帧区块的引导语：明确「这是过去」的语义，防止模型把历史决策当成当前指令。
///
/// 小脑与大脑共用同一句，避免两处提示词对同一份数据的定性不一致。
pub const KEY_FRAME_BLOCK_NOTE: &str = "以下为本次会话已发生的关键帧及其当时的决策（时间正序；\
     预算不足时只保留最近若干完整帧、更早的整帧丢弃，不做半帧截断），仅供辅助判断；\
     当前状态以本帧刺激为准，不要照搬历史动作。";

/// 四档 token 预算权重，**由近到远** `4:3:2:1`（与 `MemoryIndexTier` 同口径）。
pub const FRAME_TIER_WEIGHTS: [usize; 4] = [4, 3, 2, 1];

/// 信息保留档位：按离当前帧的距离递减，容量不足时由 `ReflexFramePlan` 逐档降级。
///
/// 顺序即优先级：`Full` 最近保留最多，`Skeleton` 最远只留骨架。
// 不派生 Ord：档位语义是「从近到远」，比较请用 matches! 显式列档，别借字典序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflexFrameTier {
    /// 骨架 + 全部当时决策 + 载荷全文（受配额截断）
    Full,
    /// 骨架 + 候选/置信度 + 载荷首尾段
    Detail,
    /// 骨架 + 载荷首段
    Brief,
    /// 仅骨架（轮次/时间/帧型/来源/动作/变化/反思），载荷丢弃
    Skeleton,
}

impl ReflexFrameTier {
    /// 由近到远的完整档位序列（`build` 的降级顺序）。
    pub const ALL: [Self; 4] = [Self::Full, Self::Detail, Self::Brief, Self::Skeleton];

    /// 档位序号：0 = 最近（保留最多）。
    pub const fn ordinal(self) -> usize {
        match self {
            Self::Full => 0,
            Self::Detail => 1,
            Self::Brief => 2,
            Self::Skeleton => 3,
        }
    }
}

/// 预算 → 四档 token 配额；除不尽的余数优先补给更近的档位。
/// 与 `models::memory::memory_index_tier_quotas` 同算法，独立一份避免跨层耦合。
pub fn frame_tier_quotas(budget_tokens: usize) -> [usize; 4] {
    let weight_sum: usize = FRAME_TIER_WEIGHTS.iter().sum();
    let mut quotas = [0usize; 4];
    let mut assigned = 0usize;
    for (quota, weight) in quotas.iter_mut().zip(FRAME_TIER_WEIGHTS) {
        *quota = budget_tokens * weight / weight_sum;
        assigned += *quota;
    }
    let mut rest = budget_tokens - assigned;
    let mut i = 0usize;
    while rest > 0 {
        quotas[i % 4] += 1;
        rest -= 1;
        i += 1;
    }
    quotas
}

/// 一帧历史摘要：只留判断所需的事实，不解释具体游戏语义。
///
/// ⚠️ 同时保存**当时的决策**：小脑/大脑看到历史帧时要能回答「那一帧为什么这么判」，
/// 只有动作 key 而没有候选与置信度，复盘时会把「规则集明确」误读成「小脑拍板」。
/// `at_ms` 取刺激到达时间（`SensorSignal::at_ms`），不另起时钟——同一帧的时序与
/// 落盘 trace 严格同源。
// `confidence: Option<f32>` 不满足 Eq：本类型只做 PartialEq（测试结果比较够用）。
#[derive(Debug, Clone, PartialEq)]
pub struct ReflexKeyFrame {
    /// 会话内决策轮次（与 trace round 同口径）
    pub round: usize,
    /// 刺激到达时间（毫秒，进程统一时钟，与 `SensorSignal::at_ms` 同源）
    pub at_ms: i64,
    /// 关键帧类型（抽样 / 变化 / 判定）
    pub kind: ReflexFrameKind,
    /// 最终动作（协议 binding key）
    pub action_key: String,
    /// 刺激来源与类型：`source/kind`
    pub signal: String,
    /// 刺激载荷原文（渲染时再按 token 预算截）
    pub payload: String,
    /// 相对上一帧的变化原因：`kind` / `action` / `kind+action` / `none`
    pub change: String,
    /// 本帧是否打了待反思标记
    pub needs_reflection: bool,
    /// 当时的决策来源：`ruleset` / `cerebellum` / `fallback` / `unavailable`
    pub decision_source: String,
    /// 当时全部候选及声明优先级（按优先级从高到低）
    pub ranked_candidates: Vec<(String, usize)>,
    /// 当时小脑置信度（规则集直返为 `None`）
    pub confidence: Option<f32>,
    /// 小脑 poll 调参结论（无调参则为空）
    pub poll_tune: String,
}

impl ReflexKeyFrame {
    /// 从一次已分类的决策构造摘要。
    pub fn new(
        round: usize,
        kind: ReflexFrameKind,
        signal: &SensorSignal,
        decision: &ReflexDecision,
    ) -> Self {
        Self {
            round,
            at_ms: signal.at_ms,
            kind,
            action_key: decision.action_key.clone(),
            signal: format!("{}/{}", signal.source, signal.kind),
            payload: crate::pkg::reflex::signal::sanitized_payload_text(&signal.payload),
            change: decision.change.reason().to_string(),
            needs_reflection: decision.needs_reflection,
            decision_source: decision.source.as_str().to_string(),
            ranked_candidates: decision.ranked_candidates.clone(),
            confidence: decision.confidence,
            poll_tune: decision
                .poll_tune
                .as_ref()
                .map(|tune| {
                    format!(
                        "{}(interval={:?}, conf={:.2}, escalated={})",
                        tune.chosen, tune.interval_ms, tune.confidence, tune.escalated
                    )
                })
                .unwrap_or_default(),
        }
    }

    /// 无决策值对象时的判定帧（小脑不可用 / 无候选）。
    pub fn unavailable(round: usize, signal: &SensorSignal) -> Self {
        Self {
            round,
            at_ms: signal.at_ms,
            kind: ReflexFrameKind::Decision,
            action_key: String::new(),
            signal: format!("{}/{}", signal.source, signal.kind),
            payload: crate::pkg::reflex::signal::sanitized_payload_text(&signal.payload),
            change: "none".to_string(),
            needs_reflection: true,
            decision_source: "unavailable".to_string(),
            ranked_candidates: Vec::new(),
            confidence: None,
            poll_tune: String::new(),
        }
    }

    /// 四档共用的**骨架行**：轮次 / 时间戳 / 相对时间 / 帧型 / 来源 / 动作 /
    /// 变化 / 反思 —— 无论降到哪档都逐字节保留（「关键帧一定清晰」的落点）。
    ///
    /// `anchor_ms` = T0（最新帧时间戳）；`None` = 无锚点（不标相对时间）。
    fn render_skeleton(&self, anchor_ms: Option<i64>) -> String {
        let mut line = format!(
            "- round={} ts={} kind={} source={} action={} change={} reflection={}",
            self.round,
            self.at_ms,
            self.kind.as_str(),
            self.decision_source,
            if self.action_key.is_empty() {
                "-"
            } else {
                &self.action_key
            },
            self.change,
            self.needs_reflection,
        );
        if let Some(anchor) = anchor_ms {
            line.push_str(&format!(" age={}", relative_age_label(self.at_ms, anchor)));
        }
        line
    }

    /// 按档位渲染成一行上下文。
    ///
    /// 分层顺序 = 裁剪优先级：骨架（恒留）→ 候选/置信度（Detail 起）→ poll_tune
    /// （Full）→ 载荷（Skeleton 丢弃，其余按配额截）。
    pub fn render_line(&self, tier: ReflexFrameTier, anchor_ms: Option<i64>) -> String {
        let mut line = self.render_skeleton(anchor_ms);
        // 用 matches! 显式列档，不依赖 Ord 的声明顺序（Full 在前 ≠ 数值最大）。
        if matches!(tier, ReflexFrameTier::Full | ReflexFrameTier::Detail) {
            let ranked = if self.ranked_candidates.is_empty() {
                "-".to_string()
            } else {
                self.ranked_candidates
                    .iter()
                    .map(|(key, priority)| format!("{key}({priority})"))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let confidence = self
                .confidence
                .map_or_else(|| "-".to_string(), |value| format!("{value:.2}"));
            line.push_str(&format!(
                " signal={} conf={} candidates=[{}]",
                self.signal, confidence, ranked
            ));
        }
        if tier == ReflexFrameTier::Full && !self.poll_tune.is_empty() {
            line.push_str(" poll_tune=");
            line.push_str(&self.poll_tune);
        }
        if tier != ReflexFrameTier::Skeleton && !self.payload.is_empty() {
            line.push_str(" payload=");
            line.push_str(&self.payload);
        }
        line
    }

    /// 按档位 + token 配额渲染：骨架不裁，只裁载荷（噪声最大、价值最低）。
    ///
    /// 先渲染骨架算其 token，剩余额度才给载荷；骨架本身超配额时仍整行落地
    /// （对齐 `MemoryIndexPlan::build` 的「单行超配额不跳过」），由 plan 降级兜底。
    pub fn render_within(
        &self,
        tier: ReflexFrameTier,
        anchor_ms: Option<i64>,
        budget: Option<usize>,
    ) -> String {
        let mut line = self.render_line(tier, anchor_ms);
        let Some(budget) = budget else {
            return line;
        };
        if estimate_tokens(&line) <= budget {
            return line;
        }
        // 骨架不算在可裁范围内：截断点从 payload= 之后开始，结构化判据恒保住。
        // ⚠️ 前缀必须连 `" payload="` 一起计价，否则裁完仍超配额几个 token，
        // 会把整帧误判为超载、一路降到 Skeleton（实测踩过）。
        if let Some(marker) = line.find(" payload=") {
            let split = marker + " payload=".len();
            let prefix_tokens = estimate_tokens(&line[..split]);
            let payload_budget = budget.saturating_sub(prefix_tokens);
            let payload = line[split..].to_string();
            let clipped = truncate_to_tokens(&payload, payload_budget, "…");
            line.truncate(split);
            line.push_str(&clipped);
        }
        line
    }
}

/// 相对时间标签（离散桶，避免逐帧字节漂移）：以 T0 为基准的正向差值。
/// 与 `models::memory::relative_age_label` 同思路，只是游戏场景按秒/分而非天分桶。
fn relative_age_label(at_ms: i64, anchor_ms: i64) -> &'static str {
    let delta_secs = (anchor_ms - at_ms).max(0) / 1000;
    match delta_secs {
        0 => "刚刚",
        1..=59 => "数秒前",
        60..=3599 => "数分钟前",
        _ => "较早",
    }
}

/// 上层算好的保留计划：与帧一一对应，保留的帧恒为 `Full` 完整行。
///
/// `None` = 本轮不进块（预算耗尽，更旧的整帧丢弃；最新帧永不丢）。纯函数产物：
/// 不读时钟、不查库，只依赖调用方给出的总预算与帧集，同一次渲染逐字节稳定。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReflexFramePlan {
    /// 与帧一一对应的档位（时间正序）；保留项恒为 `Full`。
    pub tiers: Vec<Option<ReflexFrameTier>>,
    /// T0：最新帧时间戳（毫秒），供相对时间标签使用。
    pub anchor_ms: Option<i64>,
}

impl ReflexFramePlan {
    /// 从最新帧往前整帧收纳：单帧原样计价，装不下就停，更早的帧整帧不进块。
    ///
    /// - `budget_tokens = None` ⇒ 容量未配置，全部保留且不截（不猜预算）。
    /// - 最新帧单行就超预算也照留（不能把当前现场丢掉），随后立即停止。
    pub fn build(frames: &[ReflexKeyFrame], budget_tokens: Option<usize>) -> Self {
        let anchor_ms = frames.last().map(|frame| frame.at_ms);
        let mut tiers = vec![None; frames.len()];
        let Some(budget) = budget_tokens else {
            tiers.fill(Some(ReflexFrameTier::Full));
            return Self { tiers, anchor_ms };
        };
        let mut used = 0usize;
        for index in (0..frames.len()).rev() {
            let line = frames[index].render_line(ReflexFrameTier::Full, anchor_ms);
            let cost = estimate_tokens(&line);
            if used > 0 && used + cost > budget {
                break;
            }
            tiers[index] = Some(ReflexFrameTier::Full);
            used += cost;
        }
        Self { tiers, anchor_ms }
    }

    /// 渲染成按时间正序排列的**完整**上下文行；`budget_tokens` 是整块总预算。
    /// 不再逐帧截载荷——预算只决定「留几帧」，不决定「一帧留多少」。
    pub fn render_lines(frames: &[ReflexKeyFrame], budget_tokens: Option<usize>) -> Vec<String> {
        let plan = Self::build(frames, budget_tokens);
        frames
            .iter()
            .zip(plan.tiers)
            .filter_map(|(frame, tier)| {
                tier?;
                Some(frame.render_line(ReflexFrameTier::Full, plan.anchor_ms))
            })
            .collect()
    }
}

/// 普通帧流水的时间窗口（毫秒）：只保留最近 5 秒。
///
/// 与关键帧缓存刻意分开：关键帧是「最近 64 个重要时刻」（按预算分档进 prompt），
/// 普通帧是「最近 5 秒的完整流水」（高频、轻量、只留输入输出）。两者叠加才能
/// 回答「这几秒里他到底是怎么打的」，单看关键帧会丢掉中间过程。
pub const RECENT_FRAME_WINDOW_MS: i64 = 5_000;

/// 普通帧流水的条数硬上限：时间窗口之外的帧会被淘汰，这里只防时钟异常
/// （时间戳不前进时窗口永不淘汰）导致内存无限增长。
pub const RECENT_FRAME_LIMIT: usize = 512;

/// 普通帧摘要：只留**输入 → 输出**这一对判断所需的最小事实。
///
/// ⚠️ 刻意不存 payload / 候选 / 置信度 / poll_tune：普通帧之所以是普通帧，正是
/// 因为它的载荷没触发 kind 突变、没升级小脑、没进抽样窗口——细节本就没有价值。
/// 真正重要的帧早就由 `classify_frame` 归为关键帧、带完整判据进另一个缓存了。
/// 这里只回答「第 N 轮收到什么类型刺激、做了什么动作」，所以不存在「截断丢信息」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflexRecentFrame {
    /// 会话内决策轮次（与关键帧 / trace 同口径）
    pub round: usize,
    /// 刺激到达时间（毫秒，与 `SensorSignal::at_ms` 同源）
    pub at_ms: i64,
    /// 输入类型：`source/kind`
    pub input: String,
    /// 输出动作（协议 binding key）
    pub output: String,
}

impl ReflexRecentFrame {
    pub fn new(round: usize, signal: &SensorSignal, action_key: &str) -> Self {
        Self {
            round,
            at_ms: signal.at_ms,
            input: format!("{}/{}", signal.source, signal.kind),
            output: action_key.to_string(),
        }
    }

    /// 单行渲染：距最新帧多久（age）+ 输入 → 输出，不重复输出帧型等常量。
    ///
    /// `anchor_ms` 是最新帧时间戳（T0），历史帧 `at_ms` 更早 ⇒ 差值为正，
    /// 表示「这一帧发生在最新帧之前多少毫秒」。⚠️ 方向别写反成
    /// `at_ms - anchor_ms`：那样恒为负、被 `max(0)` 抹成 0，所有帧都显示 age=0。
    fn render_line(&self, anchor_ms: i64) -> String {
        format!(
            "- r{} age={}ms {}=>{}",
            self.round,
            (anchor_ms - self.at_ms).max(0),
            self.input,
            self.output,
        )
    }
}

/// 普通帧流水区块引导语：与关键帧区块成对下发给小脑 / 大脑。
///
/// 强调「流水、粗略、配合关键帧」，避免模型把高频普通动作当成连续指令。
pub const RECENT_FRAME_BLOCK_NOTE: &str = "以下为最近 5 秒内的普通帧流水（时间正序，\
     等间隔抽样以覆盖整个窗口；只记录输入类型与输出动作），用于还原这段时间的\
     操作节奏；详细判据请看关键帧区块，当前状态以本帧刺激为准。";

/// 会话内共享的普通帧流水句柄；clone 出的句柄指向同一份缓冲。
#[derive(Debug, Clone, Default)]
pub struct ReflexRecentFrameBuffer {
    inner: Arc<Mutex<VecDeque<ReflexRecentFrame>>>,
}

/// `ReflexTraceContext` derive `PartialEq/Eq`：按句柄身份比较（与关键帧缓存同口径）。
impl PartialEq for ReflexRecentFrameBuffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for ReflexRecentFrameBuffer {}

impl ReflexRecentFrameBuffer {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(RECENT_FRAME_LIMIT))),
        }
    }

    /// 写入一帧普通帧：先按时间窗口淘汰旧帧，再防条数上限。
    ///
    /// 时间基准取**当前帧的 `at_ms`**（不是 `now()`）——同一帧的时序与落盘 trace
    /// 严格同源，也不受渲染时刻影响。时钟回拨时不淘汰任何帧（差值为负），由条数
    /// 上限兜底。
    pub fn observe(&self, frame: ReflexRecentFrame) {
        let Ok(mut frames) = self.inner.lock() else {
            return;
        };
        let cutoff = frame.at_ms.saturating_sub(RECENT_FRAME_WINDOW_MS);
        frames.retain(|existing| existing.at_ms >= cutoff);
        while frames.len() >= RECENT_FRAME_LIMIT {
            frames.pop_front();
        }
        frames.push_back(frame);
    }

    /// 取窗口内全部帧（时间正序）。
    pub fn recent(&self) -> Vec<ReflexRecentFrame> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// 按 token 预算渲染：预算不足时**等间隔抽样**，让 5 秒窗口首尾都有覆盖，
    /// 而不是只留最近几帧（那样会退化成「只看最后 0.5 秒」）。
    ///
    /// 行数 K 由「从新往旧累加到预算耗尽」确定（至少 1 行），再从 N 行里等距取
    /// K 行（含最旧与最新）。单行成本接近，K 行自然落在预算内。
    pub fn render_lines(&self, budget_tokens: Option<usize>) -> Vec<String> {
        let frames = self.recent();
        let Some(latest) = frames.last() else {
            return Vec::new();
        };
        let anchor_ms = latest.at_ms;
        let all: Vec<String> = frames
            .iter()
            .map(|frame| frame.render_line(anchor_ms))
            .collect();
        let Some(budget) = budget_tokens else {
            return all;
        };

        // 从新往旧数出预算能放几行（累计 token 计到超预算为止）。
        let mut keep = 0usize;
        let mut used = 0usize;
        for line in all.iter().rev() {
            let cost = estimate_tokens(line);
            if keep > 0 && used + cost > budget {
                break;
            }
            used += cost;
            keep += 1;
        }
        if keep >= all.len() {
            return all;
        }
        if keep == 1 {
            return vec![all[all.len() - 1].clone()];
        }
        // 等距取 keep 行：首（最旧）与尾（最新）恒在，中间按步长铺开。
        (0..keep)
            .map(|i| {
                let index = i * (all.len() - 1) / (keep - 1);
                all[index].clone()
            })
            .collect()
    }

    /// trace 详情专用的有界渲染：5 秒窗口本来就短，这里再按固定 token 上限
    /// 等距抽样，避免每次判定都把整段流水无界写进 JSONL。
    pub fn render_trace_lines(&self) -> Vec<String> {
        self.render_lines(Some(TRACE_DETAIL_RECENT_TOKENS))
    }

    /// 渲染成可整块注入的提示词正文：引导语 + 按预算抽样的流水行。
    pub fn render_block(&self, budget_tokens: Option<usize>) -> String {
        let mut out = RECENT_FRAME_BLOCK_NOTE.to_string();
        for line in self.render_lines(budget_tokens) {
            out.push('\n');
            out.push_str(&line);
        }
        out
    }
}

/// 会话内共享的关键帧环形缓存句柄；clone 出的句柄指向同一份缓冲。
#[derive(Debug, Clone, Default)]
pub struct ReflexKeyFrameBuffer {
    inner: Arc<Mutex<VecDeque<ReflexKeyFrame>>>,
    /// 最近 5 秒普通帧流水：与关键帧共用同一个会话内句柄向下游传递，
    /// 避免 bridge / lifecycle 再透传一份参数。两队列相互独立、淘汰口径不同。
    recent: Arc<ReflexRecentFrameBuffer>,
}

/// `ReflexTraceContext` 带 `PartialEq/Eq` derive：缓存按句柄身份比较（与其他句柄同口径）。
impl PartialEq for ReflexKeyFrameBuffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for ReflexKeyFrameBuffer {}

impl ReflexKeyFrameBuffer {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(KEY_FRAME_LIMIT))),
            recent: Arc::new(ReflexRecentFrameBuffer::new()),
        }
    }

    /// 写入一帧关键帧；超出上限丢最旧。
    pub fn observe(&self, frame: ReflexKeyFrame) {
        let Ok(mut frames) = self.inner.lock() else {
            return;
        };
        if frames.len() >= KEY_FRAME_LIMIT {
            frames.pop_front();
        }
        frames.push_back(frame);
    }

    /// 取最近若干帧（时间正序，最旧在前）。
    pub fn recent(&self) -> Vec<ReflexKeyFrame> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// 缓存是否为空（空时不注入提示词区块，避免留下裸标题）。
    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// 渲染成按时间正序排列的完整上下文行；`budget_tokens` 是整块总预算。
    pub fn render_lines(&self, budget_tokens: Option<usize>) -> Vec<String> {
        ReflexFramePlan::render_lines(&self.recent(), budget_tokens)
    }

    /// trace 详情专用的有界渲染：从最新帧往前**整帧**收纳（保留的帧一字不截），
    /// 预算装不下的更早帧只留一行条数说明，不写进每条 trace。
    /// 会话缓存仍是完整的 64 帧——需要明细时可临时从运行态读，不靠落盘快照。
    pub fn render_trace_lines(&self) -> Vec<String> {
        let frames = self.recent();
        let mut lines = ReflexFramePlan::render_lines(&frames, Some(TRACE_DETAIL_KEY_TOKENS));
        if lines.len() < frames.len() {
            lines.push(format!(
                "…另有 {} 帧更早关键帧未在详情展开（整帧仍在本会话缓存）",
                frames.len() - lines.len()
            ));
        }
        lines
    }

    /// 渲染成可整块注入的提示词正文：引导语 + 按预算整帧收纳的关键帧（含当时决策）。
    pub fn render_block(&self, item_tokens: Option<usize>) -> String {
        let mut out = KEY_FRAME_BLOCK_NOTE.to_string();
        for line in self.render_lines(item_tokens) {
            out.push('\n');
            out.push_str(&line);
        }
        out
    }

    /// 写入一帧普通帧流水（与关键帧队列独立，按 5 秒时间窗口淘汰）。
    pub fn observe_recent(&self, frame: ReflexRecentFrame) {
        self.recent.observe(frame);
    }

    /// 普通帧流水句柄（供需要单独读取 / 渲染的调用方使用）。
    pub fn recent_frames(&self) -> &Arc<ReflexRecentFrameBuffer> {
        &self.recent
    }

    /// 渲染最近 5 秒普通帧流水区块（引导语 + 按预算等距抽样）。
    pub fn render_recent_block(&self, budget_tokens: Option<usize>) -> String {
        self.recent.render_block(budget_tokens)
    }
}
#[cfg(test)]
#[path = "frame_buffer_tests.rs"]
mod tests;
