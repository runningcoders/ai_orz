//! 底部横幅（MMORPG 式：左下信息卡 / 中间对话框 / 右下预留，左右通透）
//!
//! 纯渲染函数：对话状态与信号由页面壳传入。
//! 紧凑态只保留消息区；专注态左侧是主信息区（主消息链 / 话题 / 详情），
//! 右侧是总览 + 可拉伸的实时事件中心。

use dioxus::prelude::*;
use wasm_bindgen::JsCast;

use common::api::{
    AgentListItem, GetAgentRequest, GetAgentResponse, GetProjectRequest, GetProjectResponse,
    GetTaskRequest, GetTaskResponse, MessageListItem, RuntimeStatusRequest, RuntimeStatusResponse,
};

use crate::api::hr::{get_agent, get_runtime_status};
use crate::api::project::{get_project, get_task};
use crate::components::avatar_bubble::collapse_avatar_bubble;
use crate::components::chat::{
    AgentTracePanel, CancelThinkingButton, ChatInputArea, QuotedPreview, ReplyPreview,
    RichMessageItem, ThreadChain, message_preview_text, truncate_preview,
};
use crate::components::hud::HudProgress;
use crate::components::markdown::MarkdownRenderer;
use crate::components::mention_picker::{MentionState, mention_kinds_for, mention_tabs};
use crate::components::ring_progress::RingProgress;
use crate::components::runtime_badge::{runtime_badge_i32, runtime_badge_str};
use crate::hooks::use_attachments::AttachmentComposer;
use crate::pages::workspace::live_center::{
    AgentLiveCenter, ContextUsageUpdate, LiveDetail, LiveDetailText, TokenUsageTotals,
};
use crate::store::directory::use_directory;
use crate::utils::agent_runtime::{
    agent_status_line, lane_label, runtime_state_code, runtime_state_label, scene_label,
    side_lanes_of,
};
use crate::utils::{
    avatar_initials,
    number::format_compact_count,
    status::{
        priority_badge, progress_tone, project_status_badge, project_status_text, tag_chip,
        task_status_badge, task_status_text,
    },
    time::{format_datetime, now_ms},
};

use super::helpers::{EntryScene, WORKSPACE_CHAT_INPUT_ID, WORKSPACE_CHAT_SCROLL_ID};

/// 专注态左侧主区当前展示的详情页
#[derive(Clone, PartialEq)]
pub(crate) enum FocusLeftDetail {
    /// 任务完整上下文
    Task,
    /// 项目完整上下文
    Project,
    /// 实时事件中心里某条工具/事件的完整载荷
    LiveText(LiveDetailText),
    /// 完整思考轨迹
    LiveTrace,
}

/// 1V1 页标题行的场景快捷入口动作：进入 / 退出「专注」与「通话」。
///
/// 与个人名片上的两个图标同源（⚡ 专注 / ☎ 通话），但**本组件只上报动作，不写状态**
/// —— 页面壳把四种动作翻译成导航（`reflex:<id>` / `call:<id>` / `agent:<id>`），
/// 场景仍由入口 URL 唯一决定（见 `helpers::EntryScene` 的口径）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SceneModeAction {
    EnterFocus,
    ExitFocus,
    EnterCall,
    ExitCall,
}

/// 场景快捷入口的两个模式（对应个人名片上的两个图标）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SceneModeKind {
    /// 专注：它自己在跑（`reflex:` 入口）
    Focus,
    /// 通话：秒级互答（`call:` 入口）
    Call,
}

/// 单个场景快捷按钮的展示状态（[`scene_mode_button`] 的产物，便于单测）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct SceneModeButton {
    /// 该模式是否已生效：生效时按钮退化为「退出」
    pub(crate) active: bool,
    /// 另一模式生效期间禁用 —— 用户明确要求：必须先退出当前模式，才能进入下一个
    pub(crate) disabled: bool,
    /// hover 文案（写清「进入什么 / 退出什么」）
    pub(crate) title: &'static str,
}

/// 入口场景 → 某个模式按钮的展示状态。
///
/// 真值表（行 = 入口场景，列 = 按钮）：
///
/// | 场景 | 专注按钮 | 通话按钮 |
/// |---|---|---|
/// | `agent:`（未进入） | 进入 | 进入 |
/// | `reflex:`（专注中） | 退出 | 禁用（先退出专注） |
/// | `call:`（通话中） | 禁用（先退出通话） | 退出 |
///
/// 判据是**入口场景**而不是运行时状态位：同一页面里「此刻在哪个场景」只有 URL 一个
/// 真相源，运行时 `mode` 要等 5s 轮询才更新，拿它做按钮态会闪。
pub(crate) fn scene_mode_button(scene: EntryScene, mode: SceneModeKind) -> SceneModeButton {
    let active = matches!(
        (scene, mode),
        (EntryScene::Focus, SceneModeKind::Focus) | (EntryScene::Call, SceneModeKind::Call)
    );
    let blocked = scene != EntryScene::Message && !active;
    let title = match (mode, active, blocked) {
        (SceneModeKind::Focus, true, _) => "退出专注模式（它不再自己跑）",
        (SceneModeKind::Focus, false, true) => "需先退出通话，才能进入专注模式",
        (SceneModeKind::Focus, false, false) => "进入专注模式（它自己在跑）",
        (SceneModeKind::Call, true, _) => "退出通话（先挂断，再回消息）",
        (SceneModeKind::Call, false, true) => "需先退出专注模式，才能进入通话",
        (SceneModeKind::Call, false, false) => "进入通话（秒级互答）",
    };
    SceneModeButton {
        active,
        disabled: blocked,
        title,
    }
}

/// 按钮展示用场景：入口是 `reflex:` 但运行时已明确处于常规模式（Agent 自行退出 /
/// 其它入口退出后轮询回流），按钮不能再显示「退出」，按消息场景展示「进入专注」。
/// 运行时首帧未到（None）保持入口判定，避免进入专注瞬间闪回「进入」。
pub(crate) fn resolve_scene_for_buttons(
    entry_scene: EntryScene,
    runtime_mode: Option<&str>,
) -> EntryScene {
    match entry_scene {
        EntryScene::Focus => match runtime_mode {
            Some(mode) if mode != "reflex" => EntryScene::Message,
            _ => EntryScene::Focus,
        },
        other => other,
    }
}

/// 标题行「模式徽标」文案（A5）：**按场景 + 运行时校正**，不再只看 `runtime.mode`。
///
/// 旧写法 `if runtime.mode == "reflex" { "专注模式" }` 有两个错：
/// ① 退出通话（回 `agent:` 场景）后 5s 快照还没刷新，徽标仍挂着「专注模式」；
/// ② 通话场景（`call:`，运行时同样是 reflex）会被错标成「专注模式」——
///    把「专注」与「通话」两个场景状态搞混。
///
/// 判据与 [`resolve_scene_for_buttons`] 同源（入口场景 + 运行时 mode 校正）：
/// - `Focus` 校正后仍是 Focus ⇒ 「专注模式」（含运行时首帧未到，避免进入瞬间闪掉）
/// - `Call` 且运行时确实在 reflex ⇒ 「通话中」
/// - 其余（`Message` 场景 / 运行时已非 reflex 的 Call）⇒ `None`，不显示徽标
pub(crate) fn scene_mode_badge(
    entry_scene: EntryScene,
    runtime_mode: Option<&str>,
) -> Option<&'static str> {
    match resolve_scene_for_buttons(entry_scene, runtime_mode) {
        EntryScene::Focus => Some("专注模式"),
        EntryScene::Call if runtime_mode == Some("reflex") => Some("通话中"),
        _ => None,
    }
}

/// 被动退出自愈的一步采样结果（[`scene_stale_step`] 的产物，便于单测）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct SceneStaleDecision {
    /// 本次采样是否发现「场景已过期」—— `true` 时调用方通知页面壳清 URL（只应发生一次）
    pub(crate) fire: bool,
    /// 下一步要记住的 `was_reflex` 状态
    pub(crate) was_reflex: bool,
}

/// 被动退出自愈判定（P0-1 / F1）：入口是场景深链（`reflex:` / `call:`）时，
/// 轮询**见过** `reflex` 之后又见回非 reflex，才算「被动退出」——通知页面壳
/// 清掉 URL 场景后缀一次。
///
/// 两类深链都走这条自愈（`call:` 场景的通话建立同样 `enter_reflex`，mode 也是
/// `reflex`）：主动挂断 / 断线 / 停止语音有 `VoicePanel::on_call_ended` 直清；
/// 这里兜的是「别的入口退出了专注（Agent 自退 / 另一个 tab 退出 / 运行面板切回）
/// 而 URL 还停在场景深链」的被动路径。
///
/// `was_reflex` 守卫不可省：深链 `reflex:<id>` 且运行时一直是 standard（启动弹窗
/// 还没确认 / 刚点进来）时，若直接按「mode != reflex 就清」会把启动弹窗的场景抹掉。
/// `call:` 深链未拨号时同理（mode 还是 standard，**不许**把 call: URL 清走）。
/// 只有**真进过** reflex 再退出才清。判定谓词与 [`resolve_scene_for_buttons`] 同源
/// （场景深链 + mode != reflex ⇒ 场景已失效）。
pub(crate) fn scene_stale_step(
    entry_scene: EntryScene,
    runtime_mode: Option<&str>,
    was_reflex: bool,
) -> SceneStaleDecision {
    match entry_scene {
        EntryScene::Focus | EntryScene::Call => match runtime_mode {
            // 见过 reflex：记住「真进过」，不触发
            Some("reflex") => SceneStaleDecision {
                fire: false,
                was_reflex: true,
            },
            // 进过 reflex 又退回常规：判被动退出（清一次，随后 was_reflex 归零）
            Some(_) if was_reflex => SceneStaleDecision {
                fire: true,
                was_reflex: false,
            },
            // 运行时首帧未到（None）或从未进过 reflex：保持原状态，绝不误清
            _ => SceneStaleDecision {
                fire: false,
                was_reflex,
            },
        },
        // 非场景入口（Message）：不适用，was_reflex 复位
        EntryScene::Message => SceneStaleDecision {
            fire: false,
            was_reflex: false,
        },
    }
}

// 置底状态气泡文案由 `utils::agent_runtime::agent_status_line` 统一提供，
// 与对话页 `ChatAgentStatusBubble` 同口径。

/// 场景快捷图标：与个人名片同一组语义（⚡ 专注 / 听筒 通话）
fn scene_mode_icon(mode: SceneModeKind) -> Element {
    let d = match mode {
        // 闪电：它自己在跑
        SceneModeKind::Focus => "M13 2L3 14h7l-1 8 10-12h-7l1-8z",
        // 听筒：秒级互答
        SceneModeKind::Call => {
            "M22 16.92v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6A19.79 19.79 0 0 1 2.12 4.18 2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72c.13.96.36 1.9.7 2.81a2 2 0 0 1-.45 2.11L8.09 9.91a16 16 0 0 0 6 6l1.27-1.27a2 2 0 0 1 2.11-.45c.91.34 1.85.57 2.81.7A2 2 0 0 1 22 16.92z"
        }
    };
    rsx! {
        svg {
            width: 14, height: 14, view_box: "0 0 24 24",
            fill: "none", stroke: "currentColor", stroke_width: 1.9,
            path { d: "{d}" }
        }
    }
}

/// 把底部消息区滚到最新一条
///
/// 收起态高度不足以滚动（`scrollTop` 恒为 0），展开后若不主动滚动，
/// 会停在当前加载的最早一条上 —— 表现为「一点开就回到第一条」。
pub fn scroll_to_latest() {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let Some(el) = doc.get_element_by_id(WORKSPACE_CHAT_SCROLL_ID) else {
        return;
    };
    if let Ok(el) = el.dyn_into::<web_sys::HtmlElement>() {
        el.set_scroll_top(el.scroll_height());
    }
}

