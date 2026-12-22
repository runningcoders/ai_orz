//! 工作台页面的纯函数与小常量
//!
//! 只放无副作用、无 IO 的映射与判定：视图 ↔ URL 编码、对话上下文解析、消息归属、
//! 标签与 class 计算。页面壳与 HUD / Dock 共用，避免同一口径写两份。

use dioxus::prelude::*;

use crate::components::hud::StatReadout;
use crate::components::workspace_graph::WorkspaceView;
use crate::hooks::use_workspace_data::WorkspaceData;
use crate::utils::{in_project_context, is_from_me, request_scope};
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
/// - `agent_id = Some`（1v1 私聊：AgentDetail 点选的 Agent / Global 前台接待 Agent）：
///   **严格双向**且**跨所有项目上下文** —— 只留「我→该 Agent」与「该 Agent→我」，
///   与 1v1 私聊语义一致。中间那些（其他用户→该 Agent、该 Agent→其他用户、
///   Agent 间横向派发）都是干扰项，属于项目会话该看的，不在这里出现。
///   退出项目上下文回到 Global 时，之前在上下文下与该 Agent 的对话因此不会消失。
/// - `agent_id = None`：只剩专注的项目会话（ProjectDetail / TaskDetail），按
///   `project_id` 展示项目内**全部**往来（含 Agent 之间的横向交流，用户是旁听者
///   —— ⚠️ 不可按项目 owner 收窄，那正是「刷新即丢失」的成因）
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

/// 1V1 私聊视图的「目标 Agent」过滤条件（见 `message_in_context`）
///
/// - `AgentDetail`：点选的 Agent
/// - `Global`：当前前台接待 Agent —— 无上下文的默认对话也是与接待 Agent 的 1v1，
///   不该被上下文切碎；跨所有项目上下文展示「我 ↔ 接待 Agent」的全部交流
/// - 项目 / 任务会话：返回 `None`，按 `project_id` 收敛（它们的 `to_agent_id`
///   也是 Some=项目 owner / PMO，按人收窄会把 Agent 横向交流全滤掉）
pub fn context_agent_filter(
    view: &WorkspaceView,
    to_agent_id: Option<String>,
    reception_agent_id: Option<&str>,
) -> Option<String> {
    match view {
        WorkspaceView::AgentDetail(_) => to_agent_id,
        WorkspaceView::Global => reception_agent_id.map(str::to_string),
        _ => None,
    }
}

/// 请求侧 `project_id`：1V1 私聊跨所有上下文（不按项目收窄），专注上下文才只看该上下文。
///
/// 与 `context_agent_filter` 联动：`agent_only` 就绪即当前是 1V1 私聊，传 `None`
/// 让后端拉全部项目下「我 ↔ 目标 Agent」的双向记录；否则沿用 `request_scope`
/// （默认对话哨兵 / 项目 id）—— 接待 Agent 尚未加载时保持原口径，不拉回全组织消息。
pub fn request_project_scope(agent_only: Option<&str>, project_id: Option<&str>) -> Option<String> {
    if agent_only.is_some() {
        None
    } else {
        request_scope(project_id)
    }
}

