//! 思考轮次时间线（ThinkTracesTab / Agent 轨迹面板共用）
//!
//! 逐轮展示：左侧轮次 + 裁决（竖排撑满两行）、中间 token 明细 2×2、
//! 右侧思考强度与耗时上下两行，以及推理摘要、模型输出、工具调用。
//!
//! 长文本先给预览，超出部分用原生 `<details>` 展开全文。

use dioxus::prelude::*;

use common::api::ThinkTraceRoundDto;
use common::enums::ThinkingIntensity;

use crate::components::thinking_intensity_field::thinking_intensity_label;
use crate::utils::number::format_compact_count;
use crate::utils::time::format_duration;

/// 思考文本预览长度（字符）：超出部分折叠
const TEXT_PREVIEW_CHARS: usize = 160;

/// 推理摘要首条预览长度（字符）：多轮思考时避免卡片过长
const REASONING_PREVIEW_CHARS: usize = 120;

/// 按字符截断预览（避免 UTF-8 边界），超长追加省略号
fn preview_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    format!("{}…", text.chars().take(max_chars).collect::<String>())
}

/// 是否需要折叠（内容超出预览长度）
fn needs_expand(text: &str, max_chars: usize) -> bool {
    text.chars().count() > max_chars
}

/// 裁决结果 → 中文文案
fn decision_label(decision: &str) -> &str {
    match decision {
        "final" => "最终回复",
        "continue" => "继续",
        "reflect" => "自省",
        "exit" => "退出",
        other => other,
    }
}

/// 裁决结果 → DaisyUI badge 配色
fn decision_class(decision: &str) -> &'static str {
    match decision {
        "final" => "badge badge-sm badge-success badge-soft",
        "reflect" => "badge badge-sm badge-warning badge-soft",
        "exit" => "badge badge-sm badge-error badge-soft",
        _ => "badge badge-sm badge-ghost",
    }
}

/// 反射决策来源 → 中文文案（未知来源原样透出）
fn reflex_source_label(source: &str) -> &str {
    match source {
        "ruleset" => "规则直判",
        "cerebellum" => "小脑裁决",
        "fallback" => "降级回退",
        "unavailable" => "不可决策",
        other => other,
    }
}

/// 反射 round 的输入/输出详情：摘要平铺，细节折叠。
///
/// 规则直判只有摘要；升级小脑才带 request/weights/needs_reflection。
/// 这里不拆分字段，避免前端为每种场景各写一套渲染又和后端详情漂移。
#[component]
fn ReflexRoundDetail(value: serde_json::Value) -> Element {
    let source = value
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("reflex")
        .to_string();
    let needs_reflection = value
        .pointer("/cerebellum/needs_reflection")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let frame_kind = value
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let sampled = frame_kind == "sample";
    let changed = frame_kind == "change";
    let detail = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    rsx! {
        div { class: "rounded border border-base-300/70 bg-base-100 p-1.5 space-y-1",
            div { class: "flex items-center gap-2 flex-wrap",
                span { class: "badge badge-xs badge-info badge-soft", "{reflex_source_label(&source)}" }
                if sampled {
                    span { class: "badge badge-xs badge-ghost", "抽样摘要" }
                }
                if changed {
                    span { class: "badge badge-xs badge-success badge-soft", "明显变化" }
                }
                if needs_reflection {
                    span { class: "badge badge-xs badge-warning badge-soft", "待反思" }
                }
            }
            details {
                summary { class: "cursor-pointer text-[11px] text-base-content/50", "输入 / 输出详情" }
                pre { class: "mt-1 whitespace-pre-wrap break-all text-[11px] text-base-content/60", "{detail}" }
            }
        }
    }
}

/// 工具执行状态 → 中文文案
fn tool_status_label(status: &str) -> &str {
    match status {
        "ok" => "成功",
        "error" => "失败",
        "blocked" => "已拦截",
        "not_found" => "未找到",
        "pending" => "待执行",
        other => other,
    }
}

