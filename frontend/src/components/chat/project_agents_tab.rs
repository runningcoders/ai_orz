//! 侧栏 Agent 列表（两种对话模式共用）
//!
//! ## 背景
//! 项目会话右侧信息面板的 Agent Tab 此前复用单值 `AgentInfoTab`，
//! 永远只显示项目 owner（PMO）一个 Agent。本组件把该 Tab 改造为
//! 「参与的 Agent 列表」：谁在干活（置顶 Agent + 任务 assignee 推导）、
//! 置顶身份（负责人/前台接待恒在首位，方案 A 后行内不再打标）、
//! 点击进入单 Agent 详情子页。
//!
//! 默认对话（无项目）沿用同一组件：`all_agents = true` 时名单换成组织内
//! 全部 Agent（`list_agents` 一次拉全量），置顶 Agent = 前台接待；任务列表
//! 仍复用面板已拉的游离任务，只用于行内「负责任务」计数与展开区。
//!
//! ## 数据口径（项目模式，对齐 mention_picker::load_project_agents）
//! 项目没有成员表，「参与的 Agent」的成员集合 = 置顶 Agent ∪ 任务
//! assignee（assignee_type==1 去重，用户 assignee 不展示）→ `query_agents(ids)`
//! 批量取详情。本组件不自己拉任务列表：复用面板已拉取的 `TaskListItem`
//! 推导 agent_ids，零额外项目请求；仅 Agent 详情走一次 `query_agents` 批量。
//!
//! ## 视图状态机（T2 设计说明 §2.1）
//! Loading（详情未就绪）→ Empty / Ready(list) ⇄ Detail(agent_id)。
//! list / detail 是同一 Tab 内的两个视图态（面板内切换，不走路由）；
//! Detail 原样复用 [`AgentInfoTab`]，返回列表时保留选中高亮。

use std::collections::HashSet;
use std::time::Duration;

use dioxus::prelude::*;
use wasm_bindgen::JsCast;

use crate::api::hr::{list_agents, query_agents};
use crate::components::chat::chat_side_panel::{AgentInfoTab, loading_placeholder};
use crate::components::runtime_badge::runtime_badge_i32;
use crate::utils::status::short_id;
use crate::utils::{avatar_initials, avatar_status_ring};
use common::api::{
    AgentListItem, AgentQueryRequest, GetAgentResponse, ListAgentsRequest, PaginationParams,
    TaskListItem,
};

/// Agent 详情批量查询上限（mention_picker CANDIDATE_LIMIT 同量级；项目任务有限不会触顶）
const AGENT_QUERY_LIMIT: usize = 50;

/// 防抖刷新等待时长（毫秒），与 ChatSidePanel 保持一致
const REFRESH_DEBOUNCE_MS: u64 = 2000;

/// 推导 Agent ID 成员集合：置顶 Agent 恒在队首 + 任务 assignee
/// （assignee_type==1 去重，保持首次出现顺序，用户 assignee 不展示）。
/// 置顶 Agent 已在任务集合中则去重不重复；两者皆无 → 空集合（触发列表空态）。
///
/// 两种模式共用：项目模式置顶 Agent = 项目 owner；默认对话 = 前台接待。
/// Agent 详情里的工具 / 思考子 Tab 按**单个** agent_id 过滤（不再按这份集合聚合）——
/// 集合仍是列表视图的成员来源。
pub(crate) fn agent_ids_from_tasks(
    tasks: &[TaskListItem],
    pinned_agent_id: Option<&str>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    if let Some(owner) = pinned_agent_id
        && seen.insert(owner.to_string())
    {
        ids.push(owner.to_string());
    }
    for t in tasks {
        if t.assignee_type == 1 && seen.insert(t.assignee_id.clone()) {
            ids.push(t.assignee_id.clone());
        }
    }
    ids
}

/// 列表排序：置顶 Agent 第一，其余按名称字典序（T2 设计说明 §2.4）
fn sort_project_agents(items: &mut [AgentListItem], pinned_agent_id: Option<&str>) {
    items.sort_by(|a, b| {
        let a_pinned = pinned_agent_id == Some(a.id.as_str());
        let b_pinned = pinned_agent_id == Some(b.id.as_str());
        b_pinned.cmp(&a_pinned).then_with(|| a.name.cmp(&b.name))
    });
}

