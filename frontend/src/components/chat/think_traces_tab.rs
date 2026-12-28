//! 思考轨迹 Tab（聊天信息侧栏 / Agent 详情页共用）
//!
//! 数据源为神经中枢写穿的 `soma_trace` JSONL，经运行时域
//! `GET /api/v1/hr/agents/soma-traces` 分页查询（一次 Run 一条，轮次与工具调用全量内联）：
//! - 单 Agent 视角：传 `agent_id`（Agent 详情页）；
//! - 多 Agent 聚合视角：传 `project_id`，或传 `agent_ids` 集合圈定范围；
//! - 默认对话：传 `without_project` 看未归属项目的游离运行。
//!
//! 行头渲染运行场景徽章 + 结束状态 + 发起 Agent 身份 chip，点击展开轮次时间线
//! （真实推理过程 / 模型输出 / 工具调用入参与结果 / token 用量 / 强度与耗时）。

use std::time::Duration;

use dioxus::prelude::*;

use crate::api::hr::query_soma_traces;
use crate::components::avatar_bubble::AvatarTone;
use crate::components::identity_chip::IdentityChip;
use crate::components::modal::Modal;
use crate::components::state::Loading;
use crate::store::toast::use_toast;
use crate::utils::agent_runtime::scene_label;
use crate::utils::format_timestamp_opt;
use crate::utils::time::format_duration;
use common::api::{PaginationParams, QuerySomaTracesRequest, SomaTraceListItem};

use super::memory_trace_detail::MemoryTraceDetail;
use super::think_rounds_timeline::{RoundStatsLine, ThinkRoundsTimeline};

/// 每页条数（JSONL 扫描开销控制）
const PAGE_SIZE: usize = 20;

/// 防抖刷新等待时长（毫秒），与其他侧栏 Tab 保持一致
const REFRESH_DEBOUNCE_MS: u64 = 2000;

/// 结束原因 → 中文文案（未知原因原样透出）
pub fn end_label(end: &str) -> &str {
    match end {
        "completed" => "完成",
        "cancelled" => "已取消",
        "failed" => "失败",
        "aborted" => "已中止",
        other => other,
    }
}

/// 结束原因 → DaisyUI badge 配色
pub fn end_badge_class(end: &str) -> &'static str {
    match end {
        "completed" => "badge badge-xs badge-success badge-soft",
        "cancelled" => "badge badge-xs badge-warning badge-soft",
        "failed" => "badge badge-xs badge-error badge-soft",
        "aborted" => "badge badge-xs badge-ghost",
        _ => "badge badge-xs badge-ghost",
    }
}

/// 分页区间（1-based，含首尾）：空页返回 (0, 0)
pub fn page_bounds(offset: usize, returned: usize, total: usize) -> (usize, usize) {
    if returned == 0 {
        return (0, 0);
    }
    let start = offset + 1;
    let end = if total == 0 {
        offset + returned
    } else {
        (offset + returned).min(total)
    };
    (start, end)
}

