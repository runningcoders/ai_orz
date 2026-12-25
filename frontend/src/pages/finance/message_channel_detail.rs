//! 消息渠道详情页 - 展示详情 + 启用/禁用 + 测试连接 + 删除 + 飞书配置编辑
//!
//! 二期凭证引用模式：飞书渠道只存凭证引用（lark_credential_id），
//! 凭证本身在身份凭证页（/finance/identity）飞书区块管理；详情页展示集成状态卡（凭证名 + 用户授权徽标 + 身份模式 + 跳身份凭证页）。
//!
//! 邮箱渠道同走凭证引用模式：只存邮箱机器人凭证引用（email_credential_id）+ 对端收件地址。

use crate::components::hud::HudPanel;
use crate::utils::status::*;
use dioxus::prelude::*;
use dioxus_router::{Link, use_navigator};

use crate::api::email_integration::get_email_integration_status;
use crate::api::finance::{
    delete_message_channel, get_message_channel, list_message_channel_conversations,
    test_message_channel, update_message_channel, update_message_channel_conversation,
    update_message_channel_status,
};
use crate::api::hr::list_agents;
use crate::api::lark_integration::get_lark_integration_status;
use crate::api::organization::list_users;
use crate::api::project::list_projects;
use crate::api::wechat_integration::get_wechat_integration_status;
use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::modal::Modal;
use crate::components::state::{EmptyState, Loading};
use crate::layouts::app_layout::AppLayout;
use crate::store::toast::use_toast;
use common::api::{
    AgentListItem, CreateEmailChannelConfig, CreateLarkChannelConfig, CreateMessageChannelConfig,
    CreateSlackChannelConfig, CreateWebhookChannelConfig, CreateWechatChannelConfig,
    EmailBotCredentialSnapshot, LarkCredentialSnapshot, LarkUserAuthSnapshot, ListAgentsRequest,
    ListProjectsRequest, ProjectListItem, UpdateMessageChannelRequest,
    UpdateMessageChannelStatusRequest, UserListItem, WechatCredentialSnapshot,
};
use common::enums::{ChannelStatus, ChannelType};