/// 侧栏 Agent 列表 Tab
///
/// - `pinned_agent_id`：置顶 Agent（项目模式 = 项目负责人；默认对话 = 前台接待），
///   既是任务模式的成员集合来源之一，也恒排列表首位
/// - `tasks`：面板已拉取的任务列表（任务模式推导成员集合 / 两种模式都用于行内任务数）
/// - `refresh_tick`：SSE + 手动刷新计数器，变化时防抖重取 Agent 详情
/// - `agent_info`：chat 主链路轮询共享的 Agent 详情，详情子页优先消费（id 匹配零请求）
/// - `agent_stats_tick`：Agent 统计刷新驱动（SSE + 手动 + 30s 周期叠加，透传 AgentInfoTab）
/// - `all_agents`：true = 组织内全部 Agent（默认对话）；false = 置顶 Agent ∪ 任务 assignee
/// - `project_id`：项目模式的项目 ID；默认对话传 None（透传详情页工具 / 思考子 Tab 的查询范围）
/// - `without_project`：默认对话为 true —— 详情子 Tab 只看该 Agent 的游离记录
/// - `live_refresh_tick`：工具 / 思考子 Tab 的刷新驱动（可见 tick + 6s 低频轮询节拍）
/// - `agent_subview_live`：详情页子 Tab 的轮询闸门（由 AgentInfoTab 按子页置位，上层 6s 循环读）
#[component]
pub fn ProjectAgentsTab(
    pinned_agent_id: Option<String>,
    tasks: Vec<TaskListItem>,
    refresh_tick: u64,
    agent_info: Signal<Option<GetAgentResponse>>,
    agent_stats_tick: u64,
    /// 是否展示组织内全部 Agent（默认对话）
    #[props(default)]
    all_agents: bool,
    /// 项目 ID（默认对话无项目 → None）
    #[props(default)]
    project_id: Option<String>,
    /// 仅查询未归属项目的记录（默认对话详情子 Tab）
    #[props(default)]
    without_project: bool,
    /// 详情页工具 / 思考子 Tab 的刷新驱动（含低频轮询节拍）
    #[props(default = 0)]
    live_refresh_tick: u64,
    /// 详情页子 Tab 的轮询闸门（AgentInfoTab 置位，ChatSidePanel 6s 循环消费）
    agent_subview_live: Signal<bool>,
) -> Element {
    // 成员集合：项目对话 = 置顶 Agent ∪ 任务 assignee；默认对话 = 全部 Agent
    let member_ids = agent_ids_from_tasks(&tasks, pinned_agent_id.as_deref());
    // 作用域键：全量模式恒为 "all" —— 游离任务集合变化不该触发全量 Agent 重取；
    // 任务推导模式按成员集合变化。
    let scope_key = if all_agents {
        "all".to_string()
    } else {
        member_ids.join(",")
    };
    let scope_empty = !all_agents && member_ids.is_empty();

    let mut agents = use_signal(Vec::<AgentListItem>::new);
    let mut failed = use_signal(|| false);
    // 首次加载完成标记：全量模式可能真的一个 Agent 都没有，不能靠「列表为空」判断加载中
    let mut loaded = use_signal(|| false);
    // 视图状态机：view_agent=Some(id) → Detail；None → list。
    // last_selected 与 view 分离：返回列表时 view 清空但选中高亮保留（T2 §2.6）。
    let mut view_agent = use_signal(|| None::<String>);
    let mut last_selected = use_signal(|| None::<String>);

    // 详情加载 + 刷新：作用域变化 → 立即取；refresh_tick 变化 → 防抖重取。
    // 守卫结构与 ToolCallsTab 一致：仅值真正变化时写回，避免 effect 自触发循环。
    let mut prev_scope = use_signal(String::new);
    let mut prev_tick = use_signal(|| 0u64);

    let mut load_agents = move |ids: Vec<String>, debounce: bool| {
        if scope_empty {
            agents.set(Vec::new());
            failed.set(false);
            loaded.set(true);
            return;
        }
        // 代际键：全量模式恒为 "all"（任务集合变化不触发重取），任务模式按成员集合
        let key = if all_agents {
            "all".to_string()
        } else {
            ids.join(",")
        };
        spawn(async move {
            if debounce {
                gloo_timers::future::sleep(Duration::from_millis(REFRESH_DEBOUNCE_MS)).await;
                // 代际校验：防抖窗口内作用域又变了，本次过期丢弃
                if prev_scope() != key {
                    return;
                }
            }
            let result = if all_agents {
                // 无上限拉全量：侧栏要完整名单，分页语义在这里没有意义
                list_agents(ListAgentsRequest::default())
                    .await
                    .map(|page| page.items)
            } else {
                query_agents(&AgentQueryRequest {
                    ids: Some(ids),
                    pagination: PaginationParams {
                        limit: Some(AGENT_QUERY_LIMIT),
                        offset: None,
                    },
                    ..Default::default()
                })
                .await
                .map(|page| page.items)
            };
            match result {
                Ok(items) => {
                    agents.set(items);
                    failed.set(false);
                }
                Err(_) => failed.set(true),
            }
            loaded.set(true);
        });
    };

    // ⚠️ 必须用 `use_reactive` 显式声明依赖：`scope_key` 与 `refresh_tick` 都是普通
    // 值 prop，`use_effect` 对它们不订阅 —— 任务集合变了、SSE 与周期 tick 来了都不会刷新
    use_effect(use_reactive(
        (&scope_key, &refresh_tick),
        move |(key, tick)| {
            let scope_changed = prev_scope() != key;
            let tick_changed = prev_tick() != tick;
            if scope_changed {
                prev_scope.set(key);
            }
            if tick_changed {
                prev_tick.set(tick);
            }
            if scope_changed {
                // 项目切换 / 成员集合变化：复位视图与选中高亮，避免残留上个项目的状态
                view_agent.set(None);
                last_selected.set(None);
                loaded.set(false);
                load_agents(member_ids.clone(), false);
            } else if tick_changed && !scope_empty && view_agent().is_none() {
                // 只在列表可见时重取：已点进某个 Agent 详情子页时列表并不在屏上，
                // 为它批量拉一遍详情纯属浪费（详情子页自己的刷新由 AgentInfoTab 承担）
                load_agents(member_ids.clone(), true);
            }
        },
    ));

    // ---- 渲染分支（全部 hook 已在上方完成，早退安全）----

    if failed() {
        return rsx! {
            div { class: "text-center py-12 text-base-content/60 text-sm", "Agent 信息加载失败" }
        };
    }
    // 空态：既无置顶 Agent 也无任务 assignee（成员集合为空）
    if scope_empty {
        return rsx! {
            div { class: "text-center py-12",
                div { class: "text-sm text-base-content/60", "暂无参与的 Agent" }
                div { class: "text-xs text-base-content/40 mt-1",
                    "给任务分配 Agent 后，会在这里显示"
                }
            }
        };
    }
    // 加载中：首次未拿到详情（作用域非空但还没完成第一次请求）
    if !loaded() {
        return loading_placeholder();
    }
    // Detail 视图：返回行 + AgentInfoTab 原样（T2 §2.6：详情滚动位置重置到面板顶部）
    if let Some(agent_id) = view_agent() {
        let detail_agent_id = agent_id.clone();
        return rsx! {
            div {
                class: "space-y-2",
                onmounted: move |evt: MountedEvent| {
                    if let Some(el) = evt.data().downcast::<web_sys::Element>() {
                        reset_panel_scroll_top(el);
                    }
                },
                button {
                    class: "btn hud-btn btn-ghost btn-xs",
                    onclick: move |_| view_agent.set(None),
                    "← 返回列表"
                }
                AgentInfoTab {
                    agent_id: detail_agent_id,
                    shared_info: agent_info,
                    refresh_tick: agent_stats_tick,
                    project_id: project_id.clone(),
                    without_project,
                    live_refresh_tick,
                    agent_subview_live,
                }
            }
        };
    }

    // Ready(list)：置顶 Agent 恒第一 + 名称字典序；负责任务名列表由任务列表过滤（展开区数据源）
    let mut items: Vec<AgentListItem> = agents.read().clone();
    let pinned_id = pinned_agent_id.clone();
    sort_project_agents(&mut items, pinned_id.as_deref());

    // 列表空态：全量模式下组织内确实一个 Agent 都没有（任务模式不会走到这里）
    if items.is_empty() {
        return rsx! {
            div { class: "text-center py-12 text-base-content/60 text-sm", "暂无 Agent" }
        };
    }

    rsx! {
        div { class: "space-y-0.5",
            for a in items.iter() {
                {
                    let a = a.clone();
                    let aid_open = a.id.clone();
                    let is_selected = last_selected() == Some(a.id.clone());
                    let task_titles: Vec<String> = tasks
                        .iter()
                        .filter(|t| t.assignee_type == 1 && t.assignee_id == a.id)
                        .map(|t| t.title.clone())
                        .collect();
                    rsx! {
                        ProjectAgentRow {
                            key: "{aid_open}",
                            agent: a,
                            task_titles,
                            selected: is_selected,
                            on_open: move |_| {
                                view_agent.set(Some(aid_open.clone()));
                                last_selected.set(Some(aid_open.clone()));
                            },
                        }
                    }
                }
            }
        }
    }
}

