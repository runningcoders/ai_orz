//! 工作台页面的纯函数与小常量
//!
//! 只放无副作用、无 IO 的映射与判定：视图 ↔ URL 编码、对话上下文解析、消息归属、
//! 标签与 class 计算。页面壳与 HUD / Dock 共用，避免同一口径写两份。

use dioxus::prelude::*;

use crate::components::hud::StatReadout;
use crate::components::workspace_graph::WorkspaceView;
use crate::hooks::use_workspace_data::WorkspaceData;
use crate::utils::{in_project_context, is_from_me};
use common::api::MessageListItem;

/// Project 状态标签：转发公共映射，避免与 status.rs 各维护一份文案。
pub fn project_status_label(status: i32) -> &'static str {
    crate::utils::status::project_status_text(status)
}

/// 顶栏聚合指标的时间窗口（分钟）
///
/// 请求聚合端点时随 query 传入；模型侧与工具侧共用同一窗口，保证两项读数口径一致；
/// 也与后端 `GetWorkspaceMetricsRequest.minutes` 的默认值一致。
pub const RUNTIME_METRICS_WINDOW_MINUTES: u32 = 60;

/// 顶栏运行时指标单元（紧凑读数）。
///
/// 薄封装 [`StatReadout`]，避免在 RSX 里重复多遍同样的参数样板。
/// 普通函数而非 `#[component]`：这里只在同一处渲染，无需独立属性类型。
pub fn runtime_metric(label: &str, value: String, accent: Option<&str>) -> Element {
    rsx! {
        StatReadout {
            label: label.to_string(),
            value,
            unit: None,
            icon: None,
            delta: None,
            accent: accent.map(str::to_string),
            compact: Some(true),
        }
    }
}

/// Agent 运行时状态标签：转发公共映射，避免与 status.rs 各维护一份文案。
pub fn agent_runtime_label(runtime_state: i32) -> &'static str {
    crate::utils::status::agent_runtime_text(runtime_state)
}

/// 运行中 Agent 过滤按钮的 active class
///
/// 当前过滤值与按钮值匹配时返回 "btn-active"，否则返回空字符串。
/// `None` 表示"全部"按钮。
pub fn filter_active_class(current: &Option<String>, target: Option<&str>) -> &'static str {
    let matches = match (current.as_deref(), target) {
        (Some(c), Some(t)) => c == t,
        (None, None) => true,
        _ => false,
    };
    if matches { "btn-active" } else { "" }
}

/// 根据视图计算对话上下文（project_id, task_id, to_agent_id）
///
/// `task_anchor` 是 TaskDetail 专用的「(task_id, 标题, project_id)」锚点，由图数据
/// 异步加载后回填 —— 因为任务到项目的归属关系只有 `query_tasks` 拿得到，
/// `WorkspaceData` 里没有。**必须用 task_id 校验**，否则切换任务时旧锚点会造成串台。
pub fn resolve_chat_context(
    view: &WorkspaceView,
    sidebar: &WorkspaceData,
    task_anchor: Option<&(String, String, Option<String>)>,
) -> (Option<String>, Option<String>, Option<String>) {
    match view {
        WorkspaceView::Global => (None, None, None),
        WorkspaceView::ProjectDetail(pid) => {
            let to_agent_id = sidebar
                .projects
                .iter()
                .find(|p| &p.id == pid)
                .and_then(|p| p.owner_agent_id.clone());
            (Some(pid.clone()), None, to_agent_id)
        }
        WorkspaceView::AgentDetail(aid) => (None, None, Some(aid.clone())),
        WorkspaceView::TaskDetail(tid) => {
            // 任务视图 = 项目会话锚定到该任务：project_id 与收件人（项目 owner / PMO）
            // 都与 ProjectDetail 对齐，任务只体现在 task_id 与默认 @ 上。
            // 锚点未就绪时返回 None —— 调用方据此跳过消息加载，等锚点回填后重跑，
            // 避免先拉一次全组织消息再被覆盖（会闪一下别的会话）。
            let pid = task_anchor
                .filter(|(anchor_tid, _, _)| anchor_tid == tid)
                .and_then(|(_, _, pid)| pid.clone());
            let to_agent_id = pid.as_deref().and_then(|pid| {
                sidebar
                    .projects
                    .iter()
                    .find(|p| p.id == pid)
                    .and_then(|p| p.owner_agent_id.clone())
            });
            (pid, Some(tid.clone()), to_agent_id)
        }
    }
}