#[component]
pub fn FinanceMessageChannelDetail(id: String) -> Element {
    // 方案 B：订阅路由并把 id 同步到响应式 rid，use_resource 绑定 rid，
    // 拉取仅在 id 变化时触发；飞书集成状态为全局数据，独立 resource
    let route = dioxus_router::use_route::<crate::pages::Route>();
    let mut rid = use_signal(String::new);
    if let crate::pages::Route::FinanceMessageChannelDetail { id: route_id } = &route
        && *rid.peek() != *route_id
    {
        rid.set(route_id.clone());
    }
    let toast = use_toast();
    let navigator = use_navigator();

    let mut channel_res = use_resource(move || {
        let id = rid();
        async move { get_message_channel(&id).await }
    });

    // ===== 绑定会话列表（分页；入站路由按会话自动绑定） =====
    const CONVERSATION_PAGE_SIZE: usize = 20;
    let mut conversation_offset = use_signal(|| 0usize);
    // 保存绑定后 +1 触发重新拉取（避免闭包捕获 resource handle 的生命周期问题）
    let mut conversation_refresh = use_signal(|| 0usize);
    let conversations_res = use_resource(move || {
        let id = rid();
        let offset = conversation_offset();
        let _refresh = conversation_refresh();
        async move {
            if id.is_empty() {
                return Ok(common::api::PagedResult {
                    items: Vec::new(),
                    total: 0,
                });
            }
            list_message_channel_conversations(&id, CONVERSATION_PAGE_SIZE, offset).await
        }
    });
    // 路由参数切换（同一路由组件复用）时把分页归零，避免拿上一个渠道的 offset 查询
    let initial_conversation_rid = rid();
    let mut last_conversation_rid = use_signal(move || initial_conversation_rid);
    use_effect(move || {
        let current = rid();
        if current != last_conversation_rid() {
            last_conversation_rid.set(current);
            conversation_offset.set(0);
        }
    });
    // ===== 会话绑定编辑（把群绑到项目 / 改群备注） =====
    // 单条编辑态：同一时刻只编辑一行，记录会话 ID + 暂存的项目/备注。
    let mut editing_conversation_id = use_signal(|| Option::<String>::None);
    let mut edit_conv_project = use_signal(String::new);
    let mut edit_conv_display_name = use_signal(String::new);
    let mut saving_conversation = use_signal(|| false);
    // p2p 会话「绑定用户」编辑态：暂存的用户 ID（空串 = 解绑）
    let mut edit_conv_user = use_signal(String::new);

    let mut toggling = use_signal(|| false);
    let mut testing = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);

    // ===== 配置编辑（通用） =====
    let mut show_edit_modal = use_signal(|| false);
    let mut edit_channel_name = use_signal(String::new);
    let mut edit_agent_id = use_signal(String::new);
    let mut edit_scope_project = use_signal(String::new);
    let mut edit_credential_id = use_signal(String::new);
    let mut edit_identity_mode = use_signal(String::new);
    let mut edit_open_id = use_signal(String::new);
    let mut edit_user_name = use_signal(String::new);
    let mut edit_listen_inbound = use_signal(|| true);
    // 飞书群消息触发策略
    let mut edit_group_trigger = use_signal(|| "mention".to_string());
    let mut edit_group_trigger_prefix = use_signal(String::new);
    let mut edit_group_trigger_timeout = use_signal(String::new);
    // 入站回执：飞书用表情，微信用一次性 typing
    let mut edit_receipt_mode = use_signal(|| "judged".to_string());
    // WeChat（iLink）
    let mut edit_wechat_credential_id = use_signal(String::new);
    let mut edit_wechat_peer_id = use_signal(String::new);
    let mut edit_wechat_listen_inbound = use_signal(|| true);
    let mut edit_wechat_typing = use_signal(|| true);
    // Email（凭证引用模式：只存凭证引用 + 对端地址）
    let mut edit_email_credential_id = use_signal(String::new);
    let mut edit_email_to_address = use_signal(String::new);
    // Slack
    let mut edit_slack_channel_id = use_signal(String::new);
    // Webhook
    let mut edit_webhook_method = use_signal(String::new);
    let mut edit_webhook_body_template = use_signal(String::new);
    let mut saving = use_signal(|| false);

    // ===== 微信 iLink 凭证下拉（聚合端点，独立 resource） =====
    let mut wechat_credentials = use_signal(Vec::<WechatCredentialSnapshot>::new);
    let wechat_res = use_resource(move || async { get_wechat_integration_status().await });
    use_effect(move || {
        if let Some(Ok(status)) = wechat_res.read().as_ref() {
            wechat_credentials.set(status.credentials.clone());
        }
    });

    // ===== 邮箱机器人凭证下拉（聚合端点，独立 resource；platform 留空取全部提供商） =====
    let mut email_credentials = use_signal(Vec::<EmailBotCredentialSnapshot>::new);
    let email_res = use_resource(move || async { get_email_integration_status("").await });
    use_effect(move || {
        if let Some(Ok(status)) = email_res.read().as_ref() {
            email_credentials.set(status.credentials.clone());
        }
    });

    // ===== 飞书集成快照（凭证下拉 + 用户授权徽标） =====
    let mut lark_credentials = use_signal(Vec::<LarkCredentialSnapshot>::new);
    let mut lark_user_auth = use_signal(LarkUserAuthSnapshot::default);

    // 飞书集成状态为全局数据，独立 resource，结果同步到信号供渲染使用
    let lark_res = use_resource(move || async { get_lark_integration_status().await });
    use_effect(move || {
        if let Some(Ok(status)) = lark_res.read().as_ref() {
            lark_credentials.set(status.credentials.clone());
            lark_user_auth.set(status.user_auth.clone());
        }
    });

    // ===== Agent 下拉（编辑弹窗「关联 Agent」用；组织内 Agent 全量，一次拉完） =====
    let mut agents = use_signal(Vec::<AgentListItem>::new);
    use_effect(move || {
        spawn(async move {
            if let Ok(page) = list_agents(ListAgentsRequest::default()).await {
                agents.set(page.items);
            }
        });
    });

    // ===== 项目下拉（编辑弹窗「所属项目」用） =====
    let mut projects = use_signal(Vec::<ProjectListItem>::new);
    use_effect(move || {
        spawn(async move {
            if let Ok(page) = list_projects(ListProjectsRequest::default()).await {
                projects.set(page.items);
            }
        });
    });

    // ===== 用户下拉（p2p 会话「绑定用户」用；复用既有 list_users，一次拉完） =====
    let mut users = use_signal(Vec::<UserListItem>::new);
    use_effect(move || {
        spawn(async move {
            if let Ok(resp) = list_users().await {
                users.set(resp.data);
            }
        });
    });

    let mut on_toggle = {
        let id = id.clone();
        move |new_status: ChannelStatus| {
            let id = id.clone();
            toggling.set(true);
            spawn(async move {
                match update_message_channel_status(UpdateMessageChannelStatusRequest {
                    id: id.clone(),
                    status: new_status,
                })
                .await
                {
                    Ok(_) => {
                        toast.success(if new_status == ChannelStatus::Active {
                            "已启用"
                        } else {
                            "已禁用"
                        });
                        match get_message_channel(&id).await {
                            Ok(c) => channel_res.set(Some(Ok(c))),
                            Err(e) => toast.error(format!("刷新失败: {}", e)),
                        }
                    }
                    Err(e) => toast.error(&e),
                }
                toggling.set(false);
            });
        }
    };

    let on_test = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            testing.set(true);
            spawn(async move {
                match test_message_channel(&id).await {
                    Ok(resp) => {
                        if resp.success {
                            toast.success("连接测试通过");
                        } else {
                            toast.error(format!("连接失败: {}", resp.error.unwrap_or_default()));
                        }
                    }
                    Err(e) => toast.error(format!("测试失败: {}", e)),
                }
                testing.set(false);
            });
        }
    };

    let on_delete = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            show_delete_confirm.set(false);
            spawn(async move {
                match delete_message_channel(&id).await {
                    Ok(_) => {
                        toast.success("已删除");
                        let _ = navigator.push("/finance/message-channels".to_string());
                    }
                    Err(e) => toast.error(format!("删除失败: {}", e)),
                }
            });
        }
    };

    // 打开编辑弹窗：预填当前所有类型字段
    let on_open_edit = {
        move |_| {
            let current = channel_res
                .read()
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .cloned();
            if let Some(c) = &current {
                edit_channel_name.set(c.channel_name.clone());
                edit_agent_id.set(c.agent_id.clone().unwrap_or_default());
                edit_scope_project.set(c.scope_project.clone().unwrap_or_default());
                // 从嵌套 config 读取
                let cfg = c.config.as_ref();
                edit_credential_id.set(
                    cfg.and_then(|c| c.lark.as_ref())
                        .and_then(|l| l.credential_id.clone())
                        .unwrap_or_default(),
                );
                edit_identity_mode.set(
                    cfg.and_then(|c| c.lark.as_ref())
                        .and_then(|l| l.identity_mode.clone())
                        .unwrap_or_default(),
                );
                edit_open_id.set(
                    cfg.and_then(|c| c.lark.as_ref())
                        .and_then(|l| l.open_id.clone())
                        .unwrap_or_default(),
                );
                edit_user_name.set(
                    cfg.and_then(|c| c.lark.as_ref())
                        .and_then(|l| l.user_name.clone())
                        .unwrap_or_default(),
                );
                edit_listen_inbound.set(
                    cfg.and_then(|c| c.lark.as_ref())
                        .map(|l| l.listen_inbound)
                        .unwrap_or(true),
                );
                edit_group_trigger.set(
                    cfg.and_then(|c| c.group_trigger.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "mention".to_string()),
                );
                edit_group_trigger_prefix.set(
                    cfg.and_then(|c| c.group_trigger_prefix.clone())
                        .unwrap_or_default(),
                );
                edit_group_trigger_timeout.set(
                    cfg.and_then(|c| c.group_trigger_timeout_ms)
                        .map(|ms| ms.to_string())
                        .unwrap_or_default(),
                );
                // 历史值 addressed / all 统一显示为 judged（后端同样归一）
                edit_receipt_mode.set(
                    if cfg
                        .and_then(|c| c.receipt_mode.as_deref())
                        .is_some_and(|m| m.eq_ignore_ascii_case("off"))
                    {
                        "off"
                    } else {
                        "judged"
                    }
                    .to_string(),
                );
                edit_wechat_typing.set(cfg.and_then(|c| c.wechat_typing_enabled).unwrap_or(true));
                edit_wechat_credential_id.set(
                    cfg.and_then(|c| c.wechat.as_ref())
                        .and_then(|w| w.credential_id.clone())
                        .unwrap_or_default(),
                );
                edit_wechat_peer_id.set(
                    cfg.and_then(|c| c.wechat.as_ref())
                        .and_then(|w| w.peer_id.clone())
                        .unwrap_or_default(),
                );
                edit_wechat_listen_inbound.set(
                    cfg.and_then(|c| c.wechat.as_ref())
                        .map(|w| w.listen_inbound)
                        .unwrap_or(true),
                );
                edit_email_credential_id.set(
                    cfg.and_then(|c| c.email.as_ref())
                        .and_then(|e| e.credential_id.clone())
                        .unwrap_or_default(),
                );
                edit_email_to_address.set(
                    cfg.and_then(|c| c.email.as_ref())
                        .and_then(|e| e.to_address.clone())
                        .unwrap_or_default(),
                );
                edit_slack_channel_id.set(
                    cfg.and_then(|c| c.slack.as_ref())
                        .and_then(|s| s.channel_id.clone())
                        .unwrap_or_default(),
                );
                edit_webhook_method.set(
                    cfg.and_then(|c| c.webhook.as_ref())
                        .and_then(|w| w.method.clone())
                        .unwrap_or_default(),
                );
                edit_webhook_body_template.set(
                    cfg.and_then(|c| c.webhook.as_ref())
                        .and_then(|w| w.body_template.clone())
                        .unwrap_or_default(),
                );
            }
            show_edit_modal.set(true);
        }
    };

    let on_save_edit = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            let current = channel_res
                .read()
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .cloned();
            let channel_type = current
                .as_ref()
                .map(|c| c.channel_type)
                .unwrap_or(ChannelType::Lark);
            saving.set(true);
            spawn(async move {
                let channel_name = edit_channel_name();
                let agent_id = edit_agent_id();
                let scope_project = edit_scope_project();
                if channel_name.trim().is_empty() {
                    toast.error("渠道名称不能为空");
                    saving.set(false);
                    return;
                }
                let credential_id = edit_credential_id();
                let identity_mode = edit_identity_mode();
                let open_id = edit_open_id();
                let user_name = edit_user_name();
                let wechat_credential_id = edit_wechat_credential_id();
                let wechat_peer_id = edit_wechat_peer_id();
                let email_credential_id = edit_email_credential_id();
                let email_to_address = edit_email_to_address();
                let slack_channel_id = edit_slack_channel_id();
                let webhook_method = edit_webhook_method();
                let webhook_body_template = edit_webhook_body_template();

                // 凭证强制有值：引用型渠道（飞书 / 微信 / 邮箱）没有凭证 = 收发全废的僵尸渠道。
                // 协议里 None 的语义是「不修改」，选空会被静默忽略（刷新后凭据还在），
                // 所以在这里拦死；要停用渠道请用「禁用」或「删除」，而不是清空凭证。
                if channel_type == ChannelType::Lark && credential_id.trim().is_empty() {
                    toast.error("请选择飞书应用凭证");
                    saving.set(false);
                    return;
                }
                if channel_type == ChannelType::Wechat && wechat_credential_id.trim().is_empty() {
                    toast.error("请选择微信 iLink 凭证");
                    saving.set(false);
                    return;
                }
                if channel_type == ChannelType::Email && email_credential_id.trim().is_empty() {
                    toast.error("请选择邮箱机器人凭证");
                    saving.set(false);
                    return;
                }

                let req = UpdateMessageChannelRequest {
                    id: id.clone(),
                    user_id: None,
                    // 留空 = 解除绑定：提交清除哨兵（None 的协议语义是「不修改」）
                    agent_id: if agent_id.trim().is_empty() {
                        Some(common::constants::sentinel::CLEAR_FIELD_SENTINEL.to_string())
                    } else {
                        Some(agent_id)
                    },
                    // 留空 = 解除项目绑定：提交清除哨兵（None 的协议语义是「不修改」）
                    scope_project: if scope_project.trim().is_empty() {
                        Some(common::constants::sentinel::CLEAR_FIELD_SENTINEL.to_string())
                    } else {
                        Some(scope_project)
                    },
                    channel_type: None,
                    channel_name: Some(channel_name),
                    webhook_url: None,
                    access_token: None,
                    secret: None,
                    config: Some(CreateMessageChannelConfig {
                        // 目前仅飞书支持群聊配置；其他渠道留空
                        group_trigger: if channel_type == ChannelType::Lark {
                            Some(edit_group_trigger())
                        } else {
                            None
                        },
                        group_trigger_prefix: if channel_type == ChannelType::Lark {
                            let prefix = edit_group_trigger_prefix();
                            if prefix.trim().is_empty() {
                                None
                            } else {
                                Some(prefix)
                            }
                        } else {
                            None
                        },
                        group_trigger_timeout_ms: if channel_type == ChannelType::Lark {
                            edit_group_trigger_timeout().trim().parse::<u64>().ok()
                        } else {
                            None
                        },
                        receipt_mode: if channel_type == ChannelType::Lark {
                            Some(edit_receipt_mode())
                        } else {
                            None
                        },
                        receipt_processing_emojis: None,
                        receipt_skipped_emojis: None,
                        receipt_undetermined_emojis: None,
                        wechat_typing_enabled: if channel_type == ChannelType::Wechat {
                            Some(edit_wechat_typing())
                        } else {
                            None
                        },
                        lark: if channel_type == ChannelType::Lark {
                            Some(CreateLarkChannelConfig {
                                credential_id: if credential_id.trim().is_empty() {
                                    None
                                } else {
                                    Some(credential_id)
                                },
                                identity_mode: if identity_mode.trim().is_empty() {
                                    None
                                } else {
                                    Some(identity_mode)
                                },
                                open_id: if open_id.trim().is_empty() {
                                    None
                                } else {
                                    Some(open_id)
                                },
                                user_name: if user_name.trim().is_empty() {
                                    None
                                } else {
                                    Some(user_name)
                                },
                                listen_inbound: Some(edit_listen_inbound()),
                            })
                        } else {
                            None
                        },
                        wechat: if channel_type == ChannelType::Wechat {
                            Some(CreateWechatChannelConfig {
                                credential_id: if wechat_credential_id.trim().is_empty() {
                                    None
                                } else {
                                    Some(wechat_credential_id)
                                },
                                peer_id: if wechat_peer_id.trim().is_empty() {
                                    None
                                } else {
                                    Some(wechat_peer_id)
                                },
                                listen_inbound: Some(edit_wechat_listen_inbound()),
                            })
                        } else {
                            None
                        },
                        email: if channel_type == ChannelType::Email {
                            Some(CreateEmailChannelConfig {
                                credential_id: if email_credential_id.trim().is_empty() {
                                    None
                                } else {
                                    Some(email_credential_id)
                                },
                                to_address: if email_to_address.trim().is_empty() {
                                    None
                                } else {
                                    Some(email_to_address)
                                },
                            })
                        } else {
                            None
                        },
                        slack: if channel_type == ChannelType::Slack {
                            Some(CreateSlackChannelConfig {
                                bot_token: None,
                                channel_id: if slack_channel_id.trim().is_empty() {
                                    None
                                } else {
                                    Some(slack_channel_id)
                                },
                            })
                        } else {
                            None
                        },
                        webhook: if channel_type == ChannelType::Webhook {
                            Some(CreateWebhookChannelConfig {
                                method: if webhook_method.trim().is_empty() {
                                    None
                                } else {
                                    Some(webhook_method)
                                },
                                body_template: if webhook_body_template.trim().is_empty() {
                                    None
                                } else {
                                    Some(webhook_body_template)
                                },
                            })
                        } else {
                            None
                        },
                    }),
                };
                match update_message_channel(req).await {
                    Ok(_) => {
                        toast.success("已保存，建议重新运行连接测试");
                        show_edit_modal.set(false);
                        match get_message_channel(&id).await {
                            Ok(c) => channel_res.set(Some(Ok(c))),
                            Err(e) => toast.error(format!("刷新失败: {}", e)),
                        }
                    }
                    Err(e) => toast.error(format!("保存失败: {}", e)),
                }
                saving.set(false);
            });
        }
    };

    let channel_data = channel_res
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .cloned();
    // 加载失败时（Some(Err)）取出错误文案，供下方 else 分支显式展示
    let channel_err_msg = channel_res
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().err())
        .map(|e| format!("加载失败: {}", e));
    let agents_list = agents.read().clone();
    let projects_list = projects.read().clone();
    let credentials_list = lark_credentials.read().clone();
    let wechat_credentials_list = wechat_credentials.read().clone();
    let email_credentials_list = email_credentials.read().clone();
    let user_auth = lark_user_auth.read().clone();
    let edit_credential_value = edit_credential_id();
    let edit_wechat_credential_value = edit_wechat_credential_id();
    let edit_email_credential_value = edit_email_credential_id();
    let edit_mode_value = edit_identity_mode();
    let edit_group_trigger_value = edit_group_trigger();
    let edit_group_trigger_prefix_value = edit_group_trigger_prefix();
    let edit_group_trigger_timeout_value = edit_group_trigger_timeout();
    let edit_receipt_mode_value = edit_receipt_mode();
    let edit_wechat_typing_value = edit_wechat_typing();
    let user_auth_suffix = user_auth
        .user_name
        .as_deref()
        .map(|n| format!("（{}）", n))
        .unwrap_or_default();

    rsx! {
        AppLayout {
            div { class: "mb-6 flex items-center justify-between",
                h1 { class: "text-2xl font-bold", "消息渠道详情" }
                Link { class: "btn hud-btn btn-ghost", to: crate::pages::Route::FinanceMessageChannels {}, "← 返回列表" }
            }
            if channel_res.read().as_ref().is_none() {
                Loading {}
            } else if let Some(c) = channel_data.clone() {
                {
                    let cfg = c.config.as_ref();
                    let lark_cfg = cfg.and_then(|c| c.lark.as_ref());
                    let wechat_cfg = cfg.and_then(|c| c.wechat.as_ref());
                    let email_cfg = cfg.and_then(|c| c.email.as_ref());
                    let slack_cfg = cfg.and_then(|c| c.slack.as_ref());
                    let webhook_cfg = cfg.and_then(|c| c.webhook.as_ref());
                    // 飞书 / 微信 / 邮箱走「渠道仅存凭证引用」模式（config_json 无敏感字段），
                    // Slack / Webhook / A2A 回调仍为直连凭据（access_token / secret / config 敏感项）。
                    let is_credential_ref_channel = matches!(
                        c.channel_type,
                        ChannelType::Lark | ChannelType::Wechat | ChannelType::Email
                    );
                    let credential_bound = match c.channel_type {
                        ChannelType::Lark => lark_cfg.and_then(|l| l.credential_id.as_ref()).is_some(),
                        ChannelType::Wechat => {
                            wechat_cfg.and_then(|w| w.credential_id.as_ref()).is_some()
                        }
                        ChannelType::Email => email_cfg.and_then(|e| e.credential_id.as_ref()).is_some(),
                        _ => false,
                    };
                    rsx! {
                HudPanel { signal: Some(true),
                    title: Some(c.channel_name.clone()),
                    actions: Some(rsx!{
                        if c.channel_type == ChannelType::Lark {
                            button {
                                class: "btn hud-btn btn-ghost btn-sm",
                                onclick: on_open_edit,
                                "✏️ 编辑飞书配置"
                            }
                        } else {
                            button {
                                class: "btn hud-btn btn-ghost btn-sm",
                                onclick: on_open_edit,
                                "✏️ 编辑"
                            }
                        }
                        button {
                            class: "btn hud-btn btn-ghost btn-sm",
                            disabled: toggling(),
                            onclick: move |_| on_toggle(if c.status == ChannelStatus::Active { ChannelStatus::Disabled } else { ChannelStatus::Active }),
                            if c.status == ChannelStatus::Active { "🚫 禁用" } else { "✅ 启用" }
                        }
                        button {
                            class: "btn hud-btn btn-ghost btn-sm",
                            disabled: testing(),
                            onclick: on_test,
                            if testing() { "测试中..." } else { "🔌 测试连接" }
                        }
                        button {
                            class: "btn hud-btn btn-error btn-sm",
                            onclick: move |_| show_delete_confirm.set(true),
                            "🗑 删除"
                        }
                    }),
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                            div {
                                div { class: "text-sm text-base-content/60", "渠道类型" }
                                div { class: "font-mono", "{channel_type_text(c.channel_type)}" }
                            }
                            div {
                                div { class: "text-sm text-base-content/60", "状态" }
                                div { span { class: "{channel_status_badge(c.status)}", "{channel_status_text(c.status)}" } }
                            }
                            if let Some(url) = &c.webhook_url {
                                div {
                                    div { class: "text-sm text-base-content/60", "Webhook URL" }
                                    div { class: "font-mono text-sm break-all", "{url}" }
                                }
                            }
                            if let Some(aid) = &c.agent_id {
                                div {
                                    div { class: "text-sm text-base-content/60", "绑定 Agent" }
                                    div { "{agent_display_name(aid, &agents_list)}" }
                                }
                            }
                            if c.channel_type == ChannelType::Lark {
                                div {
                                    div { class: "text-sm text-base-content/60", "应用凭证" }
                                    div {
                                        if let Some(name) = lark_cfg.and_then(|l| l.credential_name.as_deref()) {
                                            span { class: "badge orz-tag badge-sm", "{name}" }
                                        } else {
                                            span { class: "badge hud-badge badge-warning badge-sm", "未绑定凭证" }
                                        }
                                    }
                                }
                                div {
                                    div { class: "text-sm text-base-content/60", "身份模式" }
                                    div {
                                        span { class: "badge orz-tag badge-sm", "{identity_mode_text(lark_cfg.and_then(|l| l.identity_mode.as_deref()))}" }
                                    }
                                }
                                div {
                                    div { class: "text-sm text-base-content/60", "用户 Open ID" }
                                    div { class: "font-mono",
                                        if let Some(open_id) = lark_cfg.and_then(|l| l.open_id.as_ref()) { "{open_id}" } else { "未配置" }
                                    }
                                }
                                div {
                                    div { class: "text-sm text-base-content/60", "用户昵称" }
                                    div {
                                        if let Some(name) = lark_cfg.and_then(|l| l.user_name.as_ref()) { "{name}" } else { "-" }
                                    }
                                }
                                div {
                                    div { class: "text-sm text-base-content/60", "入站监听" }
                                    div {
                                        if lark_cfg.map(|l| l.listen_inbound).unwrap_or(true) {
                                            span { class: "badge hud-badge badge-success badge-sm", "开启" }
                                        } else {
                                            span { class: "badge hud-badge badge-ghost badge-sm", "关闭（仅出站/lark_cli）" }
                                        }
                                    }
                                }
                            }
                            if c.channel_type == ChannelType::Lark {
                                // ===== 集成状态卡（互为详情：跳身份凭证页飞书区块） =====
                                div { class: "md:col-span-2 border border-base-300 rounded-lg p-3 flex items-center justify-between gap-3 flex-wrap",
                                    div { class: "flex items-center gap-2 flex-wrap",
                                        span { class: "text-sm text-base-content/60", "飞书集成" }
                                        if let Some(name) = lark_cfg.and_then(|l| l.credential_name.as_deref()) {
                                            span { class: "badge orz-tag badge-sm", "凭证：{name}" }
                                        } else {
                                            span { class: "badge hud-badge badge-warning badge-sm", "凭证未绑定" }
                                        }
                                        if user_auth.logged_in {
                                            span { class: "{auth_state_badge(\"用户已授权\")}",
                                                "用户已授权{user_auth_suffix}"
                                            }
                                        } else {
                                            span { class: "{auth_state_badge(\"用户未授权\")}", "用户未授权" }
                                        }
                                    }
                                    Link { class: "btn hud-btn btn-ghost btn-sm", to: crate::pages::Route::FinanceIdentity {}, "管理身份凭证 →" }
                                }
                            }
                            if c.channel_type == ChannelType::Wechat {
                                div { class: "md:col-span-2",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        div {
                                            div { class: "text-sm text-base-content/60", "微信 iLink 凭证" }
                                            div { class: "font-mono",
                                                if let Some(name) = wechat_cfg.and_then(|w| w.credential_name.as_deref()) { "{name}" } else { "未绑定" }
                                            }
                                            div { class: "text-sm text-base-content/60 mt-1", "对端微信用户" }
                                            div { class: "font-mono",
                                                if let Some(peer) = wechat_cfg.and_then(|w| w.peer_id.as_ref()) { "{peer}" } else { "未配置（首条入站自动回填）" }
                                            }
                                        }
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            if wechat_cfg.map(|w| w.listen_inbound).unwrap_or(false) {
                                                span { class: "badge hud-badge badge-sm badge-success", "入站监听中" }
                                            } else {
                                                span { class: "badge hud-badge badge-sm badge-ghost", "入站已关闭" }
                                            }
                                            Link { class: "btn hud-btn btn-ghost btn-sm", to: crate::pages::Route::FinanceIdentity {}, "扫码授权 →" }
                                        }
                                    }
                                }
                            }
                            if c.channel_type == ChannelType::Email {
                                div { class: "md:col-span-2",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        div {
                                            div { class: "text-sm text-base-content/60", "邮箱机器人凭证" }
                                            div { class: "font-mono",
                                                if let Some(name) = email_cfg.and_then(|e| e.credential_name.as_deref()) { "{name}" } else { "未绑定" }
                                            }
                                            div { class: "text-sm text-base-content/60 mt-1", "对端收件地址" }
                                            div { class: "font-mono",
                                                if let Some(to) = email_cfg.and_then(|e| e.to_address.as_ref()) { "{to}" } else { "未配置" }
                                            }
                                        }
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            span { class: "badge hud-badge badge-sm badge-ghost", "一期仅出站推送" }
                                            Link { class: "btn hud-btn btn-ghost btn-sm", to: crate::pages::Route::FinanceIdentity {}, "管理邮箱凭证 →" }
                                        }
                                    }
                                }
                            }
                            if c.channel_type == ChannelType::Slack {
                                div {
                                    div { class: "text-sm text-base-content/60", "Channel ID" }
                                    div { class: "font-mono",
                                        if let Some(id) = slack_cfg.and_then(|s| s.channel_id.as_ref()) { "{id}" } else { "未配置" }
                                    }
                                }
                            }
                            if c.channel_type == ChannelType::Webhook {
                                if let Some(url) = &c.webhook_url {
                                    div {
                                        div { class: "text-sm text-base-content/60", "Webhook URL" }
                                        div { class: "font-mono text-sm break-all", "{url}" }
                                    }
                                }
                                if let Some(method) = webhook_cfg.and_then(|w| w.method.as_ref()) {
                                    div {
                                        div { class: "text-sm text-base-content/60", "HTTP 方法" }
                                        div { span { class: "badge orz-tag badge-sm", "{method}" } }
                                    }
                                }
                                if let Some(tmpl) = webhook_cfg.and_then(|w| w.body_template.as_ref()) {
                                    div { class: "md:col-span-2",
                                        div { class: "text-sm text-base-content/60", "请求体模板" }
                                        pre { class: "font-mono text-xs bg-base-200 p-2 rounded",
                                            style: "white-space: pre-wrap; word-break: break-word;",
                                            "{tmpl}"
                                        }
                                    }
                                }
                            }
                            div {
                                div { class: "text-sm text-base-content/60",
                                    if is_credential_ref_channel { "凭证引用" } else { "凭据状态" }
                                }
                                div { class: "flex gap-2 flex-wrap",
                                    if is_credential_ref_channel {
                                        // 引用模式：渠道本身不存凭据，只看是否绑定了凭证引用
                                        if credential_bound {
                                            span { class: "badge hud-badge badge-success badge-sm", "已绑定凭证" }
                                        } else {
                                            span { class: "badge hud-badge badge-warning badge-sm", "未绑定凭证" }
                                        }
                                    } else {
                                        if c.has_access_token { span { class: "badge hud-badge badge-success badge-sm", "Access Token" } }
                                        if c.has_secret { span { class: "badge hud-badge badge-success badge-sm", "Secret" } }
                                        if c.has_config_secret { span { class: "badge hud-badge badge-success badge-sm", "Config Secret" } }
                                        if !c.has_access_token && !c.has_secret && !c.has_config_secret {
                                            span { class: "text-base-content/50 text-sm", "无凭据" }
                                        }
                                    }
                                }
                            }
                            if let Some(last_push) = c.last_pushed_at {
                                div {
                                    div { class: "text-sm text-base-content/60", "最后推送" }
                                    div { class: "font-mono", "{crate::utils::format_datetime(last_push)}" }
                                }
                            }
                            if let Some(err) = &c.last_error {
                                div { class: "md:col-span-2",
                                    div { class: "text-sm text-error mb-1", "最后推送错误" }
                                    pre {
                                        class: "font-mono text-xs bg-error/10 p-2 rounded",
                                        style: "white-space: pre-wrap; word-break: break-word;",
                                        "{err}"
                                    }
                                }
                            }
                            div {
                                div { class: "text-sm text-base-content/60", "创建时间" }
                                div { class: "font-mono", "{crate::utils::format_datetime(c.created_at)}" }
                            }
                            div {
                                div { class: "text-sm text-base-content/60", "更新时间" }
                                div { class: "font-mono", "{crate::utils::format_datetime(c.updated_at)}" }
                            }
                            // 绑定的外部会话（入站路由：应用 + 租户 + 会话 → 本渠道）
                            if c.channel_type == ChannelType::Lark {
                                div { class: "md:col-span-2 mt-2",
                                    div { class: "text-sm text-base-content/60", "绑定的会话" }
                                    div { class: "text-xs text-base-content/50 mb-2",
                                        "入站消息按「应用 + 租户 + 会话」自动绑定。把群绑到项目后，该项目无来源上下文的回复会直接发到这个群（未绑群则私聊）。"
                                    }
                                    // clone 出快照，避免 read guard 跨越含闭包的 rsx 树导致生命周期冲突
                                    {
                                    let conversations_snapshot = conversations_res.read().clone();
                                    let users_list = users.read().clone();
                                    // 渠道配了专属飞书渠道（lark open_id）：p2p 绑定用户会覆盖专属渠道入站身份
                                    let has_exclusive_lark_channel = lark_cfg
                                        .and_then(|l| l.open_id.as_deref())
                                        .is_some_and(|s| !s.trim().is_empty());
                                    match conversations_snapshot.as_ref() {
                                        None => rsx! { div { class: "text-xs text-base-content/50", "加载中…" } },
                                        Some(Err(e)) => rsx! { div { class: "text-xs text-error", "加载失败：{e}" } },
                                        Some(Ok(page)) => {
                                            let total = page.total;
                                            let start = if total == 0 { 0 } else { conversation_offset() + 1 };
                                            let end = conversation_offset() + page.items.len();
                                            let has_prev = conversation_offset() > 0;
                                            let has_next = end < total;
                                            rsx! {
                                                if page.items.is_empty() {
                                                    div { class: "text-sm text-base-content/50 py-2",
                                                        "暂无绑定会话（收到首条入站消息后自动绑定）"
                                                    }
                                                } else {
                                                    div { class: "overflow-x-auto",
                                                        table { class: "table table-xs",
                                                            thead {
                                                                tr {
                                                                    th { "会话 ID" }
                                                                    th { "类型" }
                                                                    th { "群名 / 备注" }
                                                                    th { "所属项目" }
                                                                    th { "绑定用户" }
                                                                    th { "操作" }
                                                                }
                                                            }
                                                            tbody {
                                                                for item in page.items.iter() {
                                                                    {
                                                                        let conv_id = item.id.clone();
                                                                        // 闭包需要 'static：预 clone 行字段，避免捕获借自快照的 item
                                                                        let item_project = item.project_id.clone().unwrap_or_default();
                                                                        let item_display = item.display_name.clone().unwrap_or_default();
                                                                        let item_user = item.user_id.clone().unwrap_or_default();
                                                                        let is_editing = editing_conversation_id()
                                                                            .as_deref() == Some(conv_id.as_str());
                                                                        let project_name = item.project_id.as_ref()
                                                                            .and_then(|pid| projects().iter().find(|p| p.id == *pid).map(|p| p.name.clone()))
                                                                            .unwrap_or_default();
                                                                        // 项目语义是「群」（group-only）；用户语义是「私聊」（p2p-only）——
                                                                        // 与后端校验同口径；存量未知类型两边都不可绑。
                                                                        let can_bind_project = chat_type_allows_project_binding(&item.chat_type);
                                                                        let can_bind_user = chat_type_allows_user_binding(&item.chat_type);
                                                                        let can_bind = can_bind_project || can_bind_user;
                                                                        let item_chat_type = item.chat_type.clone();
                                                                        let user_name = bound_user_display(item.user_id.as_deref(), &users_list);
                                                                        // 类型标签统一走全站 HUD pill：群=主色、私聊=中性、未知=空心描边（待自愈）
                                                                        let (type_badge, type_label) = match item.chat_type.as_str() {
                                                                            "group" => ("badge hud-badge badge-sm badge-info", "群"),
                                                                            "p2p" => ("badge hud-badge badge-sm badge-ghost", "私聊"),
                                                                            _ => ("badge hud-badge badge-sm badge-outline", "未知"),
                                                                        };
                                                                        rsx! {
                                                                            tr { key: "{conv_id}",
                                                                                td { class: "font-mono text-xs",
                                                                                    div { "{item.chat_id}" }
                                                                                    div { class: "text-base-content/50", "{item.app_id} / {item.tenant_key}" }
                                                                                }
                                                                                td { class: "text-xs",
                                                                                    span { class: type_badge, "{type_label}" }
                                                                                }
                                                                                td { class: "text-xs", "{item.display_name.clone().unwrap_or_default()}" }
                                                                                td { class: "text-xs",
                                                                                    if project_name.is_empty() { "—" } else { "{project_name}" }
                                                                                }
                                                                                td { class: "text-xs", "{user_name}" }
                                                                                td {
                                                                                    button {
                                                                                        class: "btn btn-xs hud-btn btn-ghost",
                                                                                        disabled: !can_bind,
                                                                                        title: if can_bind_project {
                                                                                            "绑定项目 / 改备注"
                                                                                        } else if can_bind_user {
                                                                                            "绑定用户"
                                                                                        } else {
                                                                                            "仅群会话可绑定项目、仅私聊会话可绑定用户"
                                                                                        },
                                                                                        onclick: move |_| {
                                                                                            if !can_bind { return; }
                                                                                            let cid = conv_id.clone();
                                                                                            if editing_conversation_id().as_deref() == Some(cid.as_str()) {
                                                                                                editing_conversation_id.set(None);
                                                                                            } else {
                                                                                                edit_conv_project.set(item_project.clone());
                                                                                                edit_conv_display_name.set(item_display.clone());
                                                                                                edit_conv_user.set(item_user.clone());
                                                                                                editing_conversation_id.set(Some(cid));
                                                                                            }
                                                                                        },
                                                                                        if is_editing { "收起" } else { "绑定" }
                                                                                    }
                                                                                }
                                                                            }
                                                                            if is_editing {
                                                                                tr { key: "{conv_id}-edit",
                                                                                    td { colspan: "6",
                                                                                        div { class: "flex flex-wrap items-center gap-2 py-1",
                                                                                            if can_bind_user {
                                                                                                // 私聊会话：只能绑用户（与后端 p2p-only 同口径）；project_id / display_name 传 None（不改）
                                                                                                select {
                                                                                                    class: "select select-xs select-bordered",
                                                                                                    value: "{edit_conv_user()}",
                                                                                                    onchange: move |e| edit_conv_user.set(e.value()),
                                                                                                    // 条件渲染的行内 select：value 早于 options 挂载会丢选中，必须给每个 option 显式 selected
                                                                                                    {
                                                                                                        let cur = edit_conv_user();
                                                                                                        rsx! {
                                                                                                            option { value: "", selected: cur.is_empty(), "不绑定（解绑用户）" }
                                                                                                            for u in users().iter() {
                                                                                                                {
                                                                                                                    let uid = u.user_id.clone();
                                                                                                                    let uname = user_option_label(u);
                                                                                                                    let is_cur = cur.as_str() == uid.as_str();
                                                                                                                    rsx! { option { key: "{uid}", value: "{uid}", selected: is_cur, "{uname}" } }
                                                                                                                }
                                                                                                            }
                                                                                                        }
                                                                                                    }
                                                                                                }
                                                                                                div { class: "text-xs text-base-content/50",
                                                                                                    if has_exclusive_lark_channel {
                                                                                                        "绑定后此私聊会话将以绑定的用户身份入站（优先于专属渠道）"
                                                                                                    } else {
                                                                                                        "私聊会话绑定用户后，该会话的消息按绑定的用户身份入站"
                                                                                                    }
                                                                                                }
                                                                                            } else if can_bind_project {
                                                                                                // 群会话：保持既有「绑项目 / 改备注」交互，user_id 传 None（不改）
                                                                                                select {
                                                                                                    class: "select select-xs select-bordered",
                                                                                                    value: "{edit_conv_project()}",
                                                                                                    onchange: move |e| edit_conv_project.set(e.value()),
                                                                                                    // 条件渲染的行内 select：value 早于 options 挂载会丢选中，
                                                                                                    // 浏览器回退到首项「不绑定」，导致显示与 signal 里的真实绑定不一致，
                                                                                                    // 保存时又按 signal 提交旧值 —— 必须给每个 option 显式 selected。
                                                                                                    {
                                                                                                        let cur = edit_conv_project();
                                                                                                        rsx! {
                                                                                                            option { value: "", selected: cur.is_empty(), "不绑定（私聊）" }
                                                                                                            for p in projects().iter() {
                                                                                                                {
                                                                                                                    let pid = p.id.clone();
                                                                                                                    let pname = p.name.clone();
                                                                                                                    let is_cur = cur.as_str() == pid.as_str();
                                                                                                                    rsx! { option { key: "{pid}", value: "{pid}", selected: is_cur, "{pname}" } }
                                                                                                                }
                                                                                                            }
                                                                                                        }
                                                                                                    }
                                                                                                }
                                                                                                input {
                                                                                                    class: "input input-xs input-bordered w-40",
                                                                                                    placeholder: "群备注（可选）",
                                                                                                    value: "{edit_conv_display_name()}",
                                                                                                    oninput: move |e| edit_conv_display_name.set(e.value()),
                                                                                                }
                                                                                            }
                                                                                            if can_bind {
                                                                                                button {
                                                                                                    class: "btn btn-xs hud-btn btn-primary",
                                                                                                    disabled: saving_conversation(),
                                                                                                    onclick: {
                                                                                                        let cid = conv_id.clone();
                                                                                                        let channel_id = rid();
                                                                                                        let chat_type = item_chat_type.clone();
                                                                                                        move |_| {
                                                                                                            let cid = cid.clone();
                                                                                                            let channel_id = channel_id.clone();
                                                                                                            // 三态：只动本会话类型对应的字段，另一侧传 None（不改）
                                                                                                            let (pid, uid, name) = conversation_bind_payload(
                                                                                                                chat_type.as_str(),
                                                                                                                edit_conv_project(),
                                                                                                                edit_conv_display_name(),
                                                                                                                edit_conv_user(),
                                                                                                            );
                                                                                                            saving_conversation.set(true);
                                                                                                            spawn(async move {
                                                                                                                let result = update_message_channel_conversation(
                                                                                                                    common::api::UpdateMessageChannelConversationRequest {
                                                                                                                        id: channel_id,
                                                                                                                        conversation_id: cid.clone(),
                                                                                                                        project_id: pid,
                                                                                                                        user_id: uid,
                                                                                                                        display_name: name,
                                                                                                                    },
                                                                                                                ).await;
                                                                                                                saving_conversation.set(false);
                                                                                                                match result {
                                                                                                                    Ok(_) => {
                                                                                                                        toast.success("会话绑定已保存");
                                                                                                                        editing_conversation_id.set(None);
                                                                                                                        conversation_refresh += 1;
                                                                                                                    }
                                                                                                                    Err(e) => toast.error(format!("保存失败: {}", e)),
                                                                                                                }
                                                                                                            });
                                                                                                        }
                                                                                                    },
                                                                                                    "保存"
                                                                                                }
                                                                                                button {
                                                                                                    class: "btn btn-xs hud-btn btn-ghost",
                                                                                                    onclick: move |_| editing_conversation_id.set(None),
                                                                                                    "取消"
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
                                                    div { class: "flex items-center justify-between mt-2",
                                                        div { class: "text-xs text-base-content/60",
                                                            "第 {start}-{end} 条 / 共 {total} 条"
                                                        }
                                                        div { class: "flex gap-2",
                                                            button {
                                                                class: "btn btn-xs hud-btn btn-ghost",
                                                                disabled: !has_prev,
                                                                onclick: move |_| {
                                                                    let next = conversation_offset()
                                                                        .saturating_sub(CONVERSATION_PAGE_SIZE);
                                                                    conversation_offset.set(next);
                                                                },
                                                                "上一页"
                                                            }
                                                            button {
                                                                class: "btn btn-xs hud-btn btn-ghost",
                                                                disabled: !has_next,
                                                                onclick: move |_| {
                                                                    let next = conversation_offset() + CONVERSATION_PAGE_SIZE;
                                                                    conversation_offset.set(next);
                                                                },
                                                                "下一页"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    } // 会话快照块结束
                                }
                            }
                        }
                }
            }
            }
            } else {
                EmptyState { icon: "❓".to_string(), message: channel_err_msg.clone().unwrap_or_else(|| "消息渠道不存在或已被删除".to_string()) }
            }

            ConfirmDialog {
                show: show_delete_confirm(),
                title: "确认删除".to_string(),
                message: "确定删除此消息渠道？此操作不可撤销。若为飞书渠道，其监听连接将一并停止。".to_string(),
                on_confirm: on_delete,
                on_cancel: move |_| show_delete_confirm.set(false),
            }

            Modal {
                title: {
                    let ct = channel_data.as_ref().map(|c| c.channel_type).unwrap_or(ChannelType::Lark);
                    format!("编辑 {} 渠道配置", channel_type_text(ct))
                },
                show: show_edit_modal(),
                on_close: move |_| show_edit_modal.set(false),
                footer: rsx! {
                    button { class: "btn hud-btn btn-ghost", onclick: move |_| show_edit_modal.set(false), "取消" }
                    button { class: "btn hud-btn btn-primary", disabled: saving(), onclick: on_save_edit,
                        if saving() { "保存中..." } else { "保存" }
                    }
                },
                {
                    let ct = channel_data.as_ref().map(|c| c.channel_type).unwrap_or(ChannelType::Lark);
                    rsx! {
                        div { class: "space-y-4",
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "渠道名称 *" }
                                }
                                input { class: "input input-bordered hud-input w-full", value: "{edit_channel_name}",
                                    oninput: move |e| edit_channel_name.set(e.value()), placeholder: "自定义渠道名称" }
                            }
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "关联 Agent" }
                                }
                                select { class: "select select-bordered hud-input w-full", value: "{edit_agent_id}",
                                    onchange: move |e| edit_agent_id.set(e.value()),
                                    if agents_list.is_empty() {
                                        option { value: "", "暂无可用 Agent" }
                                    } else {
                                        option { value: "", "不关联 Agent" }
                                        for agent in agents_list.iter() {
                                            option {
                                                key: "{agent.id}",
                                                value: "{agent.id}",
                                                selected: edit_agent_id() == agent.id.clone(),
                                                "{agent.name}"
                                            }
                                        }
                                    }
                                }
                                label { class: "label",
                                    span { class: "label-text-alt text-base-content/60", "留空保存即解除与 Agent 的绑定关系" }
                                }
                            }
                            div { class: "form-control w-full",
                                label { class: "label",
                                    span { class: "label-text font-medium", "所属项目（项目群渠道）" }
                                }
                                select { class: "select select-bordered hud-input w-full", value: "{edit_scope_project}",
                                    onchange: move |e| edit_scope_project.set(e.value()),
                                    option { value: "", "不绑定（通用渠道，所有项目）" }
                                    for project in projects_list.iter() {
                                        option {
                                            key: "{project.id}",
                                            value: "{project.id}",
                                            selected: edit_scope_project() == project.id.clone(),
                                            "{project.name}"
                                        }
                                    }
                                }
                                label { class: "label",
                                    span { class: "label-text-alt text-base-content/60", "留空保存即解除项目绑定（回到通用渠道）" }
                                }
                            }
                            if ct == ChannelType::Lark {
                                div { class: "hud-divider divider", "飞书专属配置" }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text font-medium", "应用凭证 *" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_credential_value}",
                                        onchange: move |e| edit_credential_id.set(e.value()),
                                        // 占位项不可回选：凭证是引用型渠道的必填项，没有凭证的渠道收/发全废
                                        option { value: "", disabled: true, selected: edit_credential_value.is_empty(), "请选择已绑定的应用凭证" }
                                        for cred in credentials_list.iter() {
                                            {
                                                let cid = cred.credential_id.clone();
                                                let cname = cred.name.clone();
                                                let capp = cred.app_id.clone();
                                                // Modal 条件渲染：select 的 value 早于 options 挂载，只靠 value 会丢选中
                                                let is_cur = cid == edit_credential_value;
                                                rsx! { option { key: "{cid}", value: "{cid}", selected: is_cur, "{cname}（{capp}）" } }
                                            }
                                        }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt", "凭证在「财务管理 → 身份凭证」管理；更换凭证将触发监听重建联" }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text font-medium", "身份模式" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_mode_value}",
                                        onchange: move |e| edit_identity_mode.set(e.value()),
                                        option { value: "", selected: edit_mode_value.is_empty(), "自动（auto）" }
                                        option { value: "bot", selected: edit_mode_value == "bot", "应用身份（bot）" }
                                        option { value: "user", selected: edit_mode_value == "user", "用户身份（user）" }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "用户 Open ID" }
                                    }
                                    input { class: "input input-bordered hud-input w-full font-mono", value: "{edit_open_id}",
                                        oninput: move |e| edit_open_id.set(e.value()), placeholder: "ou_xxx" }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "用户昵称" }
                                    }
                                    input { class: "input input-bordered hud-input w-full", value: "{edit_user_name}",
                                        oninput: move |e| edit_user_name.set(e.value()), placeholder: "可选" }
                                }
                                // 单一路径：label 整行可点靠原生转发，onchange 读 e.checked() 真实勾选态，不做信号盲切防双触发
                                label { class: "flex cursor-pointer select-none items-center gap-3 rounded-box border border-base-300 bg-base-200 px-3 py-2.5",
                                    input {
                                        class: "checkbox checkbox-sm checkbox-primary",
                                        r#type: "checkbox",
                                        checked: edit_listen_inbound(),
                                        onchange: move |e| edit_listen_inbound.set(e.checked()),
                                    }
                                    div {
                                        div { class: "text-sm font-medium", "入站监听" }
                                        div { class: "text-xs text-base-content/60",
                                            "接收该应用的飞书私信消息；关闭后仅用于出站推送与 lark_cli 工具身份"
                                        }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text font-medium", "群消息触发策略" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_group_trigger_value}",
                                        onchange: move |e| edit_group_trigger.set(e.value()),
                                        option { value: "mention", "仅 @ 机器人（推荐，平台默认只推送这类消息）" }
                                        option { value: "all", "全部群消息（未 @ 的交给小脑判断，判不了不处理）" }
                                        option { value: "prefix", "仅指定前缀开头的消息" }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt", "私聊消息不受该策略影响，始终处理" }
                                    }
                                }
                                if edit_group_trigger_value == "prefix" {
                                    div { class: "form-control w-full",
                                        label { class: "label",
                                            span { class: "label-text font-medium", "触发前缀" }
                                        }
                                        input { class: "input input-bordered hud-input w-full font-mono", value: "{edit_group_trigger_prefix_value}",
                                            oninput: move |e| edit_group_trigger_prefix.set(e.value()),
                                            placeholder: "例如 /ai" }
                                    }
                                }
                                if edit_group_trigger_value == "all" {
                                    div { class: "form-control w-full",
                                        label { class: "label",
                                            span { class: "label-text font-medium", "小脑判定超时（毫秒）" }
                                        }
                                        input { class: "input input-bordered hud-input w-full font-mono", value: "{edit_group_trigger_timeout_value}",
                                            oninput: move |e| edit_group_trigger_timeout.set(e.value()),
                                            placeholder: "留空使用默认 1000，范围 200~5000" }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text font-medium", "入站回执（看到了但不处理）" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_receipt_mode_value}",
                                        onchange: move |e| edit_receipt_mode.set(e.value()),
                                        option { value: "judged", "小脑判定无需回复时就回表情（推荐）" }
                                        option { value: "off", "不发送「看到了」表情" }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt", "确定处理（含 @ 机器人）始终回「处理中」表情；该设置只控制「看到了但不处理」" }
                                    }
                                }
                            }
                            if ct == ChannelType::Wechat {
                                div { class: "hud-divider divider", "微信 iLink 专属配置" }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text font-medium", "iLink 凭证 *" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_wechat_credential_value}",
                                        onchange: move |e| edit_wechat_credential_id.set(e.value()),
                                        // 占位项不可回选：凭证是引用型渠道的必填项，没有凭证的渠道收/发全废
                                        option { value: "", disabled: true, selected: edit_wechat_credential_value.is_empty(), "请选择已扫码授权的 iLink 凭证" }
                                        for cred in wechat_credentials_list.iter() {
                                            {
                                                let cid = cred.credential_id.clone();
                                                let cname = cred.name.clone();
                                                let cbot = cred.bot_id.clone();
                                                // Modal 条件渲染：select 的 value 早于 options 挂载，只靠 value 会丢选中
                                                let is_cur = cid == edit_wechat_credential_value;
                                                rsx! { option { key: "{cid}", value: "{cid}", selected: is_cur, "{cname}（{cbot}）" } }
                                            }
                                        }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt", "凭证在「财务管理 → 身份凭证」扫码授权；更换凭证将按指纹重建长轮询" }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "对端微信用户 ID" }
                                    }
                                    input { class: "input input-bordered hud-input w-full font-mono", value: "{edit_wechat_peer_id}",
                                        oninput: move |e| edit_wechat_peer_id.set(e.value()),
                                        placeholder: "可留空：首条入站消息到达时自动回填" }
                                }
                                // 单一路径：label 整行可点靠原生转发，onchange 读 e.checked() 真实勾选态，不做信号盲切防双触发
                                label { class: "flex cursor-pointer select-none items-center gap-3 rounded-box border border-base-300 bg-base-200 px-3 py-2.5",
                                    input {
                                        class: "checkbox checkbox-sm checkbox-primary",
                                        r#type: "checkbox",
                                        checked: edit_wechat_listen_inbound(),
                                        onchange: move |e| edit_wechat_listen_inbound.set(e.checked()),
                                    }
                                    div {
                                        div { class: "text-sm font-medium", "入站监听" }
                                        div { class: "text-xs text-base-content/60",
                                            "建立 iLink 长轮询接收该 bot 的私信；关闭后仅用于出站推送"
                                        }
                                    }
                                }
                                // 单一路径：label 整行可点靠原生转发，onchange 读 e.checked() 真实勾选态，不做信号盲切防双触发
                                label { class: "flex cursor-pointer select-none items-center gap-3 rounded-box border border-base-300 bg-base-200 px-3 py-2.5",
                                    input {
                                        class: "checkbox checkbox-sm checkbox-primary",
                                        r#type: "checkbox",
                                        checked: edit_wechat_typing_value,
                                        onchange: move |e| edit_wechat_typing.set(e.checked()),
                                    }
                                    div {
                                        div { class: "text-sm font-medium", "收到后发送「正在输入」" }
                                        div { class: "text-xs text-base-content/60",
                                            "每收到一条消息发送一次 typing 状态，不刷新、不主动停止"
                                        }
                                    }
                                }
                            }
                            if ct == ChannelType::Email {
                                div { class: "hud-divider divider", "邮箱渠道专属配置" }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text font-medium", "邮箱机器人凭证 *" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_email_credential_value}",
                                        onchange: move |e| edit_email_credential_id.set(e.value()),
                                        // 占位项不可回选：凭证是引用型渠道的必填项，没有凭证的渠道收/发全废
                                        option { value: "", disabled: true, selected: edit_email_credential_value.is_empty(), "请选择已添加的邮箱机器人凭证" }
                                        for cred in email_credentials_list.iter() {
                                            {
                                                let cid = cred.credential_id.clone();
                                                let cname = cred.name.clone();
                                                let caddr = cred.email_address.clone();
                                                // Modal 条件渲染：select 的 value 早于 options 挂载，只靠 value 会丢选中
                                                let is_cur = cid == edit_email_credential_value;
                                                rsx! { option { key: "{cid}", value: "{cid}", selected: is_cur, "{cname}（{caddr}）" } }
                                            }
                                        }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt", "凭证在「财务管理 → 身份凭证」添加（含 SMTP/IMAP 参数）；更换凭证立即生效" }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "对端收件地址" }
                                    }
                                    input { class: "input input-bordered hud-input w-full font-mono", value: "{edit_email_to_address}",
                                        oninput: move |e| edit_email_to_address.set(e.value()),
                                        placeholder: "接收推送的邮箱，如 user@example.com" }
                                }
                            }
                            if ct == ChannelType::Slack {
                                div { class: "hud-divider divider", "Slack 专属配置" }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "Channel ID" }
                                    }
                                    input { class: "input input-bordered hud-input w-full font-mono", value: "{edit_slack_channel_id}",
                                        oninput: move |e| edit_slack_channel_id.set(e.value()), placeholder: "CXXXXXXXXXX" }
                                }
                            }
                            if ct == ChannelType::Webhook {
                                div { class: "hud-divider divider", "Webhook 专属配置" }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "HTTP 方法" }
                                    }
                                    select { class: "select select-bordered hud-input w-full", value: "{edit_webhook_method}",
                                        onchange: move |e| edit_webhook_method.set(e.value()),
                                        option { value: "", selected: edit_webhook_method().is_empty(), "选择方法" }
                                        option { value: "POST", selected: edit_webhook_method() == "POST", "POST" }
                                        option { value: "GET", selected: edit_webhook_method() == "GET", "GET" }
                                        option { value: "PUT", selected: edit_webhook_method() == "PUT", "PUT" }
                                        option { value: "DELETE", selected: edit_webhook_method() == "DELETE", "DELETE" }
                                    }
                                }
                                div { class: "form-control w-full",
                                    label { class: "label",
                                        span { class: "label-text", "请求体模板" }
                                    }
                                    {
                                        let ph = r#"{"content": "{{message}}"}"#;
                                        rsx! {
                                            textarea { class: "textarea textarea-bordered hud-input w-full font-mono text-xs",
                                                value: "{edit_webhook_body_template}",
                                                oninput: move |e| edit_webhook_body_template.set(e.value()),
                                                placeholder: "{ph}" }
                                        }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt", "支持 {{message}} 占位符，将被实际内容替换" }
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

/// 绑定 Agent 展示名（Agent 列表未加载或该 Agent 已删除时回退原始 ID）
fn agent_display_name(agent_id: &str, agents: &[AgentListItem]) -> String {
    agents
        .iter()
        .find(|a| a.id == agent_id)
        .map(|a| a.name.clone())
        .unwrap_or_else(|| agent_id.to_string())
}

fn identity_mode_text(mode: Option<&str>) -> &'static str {
    match mode {
        Some("bot") => "应用身份（bot）",
        Some("user") => "用户身份（user）",
        _ => "自动（auto）",
    }
}

/// 渠道状态徽章（HUD 皮肤，单一事实源）。取代详情页原本 `class: "badge"` 缺 hud 皮肤的写法。
fn channel_status_badge(s: ChannelStatus) -> &'static str {
    match s {
        ChannelStatus::Active => "badge hud-badge badge-success",
        ChannelStatus::Disabled => "badge hud-badge badge-neutral",
        ChannelStatus::Deleted => "badge hud-badge badge-error",
    }
}

