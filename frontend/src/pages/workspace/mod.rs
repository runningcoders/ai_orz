//! 工作台页面（驾驶舱）
//!
//! 三栏布局：左侧 Project 列表浮层 / 中间固定席位场 / 右侧 Agent 列表浮层
//! 顶部汇总状态条：项目数 / Agent 数 / 运行中项目 / 忙碌 Agent
//!
//! 场景层只渲染一种视图：**固定席位场**（`scene::SceneField`）。席位由常量表决定，
//! 实体状态变化只改变「谁在席上、长什么样」，不移动座位；点击席位进入该 Agent 的
//! 对话上下文（AgentDetail），点空白 / 空席回到全景（Global）。
//! 对话上下文由 `WorkspaceView` 决定（Global / ProjectDetail / AgentDetail /
//! TaskDetail），视图切换只改对话与标题，不再为关系图预取任务数据。
//!
//! 数据加载策略：
//! - 侧边栏：全量加载 projects + agents（轻量）
//! - 场景层：只吃 5 秒轮询的场景投影（Agent 语义状态）
//! - TaskDetail：只拉一次任务归属关系，用于解析项目会话与默认 @ 任务
//!
//! 底部游戏式横幅（MMORPG 风格，左右通透）：
//! - 左下角：当前对话上下文 / 选中 Agent 信息卡（名称 + 运行状态 + 角色标签 + 简介）
//! - 中间：对话框（消息区 + 输入行 + @ 提及浮层）；聚焦与否仅消息区展开高度不同，布局两态一致
//! - 视图联动（三种对话场景 + 一种锚定）：
//!   - Global = 无上下文的 1v1 私聊（后端兜底到前台接待）：跨所有项目上下文展示
//!     「我 ↔ 当前接待 Agent」的双向记录，退出项目上下文时之前聊过的话不消失
//!   - ProjectDetail = 项目会话：消息按 project_id 过滤，发给项目 owner（PMO）
//!   - AgentDetail = Agent 私聊：无项目域，发给该 Agent
//!   - TaskDetail = **项目会话锚定到某任务**：对话上下文与 ProjectDetail 完全一致
//!     （project_id + PMO 收件人，消息连续不割裂），额外做两件事 ——
//!     ① 发送时带 task_id：`messages` 表有该列，PMO 的 prompt 会收到 `【关联任务】`
//!     ② 进入视图时默认 @ 该任务（内容层提示，可一键摘除）
//!
//!   语义是「跟 PMO 说，由 PMO 转达给任务执行 Agent」，不对任务 Agent 做微操。
//! - @ 提及范围跟着对话上下文走（见 `MentionState::new(chat_project_id, reception_agent)`）：
//!   项目会话（ProjectDetail / TaskDetail）= 项目协作 Agent（打头，组织其余打
//!   「未在项目内」缀后）+ 项目内任务 + 项目（当前项目置顶打标）；全局 / Agent
//!   私聊没有项目域 = 组织全量 Agent（接待 Agent 置顶打「当前接待」）+ 全部项目，
//!   任务引导到项目下讨论。
//!
//! 结构拆分（P0）：
//! - `helpers.rs` 纯函数与常量（视图编码 / 对话上下文 / 消息归属）
//! - `hud.rs` 顶部状态栏与左右面板
//! - `dock.rs` 底部横幅
//! - `source.rs` 场景投影数据入口（`SceneSource`）
//!
//! 本文件只保留页面壳：状态、效应（图数据 / 会话 / SSE / 轮询 / 发送）与渲染编排。

use dioxus::prelude::*;
use dioxus_router::use_navigator;

use crate::Route;
use common::api::{
    GetReceptionAgentResponse, GetWorkspaceMetricsRequest, RuntimeModeRequest,
    RuntimeStatusRequest, WorkspaceMetricsResponse,
};

use crate::api::hr::{exit_reflex, get_reception_agent, get_runtime_status};
use crate::api::message::{load_latest_messages, load_older_messages, send_message_to_agent};
use crate::api::project::{list_project_tasks, query_tasks};
use crate::api::system::get_workspace_metrics;
use crate::components::mention_picker::{MentionCandidate, MentionState};
use crate::components::voice::VoicePanel;
use crate::components::workspace_graph::WorkspaceView;
use crate::hooks::use_attachments::{
    compose_outbound_content, is_voice_message_attachments, use_attachment_composer,
};
use crate::hooks::use_workspace_data::use_workspace_data;
use crate::layouts::app_layout::AppLayout;
use crate::store::auth::use_auth_state;
use crate::store::reflex_launch::{ReflexLaunchRequest, use_reflex_launch};
use crate::store::toast::use_toast;
use crate::utils::mention::MentionKind;
use crate::utils::{
    HISTORY_PAGE_SIZE, HISTORY_SCAN_MAX_PAGES, build_optimistic_user_msg,
    build_optimistic_voice_msg,
};
use common::api::{
    AgentListItem, MessageListItem, PaginationParams, SendMessageToAgentParams, TaskQueryRequest,
};
use common::api::{PresenceDims, SceneAttention, SceneEntity, SceneEntityKind};
use wasm_bindgen::{JsCast, closure::Closure};

mod dock;
mod feed;
mod helpers;
mod hud;
mod live_center;
mod presentation;
mod scene;
mod source;

use helpers::{
    EntryScene, RUNTIME_METRICS_WINDOW_MINUTES, TaskAnchorState, context_agent_filter,
    entry_scene_agent, entry_scene_from_query, filter_in_context, in_focus_scene_for_send,
    private_chat_participants, reflex_target_from_query, request_project_scope,
    resolve_chat_context, task_anchor_ready, task_send_block_reason, view_from_query,
    view_to_query, voice_panel_visible,
};
use scene::SceneField;
use scene::seats::SEAT_COUNT;
use source::{PollingSource, SCENE_POLL_MS, SceneSource};

/// 用侧栏 Agent 档案补一个场景实体（不在投影里时使用）
fn synthetic_agent(agent: &AgentListItem) -> SceneEntity {
    SceneEntity {
        id: agent.id.clone(),
        kind: SceneEntityKind::Agent,
        display_name: agent.name.clone(),
        dims: PresenceDims {
            category: presentation::category_for_runtime(agent.runtime_state),
            ..Default::default()
        },
        labels: Vec::new(),
        attention: SceneAttention::None,
        last_activity_at: 0,
    }
}

