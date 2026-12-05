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
//! # 信息密度分层（对齐 `models::memory::MemoryIndexTier`）
//! 人/Agent 玩游戏是「最近信息 + 历史关键」共同决策，不是每帧等权。本缓冲与
//! 正常唤醒的记忆索引同口径：**元信息不分级、正文按距离衰减**：
//! - 骨架（轮次 / 时间戳 / 帧型 / 决策来源 / 动作 / 变化 / 反思）四档恒在，
//!   「关键帧一定清晰」落在这一层；
//! - 只有 `payload`（噪声最大、最像正文的一段）按档衰减，越远保留越少；
//! - 四档由近到远 `Full / Detail / Brief / Skeleton`，token 权重 `4:3:2:1`，
//!   由 [`ReflexFramePlan`] 按预算从新往旧切档，配额用满降一档。
//! - 相对时间以**最新帧的 `at_ms` 为 T0**（不是 `now()`），同一次渲染逐字节稳定。
//!
//! ⚠️ 帧内只存**结构化摘要 + 载荷原文**，正文不在入缓存时按字符硬截；
//! 渲染进上下文时按模型推荐容量换算的 token 预算截断（见 domain 侧份额表）。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::decision::{ReflexDecision, ReflexFrameKind};
use super::signal::SensorSignal;
use crate::pkg::tokens::{estimate_tokens, truncate_to_tokens};

/// 会话内缓存的关键帧上限（时间正序，超出丢最旧）。
///
/// 只约束内存占用，**不是**进 prompt 的条数——后者由 [`ReflexFramePlan`] 按容量
/// 预算分档裁剪。64 帧覆盖约 3 分钟的 3 秒采样帧 / 更长时间的变化帧序列；
/// 每帧只存结构化摘要 + 载荷原文，内存量级为几十 KB，安全。
pub const KEY_FRAME_LIMIT: usize = 64;

/// 历史帧区块的引导语：明确「这是过去」的语义，防止模型把历史决策当成当前指令。
///
/// 小脑与大脑共用同一句，避免两处提示词对同一份数据的定性不一致。
pub const KEY_FRAME_BLOCK_NOTE: &str = "以下为本次会话已发生的关键帧及其当时的决策（时间正序；\
     越近信息越完整、越远越简略，骨架判据恒保留），仅供辅助判断；\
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

/// 上层算好的分档计划：与 `&[ReflexKeyFrame]`（**时间正序**）一一对应的档位。
///
/// `None` = 本轮不进块（预算耗尽且非首帧）。计划是纯函数产物：不读时钟、
/// 不查库，只依赖调用方给出的预算与帧集，同一次渲染逐字节稳定。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReflexFramePlan {
    /// 与帧一一对应的档位（时间正序）。
    pub tiers: Vec<Option<ReflexFrameTier>>,
    /// T0：最新帧时间戳（毫秒），供相对时间标签使用。
    pub anchor_ms: Option<i64>,
}

impl ReflexFramePlan {
    /// 由近到远、预算驱动的阶梯式分档：从最新帧往最旧帧累加，4 份配额用满切 3 份，
    /// 再满切 2 份、1 份，最后一档也满即停止（更早的帧不进块）。
    ///
    /// - `budget_tokens = None` ⇒ 容量未配置，全部按 `Full` 且不裁（不猜预算）。
    /// - 单行超所在档配额时仍让这一行落地（随后立即切档/停止），绝不跳过最新帧。
    pub fn build(frames: &[ReflexKeyFrame], budget_tokens: Option<usize>) -> Self {
        let anchor_ms = frames.last().map(|frame| frame.at_ms);
        let mut tiers = vec![None; frames.len()];
        let Some(budget) = budget_tokens else {
            tiers.fill(Some(ReflexFrameTier::Full));
            return Self { tiers, anchor_ms };
        };
        let quotas = frame_tier_quotas(budget);
        let mut ordinal = 0usize;
        let mut used = 0usize;
        for index in (0..frames.len()).rev() {
            loop {
                let tier = ReflexFrameTier::ALL[ordinal];
                let line = frames[index].render_within(tier, anchor_ms, Some(quotas[ordinal]));
                let cost = estimate_tokens(&line);
                if used + cost <= quotas[ordinal] {
                    tiers[index] = Some(tier);
                    used += cost;
                    break;
                }
                if ordinal + 1 < ReflexFrameTier::ALL.len() {
                    ordinal += 1;
                    used = 0;
                    continue; // 同一帧在新档重新渲染、重新计价
                }
                // 最后一档：该档还没落地任何行时仍放这一帧，避免整块为空；随后停止。
                if used == 0 {
                    tiers[index] = Some(tier);
                }
                return Self { tiers, anchor_ms };
            }
        }
        Self { tiers, anchor_ms }
    }