/// 项目内 Agent 列表行（T2 设计说明 §2.2 + 2026-09-23/24 AMan 三轮反馈拍板布局）
///
/// 上半 = 40px 圆形头像 + 名称加粗/类型两行（AMan 反馈 2026-09-24：头像/名字/类型
///   三要素样式对齐详情页 agent_identity_row，其他不对齐）+ 行尾运行时状态徽标（方案 A：
///   全部收起，负责人身份由置顶表达，全量标签进详情子页查看）；
/// 下半 = 左侧介绍两行截断（hover 原生 tooltip 看全文）+ 右侧任务数按钮恒在
/// （两块完整切分，不受左侧文本截断影响）；点按钮在行底展开/收起
/// 「1. 2. 3.」编号任务列表；Agent 行之间以加深细分隔线区分（input.css）。
/// hover / 选中 / focus 态由 `.project-agent-item` 及其修饰类提供（input.css）。
#[component]
fn ProjectAgentRow(
    agent: AgentListItem,
    task_titles: Vec<String>,
    selected: bool,
    on_open: Callback,
) -> Element {
    // 名称以详情为准，空名回退短 ID（可读性兜底，同 IdentityChip 口径）
    let name = if agent.name.trim().is_empty() {
        short_id(&agent.id)
    } else {
        agent.name.clone()
    };
    let ring = avatar_status_ring(agent.status);
    // 展开态：行内独立（项目切换行重建自动复位，无需父级清理）
    let mut expanded = use_signal(|| false);
    // 介绍：固定两行截断展示，hover 原生 tooltip 看全文；空介绍回退「暂无介绍」（零额外请求）
    let desc_text = agent
        .description
        .clone()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| "暂无介绍".to_string());
    let task_total = task_titles.len();
    // 运行时状态徽标统一走 runtime_badge（utils::agent_runtime 单一事实源）
    rsx! {
        div {
            class: if selected { "project-agent-item is-selected" } else { "project-agent-item" },
            role: "button",
            tabindex: 0,
            onclick: move |_| on_open.call(()),
            onkeydown: move |evt: KeyboardEvent| match evt.key() {
                Key::Enter => on_open.call(()),
                Key::Character(c) if c == " " => on_open.call(()),
                _ => {}
            },
            // 首行：头像 + 名称/类型两行（三要素对齐详情页 agent_identity_row），行尾徽标区铺右（仅运行时状态徽标，方案 A）
            div { class: "project-agent-item-head",
                // 40px 头像：对齐详情页 agent_identity_row（w-10 h-10 rounded-full + font-bold）
                div { class: "w-10 h-10 rounded-full bg-secondary text-secondary-content flex items-center justify-center font-bold {ring}",
                    "{avatar_initials(&name)}"
                }
                div { class: "flex-1 min-w-0",
                    div { class: "text-sm font-semibold truncate", title: "{name}", "{name}" }
                    div { class: "text-xs text-base-content/60 truncate", title: "{agent.kind}", "类型：{agent.kind}" }
                }
                div { class: "project-agent-item-badges",
                    { runtime_badge_i32(agent.runtime_state) }
                }
            }
            // 下半部分（AMan 拍板 2026-09-24）：左侧 = 介绍两行截断（hover 看全文），
            // 右侧 = 任务数按钮恒在（两块完整切分，不受左侧文本截断影响）；
            // 按钮点击展开/收起行底任务列表，动作不得触发整行「打开详情」/行级键盘
            // 事件，故双重阻断冒泡；原生 button 自带键盘可达（Enter/Space）。
            div { class: "project-agent-item-body",
                div {
                    class: "project-agent-item-desc",
                    title: "{desc_text}",
                    "{desc_text}"
                }
                button {
                    class: "project-agent-item-tasks-btn",
                    title: if expanded() { "点击收起负责任务" } else { "点击展开负责任务" },
                    onclick: move |evt: MouseEvent| {
                        evt.stop_propagation();
                        expanded.set(!expanded());
                    },
                    onkeydown: move |evt: KeyboardEvent| evt.stop_propagation(),
                    "任务 {task_total}"
                }
            }
            // 展开区：任务数按钮展开/收起的「1. 2. 3.」编号任务列表
            if expanded() {
                div { class: "project-agent-item-detail",
                    div { class: "text-[11px] text-base-content/50", "负责任务（{task_total}）" }
                    if task_titles.is_empty() {
                        div { class: "text-xs text-base-content/40", "暂无任务" }
                    } else {
                        ol { class: "project-agent-item-tasks",
                            for t in task_titles.iter() {
                                li { key: "{t}", title: "{t}", "{t}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 把最近的滚动祖先容器滚回顶部（Detail 从列表深处切入，视觉应回到页首）。
///
/// 判定口径与 avatar_bubble::scroll_ancestor_rect 一致：内容高度 > 可视高度
/// 即视为滚动容器，不依赖 id / computed style（web-sys 未开 CssStyleDeclaration）。
fn reset_panel_scroll_top(from: &web_sys::Element) {
    let mut cur = from.parent_element();
    while let Some(el) = cur {
        if let Some(h) = el.dyn_ref::<web_sys::HtmlElement>()
            && h.scroll_height() > h.client_height() + 1
        {
            h.set_scroll_top(0);
            return;
        }
        cur = el.parent_element();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, assignee_type: i32, assignee_id: &str) -> TaskListItem {
        TaskListItem {
            id: id.to_string(),
            title: id.to_string(),
            description: None,
            status: 2,
            priority: 5,
            tags: Vec::new(),
            root_user_id: String::new(),
            assignee_type,
            assignee_id: assignee_id.to_string(),
            project_id: None,
            thinking_depth: 0,
            progress: 0,
            created_at: 0,
            updated_at: 0,
            dependencies: Vec::new(),
        }
    }

    fn agent(id: &str, name: &str) -> AgentListItem {
        AgentListItem {
            id: id.to_string(),
            name: name.to_string(),
            roles: Vec::new(),
            description: None,
            kind: "local".to_string(),
            model_provider_id: String::new(),
            status: 1,
            created_at: 0,
            runtime_state: 0,
        }
    }

    #[test]
    fn agent_ids_dedup_and_users_excluded() {
        let tasks = vec![
            task("t1", 1, "agt-a"),
            task("t2", 0, "usr-1"), // 用户 assignee 不展示
            task("t3", 1, "agt-a"), // 重复去重
            task("t4", 1, "agt-b"),
        ];
        // owner 不在任务集合：插队首；不传 owner：纯任务 assignee 口径
        assert_eq!(
            agent_ids_from_tasks(&tasks, Some("agt-c")),
            vec!["agt-c", "agt-a", "agt-b"]
        );
        assert_eq!(agent_ids_from_tasks(&tasks, None), vec!["agt-a", "agt-b"]);
    }

    #[test]
    fn agent_ids_empty_when_no_owner_and_no_tasks() {
        assert!(agent_ids_from_tasks(&[], None).is_empty());
        // 有 owner 无任务：owner 恒在列表（空态收敛为两者皆无）
        assert_eq!(agent_ids_from_tasks(&[], Some("agt-x")), vec!["agt-x"]);
    }

    #[test]
    fn agent_ids_owner_dedup_when_already_assignee() {
        // owner 已在任务集合：去重不重复（顺序即首现顺序，配合置顶排序生效）
        let tasks = vec![task("t1", 1, "agt-a"), task("t2", 1, "agt-b")];
        assert_eq!(
            agent_ids_from_tasks(&tasks, Some("agt-b")),
            vec!["agt-b", "agt-a"]
        );
    }

    #[test]
    fn sort_puts_owner_first_then_name_ascending() {
        // 名称用 ASCII 保证字典序期望值稳定（中文名按 Unicode 码点排序）
        let mut items = vec![agent("2", "Beta"), agent("1", "Alpha"), agent("3", "Gamma")];
        sort_project_agents(&mut items, Some("2"));
        assert_eq!(items[0].id, "2");
        assert_eq!(items[1].name, "Alpha");
        assert_eq!(items[2].name, "Gamma");
    }

    #[test]
    fn sort_without_owner_is_pure_name_order() {
        let mut items = vec![agent("2", "Beta"), agent("1", "Alpha")];
        sort_project_agents(&mut items, None);
        assert_eq!(items[0].name, "Alpha");
        assert_eq!(items[1].name, "Beta");
    }
}
