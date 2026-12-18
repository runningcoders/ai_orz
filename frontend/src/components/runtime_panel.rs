//! Agent 运行时面板组件（注意力视角）
//!
//! 接收 agent_id，轮询 runtime-status，以「主路（注意力焦点）+ 旁路」展示：
//! - **主路**：焦点通路正在干什么（状态 / 上下文 / 思考快照 / 上下文水位），
//!   取消思考只作用于主路（与 `cancel-thinking` 接口的焦点语义一致）；
//! - **旁路**：注意力之外仍在并行运行/收尾的通路（例如专注模式下常规通路还没做完），
//!   只读展示「它正在干什么」，不抢主位、不提供取消入口。
//!
//! 轮询策略：任一条通路 Busy 时 3 秒，否则 30 秒降频。

use crate::api::hr::{cancel_thinking, exit_reflex, get_runtime_status};
use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::hud::{HudPanel, HudProgress};
use crate::components::runtime_badge::runtime_badge_str;
use crate::store::reflex_launch::{ReflexLaunchRequest, use_reflex_launch};
use crate::store::toast::use_toast;
use crate::utils::agent_runtime::{
    any_lane_busy, focus_lane_of, lane_label, lane_title, scene_label, side_lanes_of,
};
use crate::utils::number::format_compact_count;
use common::api::{
    CancelThinkingRequest, LaneRuntimeInfo, RuntimeModeRequest, RuntimeStatusRequest,
    RuntimeStatusResponse,
};
use dioxus::prelude::*;

const POLL_INTERVAL_BUSY_MS: u32 = 3000;
const POLL_INTERVAL_IDLE_MS: u32 = 30000;

/// RuntimePanel Props
#[derive(Props, Clone, PartialEq)]
pub struct RuntimePanelProps {
    /// Agent ID
    pub agent_id: String,
}

