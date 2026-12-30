//! 思考轮次时间线（ThinkTracesTab / Agent 轨迹面板共用）
//!
//! 逐轮展示：左侧轮次 + 状态、中间 token 明细 2×2、右侧思考强度与耗时，
//! 以及推理过程、模型输出、工具调用（入参 / 结果）。
//!
//! 长文本先给预览，超出部分用原生 `<details>` 展开全文。

use dioxus::prelude::*;

use common::api::SomaTraceRoundDto;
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

/// 工具执行状态 → 中文文案
fn tool_status_label(status: &str) -> &str {
    match status {
        "ok" => "成功",
        "error" => "失败",
        "pending" => "待执行",
        other => other,
    }
}

/// 工具执行状态 → DaisyUI badge 配色
fn tool_status_class(status: &str) -> &'static str {
    match status {
        "ok" => "badge badge-xs badge-success badge-soft",
        "error" => "badge badge-xs badge-error badge-soft",
        "pending" => "badge badge-xs badge-warning badge-soft",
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoundStats {
    /// 已记录的轮数
    pub recorded: usize,
    /// 累计口径下最后一个完成的轮次编号（1-based；0 = 尚无任何一轮）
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
pub fn summarize_rounds(rounds: &[SomaTraceRoundDto]) -> RoundStats {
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

/// 轮次进度文案：`3 轮`；跨压缩时追加紧凑的累计编号 `· #N`
pub fn round_progress_label(rounds: &[SomaTraceRoundDto], finished: bool) -> String {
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

/// 右栏：强度 + 耗时上下两行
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

/// 非模型轮次的附加细节（反射决策 / 策略动作等）：摘要平铺，细节折叠
#[component]
fn RoundDetail(value: serde_json::Value) -> Element {
    let detail = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    rsx! {
        details { class: "rounded border border-base-300/70 bg-base-100 p-1.5",
            summary { class: "cursor-pointer text-[11px] text-base-content/50", "决策详情" }
            pre { class: "mt-1 whitespace-pre-wrap break-all text-[11px] text-base-content/60", "{detail}" }
        }
    }
}

/// 思考轮次时间线
///
/// 强度按轮记录（同一 run 内目前各轮相同，未来可逐轮动态调整）。
#[component]
pub fn ThinkRoundsTimeline(rounds: Vec<SomaTraceRoundDto>) -> Element {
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
                        let assistant = r.assistant_text.clone();
                        let assistant_preview = assistant
                            .as_deref()
                            .map(|t| preview_text(t, TEXT_PREVIEW_CHARS));
                        let assistant_expand = assistant
                            .as_deref()
                            .is_some_and(|t| needs_expand(t, TEXT_PREVIEW_CHARS));
                        let reasoning = r.reasoning.clone();
                        let reasoning_preview = preview_text(&reasoning, REASONING_PREVIEW_CHARS * 2);
                        let reasoning_expand = needs_expand(&reasoning, REASONING_PREVIEW_CHARS * 2);
                        let tools = r.tool_calls.clone();
                        let detail = r.detail.clone();
                        rsx! {
                            div {
                                key: "{round_no}",
                                class: "rounded-md border border-base-300 bg-base-200/40 p-2 space-y-1.5",
                                if let Some(detail) = detail.clone() {
                                    div { class: "flex flex-wrap items-center gap-2",
                                        div { class: "flex flex-col items-start justify-center gap-1 shrink-0",
                                            span { class: "text-sm font-semibold whitespace-nowrap leading-none", "第 {round_no} 次操作" }
                                        }
                                        span {
                                            class: "ml-auto text-[11px] text-base-content/50 font-mono",
                                            title: "本次决策耗时",
                                            "{format_duration(r.duration_ms)}"
                                        }
                                    }
                                    RoundDetail { value: detail }
                                } else {
                                    div { class: "flex flex-wrap items-start gap-2",
                                        div { class: "flex flex-col items-start justify-center gap-1 shrink-0 self-stretch",
                                            span { class: "text-sm font-semibold whitespace-nowrap leading-none", "第 {round_no} 轮" }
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
                                // 推理过程：先给预览，超长折叠
                                if !reasoning.is_empty() {
                                    div { class: "space-y-1",
                                        div { class: "text-[11px] text-base-content/50", "推理过程" }
                                        div { class: "rounded border border-base-300/60 bg-base-100 p-1.5",
                                            div { class: "text-xs text-base-content/70 whitespace-pre-wrap break-all", "{reasoning_preview}" }
                                            if reasoning_expand {
                                                details {
                                                    summary { class: "cursor-pointer text-[11px] text-primary mt-1", "展开全文" }
                                                    pre { class: "mt-1 whitespace-pre-wrap break-all text-[11px] text-base-content/70", "{reasoning}" }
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
                                // 本轮工具调用：状态 + 意图说明；入参 / 结果统一收进默认收起的「展开详情」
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
                                                // 入参 / 结果全文统一收进单一折叠入口：默认收起，
                                                // 展开后一次性给出完整入参与结果；收起态只保留上方
                                                // 工具名 / 状态 / call_id / 意图说明。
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
#[component]
pub fn RoundStatsLine(rounds: Vec<SomaTraceRoundDto>, finished: bool) -> Element {
    let stats = summarize_rounds(&rounds);
    let progress = round_progress_label(&rounds, finished);
    let progress_title = if stats.last_round == stats.recorded {
        "已记录轮数；进行中会继续增长".to_string()
    } else {
        format!(
            "本片段记录 {} 轮；累计到第 {} 轮（# 后为累计编号，不是预算分母；进行中会继续增长）",
            stats.recorded, stats.last_round
        )
    };
    rsx! {
        div { class: "mt-1.5 flex flex-wrap items-start gap-2",
            div { class: "flex flex-col items-start justify-center gap-1 shrink-0 self-stretch",
                span {
                    class: "text-sm font-semibold whitespace-nowrap leading-none",
                    title: "{progress_title}",
                    "{progress}"
                }
                if finished {
                    span { class: "badge badge-xs badge-success badge-soft", "已结束" }
                } else {
                    span { class: "badge badge-xs badge-warning badge-soft", "进行中" }
                }
            }
            if stats.recorded > 0 {
                TokenBadgeGrid {
                    input_tokens: stats.input_tokens,
                    cached_tokens: stats.cached_tokens,
                    output_tokens: stats.output_tokens,
                    reasoning_tokens: stats.reasoning_tokens,
                }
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
    ) -> SomaTraceRoundDto {
        SomaTraceRoundDto {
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
        let same = vec![
            round_with(1, 0, 0, 0, 0, 0, Some(20)),
            round_with(2, 0, 0, 0, 0, 0, Some(20)),
        ];
        assert!(!summarize_rounds(&same).intensity_varies);
        let varies = vec![
            round_with(1, 0, 0, 0, 0, 0, Some(20)),
            round_with(2, 0, 0, 0, 0, 0, Some(90)),
        ];
        let s = summarize_rounds(&varies);
        assert!(s.intensity_varies);
        assert_eq!(s.intensity.map(|i| i.score()), Some(90));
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
        assert_eq!(round_progress_label(&rounds, false), "2 轮");
        assert_eq!(round_progress_label(&[], false), "尚未开始");
        assert_eq!(round_progress_label(&[], true), "0 轮");
        let cumulative = vec![
            round_with(7, 0, 0, 0, 0, 0, None),
            round_with(8, 0, 0, 0, 0, 0, None),
        ];
        assert_eq!(round_progress_label(&cumulative, false), "2 轮 · #8");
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
    fn tool_status_labels_cover_known_values() {
        assert_eq!(tool_status_label("ok"), "成功");
        assert_eq!(tool_status_label("error"), "失败");
        assert_eq!(tool_status_label("pending"), "待执行");
        assert_eq!(
            tool_status_label("new_status"),
            "new_status",
            "未知状态原样透出"
        );
    }

    /// 工具调用块源码区间：从「本轮工具调用」注释到折叠态概览注释之前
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
        assert_eq!(
            block.matches("details {").count(),
            1,
            "工具调用块只应有一个折叠入口"
        );
        assert!(!block.contains("open: true"), "「展开详情」默认必须收起");
        assert!(
            block.contains("\"展开详情\""),
            "收起态入口文案应为「展开详情」"
        );
        assert!(block.contains("\"收起详情\""), "展开态文案应为「收起详情」");
        assert!(block.contains("group-open:hidden"));
        assert!(block.contains("group-open:inline"));
    }

    #[test]
    fn tool_intent_row_rendered_between_header_and_details() {
        let block = tool_call_block();
        assert!(
            block.contains("let intent = tool.intent.clone();"),
            "工具块应取 DTO 的 intent 字段"
        );
        assert!(
            block.contains("if let Some(intent) = intent.clone()"),
            "意图行应在 intent 存在时渲染、缺失时整行不渲染"
        );
        assert!(
            block.contains("title: \"{intent}\""),
            "意图行应带 title 属性（长意图悬浮可读）"
        );
        assert!(
            block.contains("text-[11px] text-base-content/75 leading-snug"),
            "意图行样式应与旧版一致"
        );
        // 位置：name/status/call_id 行之后、details 折叠入口之前
        let intent_pos = block
            .find("if let Some(intent) = intent.clone()")
            .expect("意图行不得丢失");
        let details_pos = block.find("details {").expect("折叠入口不得丢失");
        assert!(
            intent_pos < details_pos,
            "意图行应位于折叠入口之前（收起态可见）"
        );
    }

    #[test]
    fn tool_details_expands_arguments_and_full_result() {
        let block = tool_call_block();
        assert!(block.contains("\"{arguments}\""));
        assert!(block.contains("\"{full}\""));
        assert!(block.contains("\"结果\""));
        assert!(block.contains("\"{name}\""));
        assert!(block.contains("tool_status_class(&status)"));
        assert!(block.contains("preview_text(&id, 24)"));
    }
}