/// 底部对话框输入框 DOM id：@ 提及需要读写真实光标位置（边界判定 + 插入后复位）
pub const WORKSPACE_CHAT_INPUT_ID: &str = "workspace-chat-input";

/// 底部对话框消息区 DOM id：上拉加载更早历史需要读 `scrollTop`
pub const WORKSPACE_CHAT_SCROLL_ID: &str = "workspace-chat-scroll";

/// 单条消息是否属于当前对话上下文
///
/// 历史首屏 / 上拉翻页 / SSE 实时推送三条链路**必须同一口径**，否则会出现
/// 「实时推来的看得见、一刷新就没了」。收口成一个函数就是为了杜绝这种漂移。
///
/// - `agent_id = Some`（Agent 私聊）：唯一「按人收窄」的视图，且是**严格双向** ——
///   只留「我→该 Agent」与「该 Agent→我」，与 1v1 私聊语义一致。中间那些
///   （其他用户→该 Agent、该 Agent→其他用户、Agent 间横向派发）都是干扰项，
///   属于项目 / 默认对话该看的，不在这里出现。
/// - 其余按 `project_id` 判定：项目会话（ProjectDetail / TaskDetail）展示项目内
///   **全部**往来（含 Agent 之间的横向交流，用户是旁听者 —— ⚠️ 不可按项目 owner
///   收窄，那正是「刷新即丢失」的成因）；Global（`None`）收敛为「只显示无 project
///   的默认对话」
///
/// ⚠️ `user_id` 未就绪（auth 尚未回填）时退回旧的「与 Agent 相关」宽松口径，
/// 避免首屏把该 Agent 的消息全滤成空。乐观消息（占位发送者）由 [`is_from_me`] 归一。
pub fn message_in_context(
    msg: &MessageListItem,
    project_id: Option<&str>,
    agent_id: Option<&str>,
    user_id: &str,
) -> bool {
    if let Some(aid) = agent_id {
        if user_id.is_empty() {
            return msg.to_id == aid || msg.from_id == aid;
        }
        let i_to_agent = msg.to_id == aid && is_from_me(msg, user_id);
        let agent_to_me = msg.from_id == aid && msg.to_id == user_id;
        return i_to_agent || agent_to_me;
    }
    in_project_context(msg, project_id)
}

/// 批量过滤，复用 [`message_in_context`] 的判定
pub fn filter_in_context(
    msgs: Vec<MessageListItem>,
    project_id: Option<&str>,
    agent_id: Option<&str>,
    user_id: &str,
) -> Vec<MessageListItem> {
    msgs.into_iter()
        .filter(|m| message_in_context(m, project_id, agent_id, user_id))
        .collect()
}

/// 仅在 Agent 私聊视图下才把收件人当作过滤条件
///
/// ⚠️ 项目会话的 `to_agent_id` 也是 `Some`（项目 owner / PMO），直接拿去当过滤器
/// 会把 Agent 之间的横向交流全滤掉 —— 这里显式只在 AgentDetail 生效。
pub fn context_agent_filter(view: &WorkspaceView, to_agent_id: Option<String>) -> Option<String> {
    match view {
        WorkspaceView::AgentDetail(_) => to_agent_id,
        _ => None,
    }
}