/// 思考轨迹 Tab
///
/// - `project_id`：按项目过滤（项目对话模式）
/// - `agent_ids`：按 Agent 集合过滤（保留给显式圈定范围的场景）
/// - `without_project`：默认对话模式只看未归属项目的游离轨迹
/// - `refresh_tick`：SSE 消息/手动刷新计数器，变化时防抖 2s 后刷新
#[component]
pub fn ThinkTracesTab(
    project_id: Option<String>,
    agent_ids: Option<Vec<String>>,
    refresh_tick: u64,
    /// 仅查询未归属项目的轨迹（默认对话）
    #[props(default)]
    without_project: bool,
) -> Element {
    let toast = use_toast();
    let mut entries = use_signal(Vec::<SomaTraceListItem>::new);
    let mut total = use_signal(|| 0usize);
    let mut offset = use_signal(|| 0usize);
    let mut loading = use_signal(|| false);
    let mut loaded = use_signal(|| false);
    let mut load_gen = use_signal(|| 0u64);
    let mut prev_scope = use_signal(String::new);
    let mut prev_tick = use_signal(|| 0u64);
    let mut expanded_key = use_signal(|| None::<String>);
    let mut memory_target = use_signal(|| None::<(String, String)>);

    let mut load = move |pid: Option<String>,
                         aids: Option<Vec<String>>,
                         page_offset: usize,
                         debounce: bool| {
        if pid.is_none() && aids.as_ref().is_none_or(|ids| ids.is_empty()) && !without_project {
            return;
        }
        let my_gen = load_gen() + 1;
        load_gen.set(my_gen);
        loading.set(true);
        spawn(async move {
            if debounce {
                gloo_timers::future::sleep(Duration::from_millis(REFRESH_DEBOUNCE_MS)).await;
                if load_gen() != my_gen {
                    return;
                }
            }
            let req = QuerySomaTracesRequest {
                project_id: pid,
                agent_ids: aids.map(|ids| ids.join(",")),
                without_project: without_project.then_some(true),
                pagination: PaginationParams {
                    limit: Some(PAGE_SIZE),
                    offset: Some(page_offset),
                },
                ..Default::default()
            };
            match query_soma_traces(&req).await {
                Ok(page) => {
                    if load_gen() != my_gen {
                        return;
                    }
                    entries.set(page.items);
                    total.set(page.total);
                }
                Err(e) => {
                    if load_gen() != my_gen {
                        return;
                    }
                    toast.error(format!("加载思考轨迹失败: {}", e));
                }
            }
            loading.set(false);
            loaded.set(true);
        });
    };

    let has_scope = project_id.is_some()
        || agent_ids.as_ref().is_some_and(|ids| !ids.is_empty())
        || without_project;

    use_effect(use_reactive(
        (&project_id, &agent_ids, &without_project, &refresh_tick),
        move |(pid, aids, without_project, tick)| {
            let scope = format!("{:?}|{:?}|{}", pid, aids, without_project);
            let scope_changed = prev_scope() != scope;
            let tick_changed = prev_tick() != tick;
            if scope_changed {
                prev_scope.set(scope);
            }
            if tick_changed {
                prev_tick.set(tick);
            }
            if scope_changed {
                offset.set(0);
                expanded_key.set(None);
                load(pid, aids, 0, false);
            } else if tick_changed {
                load(pid, aids, offset(), true);
            }
        },
    ));

    if !has_scope {
        return rsx! {
            div { class: "text-center py-12 text-base-content/60 text-sm", "暂无作用域，无法加载思考轨迹" }
        };
    }

    let list = entries.read().clone();
    let total_now = total();
    let offset_now = offset();
    let (start_no, end_no) = page_bounds(offset_now, list.len(), total_now);
    let page_no = offset_now / PAGE_SIZE + 1;
    let has_prev = offset_now > 0;
    let has_next = offset_now + list.len() < total_now;

    let pid_refresh = project_id.clone();
    let aids_refresh = agent_ids.clone();
    let pid_prev = project_id.clone();
    let aids_prev = agent_ids.clone();
    let pid_next = project_id.clone();
    let aids_next = agent_ids.clone();

    rsx! {
        div { class: "space-y-2",
            div { class: "flex items-center justify-between",
                span { class: "text-xs text-base-content/60",
                    "共 {total_now} 条运行轨迹"
                }
                button {
                    class: "btn hud-btn btn-ghost btn-xs",
                    title: "刷新",
                    disabled: loading(),
                    onclick: move |_| load(
                        pid_refresh.clone(),
                        aids_refresh.clone(),
                        offset(),
                        false,
                    ),
                    "⟳"
                }
            }

            if loading() && !loaded() {
                div { class: "flex items-center justify-center py-12",
                    Loading { size: "md" }
                    span { class: "ml-2 text-sm text-base-content/60", "加载中..." }
                }
            } else if list.is_empty() {
                div { class: "text-center py-12 text-base-content/60 text-sm", "暂无思考轨迹" }
            } else {
                for e in list.iter() {
                    {
                        let run_id = e.run_id.clone();
                        let memory_run_id = e.run_id.clone();
                        let entry_agent_id = e.agent_id.clone();
                        let scene = e.scene.clone();
                        let started = format_timestamp_opt(Some(e.started_at as i64));
                        let duration = e.duration_ms.map(format_duration);
                        let item_key = e.entry_key();
                        let key_for_dom = item_key.clone();
                        let key_for_click = item_key.clone();
                        let is_expanded = expanded_key() == Some(item_key.clone());
                        let rounds = e.rounds.clone();
                        let rounds_for_stats = rounds.clone();
                        let end = e.end.clone();
                        let error = e.error.clone();
                        let lane = e.lane.clone();
                        let project = e.project_id.clone();
                        let task = e.task_id.clone();
                        let final_reply = e.final_reply.clone();
                        let had_rounds = !rounds.is_empty();
                        rsx! {
                            div {
                                key: "{key_for_dom}",
                                class: "rounded-lg border border-base-300 bg-base-100",
                                div {
                                    class: "p-2 cursor-pointer hover:bg-base-200",
                                    onclick: move |_| {
                                        if expanded_key() == Some(key_for_click.clone()) {
                                            expanded_key.set(None);
                                        } else {
                                            expanded_key.set(Some(key_for_click.clone()));
                                        }
                                    },
                                    div { class: "flex items-center gap-2 flex-wrap",
                                        span { class: "badge orz-tag badge-sm", "{scene_label(&scene)}" }
                                        if let Some(end) = end.clone() {
                                            span {
                                                class: "{end_badge_class(&end)}",
                                                title: "运行结束状态",
                                                "{end_label(&end)}"
                                            }
                                        } else {
                                            span { class: "badge badge-xs badge-warning badge-soft", "进行中" }
                                        }
                                        div {
                                            class: "flex-none",
                                            IdentityChip {
                                                id: e.agent_id.clone(),
                                                tone: AvatarTone::Agent,
                                            }
                                        }
                                        span { class: "flex-1" }
                                        if is_expanded { "▲" } else { "▼" }
                                    }
                                    RoundStatsLine {
                                        rounds: rounds_for_stats,
                                        finished: e.finished,
                                    }
                                    div { class: "text-[11px] text-base-content/50 mt-1 flex items-center gap-2 flex-wrap",
                                        "{started}"
                                        if let Some(d) = duration.clone() {
                                            span { "· 耗时 {d}" }
                                        }
                                        if let Some(p) = project.clone() {
                                            span { "· 项目 {p}" }
                                        }
                                        if let Some(t) = task.clone() {
                                            span { "· 任务 {t}" }
                                        }
                                        if let Some(err) = error.clone() {
                                            span { class: "text-error", "· 失败原因: {err}" }
                                        }
                                    }
                                }
                                if is_expanded {
                                    div { class: "p-2 border-t border-base-300 space-y-2",
                                        if had_rounds {
                                            ThinkRoundsTimeline { rounds: rounds.clone() }
                                        } else if let Some(reply) = final_reply.clone().filter(|r| !r.trim().is_empty()) {
                                            div { class: "space-y-1",
                                                div { class: "text-[11px] text-base-content/50", "最终答复" }
                                                div { class: "text-xs text-base-content/70 whitespace-pre-wrap break-all", "{reply}" }
                                            }
                                        } else {
                                            div { class: "text-xs text-base-content/60", "本次运行没有模型轮次记录" }
                                        }
                                        div { class: "text-[11px] text-base-content/40 font-mono break-all",
                                            "run: {run_id}"
                                            if let Some(lane) = lane.clone() {
                                                span { " · lane: {lane}" }
                                            }
                                        }
                                        if common::api::soma_trace_has_memory_entry(&scene) {
                                            button {
                                                class: "btn hud-btn btn-ghost btn-xs",
                                                title: "查看本次 run 对应的记忆条目（input / output）",
                                                onclick: move |_| {
                                                    memory_target.set(Some((
                                                        entry_agent_id.clone(),
                                                        memory_run_id.clone(),
                                                    )));
                                                },
                                                "🧾 memory: {run_id}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "flex items-center justify-between pt-1",
                    span { class: "text-xs text-base-content/60",
                        "第 {page_no} 页 · {start_no}-{end_no} 条 / 共 {total_now} 条"
                    }
                    div { class: "flex gap-1",
                        button {
                            class: "btn hud-btn btn-ghost btn-xs",
                            disabled: !has_prev || loading(),
                            onclick: move |_| {
                                let next = offset().saturating_sub(PAGE_SIZE);
                                offset.set(next);
                                expanded_key.set(None);
                                load(pid_prev.clone(), aids_prev.clone(), next, false);
                            },
                            "上一页"
                        }
                        button {
                            class: "btn hud-btn btn-ghost btn-xs",
                            disabled: !has_next || loading(),
                            onclick: move |_| {
                                let next = offset() + PAGE_SIZE;
                                offset.set(next);
                                expanded_key.set(None);
                                load(pid_next.clone(), aids_next.clone(), next, false);
                            },
                            "下一页"
                        }
                    }
                }
            }

            if let Some((modal_agent_id, modal_trace_id)) = memory_target() {
                Modal {
                    show: true,
                    title: "记忆轨迹详情".to_string(),
                    on_close: move |_| memory_target.set(None),
                    div { class: "max-h-[70vh] overflow-auto",
                        MemoryTraceDetail {
                            key: "{modal_trace_id}",
                            agent_id: modal_agent_id,
                            trace_id: modal_trace_id,
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 结构守卫：场景筛选行已删，但**行内** scene 徽标保留
    #[test]
    fn scene_filter_row_removed_inline_scene_badge_kept() {
        let src = include_str!("think_traces_tab.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or_default()
            .to_string();
        let filter_sig = concat!("scene_", "filter");
        assert!(!src.contains(filter_sig), "场景筛选 signal 应已删除");
        for label in [
            "\"全部\"",
            "\"唤醒\"",
            "\"沉淀\"",
            "\"总结\"",
            "\"压缩\"",
            "\"意图\"",
        ] {
            assert!(!src.contains(label), "筛选行按钮 {label} 应已删除");
        }
        assert!(!src.contains("scene,"), "load() 不应再带 scene 入参");
        assert!(
            src.contains("\"{scene_label(&scene)}\"") && src.contains("badge orz-tag badge-sm"),
            "行内 scene 徽标不得丢失"
        );
    }

    #[test]
    fn scene_label_maps_known_scenes() {
        assert_eq!(scene_label("awaken"), "唤醒");
        assert_eq!(scene_label("settle"), "沉淀");
        assert_eq!(scene_label("summary"), "总结");
        assert_eq!(scene_label("compact"), "压缩");
        assert_eq!(scene_label("intent-analyze"), "意图分析");
        assert_eq!(scene_label("reflex"), "专注");
        assert_eq!(scene_label("unknown"), "unknown", "未知场景原样透出");
    }

    #[test]
    fn end_labels_cover_run_ends_and_passthrough() {
        assert_eq!(end_label("completed"), "完成");
        assert_eq!(end_label("cancelled"), "已取消");
        assert_eq!(end_label("failed"), "失败");
        assert_eq!(end_label("aborted"), "已中止");
        assert_eq!(end_label("weird"), "weird", "未知结束原因原样透出");
    }

    #[test]
    fn page_bounds_reports_one_based_range() {
        assert_eq!(page_bounds(0, 20, 45), (1, 20));
        assert_eq!(page_bounds(20, 20, 45), (21, 40));
        assert_eq!(page_bounds(40, 5, 45), (41, 45));
        assert_eq!(page_bounds(60, 0, 45), (0, 0));
    }
}