/// 工具执行状态 → DaisyUI badge 配色
fn tool_status_class(status: &str) -> &'static str {
    match status {
        "ok" => "badge badge-xs badge-success badge-soft",
        "error" | "not_found" => "badge badge-xs badge-error badge-soft",
        "blocked" => "badge badge-xs badge-warning badge-soft",
        _ => "badge badge-xs badge-ghost",
    }
}

/// 思考强度 → DaisyUI badge 配色（绿 → 黄 → 红，与分数从低到高同向）
fn intensity_class(intensity: Option<ThinkingIntensity>) -> &'static str {
    match intensity {
        None => "badge badge-xs badge-ghost",
        Some(i) if i.score() <= 33 => "badge badge-xs badge-success badge-soft",
        Some(i) if i.score() <= 66 => "badge badge-xs badge-warning badge-soft",
        Some(_) => "badge badge-xs badge-error badge-soft",
    }
}

/// 多轮聚合摘要（列表折叠态用）
///
/// 折叠条目想回答「跑了几轮 / 花了多少 token / 多久」，答案都在已落盘的
/// `rounds` 里，前端叠加即可 —— 不为它新增后端字段，也不为它再要一次请求。
///
/// ⚠️ 刻意**不含**「第 N/M 轮」的分母：运行时实际会跑几轮不可知（可能提前
/// final / exit，也可能因意图修订折返重跑），拿配置预算当分母等于把「预算」
/// 说成「实际」。所以只给已记录轮数，配合「进行中」徽章表达还在增长。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoundStats {
    /// 已记录的轮数
    pub recorded: usize,
    /// 累计口径下最后一个完成的轮次编号（跨压缩累计；0 = 尚无任何一轮）
    pub last_round: usize,
    /// 累计输入 token
    pub input_tokens: u64,
    /// 累计输出 token（含思考 token）
    pub output_tokens: u64,
    /// 累计提示缓存命中 token
    pub cached_tokens: u64,
    /// 累计思考/推理 token（已包含在输出内）
    pub reasoning_tokens: u64,
    /// 累计模型调用耗时
    pub duration_ms: u64,
    /// 强度：取最后一轮实际下发的（各轮一致时即全程强度）
    pub intensity: Option<ThinkingIntensity>,
    /// 是否出现过逐轮不同的强度（true 时 `intensity` 只代表最新一轮）
    pub intensity_varies: bool,
}

/// 把多轮明细叠加成一条摘要
pub fn summarize_rounds(rounds: &[ThinkTraceRoundDto]) -> RoundStats {
    let mut stats = RoundStats {
        recorded: rounds.len(),
        ..Default::default()
    };
    let mut first: Option<ThinkingIntensity> = None;
    for r in rounds {
        stats.input_tokens = stats.input_tokens.saturating_add(r.input_tokens);
        stats.output_tokens = stats.output_tokens.saturating_add(r.output_tokens);
        stats.cached_tokens = stats.cached_tokens.saturating_add(r.cached_tokens);
        stats.reasoning_tokens = stats.reasoning_tokens.saturating_add(r.reasoning_tokens);
        stats.duration_ms = stats.duration_ms.saturating_add(r.duration_ms);
        // 行序即轮次序，但取 max 更稳：合并片段时不依赖顺序假设
        stats.last_round = stats.last_round.max(r.round);
        if let Some(i) = r.thinking_intensity {
            match first {
                None => first = Some(i),
                Some(f) if f.score() != i.score() => stats.intensity_varies = true,
                _ => {}
            }
            stats.intensity = Some(i);
        }
    }
    stats
}

