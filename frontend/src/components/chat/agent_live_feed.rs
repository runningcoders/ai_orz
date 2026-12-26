//! Agent 列表 item 内嵌「实时事件中心」的纯逻辑层（F2）
//!
//! 与工作台专注态的 `pages::workspace::live_center` 同源不同物：
//! - 那边是**现场直播图**（大脑图 / 动作卡 / 生命周期全量），本层只服务于侧栏
//!   Agent 列表每项的一行摘要 + 最多 10 条的关键事件流；
//! - `live_center` 是私有 mod 且 2200 行，本层**不引用**它（R5：不许为此改
//!   `pages/workspace/mod.rs` 可见性）；四要素详情类型在本层自建同构结构
//!   （[`FeedEntry`] 的 title / subtitle / body / markdown）。
//!
//! ## 过滤表（R2，唯一一处）
//! 保留的关键事件：思考返回（`agent.think.output`）、工具调用
//! （`agent.tool.started` / `agent.tool.executed`）与小脑决策
//! （`agent.cerebellum.decided`；F3 按 AMan 2026-12-26 的口径由剔除改判保留）。
//! 流程类信息（生命周期 / 大脑 / 反射）仍一律剔除 —— 详见 [`FeedKind::kept`]。
//!
//! ## 数据来源（R1 v2）
//! - 实时：聚合 SSE `GET /api/v1/hr/agents/live`（订阅即全量，payload 顶层必带
//!   `agent_id`），[`parse_sse`] 解析 + 过滤后按 agent_id 分流；
//! - 首屏 / 兜底 / resync：既有 query 接口（`query_think_traces` /
//!   `query_tool_call_entries`，`agent_ids` 集合），[`snapshot_from_queries`]
//!   把查询结果转成同构的 [`FeedEntry`] 快照。
//!
//! 本层全是纯函数 / 纯数据，可单测；SSE 生命周期与信号读写留在组件里。

use std::collections::HashMap;

use serde::Deserialize;

use crate::components::chat::cerebellum_trace_table::{cerebellum_scene_label, degraded_label};
use crate::utils::agent_runtime::scene_label;
use crate::utils::time::format_duration;
use common::api::{ThinkTraceListItem, ThinkTraceRoundDto, ToolCallEntryDetail, ToolCallStatusDto};

/// 每个 Agent 的本地事件流上限（展开态 5~10 行）
pub const MAX_FEED_ITEMS: usize = 10;

/// 标题摘要长度（对齐 live_center apply_output 的 brief(_, 72)）
const THINK_TITLE_MAX: usize = 72;
/// 工具意图标题摘要长度（对齐 live_center apply_tool_started 的 brief(_, 80)）
const TOOL_INTENT_TITLE_MAX: usize = 80;
/// 小脑决策行标题长度（场景 + 首条结论拼起来一行，取与工具意图同档）
const CEREBELLUM_TITLE_MAX: usize = 80;

/// 事件类型 —— 与 live_center 的 `FeedKind` 同名同序（8 类全列，便于对齐过滤表）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    Lifecycle,
    Brain,
    Think,
    Tool,
    Cerebellum,
    ReflexSample,
    ReflexChange,
    ReflexDecision,
}

impl FeedKind {
    /// **过滤表（R2）唯一一处**：保留有意图的关键事件 —— 思考返回 + 工具调用 + 小脑决策。
    ///
    /// 剔除：Lifecycle（轮次开始 / 图生命周期）、Brain（大脑返回）、
    /// reflex.*（反射抽样 / 变化 / 判定）。
    ///
    /// 小脑决策（Cerebellum）在 F2 曾是剔除项（内部路由判定帧）；F3 按 AMan
    /// 2026-12-26 的口径改判**保留**（原话：把「小脑的那个事件」也下放下来）。
    /// 其余剔项不动。
    pub fn kept(self) -> bool {
        match self {
            FeedKind::Think | FeedKind::Tool | FeedKind::Cerebellum => true,
            FeedKind::Lifecycle
            | FeedKind::Brain
            | FeedKind::ReflexSample
            | FeedKind::ReflexChange
            | FeedKind::ReflexDecision => false,
        }
    }

