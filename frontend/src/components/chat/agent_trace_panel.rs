//! Agent 轨迹面板：思考轨迹 + 记忆轨迹 主从联动
//!
//! 思考轨迹与记忆轨迹在 awaken / settle / compact 场景下共享同一个 `run_id`
//! （`run_id == MemoryTrace.id`），因此按下述形态组织：
//!
//! - 宽屏：左侧 run 列表（分页），右侧上段记忆条目（input / output / metadata）、
//!   下段思考轮次时间线；
//! - 窄屏：退化为单列，记忆段天然位于轮次时间线上方。
//!
//! 记忆段仅在 awaken / settle / compact 三类场景渲染——其余场景的 run 不落记忆条目。

use dioxus::prelude::*;

use crate::api::hr::query_think_traces;
use crate::components::state::Loading;
use crate::store::toast::use_toast;
use crate::utils::format_timestamp_opt;
use common::api::{
    PaginationParams, QueryThinkTracesRequest, ThinkTraceListItem, think_trace_has_memory_entry,
};

use super::ThinkPathGraphView;
use super::memory_trace_detail::MemoryTraceDetail;
use super::think_rounds_timeline::ThinkRoundsTimeline;
use super::think_traces_tab::page_bounds;
use crate::utils::agent_runtime::scene_label;

/// 每页条数（JSONL 扫描开销控制）
const PAGE_SIZE: usize = 20;

/// Agent 轨迹面板
#[component]
pub fn AgentTracePanel(
    agent_id: String,
    /// 分栏容器高度类：页面 Tab 用默认定高，弹窗 / 专注浮层传 `h-full`。
    /// 左右两栏各自滚动，必须有一个定高祖先，否则会退化成整页滚动、目录跟着内容动。
    #[props(default)]
    extra_class: Option<String>,
) -> Element {
    let toast = use_toast();
    let mut entries = use_signal(Vec::<ThinkTraceListItem>::new);
    let mut total = use_signal(|| 0usize);
    let mut offset = use_signal(|| 0usize);
    let mut loading = use_signal(|| false);
    let mut loaded = use_signal(|| false);
    // 选中项的展示标识是 `(agent_id, run_id, scene)`：同一 run 的意图段与唤醒段
    // 共享 run_id，只用 run_id 会把两张卡片一起选中
    let mut selected_key = use_signal(|| None::<String>);
    // 加载代际计数：快速切换 Agent / 翻页时丢弃过期响应
    let mut load_gen = use_signal(|| 0u64);
    let mut reload_tick = use_signal(|| 0u64);
    let mut prev_scope = use_signal(String::new);

    let mut load = move |aid: String, page_offset: usize| {
        let my_gen = load_gen() + 1;
        load_gen.set(my_gen);
        loading.set(true);
        spawn(async move {
            let req = QueryThinkTracesRequest {
                agent_id: Some(aid),
                pagination: PaginationParams {
                    limit: Some(PAGE_SIZE),
                    offset: Some(page_offset),
                },
                ..Default::default()
            };
            match query_think_traces(&req).await {
                Ok(page) => {
                    if load_gen() != my_gen {
                        return;
                    }
                    // 选中项仍在当前页则保留，否则回落到首条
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
    // Agent 切换 / 手动刷新 → 重置分页与选中并加载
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
            // ===== 左：run 列表：目录独立滚动，不随右侧内容滚 =====
            div { class: "space-y-1 min-h-0 lg:overflow-y-auto overscroll-contain pr-1",
                div { class: "flex items-center justify-between",
                    span { class: "text-xs text-base-content/60", "共 {total_now} 条思考轨迹" }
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
                                let steps = e.steps;
                                let advisor_calls = e.advisor_calls;
                                let created = format_timestamp_opt(Some(e.created_at as i64));
                                let is_selected =
                                    selected_key_now.as_deref() == Some(item_key.as_str());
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
                                            if think_trace_has_memory_entry(&scene) {
                                                span {
                                                    class: "badge badge-xs badge-info badge-soft",
                                                    title: "该 run 同时存在记忆条目",
                                                    "🧾"
                                                }
                                            }
                                            span { class: "text-[11px] text-base-content/60 flex-1 text-right",
                                                "{steps} 步 · advisor {advisor_calls}"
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

            // ===== 右：选中 run 的记忆段 + 轮次时间线：长内容自己滚 =====
            div { class: "space-y-2 min-h-0 lg:overflow-y-auto overscroll-contain pr-1",
                if let Some(sel) = selected {
                    // 记忆段在上：与下段轮次时间线同源于同一个 run_id
                    if think_trace_has_memory_entry(&sel.scene) {
                        MemoryTraceDetail {
                            key: "{sel.entry_key()}",
                            agent_id: sel.agent_id.clone(),
                            trace_id: sel.run_id.clone(),
                        }
                    }

                    div { class: "rounded-lg border border-base-300 bg-base-100 p-2 space-y-1",
                        div { class: "flex items-center gap-2 flex-wrap",
                            span { class: "badge orz-tag badge-sm", "{scene_label(&sel.scene)}" }
                            span { class: "text-xs text-base-content/60",
                                "{sel.steps} 步 · advisor {sel.advisor_calls} · {format_timestamp_opt(Some(sel.created_at as i64))}"
                            }
                        }
                        div { class: "text-[10px] text-base-content/40 font-mono break-all",
                            "run: {sel.run_id} · fp: {sel.fingerprint}"
                        }
                        div { class: "text-[10px] text-base-content/40 font-mono break-all",
                            "蓝图 {sel.path}"
                        }
                    }

                    // 节点运行图：与聊天侧栏「思考」Tab 共用同一组件（两处各写一套必然漂移）
                    if sel.rounds.is_empty() {
                        div { class: "rounded-lg border border-base-300 bg-base-100 p-2 space-y-1",
                            label { class: "form-label", "节点序列" }
                            div { class: "text-xs text-base-content/60", "该轨迹未采集轮级明细，仅记录节点序列" }
                            ThinkPathGraphView {
                                occurrences: sel.occurrences.clone(),
                                routes: sel.routes.clone(),
                            }
                        }
                    } else {
                        div { class: "rounded-lg border border-base-300 bg-base-100 p-2 space-y-1",
                            label { class: "form-label", "节点运行图" }
                            ThinkPathGraphView {
                                occurrences: sel.occurrences.clone(),
                                routes: sel.routes.clone(),
                            }
                        }
                        div { class: "rounded-lg border border-base-300 bg-base-100 p-2",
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
        assert!(think_trace_has_memory_entry("awaken"));
        assert!(think_trace_has_memory_entry("settle"));
        assert!(think_trace_has_memory_entry("compact"));
        // 总结退出（轮次耗尽收尾）同样写记忆条目
        assert!(think_trace_has_memory_entry("summary"));
        // 意图识别只落思考轨迹
        assert!(!think_trace_has_memory_entry("intent-analyze"));
    }
}
