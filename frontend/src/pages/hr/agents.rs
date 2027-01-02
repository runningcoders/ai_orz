//! Agent 管理列表

use crate::components::hud::HudPanel;
use crate::components::hud::PageHeader;
use dioxus::prelude::*;

use crate::api::finance::list_model_providers;
use crate::api::hr::{
    complete_agent_offboard, create_external_agent, delete_agent, list_agents, query_agents,
    search_agents, select_agent_career, start_agent_offboard, update_agent_status,
};
use crate::api::seed::{get_task_progress, preview_preset_agents, sync_preset_agents};
use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::modal::Modal;
use crate::components::model_provider_bubble::ModelProviderBubble;
use crate::components::state::{EmptyState, Loading};
use crate::layouts::app_layout::AppLayout;
use crate::pages::hr::bind_model_modal::BindModelModal;
use crate::pages::hr::create_agent_modal::CreateAgentModal;
use crate::pages::hr::onboard_modal::OnboardModal;
use crate::store::toast::use_toast;
use crate::utils::status::{
    agent_deletable, agent_lifecycle_badge, agent_lifecycle_text, agent_status_options,
};
use common::api::seed::{
    PresetAgentSyncStrategy, SyncPresetAgentsRequest, SyncPresetAgentsResponse,
};
use common::api::{
    AgentQueryRequest, CompleteAgentOffboardRequest, CreateExternalAgentRequest,
    ExternalCliOptions, ListAgentsRequest, ListAgentsResponseItem, ListModelProvidersResponseItem,
    PreviewPresetAgentsResponse, SearchAgentsRequest, SelectAgentCareerRequest,
    StartAgentOffboardRequest, UpdateAgentStatusRequest,
};
use common::enums::AgentStatus;
use dioxus_router::Link;

/// Agent kind 对应的 badge 样式和标签
fn kind_badge_class(kind: &str) -> &'static str {
    // Agent 来源类型（local/cli/remote）是「类别标签」，统一走中性 orz-tag chip
    match kind {
        "local" => "badge orz-tag badge-sm",
        "cli" => "badge orz-tag badge-sm",
        "remote" => "badge orz-tag badge-sm",
        _ => "badge orz-tag badge-sm",
    }
}

fn kind_label(kind: &str) -> String {
    match kind {
        "local" => "本地".to_string(),
        "cli" => "CLI".to_string(),
        "remote" => "远程".to_string(),
        _ => kind.to_string(),
    }
}

// Agent 生命周期状态文案/徽章统一走 `utils::status` 的 SSOT（agent_lifecycle_text /
// agent_lifecycle_badge），不再本地复制，避免与详情页、聊天侧栏的视觉口径漂移。

/// 生命周期「下一步」动作文案（状态只是结果，动作发生在边上）。
///
/// 仅覆盖成长路径：初创→职业选择、面试中→通过面试、待入职→入职选包，与
/// `handle_onboard` 的分支一一对应。在役后的退出动作（办理离职/完成离职）
/// 统一收口到操作列（见 [`offboard_action_label`]），避免状态列与操作列出现重复入口。
fn next_action_label(status: i32) -> Option<&'static str> {
    match AgentStatus::from(status) {
        AgentStatus::Incubating => Some("选择职业"),
        AgentStatus::Interviewing => Some("通过面试"),
        AgentStatus::PendingOnboard => Some("办理入职"),
        _ => None,
    }
}

/// 操作列离职入口文案，按状态区分两段式流转（与后端状态机转移命名一致）：
/// 已入职 → 办理离职（进入交接期）、待离职 → 完成离职（正式下线）。
fn offboard_action_label(status: i32) -> &'static str {
    if AgentStatus::from(status) == AgentStatus::PendingOffboard {
        "完成离职"
    } else {
        "办理离职"
    }
}