/// Agent 私聊的「双向参与者」请求参数（逗号分隔单键，GET query 不支持重复键）。
///
/// 只在 AgentDetail 且 user_id / agent_id 都就绪时给出 `我,目标Agent`，
/// 让后端在 SQL 层就收窄成严格双向私聊（见 `ListMessagesRequest::participants`）。
/// ⚠️ auth 未就绪时宁可返回 `None`（不过滤、由前端降级宽松口径），
/// 也不能只带一侧 ID —— 双向 AND 会把整个 1v1 流滤空导致白屏。
pub fn private_chat_participants(
    view: &WorkspaceView,
    agent_id: Option<&str>,
    user_id: &str,
) -> Option<String> {
    if !matches!(view, WorkspaceView::AgentDetail(_)) || user_id.is_empty() {
        return None;
    }
    agent_id.map(|aid| format!("{user_id},{aid}"))
}

/// WorkspaceView → 路由 query 编码（URL 即状态的写入侧）
///
/// Global 缺省不产生 query（`/workspace` 比 `/workspace?view=global` 干净）；
/// 其余变体用 `类型:id` 前缀编码。id 为 UUID（字母数字连字符），`:` 在 query
/// 中是合法字符且 dioxus 路由解析不做 percent-decode（identity round-trip），
/// 无需转义。
pub fn view_to_query(view: &WorkspaceView) -> Option<String> {
    match view {
        WorkspaceView::Global => None,
        WorkspaceView::ProjectDetail(id) => Some(format!("project:{id}")),
        WorkspaceView::AgentDetail(id) => Some(format!("agent:{id}")),
        WorkspaceView::TaskDetail(id) => Some(format!("task:{id}")),
    }
}

/// reflex:<id> 紧凑入口的目标 Agent（非 reflex 视图返回 None）
pub fn reflex_target_from_query(query: &Option<String>) -> Option<String> {
    query
        .as_deref()
        .and_then(|raw| raw.strip_prefix("reflex:"))
        .map(str::to_string)
}

/// 专注页切回常规后，是否要把 reflex 深链改写成普通 Agent 视图。
///
/// 只有 URL 仍是同 Agent 的 `reflex:<id>` 时才改写：刷新后入口 effect 不会
/// 再把用户刚退出的模式切回去。其他情况（普通 agent: 深链、聚焦席位上的
/// 另一个 Agent、浏览器后退留下的历史 URL）一律不动，避免抢走用户的导航。
pub fn should_normalize_reflex_url(reflex_entry: Option<&str>, switched_agent_id: &str) -> bool {
    reflex_entry == Some(switched_agent_id)
}

