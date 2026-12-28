//! Agent 轨迹面板：运行轨迹 + 记忆轨迹 主从联动
//!
//! 运行轨迹来自神经中枢写穿的 `soma_trace`（一次 Run 一条），记忆轨迹与
//! awaken / settle / compact 场景的 run 共享 `run_id`（`run_id == MemoryTrace.id`）：
//!
//! - 宽屏：左侧 run 列表（分页），右侧上段记忆条目（input / output / metadata）、
//!   下段轮次时间线；
//! - 窄屏：退化为单列，记忆段天然位于轮次时间线上方。

use dioxus::prelude::*;

use crate::api::hr::query_soma_traces;
use crate::components::state::Loading;
use crate::store::toast::use_toast;
use crate::utils::agent_runtime::scene_label;
use crate::utils::format_timestamp_opt;
use common::api::{
    PaginationParams, QuerySomaTracesRequest, SomaTraceListItem, soma_trace_has_memory_entry,
};

use super::memory_trace_detail::MemoryTraceDetail;
use super::think_rounds_timeline::ThinkRoundsTimeline;
use super::think_traces_tab::{end_badge_class, end_label, page_bounds};

/// 每页条数（JSONL 扫描开销控制）
const PAGE_SIZE: usize = 20;

/// Agent 轨迹面板
#[component]
pub fn AgentTracePanel(
    agent_id: String,
    /// 分栏容器高度类：页面 Tab 用默认定高，弹窗 / 专注浮层传 `h-full`。
    #[props(default)]
    extra_class: Option<String>,
) -> Element {
    let toast = use_toast();
    let mut entries = use_signal(Vec::<SomaTraceListItem>::new);
    let mut total = use_signal(|| 0usize);
    let mut offset = use_signal(|| 0usize);
    let mut loading = use_signal(|| false);
    let mut loaded = use_signal(|| false);
    let mut selected_key = use_signal(|| None::<String>);
    let mut load_gen = use_signal(|| 0u64);
    let mut reload_tick = use_signal(|| 0u64);
    let mut prev_scope = use_signal(String::new);

    let mut load = move |aid: String, page_offset: usize| {
        let my_gen = load_gen() + 1;
        load_gen.set(my_gen);
        loading.set(true);
        spawn(async move {
            let req = QuerySomaTracesRequest {
                agent_id: Some(aid),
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
                    let current = selected_key();
                    let still_present = current
                        .as_ref()
                        .is_some_and(|key| page.items.iter().any(|i| &i.entry_key() == key));
                    if !still_present {
                        selected_key.set(page.items.first().map(|i| i.entry_key()));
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

    let aid_effect = agent_id.clone();
    use_effect(move || {
        let scope = format!("{}|{}", aid_effect, reload_tick());
        if prev_scope() == scope {
            return;
        }
        prev_scope.set(scope);
        offset.set(0);
        selected_key.set(None);
        load(aid_effect.clone(), 0);
    });

    let list = entries.read().clone();
    let total_now = total();
    let offset_now = offset();
    let selected_key_now = selected_key();
    let selected = list
        .iter()
        .find(|e| {
            selected_key_now
                .as_deref()
                .is_some_and(|key| key == e.entry_key())
        })
        .cloned();
    let (start_no, end_no) = page_bounds(offset_now, list.len(), total_now);
    let page_no = offset_now / PAGE_SIZE + 1;
    let has_prev = offset_now > 0;
    let has_next = offset_now + list.len() < total_now;

    let aid_page = agent_id.clone();
    let panel_class = extra_class.unwrap_or_else(|| "lg:h-[600px]".to_string());

    rsx! {
        div { class: format!("grid grid-cols-1 lg:grid-cols-[20rem_minmax(0,1fr)] gap-2 {panel_class}"),
            div { class: "space-y-1 min-h-0 lg:overflow-y-auto overscroll-contain pr-1",
                div { class: "flex items-center justify-between",
                    span { class: "text-xs text-base-content/60", "共 {total_now} 条运行轨迹" }
                    button {
                        class: "btn hud-btn btn-ghost btn-xs",
                        title: "刷新",
                        disabled: loading(),
                        onclick: move |_| reload_tick += 1,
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
                    div { class: "space-y-1",
                        for e in list.iter() {
                            {
                                let run_id = e.run_id.clone();
                                let scene = e.scene.clone();
                                let item_key = e.entry_key();
                                let key_for_dom = item_key.clone();
                                let key_for_click = item_key.clone();
                                let created = format_timestamp_opt(Some(e.started_at as i64));
                                let is_selected =
                                    selected_key_now.as_deref() == Some(item_key.as_str());
                                let end = e.end.clone();
                                let round_count = e.rounds.len();
                                rsx! {
                                    button {
                                        key: "{key_for_dom}",
                                        class: if is_selected {
                                            "w-full text-left rounded-lg border border-primary bg-primary/10 p-2 space-y-1"
                                        } else {
                                            "w-full text-left rounded-lg border border-base-300 bg-base-100 p-2 space-y-1 hover:bg-base-200"
                                        },
                                        onclick: move |_| selected_key.set(Some(key_for_click.clone())),
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            span { class: "badge orz-tag badge-sm", "{scene_label(&scene)}" }
                                            if let Some(end) = end.clone() {
                                                span { class: "{end_badge_class(&end)}", "{end_label(&end)}" }
                                            } else {
                                                span { class: "badge badge-xs badge-warning badge-soft", "进行中" }
                                            }
                                            if soma_trace_has_memory_entry(&scene) {
                                                span {
                                                    class: "badge badge-xs badge-info badge-soft",
                                                    title: "该 run 同时存在记忆条目",
                                                    "🧾"
                                                }
                                            }
                                            span { class: "text-[11px] text-base-content/60 flex-1 text-right",
                                                "{round_count} 轮"
                                            }
                                        }
                                        div { class: "text-[11px] text-base-content/50", "{created}" }
                                        div { class: "text-[10px] text-base-content/30 font-mono truncate",
                                            title: "{run_id}",
                                            "{run_id}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex items-center justify-between pt-1",
                        span { class: "text-xs text-base-content/60",
                            "第 {page_no} 页 · {start_no}-{end_no} 条"
                        }
                        div { class: "flex gap-1",
                            button {
                                class: "btn hud-btn btn-ghost btn-xs",
                                disabled: !has_prev || loading(),
                                onclick: {
                                    let aid = aid_page.clone();
                                    move |_| {
                                        let next = offset().saturating_sub(PAGE_SIZE);
                                        offset.set(next);
                                        load(aid.clone(), next);
                                    }
                                },
                                "上一页"
                            }
                            button {
                                class: "btn hud-btn btn-ghost btn-xs",
                                disabled: !has_next || loading(),
                                onclick: {
                                    let aid = aid_page.clone();
                                    move |_| {
                                        let next = offset() + PAGE_SIZE;
                                        offset.set(next);
                                        load(aid.clone(), next);
                                    }
                                },
                                "下一页"
                            }
                        }
                    }
                }
            }

            div { class: "space-y-2 min-h-0 lg:overflow-y-auto overscroll-contain pr-1",
                if let Some(sel) = selected {
                    if soma_trace_has_memory_entry(&sel.scene) {
                        MemoryTraceDetail {
                            key: "{sel.entry_key()}",
                            agent_id: sel.agent_id.clone(),
                            trace_id: sel.run_id.clone(),
                        }
                    }

                    div { class: "rounded-lg border border-base-300 bg-base-100 p-2 space-y-1",
                        div { class: "flex items-center gap-2 flex-wrap",
                            span { class: "badge orz-tag badge-sm", "{scene_label(&sel.scene)}" }
                            if let Some(end) = sel.end.clone() {
                                span { class: "{end_badge_class(&end)}", "{end_label(&end)}" }
                            } else {
                                span { class: "badge badge-xs badge-warning badge-soft", "进行中" }
                            }
                            span { class: "text-xs text-base-content/60",
                                "{format_timestamp_opt(Some(sel.started_at as i64))}"
                                if let Some(d) = sel.duration_ms {
                                    span { " · 耗时 {crate::utils::time::format_duration(d)}" }
                                }
                            }
                        }
                        div { class: "text-[10px] text-base-content/40 font-mono break-all",
                            "run: {sel.run_id}"
                            if let Some(lane) = sel.lane.clone() {
                                span { " · lane {lane}" }
                            }
                            if let Some(p) = sel.project_id.clone() {
                                span { " · project {p}" }
                            }
                            if let Some(t) = sel.task_id.clone() {
                                span { " · task {t}" }
                            }
                        }
                        if let Some(err) = sel.error.clone() {
                            div { class: "text-xs text-error break-words", "失败原因: {err}" }
                        }
                    }

                    div { class: "rounded-lg border border-base-300 bg-base-100 p-2",
                        if sel.rounds.is_empty() {
                            if let Some(reply) = sel.final_reply.clone().filter(|r| !r.trim().is_empty()) {
                                div { class: "space-y-1",
                                    div { class: "text-[11px] text-base-content/50", "最终答复" }
                                    div { class: "text-xs text-base-content/70 whitespace-pre-wrap break-all", "{reply}" }
                                }
                            } else {
                                div { class: "text-xs text-base-content/60", "本次运行没有模型轮次记录" }
                            }
                        } else {
                            ThinkRoundsTimeline { rounds: sel.rounds.clone() }
                        }
                    }
                } else if loaded() {
                    div { class: "text-center py-12 text-base-content/60 text-sm",
                        "从左侧选择一条轨迹查看记忆与轮次明细"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_entry_only_for_memory_backed_scenes() {
        assert!(soma_trace_has_memory_entry("awaken"));
        assert!(soma_trace_has_memory_entry("settle"));
        assert!(soma_trace_has_memory_entry("compact"));
        assert!(soma_trace_has_memory_entry("summary"));
        assert!(!soma_trace_has_memory_entry("intent-analyze"));
    }
}
