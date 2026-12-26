//! Handler: POST /api/v1/messages/agents - Send message to an agent
//!
//! 支持两种对话上下文（协作关系类比）：
//! - 默认对话框（无 project_id）：与前台 Agent 直接沟通
//! - Project 对话框（有 project_id）：在 Project 上下文中沟通
//!
//! to_agent_id 路由优先级：
//! 1. 显式指定优先（用户在前端选定 Agent）
//! 2. 否则查 project（Project 对话框场景），用 project.owner_agent_id
//! 3. 若 project.owner_agent_id 为 None 或 project_id 未指定（默认对话框场景）→ 调 resolve_agent(ctx) 兜底
//!
//! ⚠️ `project_id` 传「默认会话哨兵」等同于不传：入口处先用
//! `common::constants::message::normalize_project_id` 折叠回 `None`，再走上面第 3 条路由。
//!
//! ⚠️ **@ 指定上下文**（直接对话无上下文时）：正文里 `@任务` / `@项目` 等价于指定会话
//! 上下文。仅当 project_id 与 task_id 都为空时生效（已有上下文绝不覆盖）；按正文顺序
//! 取第一个 Task/Project mention（Agent 忽略）；`@任务` 用 task.id + task.project_id 一起
//! 填，`@项目` 用 project.id 填 project_id。解析规则见 `common::mention::first_context_mention`。

use crate::pkg::RequestContext;
use crate::service::domain::hr::domain as hr_domain;
use crate::service::domain::message::{self, SendToAgentCommand};
use crate::service::domain::project::domain as project_domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{AgentMatchCriteria, SendMessageToAgentParams, SendMessageToAgentResponse};
use common::constants::agent_roles::ROLE_RECEPTION;
use common::enums::MessageType;
use common::error::{Result, bail_err};

/// 站内发送的消息类型决策：语音特化 / 知会 / 普通文本。
///
/// - `notify_only` 与 `voice_message` 互斥（语义冲突：语音消息要带回执，知会不要）；
/// - `voice_message` → `Audio`（投递域再验证「只能有一个音频附件」的契约）；
/// - 其余走 `Text`，正文含资源引用时由投递域归一为 `Mixed`。
fn resolve_send_message_type(notify_only: bool, voice_message: bool) -> Result<MessageType> {
    if notify_only && voice_message {
        bail_err!(
            InvalidRequest,
            "语音消息不支持 notify_only（语音消息需要回执，知会模式无需回复）"
        );
    }
    Ok(if notify_only {
        MessageType::AgentNotify
    } else if voice_message {
        MessageType::Audio
    } else {
        MessageType::Text
    })
}