/// 路由 query → WorkspaceView 解码（URL 即状态的读取侧）
///
/// 未知编码（旧链接 / 手改 URL）回落全局视图，避免页面卡死在空状态。
pub fn view_from_query(query: &Option<String>) -> WorkspaceView {
    match query.as_deref() {
        None => WorkspaceView::Global,
        Some(raw) => {
            if let Some(id) = raw.strip_prefix("project:") {
                WorkspaceView::ProjectDetail(id.to_string())
            } else if let Some(id) = raw.strip_prefix("agent:") {
                WorkspaceView::AgentDetail(id.to_string())
            } else if let Some(id) = raw.strip_prefix("reflex:") {
                // 反射模式页 = 专注模式页的特殊版本：视图层完全复用 AgentDetail，
                // 只在进入时由页面壳调 enter_reflex 确保状态位（见 mod.rs 的 reflex effect）。
                WorkspaceView::AgentDetail(id.to_string())
            } else if let Some(id) = raw.strip_prefix("task:") {
                WorkspaceView::TaskDetail(id.to_string())
            } else {
                WorkspaceView::Global
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::message::{MSG_TEXT, OPTIMISTIC_USER_ID};

    fn msg(from_id: &str, from_role: i32, to_id: &str, to_role: i32) -> MessageListItem {
        MessageListItem {
            message_id: "m1".to_string(),
            project_id: None,
            task_id: None,
            from_id: from_id.to_string(),
            from_role,
            to_id: to_id.to_string(),
            to_role,
            message_type: MSG_TEXT,
            status: 3,
            content: String::new(),
            reply_to_id: None,
            root_id: None,
            created_at: 100,
            file_type: None,
            file_meta: None,
        }
    }

    #[test]
    fn agent_private_chat_keeps_only_strict_bidirectional_messages() {
        let aid = "a1";
        let me = "u1";
        // 我→Agent：保留
        assert!(message_in_context(&msg(me, 0, aid, 1), None, Some(aid), me));
        // Agent→我：保留
        assert!(message_in_context(&msg(aid, 1, me, 0), None, Some(aid), me));
        // 另一个用户→Agent：过滤（干扰项）
        assert!(!message_in_context(
            &msg("u2", 0, aid, 1),
            None,
            Some(aid),
            me
        ));
        // Agent→另一个用户：过滤
        assert!(!message_in_context(
            &msg(aid, 1, "u2", 0),
            None,
            Some(aid),
            me
        ));
        // Agent→其他 Agent（横向派发）：过滤
        assert!(!message_in_context(
            &msg(aid, 1, "a2", 1),
            None,
            Some(aid),
            me
        ));
    }

    #[test]
    fn agent_private_chat_normalizes_optimistic_and_unbound_user() {
        let aid = "a1";
        // 乐观消息（占位发送者）→ Agent：仍算「我发的」，保留
        assert!(message_in_context(
            &msg(OPTIMISTIC_USER_ID, 0, aid, 1),
            None,
            Some(aid),
            "u1"
        ));
        // user_id 未就绪 → 降级为旧的宽松口径，避免首屏空白
        assert!(message_in_context(
            &msg("u2", 0, aid, 1),
            None,
            Some(aid),
            ""
        ));
    }

    #[test]
    fn private_chat_participants_only_when_identity_ready() {
        let agent_view = WorkspaceView::AgentDetail("a1".to_string());
        // AgentDetail + 双向身份就绪 → 逗号分隔的「我,目标Agent」
        assert_eq!(
            private_chat_participants(&agent_view, Some("a1"), "u1").as_deref(),
            Some("u1,a1")
        );
        // 非 Agent 视图（项目 / 默认对话）→ 不给，走后端各自的隔离口径
        assert_eq!(
            private_chat_participants(&WorkspaceView::Global, Some("a1"), "u1"),
            None
        );
        // user_id 未就绪 → 宁可不过滤（前端降级），不能只带 agent_id 把双向滤空
        assert_eq!(private_chat_participants(&agent_view, Some("a1"), ""), None);
        // agent_id 未就绪 → 同样不给
        assert_eq!(private_chat_participants(&agent_view, None, "u1"), None);
    }

    #[test]
    fn reflex_query_reuses_focus_view_and_targets_agent() {
        let query = Some("reflex:a1".to_string());
        assert_eq!(
            view_from_query(&query),
            WorkspaceView::AgentDetail("a1".into())
        );
        assert_eq!(reflex_target_from_query(&query).as_deref(), Some("a1"));
        assert_eq!(
            reflex_target_from_query(&Some("agent:a1".to_string())),
            None
        );
        assert_eq!(reflex_target_from_query(&None), None);
    }

    #[test]
    fn exiting_reflex_only_normalizes_the_same_agent_deeplink() {
        // 切回常规的 Agent 就是 reflex 深链目标 → 改写 URL，刷新不再重进反射
        assert!(should_normalize_reflex_url(Some("a1"), "a1"));
        // 普通 agent: 深链没有 reflex 语义 → 不动
        assert!(!should_normalize_reflex_url(None, "a1"));
        // 聚焦席位上切的是别的 Agent → 不改 URL，抢导航
        assert!(!should_normalize_reflex_url(Some("a2"), "a1"));
        // 改写后 reflex_target 消失，入口 effect 不再触发
        let normalized = view_to_query(&WorkspaceView::AgentDetail("a1".into()));
        assert_eq!(reflex_target_from_query(&normalized), None);
    }
}