/// 1V1 私聊的「双向参与者」请求参数（逗号分隔单键，GET query 不支持重复键）。
///
/// Global / AgentDetail 且 user_id / agent_id 都就绪时给出 `我,目标Agent`，
/// 让后端在 SQL 层就收窄成严格双向私聊（见 `ListMessagesRequest::participants`）。
/// ⚠️ auth 未就绪时宁可返回 `None`（不过滤、由前端降级宽松口径），
/// 也不能只带一侧 ID —— 双向 AND 会把整个 1v1 流滤空导致白屏。
pub fn private_chat_participants(
    view: &WorkspaceView,
    agent_id: Option<&str>,
    user_id: &str,
) -> Option<String> {
    if !matches!(view, WorkspaceView::Global | WorkspaceView::AgentDetail(_)) || user_id.is_empty()
    {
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

/// 入口场景：**由入口 URL 前缀唯一决定**，不从视图位置推断。
///
/// 三个入口对应三种主体归属（2026-12-12 AMan 拍板，不再重议）：
///
/// | 入口 | 主体 | 语音在里面的角色 |
/// |---|---|---|
/// | `agent:` | 我们的对话 | 可选通道（本期不开放） |
/// | `call:`  | 我们的对话 | 通道 + 场景本身 |
/// | `reflex:`| **它自己**（内部 tick） | 不展示通话面板（保留普通文字输入区） |
///
/// 名字里带 `Entry` 是刻意的：**场景是入口定的，不是页面位置定的**。AMan 批评的
/// 正是「把专注这个词绑到『在 AgentDetail 视图里』这个视图位置，而不是『它自己在跑』
/// 这个运行状态」。把这个口径写进类型名，将来谁想给页面塞场景，就得先改这个类型名。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryScene {
    /// 消息：异步对话，你按发送，可以久想
    Message,
    /// 通话：秒级互相响应，语音既是通道也是场景本身（要能插嘴）
    Call,
    /// 专注：它自己在跑，几十毫秒一拍，语音只是纯输入手段
    Focus,
}

/// 路由 query → 入口场景。只认前缀。
///
/// `call:` 与 `reflex:` 在视图层都解成 [`WorkspaceView::AgentDetail`]，但场景必须分开
/// ——否则「语音条挂在哪个场景」与「谁在跑」两件事会重新耦合回去，正是本单要拆的东西。
/// 非语音入口（`project:` / `task:` / 未知 / 缺省）一律 [`EntryScene::Message`]：
/// 它们是对话的变体，不是它自己在跑。
pub fn entry_scene_from_query(query: &Option<String>) -> EntryScene {
    match query.as_deref() {
        Some(raw) if raw.starts_with("call:") => EntryScene::Call,
        Some(raw) if raw.starts_with("reflex:") => EntryScene::Focus,
        _ => EntryScene::Message,
    }
}

/// 入口场景的**主体**：只有 `call:` / `reflex:` 才带主体 id。
///
/// `agent:` 返回 `None` 不是「缺数据」，是语义：消息场景没有「场景主体」这个概念，
/// 它的对话对象随时可换（点席位就换），所以不该有主体身份。
pub fn entry_scene_agent(query: &Option<String>) -> Option<&str> {
    query.as_deref().and_then(|raw| {
        raw.strip_prefix("call:")
            .or_else(|| raw.strip_prefix("reflex:"))
    })
}

/// 语音面板是否可见：**场景 + 场景主体 + 视图主体**三者共同判定。
///
/// 三条全满足才可见：
/// 1. 场景是通话（`call:`）——专注模式 `reflex:` 保留普通文字输入区，不替换成通话框
/// 2. 场景带主体（入口只认 `call:` / `reflex:`，此处必然带主体）
/// 3. **场景主体 == 视图主体**
///
/// 第 3 条是这条判据的全部价值。它防的不是今天——[`crate::components::voice::VoicePanel`]
/// 零参数、面板通用，挂在哪个 Agent 身上都看不出区别——而是**契约**：等 B3/F2 把
/// 会话 id 与 reflex 桥接接上，缺了第 3 条，这条挂载条件的含义就变成「a2 的语音进
/// a1 的会话」。**正因为现在看不见，才必须在契约层写对。**
///
/// 与「一碰席位就丢场景」的区别：席位聚焦只换对话对象、不改场景。点 a2 席位时面板
/// 隐藏（a2 从没进过该场景，不该分到它的专属能力），点回 a1 立刻恢复（URL 没动过）
/// ——状态是可恢复的，不是被销毁的。
pub fn voice_panel_visible(
    scene: EntryScene,
    scene_agent: Option<&str>,
    view_agent: Option<&str>,
) -> bool {
    scene == EntryScene::Call && scene_agent.is_some() && scene_agent == view_agent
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
                // 专注场景：视图层完全复用 AgentDetail，只在进入时由页面壳调
                // enter_reflex 确保状态位（见 mod.rs 的 reflex effect）。
                // 场景本身不进 WorkspaceView，由 [`entry_scene_from_query`] 另行派生。
                WorkspaceView::AgentDetail(id.to_string())
            } else if let Some(id) = raw.strip_prefix("call:") {
                // 通话场景：同样复用 AgentDetail 视图，场景由前缀区分。
                // ⚠️ `call:` **故意不进 `view_to_query`**（与 `reflex:` 同形的「不动点缺失」）：
                // 没有任何调用方需要场景存活过一次导航——场景由入口定，导航即离开该场景。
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
        // Global（默认对话 = 与接待 Agent 的 1v1）同样按双向参与者收窄
        assert_eq!(
            private_chat_participants(&WorkspaceView::Global, Some("a1"), "u1").as_deref(),
            Some("u1,a1")
        );
        // 项目会话 → 不给，走后端 project_id 隔离口径
        assert_eq!(
            private_chat_participants(
                &WorkspaceView::ProjectDetail("p1".to_string()),
                Some("a1"),
                "u1"
            ),
            None
        );
        // user_id 未就绪 → 宁可不过滤（前端降级），不能只带 agent_id 把双向滤空
        assert_eq!(private_chat_participants(&agent_view, Some("a1"), ""), None);
        // agent_id 未就绪 → 同样不给
        assert_eq!(private_chat_participants(&agent_view, None, "u1"), None);
    }

    #[test]
    fn global_private_chat_spans_all_project_contexts() {
        // 回归：无上下文（Global）是与当前接待 Agent 的 1v1，必须跨所有项目上下文
        // 保留「我 ↔ 接待 Agent」的交流，退出项目上下文时消息不能突然消失。
        assert_eq!(
            context_agent_filter(&WorkspaceView::Global, None, Some("reception")),
            Some("reception".to_string())
        );
        // 项目会话仍按 project_id 收敛，不按人收窄
        assert_eq!(
            context_agent_filter(
                &WorkspaceView::ProjectDetail("p1".to_string()),
                Some("pmo".to_string()),
                Some("reception")
            ),
            None
        );
        // 1v1 私聊请求侧不按项目过滤；专注上下文才按项目过滤
        assert_eq!(request_project_scope(Some("reception"), None), None);
        assert_eq!(
            request_project_scope(None, Some("p1")),
            Some("p1".to_string())
        );
        assert_eq!(
            request_project_scope(None, None),
            Some(common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID.to_string())
        );

        let mut in_project = msg("u1", 0, "reception", 1);
        in_project.project_id = Some("p1".to_string());
        assert!(
            message_in_context(&in_project, None, Some("reception"), "u1"),
            "带 project_id 的「我→接待 Agent」消息在无上下文 1v1 中必须可见"
        );
        let mut project_reply = msg("reception", 1, "u1", 0);
        project_reply.project_id = Some("p1".to_string());
        assert!(
            message_in_context(&project_reply, None, Some("reception"), "u1"),
            "带 project_id 的「接待 Agent→我」消息在无上下文 1v1 中必须可见"
        );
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

    /// F1-1 / F1-2 解析面：三个入口前缀解出三个不同场景，且只有语音入口带主体。
    ///
    /// 这条是「场景由入口定」的机器判据：把 `call:` 与 `reflex:` 混成一个场景，
    /// 或让 `agent:` 也带主体（那样消息场景会被误判成有场景主体），都会红。
    #[test]
    fn entry_scene_separates_the_three_entry_prefixes() {
        // 消息入口：视图是 AgentDetail，场景是 Message，且**没有场景主体**
        let msg = Some("agent:a1".to_string());
        assert_eq!(entry_scene_from_query(&msg), EntryScene::Message);
        assert_eq!(entry_scene_agent(&msg), None);
        assert_eq!(
            view_from_query(&msg),
            WorkspaceView::AgentDetail("a1".into())
        );

        // 通话入口：视图同为 AgentDetail，场景是 Call，主体 a1
        let call = Some("call:a1".to_string());
        assert_eq!(entry_scene_from_query(&call), EntryScene::Call);
        assert_eq!(entry_scene_agent(&call), Some("a1"));
        assert_eq!(
            view_from_query(&call),
            WorkspaceView::AgentDetail("a1".into())
        );

        // 专注入口：视图同为 AgentDetail，场景是 Focus，主体 a1
        let focus = Some("reflex:a1".to_string());
        assert_eq!(entry_scene_from_query(&focus), EntryScene::Focus);
        assert_eq!(entry_scene_agent(&focus), Some("a1"));
        assert_eq!(
            view_from_query(&focus),
            WorkspaceView::AgentDetail("a1".into())
        );

        // 非语音入口一律 Message，且不带主体（项目 / 任务 / 未知 / 缺省）
        for q in [
            Some("project:p1".to_string()),
            Some("task:t1".to_string()),
            Some("bogus".to_string()),
            None,
        ] {
            assert_eq!(entry_scene_from_query(&q), EntryScene::Message);
            assert_eq!(entry_scene_agent(&q), None);
        }
    }

    /// 「`call:` 深链在一次内部导航后是否仍是 Call」——**不是**。
    ///
    /// 这条断言记录的是**有意的设计**，不是缺陷：`view_to_query` 只编码视图，
    /// 场景不进 URL（`call:` → `AgentDetail` → `agent:`，与 `reflex:` 同形）。
    /// 之所以成立，是因为场景只在入口那一刻有意义，任何 `navigator.push` 都是
    /// 「换一个入口」；席位聚焦只改 `focus_seat` 信号、**不 push**，所以专注页内部
    /// 不会出现「场景被冲掉」的路径。将来若谁给 `view_to_query` 加上场景编码，
    /// 这条断言会红——那时应当先问「有哪个调用方需要场景存活过导航」。
    #[test]
    fn call_deeplink_does_not_survive_a_navigation_by_design() {
        let call = Some("call:a1".to_string());
        let view = view_from_query(&call);
        let reencoded = view_to_query(&view);
        assert_eq!(reencoded, Some("agent:a1".to_string()));
        // 再次解析回来：场景已不是 Call（这正是「入口定场景」的必然结果）
        assert_eq!(entry_scene_from_query(&reencoded), EntryScene::Message);
        // 与 reflex: 完全同形，不是 call: 的特例
        let focus = Some("reflex:a1".to_string());
        assert_eq!(
            view_to_query(&view_from_query(&focus)),
            Some("agent:a1".to_string())
        );
    }

    /// F1-2 真值表：面板跟**场景主体**，不跟视图主体。
    ///
    /// 覆盖三种场景 × 主体一致/不一致 × 席位切换后回来。
    /// 第 4 行是本条判据的全部价值：URL 停在 `call:a1`、席位聚焦 a2 时面板必须隐藏
    /// ——a2 从没进过通话场景，不该分到它的专属能力。
    #[test]
    fn voice_panel_visible_follows_scene_subject_not_view_subject() {
        // ① 专注场景 + 主体一致 → 不显示：专注页保留普通文字输入区，不换成通话框
        assert!(!voice_panel_visible(
            EntryScene::Focus,
            Some("a1"),
            Some("a1")
        ));
        // ② 通话场景 + 主体一致 → 显示
        assert!(voice_panel_visible(
            EntryScene::Call,
            Some("a1"),
            Some("a1")
        ));
        // ③ 消息场景（无场景主体）→ 不显示（不管视图停在谁身上）
        assert!(!voice_panel_visible(EntryScene::Message, None, Some("a1")));
        // ④ 通话场景 + 席位切到 a2（视图主体 ≠ 场景主体）→ 不显示
        assert!(!voice_panel_visible(
            EntryScene::Call,
            Some("a1"),
            Some("a2")
        ));
        // ⑤ 席位切回 a1（URL 从未变动）→ 恢复显示
        assert!(voice_panel_visible(
            EntryScene::Call,
            Some("a1"),
            Some("a1")
        ));
        // ⑥ 兜底：场景带主体但视图没有主体 → 不显示（不猜主体）
        assert!(!voice_panel_visible(EntryScene::Focus, Some("a1"), None));
    }
}