    /// 渲染成按时间正序排列的上下文行；`item_tokens` 由调用方按模型容量分配。
    /// 每帧用**自己档位的配额**裁剪（与 `build` 的计价口径一致），不是共享总预算。
    pub fn render_lines(frames: &[ReflexKeyFrame], item_tokens: Option<usize>) -> Vec<String> {
        let plan = Self::build(frames, item_tokens);
        let quotas = item_tokens.map(frame_tier_quotas);
        frames
            .iter()
            .zip(plan.tiers)
            .filter_map(|(frame, tier)| {
                let t = tier?;
                let quota = quotas.map(|qs| qs[t.ordinal()]);
                Some(frame.render_within(t, plan.anchor_ms, quota))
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

    /// 单行渲染：相对最新帧的时间 + 输入 → 输出，不重复输出帧型等常量。
    fn render_line(&self, anchor_ms: i64) -> String {
        format!(
            "- r{} +{}ms {}=>{}",
            self.round,
            (self.at_ms - anchor_ms).max(0),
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

    /// 渲染成按时间正序排列的上下文行；`item_tokens` 由调用方按模型容量分配。
    pub fn render_lines(&self, item_tokens: Option<usize>) -> Vec<String> {
        ReflexFramePlan::render_lines(&self.recent(), item_tokens)
    }

    /// 渲染成可整块注入的提示词正文：引导语 + 按预算分档的关键帧（含当时决策）。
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
mod tests {
    use super::*;
    use crate::pkg::reflex::decision::ReflexDecisionSource;
    use serde_json::json;

    fn decision(action: &str) -> ReflexDecision {
        ReflexDecision::from_ruleset(action, vec![(action.to_string(), 0usize)])
    }

    fn signal_at(at_ms: i64) -> SensorSignal {
        SensorSignal {
            at_ms,
            ..SensorSignal::new("screen", "frame", json!({}))
        }
    }

    #[test]
    fn buffer_keeps_only_last_limit_frames_in_time_order() {
        let buffer = ReflexKeyFrameBuffer::new();
        let signal = signal_at(1000);
        let total = KEY_FRAME_LIMIT + 2;
        for round in 1..=total {
            buffer.observe(ReflexKeyFrame::new(
                round,
                ReflexFrameKind::Sample,
                &signal,
                &decision("game_action_wait"),
            ));
        }
        let recent = buffer.recent();
        assert_eq!(recent.len(), KEY_FRAME_LIMIT);
        let expected: Vec<_> = ((total - KEY_FRAME_LIMIT + 1)..=total).collect();
        assert_eq!(
            recent.iter().map(|f| f.round).collect::<Vec<_>>(),
            expected,
            "超出上限丢最旧，剩余按时间正序"
        );
    }

    #[test]
    fn cloned_handles_share_the_same_buffer() {
        let buffer = ReflexKeyFrameBuffer::new();
        let clone = buffer.clone();
        buffer.observe(ReflexKeyFrame::new(
            1,
            ReflexFrameKind::Change,
            &signal_at(1000),
            &decision("game_action_wait"),
        ));
        assert_eq!(buffer, clone);
        assert_eq!(clone.recent().len(), 1, "clone 应看到同一份缓冲");
    }

    #[test]
    fn frame_carries_stimulus_timestamp() {
        let signal = signal_at(1_700_000_000_123);
        let frame = ReflexKeyFrame::new(1, ReflexFrameKind::Change, &signal, &decision("a"));
        assert_eq!(frame.at_ms, signal.at_ms, "帧时间戳与刺激到达时间同源");
        let unavailable = ReflexKeyFrame::unavailable(2, &signal);
        assert_eq!(unavailable.at_ms, signal.at_ms);
    }

    #[test]
    fn tier_quotas_split_by_weight_with_remainder_to_near() {
        assert_eq!(frame_tier_quotas(100), [40, 30, 20, 10]);
        assert_eq!(frame_tier_quotas(10), [4, 3, 2, 1], "余数补给更近档");
        let sum: usize = frame_tier_quotas(101).iter().sum();
        assert_eq!(sum, 101, "配额总和守恒");
    }

    #[test]
    fn skeleton_survives_all_tiers_and_payload_shrinks_with_distance() {
        let signal = SensorSignal {
            at_ms: 1000,
            ..SensorSignal::new("screen", "enemy_near", json!({"detail": "中".repeat(200)}))
        };
        let mut d = decision("game_action_move.up");
        d.source = ReflexDecisionSource::Cerebellum;
        d.confidence = Some(0.9);
        d.poll_tune = Some(crate::pkg::reflex::decision::ReflexPollTune {
            chosen: "fast".to_string(),
            interval_ms: Some(200),
            confidence: 0.9,
            escalated: false,
        });
        let frame = ReflexKeyFrame::new(9, ReflexFrameKind::Decision, &signal, &d);

        for tier in ReflexFrameTier::ALL {
            let line = frame.render_line(tier, Some(9000));
            assert!(line.contains("round=9"), "{tier:?} 必须保住轮次");
            assert!(line.contains("ts=1000"), "{tier:?} 必须保住时间戳");
            assert!(
                line.contains("action=game_action_move.up"),
                "{tier:?} 必须保住动作"
            );
            assert!(
                line.contains("source=cerebellum"),
                "{tier:?} 必须保住决策来源"
            );
            assert!(line.contains("age="), "{tier:?} 必须标注相对时间");
        }
        let full = frame.render_line(ReflexFrameTier::Full, Some(9000));
        assert!(full.contains("conf=0.90"));
        assert!(full.contains("candidates=[game_action_move.up(0)]"));
        assert!(full.contains("poll_tune=fast"));
        let skeleton = frame.render_line(ReflexFrameTier::Skeleton, Some(9000));
        assert!(!skeleton.contains("payload="), "Skeleton 丢载荷");
        assert!(!skeleton.contains("conf="), "Skeleton 丢辅助字段");
        assert!(
            estimate_tokens(&skeleton) < estimate_tokens(&full),
            "越远越简：Skeleton 信息量小于 Full"
        );
    }

    #[test]
    fn within_budget_cuts_payload_but_keeps_skeleton() {
        let signal = SensorSignal {
            at_ms: 1000,
            ..SensorSignal::new("screen", "enemy_near", json!({"detail": "中".repeat(200)}))
        };
        let frame = ReflexKeyFrame::new(9, ReflexFrameKind::Decision, &signal, &decision("a"));
        let full = frame.render_within(ReflexFrameTier::Full, Some(9000), None);
        let clipped = frame.render_within(ReflexFrameTier::Full, Some(9000), Some(24));
        assert!(clipped.contains("round=9"), "结构化判据不能被预算裁掉");
        assert!(clipped.contains("ts=1000"), "时间戳不能被预算裁掉");
        assert!(
            estimate_tokens(&clipped) < estimate_tokens(&full),
            "预算不足时截短载荷"
        );
    }

    #[test]
    fn plan_degrades_older_frames_and_stops_when_budget_exhausted() {
        let signal = signal_at(1000);
        let frames: Vec<_> = (1..=5)
            .map(|round| {
                ReflexKeyFrame::new(
                    round,
                    ReflexFrameKind::Sample,
                    &signal,
                    &decision("game_action_wait"),
                )
            })
            .collect();
        let plan = ReflexFramePlan::build(&frames, None);
        assert!(
            plan.tiers.iter().all(|t| *t == Some(ReflexFrameTier::Full)),
            "容量未配 ⇒ 不猜预算，全部 Full"
        );
        let tight = ReflexFramePlan::build(&frames, Some(40));
        assert_eq!(tight.tiers.len(), 5);
        assert!(
            tight.tiers[4].is_some(),
            "最近帧恒在——预算再小也保住骨架，不被整块丢弃"
        );
        assert_eq!(tight.anchor_ms, Some(1000), "T0 = 最新帧时间戳");
    }

    #[test]
    fn plan_degrades_monotonically_from_near_to_far() {
        let signal = SensorSignal {
            at_ms: 1000,
            ..SensorSignal::new("screen", "frame", json!({"detail": "中".repeat(120)}))
        };
        let frames: Vec<_> = (1..=5)
            .map(|round| {
                ReflexKeyFrame::new(
                    round,
                    ReflexFrameKind::Sample,
                    &signal,
                    &decision("game_action_wait"),
                )
            })
            .collect();
        // 中等预算：近帧 Full 保载荷、远帧降到低档（丢载荷/辅助字段）。
        let plan = ReflexFramePlan::build(&frames, Some(260));
        let present: Vec<_> = plan.tiers.iter().flatten().copied().collect();
        assert!(
            present.len() >= 2,
            "中等预算应至少留两帧，才能观察由近到远的分档（实际 tiers={:?}）",
            plan.tiers
        );
        // 时间正序：越靠后（越近）档位序号越小（越清晰）；不出现远帧比近帧更清晰的反转。
        for pair in present.windows(2) {
            assert!(
                pair[0].ordinal() >= pair[1].ordinal(),
                "越远信息越少：{:?} 不应比 {:?} 更清晰",
                pair[0],
                pair[1]
            );
        }
        // 最近帧的渲染行应含载荷；若最远帧也在块里，其载荷字节数不应超过最近帧。
        let lines = ReflexFramePlan::render_lines(&frames, Some(260));
        assert!(!lines.is_empty(), "分档后应产出上下文行");
        assert!(lines.last().unwrap().contains("payload="), "近帧保留载荷");
    }

    #[test]
    fn recent_buffer_drops_frames_outside_five_second_window() {
        let buf = ReflexRecentFrameBuffer::new();
        let mk =
            |at_ms, round| ReflexRecentFrame::new(round, &signal_at(at_ms), "game_action_wait");
        // 时间正序写入，跨度 6 秒：最早一帧应被窗口淘汰。
        for (i, at_ms) in [1000, 2000, 3000, 4000, 5000, 7000].into_iter().enumerate() {
            buf.observe(mk(at_ms, i + 1));
        }
        let rounds: Vec<_> = buf.recent().iter().map(|f| f.round).collect();
        assert_eq!(rounds, vec![2, 3, 4, 5, 6], "仅保留最近 5 秒窗口内帧");
    }

    #[test]
    fn recent_frame_keeps_only_input_and_output() {
        let signal = SensorSignal {
            at_ms: 7_000,
            ..SensorSignal::new(
                "screen",
                "enemy_near",
                json!({"hp": 30, "enemies": [{"x": 1, "y": 2}]}),
            )
        };
        let frame = ReflexRecentFrame::new(7, &signal, "game_action_move.up");
        let line = frame.render_line(7_000);
        assert!(line.contains("r7"), "带轮次");
        assert!(line.contains("+0ms"), "带相对最新帧的时间");
        assert!(line.contains("screen/enemy_near"), "保住输入类型");
        assert!(line.contains("game_action_move.up"), "保住输出动作");
        assert!(!line.contains("hp"), "剔除载荷细节");
        assert!(!line.contains("enemies"), "剔除载荷细节");
    }

    #[test]
    fn recent_render_samples_across_window_not_only_latest() {
        let buf = ReflexRecentFrameBuffer::new();
        // 5 秒内 20 帧（每 250ms 一帧），时间戳各异。
        for i in 0..20 {
            buf.observe(ReflexRecentFrame::new(
                i + 1,
                &signal_at(1000 + i as i64 * 250),
                "game_action_wait",
            ));
        }
        let lines = buf.render_lines(Some(60));
        assert!(
            lines.len() < 20,
            "预算不足应抽样（实际 {} 行）",
            lines.len()
        );
        assert!(lines.first().unwrap().contains("r1"), "最旧帧要在块里");
        assert!(lines.last().unwrap().contains("r20"), "最新帧要在块里");
    }

    #[test]
    fn key_frame_buffer_carries_independent_recent_queue() {
        let buffer = ReflexKeyFrameBuffer::new();
        let clone = buffer.clone();
        buffer.observe(ReflexKeyFrame::new(
            1,
            ReflexFrameKind::Decision,
            &signal_at(1000),
            &decision("a"),
        ));
        buffer.observe_recent(ReflexRecentFrame::new(2, &signal_at(1250), "a"));
        // 关键帧与流水互不干扰；clone 句柄共享两份。
        assert_eq!(buffer.recent().len(), 1);
        assert_eq!(clone.recent_frames().recent().len(), 1);
        assert!(clone.render_recent_block(None).contains("screen/frame"));
    }

    #[test]
    fn render_block_states_history_and_includes_prior_decision() {
        let buffer = ReflexKeyFrameBuffer::new();
        assert!(buffer.is_empty(), "空缓存不该注入提示词区块");
        buffer.observe(ReflexKeyFrame::new(
            1,
            ReflexFrameKind::Sample,
            &signal_at(1000),
            &decision("game_action_wait"),
        ));
        let block = buffer.render_block(None);
        assert!(block.contains("历史"), "必须显式说明这是历史帧");
        assert!(block.contains("当时的决策"));
        assert!(block.contains("越近信息越完整"), "必须说明信息密度分层");
        assert!(block.contains("round=1"));
        assert!(block.contains("ts=1000"));
        assert!(block.contains("source=ruleset"));
        assert!(block.contains("candidates=[game_action_wait(0)]"));
    }
}