/// Agent 运行时面板组件
#[component]
pub fn RuntimePanel(props: RuntimePanelProps) -> Element {
    let toast = use_toast();
    let mut reflex_launch = use_reflex_launch();
    let mut status = use_signal(|| Option::<RuntimeStatusResponse>::None);
    let mut loading = use_signal(|| true);
    let mut show_cancel_confirm = use_signal(|| false);
    let mut cancelling = use_signal(|| false);
    let mut switching_mode = use_signal(|| false);
    let agent_id = props.agent_id.clone();

    // 轮询：use_future 自动管理生命周期，组件卸载自动取消
    use_future(move || {
        let aid = agent_id.clone();
        async move {
            loop {
                match get_runtime_status(RuntimeStatusRequest { id: aid.clone() }).await {
                    Ok(resp) => {
                        status.set(Some(resp));
                        loading.set(false);
                    }
                    Err(e) => {
                        toast.error(format!("加载运行时状态失败: {}", e));
                        loading.set(false);
                    }
                }
                // 任一条通路在跑就高频轮询（旁路也在跑时也要及时刷新）;
                // peek 避免在轮询循环里订阅自身写入的状态
                let any_busy = status.peek().as_ref().is_some_and(any_lane_busy);
                let interval = if any_busy {
                    POLL_INTERVAL_BUSY_MS
                } else {
                    POLL_INTERVAL_IDLE_MS
                };
                gloo_timers::future::TimeoutFuture::new(interval).await;
            }
        }
    });

    let current = status();
    let agent_id_for_cancel = props.agent_id.clone();

    // 取消思考：只作用于主路（后端 cancel-thinking 语义 = 焦点通路）
    let on_cancel_confirm = move |_| {
        show_cancel_confirm.set(false);
        let aid = agent_id_for_cancel.clone();
        cancelling.set(true);
        spawn(async move {
            match cancel_thinking(CancelThinkingRequest { id: aid.clone() }).await {
                Ok(resp) => {
                    if resp.success {
                        toast.success(&resp.message);
                    } else {
                        toast.info(&resp.message);
                    }
                }
                Err(e) => {
                    toast.error(format!("取消失败: {}", e));
                }
            }
            cancelling.set(false);
        });
    };

    // 运行模式切换：进入统一走全局入口弹窗（按当前模式展示退出确认 / 开启选择）；
    // 退出保持本地即时切换。
    let agent_id_for_mode = props.agent_id.clone();
    let on_toggle_mode = move |_| {
        let target_reflex = status()
            .as_ref()
            .map(|s| s.mode != "reflex")
            .unwrap_or(true);
        let aid = agent_id_for_mode.clone();
        if target_reflex {
            reflex_launch.set(Some(ReflexLaunchRequest::new(aid)));
            return;
        }
        switching_mode.set(true);
        spawn(async move {
            match exit_reflex(RuntimeModeRequest {
                id: aid,
                ..Default::default()
            })
            .await
            {
                Ok(resp) => {
                    toast.success(&resp.message);
                    // 立即回显，不等下一次轮询（idle 时轮询间隔 30s）
                    if let Some(s) = status.write().as_mut() {
                        s.mode = resp.mode.clone();
                        for lane in s.lanes.iter_mut() {
                            lane.primary = lane.lane == resp.mode;
                        }
                    }
                }
                Err(e) => toast.error(format!("切换运行模式失败: {}", e)),
            }
            switching_mode.set(false);
        });
    };

    rsx! {
        div { class: "space-y-4",
            // 加载态
            if *loading.read() && current.is_none() {
                div { class: "text-center py-8 text-base-content/50",
                    "加载运行时状态..."
                }
            }

            if let Some(s) = &current {
                {
                    let focus_lane = focus_lane_of(s);
                    let background: Vec<LaneRuntimeInfo> = side_lanes_of(s);
                    let focus_busy = focus_lane.state == "busy";
                    let focus_is_reflex = focus_lane.lane == "reflex";
                    let bg_badge = if background.is_empty() {
                        "无运行".to_string()
                    } else {
                        format!("{} 条在运行", background.len())
                    };
                    rsx! {
                        // 头部：注意力焦点 + 模式切换
                        div { class: "flex items-center justify-between flex-wrap gap-2",
                            div { class: "flex items-center gap-2 min-w-0",
                                span { class: "text-lg font-semibold", "🧠 注意力" }
                                span { class: "badge hud-badge badge-info",
                                    "主路 · {lane_label(&focus_lane.lane)}"
                                }
                                { runtime_badge_str(&focus_lane.state) }
                                if focus_is_reflex {
                                    span { class: "text-xs text-base-content/50", "专注中" }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    class: "btn hud-btn btn-sm",
                                    disabled: *switching_mode.read(),
                                    onclick: on_toggle_mode,
                                    if *switching_mode.read() {
                                        "切换中..."
                                    } else if focus_is_reflex {
                                        "↩ 回到常规"
                                    } else {
                                        "⚡ 进入专注"
                                    }
                                }
                            }
                        }

                        // 主路卡片：注意力所在通路正在干什么
                        HudPanel { signal: Some(focus_busy),
                            div { class: "space-y-3",
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "min-w-0",
                                        div { class: "hud-eyebrow mb-0.5", "主路 · 当前注意力" }
                                        div { class: "font-display text-base font-semibold truncate",
                                            "{lane_title(&focus_lane.lane)}"
                                        }
                                    }
                                    div { class: "flex items-center gap-2 shrink-0",
                                        { runtime_badge_str(&focus_lane.state) }
                                        if focus_busy {
                                            button {
                                                class: "btn hud-btn btn-sm btn-warning",
                                                disabled: *cancelling.read(),
                                                onclick: move |_| show_cancel_confirm.set(true),
                                                if *cancelling.read() {
                                                    "取消中..."
                                                } else {
                                                    "⚡ 取消思考"
                                                }
                                            }
                                        }
                                    }
                                }

                                // 上下文：拿自己的槽（不跨通路读）
                                div { class: "grid grid-cols-1 md:grid-cols-3 gap-2 text-sm",
                                    ContextItem { label: "消息", value: focus_lane.current_message_id.clone() }
                                    ContextItem { label: "任务", value: focus_lane.task_id.clone() }
                                    ContextItem { label: "项目", value: focus_lane.project_id.clone() }
                                }

                                // 思考运行时快照（仅 Busy 时有值）
                                if let Some(tr) = &focus_lane.think_runtime {
                                    ThinkRuntimeCard { think: tr.clone() }
                                } else if focus_busy {
                                    div { class: "text-sm text-base-content/50",
                                        "思考运行时信息暂无"
                                    }
                                } else {
                                    div { class: "text-sm text-base-content/50",
                                        if focus_is_reflex {
                                            "{lane_label(&focus_lane.lane)}空闲：主路待命中（旁路可能仍在处理其他上下文）"
                                        } else {
                                            "{lane_label(&focus_lane.lane)}空闲：当前没有正在进行的思考"
                                        }
                                    }
                                }

                                // 上下文水位（有阈值才展示分母）
                                if focus_lane.context_length_threshold > 0 {
                                    {
                                        let pct = ((focus_lane.context_length as f64
                                            / focus_lane.context_length_threshold as f64)
                                            * 100.0)
                                            .clamp(0.0, 100.0) as i32;
                                        rsx! {
                                            div { class: "space-y-1",
                                                div { class: "flex justify-between text-xs text-base-content/60",
                                                    span { "上下文水位" }
                                                    span { class: "font-mono",
                                                        "{format_compact_count(focus_lane.context_length)} / {format_compact_count(focus_lane.context_length_threshold)}"
                                                    }
                                                }
                                                HudProgress { value: pct, tone: Some("info".to_string()), show_value: Some(false) }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // 旁路：注意力之外仍在运行的通路（只读、并行）
                        div { class: "space-y-2",
                            div { class: "flex items-center gap-2 px-1",
                                span { class: "text-xs tracking-wider uppercase text-base-content/50", "旁路" }
                                span { class: "badge hud-badge badge-ghost", "{bg_badge}" }
                            }
                            if background.is_empty() {
                                div { class: "px-1 text-xs text-base-content/40",
                                    "注意力之外没有正在进行的通路"
                                }
                            } else {
                                for lane in background.iter() {
                                    LaneRow { key: "{lane.lane}", lane: lane.clone() }
                                }
                            }
                        }
                    }
                }
            }

            // 取消确认弹窗
            ConfirmDialog {
                show: *show_cancel_confirm.read(),
                title: "确认取消思考".to_string(),
                message: "将取消主路（当前注意力通路）正在进行的思考；旁路未被取消。取消后 Agent 将在当前轮次完成后退出思考，已消耗的 token 不会回退。确定取消？".to_string(),
                confirm_text: Some("确认取消".to_string()),
                confirm_class: Some("btn hud-btn btn-warning".to_string()),
                on_confirm: on_cancel_confirm,
                on_cancel: move |_| show_cancel_confirm.set(false),
            }
        }
    }
}

/// 旁路行：只读展示该通路正在干什么（状态 / 场景轮次 / 上下文）
#[component]
fn LaneRow(lane: LaneRuntimeInfo) -> Element {
    let think = lane.think_runtime.clone();
    rsx! {
        div { class: "rounded-lg border border-base-content/10 bg-base-200/40 px-3 py-2 space-y-1.5",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0 flex-wrap",
                    span { class: "text-sm font-medium", "{lane_label(&lane.lane)}" }
                    { runtime_badge_str(&lane.state) }
                    if let Some(tr) = &think {
                        span { class: "text-xs text-base-content/60",
                            "{scene_label(&tr.scene)} · 第 {tr.round}/{tr.max_rounds} 轮"
                        }
                    }
                }
                if let Some(tr) = &think {
                    span { class: "text-xs text-base-content/50 font-mono shrink-0",
                        "{format_compact_count(tr.total_tokens)} tok"
                    }
                }
            }
            if lane.task_id.is_some()
                || lane.project_id.is_some()
                || lane.current_message_id.is_some()
            {
                div { class: "flex flex-wrap gap-x-4 gap-y-0.5 text-xs text-base-content/55 font-mono",
                    if let Some(tid) = &lane.task_id {
                        span { "任务 {tid}" }
                    }
                    if let Some(pid) = &lane.project_id {
                        span { "项目 {pid}" }
                    }
                    if let Some(mid) = &lane.current_message_id {
                        span { "消息 {mid}" }
                    }
                }
            }
        }
    }
}

/// 思考运行时快照卡片（嵌在主路卡片内，不再套一层 HudPanel）
#[component]
fn ThinkRuntimeCard(think: common::api::ThinkRuntimeInfo) -> Element {
    let pct = if think.max_rounds > 0 {
        (think.round as f64 / think.max_rounds as f64 * 100.0) as usize
    } else {
        0
    };
    let status_badge = match think.status.as_str() {
        "thinking" => "badge hud-badge badge-warning",
        "cancelled" => "badge hud-badge badge-error",
        "finished" => "badge hud-badge badge-success",
        _ => "badge hud-badge badge-ghost",
    };

    rsx! {
        div { class: "space-y-3",
            // 场景 + 状态
            div { class: "flex items-center justify-between",
                span { class: "text-sm font-medium",
                    "正在做：{scene_label(&think.scene)}"
                }
                span { class: "{status_badge}",
                    "{think.status}"
                }
            }

            // 轮次进度条
            div { class: "space-y-1",
                div { class: "flex justify-between text-xs",
                    span { "轮次 {think.round} / {think.max_rounds}" }
                    span { "{pct}%" }
                }
                HudProgress { value: pct as i32, tone: Some("warning".to_string()), show_value: Some(false) }
            }

            // 指标网格
            div { class: "grid grid-cols-2 md:grid-cols-4 gap-2 text-xs",
                MetricItem { label: "输入 Token", value: format_compact_count(think.tokens_input) }
                MetricItem { label: "输出 Token", value: format_compact_count(think.tokens_output) }
                MetricItem { label: "总 Token", value: format_compact_count(think.total_tokens) }
                MetricItem { label: "工具调用", value: think.tool_call_count.to_string() }
            }

            // trace_id（日志检索用）
            div { class: "text-xs text-base-content/50 font-mono truncate",
                "trace: {think.trace_id}"
            }
        }
    }
}

/// 上下文信息项
#[component]
fn ContextItem(label: &'static str, value: Option<String>) -> Element {
    rsx! {
        div { class: "bg-base-200 rounded px-2 py-1",
            span { class: "text-xs text-base-content/50 block", "{label}" }
            span { class: "text-sm font-mono truncate block",
                {value.unwrap_or_else(|| "—".to_string())}
            }
        }
    }
}

/// 指标项
#[component]
fn MetricItem(label: &'static str, value: String) -> Element {
    rsx! {
        div { class: "bg-base-200 rounded px-2 py-1 text-center",
            div { class: "text-base-content/50", "{label}" }
            div { class: "font-mono font-semibold", "{value}" }
        }
    }
}