/// 会话绑定用户的可绑类型判据：只有私聊会话可绑用户（与后端 p2p-only 校验同口径）。
fn chat_type_allows_user_binding(chat_type: &str) -> bool {
    chat_type == "p2p"
}

/// 会话绑定项目的可绑类型判据：只有群会话可绑项目（与后端 group-only 校验同口径）。
fn chat_type_allows_project_binding(chat_type: &str) -> bool {
    chat_type == "group"
}

/// 用户下拉选项 / 绑定列的展示名：display_name 非空优先，否则 username（与全站目录同口径）。
fn user_option_label(u: &UserListItem) -> String {
    u.display_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| u.username.clone())
}

/// 会话表「绑定用户」列的展示名：user_id → list_users 的展示名；未绑定 / 查不到显示「—」。
fn bound_user_display(user_id: Option<&str>, users: &[UserListItem]) -> String {
    let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return "—".to_string();
    };
    users
        .iter()
        .find(|u| u.user_id == uid)
        .map(user_option_label)
        .unwrap_or_else(|| "—".to_string())
}

/// 会话保存请求体的三态字段 `(project_id, user_id, display_name)`：
/// - p2p：只动 user_id（`Some("")` = 解绑），project_id / display_name 传 `None`（不改）
/// - group：只动 project_id / display_name，user_id 传 `None`（不改；group 不可绑用户）
/// - 其他（chat_type 为空）：三项全 `None`（不提交任何绑定）
fn conversation_bind_payload(
    chat_type: &str,
    selected_project: String,
    selected_display_name: String,
    selected_user: String,
) -> (Option<String>, Option<String>, Option<String>) {
    match chat_type {
        "p2p" => (None, Some(selected_user), None),
        "group" => (Some(selected_project), None, Some(selected_display_name)),
        _ => (None, None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, username: &str, display_name: Option<&str>) -> UserListItem {
        UserListItem {
            user_id: id.to_string(),
            username: username.to_string(),
            display_name: display_name.map(str::to_string),
            email: None,
            role: 0,
            role_name: String::new(),
            status: 1,
            created_at: 0,
        }
    }

    /// 断「绑定用户列不按 display_name 优先，或未绑 / 查不到时不显示 —」
    #[test]
    fn bound_user_display_prefers_display_name_and_falls_back() {
        let users = vec![
            user("u1", "alice", Some("爱丽丝")),
            user("u2", "bob", None),
            user("u3", "carol", Some("   ")),
        ];
        assert_eq!(bound_user_display(Some("u1"), &users), "爱丽丝");
        assert_eq!(bound_user_display(Some("u2"), &users), "bob");
        assert_eq!(bound_user_display(Some("u3"), &users), "carol");
        assert_eq!(bound_user_display(Some("unknown"), &users), "—");
        assert_eq!(bound_user_display(None, &users), "—");
        assert_eq!(bound_user_display(Some(""), &users), "—");
    }

    /// 断「三态字段被另一类会话类型覆盖（p2p 动了 project/display_name，或 group 带了 user_id）」
    #[test]
    fn conversation_bind_payload_keeps_other_fields_untouched() {
        assert_eq!(
            conversation_bind_payload("p2p", "p".into(), "n".into(), "u1".into()),
            (None, Some("u1".to_string()), None)
        );
        assert_eq!(
            conversation_bind_payload("p2p", String::new(), String::new(), String::new()),
            (None, Some(String::new()), None)
        );
        assert_eq!(
            conversation_bind_payload("group", "p1".into(), "群备注".into(), "u1".into()),
            (Some("p1".to_string()), None, Some("群备注".to_string()))
        );
        assert_eq!(
            conversation_bind_payload("", "p1".into(), "n".into(), "u1".into()),
            (None, None, None)
        );
    }

    /// 断「私聊可绑项目 / 群可绑用户（与后端 p2p-only、group-only 校验同口径）」
    #[test]
    fn chat_type_binding_gates_match_backend_rules() {
        assert!(chat_type_allows_user_binding("p2p"));
        assert!(!chat_type_allows_user_binding("group"));
        assert!(!chat_type_allows_user_binding(""));
        assert!(chat_type_allows_project_binding("group"));
        assert!(!chat_type_allows_project_binding("p2p"));
        assert!(!chat_type_allows_project_binding(""));
    }

    /// 源码结构断言（include_str!，零运行时依赖）：
    /// 断「会话表没有绑定用户列 / 请求体没带 user_id / p2p 下拉与提示文案被删回退」。
    #[test]
    fn conversation_table_has_bound_user_column_and_user_payload() {
        let src = include_str!("message_channel_detail.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        assert!(code.contains("th { \"绑定用户\" }"));
        assert!(
            code.contains(
                "let user_name = bound_user_display(item.user_id.as_deref(), &users_list);"
            )
        );
        let idx = code
            .find("UpdateMessageChannelConversationRequest {")
            .expect("request literal");
        // 去掉缩进再取字段窗口：rustfmt 深缩进下单行前缀很长，定长切片会截不到字段
        let compact: String = code[idx..].chars().filter(|c| !c.is_whitespace()).collect();
        let literal = &compact[..compact.find("},").expect("literal end")];
        assert!(literal.contains("user_id"));
        assert!(literal.contains("project_id"));
        assert!(literal.contains("display_name"));
        assert!(code.contains("if can_bind_user {"));
        assert!(code.contains("for u in users().iter()"));
        assert!(code.contains("私聊会话绑定用户后，该会话的消息按绑定的用户身份入站"));
        assert!(code.contains("绑定后此私聊会话将以绑定的用户身份入站（优先于专属渠道）"));
        assert!(code.contains("list_users().await"));
    }
}