/// 鼠标点击对话框时要不要把焦点抢到输入框。
///
/// ⚠️ 鼠标拖选松手也会补发 `click`：此时文档里仍有非折叠选区，若立刻
/// `focus()` 输入框，浏览器会把 document 选区折叠 —— 用户看到的就是
/// 「松开鼠标选中就被清空」（工作台私聊页根因链的一环）。
/// 纯函数（不碰 window），host 目标可单测。
fn should_focus_input(has_selection: bool) -> bool {
    !has_selection
}

/// 详情页里的一组「小标题 + 卡片」
#[component]
fn DetailSection(title: String, children: Element) -> Element {
    rsx! {
        section { class: "space-y-1",
            div { class: "text-xs font-medium text-base-content/60", "{title}" }
            div { class: "hud-glass rounded-lg p-3 text-sm leading-relaxed", {children} }
        }
    }
}

/// 详情页里的键值对
fn detail_meta(label: &str, value: String) -> Element {
    rsx! {
        div { class: "min-w-0",
            div { class: "text-[10px] text-base-content/40", "{label}" }
            div { class: "text-xs text-base-content/75 break-words", "{value}" }
        }
    }
}

/// 任务完整上下文：右栏只留摘要，长内容统一铺在左侧
fn task_detail_body(t: &GetTaskResponse, project_name: Option<&str>) -> Element {
    rsx! {
        div { class: "space-y-4",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: "{task_status_badge(t.status)}", "{task_status_text(t.status)}" }
                span { class: "{priority_badge(t.priority)}", "P{t.priority}" }
                span { class: "text-[11px] text-base-content/45", "进度 {t.progress}%" }
                for tag in t.tags.iter() {
                    span { class: "{tag_chip()}", "{tag}" }
                }
            }
            div { class: "grid grid-cols-2 gap-x-6 gap-y-3",
                {detail_meta("任务 ID", t.id.clone())}
                {detail_meta(
                    "所属项目",
                    project_name
                        .map(str::to_string)
                        .or_else(|| t.project_id.clone())
                        .unwrap_or_else(|| "—".to_string()),
                )}
                {detail_meta("分配对象", t.assignee_id.clone())}
                {detail_meta("优先级", t.priority.to_string())}
                {detail_meta("创建者", t.created_by.clone())}
                {detail_meta(
                    "截止时间",
                    t.due_at
                        .map(format_datetime)
                        .unwrap_or_else(|| "—".to_string()),
                )}
            }
            if let Some(desc) = &t.description
                && !desc.trim().is_empty()
            {
                DetailSection { title: "任务描述",
                    MarkdownRenderer { content: desc.clone() }
                }
            }
            if let Some(plan) = &t.execution_plan
                && !plan.trim().is_empty()
            {
                DetailSection { title: "执行计划",
                    MarkdownRenderer { content: plan.clone() }
                }
            }
            if let Some(result) = &t.execution_result
                && !result.trim().is_empty()
            {
                DetailSection { title: "执行结果",
                    MarkdownRenderer { content: result.clone() }
                }
            }
            if !t.acceptance_criteria.trim().is_empty() {
                DetailSection { title: "验收标准",
                    MarkdownRenderer { content: t.acceptance_criteria.clone() }
                }
            }
            if let Some(artifacts) = &t.artifacts
                && !artifacts.is_empty()
            {
                DetailSection { title: format!("交付产物 · {} 项", artifacts.len()),
                    div { class: "space-y-2",
                        for art in artifacts.iter() {
                            div { class: "flex items-start gap-2", key: "{art.id}",
                                span { "📄" }
                                div { class: "min-w-0",
                                    div { class: "text-xs text-base-content/80", "{art.name}" }
                                    if !art.description.is_empty() {
                                        div { class: "text-[11px] text-base-content/45",
                                            "{art.description}"
                                        }
                                    }
                                    div { class: "font-mono text-[10px] text-base-content/30 break-all",
                                        "{art.file_path}"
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

/// 项目完整上下文：描述 / 运作流程 / 指导建议可能很长，放到左侧大宽页
fn project_detail_body(p: &GetProjectResponse) -> Element {
    rsx! {
        div { class: "space-y-4",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: "{project_status_badge(p.status)}", "{project_status_text(p.status)}" }
                span { class: "{priority_badge(p.priority)}", "P{p.priority}" }
                for tag in p.tags.iter() {
                    span { class: "{tag_chip()}", "{tag}" }
                }
            }
            div { class: "grid grid-cols-2 gap-x-6 gap-y-3",
                {detail_meta("项目 ID", p.id.clone())}
                {detail_meta(
                    "负责人",
                    p.owner_agent_id.clone().unwrap_or_else(|| "—".to_string()),
                )}
                {detail_meta("根用户", p.root_user_id.clone())}
                {detail_meta(
                    "开始",
                    p.start_at
                        .map(format_datetime)
                        .unwrap_or_else(|| "—".to_string()),
                )}
                {detail_meta(
                    "截止",
                    p.due_at
                        .map(format_datetime)
                        .unwrap_or_else(|| "—".to_string()),
                )}
                {detail_meta("创建", format_datetime(p.created_at))}
            }
            if let Some(desc) = &p.description
                && !desc.trim().is_empty()
            {
                DetailSection { title: "项目描述",
                    MarkdownRenderer { content: desc.clone() }
                }
            }
            if let Some(workflow) = &p.workflow
                && !workflow.trim().is_empty()
            {
                DetailSection { title: "运作流程",
                    MarkdownRenderer { content: workflow.clone() }
                }
            }
            if let Some(guidance) = &p.guidance
                && !guidance.trim().is_empty()
            {
                DetailSection { title: "指导建议",
                    MarkdownRenderer { content: guidance.clone() }
                }
            }
        }
    }
}

/// 消息列表：专注态与展开态共用的滚动容器。
///
/// ⚠️ 必须独立成组件：右侧现场轮询（runtime / task / profile / project）
/// 每 5s 写 signal，若列表与现场共处一个渲染作用域，任何一次写入都会
/// 重建消息 DOM、`scrollTop` 归零 —— 表现为「一抖回到最上边」。
/// 独立订阅后，本组件只读消息相关 signal，现场变化不再波及滚动位置。
/// 消息区置底状态气泡（对齐对话页 `ChatAgentStatusBubble`）：Busy 时给出停止思考入口。
///
/// 独立组件订阅 `runtime` 信号：现场轮询变化只重渲染本组件，不波及消息列表
/// （避免周期性重建消息 DOM 导致滚动位置归零）。
#[component]
fn WorkspaceAgentStatusBubble(
    runtime: Signal<Option<RuntimeStatusResponse>>,
    chat_is_typing: Signal<bool>,
    target_agent_id: Option<String>,
) -> Element {
    let rt = runtime.read();
    let typing = *chat_is_typing.read();
    let state_key = rt.as_ref().map(|r| r.state.as_str()).unwrap_or("idle");
    let state = runtime_state_code(state_key);
    let Some(status) = agent_status_line(typing, state) else {
        return rsx! {};
    };
    let mut runtime_on_cancel = runtime;
    let mut chat_typing_on_cancel = chat_is_typing;
    let on_cancelled = EventHandler::new(move |_: ()| {
        if let Some(rt) = runtime_on_cancel.write().as_mut() {
            rt.state = "idle".to_string();
            rt.think_runtime = None;
            // 主路快照同步回显（lanes 里的 primary 条目），旁路保持不动
            for lane in rt.lanes.iter_mut().filter(|l| l.primary) {
                lane.state = "idle".to_string();
                lane.think_runtime = None;
            }
        }
        chat_typing_on_cancel.set(false);
    });
    rsx! {
        div { class: "message-item agent",
            div { class: "message-avatar", "A" }
            div { class: "flex items-center gap-2 px-1 py-1",
                if state_key == "resting" {
                    span { "🌙" }
                } else {
                    div { class: "typing-indicator",
                        div { class: "typing-dot" }
                        div { class: "typing-dot" }
                        div { class: "typing-dot" }
                    }
                }
                span { class: "text-sm opacity-70", "{status}" }
                // 仅思考中给就地停止入口；休息中取消思考无意义。
                if state_key == "busy" {
                    if let Some(aid) = target_agent_id {
                        CancelThinkingButton { agent_id: aid, on_cancelled }
                    }
                }
            }
        }
    }
}

#[component]
fn ChatMessageList(
    focus: bool,
    focused: bool,
    chat_messages: Signal<Vec<MessageListItem>>,
    chat_is_typing: Signal<bool>,
    /// 现场运行时快照（只透传给状态气泡订阅，本组件不 read，保持列表隔离）
    runtime: Signal<Option<RuntimeStatusResponse>>,
    show_receiver: bool,
    /// 会话目标 Agent（专注态的 Agent）：只决定气泡配色档位 / 停止思考目标
    target_agent_id: Option<String>,
    on_load_older: EventHandler<()>,
    thread_root: Signal<Option<String>>,
    left_detail: Signal<Option<FocusLeftDetail>>,
    /// 回复目标：点消息卡片的回复角标后写入，驱动输入区引用条
    reply_target: Signal<Option<MessageListItem>>,
) -> Element {
    // 滚动跟随下沉到消息列表本体：use_effect 在 DOM 提交后执行，
    // 不靠页面壳的 16ms 定时（专注态几十上百条富消息渲染不完，
    // scroll_height() 拿到的是中间值 → 视觉上停在顶部/中途）。
    // ⚠️ 只跟随「用户本就在底部」：上拉加载历史会在头部前置追加，
    // 若无条件滚底，刚拉到的历史会被立刻冲掉。
    let mut at_bottom = use_signal(|| true);
    use_effect(move || {
        // 依赖「末条 id」而非消息数：切会话时两边都是满页（数量相同）也能滚底；
        // 上拉历史只前置追加、末条不变，此处不触发，位置自然保留。
        let tail_id = chat_messages().last().map(|m| m.message_id.clone());
        let typing = *chat_is_typing.read();
        if !at_bottom() {
            return;
        }
        let _ = (tail_id, typing);
        spawn(async move {
            scroll_to_latest();
        });
    });

    let msgs = chat_messages.read();
    let is_typing = *chat_is_typing.read();
    let directory = use_directory();
    let dir = directory.read();
    // 一次建索引，避免每条消息都线性扫全表（专注态可能加载几百条历史）
    let msg_by_id: std::collections::HashMap<&str, &MessageListItem> =
        msgs.iter().map(|m| (m.message_id.as_str(), m)).collect();
    let reply_map: std::collections::HashMap<String, ReplyPreview> = msgs
        .iter()
        .filter_map(|m| {
            let target = msg_by_id.get(m.reply_to_id.as_deref()?)?;
            let text = truncate_preview(&message_preview_text(target));
            Some((
                m.message_id.clone(),
                ReplyPreview {
                    message_id: target.message_id.clone(),
                    root_id: target
                        .root_id
                        .clone()
                        .or_else(|| Some(target.message_id.clone())),
                    sender: dir.sender_name(target),
                    text,
                },
            ))
        })
        .collect();
    let mut thread_root = thread_root;
    let mut left_detail = left_detail;
    let on_open_thread: Option<EventHandler<String>> = Some(Callback::new(move |root: String| {
        left_detail.set(None);
        thread_root.set(Some(root));
    }));

    rsx! {
        div {
            id: WORKSPACE_CHAT_SCROLL_ID,
            class: if focus {
                "h-full overflow-y-auto p-3 rounded-t-xl"
            } else if focused {
                "overflow-y-auto p-3 max-h-48 rounded-t-xl"
            } else {
                "p-2 max-h-24 overflow-hidden rounded-t-xl"
            },
            style: if focused {
                "opacity: 1; mask-image: none; -webkit-mask-image: none;"
            } else {
                "opacity: 0.7; mask-image: linear-gradient(to bottom, transparent 0%, black 30%, black 100%); -webkit-mask-image: linear-gradient(to bottom, transparent 0%, black 30%, black 100%);"
            },
            onscroll: move |_| {
                collapse_avatar_bubble();
                let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
                    return;
                };
                let Some(el) = doc
                    .get_element_by_id(WORKSPACE_CHAT_SCROLL_ID)
                    .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok())
                else {
                    return;
                };
                let top = el.scroll_top();
                // 留 40px 容差：消息卡片展开/收起会让 max 抖动，
                // 不加容差会导致「明明在底部」被判成离开底部。
                let max_scroll = el.scroll_height() - el.client_height();
                let bottom = top >= max_scroll - 40;
                if at_bottom() != bottom {
                    at_bottom.set(bottom);
                }
                if top == 0 {
                    on_load_older.call(());
                }
            },
            if msgs.is_empty() && !is_typing {
                div { class: "text-center text-sm text-base-content/40 py-2",
                    "💬 输入消息开始对话"
                }
            }
            div { class: "space-y-1",
                for msg in (if focused { msgs.iter().collect::<Vec<_>>() } else { msgs.iter().rev().take(3).rev().collect::<Vec<_>>() }).into_iter() {
                    {
                        // 点「回复」角标：写入 reply_target，输入区据此显示引用条
                        let reply_msg = msg.clone();
                        let on_reply: Option<EventHandler<()>> = Some(Callback::new(move |_: ()| {
                            reply_target.set(Some(reply_msg.clone()));
                        }));
                        rsx! {
                            RichMessageItem {
                                key: "{msg.message_id}",
                                msg: msg.clone(),
                                show_receiver,
                                avatar_popover: focus,
                                collapse_height: if focus { 300 } else if focused { 180 } else { 96 },
                                target_agent_id: target_agent_id.clone(),
                                quoted: reply_map.get(&msg.message_id).map(|r| QuotedPreview {
                                    sender: r.sender.clone(),
                                    content: r.text.clone(),
                                    root_id: r.root_id.clone(),
                                }),
                                on_reply,
                                on_open_thread,
                            }
                        }
                    }
                }
                // 停止思考入口落在消息区置底状态气泡内（对齐对话页），不再放右侧面板标题行
                WorkspaceAgentStatusBubble {
                    runtime,
                    chat_is_typing,
                    target_agent_id,
                }
            }
        }
    }
}

/// 话题浮层：话题链 + 紧凑浮层，独立于消息列表订阅。
///
/// ⚠️ 只读 `thread_root` + 消息快照，不读 runtime —— 去掉了
/// 「现场正在处理的消息 id → 消息链定位」这条交叉边。
#[component]
fn FocusThreadOverlay(
    focus: bool,
    chat_messages: Signal<Vec<MessageListItem>>,
    thread_root: Signal<Option<String>>,
) -> Element {
    let msgs = chat_messages.read();
    let thread_now = thread_root();
    let directory = use_directory();
    let dir = directory.read();
    let msg_by_id: std::collections::HashMap<&str, &MessageListItem> =
        msgs.iter().map(|m| (m.message_id.as_str(), m)).collect();
    let reply_map: std::collections::HashMap<String, ReplyPreview> = msgs
        .iter()
        .filter_map(|m| {
            let target = msg_by_id.get(m.reply_to_id.as_deref()?)?;
            let text = truncate_preview(&message_preview_text(target));
            Some((
                m.message_id.clone(),
                ReplyPreview {
                    message_id: target.message_id.clone(),
                    root_id: target
                        .root_id
                        .clone()
                        .or_else(|| Some(target.message_id.clone())),
                    sender: dir.sender_name(target),
                    text,
                },
            ))
        })
        .collect();

    // 话题根固定保留，再取尾部最多 7 条；当前消息一律按话题末条标记，
    // 不再依赖现场 runtime 的「正在处理消息 id」。
    let thread_items: Vec<MessageListItem> = thread_now
        .as_ref()
        .map(|root| {
            msgs.iter()
                .filter(|m| m.message_id == *root || m.root_id.as_deref() == Some(root.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let thread_mode = !thread_items.is_empty();
    let thread_chain_items: Vec<(MessageListItem, bool, String)> = thread_items
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            let is_current = idx + 1 == thread_items.len();
            (m.clone(), is_current, message_preview_text(m))
        })
        .collect();
    let compact_chain: Vec<(MessageListItem, bool, String)> = if thread_chain_items.len() <= 8 {
        thread_chain_items.clone()
    } else {
        let mut items = vec![thread_chain_items[0].clone()];
        items.extend_from_slice(&thread_chain_items[thread_chain_items.len() - 7..]);
        items
    };
    let panel_title = format!("话题 · {} 条", thread_items.len());

    rsx! {
        if focus && thread_mode {
            div {
                class: "absolute inset-0 z-10 flex flex-col rounded-t-xl bg-base-100/95 backdrop-blur-md",
                onclick: move |e| e.stop_propagation(),
                div { class: "flex items-center gap-2 border-b border-base-content/10 px-3 py-2",
                    button {
                        class: "btn hud-btn btn-ghost btn-xs gap-1",
                        onclick: move |_| thread_root.set(None),
                        "← 返回"
                    }
                    span { class: "text-sm font-medium", "{panel_title}" }
                    span { class: "ml-auto text-[10px] text-base-content/40", "话题链" }
                }
                div { class: "flex-1 min-h-0 overflow-y-auto p-3",
                    div { class: "hud-glass rounded-lg p-2",
                        ThreadChain {
                            items: thread_chain_items.clone(),
                            reply_map: reply_map.clone(),
                        }
                    }
                }
            }
        }
        if !focus && thread_mode {
            div {
                class: "absolute inset-x-2 bottom-full z-30 mb-2 max-h-[55vh] overflow-y-auto rounded-xl border border-base-content/10 bg-base-100/95 p-3 shadow-[0_18px_50px_-18px_rgba(0,0,0,0.75)] backdrop-blur-md",
                onclick: move |e| e.stop_propagation(),
                div { class: "flex items-center text-xs font-medium text-base-content/60",
                    span { "{panel_title}" }
                    button {
                        class: "ml-auto text-[10px] text-base-content/40 transition-colors hover:text-primary",
                        onclick: move |_| thread_root.set(None),
                        "关闭话题"
                    }
                }
                div { class: "mt-1.5",
                    ThreadChain { items: compact_chain, reply_map }
                }
            }
        }
    }
}

/// 现场快照句柄：由页面壳创建成一组，传给现场面板（写）与详情浮层（读）。
/// `bottom_dock` 自身只持有句柄、不 `.read()`，轮询写入不会触发页面壳重渲染。
#[derive(Clone, Copy, PartialEq)]
struct SceneSnapshots {
    runtime: Signal<Option<RuntimeStatusResponse>>,
    task: Signal<Option<GetTaskResponse>>,
    profile: Signal<Option<GetAgentResponse>>,
    project: Signal<Option<GetProjectResponse>>,
}

/// 事件上下文快照的有效期：超过它没新轮次事件，就退回 Agent 接口轮询值。
///
/// 取 15s：专注态 5s 一拍、profile 30s 一拍，一轮 think 通常数秒~数十秒；
/// 15s 足够覆盖「两轮之间」的间隙，又不会在 Agent 转 Idle 后让旧值停留太久。
const CONTEXT_EVENT_TTL_MS: i64 = 15_000;

/// 事件驱动的上下文值 vs 轮询快照：决定小组件此刻展示哪一份。
///
/// 规则（用户拍板）：
/// - 事件有值且未过期 → 用事件值（`tokens_input` 与后端 `context_length` 同源）；
/// - 事件从未写过（无值）→ 用轮询值，避免首屏空白；
/// - 事件过期（一段时间没新轮次）→ 用轮询值兜底，防止 Stop/断线后冻住旧读数。
///
/// 注意顺序：先看事件是否「新鲜可用」，再退回轮询；不能用轮询无条件覆盖事件，
/// 否则 30s 的滞后轮询会把刚到的事件值盖掉。
fn resolve_context_usage(
    event: Option<ContextUsageUpdate>,
    polled: Option<(u64, Option<u64>)>,
    now: i64,
) -> Option<(u64, Option<u64>)> {
    if let Some(ev) = event
        && now.saturating_sub(ev.at_ms) < CONTEXT_EVENT_TTL_MS
    {
        let threshold = if ev.context_length_threshold > 0 {
            Some(ev.context_length_threshold)
        } else {
            polled.and_then(|(_, t)| t)
        };
        return Some((ev.context_length, threshold));
    }
    polled
}

/// 累计 token（本次专注）vs 轮询 token（近 60 分钟）：
/// 只要本次专注收到过轮次事件，就用事件账本；它没有 TTL——轮次停了表示没有新消耗，
/// 累计值本就该停住，回落窗口值反而会让数字倒退。从未收到事件时才用轮询兜底首屏。
fn resolve_token_usage(
    event: Option<TokenUsageTotals>,
    polled: Option<(u64, u64, u64, u64)>,
) -> Option<(u64, u64, u64, u64)> {
    event
        .map(|t| (t.input, t.output, t.cached, t.reasoning))
        .or(polled)
}

/// 左侧详情浮层：任务 / 项目 / 实时详情。只读现场快照 + 详情槽，
/// 不订阅消息列表 —— 开合详情不影响消息区滚动位置。
#[component]
fn FocusDetailOverlay(
    scene: SceneSnapshots,
    selected_agent: Option<AgentListItem>,
    left_detail: Signal<Option<FocusLeftDetail>>,
) -> Element {
    let detail_now = left_detail();
    let Some(detail) = detail_now else {
        return rsx! {};
    };
    let task = scene.task.read();
    let project = scene.project.read();
    let project_name = project.as_ref().map(|p| p.name.clone());
    let (title, subtitle) = match &detail {
        FocusLeftDetail::Task => (
            "任务详情".to_string(),
            task.as_ref().map(|t| t.title.clone()).unwrap_or_default(),
        ),
        FocusLeftDetail::Project => (
            "项目详情".to_string(),
            project_name.clone().unwrap_or_default(),
        ),
        FocusLeftDetail::LiveText(t) => (t.title.clone(), t.subtitle.clone()),
        FocusLeftDetail::LiveTrace => (
            "完整轨迹".to_string(),
            selected_agent
                .as_ref()
                .map(|a| a.name.clone())
                .unwrap_or_default(),
        ),
    };

    rsx! {
        div {
            class: "absolute inset-0 z-20 flex flex-col rounded-t-xl bg-base-100/95 backdrop-blur-md",
            onclick: move |e| e.stop_propagation(),
            div { class: "flex items-center gap-2 border-b border-base-content/10 px-3 py-2",
                button {
                    class: "btn hud-btn btn-ghost btn-xs gap-1",
                    onclick: move |_| left_detail.set(None),
                    "← 返回"
                }
                div { class: "min-w-0",
                    div { class: "text-sm font-medium truncate", "{title}" }
                    if !subtitle.is_empty() {
                        div { class: "text-[10px] text-base-content/40 truncate", "{subtitle}" }
                    }
                }
            }
            // 轨迹分栏自带左右独立滚动，外层不能再套一个滚动容器（双滚动条）
            div { class: if matches!(detail, FocusLeftDetail::LiveTrace) {
                "flex-1 min-h-0 overflow-hidden p-4"
            } else {
                "flex-1 min-h-0 overflow-y-auto p-4"
            },
                if let FocusLeftDetail::Task = detail {
                    if let Some(t) = task.as_ref() {
                        {task_detail_body(t, project_name.as_deref())}
                    } else {
                        div { class: "text-sm text-base-content/45",
                            "任务详情尚未加载完成，请稍后重试。"
                        }
                    }
                }
                if let FocusLeftDetail::Project = detail {
                    if let Some(p) = project.as_ref() {
                        {project_detail_body(p)}
                    } else {
                        div { class: "text-sm text-base-content/45",
                            "项目详情尚未加载完成，请稍后重试。"
                        }
                    }
                }
                if let FocusLeftDetail::LiveText(ref t) = detail {
                    div { class: "hud-glass rounded-lg p-4",
                        // 思考正文默认 Markdown（列表 / 加粗 / 代码块）；工具详情
                        // 是结构化字段 + JSON 载荷，仍按原文预格式展示。
                        if t.markdown {
                            MarkdownRenderer { content: t.body.clone() }
                        } else {
                            pre { class: "whitespace-pre-wrap break-all font-mono text-xs leading-relaxed text-base-content/75",
                                "{t.body}"
                            }
                        }
                    }
                }
                if let FocusLeftDetail::LiveTrace = detail {
                    if let Some(a) = &selected_agent {
                        div { class: "h-full min-h-0",
                            AgentTracePanel {
                                agent_id: a.id.clone(),
                                extra_class: Some("h-full".to_string()),
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 右侧现场面板：runtime / task / project / profile 四份快照的轮询与渲染。
///
/// ⚠️ 独立组件 + 独立订阅：轮询每 5s 写 signal 只重渲染本面板，
/// 不重渲染消息列表与输入框；这是「专注态消息区周期性一抖」的根治点。
#[component]
fn FocusScenePanel(
    scene: SceneSnapshots,
    focus_agent_id: Option<String>,
    selected_agent: Option<AgentListItem>,
    on_exit_focus: EventHandler<()>,
    left_detail: Signal<Option<FocusLeftDetail>>,
    /// 入口场景（`agent:` / `call:` / `reflex:`），标题行两个场景快捷按钮据此显示
    /// 「进入」还是「退出」
    entry_scene: EntryScene,
    /// 场景快捷入口：组件只上报动作，导航与后端状态位由页面壳处理
    on_scene_mode: EventHandler<SceneModeAction>,
    /// 被动退出自愈：轮询发现「进过 reflex 又退回常规」时上报一次，
    /// 由页面壳清掉 URL 的 `reflex:` 场景后缀（P0-1 / F1）
    on_scene_stale: EventHandler<()>,
) -> Element {
    let SceneSnapshots {
        runtime: focus_runtime,
        task: focus_task,
        profile: focus_profile,
        project: focus_project,
    } = scene;
    // ⚠️ 页内双向模式切换（`on_toggle_mode` + `switching_mode` + `reflex_launch`）已
    // 整条删除（2026-12-12 裁定 3）：**场景靠入口定，页内不再跨场景切**。
    // 现在的标题行快捷入口（[`SceneModeAction`]）不是那次删除的回潮：它们**不写本地
    // 模式状态**，只让页面壳导航到对应入口 URL（`reflex:` / `call:` / `agent:`），
    // 场景仍然只有 URL 一个真相源；按钮态也由 `entry_scene` 反推，不额外存一份。
    // 「✕」仍是退出专注页面（回上一个场景视图）的单向出口，与两个模式按钮不同层。
    let mut active_agent = use_signal(|| Option::<String>::None);
    // 轮次事件带出的上下文快照（事件源）。与 profile 轮询值分开存，
    // 由 resolve_context_usage 按「事件新鲜优先、无值/过期回落轮询」裁决展示值。
    let mut event_context = use_signal(|| Option::<ContextUsageUpdate>::None);
    // 本次专注期间逐轮累加的 token 账本；由事件中心写入，无事件时回落 profile 轮询。
    let mut event_tokens: Signal<Option<TokenUsageTotals>> = use_signal(|| None);
    // 被动退出自愈（P0-1 / F1）：`was_reflex` 记住本轮是否见过 mode=="reflex"；
    // entry_scene 是 prop，而下面的轮询 future 只在首帧创建一次 —— 直接捕获 prop
    // 会永远读第一帧，故镜像进信号（reflex: / call: 两类场景深链共用）。
    let mut was_reflex = use_signal(|| false);
    let mut entry_scene_sig = use_signal(|| entry_scene);
    use_effect(use_reactive!(|entry_scene| {
        if *entry_scene_sig.peek() != entry_scene {
            entry_scene_sig.set(entry_scene);
            // 场景换了（如清后缀后 reflex: → agent:）：上一场景的 was_reflex 不再适用
            was_reflex.set(false);
        }
    }));
    use_effect(use_reactive!(|focus_agent_id| {
        if active_agent.peek().as_ref() != focus_agent_id.as_ref() {
            active_agent.set(focus_agent_id.clone());
            // 切 Agent：清掉上一个 Agent 的事件读数，避免错代值在新 Agent 首帧闪现
            event_context.set(None);
            // token 账本由事件中心按 agent_id 换人时清零；这里清掉面板持有句柄的旧引用，
            // 避免新 Agent 首帧读到上一位的累计值。
            event_tokens.set(None);
        }
    }));
    // Agent 专注运行时轮询：5 秒一次拉「这个 Agent 此刻在处理什么」。
    // 目标切换时按需重拉任务详情（含产物）；离开专注即清空，
    // 避免预览区残留上一个 Agent 的现场。
    use_future(move || {
        let mut focus_runtime = focus_runtime;
        let mut focus_task = focus_task;
        let mut focus_profile = focus_profile;
        let mut focus_project = focus_project;
        let mut was_reflex = was_reflex;
        let entry_scene_sig = entry_scene_sig;
        async move {
            let mut last_agent = Option::<String>::None;
            let mut last_project = Option::<String>::None;
            let mut task_tick: u32 = 0;
            let mut profile_tick: u32 = 0;
            loop {
                match active_agent.peek().clone() {
                    Some(aid) => {
                        if last_agent.as_deref() != Some(aid.as_str()) {
                            last_agent = Some(aid.clone());
                            task_tick = 0;
                            profile_tick = 0;
                            if focus_runtime.peek().is_some() {
                                focus_runtime.set(None);
                            }
                            if focus_task.peek().is_some() {
                                focus_task.set(None);
                            }
                            if focus_profile.peek().is_some() {
                                focus_profile.set(None);
                            }
                            if focus_project.peek().is_some() {
                                focus_project.set(None);
                            }
                            last_project = None;
                            // 换 Agent：上一轮的 was_reflex 不属于新目标，必须复位
                            // （否则新 Agent 首次采样就可能拿旧 true 误清 URL）。
                            was_reflex.set(false);
                        }
                        if !crate::utils::page_hidden() {
                            if let Ok(rt) =
                                get_runtime_status(RuntimeStatusRequest { id: aid.clone() }).await
                            {
                                // P0-1 / F1 被动退出自愈：见过 reflex 之后又见回非 reflex
                                // 且入口仍是场景深链（reflex:/call:）→ 上报一次（was_reflex
                                // 守卫保证「从未进过专注的深链」不会误清启动窗 / 拨号前 call:）。
                                let decision = scene_stale_step(
                                    *entry_scene_sig.peek(),
                                    Some(rt.mode.as_str()),
                                    *was_reflex.peek(),
                                );
                                if decision.was_reflex != *was_reflex.peek() {
                                    was_reflex.set(decision.was_reflex);
                                }
                                if decision.fire {
                                    on_scene_stale.call(());
                                }
                                let tid = rt.task_id.clone();
                                if focus_runtime.peek().as_ref() != Some(&rt) {
                                    focus_runtime.set(Some(rt));
                                }
                                match tid {
                                    Some(tid) => {
                                        let task_changed =
                                            focus_task.peek().as_ref().is_none_or(|t| t.id != tid);
                                        if (task_changed || task_tick.is_multiple_of(6))
                                            && let Ok(task) = get_task(GetTaskRequest {
                                                id: tid,
                                                with_artifacts: Some(true),
                                                ..Default::default()
                                            })
                                            .await
                                        {
                                            focus_task.set(Some(task));
                                        }
                                    }
                                    None => {
                                        if focus_task.peek().is_some() {
                                            focus_task.set(None);
                                        }
                                    }
                                }
                                task_tick = task_tick.wrapping_add(1);
                            }

                            let pid = focus_runtime
                                .peek()
                                .as_ref()
                                .and_then(|rt| rt.project_id.clone())
                                .or_else(|| {
                                    focus_task
                                        .peek()
                                        .as_ref()
                                        .and_then(|t| t.project_id.clone())
                                });
                            if pid != last_project {
                                last_project = pid.clone();
                                match pid {
                                    Some(pid) => {
                                        if let Ok(p) = get_project(GetProjectRequest {
                                            id: pid,
                                            ..Default::default()
                                        })
                                        .await
                                        {
                                            focus_project.set(Some(p));
                                        }
                                    }
                                    None => {
                                        if focus_project.peek().is_some() {
                                            focus_project.set(None);
                                        }
                                    }
                                }
                            }

                            if profile_tick.is_multiple_of(6) {
                                let end_ms = crate::utils::now_ms();
                                let req = GetAgentRequest {
                                    id: aid.clone(),
                                    with_model_call_stats: Some(true),
                                    stats_time_start: Some(end_ms - 60 * 60_000),
                                    stats_time_end: Some(end_ms),
                                    ..Default::default()
                                };
                                if let Ok(profile) = get_agent(req).await {
                                    focus_profile.set(Some(profile));
                                }
                            }
                            profile_tick = profile_tick.wrapping_add(1);
                        }
                    }
                    None => {
                        last_agent = None;
                        last_project = None;
                        task_tick = 0;
                        profile_tick = 0;
                        if focus_runtime.peek().is_some() {
                            focus_runtime.set(None);
                        }
                        if focus_task.peek().is_some() {
                            focus_task.set(None);
                        }
                        if focus_profile.peek().is_some() {
                            focus_profile.set(None);
                        }
                        if focus_project.peek().is_some() {
                            focus_project.set(None);
                        }
                    }
                }
                let delay = {
                    let target = active_agent.peek().clone();
                    if target.is_some() && target == last_agent {
                        5_000u32
                    } else {
                        500u32
                    }
                };
                gloo_timers::future::TimeoutFuture::new(delay).await;
            }
        }
    });

    let runtime = focus_runtime.read().clone();
    let task = focus_task.read().clone();
    let project_detail = focus_project.read().clone();
    let profile = focus_profile.read();
    // 焦点 Agent 的状态徽章：现场运行时快照优先（含焦点通路真实状态），
    // 未拉到快照才回落列表项里的 i32 快照。文案/配色统一走 runtime_badge。
    let focus_badge = match (&runtime, &selected_agent) {
        (Some(rt), _) => runtime_badge_str(&rt.state),
        (None, Some(a)) => runtime_badge_i32(a.runtime_state),
        (None, None) => rsx! {},
    };
    let focus_project_name = project_detail.as_ref().map(|p| p.name.clone());
    let project_loaded = project_detail.is_some();
    let task_loaded = task.is_some();
    let trace_available = selected_agent.is_some();
    let token_summary = profile
        .as_ref()
        .and_then(|p| p.model_call_stats.as_ref())
        .and_then(|m| m.token_summary.as_ref());
    let polled_tokens = token_summary.map(|t| {
        (
            t.total_tokens_input,
            t.total_tokens_output,
            t.total_cached_tokens,
            t.total_reasoning_tokens,
        )
    });
    // 本次专注累计优先；只有从未收到轮次事件时才回落后端 60min 窗口值。
    let (tokens_input, tokens_output, tokens_cached, tokens_reasoning) =
        resolve_token_usage(event_tokens(), polled_tokens).unwrap_or((0, 0, 0, 0));
    let tokens_from_events = event_tokens().is_some();
    // 事件账本 = 本次专注口径；轮询快照 = 近 60 分钟口径，悬浮提示区分来源。
    let token_window = if tokens_from_events {
        "本次专注"
    } else {
        "近 60 分钟"
    };
    // 事件值新鲜时优先，否则回落 profile 轮询值（首屏无事件 / 断线过期兜底）
    let polled_context = profile.as_ref().and_then(|p| {
        p.context_length
            .map(|len| (len, p.context_length_threshold))
    });
    let context_usage = resolve_context_usage(event_context(), polled_context, now_ms());
    // 标题行两个场景快捷入口的展示状态（纯函数，真值表见 [`scene_mode_button`]）。
    // 入口可能是 reflex: 深链但运行时已退出专注（如 Agent 自行 exit_reflex / 其它入口
    // 退出后轮询回流）：按运行时真实 mode 校正，不能继续显示「退出」。
    let button_scene =
        resolve_scene_for_buttons(entry_scene, runtime.as_ref().map(|rt| rt.mode.as_str()));
    let focus_button = scene_mode_button(button_scene, SceneModeKind::Focus);
    let call_button = scene_mode_button(button_scene, SceneModeKind::Call);

    rsx! {
        div { class: "pointer-events-auto flex-1 min-w-[300px] min-h-0 h-full hud-glass rounded-xl border border-base-content/10 flex flex-col overflow-hidden",
            div { class: "p-3 border-b border-base-content/10 space-y-1.5",
                div { class: "flex items-center gap-2 min-w-0",
                    if let Some(a) = &selected_agent {
                        span { class: "min-w-0 truncate text-sm font-semibold", "{a.name}" }
                        div { class: "flex-shrink-0", { focus_badge } }
                        for role in a.roles.iter().take(4) {
                            span { class: "flex-shrink-0 {tag_chip()}", "{role}" }
                        }
                    } else {
                        span { class: "text-sm font-semibold", "预览" }
                    }
                    if let Some(label) = scene_mode_badge(
                        entry_scene,
                        runtime.as_ref().map(|r| r.mode.as_str()),
                    ) {
                        span { class: "badge hud-badge badge-info flex-shrink-0", "{label}" }
                    }
                    // 场景快捷入口（复用个人名片上的两个图标 ⚡ / ☎）：
                    // 未进入模式 → 进入对应模式；已进入 → 该模式按钮退化为「退出」，
                    // 另一个禁用（必须先退出当前模式，才能进入下一个）。
                    // 组件只上报动作，导航与专注状态位在页面壳，见 [`SceneModeAction`]。
                    // title 挂在外层 span：禁用态按钮在部分浏览器不显示原生 tooltip，
                    // 而「为什么点不了」正是最需要说明的那一句。
                    div { class: "ml-auto flex flex-shrink-0 items-center gap-1",
                        span {
                            class: "flex flex-shrink-0",
                            title: "{focus_button.title}",
                            button {
                                class: if focus_button.active {
                                    "btn hud-btn btn-warning btn-xs"
                                } else {
                                    "btn hud-btn btn-ghost btn-xs"
                                },
                                disabled: focus_button.disabled,
                                onclick: move |_| {
                                    on_scene_mode
                                        .call(if focus_button.active {
                                            SceneModeAction::ExitFocus
                                        } else {
                                            SceneModeAction::EnterFocus
                                        })
                                },
                                {scene_mode_icon(SceneModeKind::Focus)}
                                if focus_button.active {
                                    span { class: "ml-1", "退出" }
                                }
                            }
                        }
                        span {
                            class: "flex flex-shrink-0",
                            title: "{call_button.title}",
                            button {
                                class: if call_button.active {
                                    "btn hud-btn btn-warning btn-xs"
                                } else {
                                    "btn hud-btn btn-ghost btn-xs"
                                },
                                disabled: call_button.disabled,
                                onclick: move |_| {
                                    on_scene_mode
                                        .call(if call_button.active {
                                            SceneModeAction::ExitCall
                                        } else {
                                            SceneModeAction::EnterCall
                                        })
                                },
                                {scene_mode_icon(SceneModeKind::Call)}
                                if call_button.active {
                                    span { class: "ml-1", "退出" }
                                }
                            }
                        }
                        // 退出专注页（回上一个场景视图）。与上面两个「退出某模式」不同层：
                        // 文案写「页」以免与场景退出混淆。
                        button {
                            class: "btn hud-btn btn-ghost btn-xs flex-shrink-0",
                            title: "退出专注页",
                            onclick: move |_| on_exit_focus.call(()),
                            "✕"
                        }
                    }
                }
                if let Some(desc) = selected_agent.as_ref().and_then(|a| a.description.as_deref()) {
                    p { class: "text-xs text-base-content/60 leading-relaxed line-clamp-2", "{desc}" }
                }
                div { class: "flex flex-wrap gap-1",
                    button {
                        class: "rounded border border-base-content/15 px-2 py-1 text-[10px] text-base-content/55 transition-colors hover:border-primary/40 hover:text-primary disabled:cursor-not-allowed disabled:opacity-35",
                        disabled: !task_loaded,
                        onclick: move |_| left_detail.set(Some(FocusLeftDetail::Task)),
                        "任务详情"
                    }
                    button {
                        class: "rounded border border-base-content/15 px-2 py-1 text-[10px] text-base-content/55 transition-colors hover:border-primary/40 hover:text-primary disabled:cursor-not-allowed disabled:opacity-35",
                        disabled: !project_loaded,
                        onclick: move |_| left_detail.set(Some(FocusLeftDetail::Project)),
                        "项目详情"
                    }
                    button {
                        class: "rounded border border-base-content/15 px-2 py-1 text-[10px] text-base-content/55 transition-colors hover:border-primary/40 hover:text-primary disabled:cursor-not-allowed disabled:opacity-35",
                        disabled: !trace_available,
                        onclick: move |_| left_detail.set(Some(FocusLeftDetail::LiveTrace)),
                        "完整轨迹"
                    }
                }
            }
            div { class: "flex-none max-h-[48%] min-h-0 overflow-y-auto p-3 space-y-3",
                div { class: "text-xs font-medium text-base-content/60", "任务上下文" }
                if let Some(t) = &task {
                    div { class: "hud-glass rounded-lg p-3 space-y-2",
                        div { class: "flex items-start gap-2",
                            span { class: "text-sm font-medium flex-1 min-w-0 break-words", "{t.title}" }
                            span { class: "flex-shrink-0 {task_status_badge(t.status)}",
                                "{task_status_text(t.status)}"
                            }
                        }
                        div { class: "flex items-center gap-2",
                            HudProgress {
                                value: t.progress,
                                tone: Some(progress_tone(t.progress).to_string()),
                                show_value: Some(true),
                            }
                        }
                    }
                } else if runtime.as_ref().is_none_or(|rt| rt.task_id.is_some()) {
                    div { class: "hud-glass rounded-lg p-3 text-sm text-base-content/50",
                        "任务详情加载中…"
                    }
                } else {
                    div { class: "hud-glass rounded-lg p-3",
                        div { class: "text-sm text-base-content/50", "当前没有关联任务" }
                    }
                }
            }
            div { class: "flex-1 min-h-0 overflow-y-auto p-3 space-y-3 border-t border-base-content/10",
                div { class: "flex items-start justify-between gap-2 min-w-0",
                    span { class: "flex-shrink-0 pt-0.5 text-xs font-medium text-base-content/60", "实时事件中心" }
                    div { class: "flex min-w-0 flex-wrap items-center justify-end gap-1 font-mono text-[10px] text-base-content/50",
                        if tokens_input > 0 || tokens_output > 0 {
                            span {
                                class: "rounded bg-base-200/60 px-1 py-0.5",
                                title: "{token_window}输入 Token",
                                "入 {format_compact_count(tokens_input)}"
                            }
                            span {
                                class: "rounded bg-base-200/60 px-1 py-0.5",
                                title: "{token_window}输出 Token",
                                "出 {format_compact_count(tokens_output)}"
                            }
                            if tokens_cached > 0 {
                                span {
                                    class: "rounded bg-base-200/60 px-1 py-0.5",
                                    title: "缓存命中 Token（输入的子集）",
                                    "缓 {format_compact_count(tokens_cached)}"
                                }
                            }
                            if tokens_reasoning > 0 {
                                span {
                                    class: "rounded bg-base-200/60 px-1 py-0.5",
                                    title: "思考 Token（输出的子集）",
                                    "思 {format_compact_count(tokens_reasoning)}"
                                }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-1.5 text-[10px] text-base-content/45 flex-wrap",
                    if let Some((len, threshold)) = context_usage {
                        div { class: "flex items-center gap-1",
                            if let Some(max) = threshold
                                && max > 0
                            {
                                RingProgress {
                                    value: len,
                                    max,
                                    title: Some(format!(
                                        "上下文 {} / 压缩阈值 {} tokens",
                                        format_compact_count(len),
                                        format_compact_count(max),
                                    )),
                                    size: Some(18),
                                }
                            }
                            span { "上下文 {format_compact_count(len)}" }
                            if let Some(max) = threshold
                                && max > 0
                            {
                                span { " / {format_compact_count(max)}" }
                            }
                        }
                    } else {
                        span { "上下文 —" }
                    }
                    if let Some(name) = focus_project_name.clone() {
                        span { class: "min-w-0 truncate", "· 项目 {name}" }
                    }
                    if let Some(think) = runtime.as_ref().and_then(|rt| rt.think_runtime.as_ref()) {
                        span {
                            "· {scene_label(&think.scene)} · 第 {think.round}/{think.max_rounds} 轮 · 工具 {think.tool_call_count} 次"
                        }
                    }
                    // 旁路视角：注意力之外还有通路在并行运行/收尾时，给一个不抢主位的提示
                    for lane in runtime.as_ref().map(side_lanes_of).unwrap_or_default() {
                        span { class: "text-base-content/50",
                            "· 旁路 {lane_label(&lane.lane)} · {runtime_state_label(&lane.state)}"
                        }
                    }
                }
                if let Some(agent_id) = selected_agent.as_ref().map(|a| a.id.clone()) {
                    AgentLiveCenter {
                        agent_id,
                        on_open_detail: Some(Callback::new(move |detail: LiveDetail| {
                            left_detail.set(Some(match detail {
                                LiveDetail::Text(t) => FocusLeftDetail::LiveText(t),
                                LiveDetail::Trace => FocusLeftDetail::LiveTrace,
                            }));
                        })),
                        context_usage_sink: Some(event_context),
                        token_usage_sink: Some(event_tokens),
                    }
                } else {
                    div { class: "hud-glass rounded-lg p-3 text-xs text-base-content/50",
                        "选择 Agent 后展示其实时事件流"
                    }
                }
            }
        }
    }
}

/// 底部横幅
///
/// `on_load_older` 由页面壳提供（上拉加载更早历史），本层不碰分页细节。
#[allow(clippy::too_many_arguments)]
pub fn bottom_dock(
    chat_title: String,
    selected_agent: Option<AgentListItem>,
    show_receiver: bool,
    focus: bool,
    // 入口场景（`agent:` / `call:` / `reflex:`）：场景快捷按钮据此显示「进入」/「退出」
    entry_scene: EntryScene,
    // 场景快捷入口动作：本函数只上报，导航与专注状态位由页面壳执行
    on_scene_mode: EventHandler<SceneModeAction>,
    on_exit_focus: EventHandler<()>,
    // 被动退出自愈：轮询发现「进过 reflex 又退回常规」时上报一次（页面壳清 URL）
    on_scene_stale: EventHandler<()>,
    chat_messages: Signal<Vec<MessageListItem>>,
    chat_focused: Signal<bool>,
    chat_is_typing: Signal<bool>,
    chat_input: Signal<String>,
    chat_project_id: Signal<Option<String>>,
    attachments: AttachmentComposer,
    mention: MentionState,
    auto_mention: Signal<Option<String>>,
    send_trigger: Signal<bool>,
    // 正在回复的目标消息（1V1 回复引用条 + 发送 reply_to_id 共用）
    mut reply_target: Signal<Option<MessageListItem>>,
    on_load_older: EventHandler<()>,
    // 当前专注的 Agent；Some 时浮层自己开启运行时轮询（无值 = 不在专注态）
    focus_agent_id: Option<String>,
    // **组件层语义：输入区画什么**。
    //
    // 刻意不叫 `call_panel` / `voice_composer`：本函数是通用横幅组件，它不该
    // 知道「通话」这个业务概念，只需要知道「这次输入区要画点别的」。
    // `Some` = 用调用方注入的替代内容（通话面板）取代 `ChatInputArea`；
    // `None` = 画正常文字输入框。把场景概念塞进通用组件，等于给这个 hub
    // 再长出一根业务触角。
    //
    // 只替换输入区、**保留 `ChatMessageList`**：整块不渲染会让通话页看不见
    // 转写，等于把耳朵堵上做通话。这正是当年 `hide_composer` 布尔量升级成
    // slot 的原因——通话面板要占的**就是**输入区那块位置，不是浮在别处。
    call_composer: Option<Element>,
    // P0-6 锚点三态发送闸门：`Some(reason)` = 禁发（发送按钮置灰 + placeholder 显示原因）。
    // 只在 TaskDetail 锚点未就绪 / 游离任务无 Agent 负责人时给出；其余视图恒 None。
    chat_blocked_reason: Option<&'static str>,
    // P0-6 Failed 重试入口：`Some` 时在输入区上方画「重试」条（重发 query_tasks）。
    on_retry_anchor: Option<EventHandler<()>>,
) -> Element {
    let focused = *chat_focused.read() || focus;
    let mut chat_focused = chat_focused;
    let mut auto_mention = auto_mention;
    let mut send_trigger = send_trigger;
    let directory = use_directory();
    // 输入区回复引用条：正在回复谁 + 摘要（与对话页同口径，读 reply_target 订阅其变化）
    let reply_preview = reply_target().map(|rt| {
        let content: String = rt.content.chars().take(60).collect();
        (directory.read().sender_name(&rt), content)
    });
    // EventHandler 是 Copy：取消回调只清 reply_target，不碰输入文本
    let cancel_reply = EventHandler::new(move |_: MouseEvent| reply_target.set(None));
    // 现场快照句柄只在此创建、不 read；真正的读写都在独立子组件里。
    let scene = SceneSnapshots {
        runtime: use_signal(|| Option::<RuntimeStatusResponse>::None),
        task: use_signal(|| Option::<GetTaskResponse>::None),
        profile: use_signal(|| Option::<GetAgentResponse>::None),
        project: use_signal(|| Option::<GetProjectResponse>::None),
    };

    // 交互态：话题根 / 左侧详情槽。两者只由用户点击驱动，
    // 不与现场轮询共用渲染作用域。
    let mut thread_root = use_signal(|| Option::<String>::None);
    let mut left_detail = use_signal(|| Option::<FocusLeftDetail>::None);
    use_effect(use_reactive!(|focus_agent_id| {
        let _ = focus_agent_id;
        thread_root.set(None);
        left_detail.set(None);
    }));

    // 类型 Tab 随上下文变化（项目会话时不再允许 @ 项目本身）
    let mention_tab_list = mention_tabs(&mention_kinds_for(chat_project_id().as_deref()));

    rsx! {
        // 聚焦模式：整块铺满场景，左侧聊天 / 右侧预览；普通模式保持底部横幅
        div { class: if focus {
            "absolute inset-0 z-30 p-4 flex items-stretch gap-4 bg-base-100/95 backdrop-blur-sm pointer-events-auto"
        } else {
            "absolute bottom-3 left-3 right-3 z-10 flex items-end gap-3 pointer-events-none"
        },

            // ---- 左下角：当前对话上下文 / 选中 Agent 信息卡（聚焦模式由右侧预览承担） ----
            if !focus {
            div { class: "pointer-events-auto w-64 flex-shrink-0 hud-glass rounded-xl p-3",
                if let Some(a) = &selected_agent {
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "w-8 h-8 rounded-full bg-primary/15 border border-primary/40 flex items-center justify-center text-xs font-semibold text-primary flex-shrink-0",
                            "{avatar_initials(&a.name)}"
                        }
                        span { class: "text-sm font-medium truncate", "{a.name}" }
                        div { class: "ml-auto flex-shrink-0",
                            { runtime_badge_i32(a.runtime_state) }
                        }
                    }
                    if !a.roles.is_empty() {
                        div { class: "flex flex-wrap gap-1 mt-1.5",
                            for role in a.roles.iter().take(3) {
                                span { class: "{tag_chip()}", "{role}" }
                            }
                        }
                    }
                    if let Some(desc) = &a.description {
                        p { class: "text-xs text-base-content/60 mt-1.5 line-clamp-2 leading-relaxed",
                            "{desc}"
                        }
                    }
                } else {
                    div { class: "text-sm font-medium", "{chat_title}" }
                    div { class: "text-xs text-base-content/50 mt-1",
                        "点击图中席位，切换与该 Agent 的对话"
                    }
                }
            }
            }

            // ---- 中间：对话框；聚焦与否仅消息区展开高度不同，其余两态完全一致 ----
            // ⚠️ 这里刻意不加 `overflow-hidden`：@ 提及浮层（`.mention-menu` 用
            // `bottom: 100%` 悬在输入行上方）属于「溢出父容器」的定位元素，
            // 一旦父级裁剪就会被整块切掉，菜单永远看不见。圆角改为交给消息区
            // 自身 `rounded-t-xl` 裁剪（滚动条也随之内收）。
            div {
                id: "workspace-chat-dialog",
                class: if focus {
                    // 黄金比例：左 1.618 / 右 1（约 61.8% : 38.2%）
                    "pointer-events-auto relative flex-[1.618] min-w-0 h-full min-h-0 hud-glass rounded-xl border border-base-content/10 flex flex-col"
                } else {
                    "pointer-events-auto relative flex-1 min-w-0 hud-glass rounded-xl border border-base-content/10 flex flex-col"
                },
                onclick: move |_| {
                    // 拖选文字松手即 click：此时仍有非折叠选区，抢焦点会把它折叠
                    //（= 用户看到的「松开鼠标选中被清空」），也不翻 focused 重建消息 DOM
                    if !should_focus_input(crate::utils::has_active_text_selection()) {
                        return;
                    }
                    // Signal::set 不做相等去重：只在未聚焦时才写，
                    // 否则每次点击都把 bottom_dock 整块重渲染（ChatMessageList 的
                    // focused 翻转会把「最后 3 条 ↔ 全量」重建 DOM，同样清掉选区）
                    if !*chat_focused.peek() {
                        chat_focused.set(true);
                    }
                    // 点击对话框任意位置即聚焦输入框
                    if let Some(window) = web_sys::window()
                        && let Some(doc) = window.document()
                        && let Some(el) = doc.get_element_by_id(WORKSPACE_CHAT_INPUT_ID) {
                        let _ = el.dyn_into::<web_sys::HtmlElement>().map(|h| h.focus());
                    }
                },
                // 消息区：主列表常驻；话题是基础视图层；详情是单层浮层。
                // 详情/话题都不卸载主列表，返回时滚动位置与长消息展开状态保留。
                div { class: if focus { "relative flex-1 min-h-0" } else { "relative" },
                    ChatMessageList {
                        focus,
                        focused,
                        chat_messages,
                        chat_is_typing,
                        runtime: scene.runtime,
                        show_receiver,
                        target_agent_id: focus_agent_id.clone(),
                        on_load_older,
                        thread_root,
                        left_detail,
                        reply_target,
                    }

                    FocusThreadOverlay { focus, chat_messages, thread_root }
                    if focus {
                        FocusDetailOverlay { scene, selected_agent: selected_agent.clone(), left_detail }
                    }
                }
                // 输入区二选一：通话场景画注入的面板（占住输入区位置），
                // 其余场景画文字输入框。二者互斥、同一位置，故设计上统一。
                if let Some(panel) = call_composer {
                    {panel}
                } else {
                if let Some(retry) = on_retry_anchor {
                    div { class: "px-3 py-1.5 flex items-center justify-between gap-2 text-xs text-warning bg-warning/10 border-t border-warning/30",
                        span { "任务上下文加载失败，无法发送" }
                        button {
                            class: "btn btn-xs btn-warning",
                            onclick: move |_| retry.call(()),
                            "重试"
                        }
                    }
                }
                ChatInputArea {
                    input_text: chat_input,
                    pending_attachments: attachments.pending,
                    drag_hover: attachments.drag_hover,
                    uploading: attachments.uploading,
                    on_files: attachments.on_files,
                    on_send: Callback::new(move |_| send_trigger.set(true)),
                    messages: chat_messages,
                    mention,
                    tabs: mention_tab_list,
                    input_id: WORKSPACE_CHAT_INPUT_ID,
                    file_input_id: "workspace-chat-file-input",
                    compact: true,
                    agent_state: None,
                    reply_preview,
                    on_cancel_reply: Some(cancel_reply),
                    on_remove_mention: Some(EventHandler::new(move |_key: String| {
                        // 用户手动摘除后，不再视为「自动写入的内容」，
                        // 否则切任务时会被当成可覆盖的旧锚定
                        auto_mention.set(None);
                    })),
                    focus_selector: Some("#workspace-chat-dialog"),
                    on_focus: Some(EventHandler::new(move |_| {
                        if !*chat_focused.peek() {
                            chat_focused.set(true);
                        }
                    })),
                    on_blur: Some(EventHandler::new(move |_| {
                        if *chat_focused.peek() {
                            chat_focused.set(false);
                        }
                    })),
                    blocked_reason: chat_blocked_reason,
                }
                }
            }

            // ---- 聚焦模式右侧：独立订阅的现场面板（含实时事件中心） ----
            if focus {
                FocusScenePanel {
                    scene,
                    focus_agent_id: focus_agent_id.clone(),
                    selected_agent: selected_agent.clone(),
                    on_exit_focus,
                    left_detail,
                    entry_scene,
                    on_scene_mode,
                    on_scene_stale,
                }
            }

            // ---- 右下角：隐形占位（问题 7）----
            // 与左段同宽（w-64 flex-shrink-0），把聊天框顶回下部中间，
            // 三段 flex 分布与 18fa2aa3 之前一致；不带 pointer-events-auto、
            // 无内容无按钮，不截获右下视口浮层点击（不回归问题 6 病灶），
            // 刷新按钮保持退役。
            if !focus {
                div { class: "w-64 flex-shrink-0" }
            }
        }
    }
}

#[cfg(test)]
mod problem7_placeholder_tests {
    /// 问题 7 守卫：底部栏右段隐形占位锚点必须在场。
    /// 生产区切分（split("#[cfg(test)]")）防自匹配：include_str! 全文含测试区，
    /// 测试体内字面量若计入会令锚点计数虚高；切分后仅对生产区断言。
    #[test]
    fn bottom_bar_hidden_placeholder_anchor_present() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        // 占位 div 唯一（与左段信息卡/右侧面板 w-64 区分：占位无其他类无内容）
        assert_eq!(
            src.matches("div { class: \"w-64 flex-shrink-0\" }").count(),
            1
        );
        // 占位注释锚点在场（问题 7 落点标记）
        assert_eq!(
            src.matches("// ---- 右下角：隐形占位（问题 7）----")
                .count(),
            1
        );
        // 硬约束 b：右下不得出现 pointer-events 截获层——占位区不得携带 pointer-events-auto
        assert!(!src.contains("w-64 flex-shrink-0 pointer-events-auto"));
    }

    /// 三块独立订阅守卫：页面壳 `bottom_dock` 只创建现场句柄、不读现场信号；
    /// 消息链不再按现场「正在处理消息 id」定位。防止后续改动把轮询写回页面壳，
    /// 再次造成专注态消息区周期性重建、滚动位置归零。
    #[test]
    fn bottom_dock_does_not_read_scene_snapshots() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let shell_start = src
            .find("pub fn bottom_dock(")
            .expect("bottom_dock must exist");
        let shell = &src[shell_start..];
        for field in ["runtime", "task", "profile", "project"] {
            let needle = format!("scene.{field}.read()");
            assert!(
                !shell.contains(&needle),
                "bottom_dock must not read scene.{field}; move it into FocusScenePanel/FocusDetailOverlay"
            );
        }
        assert!(
            !src.contains("current_message_id"),
            "message chain must not be anchored to live runtime's current message id"
        );
        // 输入区与对话页共用 components::chat::ChatInputArea，页面壳只传调度参数
        assert!(
            shell.contains("ChatInputArea {"),
            "bottom_dock must dispatch the shared ChatInputArea"
        );
        for inline in [
            "textarea {",
            "MentionPicker {",
            "clipboard_files_from_paste",
        ] {
            assert!(
                !shell.contains(inline),
                "bottom_dock must not inline input UI ({inline}); use the shared ChatInputArea"
            );
        }
    }

    /// AC5①④ 守卫（2026-12-14 升级为 slot 形态）：输入区必须**二选一**。
    ///
    /// # 为什么按切片断言，不测参数字面量
    ///
    /// 测「签名里有 `call_composer: Option<Element>`」只能证明参数存在 ——
    /// 参数存在而 **没有真正拿它替换输入区**时，通话面板会画在别处（旧版
    /// 就浮在右上 z-40），而断言全绿。所以这里锁三件事：
    /// ① `if let Some(panel) = call_composer` 二选一分支在场；
    /// ② `{panel}` 与 `ChatInputArea {` 分处两个分支（互斥、同一位置）；
    /// ③ `ChatMessageList` 不受这个分支门控——转写必须常驻（口径①）。
    #[test]
    fn composer_slot_replaces_input_area_and_keeps_transcript() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let shell_start = src
            .find("pub fn bottom_dock(")
            .expect("bottom_dock must exist");
        let shell = &src[shell_start..];

        let gate = shell
            .find("if let Some(panel) = call_composer {")
            .expect("输入区必须是 call_composer slot 二选一，面板占住输入区位置");

        // 从分支起点取一块：覆盖 Some 分支 + else 分支里 ChatInputArea 的 props。
        // 用 `get(..)` 字符安全切片：中文注释里按字节硬切会切在字符中间 panic。
        let slice = shell
            .get(gate..(gate + 2_200).min(shell.len()))
            .unwrap_or(shell);
        assert!(
            slice.contains("{panel}"),
            "Some 分支必须渲染注入的通话面板（占输入区），不是空分支"
        );
        assert!(
            slice.contains("} else {") && slice.contains("ChatInputArea {"),
            "ChatInputArea 必须在 else 分支——与通话面板互斥、同一位置"
        );

        // 反向：分支不得包住消息列表 —— 替换输入区，保留转写（口径①）
        let before_gate = &shell[..gate];
        assert!(
            before_gate.contains("ChatMessageList {"),
            "ChatMessageList 必须始终渲染（保留转写），不得被输入区二选一门控"
        );
    }

    /// 滚底守卫：跟随逻辑必须在 ChatMessageList 内部用 use_effect（DOM 提交后执行），
    /// 且必须保留 at_bottom 门槛。页面壳（mod.rs）不得再用固定 16ms 延时滚底——
    /// 抽成独立组件后这条路径拿不到提交完成的 DOM，专注态会停在顶部/中途。
    #[test]
    fn scroll_follow_lives_in_message_list_with_bottom_guard() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let list_start = src
            .find("fn ChatMessageList(")
            .expect("ChatMessageList must exist");
        let list_end = src[list_start..]
            .find("/// 话题浮层")
            .expect("ChatMessageList end marker must exist")
            + list_start;
        let list = &src[list_start..list_end];
        assert!(
            list.contains("use_effect"),
            "ChatMessageList must own the scroll-follow effect"
        );
        assert!(
            list.contains("if !at_bottom()"),
            "scroll follow must respect at_bottom, else loading older history gets yanked down"
        );
        assert!(
            list.contains("scroll_to_latest()"),
            "scroll follow must actually scroll"
        );
        // 依赖末条 id 而非消息数：切会话满页同数量时也能滚底
        assert!(
            list.contains(".last().map(|m| m.message_id.clone())"),
            "scroll-follow effect must depend on tail message id"
        );
    }
}

#[cfg(test)]
mod context_usage_fallback_tests {
    use super::{CONTEXT_EVENT_TTL_MS, ContextUsageUpdate, resolve_context_usage};

    fn event(len: u64, threshold: u64, at_ms: i64) -> ContextUsageUpdate {
        ContextUsageUpdate {
            context_length: len,
            context_length_threshold: threshold,
            at_ms,
        }
    }

    #[test]
    fn fresh_event_wins_over_stale_poll() {
        // 事件刚到：即使用轮询值更新，也不能盖掉事件读数（30s 轮询天然滞后）
        let got = resolve_context_usage(
            Some(event(90_000, 180_000, 1_000)),
            Some((70_000, Some(140_000))),
            5_000,
        );
        assert_eq!(got, Some((90_000, Some(180_000))));
    }

    #[test]
    fn no_event_falls_back_to_poll() {
        // 首屏 SSE 还没来事件：直接用 Agent 接口轮询值，不留空白
        let got = resolve_context_usage(None, Some((70_000, Some(140_000))), 5_000);
        assert_eq!(got, Some((70_000, Some(140_000))));
    }

    #[test]
    fn expired_event_falls_back_to_poll() {
        // 断线 / Agent 转 Idle 后旧事件过期：回落轮询，避免冻住旧读数
        let got = resolve_context_usage(
            Some(event(90_000, 180_000, 1_000)),
            Some((70_000, Some(140_000))),
            1_000 + CONTEXT_EVENT_TTL_MS,
        );
        assert_eq!(got, Some((70_000, Some(140_000))));
    }

    #[test]
    fn zero_threshold_in_event_borrows_poll_threshold() {
        // 事件里的阈值=0（未配置/老事件）：长度用事件，分母回落轮询
        let got = resolve_context_usage(
            Some(event(90_000, 0, 1_000)),
            Some((70_000, Some(140_000))),
            5_000,
        );
        assert_eq!(got, Some((90_000, Some(140_000))));
    }

    #[test]
    fn no_event_no_poll_is_empty() {
        assert_eq!(resolve_context_usage(None, None, 5_000), None);
    }
}

#[cfg(test)]
mod token_usage_source_tests {
    use super::{TokenUsageTotals, resolve_token_usage};

    fn totals(input: u64, output: u64, cached: u64, reasoning: u64) -> TokenUsageTotals {
        TokenUsageTotals {
            input,
            output,
            cached,
            reasoning,
        }
    }

    #[test]
    fn event_ledger_wins_and_keeps_growing_without_ttl() {
        // 事件账本 = 本次专注累计；没有新轮次就该停住，不能回落到 60min 窗口让数字倒退
        let got = resolve_token_usage(
            Some(totals(2_500, 500, 2_000, 120)),
            Some((99_999, 9_999, 0, 0)),
        );
        assert_eq!(got, Some((2_500, 500, 2_000, 120)));
    }

    #[test]
    fn no_event_falls_back_to_polled_window() {
        // 首屏还没收到事件：回落后端 60min 快照，不留空白
        let got = resolve_token_usage(None, Some((70_000, 1_200, 60_000, 300)));
        assert_eq!(got, Some((70_000, 1_200, 60_000, 300)));
    }

    #[test]
    fn no_event_no_poll_is_empty() {
        assert_eq!(resolve_token_usage(None, None), None);
    }
}

#[cfg(test)]
mod scene_mode_button_tests {
    use super::{
        EntryScene, SceneModeKind, resolve_scene_for_buttons, scene_mode_badge, scene_mode_button,
    };

    /// 真值表守卫：未进入 → 两个入口都可点；已进入 → 该模式退化为「退出」，
    /// 另一模式禁用（AMan 口径：必须先退出当前模式，才能进入下一个）。
    #[test]
    fn mode_buttons_follow_entry_scene_truth_table() {
        // ① 消息场景（1V1 页）：两个入口都可点，且都不是「退出」态
        for mode in [SceneModeKind::Focus, SceneModeKind::Call] {
            let b = scene_mode_button(EntryScene::Message, mode);
            assert!(!b.active && !b.disabled, "消息场景下两个入口都应可点");
            assert!(b.title.starts_with("进入"), "未进入时文案应是「进入…」");
        }

        // ② 专注中：专注按钮退化为退出，通话按钮禁用
        let focus = scene_mode_button(EntryScene::Focus, SceneModeKind::Focus);
        assert!(focus.active && !focus.disabled);
        assert!(focus.title.starts_with("退出"), "已进入专注应显示「退出…」");
        let call = scene_mode_button(EntryScene::Focus, SceneModeKind::Call);
        assert!(!call.active && call.disabled, "专注中必须禁用通话入口");
        assert!(call.title.contains("先退出专注"));

        // ③ 通话中：镜像
        let call = scene_mode_button(EntryScene::Call, SceneModeKind::Call);
        assert!(call.active && !call.disabled);
        assert!(call.title.starts_with("退出"), "已进入通话应显示「退出…」");
        let focus = scene_mode_button(EntryScene::Call, SceneModeKind::Focus);
        assert!(!focus.active && focus.disabled, "通话中必须禁用专注入口");
        assert!(focus.title.contains("先退出通话"));
    }

    /// 源码守卫：两个快捷入口长在 1V1 页**标题行**，复用个人名片的图标语义，
    /// 且只上报 [`super::SceneModeAction`] —— 面板自己不投递模式切换（不存本地模式态）。
    #[test]
    fn scene_mode_entries_live_in_title_row_and_only_report_actions() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let panel_start = src
            .find("fn FocusScenePanel(")
            .expect("FocusScenePanel must exist");
        let panel_end = src
            .find("pub fn bottom_dock(")
            .expect("bottom_dock must exist");
        let panel = &src[panel_start..panel_end];

        // ① 按钮态由入口场景反推（不另存一份模式信号），并按运行时真实 mode 校正：
        //    入口仍是 reflex: 但 Agent 已退出专注时不能再显示「退出」
        assert!(
            panel.contains("resolve_scene_for_buttons(entry_scene, runtime"),
            "专注按钮态必须由 entry_scene + 运行时 mode 校正"
        );
        assert!(
            panel.contains("scene_mode_button(button_scene, SceneModeKind::Focus)"),
            "专注按钮态必须由校正后的场景派生"
        );
        assert!(
            panel.contains("scene_mode_button(button_scene, SceneModeKind::Call)"),
            "通话按钮态必须由校正后的场景派生"
        );

        // ② 四种动作齐全：未进入 → 进入，已进入 → 退出
        for action in [
            "SceneModeAction::EnterFocus",
            "SceneModeAction::ExitFocus",
            "SceneModeAction::EnterCall",
            "SceneModeAction::ExitCall",
        ] {
            assert!(panel.contains(action), "标题行快捷入口缺少 {action}");
        }

        // ③ 图标与个人名片同源：闪电（专注）/ 听筒（通话）
        assert!(
            panel.contains("scene_mode_icon(SceneModeKind::Focus)")
                && panel.contains("scene_mode_icon(SceneModeKind::Call)"),
            "两个入口必须复用 scene_mode_icon 的闪电 / 听筒图标"
        );

        // ④ 面板不自己去改运行模式（曾经的双向 toggle 不允许以另一种形式回潮）
        assert!(
            !panel.contains("reflex_launch.set("),
            "面板不得自行投递专注启动弹窗：场景只由入口 URL 决定"
        );

        // ⑤ 退出专注页的「✕」与两个模式按钮不同层，文案需带「页」
        assert!(
            panel.contains("title: \"退出专注页\""),
            "✕ 是退出专注页，不是退出模式；文案必须区分"
        );
    }

    /// 停止思考入口：对齐对话页，落在消息区置底状态气泡里，不再挂右侧面板标题行。
    #[test]
    fn stop_thinking_lives_in_message_status_bubble_not_panel_header() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let panel_start = src
            .find("fn FocusScenePanel(")
            .expect("FocusScenePanel must exist");
        let panel = &src[panel_start..];
        assert!(
            !panel.contains("CancelThinkingButton"),
            "右侧面板标题行不再承载停止思考入口（移入消息区状态气泡）"
        );

        let msg_start = src
            .find("fn ChatMessageList(")
            .expect("ChatMessageList must exist");
        let msg_end = panel_start;
        let msg_list = &src[msg_start..msg_end];
        assert!(
            msg_list.contains("WorkspaceAgentStatusBubble"),
            "消息区必须渲染置底状态气泡"
        );

        let bubble_start = src
            .find("fn WorkspaceAgentStatusBubble(")
            .expect("WorkspaceAgentStatusBubble must exist");
        let bubble = &src[bubble_start..msg_start];
        assert!(
            bubble.contains("CancelThinkingButton") && bubble.contains("state_key == \"busy\""),
            "状态气泡仅在 Busy(2) 时给出停止思考按钮"
        );
    }

    /// 退出专注后按钮态校正：入口 reflex: 但运行时已非 reflex → 按消息场景展示「进入」。
    #[test]
    fn resolve_scene_for_buttons_prefers_runtime_mode() {
        assert_eq!(
            resolve_scene_for_buttons(EntryScene::Focus, Some("reflex")),
            EntryScene::Focus
        );
        assert_eq!(
            resolve_scene_for_buttons(EntryScene::Focus, Some("standard")),
            EntryScene::Message,
            "已退出专注后不能再显示「退出」按钮"
        );
        assert_eq!(
            resolve_scene_for_buttons(EntryScene::Focus, None),
            EntryScene::Focus,
            "运行时首帧未到保持入口判定，避免闪回"
        );
        assert_eq!(
            resolve_scene_for_buttons(EntryScene::Call, Some("standard")),
            EntryScene::Call
        );
        assert_eq!(
            resolve_scene_for_buttons(EntryScene::Message, Some("reflex")),
            EntryScene::Message
        );
    }

    /// A5：标题行「模式徽标」按场景 + 运行时校正 —— 旧写法只看 `runtime.mode == "reflex"`，
    /// 退出通话（回 agent:/Message 场景）后快照还没刷新时仍挂着「专注模式」，
    /// 且通话场景（call: + reflex）会被错标成「专注模式」。
    #[test]
    fn scene_mode_badge_is_corrected_by_scene_and_runtime() {
        // 专注场景 + 运行时在 reflex（或首帧未到）→ 「专注模式」
        assert_eq!(
            scene_mode_badge(EntryScene::Focus, Some("reflex")),
            Some("专注模式")
        );
        assert_eq!(
            scene_mode_badge(EntryScene::Focus, None),
            Some("专注模式"),
            "运行时首帧未到保持入口判定，避免进入专注瞬间徽标闪掉"
        );
        // 已退出专注（Message 场景 / Focus 但运行时已 non-reflex）→ 不显示「专注模式」
        assert_eq!(
            scene_mode_badge(EntryScene::Message, Some("reflex")),
            None,
            "退出通话后 URL 已是 agent:（Message 场景）：旧 reflex 快照不得再显示专注模式"
        );
        assert_eq!(
            scene_mode_badge(EntryScene::Focus, Some("standard")),
            None,
            "运行时已退出专注：不得残留专注模式徽标"
        );
        // 通话场景：运行时在 reflex 才是「通话中」，不能叫「专注模式」
        assert_eq!(
            scene_mode_badge(EntryScene::Call, Some("reflex")),
            Some("通话中")
        );
        assert_eq!(scene_mode_badge(EntryScene::Call, Some("standard")), None);
        assert_eq!(scene_mode_badge(EntryScene::Call, None), None);
    }

    /// A5 渲染守卫：标题行徽标必须走 `scene_mode_badge(entry_scene, runtime...)`，
    /// 不许回退成只看 `runtime.mode == "reflex"` 的裸判据。
    #[test]
    fn focus_scene_panel_badge_uses_scene_mode_badge() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let panel_start = src
            .find("fn FocusScenePanel(")
            .expect("FocusScenePanel must exist");
        let panel_end = src
            .find("pub fn bottom_dock(")
            .expect("bottom_dock must exist");
        let panel = &src[panel_start..panel_end];
        assert!(
            panel.contains("scene_mode_badge("),
            "标题行徽标必须按场景 + 运行时校正（scene_mode_badge）"
        );
        assert!(
            !panel.contains(r#"runtime.as_ref().is_some_and(|r| r.mode == "reflex")"#),
            "不得回退成只看 runtime.mode 的裸判据（旧写法）"
        );
    }
}

#[cfg(test)]
mod scene_stale_step_tests {
    use super::{EntryScene, scene_stale_step};

    /// 回放一条 runtime.mode 采样序列（`None` = 首帧未到 / 请求失败），
    /// 返回 fire 发生的下标序列（按「恰好一次」断言用）。
    fn replay(entry: EntryScene, modes: &[Option<&str>]) -> Vec<usize> {
        let mut was_reflex = false;
        let mut fires = Vec::new();
        for (i, mode) in modes.iter().enumerate() {
            let d = scene_stale_step(entry, *mode, was_reflex);
            if d.fire {
                fires.push(i);
            }
            was_reflex = d.was_reflex;
        }
        fires
    }

    /// P0-1 / F1 主链：见过 reflex 之后再回到非 reflex（被动退出）→ 恰好 fire 一次。
    #[test]
    fn seen_reflex_then_standard_fires_exactly_once() {
        let fires = replay(
            EntryScene::Focus,
            &[
                None,
                Some("reflex"),
                Some("reflex"),
                Some("standard"),
                Some("standard"),
            ],
        );
        assert_eq!(
            fires,
            vec![3],
            "第三次采样（reflex→standard）应恰好 fire 一次"
        );
    }

    /// was_reflex 守卫：深链 reflex:<id> 但从未见过 reflex（例如还没点启动弹窗、
    /// 或刚进来运行时还没切）→ 绝不 fire，防误清把启动弹窗场景抹掉。
    #[test]
    fn never_reflex_deeplink_never_fires() {
        let fires = replay(
            EntryScene::Focus,
            &[None, Some("standard"), Some("standard"), None],
        );
        assert!(
            fires.is_empty(),
            "从未进过 reflex 的 reflex: 深链不得触发清 URL（was_reflex 守卫）"
        );
    }

    /// 通话深链 `call:` 同样走自愈：未拨号时也是 standard → 不 fire；
    /// 拨号成功进 reflex 后又退回 → fire 一次（被动退出兜底）。
    #[test]
    fn call_deeplink_waits_for_reflex_then_fires() {
        let fires = replay(
            EntryScene::Call,
            &[
                Some("standard"),
                Some("standard"),
                Some("reflex"),
                Some("standard"),
            ],
        );
        assert_eq!(
            fires,
            vec![3],
            "call: 拨号前不 fire，进过 reflex 再退回才 fire"
        );
    }

    /// 非场景入口（Message）永不 fire，且 was_reflex 复位（切换场景后不带旧值）。
    #[test]
    fn message_scene_never_fires_and_resets() {
        let fires = replay(EntryScene::Message, &[Some("reflex"), Some("standard")]);
        assert!(fires.is_empty(), "Message 场景没有可清的场景后缀");
        let d = scene_stale_step(EntryScene::Message, Some("standard"), true);
        assert!(!d.fire && !d.was_reflex, "非场景入口必须把 was_reflex 复位");
    }

    /// 源码守卫：轮询循环里真的把三件东西接上（防「函数写了没人用」）。
    #[test]
    fn poll_loop_wires_scene_stale_step_into_on_scene_stale() {
        let src = include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            src.contains("scene_stale_step("),
            "轮询必须调用 scene_stale_step 做被动退出判定"
        );
        assert!(
            src.contains("on_scene_stale.call(())"),
            "判定 fire 时必须上报 on_scene_stale"
        );
        assert!(
            src.contains("was_reflex = use_signal(|| false);"),
            "was_reflex 必须是跨轮询持有的信号（不是局部变量）"
        );
        assert!(
            src.contains("let mut was_reflex = use_signal(|| false);")
                || src.contains("let was_reflex = use_signal(|| false);"),
            "was_reflex 须以局部 `let` 绑定 + use_signal 声明"
        );
    }
}

#[cfg(test)]
mod p0_6_send_gate_tests {
    /// P0-6 源码守卫：`bottom_dock` 的发送闸门接线 ——
    /// ① 接住 `chat_blocked_reason` 并透传给 `ChatInputArea { blocked_reason: ... }`；
    /// ② `on_retry_anchor` 为 Some 时画「重试」条并真的把回调接进按钮 onclick。
    #[test]
    fn dock_blocks_send_and_offers_retry_when_anchor_not_ready() {
        let src = include_str!("dock.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("pub fn bottom_dock(")
            .expect("bottom_dock must exist");
        let shell = &prod[at..];
        assert!(
            shell.contains("chat_blocked_reason: Option<&'static str>,"),
            "bottom_dock 必须接住三态发送闸门（chat_blocked_reason）"
        );
        assert!(
            shell.contains("on_retry_anchor: Option<EventHandler<()>>,"),
            "bottom_dock 必须接住 Failed 重试回调"
        );
        assert!(
            shell.contains("blocked_reason: chat_blocked_reason,"),
            "必须把 blocked_reason 透传给 ChatInputArea（placeholder / disabled）"
        );
        // 重试条：Some 时渲染按钮，onclick 调 retry.call(())
        let retry_at = shell
            .find("if let Some(retry) = on_retry_anchor {")
            .expect("Failed 重试条必须在场");
        let retry_block = shell
            .get(retry_at..(retry_at + 500).min(shell.len()))
            .unwrap_or(shell);
        assert!(
            retry_block.contains("retry.call(())"),
            "重试按钮必须真的调用 on_retry_anchor（重跑 query_tasks）"
        );
        assert!(
            retry_block.contains("\"重试\""),
            "重试条必须给出「重试」按钮文案"
        );
    }
}

#[cfg(test)]
mod selection_guard_tests {
    /// 生产区（第一个 `#[cfg(test)]` 之前）：防测试文本自匹配。
    fn prod() -> &'static str {
        include_str!("dock.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("")
    }

    /// 症状② 正例：对话框 onclick 必须先做选区判定（有选区即 return），
    /// 且 `chat_focused.set(true)` 必须在选区判定之后。
    #[test]
    fn dialog_click_does_not_steal_focus_while_text_selected() {
        let src = prod();
        let at = src
            .find("id: \"workspace-chat-dialog\"")
            .expect("workspace-chat-dialog must exist");
        // 从 anchor 起截到「消息区」注释之前（= 整个 onclick 块），字符安全切片
        let rest = &src[at..];
        let end = rest.find("// 消息区：").unwrap_or(rest.len());
        let block = &rest[..end];
        let sel = block
            .find("if !should_focus_input(")
            .expect("对话框 onclick 必须先用 should_focus_input(...) 守住");
        assert!(
            block[sel..]
                .starts_with("if !should_focus_input(crate::utils::has_active_text_selection())"),
            "选区判据必须来自 utils::has_active_text_selection()（document.get_selection）"
        );
        let set_true = block
            .find("chat_focused.set(true)")
            .expect("对话框 onclick 仍要保留聚焦态写入");
        assert!(
            sel < set_true,
            "选区判定必须早于 chat_focused.set(true)（有选区直接 return，不抢焦点）"
        );
        let guard_tail = &block[sel..set_true];
        assert!(
            guard_tail.contains("return;"),
            "有选区时必须 return（不得继续 focus 输入框）"
        );
        // 判据本体（document.get_selection + is_collapsed + range_count）在 utils/mod.rs
        let util = include_str!("../../utils/mod.rs");
        let helper = &util[util
            .find("pub fn has_active_text_selection(")
            .expect("utils::has_active_text_selection must exist")..];
        let helper_body = helper
            .get(..(helper.find("\n}\n").unwrap_or(helper.len()) + 3))
            .unwrap_or(helper);
        assert!(
            helper_body.contains("document()")
                && helper_body.contains("get_selection()")
                && helper_body.contains("is_collapsed()")
                && helper_body.contains("range_count()"),
            "选区判据必须用 document.get_selection() + range_count() + !is_collapsed()"
        );
    }

    /// 症状② 正例（纯函数）：有选区不抢焦点；无选区照常聚焦。
    #[test]
    fn should_focus_input_skips_only_when_selection_exists() {
        assert!(
            !super::should_focus_input(true),
            "有非折叠选区时不得 focus 输入框（会折叠选区）"
        );
        assert!(
            super::should_focus_input(false),
            "无选区时点击对话框仍应聚焦输入框"
        );
    }

    /// 症状② 反例：`Signal::set` 不去重 —— 任何一处 `chat_focused.set(...)`
    /// 不带 peek 守卫（每次点击/失焦都整块重渲）即失败。
    #[test]
    fn every_chat_focused_write_is_guarded_by_peek() {
        let src = prod();
        let mut n = 0usize;
        for (idx, _) in src.match_indices("chat_focused.set(") {
            n += 1;
            let before = src.get(idx.saturating_sub(160)..idx).unwrap_or("");
            assert!(
                before.contains("chat_focused.peek()"),
                "chat_focused.set( 前必须有 peek() 比较（第 {n} 处）：{}",
                &src[idx..(idx + 40).min(src.len())]
            );
        }
        assert!(
            n >= 3,
            "onclick / on_focus / on_blur 三处写入都应在场（实得 {n}）"
        );
    }
}