/// 轮次进度文案：`3 轮`；跨压缩时追加紧凑的累计编号 `· #N`（如 `2 轮 · #8`）。
///
/// ⚠️ 不因 `finished=false` 加「已」字：进行中/已完成同文案，状态交给下方那行
/// （「图信息待收尾」/「X 步 · advisor Y」）表达，避免两处重复、也更短。
/// 轮次编号跨压缩累计，与本片段轮数不一致时两个都给，否则会让人以为丢了轮次。
/// ⚠️ 这里刻意用 `· #N` 记号而不是「（累计第 N 轮）」：一是后者太长，会把同行右侧
/// 的 token / 强度挤走；二是 `#` 表示「编号」而非「分母/预算」，避免重引「第 N/M
/// 轮」的误读。完整语义放到悬停提示里。
pub fn round_progress_label(rounds: &[ThinkTraceRoundDto], finished: bool) -> String {
    let stats = summarize_rounds(rounds);
    if stats.recorded == 0 {
        return if finished {
            "0 轮".to_string()
        } else {
            "尚未开始".to_string()
        };
    }
    if stats.last_round == stats.recorded {
        format!("{} 轮", stats.recorded)
    } else {
        format!("{} 轮 · #{}", stats.recorded, stats.last_round)
    }
}

/// token 明细 2×2 badge 网格（逐轮时间线 + 折叠态概览共用）
///
/// 顺序按「左列入/出单字、右列缓存/思考两字」排布；时间线传**单轮**值、
/// 折叠概览传**累计**值，配色与文案保持同一套，避免两种视觉读法。
#[component]
fn TokenBadgeGrid(
    input_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
) -> Element {
    let input_text = format_compact_count(input_tokens);
    let cached_text = format_compact_count(cached_tokens);
    let output_text = format_compact_count(output_tokens);
    let reasoning_text = format_compact_count(reasoning_tokens);
    rsx! {
        div { class: "grid grid-cols-2 gap-1 ml-auto shrink-0",
            span {
                class: "badge badge-xs badge-info badge-soft font-mono justify-start min-w-[60px]",
                title: "输入（prompt）token",
                "入 {input_text}"
            }
            span {
                class: "badge badge-xs badge-success badge-soft font-mono justify-start min-w-[60px]",
                title: "提示缓存命中的输入 token；provider 未上报时为 0，不代表未命中",
                "缓存 {cached_text}"
            }
            span {
                class: "badge badge-xs badge-accent badge-soft font-mono justify-start min-w-[60px]",
                title: "输出（completion）token；含思考 token",
                "出 {output_text}"
            }
            span {
                class: "badge badge-xs badge-warning badge-soft font-mono justify-start min-w-[60px]",
                title: "思考/推理消耗的 token，已包含在输出 token 内",
                "思考 {reasoning_text}"
            }
        }
    }
}

/// 右栏：强度 + 耗时上下两行（逐轮时间线 + 折叠态概览共用）
///
/// `scope` 只影响悬停文案（"本轮" / "累计"）；`intensity_note` 在逐轮强度
/// 不一致时补一句说明（只有累计概览会传）。
#[component]
fn IntensityDurationColumn(
    intensity: Option<ThinkingIntensity>,
    duration_ms: u64,
    scope: &'static str,
    intensity_note: Option<&'static str>,
) -> Element {
    let intensity_text = intensity
        .map(thinking_intensity_label)
        .unwrap_or_else(|| "思考·未启用".to_string());
    let duration_text = format_duration(duration_ms);
    let intensity_title = format!(
        "{scope}实际下发的思考强度（0–100 分；未启用时请求体不下发该字段）{}",
        intensity_note.map_or(String::new(), |n| format!("；{n}"))
    );
    let duration_title = format!("{scope}模型调用耗时");
    rsx! {
        div { class: "flex flex-col items-end gap-1 shrink-0",
            span {
                class: "{intensity_class(intensity)}",
                title: "{intensity_title}",
                "{intensity_text}"
            }
            span {
                class: "text-[11px] text-base-content/50 font-mono",
                title: "{duration_title}",
                "{duration_text}"
            }
        }
    }
}