#[component]
pub fn HrAgents() -> Element {
    let mut agents = use_signal(Vec::<ListAgentsResponseItem>::new);
    let mut loading = use_signal(|| true);
    let toast = use_toast();
    let mut search_keyword = use_signal(String::new);

    // ===== 本地 Agent 创建 Modal（独立组件 CreateAgentModal，条件渲染）=====
    let mut show_add_modal = use_signal(|| false);
    // 入职弹窗（选包）：记录待入职的 Agent ID，非空即展示
    let mut onboard_agent_id = use_signal(|| None::<String>);
    // ===== 绑定模型 Modal：列表「请绑定模型」入口，记录目标 Agent (id, name) =====
    let mut bind_model_target = use_signal(|| None::<(String, String)>);
    // 模型提供商清单：用于把 local Agent 的 model_provider_id 解析成可读名称
    let mut model_providers = use_signal(Vec::<ListModelProvidersResponseItem>::new);

    // ===== 外部 Agent 创建 Modal =====
    let mut show_external_modal = use_signal(|| false);
    let mut ext_kind = use_signal(|| "cli".to_string());
    let mut ext_protocol = use_signal(|| "generic_cli".to_string());
    let mut ext_name = use_signal(String::new);
    let mut ext_roles = use_signal(Vec::<String>::new);
    let mut ext_roles_input = use_signal(String::new);
    let mut ext_capabilities = use_signal(Vec::<String>::new);
    let mut ext_capabilities_input = use_signal(String::new);
    let mut ext_soul = use_signal(String::new);
    let mut ext_description = use_signal(String::new);
    // CLI 配置
    let mut ext_command = use_signal(String::new);
    let mut ext_args_str = use_signal(String::new);
    let mut ext_work_dir = use_signal(String::new);
    let mut ext_timeout = use_signal(|| "300".to_string());
    let mut ext_prompt_template = use_signal(String::new);
    // 归一化 CLI 选项（按所选协议展示不同子集）
    let mut ext_model = use_signal(String::new);
    let mut ext_reasoning_effort = use_signal(String::new);
    let mut ext_permission_mode = use_signal(String::new);
    let mut ext_sandbox = use_signal(String::new);
    let mut ext_approval_policy = use_signal(String::new);
    let mut ext_output_format = use_signal(String::new);
    let mut ext_max_turns = use_signal(String::new);
    let mut ext_max_budget_usd = use_signal(String::new);
    let mut ext_add_dirs_str = use_signal(String::new);
    let mut ext_skip_git_repo_check = use_signal(|| false);
    let mut ext_dangerously_skip_permissions = use_signal(|| false);
    // Remote 配置
    let mut ext_endpoint = use_signal(String::new);
    let mut ext_agent_name = use_signal(String::new);
    let mut ext_auth_token = use_signal(String::new);
    let mut ext_creating = use_signal(|| false);

    // 外部 Agent 表单统一重置（关闭弹窗 / 创建成功后复用）
    let reset_external_form = use_callback(move |_| {
        ext_kind.set("cli".to_string());
        ext_protocol.set("generic_cli".to_string());
        ext_name.set(String::new());
        ext_roles.set(Vec::new());
        ext_roles_input.set(String::new());
        ext_capabilities.set(Vec::new());
        ext_capabilities_input.set(String::new());
        ext_soul.set(String::new());
        ext_description.set(String::new());
        ext_command.set(String::new());
        ext_args_str.set(String::new());
        ext_work_dir.set(String::new());
        ext_timeout.set("300".to_string());
        ext_prompt_template.set(String::new());
        ext_model.set(String::new());
        ext_reasoning_effort.set(String::new());
        ext_permission_mode.set(String::new());
        ext_sandbox.set(String::new());
        ext_approval_policy.set(String::new());
        ext_output_format.set(String::new());
        ext_max_turns.set(String::new());
        ext_max_budget_usd.set(String::new());
        ext_add_dirs_str.set(String::new());
        ext_skip_git_repo_check.set(false);
        ext_dangerously_skip_permissions.set(false);
        ext_endpoint.set(String::new());
        ext_agent_name.set(String::new());
        ext_auth_token.set(String::new());
    });
    // 所有关闭路径（ESC / 遮罩 / ✕ / 取消）共用：关弹窗 + 重置表单
    let close_external_modal = use_callback(move |_| {
        show_external_modal.set(false);
        reset_external_form(());
    });

    // 修复 HIGH #12：搜索输入框每次按键触发请求，无防抖 + race condition。
    // 引入 search_request_id 机制丢弃过期请求结果。
    let mut search_request_id = use_signal(|| 0u32);

    // 过滤条件
    let mut filter_status = use_signal(|| -1i32);

    // ===== 删除确认对话框 =====
    let mut show_delete_confirm = use_signal(|| false);
    let mut pending_delete_id = use_signal(String::new);
    // 离职确认弹窗：记录 (Agent ID, 当前状态) —— 离职两步（办理离职/完成离职）
    // 不可逆（状态机无回边），点击引导按钮后先弹确认再执行
    let mut offboard_confirm = use_signal(|| None::<(String, i32)>);

    // 加载数据（三场景切换：list / query / search）
    let load_data = move || {
        spawn(async move {
            loading.set(true);
            let keyword = search_keyword();
            let status = filter_status();
            let my_id = search_request_id() + 1;
            search_request_id.set(my_id);

            let has_filter = status >= 0;

            // 三场景切换：
            // 无关键词 + 无过滤 → list_agents
            // 无关键词 + 有过滤 → query_agents
            // 有关键词 → search_agents（可同时带过滤条件）
            let result = if keyword.trim().is_empty() && !has_filter {
                list_agents(ListAgentsRequest::default())
                    .await
                    .map(|p| p.items)
            } else if keyword.trim().is_empty() {
                query_agents(&AgentQueryRequest {
                    status: if status >= 0 {
                        Some(AgentStatus::from(status))
                    } else {
                        None
                    },
                    ..Default::default()
                })
                .await
                .map(|p| p.items)
            } else {
                search_agents(&SearchAgentsRequest {
                    keyword: Some(keyword),
                    status: if status >= 0 {
                        Some(AgentStatus::from(status))
                    } else {
                        None
                    },
                    ..Default::default()
                })
                .await
                .map(|p| p.items)
            };

            // 丢弃过期请求的结果
            if search_request_id() != my_id {
                return;
            }

            match result {
                Ok(v) => agents.set(v),
                Err(e) => toast.error(&e),
            }
            loading.set(false);
        });
    };

    // 初始加载
    use_effect(move || {
        load_data();
    });

    // 模型提供商清单（用于列表「模型/执行器」列展示可读名称；仅拉取一次）
    use_effect(move || {
        spawn(async move {
            if let Ok(resp) = list_model_providers().await {
                model_providers.set(resp.providers);
            }
        });
    });

    // ===== 成长路径推进（状态列引导按钮）：状态只是结果，动作发生在「边」上 =====
    // 初创 → 职业选择（按职业/能力匹配个人能力）
    // 面试中 → 通过面试（转入待入职，无副作用）
    // 待入职 → 入职（弹窗选包，安装组织要求的包）
    // 在役后的离职流转不在本 handler：统一走操作列入口 → offboard_confirm 确认弹窗
    let handle_onboard = move |id: String, status: i32| {
        let status = AgentStatus::from(status);
        spawn(async move {
            match status {
                AgentStatus::Incubating => {
                    match select_agent_career(SelectAgentCareerRequest { id: id.clone() }).await {
                        Ok(_) => {
                            toast.success("职业生涯选择完成，已进入面试环节");
                            load_data();
                        }
                        Err(e) => toast.error(format!("职业选择失败: {}", e)),
                    }
                }
                AgentStatus::Interviewing => {
                    match update_agent_status(UpdateAgentStatusRequest {
                        id: id.clone(),
                        status: AgentStatus::PendingOnboard,
                        packs: None,
                    })
                    .await
                    {
                        Ok(_) => {
                            toast.success("已通过面试，转入待入职");
                            load_data();
                        }
                        Err(e) => toast.error(format!("转入待入职失败: {}", e)),
                    }
                }
                AgentStatus::PendingOnboard => {
                    // 入职需要选包 → 交给弹窗，不在这里直接提交
                    onboard_agent_id.set(Some(id));
                }
                _ => {}
            }
        });
    };

    // 稳定的关闭回调：关闭创建弹窗 + 刷新列表（use_callback 保证父重渲染时不重建，
    // 从而 CreateAgentModal 不会被无谓重渲染，切断「重渲染打断输入」卡死）
    let on_close_create = use_callback(move |_| {
        show_add_modal.set(false);
        load_data();
    });

    // 入职弹窗关闭：清空待入职 ID（卸载弹窗）+ 刷新列表
    let on_close_onboard = use_callback(move |_| {
        onboard_agent_id.set(None);
        load_data();
    });

    // 绑定模型弹窗关闭：清空目标（卸载弹窗）+ 刷新列表
    let on_close_bind_model = use_callback(move |_| {
        bind_model_target.set(None);
        load_data();
    });

    // ===== 外部 Agent 创建处理 =====
    let handle_create_external = move |_| {
        spawn(async move {
            if ext_name().is_empty() {
                toast.error("名称不能为空");
                return;
            }
            let kind = ext_kind();
            let timeout_secs = ext_timeout().parse::<u64>().unwrap_or(300);

            let args = if ext_args_str().trim().is_empty() {
                None
            } else {
                Some(
                    ext_args_str()
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .collect(),
                )
            };

            let optional = |s: String| (!s.trim().is_empty()).then_some(s.trim().to_string());
            let options = ExternalCliOptions {
                model: optional(ext_model()),
                reasoning_effort: optional(ext_reasoning_effort()),
                // 新增标准权限档位字段：前端表单暂不暴露，填 None 保持旧字段驱动
                permission_tier: None,
                permission_mode: optional(ext_permission_mode()),
                sandbox: optional(ext_sandbox()),
                approval_policy: optional(ext_approval_policy()),
                output_format: optional(ext_output_format()),
                max_turns: ext_max_turns().trim().parse::<u32>().ok(),
                max_budget_usd: ext_max_budget_usd().trim().parse::<f64>().ok(),
                add_dirs: {
                    let dirs: Vec<String> = ext_add_dirs_str()
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    (!dirs.is_empty()).then_some(dirs)
                },
                skip_git_repo_check: ext_skip_git_repo_check().then_some(true),
                dangerously_skip_permissions: ext_dangerously_skip_permissions().then_some(true),
            };

            let req = CreateExternalAgentRequest {
                name: ext_name(),
                roles: if ext_roles().is_empty() {
                    None
                } else {
                    Some(ext_roles())
                },
                description: if ext_description().is_empty() {
                    None
                } else {
                    Some(ext_description())
                },
                capabilities: if ext_capabilities().is_empty() {
                    None
                } else {
                    Some(ext_capabilities())
                },
                soul: if ext_soul().is_empty() {
                    None
                } else {
                    Some(ext_soul())
                },
                kind: kind.clone(),
                protocol: Some(ext_protocol()),
                command: if kind == "cli" {
                    Some(ext_command())
                } else {
                    None
                },
                args: if kind == "cli" { args.clone() } else { None },
                work_dir: if kind == "cli" {
                    Some(ext_work_dir())
                } else {
                    None
                },
                env: None,
                timeout_secs: Some(timeout_secs),
                prompt_template: if kind == "cli" && !ext_prompt_template().is_empty() {
                    Some(ext_prompt_template())
                } else {
                    None
                },
                options: if kind == "cli" { Some(options) } else { None },
                endpoint: if kind == "remote" {
                    Some(ext_endpoint())
                } else {
                    None
                },
                agent_name: if kind == "remote" {
                    Some(ext_agent_name())
                } else {
                    None
                },
                auth_token: if kind == "remote" && !ext_auth_token().is_empty() {
                    Some(ext_auth_token())
                } else {
                    None
                },
            };

            ext_creating.set(true);
            match create_external_agent(req).await {
                Ok(_) => {
                    show_external_modal.set(false);
                    reset_external_form(());
                    load_data();
                    toast.success("外部 Agent 创建成功");
                }
                Err(e) => toast.error(format!("创建失败: {}", e)),
            }
            ext_creating.set(false);
        });
    };

    // ===== 预置 Agent 同步 Modal（seed 默认 Agent 的补缺 / 恢复误删 / 覆盖重置）=====
    let mut show_sync_modal = use_signal(|| false);
    let mut sync_preview = use_signal(|| None::<PreviewPresetAgentsResponse>);
    let mut sync_strategy = use_signal(|| PresetAgentSyncStrategy::Overwrite);
    let mut sync_loading = use_signal(|| false);
    let mut syncing = use_signal(|| false);
    let mut sync_progress = use_signal(String::new);

    // 打开弹窗即拉取预览（seed vs Agent 库逐项对比）
    let open_sync_modal = move |_| {
        show_sync_modal.set(true);
        sync_preview.set(None);
        sync_strategy.set(PresetAgentSyncStrategy::Overwrite);
        sync_progress.set(String::new());
        sync_loading.set(true);
        spawn(async move {
            match preview_preset_agents().await {
                Ok(v) => sync_preview.set(Some(v)),
                Err(e) => toast.error(format!("加载预置 Agent 清单失败: {}", e)),
            }
            sync_loading.set(false);
        });
    };

    // 确认同步：提交后台任务 → 轮询进度 → 完成后 toast 结果并刷新列表
    let confirm_sync = move |_| {
        let req = SyncPresetAgentsRequest {
            strategy: sync_strategy(),
        };
        syncing.set(true);
        sync_progress.set("正在提交同步任务...".to_string());
        spawn(async move {
            let task_id = match sync_preset_agents(req).await {
                Ok(r) => r.task_id,
                Err(e) => {
                    toast.error(format!("提交同步任务失败: {}", e));
                    syncing.set(false);
                    return;
                }
            };

            loop {
                gloo_timers::future::TimeoutFuture::new(500).await;
                match get_task_progress(&task_id).await {
                    Ok(p) => {
                        sync_progress.set(p.step_message.clone());
                        match p.status {
                            common::api::TaskStatus::Completed => {
                                let resp: Option<SyncPresetAgentsResponse> =
                                    p.result.and_then(|v| serde_json::from_value(v).ok());
                                match resp {
                                    Some(r) => toast.success(format!(
                                        "同步完成：新增 {}、恢复 {}、覆盖 {}、跳过 {}（seed 共 {} 项）",
                                        r.created, r.restored, r.updated, r.skipped, r.total
                                    )),
                                    None => toast.success("同步完成"),
                                }
                                show_sync_modal.set(false);
                                load_data();
                                break;
                            }
                            common::api::TaskStatus::Failed => {
                                toast.error(format!(
                                    "同步失败: {}",
                                    p.error.unwrap_or_else(|| "未知错误".to_string())
                                ));
                                break;
                            }
                            _ => {}
                        }
                    }
                    Err(e) => {
                        toast.error(format!("查询同步进度失败: {}", e));
                        break;
                    }
                }
            }
            syncing.set(false);
        });
    };

    let agents_list = agents.read().clone();

    rsx! {
        AppLayout {
            PageHeader {
                eyebrow: Some("HR".to_string()),
                title: "Agent 管理".to_string(),
                actions: Some(rsx!{
                div { class: "flex gap-2 flex-wrap",
                    if !search_keyword().is_empty() || filter_status() >= 0 {
                        button { class: "btn hud-btn btn-ghost",
                            onclick: move |_| {
                                search_keyword.set(String::new());
                                filter_status.set(-1);
                                load_data();
                            },
                            "重置"
                        }
                    }
                    button { class: "btn hud-btn btn-ghost",
                        onclick: open_sync_modal,
                        "⟳ 同步预置 Agent"
                    }
                    button { class: "btn hud-btn btn-primary",
                        onclick: move |_| show_add_modal.set(true),
                        "+ 本地 Agent"
                    }
                    button { class: "btn hud-btn btn-success",
                        onclick: move |_| show_external_modal.set(true),
                        "+ 外部 Agent"
                    }
                }
                }),
            },

            // 筛选栏（独立卡片）
            HudPanel { signal: Some(true), extra_class: Some("mb-4".to_string()),
                div { class: "card-body",
                    div { class: "flex flex-wrap gap-4 items-end",
                        div { class: "flex flex-col gap-1 min-w-[140px] flex-1",
                            label { class: "form-label", "状态" }
                            select {
                                class: "select select-bordered w-full",
                                value: "{filter_status}",
                                onchange: move |e| {
                                    if let Ok(v) = e.value().parse::<i32>() {
                                        filter_status.set(v);
                                    }
                                    load_data();
                                },
                                option { value: "-1", "全部" }
                                for (v, label) in agent_status_options() {
                                    option { value: "{v}", "{label}" }
                                }
                            }
                        }
                        div { class: "flex flex-col gap-1 min-w-[140px] flex-1",
                            label { class: "form-label", "搜索" }
                            input {
                                class: "input input-bordered w-full",
                                placeholder: "搜索 Agent...",
                                value: "{search_keyword}",
                                oninput: move |e| {
                                    search_keyword.set(e.value());
                                    let my_id = search_request_id() + 1;
                                    search_request_id.set(my_id);
                                    spawn(async move {
                                        gloo_timers::future::TimeoutFuture::new(300).await;
                                        if search_request_id() != my_id {
                                            return;
                                        }
                                        load_data();
                                    });
                                }
                            }
                        }
                    }
                }
            }

            // 列表卡片
            HudPanel { signal: Some(true),
                div { class: "card-body",
                if loading() {
                    Loading {}
                } else if agents_list.is_empty() {
                    EmptyState { icon: "🤖".to_string(), message: "暂无 Agent，点击上方按钮创建第一个".to_string() }
                } else {
                    div { class: "overflow-x-auto",
                        table { class: "table hud-table table-zebra table-pin-rows",
                            thead { tr {
                                th { "名称" }
                                th { "类型" }
                                th { "角色" }
                                th { "模型 / 执行器" }
                                th { "状态" }
                                th { "操作" }
                            }}
                            tbody {
                                for agent in agents_list.iter() {
                                    {
                                        let id = agent.id.clone();
                                        let aname = agent.name.clone();
                                        let aroles = agent.roles.join(", ");
                                        let akind = agent.kind.clone();
                                        let amp = agent.model_provider_id.clone();
                                        let astatus = agent.status;
                                        let id_delete = id.clone();
                                        let id_onboard = id.clone();
                                        let id_bind = id.clone();
                                        let id_offboard = id.clone();
                                        let bind_name = aname.clone();
                                        // local 类型必须绑定对话模型才能推进生命周期；cli/remote 不需要
                                        let needs_model = akind == "local" && amp.is_empty();
                                        // 模型列展示：已绑定则解析为「名称 (模型名)」，解析不到回落原始 ID
                                        let model_label = if akind == "local" && !amp.is_empty() {
                                            model_providers
                                                .read()
                                                .iter()
                                                .find(|mp| mp.id == amp)
                                                .map(|mp| format!("{} ({})", mp.name, mp.model_name))
                                                .unwrap_or_else(|| amp.clone())
                                        } else {
                                            match akind.as_str() {
                                                "local" => amp.clone(),
                                                "cli" => "CLI 子进程".to_string(),
                                                "remote" => "A2A 远程".to_string(),
                                                _ => amp.clone(),
                                            }
                                        };
                                        let next_label = next_action_label(astatus);
                                        rsx! {
                                            tr { key: "{id}",
                                                td { "data-label": "名称",
                                                    Link { to: crate::pages::Route::HrAgentDetail { id: id.clone() },
                                                        class: "link link-primary",
                                                        "{aname}"
                                                    }
                                                }
                                                td { "data-label": "类型",
                                                    span { class: "{kind_badge_class(&akind)}", "{kind_label(&akind)}" }
                                                }
                                                td { class: "text-base-content/70", "data-label": "角色", "{aroles}" }
                                                td { "data-label": "模型/执行器",
                                                    // 缺模型：就地给绑定入口，不必进详情页
                                                    if needs_model {
                                                        button {
                                                            class: "btn hud-btn btn-warning btn-xs",
                                                            onclick: move |_| bind_model_target.set(Some((id_bind.clone(), bind_name.clone()))),
                                                            "请绑定模型"
                                                        }
                                                    } else if akind == "local" {
                                                        // 点击弹信息卡（基础信息 + 最近统计），卡片内跳详情页
                                                        ModelProviderBubble {
                                                            provider_id: amp.clone(),
                                                            provider_label: model_label.clone(),
                                                        }
                                                    } else {
                                                        span { class: "font-mono text-sm", "{model_label}" }
                                                    }
                                                }
                                                td { "data-label": "状态",
                                                    div { class: "flex items-center gap-2",
                                                        span { class: "{agent_lifecycle_badge(astatus)}",
                                                            "{agent_lifecycle_text(astatus)}"
                                                        }
                                                        // 下一步引导：把状态推进按钮直接放进列表，
                                                        // 用户可在此一路点完（择业 → 面试 → 入职），无需进详情页
                                                        if let Some(label) = next_label {
                                                            if needs_model {
                                                                button {
                                                                    class: "btn hud-btn btn-xs btn-ghost",
                                                                    disabled: true,
                                                                    title: "请先绑定对话模型",
                                                                    "{label}"
                                                                }
                                                            } else {
                                                                button {
                                                                    class: "btn hud-btn btn-primary btn-xs",
                                                                    onclick: move |_| handle_onboard(id_onboard.clone(), astatus),
                                                                    "{label}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                td { "data-label": "操作",
                                                    // 退出类动作唯一入口：入职前（未产生业务交互）可删；
                                                    // 已入职（在役/交接中）后删除不再适用，按钮切换为离职流转，
                                                    // 文案按状态区分两段式（与后端 delete_agent 门禁对齐）
                                                    if agent_deletable(astatus) {
                                                        button { class: "btn hud-btn btn-error btn-sm",
                                                            onclick: move |_| {
                                                                pending_delete_id.set(id_delete.clone());
                                                                show_delete_confirm.set(true);
                                                            },
                                                            "删除"
                                                        }
                                                    } else {
                                                        button { class: "btn hud-btn btn-warning btn-sm",
                                                            onclick: move |_| offboard_confirm.set(Some((id_offboard.clone(), astatus))),
                                                            "{offboard_action_label(astatus)}"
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
                }
            }
        }


        // ===== 本地 Agent 创建弹窗（独立组件，条件渲染：关闭即卸载重置）=====
        {show_add_modal().then(|| rsx! {
            CreateAgentModal { on_close: on_close_create }
        })}

        // ===== 入职弹窗（选包）：待入职 Agent 点击「入职」后弹出 =====
        {onboard_agent_id().map(|aid| rsx! {
            OnboardModal { key: "{aid}", agent_id: aid, on_close: on_close_onboard }
        })}

        // ===== 绑定模型弹窗：列表「请绑定模型」入口 =====
        {bind_model_target().map(|(aid, aname)| rsx! {
            BindModelModal { key: "{aid}", agent_id: aid, agent_name: aname, on_close: on_close_bind_model }
        })}

        // ===== 外部 Agent 创建弹窗 =====
        Modal {
            title: "创建外部 Agent".to_string(),
            show: show_external_modal(),
            on_close: close_external_modal,
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| close_external_modal.call(()), "取消" }
                button { class: "btn hud-btn btn-success", disabled: ext_creating(), onclick: handle_create_external,
                    if ext_creating() { "创建中..." } else { "创建" }
                }
            },
            div { class: "space-y-4",
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "Agent 类型 *" }
                    }
                    select { class: "select select-bordered w-full", value: "{ext_kind}",
                        onchange: move |e| {
                            let k = e.value();
                            if k == "remote" {
                                ext_protocol.set("a2a".to_string());
                                ext_command.set(String::new());
                            } else if ext_protocol() == "a2a" {
                                // 从 remote 切回 cli：清空旧命令，避免与通用 CLI 协议错配
                                ext_protocol.set("generic_cli".to_string());
                                ext_command.set(String::new());
                            }
                            ext_kind.set(k);
                        },
                        option { value: "cli", "CLI 子进程（Codex / Claude Code / WorkBuddy / Trae 等）" }
                        option { value: "remote", "远程 A2A Agent" }
                    }
                }
                if ext_kind() == "cli" {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "下游协议 *" }
                            span { class: "label-text-alt", "按协议自动预填命令并展示对应配置项" }
                        }
                        select { class: "select select-bordered w-full", value: "{ext_protocol}",
                            onchange: move |e| {
                                let p = e.value();
                                let default_cmd = match p.as_str() {
                                    "codex_cli" => Some("codex"),
                                    "claude_code_cli" => Some("claude"),
                                    "workbuddy_code_cli" => Some("codebuddy"),
                                    "trae_cli" => Some("traecli"),
                                    _ => None,
                                };
                                ext_kind.set("cli".to_string());
                                // 显式协议优先于按命令推断：切协议时同步预填对应默认命令，
                                // 避免出现「协议=codex_cli、命令=claude」的静默错配
                                ext_command.set(default_cmd.unwrap_or("").to_string());
                                ext_protocol.set(p);
                            },
                            option { value: "generic_cli", "通用 CLI（stdin → stdout）" }
                            option { value: "codex_cli", "Codex CLI（codex exec）" }
                            option { value: "claude_code_cli", "Claude Code CLI（claude -p）" }
                            option { value: "workbuddy_code_cli", "WorkBuddy / CodeBuddy CLI" }
                            option { value: "trae_cli", "Trae CLI（traecli exec）" }
                        }
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "Agent 名称 *" }
                    }
                    input { class: "input input-bordered w-full", value: "{ext_name}",
                        oninput: move |e| ext_name.set(e.value()), placeholder: "请输入 Agent 名称" }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "角色（多选）" }
                        span { class: "label-text-alt", "用于路由匹配" }
                    }
                    div { class: "flex flex-wrap gap-2 mb-2",
                        {
                            const PRESET_ROLES: &[(&str, &str)] = &[
                                ("reception", "Web前台接待"),
                                ("feishu_reception", "飞书前台接待"),
                                ("a2a_gateway", "A2A网关"),
                                ("code_assistant", "代码助手"),
                            ];
                            PRESET_ROLES.iter().map(|(key, label)| {
                                let key_clone = key.to_string();
                                let selected = ext_roles().iter().any(|r| r == key);
                                let cls = if selected {
                                    "btn hud-btn btn-success btn-sm"
                                } else {
                                    "btn hud-btn btn-outline btn-sm"
                                };
                                rsx! {
                                    button { class: cls,
                                        onclick: move |_| {
                                            let mut v = ext_roles();
                                            if let Some(pos) = v.iter().position(|x| x == key_clone.as_str()) {
                                                v.remove(pos);
                                            } else {
                                                v.push(key_clone.clone());
                                            }
                                            ext_roles.set(v);
                                        },
                                        "{label}"
                                    }
                                }
                            })
                        }
                    }
                    div { class: "flex flex-wrap gap-2 items-center",
                        if !ext_roles().is_empty() {
                            for role in ext_roles() {
                                span { class: "badge orz-tag badge-lg gap-1",
                                    "{role}",
                                    button { class: "btn hud-btn btn-ghost btn-xs",
                                        onclick: move |_| {
                                            let mut v = ext_roles();
                                            if let Some(pos) = v.iter().position(|x| x == &role) {
                                                v.remove(pos);
                                            }
                                            ext_roles.set(v);
                                        },
                                        "✕"
                                    }
                                }
                            }
                        }
                        input { class: "input input-bordered input-sm flex-1 min-w-[180px]",
                            value: "{ext_roles_input}",
                            placeholder: "自定义角色，回车/逗号添加",
                            oninput: move |e| {
                                let val = e.value();
                                if let Some(comma_pos) = val.find(',') {
                                    let (head, rest) = val.split_at(comma_pos);
                                    let v = head.trim().to_string();
                                    if !v.is_empty() && !ext_roles().iter().any(|r| r == v.as_str()) {
                                        let mut arr = ext_roles();
                                        arr.push(v);
                                        ext_roles.set(arr);
                                    }
                                    ext_roles_input.set(rest[1..].trim().to_string());
                                } else {
                                    ext_roles_input.set(val);
                                }
                            },
                            onkeydown: move |e| {
                                if e.key() == Key::Enter {
                                    e.prevent_default();
                                    let v = ext_roles_input().trim().to_string();
                                    if !v.is_empty() && !ext_roles().iter().any(|r| r == v.as_str()) {
                                        let mut arr = ext_roles();
                                        arr.push(v);
                                        ext_roles.set(arr);
                                    }
                                    ext_roles_input.set(String::new());
                                }
                            }
                        }
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "能力关键词（多选，用于弱匹配）" }
                    }
                    div { class: "flex flex-wrap gap-2 items-center",
                        if !ext_capabilities().is_empty() {
                            for cap in ext_capabilities() {
                                span { class: "badge orz-tag badge-lg gap-1",
                                    "{cap}",
                                    button { class: "btn hud-btn btn-ghost btn-xs",
                                        onclick: move |_| {
                                            let mut v = ext_capabilities();
                                            if let Some(pos) = v.iter().position(|x| x == &cap) {
                                                v.remove(pos);
                                            }
                                            ext_capabilities.set(v);
                                        },
                                        "✕"
                                    }
                                }
                            }
                        }
                        input { class: "input input-bordered input-sm flex-1 min-w-[180px]",
                            value: "{ext_capabilities_input}",
                            placeholder: "自定义能力，回车/逗号添加",
                            oninput: move |e| {
                                let val = e.value();
                                if let Some(comma_pos) = val.find(',') {
                                    let (head, rest) = val.split_at(comma_pos);
                                    let v = head.trim().to_string();
                                    if !v.is_empty() && !ext_capabilities().iter().any(|r| r == v.as_str()) {
                                        let mut arr = ext_capabilities();
                                        arr.push(v);
                                        ext_capabilities.set(arr);
                                    }
                                    ext_capabilities_input.set(rest[1..].trim().to_string());
                                } else {
                                    ext_capabilities_input.set(val);
                                }
                            },
                            onkeydown: move |e| {
                                if e.key() == Key::Enter {
                                    e.prevent_default();
                                    let v = ext_capabilities_input().trim().to_string();
                                    if !v.is_empty() && !ext_capabilities().iter().any(|r| r == v.as_str()) {
                                        let mut arr = ext_capabilities();
                                        arr.push(v);
                                        ext_capabilities.set(arr);
                                    }
                                    ext_capabilities_input.set(String::new());
                                }
                            }
                        }
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "灵魂 / 系统提示词" }
                    }
                    textarea { class: "textarea textarea-bordered w-full", rows: 3,
                        value: "{ext_soul}",
                        oninput: move |e| ext_soul.set(e.value()),
                        placeholder: "外部 Agent 的人设 / 行为准则（可选）"
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "描述" }
                    }
                    textarea { class: "textarea textarea-bordered w-full", value: "{ext_description}",
                        oninput: move |e| ext_description.set(e.value()), placeholder: "Agent 描述（可选，用于列表展示）" }
                }

                // CLI 配置
                if ext_kind() == "cli" {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "启动命令 *" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_command}",
                            oninput: move |e| ext_command.set(e.value()),
                            placeholder: "如：codex、claude、aider" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "命令参数（空格分隔）" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_args_str}",
                            oninput: move |e| ext_args_str.set(e.value()),
                            placeholder: "如：--auto --yes" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "工作目录 *" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_work_dir}",
                            oninput: move |e| ext_work_dir.set(e.value()),
                            placeholder: "/path/to/workdir" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "超时时间（秒）" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_timeout}",
                            oninput: move |e| ext_timeout.set(e.value()),
                            r#type: "number", placeholder: "300" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "自定义 Prompt 模板（可选）" }
                        }
                        textarea { class: "textarea textarea-bordered w-full", value: "{ext_prompt_template}",
                            oninput: move |e| ext_prompt_template.set(e.value()),
                            placeholder: "使用 {{prompt}} 占位符标记 prompt 位置" }
                    }

                    // ===== 归一化运行选项（按协议展示子集）=====
                    div { class: "divider text-xs", "协议运行选项" }
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                        div { class: "form-control w-full",
                            label { class: "label",
                                span { class: "label-text font-medium", "模型" }
                            }
                            input { class: "input input-bordered w-full", value: "{ext_model}",
                                oninput: move |e| ext_model.set(e.value()),
                                placeholder: "如 codex / opus / claude-sonnet" }
                        }
                        div { class: "form-control w-full",
                            label { class: "label",
                                span { class: "label-text font-medium", "推理强度" }
                            }
                            input { class: "input input-bordered w-full", value: "{ext_reasoning_effort}",
                                oninput: move |e| ext_reasoning_effort.set(e.value()),
                                placeholder: "low / medium / high / xhigh" }
                        }
                        div { class: "form-control w-full",
                            label { class: "label",
                                span { class: "label-text font-medium", "输出格式" }
                            }
                            select { class: "select select-bordered w-full", value: "{ext_output_format}",
                                onchange: move |e| ext_output_format.set(e.value()),
                                option { value: "", "默认（text）" }
                                option { value: "text", "text" }
                                option { value: "json", "json" }
                                if ext_protocol() == "claude_code_cli" || ext_protocol() == "workbuddy_code_cli" {
                                    option { value: "stream-json", "stream-json" }
                                }
                            }
                        }
                        div { class: "form-control w-full md:col-span-2",
                            label { class: "label",
                                span { class: "label-text font-medium", "额外可访问目录（每行一个）" }
                            }
                            textarea { class: "textarea textarea-bordered w-full", rows: 2,
                                value: "{ext_add_dirs_str}",
                                oninput: move |e| ext_add_dirs_str.set(e.value()),
                                placeholder: "/path/to/extra/dir" }
                        }
                    }

                    // Codex / Trae 族：沙箱 + 审批 + 非 Git 仓库
                    if ext_protocol() == "codex_cli" || ext_protocol() == "trae_cli" {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "沙箱策略" }
                                }
                                select { class: "select select-bordered w-full", value: "{ext_sandbox}",
                                    onchange: move |e| ext_sandbox.set(e.value()),
                                    option { value: "", "默认" }
                                    option { value: "read-only", "read-only" }
                                    option { value: "workspace-write", "workspace-write" }
                                    option { value: "danger-full-access", "danger-full-access" }
                                }
                            }
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "审批策略" }
                                }
                                select { class: "select select-bordered w-full", value: "{ext_approval_policy}",
                                    onchange: move |e| ext_approval_policy.set(e.value()),
                                    option { value: "", "默认" }
                                    option { value: "never", "never" }
                                    option { value: "on-request", "on-request" }
                                    option { value: "untrusted", "untrusted" }
                                }
                            }
                            label { class: "label cursor-pointer justify-start gap-2",
                                input { r#type: "checkbox", class: "checkbox checkbox-sm",
                                    checked: ext_skip_git_repo_check(),
                                    onchange: move |e| ext_skip_git_repo_check.set(e.checked()) }
                                span { class: "label-text", "允许在非 Git 仓库运行" }
                            }
                        }
                    }

                    // Claude / WorkBuddy 族：权限模式 + 轮次 / 预算
                    if ext_protocol() == "claude_code_cli" || ext_protocol() == "workbuddy_code_cli" {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "权限模式" }
                                }
                                select { class: "select select-bordered w-full", value: "{ext_permission_mode}",
                                    onchange: move |e| ext_permission_mode.set(e.value()),
                                    option { value: "", "默认" }
                                    option { value: "default", "default" }
                                    option { value: "acceptEdits", "acceptEdits" }
                                    option { value: "auto", "auto" }
                                    option { value: "dontAsk", "dontAsk" }
                                    option { value: "plan", "plan" }
                                    option { value: "bypassPermissions", "bypassPermissions" }
                                }
                            }
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "最大轮次" }
                                }
                                input { class: "input input-bordered w-full", value: "{ext_max_turns}",
                                    oninput: move |e| ext_max_turns.set(e.value()),
                                    r#type: "number", placeholder: "如 20" }
                            }
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "预算上限（USD）" }
                                }
                                input { class: "input input-bordered w-full", value: "{ext_max_budget_usd}",
                                    oninput: move |e| ext_max_budget_usd.set(e.value()),
                                    r#type: "number", placeholder: "如 1.5" }
                            }
                        }
                    }

                    if ext_protocol() != "generic_cli" {
                        label { class: "label cursor-pointer justify-start gap-2",
                            input { r#type: "checkbox", class: "checkbox checkbox-sm",
                                checked: ext_dangerously_skip_permissions(),
                                onchange: move |e| ext_dangerously_skip_permissions.set(e.checked()) }
                            span { class: "label-text", "跳过权限确认（高危，仅在隔离环境开启）" }
                        }
                    }
                }

                // Remote 配置
                if ext_kind() == "remote" {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "A2A Server 地址 *" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_endpoint}",
                            oninput: move |e| ext_endpoint.set(e.value()),
                            placeholder: "https://a2a-server.example.com" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "目标 Agent 名称 *" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_agent_name}",
                            oninput: move |e| ext_agent_name.set(e.value()),
                            placeholder: "目标 Agent 的 ID / 名称" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "认证 Token（可选）" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_auth_token}",
                            oninput: move |e| ext_auth_token.set(e.value()),
                            placeholder: "Bearer xxx" }
                    }
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "超时时间（秒）" }
                        }
                        input { class: "input input-bordered w-full", value: "{ext_timeout}",
                            oninput: move |e| ext_timeout.set(e.value()),
                            r#type: "number", placeholder: "300" }
                    }
                }
            }
        }

        ConfirmDialog {
            show: show_delete_confirm(),
            title: "确认删除".to_string(),
            message: "确定删除此 Agent？删除为软删除（数据保留在库，预置 Agent 可通过「同步预置」恢复）。".to_string(),
            on_confirm: move |_| {
                let id = pending_delete_id();
                show_delete_confirm.set(false);
                spawn(async move {
                    if let Err(e) = delete_agent(&id).await {
                        toast.error(format!("删除失败: {}", e));
                    } else {
                        load_data();
                    }
                });
            },
            on_cancel: move |_| {
                show_delete_confirm.set(false);
            }
        }

        // 离职确认弹窗：两段式离职均不可逆，需用户明确确认。
        // 待离职一步额外提示「是否还有正在进行的业务」——在途业务不会被强制终止，
        // 可先「暂不离职」等业务跑完再回来确认。
        ConfirmDialog {
            show: offboard_confirm().is_some(),
            title: "确认离职操作".to_string(),
            message: match offboard_confirm() {
                Some((_, s)) if AgentStatus::from(s) == AgentStatus::Onboarded => {
                    "该 Agent 已入职，办理离职后将进入交接期：不再接受新业务，已在运行的业务仍会执行完成。是否办理离职？".to_string()
                }
                _ => {
                    "该 Agent 处于待离职（交接中）。是否还有正在进行的业务？在途业务不会被强制终止，可先暂不离职等待业务完成；确认离职后业务交接即完成，Agent 正式下线，此操作不可回退。".to_string()
                }
            },
            confirm_text: Some(match offboard_confirm() {
                Some((_, s)) if AgentStatus::from(s) == AgentStatus::Onboarded => {
                    "办理离职".to_string()
                }
                _ => "确认离职".to_string(),
            }),
            cancel_text: Some("暂不离职".to_string()),
            on_confirm: move |_| {
                if let Some((id, s)) = offboard_confirm() {
                    offboard_confirm.set(None);
                    let is_start = AgentStatus::from(s) == AgentStatus::Onboarded;
                    spawn(async move {
                        let result = if is_start {
                            start_agent_offboard(StartAgentOffboardRequest { id: id.clone() }).await
                        } else {
                            complete_agent_offboard(CompleteAgentOffboardRequest { id: id.clone() })
                                .await
                        };
                        match result {
                            Ok(_) => {
                                toast.success(if is_start {
                                    "已发起离职，进入交接期（不再接受新业务，在途业务继续完成）"
                                } else {
                                    "离职流程已完成，业务交接完毕，Agent 已正式下线"
                                });
                                load_data();
                            }
                            Err(e) => toast.error(format!("离职操作失败: {}", e)),
                        }
                    });
                }
            },
            on_cancel: move |_| {
                offboard_confirm.set(None);
            }
        }

        // 同步预置 Agent 弹窗（策略二选一 + 影响清单）
        Modal {
            title: "同步预置 Agent".to_string(),
            show: show_sync_modal(),
            width_class: Some("max-w-2xl".to_string()),
            on_close: move |_| show_sync_modal.set(false),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| show_sync_modal.set(false), "取消" }
                button { class: "btn hud-btn btn-primary", disabled: syncing() || sync_loading(),
                    onclick: confirm_sync,
                    if syncing() { "同步中..." } else { "确认同步" }
                }
            },
            div { class: "space-y-4",
                // 策略选择（二选一）
                div { class: "grid gap-2",
                    div {
                        class: if sync_strategy() == PresetAgentSyncStrategy::Overwrite {
                            "card cursor-pointer border-2 border-primary bg-base-200 transition-colors"
                        } else {
                            "card cursor-pointer border border-base-300 bg-base-200 transition-colors"
                        },
                        onclick: move |_| sync_strategy.set(PresetAgentSyncStrategy::Overwrite),
                        div { class: "card-body p-3",
                            div { class: "font-semibold", "1 · 用 seed 覆盖重置" }
                            div { class: "text-xs text-base-content/70",
                                "在用的同 ID Agent 会把名称、角色、人设等基础信息覆写回默认值（生命周期状态、已装能力包与模型绑定不动）；缺失的自动创建；被误删的自动恢复"
                            }
                        }
                    }
                    div {
                        class: if sync_strategy() == PresetAgentSyncStrategy::OnlyMissing {
                            "card cursor-pointer border-2 border-primary bg-base-200 transition-colors"
                        } else {
                            "card cursor-pointer border border-base-300 bg-base-200 transition-colors"
                        },
                        onclick: move |_| sync_strategy.set(PresetAgentSyncStrategy::OnlyMissing),
                        div { class: "card-body p-3",
                            div { class: "font-semibold", "2 · 保留本地，仅补缺" }
                            div { class: "text-xs text-base-content/70",
                                "在用的 Agent 原样保留，只创建缺失的并恢复被误删的"
                            }
                        }
                    }
                }

                // 影响清单
                if sync_loading() {
                    Loading {}
                } else if let Some(preview) = sync_preview() {
                    {
                        // 汇总文案在 rsx 外计算：嵌套 if 表达式放进 format! 会破坏 rsx 解析
                        let overwrite = sync_strategy() == PresetAgentSyncStrategy::Overwrite;
                        let summary = format!(
                            "seed 共 {} 项：缺失 {} 项将新增，误删 {} 项将恢复，在用 {} 项{}",
                            preview.items.len(),
                            preview.missing_count,
                            preview.deleted_count,
                            preview.existing_count,
                            if overwrite { "将覆盖身份信息" } else { "将保留" }
                        );
                        rsx! {
                            div {
                                div { class: "text-sm mb-2", "{summary}" }
                                div { class: "max-h-56 overflow-y-auto",
                                    for item in preview.items.iter() {
                                        div { class: "flex items-center justify-between gap-2 py-1.5 border-b border-base-300 last:border-0",
                                            div { class: "min-w-0 flex-1",
                                                div { class: "text-sm font-medium truncate", "{item.name}" }
                                                div { class: "text-xs text-base-content/50 font-mono truncate", "{item.id}" }
                                            }
                                            div { class: "flex items-center gap-1 shrink-0",
                                                if item.exists {
                                                    // 模型绑定不在同步范围内：展示本地现状（保留）
                                                    if let Some(ref provider) = item.local_provider_name {
                                                        span { class: "badge orz-tag badge-sm", "模型 {provider} · 保留" }
                                                    } else {
                                                        span { class: "badge orz-tag badge-sm text-warning", "未配模型" }
                                                    }
                                                }
                                                if item.deleted {
                                                    span { class: "badge orz-tag badge-sm text-error", "误删待恢复" }
                                                } else if item.exists {
                                                    if overwrite {
                                                        span { class: "badge orz-tag badge-sm", "将覆盖" }
                                                    } else {
                                                        span { class: "badge orz-tag badge-sm", "将保留" }
                                                    }
                                                } else {
                                                    span { class: "badge orz-tag badge-sm", "将新增" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // 同步进度（后台任务执行中显示）
                if syncing() {
                    div { class: "flex items-center gap-2 text-sm text-base-content/70",
                        Loading { size: "sm" }
                        span { "{sync_progress}" }
                    }
                }

                // 风险提示
                div { class: "text-xs text-base-content/50",
                    "注意：同步只处理基础身份信息，不改模型绑定——已有/恢复的 Agent 保留本地配置的模型；新建的 Agent 未绑模型、停留在初创态，请到 Agent 详情配置对话模型后完成职业匹配与入职。恢复的 Agent 会自动进修补齐能力包。"
                }
            }
        }
        }
    }
}