    /// 事件类型短标签（详情弹窗 subtitle 用）
    pub fn label(self) -> &'static str {
        match self {
            FeedKind::Lifecycle => "生命周期",
            FeedKind::Brain => "大脑",
            FeedKind::Think => "思考",
            FeedKind::Tool => "工具",
            FeedKind::Cerebellum => "小脑",
            FeedKind::ReflexSample => "反射抽样",
            FeedKind::ReflexChange => "反射变化",
            FeedKind::ReflexDecision => "反射判定",
        }
    }

    /// 行内字形（对齐 live_center 的 glyph）
    pub fn glyph(self) -> &'static str {
        match self {
            FeedKind::Lifecycle => "◇",
            FeedKind::Brain => "◈",
            FeedKind::Think => "∴",
            FeedKind::Tool => "⌁",
            FeedKind::Cerebellum => "○",
            FeedKind::ReflexSample => "◌",
            FeedKind::ReflexChange => "◑",
            FeedKind::ReflexDecision => "◍",
        }
    }

    /// 行内文字色（对齐 live_center 的 tone，Tailwind 字面量）
    pub fn tone(self) -> &'static str {
        match self {
            FeedKind::Think => "text-primary",
            FeedKind::Tool => "text-accent",
            // 小脑决策（F3 放行）：对齐 live_center 的 FeedKind::Cerebellum => "text-success"
            FeedKind::Cerebellum => "text-success",
            _ => "text-base-content/45",
        }
    }

    /// 行首圆点色（对齐 live_center 的 feed_dot，Tailwind 字面量）
    pub fn dot(self) -> &'static str {
        match self {
            FeedKind::Think => "bg-primary",
            FeedKind::Tool => "bg-accent",
            // 小脑决策（F3 放行）：对齐 live_center 的 FeedKind::Cerebellum => "bg-success"
            FeedKind::Cerebellum => "bg-success",
            _ => "bg-base-content/30",
        }
    }
}

/// SSE `kind` 字符串 → [`FeedKind`]（含 reflex 三型的二级判别；未知 kind → None）
fn wire_kind(value: &serde_json::Value) -> Option<FeedKind> {
    match value
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
    {
        "agent.think.graph" => Some(FeedKind::Lifecycle),
        "agent.think.round" => Some(FeedKind::Brain),
        "agent.think.output" => Some(FeedKind::Think),
        "agent.tool.started" | "agent.tool.executed" => Some(FeedKind::Tool),
        "agent.cerebellum.decided" => Some(FeedKind::Cerebellum),
        "agent.reflex.output" => Some(match value.get("output_kind").and_then(|v| v.as_str()) {
            Some("reflex_sample") => FeedKind::ReflexSample,
            Some("reflex_change") => FeedKind::ReflexChange,
            Some("reflex_decision") => FeedKind::ReflexDecision,
            _ => return None,
        }),
        _ => None,
    }
}

/// 一条可渲染的关键事件（摘要 + 四要素详情：title / subtitle / body / markdown）
#[derive(Debug, Clone, PartialEq)]
pub struct FeedEntry {
    /// 合并键：同 key 的后续事件原地更新（think:{run_id}:{round} / tool:{call_id}）；
    /// 小脑决策每条独立（cerebellum:{event_id}，多条并列）
    pub key: String,
    pub kind: FeedKind,
    /// 主标题（列表行主文案）
    pub title: String,
    /// 次行说明（第 N 轮思考 · N 字 / 运行中 · tool …）
    pub subtitle: String,
    /// 详情正文（弹窗 body）
    pub body: String,
    /// body 是否 Markdown 散文（思考正文是散文；工具详情是结构化文本）
    pub markdown: bool,
    /// 事件时间（unix ms；0 = 未知）
    pub at_ms: i64,
    /// 关联工具调用 id（工具事件）
    pub call_id: Option<String>,
    /// 模型自述的调用意图（工具 started 事件带；同 key 合并时据此保留意图标题）
    pub intent: Option<String>,
}

/// 一条聚合 SSE 消息解析后的去向
#[derive(Debug, Clone, PartialEq)]
pub enum FeedSignal {
    /// 关键事件：按 agent_id 分流进对应 item 的本地流
    Entry { agent_id: String, entry: FeedEntry },
    /// 聚合流 Lagged（`{"kind":"focus.resync","skipped":N}`，payload 不带 agent_id）：
    /// 按 R6 用 query 结果重置本地流 + 轻提示（不进 feed 行）
    Resync,
}

