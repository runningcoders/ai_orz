//! 专注模式统一入口弹窗（全局唯一）
//!
//! 所有进入专注模式的入口都只投递一个 [`ReflexLaunchRequest`]，这里复用现有接口
//! （`get_runtime_status` + 项目/任务/Agent 详情）直接把「Agent 现在正在干什么」说明白：
//! - 已在 Reflex：展示运行时状态、当前消息、关联项目/任务详情，底部只有「取消」/「退出」；
//! - 常规模式：展示该 Agent 唯一的专注运行项目 + 任务下拉（预选 / 留空新建）；从未进入过
//!   （还没有项目）时无需选择，直接确认即可进入。
//!
//! ⚠️ 切换流程只有「退出 → 重进」一条，绝不静默重绑丢旧会话关键帧与上下文。

use dioxus::prelude::*;

use crate::api::hr::{enter_reflex, exit_reflex, get_agent, get_runtime_status};
use crate::api::project::{get_project, get_task, list_project_tasks, query_projects};
use crate::components::modal::Modal;
use crate::store::reflex_launch::use_reflex_launch;
use crate::store::toast::use_toast;
use common::api::{
    GetAgentRequest, GetProjectRequest, GetTaskRequest, PaginationParams, ProjectQueryRequest,
    ReflexSwitchInfo, RuntimeModeRequest, RuntimeStatusRequest, RuntimeStatusResponse,
    TaskListItem,
};
use common::enums::ProjectKind;

/// SPA 跳转到工作台视图（不刷新页面、不丢 toast）。
///
/// ⚠️ 本弹窗挂在 App 根的 Router 兄弟节点上，无法用 `use_navigator()`（会 panic 白屏）。
/// 改为原生 `history.pushState` + 派发 `popstate`：dioxus-web 的 WebHistory 正是监听
/// `popstate` 触发 `handle_nav`，所以路由会同步更新，等价于 `navigator.push`。
fn navigate_workspace(view: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let url = format!("/workspace?view={view}");
    if window
        .history()
        .ok()
        .and_then(|h| {
            h.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url))
                .ok()
        })
        .is_some()
    {
        // dioxus-web 监听 window 的 popstate 来重算路由，这里补发一次让 Router 感知。
        let event = web_sys::Event::new("popstate").expect("create popstate event");
        let _ = window.dispatch_event(&event);
    }
}

/// 反射项目名（命名约定，与后端同源，统一在 `common::constants::reflex`）。
pub fn reflex_project_name(agent_id: &str) -> String {
    common::constants::reflex::reflex_project_name(agent_id)
}