#[component]
pub fn Workspace(view: Option<String>) -> Element {
    let (sidebar_signal, _) = use_workspace_data();
    let navigator = use_navigator();
    let auth = use_auth_state();
    let mut current_view = use_signal(|| view_from_query(&view));

    // URL 单一事实源：路由 query 解析出的 view prop 回流进 current_view 镜像。
    // 写入侧（图节点点击 / 侧栏切换）只做 navigator.push（返回可逐级回退），
    // signal 统一由本守卫回流；值相等时 set 幂等，收敛无环。
    // use_reactive 把非响应式 prop 装进内部 signal：use_effect 只追踪闭包内的响应式
    // 读取，裸捕获 prop 的 effect 在 prop 变化时不会重跑——页内切换视图会失灵。
    //
    // ⚠️ 初始值必须是**首帧就按 URL 解析**（曾写死 `Global`）：写死会让首帧的
    // 会话上下文解析成默认对话，先拉一批前台接待的消息，等回流 effect 跑完再被
    // 覆盖。深链进 1v1（`?view=agent:<id>`）时表现为「进去先看到接待消息」。
    use_effect(use_reactive!(|view| {
        let url_view = view_from_query(&view);
        if current_view() != url_view {
            current_view.set(url_view);
        }
    }));
    let toast = use_toast();
    // 附件上传：与对话页共用同一套状态机（回形针 / 粘贴 / 拖放）
    let attachments = use_attachment_composer(toast);

    // 专注模式紧凑入口（?view=reflex:<id>）：投递启动请求，但已在专注时跳过。
    // ⚠️ 深链 ?view= 本质是「视图状态」（刷新/分享恢复），不是「主动进入专注」的动作。
    // 弹窗进入成功后会 navigate 到 reflex: 深链，若这里无条件弹窗，就会出现
    // 「刚进入专注 → 跳转 → 又弹一个『正在专注模式中，请先退出』」的重复弹窗。
    // 因此先查 get_runtime_status：已在专注模式就直接展示视图，不再投递；只有
    // 尚未进入时才弹启动窗（锁项目 / 选任务 / 留空新建）。
    // 主动入口（任务卡片 ⚡专注 / runtime_panel / 卡片三入口）各自投递，不依赖本 effect。
    // ⚠️ 曾有一个 `reflex_entry` 信号，记住「当前 URL 是不是 reflex 深链」，供
    // 「专注页切回常规时把 URL 改写为 agent:<id>」使用。该改写链已整条删除
    // （2026-12-12 裁定 3）：页内双向 toggle 删掉后，前端不再有任何地方能在专注页里
    // 把 mode 改回 standard ⇒ 它要防的「刚退出→刷新→又弹窗」路径本身已不存在。
    // 于是 `reflex_entry` 成了只写不读的死信号（clippy 不会报，`set` 算使用），一并删。
    let mut reflex_launch = use_reflex_launch();
    use_effect(use_reactive!(|view| {
        let target = reflex_target_from_query(&view);
        if let Some(aid) = target {
            spawn(async move {
                let already = get_runtime_status(RuntimeStatusRequest { id: aid.clone() })
                    .await
                    .map(|s| s.mode == "reflex")
                    .unwrap_or(false);
                if !already {
                    reflex_launch.set(Some(ReflexLaunchRequest::new(aid)));
                }
            });
        }
    }));

    // 场景聚焦：点击席位只切换「景深层」的对话对象，不改路由。
    // `effective_view` 是页面内所有对话相关推导的唯一入口：
    // 有聚焦席位 = 该 Agent 私聊；否则跟随路由视图。
    let focus_seat = use_signal(|| Option::<String>::None);
    let mut focus_seat_sig = focus_seat;
    // 最近一次非 Agent 的视图：退出 Agent 专注时回到这里（项目上下文不丢）
    let last_scene_view = use_signal(|| WorkspaceView::Global);
    let mut last_scene_sig = last_scene_view;
    use_effect(move || {
        let v = current_view.read().clone();
        if !matches!(v, WorkspaceView::AgentDetail(_)) {
            last_scene_sig.set(v);
        }
    });
    // 路由变化（侧栏导航 / 浏览器前进后退）优先于席位聚焦：焦点随 URL 一起复位，
    // 避免「地址已是项目会话，画面还停在某个 Agent 上」。
    use_effect(use_reactive!(|view| {
        let _ = view;
        focus_seat_sig.set(None);
    }));
    let effective_view = use_memo(move || match focus_seat() {
        Some(id) => WorkspaceView::AgentDetail(id),
        None => current_view(),
    });

    // 对话框状态
    let chat_messages = use_signal(Vec::<MessageListItem>::new);
    let chat_input = use_signal(String::new);
    // 正在回复的目标消息（1V1 / 对话页共用口径）：驱动输入区引用条 + 发送时携带 reply_to_id
    let reply_target = use_signal(|| Option::<MessageListItem>::None);
    let chat_focused = use_signal(|| false);
    let chat_is_typing = use_signal(|| false);
    let chat_project_id = use_signal(|| Option::<String>::None);
    let chat_task_id = use_signal(|| Option::<String>::None);
    let chat_to_agent_id = use_signal(|| Option::<String>::None);
    // 当前 URL 是否是专注场景入口（`reflex:<id>`）及其场景主体 Agent：
    // 只表示「场景」，不缓存绑定。发送专注消息时当场查运行时状态取权威绑定，
    // 避免缓存过期 / 异步查询未回 / 退出重进后宿主任务已更换。
    let focus_scene_agent = use_signal(|| Option::<String>::None);
    // 历史分页：是否还有更早的消息 / 是否正在上拉加载（滚到消息区顶部按
    // `before_timestamp` 续拉，因此「首屏 50 条」只是页大小，不是历史深度上限）
    let mut chat_has_more = use_signal(|| true);
    let chat_loading_older = use_signal(|| false);
    // 增量兜底轮询的游标（`created_at` 毫秒）。与列表里的最大时间戳分开记：
    // Agent 私聊的可见性收敛在前端（后端 to/from 是「或」），原始页里可能有大量
    // 不属于本视图的消息 —— 只按「列表最大值」推进会在这些消息上卡住不再前进。
    // 切换视图时置空，回落到列表最大值重新起算。
    let mut poll_cursor = use_signal(|| Option::<i64>::None);

    // 任务视图锚点（P0-6 三态：Loading / Failed / Ready{...}），由 TaskDetail 的
    // 图数据加载回填。用途：
    //   ① 把任务视图解析成「项目会话 + 该任务」或「游离任务 → task-only」（`resolve_chat_context`）
    //   ② 进入任务视图时默认 @ 该任务（见下方「任务视图锚定」effect）
    //   ③ 发送闸门：Loading / Failed 禁发（`task_send_block_reason`）
    let task_anchor = use_signal(TaskAnchorState::default);
    // 锚点查询的重试计数：Failed 时「重试」按钮 += 1 → 锚点 effect 重跑（重发 query_tasks）
    let anchor_retry = use_signal(|| 0u32);
    // 上一次由锚定 effect 自动写入输入框的**完整文本**，用于判断「内容是否仍是我写的」
    // —— 只有输入框为空、或内容与它完全一致时才允许覆盖，绝不碰用户正在输入的内容。
    let auto_mention = use_signal(|| Option::<String>::None);

    // 接待 Agent：默认对话（无项目域）@ 的「当前接待」置顶打标要用，挂载时拉一次。
    // 失败静默处理（@ 里只是少一个置顶项，发送时后端仍有兜底）。
    let mut reception_agent = use_signal(|| Option::<GetReceptionAgentResponse>::None);
    use_effect(move || {
        spawn(async move {
            if let Ok(resp) = get_reception_agent().await {
                reception_agent.set(Some(resp));
            }
        });
    });
    // 无上下文（Global）也是与当前接待 Agent 的 1v1：跨所有项目上下文拉取
    // 「我 ↔ 接待 Agent」的双向记录。派生 agent_id 供消息四条链路共用同一口径。
    let reception_agent_id =
        use_memo(move || reception_agent.read().as_ref().map(|r| r.agent_id.clone()));

    // @ 提及：与对话页（pages/message/chat.rs）共用同一套状态机（触发判定 / 候选加载 /
    // 键盘导航 / 已提及胶囊）。候选范围直接跟随对话上下文 chat_project_id：
    // - ProjectDetail / TaskDetail = 项目会话口径：项目协作 Agent + 项目内任务 + 项目
    //   （当前项目置顶打标，组织其余 Agent 打「未在项目内」缀后）
    // - Global / AgentDetail = 无项目域：组织全量 Agent（接待 Agent 置顶）+ 项目
    // 也就是说「@ 能选什么」不需要单独一套规则，视图切到哪儿就跟着哪儿。
    let mention = MentionState::new(chat_project_id, reception_agent);

    // 侧边栏红点提示：收到新消息但不在当前视图时，对应 project/agent 亮红点
    let project_unread = use_signal(std::collections::HashSet::<String>::new);
    let agent_unread = use_signal(std::collections::HashSet::<String>::new);

    // 顶栏聚合指标（单一端点，30 秒轮询；首帧到达前为 None，顶栏不渲染避免 0 闪现）
    //
    // 概览计数 + 运行态三色 + 模型/工具窗口读数 + 队列积压，全部出自同一份后端快照。
    let workspace_metrics = use_signal(|| Option::<WorkspaceMetricsResponse>::None);
    // 场景投影（5 秒轮询）：语义层给的「谁需要我」，驱动全景席位场。
    let scene_projection = use_signal(|| Option::<common::api::SceneProjectionResponse>::None);
    // 投影断流标记：任一轮询失败即置位，顶栏显式提示「数据陈旧」
    let scene_stale = use_signal(|| false);
    let runtime_filter = use_signal(|| None::<String>);
    // 左侧项目过滤：全部 / 进行中 / 已完成（与右侧 Agent 状态过滤同款）
    // 默认停在「进行中」：工作台关注的是正在推进的事，归档/已完成默认不占视野
    let project_status_filter = use_signal(|| Some(1));
    // 项目上下文成员：项目 id → (负责人 + 任务执行 Agent)。任务列表异步拉取一次。
    let project_agent_ids =
        use_signal(|| Option::<(String, std::collections::HashSet<String>)>::None);

    // HUD 悬浮面板折叠状态
    let project_panel_collapsed = use_signal(|| false);
    let agent_panel_collapsed = use_signal(|| false);

    let sidebar = sidebar_signal.read().clone();

    // 顶栏聚合指标轮询：30 秒间隔拉单一聚合端点，全部数字出自同一份快照。
    //
    // 注意：统计事件是批次刷盘，最近 1~2 分钟可能尚未落库，读数偏低属预期。
    use_future(move || {
        let mut workspace_metrics = workspace_metrics;
        async move {
            loop {
                let minutes = Some(RUNTIME_METRICS_WINDOW_MINUTES);
                if let Ok(resp) =
                    get_workspace_metrics(GetWorkspaceMetricsRequest { minutes }).await
                {
                    workspace_metrics.set(Some(resp));
                }
                gloo_timers::future::TimeoutFuture::new(30_000).await;
            }
        }
    });

    // 场景投影轮询：5 秒一次；页面不可见时跳过请求。
    // 表现层从投影快照直接推导过渡（颜色 / 高亮），不需要事件流。
    use_future(move || {
        let mut scene_projection = scene_projection;
        let mut scene_stale = scene_stale;
        async move {
            let mut source = PollingSource::new();
            loop {
                if !crate::utils::page_hidden() {
                    match source.poll().await {
                        Ok(projection) => {
                            scene_projection.set(Some(projection));
                            scene_stale.set(false);
                        }
                        Err(_) => scene_stale.set(true),
                    }
                }
                gloo_timers::future::TimeoutFuture::new(SCENE_POLL_MS).await;
            }
        }
    });

    // 任务视图锚点：席位场不消费图数据，只在 TaskDetail 拉一次任务归属关系。
    // 用途：① 把任务视图解析成「项目会话 + 该任务」（`resolve_chat_context`）
    //       ② 进入任务视图时默认 @ 该任务（见下方「任务视图锚定」effect）
    // 其余视图无需额外请求，对话上下文直接由侧边栏数据解析。
    use_effect(move || {
        let view = current_view.read().clone();
        let live_view = current_view;
        let toast = toast;
        let mut task_anchor = task_anchor;
        // 重试计数（Failed 的「重试」按钮 += 1）—— 读它让本 effect 重跑、重发 query_tasks
        let _retry = anchor_retry.read();

        let WorkspaceView::TaskDetail(tid) = view else {
            return;
        };
        // 进入 / 重试任务视图：锚点在途 → Loading（发送闸门据此禁发 + placeholder）
        task_anchor.set(TaskAnchorState::Loading);
        spawn(async move {
            let req = TaskQueryRequest {
                ids: Some(vec![tid.clone()]),
                pagination: PaginationParams::default(),
                ..Default::default()
            };
            match query_tasks(&req).await {
                Ok(page) => {
                    // 视图已切走：丢弃过期结果，避免旧任务锚点污染新会话
                    if live_view.read().clone() != WorkspaceView::TaskDetail(tid) {
                        return;
                    }
                    match page.items.into_iter().next() {
                        Some(task) => task_anchor.set(TaskAnchorState::ready_from_task(&task)),
                        // 查到空页（任务不存在 / 已删）：按失败处置，给重试出口，
                        // 不能永远停在 Loading（那会永久禁发）
                        None => task_anchor.set(TaskAnchorState::Failed),
                    }
                }
                Err(e) => {
                    toast.error(format!("获取 Task 失败: {}", e));
                    if live_view.read().clone() == WorkspaceView::TaskDetail(tid) {
                        task_anchor.set(TaskAnchorState::Failed);
                    }
                }
            }
        });
    });

    // 视图变化时重新加载对话消息 + 更新对话上下文
    {
        let mut chat_messages = chat_messages;
        let mut chat_project_id = chat_project_id;
        let mut chat_task_id = chat_task_id;
        let mut chat_to_agent_id = chat_to_agent_id;
        let mut reply_target = reply_target;
        // 侧栏数据每 30s 被轮询整包重写（use_workspace_data），本 effect 为解析
        // 项目 owner 订阅了它 ⇒ 每次轮询都会重跑。但对话上下文通常没变：若照旧
        // `chat_messages.set(visible)`，会丢掉用户上拉加载的历史，专注态还会跟着
        // `scroll_to_latest()`，表现为周期性「一抖、只剩最新几条」。
        // 只有上下文真正变化（切会话 / owner 变更 / 任务锚点回填）才重载。
        let last_chat_ctx = use_signal(|| {
            Option::<(
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )>::None
        });
        let mut last_chat_ctx = last_chat_ctx;

        use_effect(move || {
            let view = effective_view.read().clone();
            let sidebar_data = sidebar_signal.read().clone();
            // 任务锚点（TaskDetail 专用）：随图数据异步回填，回填后本 effect 自动重跑
            let anchor = task_anchor.read().clone();
            // 接待 Agent 异步加载：到位后 Global 的 1v1 过滤条件从 None 变为 Some，
            // 纳入上下文比对以触发一次重载（订阅本 signal 即会自动重跑本 effect）
            let reception_id = reception_agent_id.read().clone();

            // 计算新的对话上下文
            //
            // ⚠️ `AgentDetail` 不依赖侧栏数据（收件人就是 URL 里的 id），必须**提前**
            // 解析：此前整包解析被 `if let Some(data) = &sidebar_data` 门控，首屏
            // 侧栏未就绪时 aid 变成 None ⇒ `context_agent_filter` 跟着变 None ⇒
            // 消息按「默认对话」（前台接待）加载并显示。等侧栏到位虽会重载，但已经
            // 出现过一屏错会话；侧栏请求失败时则会一直停在错会话上。
            let (pid, tid, aid) = match &view {
                WorkspaceView::AgentDetail(aid) => (None, None, Some(aid.clone())),
                _ => match &sidebar_data {
                    Some(data) => resolve_chat_context(&view, data, &anchor),
                    None => (None, None, None),
                },
            };
            // 锚点是否就绪（TaskDetail：Ready 且 task_id 匹配；其余视图恒 true）
            let anchor_ready = task_anchor_ready(&view, &anchor);
            let ctx = (pid.clone(), tid.clone(), aid.clone(), reception_id.clone());
            if last_chat_ctx.peek().as_ref() == Some(&ctx) {
                return;
            }
            last_chat_ctx.set(Some(ctx));
            // 换会话 ⇒ 清掉上一条会话的回复引用（避免引用条跨会话残留）
            reply_target.set(None);

            // 任务视图的锚点未就绪（Loading / Failed / 旧锚点不匹配）时先不拉消息，
            // 否则会先闪一次「全组织最近 20 条」再被项目会话覆盖。
            // ⚠️ 不能用 `pid.is_none()` 判「未就绪」：游离任务（Ready 且 pid=None）
            // 是合法就绪态，必须继续走下面的加载与上下文写入。
            if matches!(view, WorkspaceView::TaskDetail(_)) && !anchor_ready {
                chat_project_id.set(None);
                chat_task_id.set(tid.clone());
                chat_to_agent_id.set(None);
                chat_messages.set(Vec::new());
                chat_has_more.set(false);
                poll_cursor.set(None);
                return;
            }

            chat_project_id.set(pid.clone());
            chat_task_id.set(tid.clone());
            chat_to_agent_id.set(aid.clone());
            // 换会话 ⇒ 游标重来（新旧项目的消息时间轴不可比）
            poll_cursor.set(None);

            // 加载首屏历史消息（页大小 HISTORY_PAGE_SIZE，更早的靠上拉续拉）
            let pid_clone = pid.clone();
            // 1V1 私聊（AgentDetail 点选 Agent / Global 前台接待 Agent）按人收窄，
            // 且跨所有项目上下文（见 `context_agent_filter` / `request_project_scope`）
            let agent_only = context_agent_filter(&view, aid.clone(), reception_id.as_deref());
            let req_pid = request_project_scope(agent_only.as_deref(), pid.as_deref());
            // 1V1 私聊：让后端在 SQL 层按双向参与者收窄（项目会话为 None）
            let participants =
                private_chat_participants(&view, agent_only.as_deref(), &auth.peek().user_id);
            spawn(async move {
                // 首屏也可能「整页都不可见」：Agent 私聊的可见性收敛在前端
                // （后端 to/from 是「或」关系），一页原始消息有可能被滤到一条不剩，
                // 那时页面既空白、又没有可滚动区域（滚动事件永远不会来）。
                // 因而沿用与上拉一致的策略：整页被滤空就继续往前翻，最多 N 页。
                let mut visible = Vec::new();
                let mut cursor: Option<i64> = None;
                let mut full_page = false;
                for _ in 0..HISTORY_SCAN_MAX_PAGES {
                    let req = common::api::ListMessagesRequest {
                        project_id: req_pid.clone(),
                        participants: participants.clone(),
                        before_timestamp: cursor,
                        limit: Some(HISTORY_PAGE_SIZE),
                        ..Default::default()
                    };
                    let resp = match if cursor.is_some() {
                        load_older_messages(req).await
                    } else {
                        load_latest_messages(req).await
                    } {
                        Ok(resp) => resp,
                        Err(_) => break,
                    };
                    // 满页 ⇒ 可能还有更早的（来源是 DESC，已由后端反转为 ASC）
                    full_page = resp.messages.len() >= HISTORY_PAGE_SIZE;
                    let next_cursor = resp.messages.first().map(|m| m.created_at);
                    visible = filter_in_context(
                        resp.messages,
                        pid_clone.as_deref(),
                        agent_only.as_deref(),
                        &auth.peek().user_id,
                    );
                    if !visible.is_empty() || !full_page {
                        break;
                    }
                    match next_cursor {
                        Some(ts) => cursor = Some(ts),
                        None => {
                            full_page = false;
                            break;
                        }
                    }
                }
                chat_messages.set(visible);
                chat_has_more.set(full_page);
                // 滚底由 ChatMessageList 自己的 use_effect 在 DOM 提交后完成。
                // ⚠️ 不要在这里 spawn + 固定延时调 scroll_to_latest：消息列表已是
                // 独立组件，专注态几十上百条富消息 16ms 渲染不完，拿到中间高度。
            });
        });
    }

    // 上拉加载更早的历史消息（滚到消息区顶部触发）
    //
    // `before_timestamp` 是**开区间**（后端取 `created_at < before`），所以用当前
    // 首条消息的时间戳做游标不会重复拉回同一条。
    // ⚠️ 1V1 私聊（Global / AgentDetail）已由 `participants` 在 SQL 层收窄成严格
    // 双向，正常不会整页被滤空；但 auth 尚未就绪等降级态仍可能由前端兜底过滤，
    // 所以保留「整页滤空就继续往前翻」最多 MAX_SCAN 页，避免滚动停滞。
    let load_older = move || {
        if !chat_has_more() || chat_loading_older() {
            return;
        }
        let pid = chat_project_id();
        let view = effective_view.read().clone();
        let reception_id = reception_agent_id.peek().clone();
        let agent_only = context_agent_filter(&view, chat_to_agent_id(), reception_id.as_deref());
        // 请求侧 project_id：与首屏同口径（1V1 私聊跨所有上下文，项目会话按项目）
        let req_pid = request_project_scope(agent_only.as_deref(), pid.as_deref());
        // 与首屏同口径：1V1 私聊按双向参与者收窄
        let participants =
            private_chat_participants(&view, agent_only.as_deref(), &auth.peek().user_id);
        let Some(mut before) = chat_messages.read().first().map(|m| m.created_at) else {
            return;
        };
        const MAX_SCAN_PAGES: usize = HISTORY_SCAN_MAX_PAGES;

        let mut chat_messages = chat_messages;
        let mut chat_has_more = chat_has_more;
        let mut chat_loading_older = chat_loading_older;
        chat_loading_older.set(true);
        spawn(async move {
            for _ in 0..MAX_SCAN_PAGES {
                let resp = match load_older_messages(common::api::ListMessagesRequest {
                    project_id: req_pid.clone(),
                    participants: participants.clone(),
                    before_timestamp: Some(before),
                    limit: Some(HISTORY_PAGE_SIZE),
                    ..Default::default()
                })
                .await
                {
                    Ok(resp) => resp,
                    Err(e) => {
                        toast.error(format!("加载更早消息失败: {e}"));
                        break;
                    }
                };

                let full_page = resp.messages.len() >= HISTORY_PAGE_SIZE;
                // 本页最早的时间戳（ASC 排序）→ 下一页的游标；先取再消费 messages
                let next_before = resp.messages.first().map(|m| m.created_at);
                let older = filter_in_context(
                    resp.messages,
                    pid.as_deref(),
                    agent_only.as_deref(),
                    &auth.peek().user_id,
                );

                let has_visible = !older.is_empty();
                if has_visible {
                    let mut current = chat_messages.write();
                    let mut merged = older;
                    merged.append(&mut current);
                    *current = merged;
                }

                // 不满页 ⇒ 到头了；否则用本页游标继续（整页被滤空时也要继续）
                if !full_page {
                    chat_has_more.set(false);
                    break;
                }
                if has_visible {
                    break;
                }
                match next_before {
                    Some(ts) => before = ts,
                    None => {
                        chat_has_more.set(false);
                        break;
                    }
                }
            }
            chat_loading_older.set(false);
        });
    };

    // 任务视图锚定：进入某任务视图时默认在输入框 @ 该任务（内容层提示，可一键摘除）。
    // 结构化通道由 `task_id` 承担（发送时随消息落库，PMO 的 prompt 带【关联任务】），
    // 这里补的是「人也能一眼看到当前在说哪个任务」。
    //
    // 只在「输入框为空」或「内容与上一次自动写入的完全一致」时才写入 —— 绝不打断用户输入。
    // 读输入用 peek（不订阅），否则每次打字都会重跑本 effect。
    {
        let mut chat_input = chat_input;
        let mut auto_mention = auto_mention;
        use_effect(move || {
            let TaskAnchorState::Ready {
                task_id: tid,
                title,
                ..
            } = task_anchor.read().clone()
            else {
                return;
            };
            // 仅当对话上下文确实停在该任务上才锚定（席位聚焦 / 图数据回填都可能滞后）
            let is_current =
                matches!(&*effective_view.read(), WorkspaceView::TaskDetail(v) if v == &tid);
            if !is_current {
                return;
            }

            let current = chat_input.peek().clone();
            let trimmed = current.trim();
            let is_mine = auto_mention.peek().as_deref().map(str::trim) == Some(trimmed);
            if !trimmed.is_empty() && !is_mine {
                return;
            }

            let item = MentionCandidate {
                kind: MentionKind::Task,
                id: tid.clone(),
                org: None,
                name: title.clone(),
                subtitle: String::new(),
                flag: None,
            };
            // 换任务时先摘掉上一轮自动写入的提及，避免残留或重复
            mention.reset_picked();
            let text = format!("{} ", mention.preset(item));
            auto_mention.set(Some(text.clone()));
            chat_input.set(text);
        });
    }

    // 实时消息：SSE + 可见时兜底轮询（过滤口径与首屏 / 上拉共用，详见 `feed.rs`）
    // P0-6 三态：轮询兜底的「锚点就绪」判据（喂给 feed；不能用 pid.is_none() 代替）
    let anchor_ready_for_feed = use_memo(move || {
        let anchor = task_anchor.read().clone();
        task_anchor_ready(&effective_view(), &anchor)
    });
    feed::use_message_feed(feed::MessageFeedSignals {
        messages: chat_messages,
        project_id: chat_project_id,
        task_id: chat_task_id,
        to_agent_id: chat_to_agent_id,
        reception_agent_id,
        poll_cursor,
        view: effective_view,
        anchor_ready: anchor_ready_for_feed,
        project_unread,
        agent_unread,
    });

    // 发送消息的信号触发器
    let send_trigger = use_signal(|| false);
    // P0-3：发送瞬间「是否专注场景」的判据来自路由 query。这里留一份当帧 view prop 的副本
    // —— use_effect 的闭包每次渲染都被 use_callback 替换，闭包里拿到的永远是最新那份。
    let view_query_for_send = view.clone();

    // 发送消息
    {
        let mut chat_input = chat_input;
        let mut chat_messages = chat_messages;
        let mut chat_is_typing = chat_is_typing;
        let mut send_trigger = send_trigger;
        let mut auto_mention = auto_mention;
        let mut reply_target = reply_target;
        let mut attachments = attachments;

        use_effect(move || {
            if !*send_trigger.read() {
                return;
            }
            send_trigger.set(false);

            let text = chat_input.read().trim().to_string();
            let pending = attachments.pending.peek().clone();
            if text.is_empty() && pending.is_empty() {
                return;
            }
            // 语音消息特化：待发送恰好只有一个语音附件时按 Audio 类型发送
            let is_voice_message = is_voice_message_attachments(&pending);

            // 当前视图快照（peek 不订阅）：P0-6 发送闸门与收件人判定共用
            let view_at_send = effective_view.peek().clone();
            // P0-6 三态闸门：TaskDetail 的锚点未就绪（Loading / Failed / 旧锚点不匹配）
            // 或游离任务没有 Agent 负责人时**绝不发送** —— 否则会拼出
            // 「task-only + to_agent_id=None」的请求，被后端兜底发给前台接待（半上下文）。
            let anchor_state = task_anchor.peek().clone();
            if let Some(reason) = task_send_block_reason(&view_at_send, &anchor_state) {
                toast.error(reason);
                return;
            }
            let view_pid = chat_project_id.read().clone();
            let view_tid = chat_task_id.read().clone();
            // 对话对象以当前视图为准（effect 同步可能滞后一帧，直接看视图不会
            // 把消息发给上一个 Agent）；非 AgentDetail 视图沿用上下文里的收件人。
            let view_agent = match &view_at_send {
                WorkspaceView::AgentDetail(id) => Some(id.clone()),
                _ => None,
            };
            let aid = view_agent.or_else(|| chat_to_agent_id.read().clone());
            // P0-3：专注场景判定改由 `view` 路由 query **同步派生**（不再经
            // `focus_scene_agent` 信号二传——它由 use_effect 后置赋值，进专注第一帧
            // 可能仍为 None，会被误判成「不在专注」而丢上下文落常规通路）。
            let in_focus_scene = in_focus_scene_for_send(&view_query_for_send, aid.as_deref());
            let text_snapshot = text.clone();
            let pending_snapshot = pending.clone();
            // 回复目标：本次发送携带 reply_to_id（引用条已清空则不带）
            let reply_to_id = reply_target.peek().as_ref().map(|m| m.message_id.clone());
            // 附件引用在请求侧写进正文，attachment_ids 同时带给后端做归属校验
            let composed = compose_outbound_content(&text, &pending);
            // 上下文：
            // - 专注场景：一律取当前专注绑定 `(project_id, task_id)` 且必须成对。
            //   发送瞬间在下方现查运行时状态（不信过期缓存）；正文 `@项目/@任务`
            //   只作内容提及不改道——专注通路只处理绑定上下文，@ 切走会让消息
            //   脱离专注会话。进入专注后只要未退出，新消息必须落专注上下文：
            //   状态查询失败 / 绑定不完整时**中止发送并保留草稿**（不降级为无上下文，
            //   否则会落进默认对话）；查询成功且运行时已非 reflex（已退出）才按普通消息发。
            // - 非专注场景：视图自带上下文随请求带上；缺失时（如 1v1 默认对话）
            //   留给后端按正文 `@` 解析。
            let (pid, tid) = if in_focus_scene {
                (None, None)
            } else {
                (view_pid, view_tid)
            };
            let attachment_ids: Vec<String> = pending.iter().map(|a| a.id.clone()).collect();
            let attachment_ids_opt = (!attachment_ids.is_empty()).then_some(attachment_ids);

            // 乐观消息的回复指向快照（reply_to_id 本体已 move 进请求）
            let reply_to_id_snapshot = reply_to_id.clone();
            spawn(async move {
                // 专注场景：绑定以运行时状态为准，发送瞬间现查（避免绑定缓存过期 /
                // 刚进入尚未返回 / 退出后重进宿主任务已更换），必须成对才携带。
                let (pid, tid) = if in_focus_scene {
                    match get_runtime_status(RuntimeStatusRequest {
                        id: aid.clone().unwrap_or_default(),
                    })
                    .await
                    {
                        Ok(rt) if rt.mode == "reflex" => {
                            let project = rt.project_id.filter(|v| !v.trim().is_empty());
                            let task = rt.task_id.filter(|v| !v.trim().is_empty());
                            match (project, task) {
                                (Some(p), Some(t)) => (Some(p), Some(t)),
                                _ => {
                                    toast.error("专注上下文不完整，消息未发送，请重试");
                                    return;
                                }
                            }
                        }
                        // 运行时已不在 reflex：专注已从其他入口退出。
                        // P0-1 / F1：先清掉 URL 的 `reflex:` 场景后缀（回 `agent:<id>`），
                        // 再按常规路径发 —— 不清的话 URL 会一直停在 reflex: 深链，
                        // 后续刷新/发送还会回到「专注场景」分支。
                        Ok(_) => {
                            if let Some(aid) = aid.clone() {
                                navigator.replace(Route::Workspace {
                                    view: Some(format!("agent:{aid}")),
                                });
                            }
                            (None, None)
                        }
                        Err(_) => {
                            toast.error("无法确认专注状态，消息未发送，请重试");
                            return;
                        }
                    }
                } else {
                    (pid, tid)
                };

                // 状态判定通过后才清空输入并启动发送（中止时草稿原样保留）
                chat_input.set(String::new());
                attachments.pending.set(Vec::new());
                reply_target.set(None);
                // 提及已随正文一起发出，「已提及」记录只服务于本次输入；
                // 锚定记录一并清空，否则下次会自动复用上一次的判定基准
                mention.reset_picked();
                auto_mention.set(None);
                chat_is_typing.set(true);
                {
                    let mut chat_is_typing = chat_is_typing;
                    // 一次性延时复位：用 callback::Timeout + forget() 泄露安全，
                    // 避免 spawn + TimeoutFuture 在组件卸载时 drop 触发 "closure invoked recursively or after being dropped"。
                    gloo_timers::callback::Timeout::new(60_000, move || {
                        chat_is_typing.set(false);
                    })
                    .forget();
                }
                let req = SendMessageToAgentParams {
                    to_agent_id: aid.clone(),
                    content: composed.clone(),
                    project_id: pid.clone(),
                    task_id: tid.clone(),
                    reply_to_id,
                    attachment_ids: attachment_ids_opt,
                    notify_only: None,
                    voice_message: is_voice_message.then_some(true),
                };

                match send_message_to_agent(req).await {
                    Ok(resp) => {
                        // 用响应里的真实 message_id 覆盖 tmp_ ID（与 chat / agent_detail
                        // 同口径）：否则 Agent 回复的 reply_to_id 在本地查不到目标，
                        // 引用块不渲染；SSE 去重也只能退化成按 content 比对。
                        let mut user_msg = if is_voice_message {
                            build_optimistic_voice_msg(composed, pid, tid, aid)
                        } else {
                            build_optimistic_user_msg(composed, pid, tid, aid)
                        };
                        user_msg.message_id = resp.message_id;
                        user_msg.reply_to_id = reply_to_id_snapshot;
                        chat_messages.write().push(user_msg);
                        // 自己发的消息：展开态或专注态无条件回到底部
                        if *chat_focused.peek()
                            || matches!(&*effective_view.peek(), WorkspaceView::AgentDetail(_))
                        {
                            gloo_timers::future::TimeoutFuture::new(16).await;
                            dock::scroll_to_latest();
                        }
                    }
                    Err(e) => {
                        chat_input.set(text_snapshot);
                        attachments.pending.set(pending_snapshot);
                        toast.error(format!("发送消息失败: {}", e));
                        chat_is_typing.set(false);
                    }
                }
            });
        });
    }

    // 项目上下文：工位场只保留该项目成员（负责人 + 任务执行 Agent）
    {
        let mut project_agent_ids = project_agent_ids;
        use_effect(move || {
            let view = effective_view.read().clone();
            let sidebar = sidebar_signal.read().clone();
            let WorkspaceView::ProjectDetail(pid) = view else {
                // Agent 专注是项目的子场景：保留成员集合，退出时不闪「只剩负责人」
                // （回到项目后本 effect 仍会重跑并刷新，这里只负责过渡平滑）
                if !matches!(view, WorkspaceView::AgentDetail(_)) {
                    project_agent_ids.set(None);
                }
                return;
            };
            let owner = sidebar
                .as_ref()
                .and_then(|d| d.projects.iter().find(|p| p.id == pid))
                .and_then(|p| p.owner_agent_id.clone());
            spawn(async move {
                let mut ids = std::collections::HashSet::new();
                if let Some(owner) = owner {
                    ids.insert(owner);
                }
                if let Ok(resp) = list_project_tasks(&pid).await {
                    for task in resp.tasks {
                        // AssigneeType::Agent == 1
                        if task.assignee_type == 1 && !task.assignee_id.is_empty() {
                            ids.insert(task.assignee_id);
                        }
                    }
                }
                // 切换守卫：项目已换则不写回过期结果
                if matches!(&*effective_view.peek(), WorkspaceView::ProjectDetail(current) if current == &pid)
                {
                    project_agent_ids.set(Some((pid, ids)));
                }
            });
        });
    }

    // 展开对话框时定位到最新消息：收起态高度不足以滚动（scrollTop 恒为 0），
    // 展开后若不主动滚动，会停在当前加载的最早一条上。
    {
        let mut was_focused = use_signal(|| false);
        use_effect(move || {
            let focused = *chat_focused.read();
            // Agent 专注是全屏聊天：同样需要「打开即最新」
            let agent_view = matches!(&*effective_view.read(), WorkspaceView::AgentDetail(_));
            let active = focused || agent_view;
            let expanded = active && !*was_focused.peek();
            was_focused.set(active);
            if expanded {
                spawn(async move {
                    // 等一帧：展开后的高度与新消息要先生效
                    gloo_timers::future::TimeoutFuture::new(16).await;
                    dock::scroll_to_latest();
                });
            }
        });
    }

    // 底部横幅的上下文：视图、标题、选中 Agent、是否展示收件人
    let dock_view = effective_view.read().clone();
    // Agent 专注：整块铺满，隐藏 HUD 与侧栏，只留聊天 + 预览
    let agent_focus = matches!(&dock_view, WorkspaceView::AgentDetail(_));
    // 专注浮层的轮询目标：浮层自己维护运行时循环，这里只告诉它「盯谁」。
    // 不用 selected_agent（依赖侧栏档案是否加载到），避免深链时轮询被拖住。
    let focus_agent_id = match &dock_view {
        WorkspaceView::AgentDetail(aid) => Some(aid.clone()),
        _ => None,
    };
    // === 语音场景（F1-2）：面板跟**场景主体**，不跟视图主体 ===
    //
    // 场景只由入口 URL 前缀决定（`agent:` / `call:` / `reflex:`），从 `view` prop 派生，
    // **不引入 Signal**：场景是入口那一刻的事实，不是可累积的页面状态。
    //
    // 为什么不用 Signal 双写（上一轮曾打算这么做）：席位聚焦**不 push 路由**
    // （`on_scene_select` 只 `focus_seat.set`），其余 4 处 push 里 3 处推的是
    // `last_scene_view`（`last_scene_view` 的守卫保证它只存非 AgentDetail 视图），
    // 第 4 处是即将删除的 `on_exited_reflex` ⇒ 不存在「专注页里把 URL 冲成 agent:」
    // 的路径。给不存在的问题加第二真相源，等于制造一个必然会漂移的副本。
    //
    // 席位聚焦的边界（重申）：席位只换对话对象，不改场景；面板跟场景主体不跟视图主体
    // ——否则等于给一个从没进过该场景的 Agent 画它的专属能力。
    // 点 a2 席位时面板隐藏、点回 a1 立刻恢复（URL 从未变动），状态可恢复而非被销毁。
    let entry_scene = entry_scene_from_query(&view);
    let scene_agent = entry_scene_agent(&view);
    // 场景入口（`reflex:<id>`）→ 专注场景主体同步到信号，供发送 effect 判定
    // 「本次消息是否属于专注场景」。不在这里缓存绑定：发送时才查运行时状态取
    // 当下权威绑定，避免缓存过期 / 异步查询未回 / 重进后宿主任务已更换。
    // ⚠️ 这里只是 `view` prop 的响应式派生（推送侧），场景真相源仍只有 URL 一处。
    {
        let mut focus_scene_agent = focus_scene_agent;
        use_effect(use_reactive!(|view| {
            let subject = if entry_scene_from_query(&view) == EntryScene::Focus {
                entry_scene_agent(&view).map(str::to_string)
            } else {
                None
            };
            if focus_scene_agent.peek().as_ref() != subject.as_ref() {
                focus_scene_agent.set(subject);
            }
        }));
    }
    let agent_voice_scene =
        voice_panel_visible(entry_scene, scene_agent, focus_agent_id.as_deref());
    // Agent 之间也会互相说话，气泡头部拼出接收方（复用正文 @ 提及的 chip
    // 写法），配合旁观消息降透明度，一眼看清谁在跟谁聊。
    // 专注态与群聊视图都需要；只有默认 1:1 对话收件人显然，不重复展示。
    let show_receiver = matches!(
        dock_view,
        WorkspaceView::ProjectDetail(_)
            | WorkspaceView::TaskDetail(_)
            | WorkspaceView::AgentDetail(_)
    );
    let chat_title: String = match &dock_view {
        WorkspaceView::Global => "默认对话".to_string(),
        WorkspaceView::ProjectDetail(pid) => {
            let name = sidebar
                .as_ref()
                .and_then(|d| d.projects.iter().find(|p| &p.id == pid))
                .map(|p| p.name.as_str())
                .unwrap_or("项目对话");
            format!("{} · 项目对话", name)
        }
        WorkspaceView::AgentDetail(aid) => {
            let name = sidebar
                .as_ref()
                .and_then(|d| d.agents.iter().find(|a| &a.id == aid))
                .map(|a| a.name.as_str())
                .unwrap_or("Agent");
            format!("{} · Agent 对话", name)
        }
        WorkspaceView::TaskDetail(tid) => {
            // 有就绪锚点用真实标题（更可读），否则退回 ID 前 8 位
            match task_anchor() {
                TaskAnchorState::Ready { task_id, title, .. } if task_id == *tid => {
                    format!("{} · 项目对话", title)
                }
                _ => format!("任务 {} · 对话", &tid[..tid.len().min(8)]),
            }
        }
    };
    // 左下角信息卡：AgentDetail 视图展示选中 Agent；其余视图展示对话上下文
    let selected_agent = match &dock_view {
        WorkspaceView::AgentDetail(aid) => sidebar
            .as_ref()
            .and_then(|d| d.agents.iter().find(|a| &a.id == aid))
            .cloned(),
        _ => None,
    };
    // P0-6 发送闸门（三态锚点）：TaskDetail 锚点未就绪（Loading / Failed / 旧锚点不匹配）
    // → 禁用输入区 + placeholder 显示原因；Failed 另给「重试」入口（重锚 → 重发 query_tasks）。
    // 其余视图恒 None（私聊前端直带 / 项目页 owner 派生现状不变）。
    let anchor_state_for_dock = task_anchor.read().clone();
    let chat_blocked_reason = task_send_block_reason(&dock_view, &anchor_state_for_dock);
    let on_retry_anchor: Option<EventHandler<()>> = if matches!(
        (&dock_view, &anchor_state_for_dock),
        (WorkspaceView::TaskDetail(_), TaskAnchorState::Failed)
    ) {
        Some(EventHandler::new(move |_: ()| {
            let mut anchor_retry = anchor_retry;
            let next = *anchor_retry.peek() + 1;
            anchor_retry.set(next);
        }))
    } else {
        None
    };
    let on_load_older = Callback::new(move |_: ()| load_older());
    let on_navigate = Callback::new(move |v: WorkspaceView| {
        // 显式导航优先：清掉席位聚焦，让对话跟随路由
        focus_seat_sig.set(None);
        navigator.push(Route::Workspace {
            view: view_to_query(&v),
        });
    });
    // 退出 Agent 专注：席位聚焦先清焦点；路由进入的回最近一次场景视图
    let on_exit_focus = Callback::new(move |_: ()| {
        if focus_seat.peek().is_some() {
            focus_seat_sig.set(None);
            return;
        }
        let target = last_scene_view.peek().clone();
        navigator.push(Route::Workspace {
            view: view_to_query(&target),
        });
    });
    // 1V1 页标题行的场景快捷入口（对齐个人名片上的 ⚡ 专注 / ☎ 通话）：
    // 只做导航，**不写任何本地模式状态** —— 场景仍由入口 URL 唯一决定。
    //
    // - 进入专注 = 跳 `reflex:<id>`：与名片入口同一条路（上面的 reflex effect 先查
    //   运行时状态，未在专注时才弹统一启动窗；已在专注则直接展示视图，不重复弹窗）。
    // - 进入通话 = 跳 `call:<id>`：语音面板挂在输入区，场景由前缀定。
    // - 退出 = 回 `agent:<id>`：专注先调 `exit_reflex` 清状态位；通话**无条件**补发
    //   `POST /api/v1/voice/call/end`（后端 `end_call` → `exit_reflex_impl` 幂等）
    //   —— 不再只依赖 `VoicePanel` 卸载 `use_drop` + `begin_hang_up()`（仅 Connected
    //   才 true）：面板定格时卸载钩子可能拿不到借用，且 Dialing 期也不该残留 reflex。
    //   用 `replace` 而非 `push`：否则「退出 → 浏览器后退」会退回 `reflex:` 深链，
    //   被 reflex effect 立刻再弹一次启动窗。
    let scene_mode_agent = focus_agent_id.clone();
    let on_scene_mode = Callback::new(move |action: dock::SceneModeAction| {
        let Some(aid) = scene_mode_agent.clone() else {
            return;
        };
        let message_view = || Route::Workspace {
            view: Some(format!("agent:{aid}")),
        };
        match action {
            dock::SceneModeAction::EnterFocus => {
                if matches!(entry_scene, EntryScene::Focus) {
                    // URL 还停在 reflex: 深链但运行时已退出专注（面板按钮已回落为
                    // 「进入专注」）：同值 push 不触发 view 变化，直接打开统一启动窗。
                    reflex_launch.set(Some(ReflexLaunchRequest::new(aid.clone())));
                } else {
                    navigator.push(Route::Workspace {
                        view: Some(format!("reflex:{aid}")),
                    });
                }
            }
            dock::SceneModeAction::EnterCall => {
                navigator.push(Route::Workspace {
                    view: Some(format!("call:{aid}")),
                });
            }
            dock::SceneModeAction::ExitFocus => {
                let exit_id = aid.clone();
                spawn(async move {
                    match exit_reflex(RuntimeModeRequest {
                        id: exit_id,
                        ..Default::default()
                    })
                    .await
                    {
                        Ok(resp) => toast.success(&resp.message),
                        Err(e) => toast.error(format!("退出专注模式失败: {}", e)),
                    }
                });
                navigator.replace(message_view());
            }
            dock::SceneModeAction::ExitCall => {
                // 退出通话 = 先挂断再离场（A4）：**无条件**发 `/call/end` —— 后端
                // `end_call` 幂等（不在 reflex 也返回 Ok），成功即退出 reflex 会话；
                // 不依赖 `VoicePanel::use_drop` 那条脆链（它要过 `begin_hang_up()`
                // 的 Connected 判据，面板定格 / Dialing 期都不生效）。
                // 用 `spawn_local` 而非 dioxus `spawn`：`spawn` 随组件 scope 取消，
                // 而本回调紧接着 `navigator.replace()` 会让页面切视图。
                let exit_id = aid.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    if let Err(e) = crate::components::voice::call::http_call_end(&exit_id).await {
                        tracing::warn!(error = ?e, "退出通话场景时通知后端结束通话失败");
                    }
                });
                navigator.replace(message_view());
            }
        }
    });
    // 被动退出自愈（P0-1 / F1）：Agent 自己退出专注 / 从别的入口被退出后，
    // 入口 URL 还停在 `reflex:<id>`。dock 的 5s 轮询见到「进过 reflex 又退回常规」
    // 时上报到这里 —— 清掉场景后缀，回消息场景（`agent:<id>`）。
    // 用 replace 而非 push：否则「后退」会退回 reflex: 深链再弹一次启动窗。
    // 取场景主体（`entry_scene_agent`，既接受 reflex: 也接受 call:，非场景入口
    // 返回 None → 不动作，防错误清掉非场景 URL）。
    // ⚠️ 场景主体必须镜像进信号、回调里现读：这个回调由 dock 的长生命周期轮询
    // future 调用（FocusScenePanel 的 use_future 只在挂载首帧捕获一次 prop），
    // 渲染期捕获的 `view` 是**首帧那份**，换 Agent / 换场景后会读到旧值。
    let mut scene_stale_agent = use_signal(|| entry_scene_agent(&view).map(str::to_string));
    use_effect(use_reactive!(|view| {
        let next = entry_scene_agent(&view).map(str::to_string);
        if *scene_stale_agent.peek() != next {
            scene_stale_agent.set(next);
        }
    }));
    let on_scene_stale = Callback::new(move |_: ()| {
        // 轮询盯的是视图主体（dock_view）：席位聚焦时它是席位 Agent，不是场景主体。
        // 两者不一致时，它退出 reflex 不代表这个 URL 的场景已失效 → 不据此清后缀。
        if let Some(seat) = focus_seat.peek().as_ref()
            && Some(seat.as_str()) != scene_stale_agent.peek().as_deref()
        {
            return;
        }
        let Some(aid) = scene_stale_agent.peek().clone() else {
            return;
        };
        navigator.replace(Route::Workspace {
            view: Some(format!("agent:{aid}")),
        });
    });
    // 席位场点击 → 就地聚焦该 Agent（对话在底部横幅完成，不跳路由）；
    // 点空白 / 空席 → 退出聚焦回到全景
    let mut agent_unread = agent_unread;
    let on_scene_select = Callback::new(move |id: Option<String>| match id {
        Some(id) => {
            // 打开对话即视为已读：红点与席位聚焦保持一致
            agent_unread.write().remove(&id);
            focus_seat_sig.set(Some(id));
        }
        None => {
            focus_seat_sig.set(None);
            // 路由停在 AgentDetail（深链 / 侧栏进入）时，点空白回到进入前的场景，
            // 与 Esc / ✕ 的退出目标保持一致（而不是无条件回全局）
            if matches!(&*current_view.peek(), WorkspaceView::AgentDetail(_)) {
                let target = last_scene_view.peek().clone();
                navigator.push(Route::Workspace {
                    view: view_to_query(&target),
                });
            }
        }
    });
    // Esc 退出聚焦：先清席位聚焦；路由停在 AgentDetail 时回到全景。
    // 监听挂在 document 上（页面级快捷键），卸载时移除，避免误触发已销毁的作用域。
    {
        #[allow(clippy::type_complexity)]
        let mut esc_listener = use_signal(|| {
            Option::<(
                web_sys::Document,
                Closure<dyn FnMut(web_sys::KeyboardEvent)>,
            )>::None
        });
        let mut focus_seat = focus_seat;
        use_effect(move || {
            let Some(window) = web_sys::window() else {
                return;
            };
            let Some(document) = window.document() else {
                return;
            };
            let cb = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
                move |evt: web_sys::KeyboardEvent| {
                    if evt.key() != "Escape" {
                        return;
                    }
                    if focus_seat.peek().is_some() {
                        focus_seat.set(None);
                    } else if matches!(&*current_view.peek(), WorkspaceView::AgentDetail(_)) {
                        let target = last_scene_view.peek().clone();
                        navigator.push(Route::Workspace {
                            view: view_to_query(&target),
                        });
                    }
                },
            );
            let _ =
                document.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
            esc_listener.set(Some((document, cb)));
        });
        use_drop(move || {
            if let Some((document, cb)) = esc_listener.take() {
                let _ = document
                    .remove_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
            }
        });
    }
    // 席位场：所有视图共用同一张「现场」，聚焦时高亮并推进镜头
    let scene_selected = match &dock_view {
        WorkspaceView::AgentDetail(aid) => Some(aid.clone()),
        _ => None,
    };
    let scene_entities = {
        let mut entities = scene_projection
            .read()
            .as_ref()
            .map(|p| p.entities.clone())
            .unwrap_or_default();

        // 项目上下文：工位场只留该项目成员（负责人 + 任务执行 Agent）
        if let WorkspaceView::ProjectDetail(pid) = &dock_view {
            let owner = sidebar
                .as_ref()
                .and_then(|d| d.projects.iter().find(|p| &p.id == pid))
                .and_then(|p| p.owner_agent_id.clone());
            let mut ids: std::collections::HashSet<String> = match project_agent_ids.read().clone()
            {
                Some((cached_pid, ids)) if &cached_pid == pid => ids,
                _ => std::collections::HashSet::new(),
            };
            if let Some(owner) = &owner {
                ids.insert(owner.clone());
            }
            entities.retain(|e| ids.contains(&e.id));

            // 不在全局投影里的成员（多数 Idle Agent 不在前 8）就地补位
            let mut wanted: Vec<String> = owner.iter().cloned().collect();
            for id in &ids {
                if !wanted.contains(id) {
                    wanted.push(id.clone());
                }
            }
            for id in wanted {
                if entities.iter().any(|e| e.id == id) {
                    continue;
                }
                if let Some(agent) = sidebar
                    .as_ref()
                    .and_then(|d| d.agents.iter().find(|a| a.id == id))
                {
                    entities.push(synthetic_agent(agent));
                }
            }
            if let Some(owner) = &owner {
                entities.sort_by_key(|e| if &e.id == owner { 0 } else { 1 });
            }
            entities.truncate(SEAT_COUNT);
        }

        // 投影按关注度截断到 8 席，选中的 Agent 可能不在其中。
        // 补一位「被选中的人」并挤掉排名最后的一位，保证点谁谁在场上。
        if let Some(aid) = &scene_selected
            && !entities.iter().any(|e| &e.id == aid)
            && let Some(agent) = sidebar
                .as_ref()
                .and_then(|d| d.agents.iter().find(|a| &a.id == aid))
        {
            if entities.len() >= SEAT_COUNT {
                entities.pop();
            }
            entities.push(synthetic_agent(agent));
        }
        entities
    };

    // === 语音面板：通话场景占住**输入区位置**，不再右上浮层 ===
    //
    // 设计口径（AMan 2026-12-14）：语音是文字输入的另一种形式，二者互斥地
    // 占据同一块输入区。此前通话面板浮在 `right-4 top-4 z-40`，与左下输入区
    // 割裂且要抬层级躲 focus 全屏层；现在注入 `dock` 的输入区 slot
    // （见 `bottom_dock` 的 `call_composer` 参数），布局自然统一，也不再需要
    // z-40 层级补偿。
    //
    // 只从本文件引用 `<VoicePanel />` 组件，**不直接引用任何 Web Audio /
    // 音频设备 API** —— 判据 P7 的 grep 在本文件对音频 API 零命中（详情与
    // 接线全部收在 `components/voice/` 内）。
    //
    // ⚠️ 判据是 `agent_voice_scene`（场景 + 场景主体）而非 `agent_focus`，
    // 与旧挂载点同口径；`embedded: true` 让面板用输入区外观（撑满、去阴影）。
    // 通话结束回调捕获的场景主体（owned）：闭包必须是 'static，不能借 `view`。
    let call_ended_agent = scene_agent.unwrap_or_default().to_string();
    let call_composer = if agent_voice_scene {
        // 场景主体 == 视图主体（`voice_panel_visible` 第 3 条已保证），故用
        // `scene_agent` 而非 `focus_agent_id`：语音「说给谁」由入口定。
        // `agent_voice_scene` 为真已蕴含 `scene_agent.is_some()`，兜底空串
        // 只为让编译器满意——这条路径到不了空值。
        Some(rsx! {
            VoicePanel {
                agent_id: scene_agent.unwrap_or_default().to_string(),
                // 「任务 xxx」点击跳转：本组件不碰路由类型，由页面壳包装。
                on_navigate: Some(EventHandler::new(move |task_id: String| {
                    navigator.push(Route::Workspace {
                        view: view_to_query(&WorkspaceView::TaskDetail(task_id)),
                    });
                })),
                // 通话结束（挂断 / WS 断线 / 停止语音）→ 清掉 URL 的 `call:` 场景后缀
                // （P0-1 / F1；只 replace 不 reload，草稿与 last_scene_view 不动）。
                on_call_ended: Some(EventHandler::new(move |_: ()| {
                    navigator.replace(Route::Workspace {
                        view: Some(format!("agent:{call_ended_agent}")),
                    });
                })),
                embedded: true,
            }
        })
    } else {
        None
    };

    rsx! {
        AppLayout {
            // 修复：原写法 `relative h-full w-full overflow-hidden` 在 `AppLayout` 的
            // `min-h-screen flex flex-col` + main `flex-1` 父容器下，`h-full` 因为父
            // 高度 `min-height:100vh` + `height:auto` 对子级百分比解析为不定（definite
            // size）而坍塌为 0，导致该 div 内部所有 `absolute inset-0` 子元素（关系图
            // 全屏背景 / HUD 面板 / 加载遮罩）被 `overflow-hidden` 裁掉，页面整片空白。
            // 改用 `absolute inset-0`：锚定到 `position:relative` 的 main，绕过百分比
            // 高度解析、必然填满 `100vh - navbar` 区域（main 由 flex-1 保证该高度）。
            // 场景层同样用 `absolute inset-0` 铺满，不依赖 `h-full`。
            div { class: "absolute inset-0 overflow-hidden",
                // === 场景层：固定席位场（所有视图共用，不随数据重排移动座位） ===
                div { class: "absolute inset-0 z-0",
                    SceneField {
                        entities: scene_entities.clone(),
                        selected: scene_selected,
                        on_select: on_scene_select,
                    }
                }

                // Agent 专注时隐藏 HUD 与侧栏，屏蔽杂音
                if !agent_focus {
                    // === 顶部状态栏（玻璃，悬浮顶部） ===
                    {hud::top_bar(workspace_metrics, scene_projection, scene_stale)}

                    // === 左侧项目面板（玻璃，悬浮左，可折叠） ===
                    if let Some(d) = sidebar.as_ref() {
                        {hud::project_panel(
                            d.projects.clone(),
                            dock_view.clone(),
                            project_panel_collapsed,
                            project_status_filter,
                            project_unread,
                            on_navigate,
                        )}
                    }

                    // === 右侧 Agent 面板（玻璃，悬浮右，可折叠 + 状态过滤） ===
                    if let Some(d) = sidebar.as_ref() {
                        {hud::agent_panel(
                            d.agents.clone(),
                            dock_view.clone(),
                            agent_panel_collapsed,
                            runtime_filter,
                            agent_unread,
                            on_navigate,
                        )}
                    }
                }

                // 语音面板已在 rsx! 之前构造成 `call_composer`（输入区 slot），
                // 作为末位实参传给下面的 `bottom_dock`。

                // === 底部横幅（MMORPG 式：左下 Agent 卡 / 中间对话框 / 右下预留，左右通透） ===
                //
                // 末位实参是 `call_composer`（通话场景注入面板占住输入区；其余为 None
                // 画文字输入框）。判据仍是「场景是不是 Call」，`focus` 实参
                // **保持 `agent_focus` 原样**（布局档位不动）。
                {dock::bottom_dock(
                    chat_title,
                    selected_agent,
                    show_receiver,
                    agent_focus,
                    entry_scene,
                    on_scene_mode,
                    on_exit_focus,
                    on_scene_stale,
                    chat_messages,
                    chat_focused,
                    chat_is_typing,
                    chat_input,
                    chat_project_id,
                    attachments,
                    mention,
                    auto_mention,
                    send_trigger,
                    reply_target,
                    on_load_older,
                    focus_agent_id,
                    call_composer,
                    chat_blocked_reason,
                    on_retry_anchor,
                )}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::helpers::{view_from_query, view_to_query};
    use crate::components::workspace_graph::WorkspaceView;

    #[test]
    fn view_query_round_trip_preserves_all_variants() {
        let views = vec![
            WorkspaceView::Global,
            WorkspaceView::ProjectDetail("prj-01".to_string()),
            WorkspaceView::AgentDetail("agt-01".to_string()),
            WorkspaceView::TaskDetail("tsk-01".to_string()),
        ];
        for view in views {
            let encoded = view_to_query(&view);
            assert_eq!(view_from_query(&encoded), view);
        }
    }

    #[test]
    fn global_view_encodes_to_none() {
        // Global 缺省不产生 query，URL 保持 `/workspace` 干净
        assert_eq!(view_to_query(&WorkspaceView::Global), None);
    }

    /// F1-2 挂载条件守卫：**语音面板的判据是场景（`agent_voice_scene`），不是视图
    /// （`agent_focus`）**。
    ///
    /// 这是本单最容易被后人「顺手优化回去」的一处，所以钉死在源码层：
    /// - 面板必须挂在 `if agent_voice_scene` 下；
    /// - `agent_focus` **保持原语义**（是不是 AgentDetail 视图，控制 HUD 隐藏与布局），
    ///   不许被收窄成「专注 or 通话」——那会把消息入口从全屏退回带 HUD 的普通视图，
    ///   属于布局变更，不在本单范围。
    ///
    /// 判据写成「正向断言 + 相邻性」而不是「grep 某个词 = 0」：后者在文件重排、
    /// 注释改写后仍是恒真命题，挡不住真正的回潮。
    #[test]
    fn voice_panel_mounts_on_scene_not_on_view() {
        let src = include_str!("mod.rs");

        // ① 面板挂载块的判据必须是 `agent_voice_scene`
        let anchor = "let call_composer = if agent_voice_scene {";
        let at = src
            .find(anchor)
            .expect("语音面板必须挂在 agent_voice_scene 下");
        // 窗口 1500：锚点到 `VoicePanel {` 之间夹着一段设计口径注释与 on_call_ended
        // 回调块（P0-1 / F1 落的）。**窗口不够就加宽**，不许靠删注释或缩短 class
        // 迁就断言。
        // 用 `get(..)` 字符安全切片：中文注释按字节硬切会切在字符中间 panic。
        let block = src.get(at..(at + 1500).min(src.len())).unwrap_or(src);
        assert!(
            block.contains("VoicePanel {"),
            "agent_voice_scene 分支必须构造 VoicePanel 作为输入区 slot"
        );
        // F3 追加（红线 4：覆盖点改正向，不删）：面板必须**带收件人**挂载。
        // 断言的是「传了 agent_id」这件事本身，不是某个变量名的拼写——
        // 将来改从别处取（只要仍是场景主体）不该被这条挡。
        assert!(
            block.contains("agent_id: scene_agent"),
            "VoicePanel 必须传场景主体作 agent_id——零参数挂载等于语音不知说给谁"
        );

        // ② 面板必须是**内嵌档**（占输入区），不是右上浮层。
        // 新设计：语音作为文字输入的另一种形式，二者互斥占同一块输入区。
        assert!(
            block.contains("embedded: true"),
            "通话面板必须用内嵌档（embedded: true）占住输入区，不再浮在右上"
        );
        // 负向断言只扫生产块（block），不扫 src 全文——否则断言串自身会被
        // include_str! 计入而自指恒假（本文件注释里踩过这个坑）。
        assert!(
            !block.contains("z-40"),
            "面板构造块内不得出现 z-40 抬层级——那是右上浮层的旧设计"
        );

        // ③ 面板必须经 `call_composer` slot 注入 dock 的输入区，而非页面壳自挂。
        assert!(
            block.contains("Some(rsx!"),
            "call_composer 必须是 Some(rsx!{{VoicePanel}}) 形态的输入区替代内容"
        );

        // ③ `agent_focus` 的语义保持原样：仍用 `!agent_focus` 隐藏 HUD
        assert!(
            src.contains("if !agent_focus {"),
            "agent_focus 必须仍是「是否 AgentDetail 视图」，用于隐藏 HUD；不许被收窄"
        );
        assert!(
            src.contains("let agent_focus = matches!(&dock_view, WorkspaceView::AgentDetail(_));"),
            "agent_focus 的定义不得改动（13 处消费点语义不变）"
        );

        // ④ 场景派生只从 URL 来，不引入第二真相源（Signal）
        //
        // 这里**刻意不做**「文件里有没有某个 Signal 名字」的负向 grep：断言串本身
        // 就写在本文件里，`include_str!` 会把断言自己算作命中 —— 自指恒假，永远红
        // （本轮实测踩过一次）。负向字符串判据在自含文件上一律不可用。
        // 改用正向断言锁住「场景的来源就是 view prop 这一处」。
        assert!(
            src.contains("let entry_scene = entry_scene_from_query(&view);"),
            "场景必须从 view prop 派生（入口定场景），不得改成可累积的 Signal"
        );
        assert!(
            src.contains("let scene_agent = entry_scene_agent(&view);"),
            "场景主体同样必须从 view prop 派生，与场景同源"
        );
    }

    /// 场景快捷入口（1V1 页标题行 ⚡ / ☎）只做导航 + 状态位，不写本地模式状态：
    /// 四种动作分别落到 `reflex:` / `call:` / `agent:` 三个入口。
    ///
    /// 退出用 `replace` 而不是 `push`：`push` 时「退出 → 浏览器后退」会退回 `reflex:`
    /// 深链，被 reflex effect 立刻再弹一次启动窗。这条断言钉的是导航形态，不是文案。
    #[test]
    fn scene_mode_actions_navigate_to_entry_urls() {
        let src = include_str!("mod.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let at = src
            .find("let on_scene_mode = Callback::new(")
            .expect("场景快捷入口回调必须存在");
        let end = src[at..]
            .find("// 席位场点击")
            .map(|i| at + i)
            .unwrap_or(src.len());
        let block = &src[at..end];
        assert!(
            block.contains("format!(\"reflex:{aid}\")"),
            "进入专注必须走 reflex: 入口（统一启动弹窗）"
        );
        assert!(
            block.contains("format!(\"call:{aid}\")"),
            "进入通话必须走 call: 入口"
        );
        assert!(
            block.contains("format!(\"agent:{aid}\")"),
            "退出必须回 agent: 入口（消息场景）"
        );
        assert!(
            block.contains("exit_reflex("),
            "退出专注必须先清后端状态位，否则 Agent 仍在它自己跑"
        );
        assert!(
            block.contains("navigator.replace("),
            "退出用 replace：否则后退落回 reflex: 深链会再弹启动窗"
        );
        assert!(
            block.contains("SceneModeAction::ExitCall"),
            "通话退出同样回消息场景"
        );
    }

    /// 路由 query 往返：`Link` / `navigator` 把 `Route::Workspace` 序列化成 URL 后，
    /// 再解析回来必须仍是同一个 `view` 串。
    ///
    /// 守的是「点某个 Agent 的『消息』入口，进去却是默认对话」这一类病灶：只要
    /// `agent:` 里的冒号在序列化时被编码、解析时没被还原，`strip_prefix("agent:")`
    /// 就会失败 → `view_from_query` 回落 Global → 左侧显示的是默认对话（前台接待）。
    #[test]
    fn workspace_route_round_trips_entry_prefixes() {
        use std::str::FromStr;
        for view in ["agent:a1", "reflex:a1", "call:a1", "project:p1", "task:t1"] {
            let route = crate::Route::Workspace {
                view: Some(view.to_string()),
            };
            let url = route.to_string();
            let back = crate::Route::from_str(&url).expect("生成的 URL 必须能解析回路由");
            assert_eq!(back, route, "路由往返丢参数：{url}");
        }
    }

    #[test]
    fn unknown_query_falls_back_to_global() {
        // 旧链接 / 手改 URL：未知编码回落全局视图，不卡死空状态
        assert_eq!(
            view_from_query(&Some("bogus:xyz".to_string())),
            WorkspaceView::Global
        );
        assert_eq!(
            view_from_query(&Some("project".to_string())),
            WorkspaceView::Global
        );
        assert_eq!(view_from_query(&None), WorkspaceView::Global);
    }
}

#[cfg(test)]
mod f1_url_suffix_cleanup_tests {
    /// P0-1 / F1：五类出口清 URL 场景后缀的源码守卫。
    ///
    /// 断的是「出口真的把 URL 还原成 `agent:<id>`」：
    /// ① 挂断 / 断线 / 停止语音（`VoicePanel::on_call_ended` 注入页面壳）
    /// ② 被动退出（dock 轮询 → `on_scene_stale` → 页面壳）
    /// ③ 发送瞬间撞退出（发送 effect 的 `Ok(_)` 分支先 replace 再按常规发）
    ///
    /// 不测真实路由（组件测试在本仓没有设施）：断言的是**接线**与**形态**——
    /// `navigator.replace` + `agent:{...}`，不是 `push`、不是 reload。
    #[test]
    fn voice_panel_gets_on_call_ended_that_replaces_to_agent_url() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("on_call_ended: Some(EventHandler::new(")
            .expect("页面壳必须给 VoicePanel 传 on_call_ended");
        let block = prod.get(at..(at + 400).min(prod.len())).unwrap_or(prod);
        assert!(
            block.contains("navigator.replace("),
            "通话结束回调必须用 navigator.replace（push 会留历史栈、后退又回 call: 深链）"
        );
        assert!(
            block.contains("format!(\"agent:{call_ended_agent}\")"),
            "通话结束 → URL 必须回到 agent:<id>（call: 后缀清掉）"
        );
        assert!(
            !block.contains("reload") && !block.contains("location.reload"),
            "只改 URL 不 reload（页面元素由既有 effect 链刷新）"
        );
    }

    /// 被动退出：dock 的 on_scene_stale 回调必须走 `entry_scene_agent` 取场景主体
    /// 并 replace 到 `agent:<id>`；非场景入口取到 None 时不得动作。
    #[test]
    fn on_scene_stale_replaces_only_when_there_is_a_scene_agent() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("let mut scene_stale_agent = use_signal(|| entry_scene_agent(&view)")
            .expect("页面壳必须用 entry_scene_agent 取场景主体并镜像进信号（非场景入口为 None）");
        let end = prod[at..]
            .find("// 席位场点击")
            .map(|i| at + i)
            .unwrap_or(prod.len());
        let block = &prod[at..end];
        assert!(
            block.contains("let on_scene_stale = Callback::new("),
            "页面壳必须定义 on_scene_stale 回调"
        );
        assert!(
            block.contains("scene_stale_agent.peek()"),
            "回调必须现读场景主体信号（轮询 future 只在首帧捕获 prop，渲染期值是旧的）"
        );
        assert!(
            block.contains("focus_seat.peek()"),
            "席位聚焦时 poll 盯的是席位 Agent 不是场景主体 → 不一致时不得据此清场景 URL"
        );
        assert!(
            block.contains("let Some(aid) = "),
            "取不到场景主体时必须早退（不得错误清掉非场景 URL）"
        );
        assert!(
            block.contains("navigator.replace("),
            "被动退出必须用 replace 回 agent:<id>"
        );
        assert!(
            block.contains("format!(\"agent:{aid}\")"),
            "被动退出 → URL 必须回 agent:<id>"
        );
        // 传给 dock（bottom_dock 实参里带着）
        assert!(
            prod.contains("on_scene_stale,"),
            "on_scene_stale 必须真的传给 bottom_dock"
        );
    }

    /// 发送瞬间撞退出：`Ok(_)` 分支先 navigator.replace 清 `reflex:` 后缀，
    /// 再按常规路径发（返回 `(None, None)`）。
    #[test]
    fn send_while_exited_clears_suffix_before_regular_send() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("Ok(_) => {")
            .expect("发送 effect 的 Ok(_) 分支必须存在");
        let block = prod.get(at..(at + 500).min(prod.len())).unwrap_or(prod);
        assert!(
            block.contains("navigator.replace("),
            "已退出专注的 Ok(_) 分支必须先把 URL 清回 agent:<id>"
        );
        assert!(
            block.contains("format!(\"agent:{aid}\")"),
            "清后缀必须落到 agent:<id>"
        );
        assert!(
            block.contains("(None, None)"),
            "清完后缀仍按常规路径发（无上下文）"
        );
        // 顺序：replace 在返回 (None, None) 之前
        let rep = block.find("navigator.replace(").unwrap();
        let ret = block.find("(None, None)").unwrap();
        assert!(
            rep < ret,
            "必须先 replace 清后缀再返回 (None, None) 继续发送"
        );
    }

    /// 刷新边界：全套出口只用 navigator.replace，不用 push、不 reload。
    #[test]
    fn cleanup_never_pushes_and_never_reloads() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        // 两个出口各自截到下一个标记为止（窗口太宽会把邻居的 push 算进来）
        let stale_at = prod
            .find("let mut scene_stale_agent = use_signal(|| entry_scene_agent(&view)")
            .expect("on_scene_stale 块必须存在");
        let stale_end = prod[stale_at..]
            .find("// 席位场点击")
            .map(|i| stale_at + i)
            .unwrap_or(prod.len());
        let stale_block = &prod[stale_at..stale_end];
        assert!(
            !stale_block.contains("navigator.push("),
            "on_scene_stale 不得用 push（后退会回到场景深链）"
        );
        assert!(
            !stale_block.contains("reload"),
            "on_scene_stale 不得 reload（只改 URL，页面由 effect 链刷新）"
        );

        let call_at = prod
            .find("on_call_ended: Some(EventHandler::new(")
            .expect("on_call_ended 块必须存在");
        let call_block = prod
            .get(call_at..(call_at + 300).min(prod.len()))
            .unwrap_or(prod);
        assert!(
            !call_block.contains("navigator.push("),
            "on_call_ended 不得用 push"
        );
        assert!(!call_block.contains("reload"), "on_call_ended 不得 reload");
    }
    /// P0-3 源码守卫：发送 effect 的 `in_focus_scene` 必须由 view query **同步派生**
    /// （`in_focus_scene_for_send`），不得再读 `focus_scene_agent` 信号二传
    /// （它由 use_effect 后置赋值 → 进专注第一帧可能仍为 None）。
    #[test]
    fn p0_3_send_effect_derives_focus_scene_from_view_not_signal() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("if !*send_trigger.read() {")
            .expect("发送 effect 必须存在");
        let end = prod[at..]
            .find("// 项目上下文：工位场只保留该项目成员")
            .map(|i| at + i)
            .unwrap_or(prod.len());
        let send_effect = &prod[at..end];
        assert!(
            send_effect.contains("in_focus_scene_for_send("),
            "发送 effect 的 in_focus_scene 必须由 in_focus_scene_for_send 同步派生"
        );
        // 注释里会提到旧信号名；这里断的是「代码里不再读它」（peek / read 两种读法）
        assert!(
            !send_effect.contains("focus_scene_agent.peek()")
                && !send_effect.contains("focus_scene_agent.read()"),
            "发送 effect 不得再读 focus_scene_agent 信号（effect 后置赋值有时序竞态）"
        );
    }

    /// P0-6 源码守卫：发送 effect 开头必须有锚点三态闸门 ——
    /// `task_send_block_reason` 返回 Some 时直接 return（不发请求）。
    #[test]
    fn p0_6_send_effect_gates_on_task_anchor_state() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("if !*send_trigger.read() {")
            .expect("发送 effect 必须存在");
        let gate = prod.get(at..(at + 2_500).min(prod.len())).unwrap_or(prod);
        let gate_at = gate
            .find("task_send_block_reason(&view_at_send, &anchor_state)")
            .expect("发送 effect 必须用 task_send_block_reason 做闸门");
        let after = &gate[gate_at..];
        let ret_at = after
            .find("return;")
            .expect("闸门命中必须直接 return（禁发）");
        // 闸门必须在 SendMessageToAgentParams 构造之前（否则已发出请求）
        let first_send = gate
            .find("SendMessageToAgentParams {")
            .expect("发送请求构造必须存在");
        assert!(
            gate_at < first_send && ret_at < first_send - gate_at,
            "闸门的 return 必须在构造并发送 SendMessageToAgentParams 之前"
        );
    }

    /// P0-6 源码守卫：三态锚点与重试链 ——
    /// ① 信号类型是 TaskAnchorState（三态），锚点 effect 读 anchor_retry 并置 Loading；
    /// ② Failed 时存在重试回调（anchor_retry += 1）→ 重跑锚点 effect（重发 query_tasks）；
    /// ③ 透传给 bottom_dock（chat_blocked_reason / on_retry_anchor）。
    #[test]
    fn p0_6_anchor_three_state_retry_chain_is_wired() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("let task_anchor = use_signal(TaskAnchorState::default);"),
            "task_anchor 必须改为三态 TaskAnchorState 信号"
        );
        assert!(
            prod.contains("let anchor_retry = use_signal(|| 0u32);"),
            "Failed 重试必须靠 anchor_retry 计数驱动锚点 effect 重跑"
        );
        // 锚点 effect：读 anchor_retry + 置 Loading + 失败置 Failed
        assert!(prod.contains("let _retry = anchor_retry.read();"));
        assert!(prod.contains("task_anchor.set(TaskAnchorState::Loading);"));
        assert!(prod.contains("task_anchor.set(TaskAnchorState::Failed);"));
        // 重试回调：anchor_retry += 1
        assert!(
            prod.contains("let next = *anchor_retry.peek() + 1;")
                && prod.contains("anchor_retry.set(next);"),
            "Failed 的重试回调必须把 anchor_retry += 1（触发 query_tasks 重发）"
        );
        // 闸门与重试入口透传给 dock
        assert!(prod.contains("chat_blocked_reason,"));
        assert!(prod.contains("on_retry_anchor,"));
    }
    /// P0-6 源码守卫：轮询兜底（feed.rs）也必须用三态 `anchor_ready` 判「锚点就绪」，
    /// 不能再用 `pid.is_none()` —— 游离任务（Ready 且 pid=None）是就绪态，会被老判据
    /// 永久跳过轮询（实时消息收不到）。
    #[test]
    fn p0_6_feed_polling_skips_on_anchor_not_ready_not_on_pid_none() {
        let feed = include_str!("feed.rs");
        let prod = feed.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("anchor_ready()"),
            "feed 轮询必须按三态 anchor_ready 跳过未就绪锚点"
        );
        assert!(
            !prod.contains("pid.is_none()"),
            "feed 不得再用 pid.is_none() 判 TaskDetail 未就绪（游离任务会被永久跳过）"
        );
        // mod.rs 侧：给 feed 的实参来自 task_anchor_ready
        let src = include_str!("mod.rs");
        let mprod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            mprod.contains("task_anchor_ready(&effective_view(), &anchor)"),
            "anchor_ready_for_feed 必须由 task_anchor_ready 派生"
        );
        assert!(mprod.contains("anchor_ready: anchor_ready_for_feed,"));
    }

    /// A4：`ExitCall` 离场必须**无条件**先发 `POST /api/v1/voice/call/end`（幂等），
    /// 再 `navigator.replace` 回消息场景 —— 不再只依赖 `VoicePanel::use_drop`
    /// + `begin_hang_up()`（仅 Connected 才发）的脆链。
    ///
    /// 断的是「退出通话不清 reflex → 徽标残留专注模式 / 再拨号 409」的前端侧根因。
    #[test]
    fn a4_exit_call_always_posts_call_end_before_leaving() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        let at = prod
            .find("let on_scene_mode = Callback::new(")
            .expect("场景快捷入口回调必须存在");
        let end = prod[at..]
            .find("// 场景快捷入口动作：")
            .map(|i| at + i)
            .unwrap_or_else(|| at + 12_000);
        let block = &prod[at..end];
        let exit_at = block
            .find("dock::SceneModeAction::ExitCall =>")
            .expect("ExitCall 分支必须存在");
        let exit_block = &block[exit_at..];
        assert!(
            exit_block.contains("http_call_end(&exit_id)"),
            "ExitCall 必须无条件发起 http_call_end（幂等，不再看 DialState）"
        );
        assert!(
            exit_block.contains("wasm_bindgen_futures::spawn_local"),
            "必须用 spawn_local：紧随其后的 navigator.replace 会切视图，dioxus spawn 会被取消"
        );
        let post_at = exit_block.find("http_call_end(&exit_id)").unwrap();
        let replace_at = exit_block
            .find("navigator.replace(message_view())")
            .expect("ExitCall 仍须回消息场景");
        assert!(
            post_at < replace_at,
            "先发 /call/end 再导航（顺序：先挂断、再离场）"
        );
        assert!(
            exit_block.contains("crate::components::voice::call::http_call_end"),
            "页面壳不得直接碰音频 API，只调 voice::call 的 HTTP 薄壳（判据 P7）"
        );
    }
}