/// 解析一条聚合 SSE 消息：过滤（R2）→ 分流字段（顶层 agent_id）→ [`FeedEntry`]
pub fn parse_sse(value: &serde_json::Value) -> Option<FeedSignal> {
    let kind_str = value
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if kind_str == "focus.resync" {
        return Some(FeedSignal::Resync);
    }
    let kind = wire_kind(value)?;
    if !kind.kept() {
        return None;
    }
    let agent_id = value
        .get("agent_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let at_ms = value
        .get("created_at")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let entry = match kind_str {
        "agent.think.output" => think_entry(value, at_ms)?,
        "agent.tool.started" => tool_started_entry(value, at_ms)?,
        "agent.tool.executed" => tool_executed_entry(value, at_ms)?,
        // F3：小脑决策放行（kept 已改判保留）→ 补构造分支，否则过滤表放开也走不到
        "agent.cerebellum.decided" => cerebellum_entry(value, at_ms)?,
        _ => return None,
    };
    Some(FeedSignal::Entry { agent_id, entry })
}

// ============================== SSE 线上结构 ==============================

#[derive(Debug, Deserialize)]
struct ThinkOutputWire {
    #[serde(default)]
    scene: String,
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    round: usize,
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    content: String,
}

#[derive(Debug, Deserialize)]
struct ToolStartedWire {
    #[serde(default)]
    call_id: String,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    args: serde_json::Value,
}

#[derive(Debug, Deserialize, Default)]
struct ToolExecWire {
    #[serde(default)]
    entry: ToolEntryWire,
}

#[derive(Debug, Deserialize, Default)]
struct ToolEntryWire {
    #[serde(default)]
    call_id: String,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    input: serde_json::Value,
    #[serde(default)]
    output: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

/// 小脑决策摘要（F3 放行）—— 字段对应 common::api::focus::CerebellumDecidedEvent
/// 的出口投影（顶层已补 agent_id，`answers[].summary` 已脱敏）。
#[derive(Debug, Deserialize, Default)]
struct CerebellumWire {
    #[serde(default)]
    event_id: String,
    #[serde(default)]
    scenes: Vec<String>,
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    degraded: Option<String>,
    #[serde(default)]
    latency_ms: u64,
    #[serde(default)]
    answers: Vec<CerebellumAnswerWire>,
}

#[derive(Debug, Deserialize, Default)]
struct CerebellumAnswerWire {
    #[serde(default)]
    qid: String,
    #[serde(default)]
    summary: String,
}

// ============================== SSE → FeedEntry ==============================

fn cerebellum_entry(value: &serde_json::Value, at_ms: i64) -> Option<FeedEntry> {
    let w: CerebellumWire = serde_json::from_value(value.clone()).ok()?;
    // 场景 / 结论 / 各题摘要三样全空 = 空壳帧，不产行
    if w.scenes.is_empty() && w.outcome.is_empty() && w.answers.is_empty() {
        return None;
    }
    let scenes_text = w
        .scenes
        .iter()
        .map(|s| cerebellum_scene_label(s))
        .collect::<Vec<_>>()
        .join("/");
    let outcome_text = cerebellum_outcome_label(&w.outcome, w.degraded.as_deref());
    let first_summary = w
        .answers
        .iter()
        .map(|a| a.summary.trim())
        .find(|s| !s.is_empty());
    // 行内只显示 title（收起态 1 行 / 展开态每行），把「判了什么」放这里，
    // 口径对齐 live_center apply_cerebellum：scenes · outcome · 首条 answer 摘要 · 耗时
    let lead = match first_summary {
        Some(summary) => summary.to_string(),
        None => outcome_text.clone(),
    };
    let title = if scenes_text.is_empty() {
        brief(&format!("小脑 · {lead}"), CEREBELLUM_TITLE_MAX)
    } else {
        brief(
            &format!("小脑 · {scenes_text} · {lead}"),
            CEREBELLUM_TITLE_MAX,
        )
    };
    let subtitle = format!(
        "{outcome_text} · {} 题 · {}",
        w.answers.len(),
        format_duration(w.latency_ms)
    );
    let mut body = String::new();
    body.push_str(&format!(
        "场景：{}\n",
        if scenes_text.is_empty() {
            "（未标注）"
        } else {
            scenes_text.as_str()
        }
    ));
    body.push_str(&format!("结论：{outcome_text}\n"));
    body.push_str(&format!("耗时：{}\n", format_duration(w.latency_ms)));
    if !w.answers.is_empty() {
        body.push_str("\n[各题结论]\n");
        for a in &w.answers {
            let qid = if a.qid.is_empty() {
                "-"
            } else {
                a.qid.as_str()
            };
            let summary = if a.summary.trim().is_empty() {
                "（空）"
            } else {
                a.summary.trim()
            };
            body.push_str(&format!("{qid}：{summary}\n"));
        }
    }
    // 合并键 = cerebellum:{event_id}（TL 2026-12-26 裁定：多条并列，不累加计数）。
    // 每条小脑决策是一次独立事件（event_id 唯一）；同 key 原地更新只用于同一事件的
    // 多阶段（同轮 think 输出续写 / tool started→executed）。event_id 缺失时退
    // cerebellum:{at_ms}，至少不让不同时刻的事件互相覆盖。
    let key = if w.event_id.is_empty() {
        format!("cerebellum:{at_ms}")
    } else {
        format!("cerebellum:{}", w.event_id)
    };
    Some(FeedEntry {
        key,
        kind: FeedKind::Cerebellum,
        title,
        subtitle,
        body,
        markdown: false,
        at_ms,
        call_id: None,
        intent: None,
    })
}

/// 小脑 outcome → 显示标签（`ok` = 正常出结论；其余是降级原因，词表复用留痕表）
fn cerebellum_outcome_label(outcome: &str, degraded: Option<&str>) -> String {
    if outcome.is_empty() || outcome == "ok" {
        return "正常".to_string();
    }
    let reason = degraded.filter(|d| !d.is_empty()).unwrap_or(outcome);
    format!("降级·{}", degraded_label(Some(reason)))
}
// ============================== SSE → FeedEntry ==============================

fn think_entry(value: &serde_json::Value, at_ms: i64) -> Option<FeedEntry> {
    let w: ThinkOutputWire = serde_json::from_value(value.clone()).ok()?;
    let reasoning = w.reasoning.trim();
    let content = w.content.trim();
    // 与 live_center apply_output 同口径：意图识别用 content（结果）优先；
    // 其余场景只展示 reasoning（content 是最终 message，由聊天区展示）。
    let is_intent = w.scene == "intent-analyze";
    let (display_text, brief_text) = if is_intent {
        if !content.is_empty() {
            (format!("```json\n{content}\n```"), content.to_string())
        } else if !reasoning.is_empty() {
            (reasoning.to_string(), reasoning.to_string())
        } else {
            return None;
        }
    } else {
        if reasoning.is_empty() {
            return None;
        }
        (reasoning.to_string(), reasoning.to_string())
    };
    let round = w.round + 1;
    Some(FeedEntry {
        key: format!("think:{}:{}", w.run_id, round),
        kind: FeedKind::Think,
        title: brief(&brief_text, THINK_TITLE_MAX),
        subtitle: format!("第 {round} 轮思考 · {} 字", display_text.chars().count()),
        body: format!(
            "场景：{}\n轮次：第 {round} 轮\n\n{display_text}",
            scene_label(&w.scene)
        ),
        markdown: true,
        at_ms,
        call_id: None,
        intent: None,
    })
}

fn tool_started_entry(value: &serde_json::Value, at_ms: i64) -> Option<FeedEntry> {
    let w: ToolStartedWire = serde_json::from_value(value.clone()).ok()?;
    if w.call_id.is_empty() {
        return None;
    }
    let args_preview = brief(&value_text(&w.args), 48);
    let intent = w
        .intent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| brief(s, TOOL_INTENT_TITLE_MAX));
    let title = intent
        .clone()
        .unwrap_or_else(|| format!("调用 · {}", w.tool_name));
    let subtitle = if intent.is_some() {
        format!("运行中 · {}", w.tool_name)
    } else {
        format!("运行中 · {args_preview}")
    };
    let mut body = String::new();
    body.push_str(&format!("调用 ID：{}\n", w.call_id));
    body.push_str(&format!("工具：{}\n", w.tool_name));
    if let Some(intent) = &intent {
        body.push_str(&format!("意图：{intent}\n"));
    }
    body.push_str(&format!("\n[入参]\n{}", pretty_value(&w.args)));
    Some(FeedEntry {
        key: format!("tool:{}", w.call_id),
        kind: FeedKind::Tool,
        title,
        subtitle,
        body,
        markdown: false,
        at_ms,
        call_id: Some(w.call_id),
        intent,
    })
}

fn tool_executed_entry(value: &serde_json::Value, at_ms: i64) -> Option<FeedEntry> {
    let w: ToolExecWire = serde_json::from_value(value.clone()).ok()?;
    let e = w.entry;
    if e.call_id.is_empty() {
        return None;
    }
    let failed = e.status.as_deref() == Some("Failed") || e.error.is_some();
    let tail = result_tail(e.duration_ms, e.error.as_deref(), e.output.as_ref());
    let title = if failed {
        format!("失败 · {}", e.tool_name)
    } else {
        format!("完成 · {}", e.tool_name)
    };
    let body = tool_detail_body(
        &e.call_id,
        &e.tool_name,
        e.duration_ms,
        e.error.as_deref(),
        &e.input,
        e.output.as_ref(),
    );
    Some(FeedEntry {
        key: format!("tool:{}", e.call_id),
        kind: FeedKind::Tool,
        title,
        subtitle: format!("{} · {tail}", e.tool_name),
        body,
        markdown: false,
        at_ms,
        call_id: Some(e.call_id),
        intent: None,
    })
}

/// 结果一行摘要（对齐 live_center apply_tool_executed 的 result_tail）
fn result_tail(
    duration_ms: u64,
    error: Option<&str>,
    output: Option<&serde_json::Value>,
) -> String {
    if let Some(err) = error {
        format!("失败 · {}", brief(err, 46))
    } else {
        let out = output.map(value_text).unwrap_or_default();
        if out.is_empty() {
            format!("完成 · {}", format_duration(duration_ms))
        } else {
            format!(
                "完成 · {} · {}",
                format_duration(duration_ms),
                brief(&out, 34)
            )
        }
    }
}

/// 工具详情正文（调用 ID / 工具 / 耗时 / 错误 / 入参 / 结果）
fn tool_detail_body(
    call_id: &str,
    tool_name: &str,
    duration_ms: u64,
    error: Option<&str>,
    input: &serde_json::Value,
    output: Option<&serde_json::Value>,
) -> String {
    let mut body = String::new();
    body.push_str(&format!("调用 ID：{call_id}\n"));
    body.push_str(&format!("工具：{tool_name}\n"));
    body.push_str(&format!("耗时：{}\n", format_duration(duration_ms)));
    if let Some(err) = error {
        body.push_str(&format!("错误：{err}\n"));
    }
    body.push_str(&format!("\n[入参]\n{}", pretty_value(input)));
    if let Some(out) = output {
        body.push_str(&format!("\n\n[结果]\n{}", pretty_value(out)));
    }
    body
}

// ============================== query → FeedEntry（首屏 / 兜底） ==============================

/// 取该轮可读文本：推理摘要优先，空则退回助手文本
fn round_text(round: &ThinkTraceRoundDto) -> String {
    let reasoning = round.reasoning.join("\n");
    if !reasoning.trim().is_empty() {
        return reasoning;
    }
    round.assistant_text.clone().unwrap_or_default()
}

/// 思考轨迹（query）→ 该 Agent 的思考条目（取最后一轮有文本的轮次做摘要）
pub fn think_entries_from_trace(item: &ThinkTraceListItem) -> Vec<FeedEntry> {
    let Some(round) = item
        .rounds
        .iter()
        .rev()
        .find(|r| !round_text(r).trim().is_empty())
    else {
        return Vec::new();
    };
    let text = round_text(round);
    let text = text.trim();
    let round_no = round.round;
    vec![FeedEntry {
        key: format!("think:{}:{}", item.run_id, round_no),
        kind: FeedKind::Think,
        title: brief(text, THINK_TITLE_MAX),
        subtitle: format!("第 {round_no} 轮思考 · {} 字", text.chars().count()),
        body: format!(
            "场景：{}\n轮次：第 {round_no} 轮\n\n{text}",
            scene_label(&item.scene)
        ),
        markdown: true,
        at_ms: item.created_at as i64,
        call_id: None,
        intent: None,
    }]
}

/// 工具调用记录（query）→ 工具条目（与 SSE 的 tool:{call_id} 同 key，可直接去重）
pub fn tool_entry_from_detail(e: &ToolCallEntryDetail) -> FeedEntry {
    let failed = matches!(e.status, ToolCallStatusDto::Failed) || e.error.is_some();
    let tail = result_tail(e.duration_ms, e.error.as_deref(), e.output.as_ref());
    let title = if failed {
        format!("失败 · {}", e.tool_name)
    } else {
        format!("完成 · {}", e.tool_name)
    };
    let body = tool_detail_body(
        &e.call_id,
        &e.tool_name,
        e.duration_ms,
        e.error.as_deref(),
        &e.input,
        e.output.as_ref(),
    );
    FeedEntry {
        key: format!("tool:{}", e.call_id),
        kind: FeedKind::Tool,
        title,
        subtitle: format!("{} · {tail}", e.tool_name),
        body,
        markdown: false,
        at_ms: e.started_at as i64,
        call_id: Some(e.call_id.clone()),
        intent: None,
    }
}

// ============================== 本地流状态（按 agent_id 分组） ==============================

/// 每个 Agent 一份本地事件流（最新在前，≤ [`MAX_FEED_ITEMS`] 条）
pub type AgentFeeds = HashMap<String, Vec<FeedEntry>>;

/// query 结果（思考轨迹 + 工具调用）→ 按 agent_id 分组的快照
///
/// 每 Agent 按 at_ms 倒序保留最近 [`MAX_FEED_ITEMS`] 条。
pub fn snapshot_from_queries(
    think_traces: &[ThinkTraceListItem],
    tool_entries: &[ToolCallEntryDetail],
) -> AgentFeeds {
    let mut feeds: AgentFeeds = HashMap::new();
    for trace in think_traces {
        for entry in think_entries_from_trace(trace) {
            feeds.entry(trace.agent_id.clone()).or_default().push(entry);
        }
    }
    for detail in tool_entries {
        if let Some(agent_id) = detail.agent_id.as_deref() {
            feeds
                .entry(agent_id.to_string())
                .or_default()
                .push(tool_entry_from_detail(detail));
        }
    }
    for list in feeds.values_mut() {
        list.sort_by_key(|a| std::cmp::Reverse(a.at_ms));
        list.truncate(MAX_FEED_ITEMS);
    }
    feeds
}

/// 并入一条事件（最新在前；同 key 原地更新并置顶；超上限丢最旧）
pub fn push_entry(feeds: &mut AgentFeeds, agent_id: &str, entry: FeedEntry) {
    let list = feeds.entry(agent_id.to_string()).or_default();
    upsert_entry(list, entry);
}

/// 把快照并入现有流（首屏补屏 / 兜底轮询）：同 key 去重，每 Agent 仍 ≤ 上限
pub fn merge_feeds(feeds: &mut AgentFeeds, snapshot: AgentFeeds) {
    for (agent_id, entries) in snapshot {
        for entry in entries {
            push_entry(feeds, &agent_id, entry);
        }
    }
    for list in feeds.values_mut() {
        list.sort_by_key(|a| std::cmp::Reverse(a.at_ms));
        list.truncate(MAX_FEED_ITEMS);
    }
}

fn upsert_entry(list: &mut Vec<FeedEntry>, incoming: FeedEntry) {
    if let Some(pos) = list.iter().position(|e| e.key == incoming.key) {
        let existing = list.remove(pos);
        list.insert(0, merge_same_key(existing, incoming));
    } else {
        list.insert(0, incoming);
    }
    list.truncate(MAX_FEED_ITEMS);
}

/// 同 key 合并：工具调用 started → executed 原地演进，有意图时保留意图标题
/// （对齐 live_center apply_tool_executed 的「有意图保留意图主标题」口径）；
/// 其余同 key（同轮思考的后续输出）以后到的为准。
fn merge_same_key(old: FeedEntry, incoming: FeedEntry) -> FeedEntry {
    if old.kind == FeedKind::Tool && incoming.kind == FeedKind::Tool && old.intent.is_some() {
        let mut merged = incoming;
        merged.title = old.title;
        merged.intent = old.intent;
        return merged;
    }
    incoming
}

// ============================== 文本工具 ==============================

/// 单行化 + 按字符数截断（不切断多字节），口径同 live_center::brief
fn brief(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let mut out: String = one_line.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn pretty_value(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn think_event(round: usize, run_id: &str, reasoning: &str) -> serde_json::Value {
        serde_json::json!({
            "kind": "agent.think.output",
            "agent_id": "agt-1",
            "scene": "awaken",
            "run_id": run_id,
            "round": round,
            "reasoning": reasoning,
            "content": "",
            "created_at": 1_700_000_000_000i64
        })
    }

    fn tool_started_event() -> serde_json::Value {
        serde_json::json!({
            "kind": "agent.tool.started",
            "agent_id": "agt-1",
            "call_id": "c1",
            "tool_name": "shell_exec",
            "intent": "跑一下测试",
            "args": {"cmd": "cargo test"},
            "created_at": 1_700_000_000_000i64
        })
    }

    fn tool_executed_event() -> serde_json::Value {
        serde_json::json!({
            "kind": "agent.tool.executed",
            "agent_id": "agt-1",
            "entry": {
                "call_id": "c1",
                "tool_name": "shell_exec",
                "duration_ms": 1200,
                "input": {"cmd": "cargo test"},
                "output": "ok",
                "error": null,
                "status": "Completed"
            },
            "created_at": 1_700_000_001_200i64
        })
    }

    fn cerebellum_event() -> serde_json::Value {
        serde_json::json!({
            "kind": "agent.cerebellum.decided",
            "agent_id": "agt-1",
            "event_id": "evt-1",
            "scenes": ["entry_gate"],
            "outcome": "ok",
            "degraded": null,
            "latency_ms": 180,
            "answers": [{"qid": "route", "summary": "需完整思考"}],
            "created_at": 1_700_000_002_000i64
        })
    }

    #[test]
    fn filter_table_keeps_think_tool_and_cerebellum() {
        assert!(FeedKind::Think.kept());
        assert!(FeedKind::Tool.kept());
        assert!(
            FeedKind::Cerebellum.kept(),
            "F3：小脑决策按 AMan 口径改判保留"
        );
        for kind in [
            FeedKind::Lifecycle,
            FeedKind::Brain,
            FeedKind::ReflexSample,
            FeedKind::ReflexChange,
            FeedKind::ReflexDecision,
        ] {
            assert!(!kind.kept(), "{kind:?} 应被剔除");
        }
    }

    #[test]
    fn parse_sse_drops_flow_events() {
        let flow = [
            serde_json::json!({"kind":"agent.think.graph","agent_id":"agt-1","created_at":1}),
            serde_json::json!({"kind":"agent.think.round","agent_id":"agt-1","created_at":1}),
            serde_json::json!({"kind":"agent.reflex.output","agent_id":"agt-1","output_kind":"reflex_sample"}),
            serde_json::json!({"kind":"agent.reflex.output","agent_id":"agt-1","output_kind":"signal_observed"}),
            serde_json::json!({"kind":"something.unknown","agent_id":"agt-1"}),
        ];
        for v in flow {
            assert_eq!(parse_sse(&v), None, "{v} 应被过滤");
        }
    }

    #[test]
    fn parse_sse_cerebellum_decided_builds_entry() {
        let Some(FeedSignal::Entry { agent_id, entry }) = parse_sse(&cerebellum_event()) else {
            panic!("小脑决策应产出 Entry");
        };
        assert_eq!(agent_id, "agt-1");
        assert_eq!(entry.kind, FeedKind::Cerebellum);
        assert_eq!(entry.key, "cerebellum:evt-1");
        assert_eq!(entry.subtitle, "正常 · 1 题 · 180ms");
        assert!(entry.body.contains("场景：入口门"));
        assert!(entry.body.contains("结论：正常"));
        assert!(entry.body.contains("route：需完整思考"));
        assert!(!entry.markdown);
        assert_eq!(entry.at_ms, 1_700_000_002_000);
    }

    #[test]
    fn cerebellum_degraded_uses_degraded_reason_label() {
        let mut v = cerebellum_event();
        v["outcome"] = serde_json::json!("timeout");
        v["degraded"] = serde_json::json!("timeout");
        v["answers"] = serde_json::json!([]);
        let Some(FeedSignal::Entry { entry, .. }) = parse_sse(&v) else {
            panic!("降级的小脑决策也应产出 Entry");
        };
        assert_eq!(entry.subtitle, "降级·超时 · 0 题 · 180ms");
        assert_eq!(entry.title, "小脑 · 入口门 · 降级·超时");
    }

    #[test]
    fn cerebellum_events_are_parallel_rows_by_event_id() {
        let mut feeds = AgentFeeds::new();
        for (event_id, summary) in [("evt-1", "需完整思考"), ("evt-2", "琐碎直回")] {
            let mut v = cerebellum_event();
            v["event_id"] = serde_json::json!(event_id);
            v["answers"] = serde_json::json!([{"qid": "route", "summary": summary}]);
            let Some(FeedSignal::Entry { agent_id, entry }) = parse_sse(&v) else {
                panic!("小脑决策应产出 Entry");
            };
            push_entry(&mut feeds, &agent_id, entry);
        }
        let list = &feeds["agt-1"];
        assert_eq!(list.len(), 2, "不同 event_id 应多条并列（TL 口径）");
        assert_eq!(list[0].key, "cerebellum:evt-2", "最新在前");
        assert_eq!(list[0].title, "小脑 · 入口门 · 琐碎直回");
        assert_eq!(list[1].key, "cerebellum:evt-1");
    }

    #[test]
    fn cerebellum_without_event_id_falls_back_to_at_ms_key() {
        let mut v = cerebellum_event();
        v.as_object_mut().unwrap().remove("event_id");
        let Some(FeedSignal::Entry { entry, .. }) = parse_sse(&v) else {
            panic!("小脑决策应产出 Entry");
        };
        assert_eq!(entry.key, "cerebellum:1700000002000");
    }
    #[test]
    fn cerebellum_empty_frame_is_skipped() {
        let v = serde_json::json!({
            "kind": "agent.cerebellum.decided",
            "agent_id": "agt-1",
            "scenes": [],
            "outcome": "",
            "answers": [],
            "created_at": 1
        });
        assert_eq!(parse_sse(&v), None);
    }

    #[test]
    fn parse_sse_think_output_builds_entry() {
        let Some(FeedSignal::Entry { agent_id, entry }) =
            parse_sse(&think_event(0, "run-1", "先看看代码再动手"))
        else {
            panic!("think output 应产出 Entry");
        };
        assert_eq!(agent_id, "agt-1");
        assert_eq!(entry.kind, FeedKind::Think);
        assert_eq!(entry.title, "先看看代码再动手");
        assert_eq!(entry.subtitle, "第 1 轮思考 · 8 字");
        assert!(entry.body.contains("场景：唤醒"));
        assert!(entry.markdown);
        assert_eq!(entry.key, "think:run-1:1");
        assert_eq!(entry.at_ms, 1_700_000_000_000);
    }

    #[test]
    fn parse_sse_think_output_without_text_is_skipped() {
        let empty = think_event(0, "run-1", "   ");
        assert_eq!(parse_sse(&empty), None);
    }

    #[test]
    fn parse_sse_resync_is_a_signal() {
        let v = serde_json::json!({"kind": "focus.resync", "skipped": 3});
        assert_eq!(parse_sse(&v), Some(FeedSignal::Resync));
    }

    #[test]
    fn tool_started_then_executed_keeps_intent_title() {
        let mut feeds = AgentFeeds::new();
        let Some(FeedSignal::Entry { agent_id, entry }) = parse_sse(&tool_started_event()) else {
            panic!("started 应产出 Entry");
        };
        push_entry(&mut feeds, &agent_id, entry);
        assert_eq!(feeds["agt-1"][0].title, "跑一下测试");
        assert_eq!(feeds["agt-1"][0].subtitle, "运行中 · shell_exec");

        let Some(FeedSignal::Entry { agent_id, entry }) = parse_sse(&tool_executed_event()) else {
            panic!("executed 应产出 Entry");
        };
        push_entry(&mut feeds, &agent_id, entry);
        let list = &feeds["agt-1"];
        assert_eq!(list.len(), 1, "同 call_id 应原地合并，不新增行");
        assert_eq!(list[0].title, "跑一下测试", "有意图时保留意图标题");
        assert!(list[0].subtitle.contains("完成"));
        assert!(list[0].subtitle.contains("1.2s"));
    }

    #[test]
    fn tool_executed_without_started_uses_status_title() {
        let Some(FeedSignal::Entry { entry, .. }) = parse_sse(&tool_executed_event()) else {
            panic!("executed 应产出 Entry");
        };
        assert_eq!(entry.title, "完成 · shell_exec");
    }

    #[test]
    fn feed_is_capped_to_max_items() {
        let mut feeds = AgentFeeds::new();
        for round in 0..(MAX_FEED_ITEMS + 3) {
            let v = think_event(round, "run-1", &format!("思考 {round}"));
            let Some(FeedSignal::Entry { agent_id, entry }) = parse_sse(&v) else {
                panic!("think 应产出 Entry");
            };
            push_entry(&mut feeds, &agent_id, entry);
        }
        assert_eq!(feeds["agt-1"].len(), MAX_FEED_ITEMS);
        assert_eq!(
            feeds["agt-1"][0].title,
            format!("思考 {}", MAX_FEED_ITEMS + 2)
        );
    }

    #[test]
    fn same_key_event_replaces_in_place() {
        let mut feeds = AgentFeeds::new();
        for text in ["第一版", "第二版"] {
            let v = think_event(0, "run-1", text);
            let Some(FeedSignal::Entry { agent_id, entry }) = parse_sse(&v) else {
                panic!("think 应产出 Entry");
            };
            push_entry(&mut feeds, &agent_id, entry);
        }
        assert_eq!(feeds["agt-1"].len(), 1);
        assert_eq!(feeds["agt-1"][0].title, "第二版");
    }

    #[test]
    fn snapshot_groups_by_agent_and_merges() {
        let trace = ThinkTraceListItem {
            run_id: "run-9".to_string(),
            agent_id: "agt-2".to_string(),
            scene: "awaken".to_string(),
            created_at: 500,
            rounds: vec![ThinkTraceRoundDto {
                round: 2,
                reasoning: vec!["快照里的思考".to_string()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let detail = ToolCallEntryDetail {
            call_id: "c9".to_string(),
            tool_id: "t9".to_string(),
            tool_name: "grep".to_string(),
            agent_id: Some("agt-2".to_string()),
            task_id: None,
            project_id: None,
            started_at: 600,
            finished_at: 700,
            duration_ms: 100,
            input: serde_json::json!({"q": "x"}),
            output: None,
            error: None,
            status: ToolCallStatusDto::Completed,
            metadata: serde_json::Value::Null,
        };
        let snapshot = snapshot_from_queries(&[trace], &[detail]);
        let list = &snapshot["agt-2"];
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].key, "tool:c9", "按 at_ms 倒序：工具（600）在前");
        assert_eq!(list[1].key, "think:run-9:2");

        // 并入按 key 去重（重复快照不涨条数）
        let mut feeds = snapshot.clone();
        merge_feeds(&mut feeds, snapshot);
        assert_eq!(feeds["agt-2"].len(), 2);
    }
}