/// Send a message to another AI agent (for collaboration)
///
/// `neural` 必需：本工具原先只挂 `collaboration` tag，而该 tag 从未装进任何 Agent 的
/// `installed_tags`（也不在 `BASE_AGENT_PACKS`）⇒ Agent 的工具面里**根本没有这个工具**，
/// 但系统提示词（`builder/default.rs` §2）与 `send_message` 的描述都在叫模型用它。
/// 结果是模型只能退回 `send_message` 并把对方 Agent 的 ID 塞进 `to_user_id`，
/// 消息落成 `to_role=User + to_id=<Agent>` → 投递全失败 → 重试 8 次后静默丢弃。
/// 与孪生工具 `send_message` / `send_task_assignment_message` 对齐打上 `neural`，
/// 让提示词的说法重新可执行。
#[register_handler_tool(
    id = "send_message_to_agent",
    name = "Send Message to Agent",
    description = "Send a text message to another AI agent, which will be awakened to process it; supports attachments and reply threading. If to_agent_id is omitted it resolves to the project's owner agent or the default receptionist agent. Omitted project_id/task_id fields inherit the current call context automatically; only pass them to target a different project/task. When both are omitted, a text @project/@task mention binds the target before falling back to the current context. Returns message_id. For assigning tasks use send_task_assignment_message. To message a human user use send_message instead. Context check before sending: whenever project_id / task_id is clearly determinable — explicitly present in the message text or arguments, directly inherited from the current call context for an instruction, reply, or follow-up about that same task or project, or an unambiguous sole candidate referred to as 'this task' / 'this project' — fill it in proactively; when it is vague, only mentioned in passing, or merely a guess, do not pass a guessed value.",
    params = "common::api::SendMessageToAgentParams",
    neural,
    tags = "collaboration"
)]
#[generate_http_handler]
pub async fn send_message_to_agent(
    ctx: RequestContext,
    params: SendMessageToAgentParams,
) -> Result<SendMessageToAgentResponse> {
    // 发送方 = 消息的发送者本人：后台唤醒场景 ctx 的 caller_type 是 System，
    // 但执行者是被唤醒的 Agent（项目 / 任务 owner Agent），见 message_sender_id /
    // message_sender_role（from_id 落 Agent 时 from_role 必须同为 Agent，避免
    // 「Agent ID + System 角色」的错位记录）
    let from_id = ctx.message_sender_id();
    let from_role = ctx.message_sender_role();

    // 写路径归一化：默认会话哨兵（`__default__`）折叠回 None；空串视同未填。
    // 未填时由投递域从 ctx 继承当前上下文（见 delivery.rs::resolve_message_context），
    // 这里先留 None，@ 绑定逻辑据此判断是否「两字段都为空」。
    let normalized_project =
        common::constants::message::normalize_project_id(params.project_id.as_deref())
            .filter(|id| !id.trim().is_empty());

    // 最终落库 / 路由用的上下文：owned String，方便 @ 绑定时填入新值。
    // task_id 同样把空串折叠回 None（模型经工具调用时可能传 ""），否则会被误判
    // 为「已有上下文」而挡住 @ 绑定。
    let mut bound_project_id: Option<String> = normalized_project.map(str::to_string);
    let mut bound_task_id: Option<String> = params
        .task_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string);

    // @ 指定上下文：直接对话（工作台专注态 / 默认对话框）本身不带 project/task，
    // 用户在正文 @ 任务或 @ 项目即等价于指定会话上下文。仅当两个上下文都为空时
    // 生效——项目/任务会话里已显式带上上下文的，绝不覆盖。
    //
    // 规则：按正文顺序取第一个可绑定的 Task/Project mention（Agent 忽略）；
    // @任务 → task.id + task.project_id 一起填；@项目 → project.id 填 project_id。
    if bound_project_id.is_none() && bound_task_id.is_none() {
        use common::mention::{ContextMention, extract_mentions, first_context_mention};
        if let Some(target) = first_context_mention(&extract_mentions(&params.content)) {
            match target {
                // @项目：直接用该项目填充 project_id。
                ContextMention::Project { id } => {
                    bound_project_id = Some(id);
                }
                // @任务：用该任务及其对应项目 ID 填充。任务查不到时静默降级为
                // 无上下文——mention 只是便捷指定，不该让一次普通发消息失败。
                ContextMention::Task { id } => {
                    if let Ok(Some(task)) =
                        project_domain().task_manage().get(ctx.clone(), &id).await
                    {
                        bound_project_id = task.po.project_id.clone();
                        bound_task_id = Some(task.po.id);
                    }
                }
            }
        }
    }

    // 路由 to_agent_id（协作关系类比）：
    // 1. 显式指定优先（用户在前端选定 Agent）
    // 2. 否则查 project（Project 对话框场景），用 project.owner_agent_id
    // 3. 若 project.owner_agent_id 为 None 或 project_id 未指定（默认对话框场景）→ 调 resolve_agent(ctx) 兜底
    //
    // 协作关系类比：
    // - 默认对话框=与前台直接沟通（无 project_id），后端走 resolve_agent 兜底
    // - Project 对话框=Project 上下文沟通（有 project_id），后端从 project.owner_agent_id 取
    // - Project 创建由 Agent 内部决策触发，不在本次范围
    let to_agent_id = match params.to_agent_id.as_deref() {
        Some(id) if !id.is_empty() => {
            // 【存在性前置】显式指定的 to_agent_id 必须真实存在。
            //
            // 只校验**显式传入**的那条路径：省略 to_agent_id 时的路由兜底
            // （project.owner_agent_id / resolve_agent(前台角色)）拿到的 ID 来自
            // 库里的真实记录，再查一遍纯属多余；而显式传入的是调用方手打/模型
            // 拼出来的字符串，正是错号的唯一来源。
            crate::handlers::agent_guard::ensure_assignable_agent(&ctx, id).await?;
            id.to_string()
        }
        _ => {
            // 优先从 project.owner_agent_id 取（Project 对话框场景）
            if let Some(pid) = bound_project_id.as_deref() {
                let project = project_domain()
                    .project_manage()
                    .get(ctx.clone(), pid)
                    .await?
                    .ok_or_else(|| {
                        common::error::Error::not_found(format!("Project {} not found", pid))
                    })?;

                if let Some(agent_id) = project.po.owner_agent_id {
                    agent_id
                } else {
                    // project 未绑定 agent，走 resolve_agent 兜底（web 前台角色）
                    let agent = hr_domain()
                        .resolve_agent(ctx.clone(), AgentMatchCriteria::by_role(ROLE_RECEPTION))
                        .await?
                        .ok_or_else(|| common::error::Error::not_found("无可用前台 Agent"))?;
                    agent.po.id
                }
            } else {
                // 默认对话框场景（无 project_id），web 前台角色
                let agent = hr_domain()
                    .resolve_agent(ctx.clone(), AgentMatchCriteria::by_role(ROLE_RECEPTION))
                    .await?
                    .ok_or_else(|| common::error::Error::not_found("无可用前台 Agent"))?;
                agent.po.id
            }
        }
    };

    let reply_to_id = super::auto_reply_to_id(&ctx, params.reply_to_id.as_deref());
    // 知会模式：发送方声明「无需回复来源方」，落 AgentNotify 类型，
    // 接收方 Framework 侧据此跳过 Final 自动回发（防 Agent 间协作乒乓）
    let notify_only = params.notify_only.unwrap_or(false);
    let voice_message = params.voice_message.unwrap_or(false);
    let message_type = resolve_send_message_type(notify_only, voice_message)?;
    // 语音消息不在发送时预先转写：音频以附件引用进正文，Agent 需要听内容时自行调用
    // `listen_audio` 工具（耳朵）按需转写并回写附件 description
    // （见 handlers/voice/listen_audio.rs）。
    let cmd = SendToAgentCommand {
        from_id: &from_id,
        from_role,
        to_agent_id: &to_agent_id,
        content: &params.content,
        project_id: bound_project_id.as_deref(),
        task_id: bound_task_id.as_deref(),
        reply_to_id: reply_to_id.as_deref(),
        external: Default::default(),
        attachment_ids: params.attachment_ids.as_deref(),
        // 语音消息（Audio）由投递域校验「恰好一个音频附件」并保留 Audio 类型；
        // 普通文本正文含资源引用时由投递域统一归一为 Mixed（见 delivery.rs）
        message_type,
    };

    let message = message::domain().delivery().send_to_agent(ctx, cmd).await?;

    Ok(SendMessageToAgentResponse {
        message_id: message.po.id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::api::SendMessageToAgentParams;

    fn init_full_service() {
        // 配置单例必须最先就位：`src/config.rs::get()` 是 `OnceLock::unwrap`，
        // 任何走到它（如依赖注入 / 超时预算）的代码路径都会在未初始化时 panic。
        let _ = crate::config::init();
        // handler 层的 `log_info!` / 工具留痕会走 ToolCallLogger 单例；
        // 测试里给它一个临时目录即可（不写业务数据）。
        let dir = std::env::temp_dir().join(format!(
            "ai_orz_handler_test_{}_{}",
            std::process::id(),
            module_path!().replace("::", "_")
        ));
        std::fs::create_dir_all(&dir).ok();
        crate::pkg::tool_tracing::logger::ToolCallLogger::init(dir);
        crate::service::init();
    }

    fn test_ctx(pool: sqlx::SqlitePool) -> RequestContext {
        crate::pkg::request_context_test_support::new_test_ctx("user-1", pool)
    }

    fn params_for(to_agent_id: Option<&str>) -> SendMessageToAgentParams {
        SendMessageToAgentParams {
            to_agent_id: to_agent_id.map(str::to_string),
            content: "hello".to_string(),
            project_id: None,
            task_id: None,
            reply_to_id: None,
            attachment_ids: None,
            notify_only: None,
            voice_message: None,
        }
    }

    #[test]
    fn resolve_send_message_type_prefers_voice_specialization() {
        assert_eq!(
            resolve_send_message_type(false, false).unwrap(),
            MessageType::Text
        );
        assert_eq!(
            resolve_send_message_type(false, true).unwrap(),
            MessageType::Audio,
            "语音消息必须按 Audio 提交，不能被普通正文/引用路径归一成 Mixed"
        );
        assert_eq!(
            resolve_send_message_type(true, false).unwrap(),
            MessageType::AgentNotify
        );
        assert!(
            resolve_send_message_type(true, true).is_err(),
            "语音消息与 notify_only 语义冲突，必须明确报错而不是静默降级"
        );
    }

    async fn message_count(ctx: RequestContext) -> usize {
        message::domain()
            .management()
            .query(ctx, Default::default())
            .await
            .expect("消息列表")
            .len()
    }

    /// A3 判据：显式传入不存在的 to_agent_id ⇒ 报错，且**零新增消息**。
    #[sqlx::test]
    async fn rejects_missing_agent_without_queueing(pool: sqlx::SqlitePool) {
        init_full_service();
        let ctx = test_ctx(pool);

        let before = message_count(ctx.clone()).await;

        let err = send_message_to_agent(ctx.clone(), params_for(Some("00000006ab00ddc91e30eac")))
            .await
            .expect_err("不存在的 to_agent_id 必须被拒");
        let msg = err.to_string();
        assert!(msg.contains("agent 不存在"), "实际: {msg}");
        assert!(
            msg.contains("00000006ab00ddc91e30eac"),
            "必须原样回显传入的 ID，实际: {msg}"
        );

        assert_eq!(
            before,
            message_count(ctx).await,
            "拒绝时必须零新增消息（不能落一条 status=4 的失败记录）"
        );
    }

    /// B 判据（话题继承）：用户消息唤醒态（caller_type=User、agent_id=A、trigger=M）下
    /// 调 send_message_to_agent 且不传 reply_to_id → 落库 reply_to_id == M、
    /// root_id 沿 M 的链、thread_id / chat_id 继承 M 的群与话题。
    /// 改前必红：旧门闩 `caller_role() != Agent` 在 User 唤醒态直接 return None
    /// → reply_to_id=None、root_id=自身，对照断言 line「reply_to_id」即失败。
    #[sqlx::test]
    async fn user_wakeup_auto_anchors_trigger_and_inherits_thread(pool: sqlx::SqlitePool) {
        use crate::models::agent::AgentPo;
        use crate::models::file::FileMeta;
        use crate::models::message::{Message, MessagePo};
        use common::enums::{CallerType, MessageRole};
        init_full_service();
        let ctx = test_ctx(pool);

        const AGENT: &str = "__reply_anchor_agent_e2e";
        const TRIGGER: &str = "msg_reply_anchor_trigger";
        const CHAIN_ROOT: &str = "root_reply_anchor_chain";

        let mut po = AgentPo::new(
            "reply-anchor-agent".to_string(),
            vec!["assistant".to_string()],
            "reply anchor test".to_string(),
            vec!["chat".to_string()],
            "soul".to_string(),
            "provider-stub".to_string(),
            ctx.uid(),
        );
        po.id = AGENT.to_string();
        crate::service::dao::agent::dao()
            .insert(ctx.clone(), &po)
            .await
            .expect("insert agent");

        // trigger 消息 M：飞书入站话题消息（thread_id / chat_id 有值、链根是更早的父消息）
        let mut trigger_po = MessagePo::new(
            TRIGGER.to_string(),
            None,
            None,
            "user-1".to_string(),
            AGENT.to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            "在话题里 @你 帮我转达".to_string(),
            None,
            FileMeta::default(),
            None,
            Some(CHAIN_ROOT.to_string()),
            None,
            "user-1".to_string(),
        );
        trigger_po.thread_id = Some("omt_reply_anchor".to_string());
        trigger_po.chat_id = Some("oc_reply_anchor".to_string());
        crate::service::dal::message::dal()
            .save_message(ctx.clone(), &Message::from_po(trigger_po))
            .await
            .expect("save trigger message");

        // 运行态槽：get(agent_id) 必须有值（get 不自动建槽）→ enter_reflex 造槽，末尾 remove 清场
        let mgr = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
        mgr.remove(AGENT);
        mgr.enter_reflex(AGENT, None, None);
        assert!(mgr.get(AGENT).is_some(), "状态槽必须就位");

        let wake_ctx = ctx
            .to_builder()
            .caller_type(CallerType::User)
            .agent_id(AGENT)
            .trigger_message_id(TRIGGER)
            .build();
        let mut params = params_for(Some(AGENT));
        params.reply_to_id = None;
        let resp = send_message_to_agent(wake_ctx, params)
            .await
            .expect("用户唤醒态发消息应成功");

        let saved = message::domain()
            .management()
            .get_by_id(ctx.clone(), &resp.message_id)
            .await
            .expect("读回落库消息")
            .expect("消息必须落库");
        assert_eq!(
            saved.po.reply_to_id.as_deref(),
            Some(TRIGGER),
            "不传 reply_to_id 时必须自动挂 trigger 锚点"
        );
        assert_eq!(
            saved.po.root_id.as_deref(),
            Some(CHAIN_ROOT),
            "root_id 必须沿 trigger 的链"
        );
        assert_eq!(
            saved.po.thread_id.as_deref(),
            Some("omt_reply_anchor"),
            "thread_id 必须继承 trigger 的话题"
        );
        assert_eq!(
            saved.po.chat_id.as_deref(),
            Some("oc_reply_anchor"),
            "chat_id 必须继承 trigger 的群"
        );
        mgr.remove(AGENT);
    }
}