#[component]
pub fn ReflexLaunchModal() -> Element {
    let mut launch = use_reflex_launch();
    let toast = use_toast();

    let mut runtime = use_signal(|| Option::<RuntimeStatusResponse>::None);
    let mut agent_name = use_signal(String::new);
    // 锁定的反射项目 (id, name)：preset 自带 project_id 时直接用它，否则按名反查。
    let mut reflex_project = use_signal(|| Option::<(String, String)>::None);
    let mut tasks = use_signal(Vec::<TaskListItem>::new);
    let mut task_title = use_signal(String::new);
    let mut project_name = use_signal(String::new);
    let mut conflict = use_signal(|| Option::<ReflexSwitchInfo>::None);
    let mut selected_task = use_signal(|| Option::<String>::None);
    // 新建宿主任务时可选自定义标题；留空由后端按「YYYY-MM-DD HH:MM」生成。
    let mut new_task_title = use_signal(String::new);
    let mut loading = use_signal(|| true);
    let mut switching = use_signal(|| false);

    // 每次打开都重新拉：运行时状态与任务列表可能刚变过。
    use_effect(move || {
        let Some(req) = launch() else {
            return;
        };
        let agent_id = req.agent_id.clone();
        // preset 成对携带 (project_id, task_id)：任务卡片入口自带，弹窗优先用它，
        // 不靠反射项目名反查——否则项目被重命名 / 名称不匹配时预选任务会失效。
        let preset = req.preset.clone();
        loading.set(true);
        switching.set(false);
        conflict.set(None);
        selected_task.set(preset.as_ref().map(|(_, t)| t.clone()));
        new_task_title.set(String::new());
        tasks.set(Vec::new());
        task_title.set(String::new());
        project_name.set(String::new());
        spawn(async move {
            // 只用现成接口：运行时状态回答「在不在 Reflex / 在干什么」，详情接口回答名字。
            let rt = get_runtime_status(RuntimeStatusRequest {
                id: agent_id.clone(),
            })
            .await
            .ok();
            let ag = get_agent(GetAgentRequest {
                id: agent_id.clone(),
                ..Default::default()
            })
            .await
            .ok();

            // 锁定反射项目：preset 自带 project_id 时直接用它（详情补名字），
            // 否则按 (类型=Reflex, 负责人=该 Agent) 反查，不再依赖项目名判据。
            let found = if let Some((pid, _)) = &preset {
                let name = get_project(GetProjectRequest {
                    id: pid.clone(),
                    ..Default::default()
                })
                .await
                .map(|p| p.name)
                .unwrap_or_else(|_| reflex_project_name(&agent_id));
                Some((pid.clone(), name))
            } else {
                // owner_agent_id 交由后端过滤并只取 1 条，避免固定头条数窗口漏掉目标项目
                query_projects(&ProjectQueryRequest {
                    kind: Some(ProjectKind::Reflex),
                    owner_agent_id: Some(agent_id.clone()),
                    pagination: PaginationParams {
                        limit: Some(1),
                        offset: Some(0),
                    },
                    ..Default::default()
                })
                .await
                .map(|p| p.items)
                .unwrap_or_default()
                .into_iter()
                .next()
                .map(|p| (p.id, p.name))
            };
            let pid = found.as_ref().map(|(id, _)| id.clone());
            let list = match &pid {
                Some(p) => list_project_tasks(p)
                    .await
                    .map(|r| r.tasks)
                    .unwrap_or_default(),
                None => Vec::new(),
            };

            // 运行时关联的 ID 不一定落在反射项目任务列表里，补一次详情查询。
            if let Some(tid) = rt.as_ref().and_then(|r| r.task_id.clone()) {
                if let Some(t) = list.iter().find(|t| t.id == tid) {
                    task_title.set(format!("{}（{}）", t.title, tid));
                } else {
                    match get_task(GetTaskRequest {
                        id: tid.clone(),
                        ..Default::default()
                    })
                    .await
                    {
                        Ok(detail) => task_title.set(format!("{}（{}）", detail.title, tid)),
                        Err(_) => task_title.set(tid),
                    }
                }
            }
            if let Some(cpid) = rt.as_ref().and_then(|r| r.project_id.clone()) {
                if found.as_ref().is_some_and(|(id, _)| id == &cpid) {
                    project_name.set(found.as_ref().unwrap().1.clone());
                } else {
                    match get_project(GetProjectRequest {
                        id: cpid.clone(),
                        ..Default::default()
                    })
                    .await
                    {
                        Ok(detail) => project_name.set(format!("{}（{}）", detail.name, cpid)),
                        Err(_) => project_name.set(cpid),
                    }
                }
            }

            agent_name.set(ag.map(|a| a.name).unwrap_or_else(|| agent_id.clone()));
            tasks.set(list);
            reflex_project.set(found);
            runtime.set(rt);
            loading.set(false);
        });
    });

    let Some(req) = launch() else {
        return rsx! {};
    };
    let agent_id = req.agent_id.clone();

    if loading() || runtime().is_none() {
        return rsx! {
            Modal {
                show: true,
                title: "进入专注模式".to_string(),
                on_close: move |_| launch.set(None),
                width_class: Some("max-w-lg".to_string()),
                footer: rsx! {
                    button { class: "btn hud-btn btn-ghost", onclick: move |_| launch.set(None), "取消" }
                },
                div { class: "py-6 text-center text-base-content/60", "正在读取 Agent 运行状态..." }
            }
        };
    }

    // 以下分支只读 signal 快照：rsx 的分支体不能写 `let` 语句。
    let rt = runtime().expect("上面已判空");
    let found = reflex_project();
    let project_id = found.as_ref().map(|(id, _)| id.clone());
    let project_label = found
        .as_ref()
        .map(|(_, name)| name.clone())
        .unwrap_or_else(|| format!("{}（首次进入自动创建）", reflex_project_name(&agent_id)));
    let in_reflex = rt.mode == "reflex" || conflict().is_some();
    let state_label = match rt.state.as_str() {
        "busy" => "忙碌",
        "resting" => "休息",
        _ => "空闲",
    };
    let runtime_task_id = rt.task_id.clone().unwrap_or_default();
    let runtime_project_id = rt.project_id.clone().unwrap_or_default();
    let task_list = tasks();
    let label_for_task = |id: &str| -> String {
        if id.is_empty() {
            return "（未关联）".to_string();
        }
        if id == runtime_task_id {
            let cached = task_title.peek().clone();
            if !cached.is_empty() {
                return cached;
            }
        }
        task_list
            .iter()
            .find(|t| t.id == id)
            .map(|t| format!("{}（{}）", t.title, id))
            .unwrap_or_else(|| id.to_string())
    };
    let label_for_project = |id: &str| -> String {
        if id.is_empty() {
            return "（未关联）".to_string();
        }
        if id == runtime_project_id {
            let cached = project_name.peek().clone();
            if !cached.is_empty() {
                return cached;
            }
        }
        if found.as_ref().is_some_and(|(pid, _)| pid == id) {
            project_label.clone()
        } else {
            id.to_string()
        }
    };

    if in_reflex {
        let c = conflict();
        let (active_project, active_task, active_state, active_message, extra_task, extra_project) =
            match &c {
                Some(c) => (
                    label_for_project(c.bound_project_id.as_deref().unwrap_or("")),
                    label_for_task(c.bound_task_id.as_deref().unwrap_or("")),
                    c.runtime_state.clone(),
                    c.current_message_id.clone().unwrap_or_default(),
                    c.runtime_task_id.clone().unwrap_or_default(),
                    c.runtime_project_id.clone().unwrap_or_default(),
                ),
                None => (
                    label_for_project(&runtime_project_id),
                    label_for_task(&runtime_task_id),
                    state_label.to_string(),
                    rt.current_message_id.clone().unwrap_or_default(),
                    String::new(),
                    String::new(),
                ),
            };
        let active_title = format!("{} 正在专注模式中", agent_name());
        let exit_agent_id = agent_id.clone();
        let on_exit = move |_| {
            let aid = exit_agent_id.clone();
            launch.set(None);
            spawn(async move {
                match exit_reflex(RuntimeModeRequest {
                    id: aid.clone(),
                    ..Default::default()
                })
                .await
                {
                    Ok(resp) => {
                        toast.success(format!("{}；请重新点击专注入口进入新任务", resp.message));
                        navigate_workspace(&format!("agent:{aid}"));
                    }
                    Err(e) => toast.error(format!("退出专注模式失败: {}", e)),
                }
            });
        };

        return rsx! {
            Modal {
                show: true,
                title: active_title,
                on_close: move |_| launch.set(None),
                width_class: Some("max-w-lg".to_string()),
                footer: rsx! {
                    button { class: "btn hud-btn btn-ghost", onclick: move |_| launch.set(None), "取消" }
                    button { class: "btn hud-btn btn-warning", onclick: on_exit, "退出当前模式" }
                },
                div { class: "py-3 space-y-3 text-sm",
                    p { class: "text-base-content/80",
                        "该 Agent 当前已被专注会话占用，正在执行上面的上下文。要切到新项目或新任务，必须先退出当前模式——直接重绑会丢掉旧会话的关键帧与已加载的上下文。"
                    }
                    div { class: "grid grid-cols-[7rem_1fr] gap-x-3 gap-y-1",
                        span { class: "text-base-content/60", "当前项目" }
                        span { class: "break-all", "{active_project}" }
                        span { class: "text-base-content/60", "当前任务" }
                        span { class: "break-all", "{active_task}" }
                        span { class: "text-base-content/60", "运行状态" }
                        span { "{active_state}" }
                        if !active_message.is_empty() {
                            span { class: "text-base-content/60", "处理消息" }
                            span { class: "break-all", "{active_message}" }
                        }
                        if !extra_task.is_empty() && extra_task != runtime_task_id {
                            span { class: "text-base-content/60", "运行时任务" }
                            span { class: "break-all", "{extra_task}" }
                        }
                        if !extra_project.is_empty() && extra_project != runtime_project_id {
                            span { class: "text-base-content/60", "运行时项目" }
                            span { class: "break-all", "{extra_project}" }
                        }
                    }
                    p { class: "text-xs text-base-content/50",
                        "退出会触发一次复盘（战术 / 规则写回产物与技能），完成后再重新点击入口选择要接续的任务。"
                    }
                }
            }
        };
    }

    // 常规模式：有项目则锁定并选任务（留空新建）；没项目则无需选择，直接新建进入。
    let has_project = project_id.is_some();
    let selected = selected_task().unwrap_or_default();
    let enter_agent_id = agent_id.clone();
    let enter_pid = project_id;
    let on_enter = move |_| {
        let aid = enter_agent_id.clone();
        let pid = enter_pid.clone();
        let tid = selected_task().filter(|t| !t.is_empty());
        // 复用已有任务时忽略自定义标题；新建时留空则由后端生成日期时间标题。
        let title = if tid.is_some() {
            None
        } else {
            Some(new_task_title().trim().to_string()).filter(|t| !t.is_empty())
        };
        switching.set(true);
        spawn(async move {
            match enter_reflex(RuntimeModeRequest {
                id: aid.clone(),
                project_id: pid,
                task_id: tid,
                task_title: title,
            })
            .await
            {
                Ok(resp) => {
                    switching.set(false);
                    if let Some(c) = resp.switch_required {
                        // 竞态兜底：读取状态后 Agent 才进入 Reflex，就地切到退出视图。
                        conflict.set(Some(c));
                        return;
                    }
                    launch.set(None);
                    toast.success(&resp.message);
                    navigate_workspace(&format!("reflex:{aid}"));
                }
                Err(e) => {
                    switching.set(false);
                    toast.error(format!("进入专注模式失败: {}", e));
                }
            }
        });
    };

    rsx! {
        Modal {
            show: true,
            title: "进入专注模式".to_string(),
            on_close: move |_| launch.set(None),
            width_class: Some("max-w-lg".to_string()),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| launch.set(None), "取消" }
                button {
                    class: "btn hud-btn btn-primary",
                    disabled: switching(),
                    onclick: on_enter,
                    if switching() { "进入中..." } else { "进入专注" }
                }
            },
            div { class: "py-3 space-y-4 text-sm",
                if has_project {
                    div {
                        div { class: "text-xs text-base-content/50 mb-1", "专注运行项目（已锁定）" }
                        div { class: "flex items-center gap-2 rounded-lg border border-base-300 bg-base-200/50 px-3 py-2",
                            span { "⚡" }
                            span { class: "font-medium", "{project_label}" }
                        }
                        div { class: "text-xs text-base-content/50 mb-1 mt-3", "任务上下文" }
                        select {
                            class: "select select-bordered w-full",
                            value: selected.clone(),
                            onchange: move |e| {
                                let v = e.value();
                                selected_task.set(if v.is_empty() { None } else { Some(v) });
                            },
                            option { value: "", "＋ 新建任务（留空）" }
                            for task in tasks() {
                                // 专注运行项目下的任务即专注任务，统一带 ⚡ 标识。
                                option { value: "{task.id}", "⚡ {task.title}" }
                            }
                        }
                        p { class: "text-xs text-base-content/50 mt-1",
                            "选已有任务可回到上次上下文继续；留空则新建宿主任务。"
                        }
                    }
                } else {
                    div {
                        div { class: "text-xs text-base-content/50 mb-1", "专注运行项目" }
                        div { class: "flex items-center gap-2 rounded-lg border border-base-300 bg-base-200/50 px-3 py-2",
                            span { "⚡" }
                            span { class: "font-medium", "{project_label}" }
                        }
                        p { class: "text-xs text-base-content/50 mt-2",
                            "该 Agent 尚未进入过专注模式：确认后将自动创建专注运行项目与首个宿主任务。"
                        }
                    }
                }
                if selected.is_empty() {
                    div {
                        div { class: "text-xs text-base-content/50 mb-1", "新任务名称（可选）" }
                        input {
                            class: "input input-bordered w-full",
                            r#type: "text",
                            placeholder: "留空则按日期时间自动命名，如：Reflex 会话 2026-12-06 10:29",
                            value: "{new_task_title}",
                            oninput: move |e| new_task_title.set(e.value()),
                        }
                    }
                }
            }
        }
    }
}