/// 思考轮次时间线
///
/// 强度按轮记录（同一 run 内目前各轮相同，未来可逐轮动态调整）。
#[component]
pub fn ThinkRoundsTimeline(rounds: Vec<ThinkTraceRoundDto>) -> Element {
    if rounds.is_empty() {
        return rsx! {};
    }
    rsx! {
        div {
            label { class: "form-label", "轮次时间线（{rounds.len()} 轮）" }
            div { class: "space-y-2",
                for r in rounds.iter() {
                    {
                        let round_no = r.round;
                        let decision = r.decision.clone();
                        let assistant = r.assistant_text.clone();
                        let assistant_preview = assistant
                            .as_deref()
                            .map(|t| preview_text(t, TEXT_PREVIEW_CHARS));
                        let assistant_expand = assistant
                            .as_deref()
                            .is_some_and(|t| needs_expand(t, TEXT_PREVIEW_CHARS));
                        let reasoning = r.reasoning.clone();
                        let tools = r.tool_calls.clone();
                        let reflex = r.reflex.clone();
                        rsx! {
                            div {
                                key: "{round_no}",
                                class: "rounded-md border border-base-300 bg-base-200/40 p-2 space-y-1.5",
                                // 顶行：普通图轮次显示 token/强度；反射轮次只有动作与耗时
                                if let Some(reflex_detail) = reflex.clone() {
                                    div { class: "flex flex-wrap items-center gap-2",
                                        div { class: "flex flex-col items-start justify-center gap-1 shrink-0",
                                            span { class: "text-sm font-semibold whitespace-nowrap leading-none", "第 {round_no} 次操作" }
                                            if let Some(decision) = decision.clone() {
                                                span { class: decision_class(&decision), "{decision_label(&decision)}" }
                                            }
                                        }
                                        span {
                                            class: "ml-auto text-[11px] text-base-content/50 font-mono",
                                            title: "本次决策耗时",
                                            "{format_duration(r.duration_ms)}"
                                        }
                                    }
                                    ReflexRoundDetail { value: reflex_detail }
                                } else {
                                    div { class: "flex flex-wrap items-start gap-2",
                                        div { class: "flex flex-col items-start justify-center gap-1 shrink-0 self-stretch",
                                            span { class: "text-sm font-semibold whitespace-nowrap leading-none", "第 {round_no} 轮" }
                                            if let Some(decision) = decision.clone() {
                                                span { class: decision_class(&decision), "{decision_label(&decision)}" }
                                            }
                                        }
                                        TokenBadgeGrid {
                                            input_tokens: r.input_tokens,
                                            cached_tokens: r.cached_tokens,
                                            output_tokens: r.output_tokens,
                                            reasoning_tokens: r.reasoning_tokens,
                                        }
                                        IntensityDurationColumn {
                                            intensity: r.thinking_intensity,
                                            duration_ms: r.duration_ms,
                                            scope: "本轮",
                                            intensity_note: None,
                                        }
                                    }
                                }
                                // 推理摘要：先给预览，超长折叠
                                if !reasoning.is_empty() {
                                    div { class: "space-y-1",
                                        div { class: "text-[11px] text-base-content/50", "推理摘要" }
                                        for item in reasoning.iter() {
                                            {
                                                let preview = preview_text(item, REASONING_PREVIEW_CHARS);
                                                let expand = needs_expand(item, REASONING_PREVIEW_CHARS);
                                                rsx! {
                                                    div { class: "rounded border border-base-300/60 bg-base-100 p-1.5",
                                                        div { class: "text-xs text-base-content/70 whitespace-pre-wrap break-all", "{preview}" }
                                                        if expand {
                                                            details {
                                                                summary { class: "cursor-pointer text-[11px] text-primary mt-1", "展开全文" }
                                                                pre { class: "mt-1 whitespace-pre-wrap break-all text-[11px] text-base-content/70", "{item}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                // 本轮模型可见文本（工具轮的思考说明）
                                if let Some(preview) = assistant_preview.clone() {
                                    div { class: "space-y-0.5",
                                        div { class: "text-[11px] text-base-content/50", "模型输出" }
                                        div { class: "text-xs text-base-content/70 whitespace-pre-wrap break-all", "{preview}" }
                                        if assistant_expand {
                                            if let Some(text) = assistant.clone() {
                                                details {
                                                    summary { class: "cursor-pointer text-[11px] text-primary", "展开全文" }
                                                    pre { class: "mt-1 whitespace-pre-wrap break-all text-[11px] text-base-content/70", "{text}" }
                                                }
                                            }
                                        }
                                    }
                                }
                                // 本轮工具调用：状态 + 意图说明；入参 / 结果 / 全文统一收进默认收起的「展开详情」
                                for (tool_idx, tool) in tools.iter().enumerate() {
                                    {
                                        let name = tool.name.clone();
                                        let status = tool.status.clone();
                                        let intent = tool.intent.clone();
                                        let arguments = tool.arguments.clone();
                                        let result = tool.result.clone();
                                        let call_id = tool.call_id.clone();
                                        rsx! {
                                            div {
                                                key: "{name}-{tool_idx}",
                                                class: "rounded border border-base-300/70 bg-base-100 p-1.5 space-y-1",
                                                div { class: "flex items-center gap-2 flex-wrap",
                                                    span { class: "text-[11px] font-mono font-semibold", "{name}" }
                                                    span { class: tool_status_class(&status), "{tool_status_label(&status)}" }
                                                    if let Some(id) = call_id.clone() {
                                                        span {
                                                            class: "text-[10px] text-base-content/40 font-mono truncate flex-1 text-right",
                                                            title: "{id}",
                                                            "{preview_text(&id, 24)}"
                                                        }
                                                    }
                                                }
                                                // 模型自述的调用意图：比工具名更直接地表达「这步在干什么」。
                                                // 缺失（模型没写）时整行不渲染，不留空壳。
                                                if let Some(intent) = intent.clone() {
                                                    div {
                                                        class: "text-[11px] text-base-content/75 leading-snug",
                                                        title: "{intent}",
                                                        "{intent}"
                                                    }
                                                }
                                                // 入参 / 结果 / 原文全文统一收进单一折叠入口：默认收起，
                                                // 展开后一次性给出完整入参与结果；收起态只保留上方
                                                // 工具名 / 状态 / call_id / 意图说明（AMan 2026-12-23 定案）。
                                                // 原生 <details> 逐条独立、可反复开合，无需额外状态，
                                                // 多条并列互不干扰。
                                                details {
                                                    class: "group",
                                                    summary {
                                                        class: "cursor-pointer select-none text-[11px] text-base-content/50 hover:text-primary",
                                                        span { class: "group-open:hidden", "展开详情" }
                                                        span { class: "hidden group-open:inline", "收起详情" }
                                                    }
                                                    div { class: "mt-1 space-y-1",
                                                        div { class: "space-y-0.5",
                                                            div { class: "text-[11px] text-base-content/50", "入参" }
                                                            pre { class: "whitespace-pre-wrap break-all text-[11px] text-base-content/60", "{arguments}" }
                                                        }
                                                        if let Some(full) = result.clone() {
                                                            div { class: "space-y-0.5",
                                                                div { class: "text-[11px] text-base-content/50", "结果" }
                                                                pre { class: "whitespace-pre-wrap break-all text-[11px] text-base-content/60", "{full}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 折叠态的轮次概览：与 [`ThinkRoundsTimeline`] 顶行同构的三栏布局
///
/// 左 = 轮次进度 + 图执行信息，中 = token 2×2，右 = 强度 + 累计耗时；
/// 三栏各占两行高，与展开后每一轮的行完全对齐，展开前后不用重新认位置。
/// 复用 `TokenBadgeGrid` / `intensity_class` / `format_duration`，折叠态是
/// **累计值**、时间线是**单轮值**，只有数值口径不同，没有两套视觉读法。
#[component]
pub fn RoundStatsLine(
    rounds: Vec<ThinkTraceRoundDto>,
    finished: bool,
    steps: usize,
    advisor_calls: usize,
    reflex_total_decisions: Option<usize>,
    reflex_hit_stats: Option<common::api::ReflexHitStatsDto>,
) -> Element {
    let stats = summarize_rounds(&rounds);
    let progress = round_progress_label(&rounds, finished);
    // 紧凑文案的完整口径放悬停里：#N 是累计编号（跨压缩续接），不是预算分母
    let progress_title = if stats.last_round == stats.recorded {
        "已记录轮数；进行中会继续增长".to_string()
    } else {
        format!(
            "本片段记录 {} 轮；跨压缩累计到第 {} 轮（# 后为累计编号，不是预算分母；进行中会继续增长）",
            stats.recorded, stats.last_round
        )
    };
    // 反射会话的 round 是「一次决策」，没有 token/强度，别显示成一片 0。
    let is_reflex = !rounds.is_empty() && rounds.iter().all(|r| r.reflex.is_some());
    if is_reflex {
        return rsx! {
            div { class: "mt-1.5 flex flex-wrap items-center gap-2",
                span { class: "badge badge-xs badge-info badge-soft", "反射操作" }
                // 普通帧抽样后，展开的轮次只是样本；总数以会话收尾事实为准。
                if let Some(total) = reflex_total_decisions {
                    span { class: "text-[11px] text-base-content/70",
                        "共 {total} 次决策 · 展开 {stats.recorded} 帧摘要"
                    }
                } else {
                    span { title: "{progress_title}", "{progress}" }
                }
                // 命中快照（会话收尾落盘）：QPS 是会话平均值，命中规则数来自
                // action_key 去重集合。未抽中帧也计入，所以数字是精确值。
                if let Some(hit) = reflex_hit_stats {
                    if let Some(qps) = hit.avg_qps {
                        span {
                            class: "text-[11px] text-base-content/60 font-mono",
                            title: "会话平均 QPS = 决策帧数 / 会话耗时",
                            "{qps:.1} QPS"
                        }
                    }
                    if !hit.hits.is_empty() {
                        span {
                            class: "text-[11px] text-base-content/60",
                            title: "命中过的规则动作数（action_key 去重）",
                            "命中 {hit.hits.len()} 类规则"
                        }
                    }
                }
                if stats.duration_ms > 0 {
                    span { class: "text-[11px] text-base-content/50 font-mono",
                        "累计 {format_duration(stats.duration_ms)}"
                    }
                }
                if !finished {
                    span { class: "text-[11px] text-base-content/50", "会话进行中" }
                }
            }
        };
    }
    rsx! {
        div { class: "mt-1.5 flex flex-wrap items-start gap-2",
            // 左栏：对应时间线的「第 N 轮 + 裁决」竖排
            div { class: "flex flex-col items-start justify-center gap-1 shrink-0 self-stretch",
                span {
                    class: "text-sm font-semibold whitespace-nowrap leading-none",
                    title: "{progress_title}",
                    "{progress}"
                }
                if finished {
                    span { class: "badge badge-xs badge-ghost",
                        "{steps} 步 · advisor {advisor_calls}"
                    }
                } else {
                    // 图执行信息只有收尾行才写，增量行恒为 0；「0 步」会把
                    // 「还没落盘」说成「一步没走」，故只提示状态
                    span { class: "text-[11px] text-base-content/50", "图信息待收尾" }
                }
            }
            if stats.recorded > 0 {
                // 中栏：token 2×2（累计值），与时间线共用组件
                TokenBadgeGrid {
                    input_tokens: stats.input_tokens,
                    cached_tokens: stats.cached_tokens,
                    output_tokens: stats.output_tokens,
                    reasoning_tokens: stats.reasoning_tokens,
                }
                // 右栏：强度 + 累计耗时，上下两行（与逐轮时间线共用组件）
                IntensityDurationColumn {
                    intensity: stats.intensity,
                    duration_ms: stats.duration_ms,
                    scope: "累计",
                    intensity_note: stats.intensity_varies.then_some("逐轮下发的强度不同，此处显示最后一轮"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_with(
        round: usize,
        input: u64,
        output: u64,
        cached: u64,
        reasoning: u64,
        duration_ms: u64,
        intensity: Option<u8>,
    ) -> ThinkTraceRoundDto {
        ThinkTraceRoundDto {
            round,
            input_tokens: input,
            output_tokens: output,
            cached_tokens: cached,
            reasoning_tokens: reasoning,
            duration_ms,
            thinking_intensity: intensity.map(ThinkingIntensity::new),
            ..Default::default()
        }
    }

    #[test]
    fn summarize_rounds_adds_up_tokens_and_duration() {
        let rounds = vec![
            round_with(1, 100, 20, 5, 4, 500, Some(80)),
            round_with(2, 200, 30, 0, 6, 1_500, Some(80)),
        ];
        let s = summarize_rounds(&rounds);
        assert_eq!(s.recorded, 2);
        assert_eq!(s.last_round, 2);
        assert_eq!(s.input_tokens, 300);
        assert_eq!(s.output_tokens, 50);
        assert_eq!(s.cached_tokens, 5);
        assert_eq!(s.reasoning_tokens, 10);
        assert_eq!(s.duration_ms, 2_000);
        assert_eq!(s.intensity.map(|i| i.score()), Some(80));
        assert!(!s.intensity_varies);
    }

    #[test]
    fn summarize_rounds_keeps_latest_intensity_and_flags_variance() {
        // 各轮一致：不标差异
        let same = vec![
            round_with(1, 0, 0, 0, 0, 0, Some(20)),
            round_with(2, 0, 0, 0, 0, 0, Some(20)),
        ];
        assert!(!summarize_rounds(&same).intensity_varies);
        // 逐轮调整：取最新一轮，并标出「不全相同」
        let varies = vec![
            round_with(1, 0, 0, 0, 0, 0, Some(20)),
            round_with(2, 0, 0, 0, 0, 0, Some(90)),
        ];
        let s = summarize_rounds(&varies);
        assert!(s.intensity_varies);
        assert_eq!(s.intensity.map(|i| i.score()), Some(90));
        // 全轮未启用：None 且不标差异
        let none = vec![round_with(1, 0, 0, 0, 0, 0, None)];
        let s = summarize_rounds(&none);
        assert_eq!(s.intensity, None);
        assert!(!s.intensity_varies);
    }

    #[test]
    fn round_progress_label_marks_running_and_cumulative_rounds() {
        let rounds = vec![
            round_with(1, 0, 0, 0, 0, 0, None),
            round_with(2, 0, 0, 0, 0, 0, None),
        ];
        assert_eq!(round_progress_label(&rounds, true), "2 轮");
        // 进行中/已完成同文案：状态由下方行表达，不再加「已」字
        assert_eq!(round_progress_label(&rounds, false), "2 轮");
        assert_eq!(round_progress_label(&[], false), "尚未开始");
        assert_eq!(round_progress_label(&[], true), "0 轮");
        // 跨压缩：本片段 2 轮，但累计编号已到第 8 轮 —— 两个都要给，
        // 且用紧凑记号（# 表示编号而非分母），避免长串把同行右侧挤走
        let cumulative = vec![
            round_with(7, 0, 0, 0, 0, 0, None),
            round_with(8, 0, 0, 0, 0, 0, None),
        ];
        assert_eq!(round_progress_label(&cumulative, false), "2 轮 · #8");
        assert_eq!(round_progress_label(&cumulative, true), "2 轮 · #8");
    }

    #[test]
    fn intensity_class_covers_tiers() {
        assert!(intensity_class(None).contains("badge-ghost"));
        assert!(intensity_class(Some(ThinkingIntensity::new(10))).contains("badge-success"));
        assert!(intensity_class(Some(ThinkingIntensity::new(50))).contains("badge-warning"));
        assert!(intensity_class(Some(ThinkingIntensity::new(90))).contains("badge-error"));
    }

    #[test]
    fn preview_text_truncates_by_chars() {
        assert_eq!(preview_text("短文本", 10), "短文本");
        assert_eq!(preview_text("一二三四五", 3), "一二三…");
        assert!(!needs_expand("一二三", 3));
        assert!(needs_expand("一二三四", 3));
    }

    #[test]
    fn decision_and_tool_status_labels_cover_known_values() {
        assert_eq!(decision_label("final"), "最终回复");
        assert_eq!(decision_label("continue"), "继续");
        assert_eq!(decision_label("reflect"), "自省");
        assert_eq!(decision_label("exit"), "退出");
        assert_eq!(decision_label("unknown"), "unknown", "未知裁决原样透出");

        assert_eq!(tool_status_label("ok"), "成功");
        assert_eq!(tool_status_label("error"), "失败");
        assert_eq!(tool_status_label("blocked"), "已拦截");
        assert_eq!(tool_status_label("not_found"), "未找到");
        assert_eq!(tool_status_label("pending"), "待执行");
        assert_eq!(
            tool_status_label("new_status"),
            "new_status",
            "未知状态原样透出"
        );
    }

    /// 工具调用块源码区间：从「本轮工具调用」注释到轮次时间线组件结束（折叠态概览注释之前）。
    ///
    /// 后续两条结构守卫都只在这个区间里断言，避免被同文件别处的「推理摘要」「模型输出」
    /// 的「展开全文」误命中（那两块的展开是独立需求，本轮不动）。
    fn tool_call_block() -> String {
        let src = include_str!("think_rounds_timeline.rs");
        let start = src.find("本轮工具调用").expect("工具调用块注释不得丢失");
        let end = src
            .find("折叠态的轮次概览")
            .expect("折叠态概览注释不得丢失");
        assert!(start < end, "工具调用块应在折叠态概览之前");
        src[start..end].to_string()
    }

    #[test]
    fn tool_details_single_entry_default_collapsed() {
        let block = tool_call_block();
        // 单一入口：一个 details，默认不带 open（收起态）
        assert_eq!(
            block.matches("details {").count(),
            1,
            "工具调用块只应有一个折叠入口"
        );
        assert!(!block.contains("open: true"), "「展开详情」默认必须收起");
        // 展开 / 收起两态文案由 group-open 变体切换
        assert!(
            block.contains("\"展开详情\""),
            "收起态入口文案应为「展开详情」"
        );
        assert!(block.contains("\"收起详情\""), "展开态文案应为「收起详情」");
        assert!(block.contains("group-open:hidden"));
        assert!(block.contains("group-open:inline"));
        // 收起态不再保留旧的「入参 / 结果 / 展开全文」三块入口
        assert!(
            !block.contains("\"展开全文\""),
            "旧「展开全文」入口应已收进「展开详情」"
        );
        assert!(!block.contains(
            "summary { class: \"cursor-pointer text-[11px] text-base-content/50\", \"入参\" }"
        ));
    }

    #[test]
    fn tool_details_expands_arguments_and_full_result() {
        let block = tool_call_block();
        // 入参：完整 arguments 原文（不再是折叠态下可见的独立行）
        assert!(block.contains("\"{arguments}\""));
        // 结果：一次性给到完整 result 原文（不再先预览再「展开全文」）
        assert!(block.contains("\"{full}\""));
        assert!(block.contains("\"结果\""));
        // 首行（工具名 / 状态 / call_id / 意图说明）保持现状不动
        assert!(block.contains("\"{name}\""));
        assert!(block.contains("tool_status_class(&status)"));
        assert!(block.contains("title: \"{intent}\""));
        assert!(block.contains("preview_text(&id, 24)"));
    }
}
