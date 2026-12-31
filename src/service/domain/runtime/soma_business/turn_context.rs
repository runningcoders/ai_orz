//! 真实回合业务上下文：项目 / 任务 / 用户画像 / 回复义务与协作压力指引
//!
//! 迁移期把消费层已有的消息上下文策略（消息关联的项目任务、画像归属、
//! 回复义务与协作压力查库）收敛到 [`TurnContextProvider`] 端口实现；查询失败
//! 一律降级跳过并留痕，不阻断思考。

use crate::consumer::message_route_policy::ReplyObligation;
use crate::models::message::Message;
use crate::models::project::Project;
use crate::models::task::Task;
use crate::models::user::UserPo;
use crate::pkg::RequestContext;
use crate::pkg::collaboration_pressure::{ChainHop, ChainPressure, Novelty, PressureConfig};
use crate::service::domain::message::MessageDomain;
use crate::service::domain::organization::{self as organization_domain, OrganizationDomain};
use crate::service::domain::project::{self as project_domain, ProjectDomain};
use crate::service::domain::runtime::chain_reply::{ChainMessage, ChainOrigin};
use crate::service::domain::runtime::soma::SomaRun;
use crate::service::domain::runtime::soma_business::context::{TurnContext, TurnContextProvider};
use async_trait::async_trait;
use common::enums::MessageRole;
use common::error::Result;
use std::collections::HashSet;
use std::sync::Arc;

/// 协作链回溯的查库硬上限（异常长链 / 环的保护；正常 A↔B 链远小于该值）
pub(crate) const MAX_CHAIN_TRAVERSAL: usize = 32;

/// 真实回合上下文解析器（使用全局 domain 单例）
pub struct RuntimeTurnContext {
    message_domain: Arc<dyn MessageDomain>,
    project_domain: Arc<dyn ProjectDomain>,
    organization_domain: Arc<dyn OrganizationDomain>,
}

impl Default for RuntimeTurnContext {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeTurnContext {
    /// 创建解析器
    pub fn new() -> Self {
        Self {
            message_domain: crate::service::domain::message::domain(),
            project_domain: project_domain::domain(),
            organization_domain: organization_domain::domain(),
        }
    }
}

#[async_trait]
impl TurnContextProvider for RuntimeTurnContext {
    async fn resolve(&self, run: &SomaRun, message: &Message) -> Result<TurnContext> {
        let ctx = &run.ctx;
        let agent_id = &run.agent_id;

        let mut project: Option<Project> = None;
        if let Some(project_id) = &message.po.project_id {
            match self
                .project_domain
                .project_manage()
                .get(ctx.clone(), project_id)
                .await
            {
                Ok(Some(found)) => project = Some(found),
                Ok(None) => crate::log_warn!(
                    ctx,
                    "soma.turn",
                    agent_id = %agent_id,
                    project_id = %project_id,
                    "项目不存在，跳过项目上下文"
                ),
                Err(e) => crate::log_warn!(
                    ctx,
                    "soma.turn",
                    agent_id = %agent_id,
                    project_id = %project_id,
                    error = %e,
                    "加载项目上下文失败，跳过项目上下文"
                ),
            }
        }

        let mut task: Option<Task> = None;
        if let Some(task_id) = &message.po.task_id {
            match self
                .project_domain
                .task_manage()
                .get(ctx.clone(), task_id)
                .await
            {
                Ok(Some(found)) => task = Some(found),
                Ok(None) => crate::log_warn!(
                    ctx,
                    "soma.turn",
                    agent_id = %agent_id,
                    task_id = %task_id,
                    "任务不存在，跳过任务上下文"
                ),
                Err(e) => crate::log_warn!(
                    ctx,
                    "soma.turn",
                    agent_id = %agent_id,
                    task_id = %task_id,
                    error = %e,
                    "加载任务上下文失败，跳过任务上下文"
                ),
            }
        }

        let work_root_user_id = resolve_work_root_user_id(message, task.as_ref(), project.as_ref());

        let mut user_profile: Option<UserPo> = None;
        if let Some(profile_user_id) = resolve_profile_user_id(
            message.from_role(),
            &message.po.from_id,
            work_root_user_id.as_deref(),
        ) {
            match self
                .organization_domain
                .user_manage()
                .get_user_by_id(ctx.clone(), &profile_user_id)
                .await
            {
                Ok(Some(user)) => user_profile = Some(user),
                Ok(None) => crate::log_warn!(
                    ctx,
                    "soma.turn",
                    agent_id = %agent_id,
                    user_id = %profile_user_id,
                    "画像用户不存在，跳过画像注入"
                ),
                Err(e) => crate::log_warn!(
                    ctx,
                    "soma.turn",
                    agent_id = %agent_id,
                    user_id = %profile_user_id,
                    error = %e,
                    "查询画像用户失败，跳过画像注入"
                ),
            }
        }

        // 回复义务 + 协作压力：只对 Agent 来源消息注入，用户/系统消息零额外查库
        let reply_obligation = ReplyObligation::of(
            message.from_role(),
            &message.po.from_id,
            agent_id,
            message.message_type(),
        );
        let mut turn_guidance_lines = reply_obligation
            .map(ReplyObligation::prompt_lines)
            .unwrap_or_default();
        if let Some(obligation) = reply_obligation {
            let (pressure, _, _) =
                collect_chain_pressure(self.message_domain.as_ref(), ctx, message).await;
            let decision = pressure.judge();
            crate::log_info!(
                ctx,
                "soma.turn",
                agent_id = %agent_id,
                "collaboration pressure observed: {}",
                decision.log_line()
            );
            match obligation {
                ReplyObligation::Expected => turn_guidance_lines.extend(decision.prompt_lines()),
                ReplyObligation::NotifyOnly if decision.closes_chain_as_notify() => {
                    turn_guidance_lines.extend(decision.chain_closed_prompt_lines());
                }
                _ => {}
            }
        }

        Ok(TurnContext {
            project,
            task,
            user_profile,
            turn_guidance_lines,
            root_user_id: work_root_user_id,
        })
    }
}

/// 本次工作的归属用户：消息行 → 任务 → 项目，依次回落到非空 `root_user_id`
pub(crate) fn resolve_work_root_user_id(
    message: &Message,
    task: Option<&Task>,
    project: Option<&Project>,
) -> Option<String> {
    Some(message.po.root_user_id.clone())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            task.map(|task| task.po.root_user_id.clone())
                .filter(|id| !id.is_empty())
        })
        .or_else(|| {
            project
                .map(|project| project.po.root_user_id.clone())
                .filter(|id| !id.is_empty())
        })
}

/// 推导【用户画像】区块应注入哪个用户
///
/// `from_role=User` 取消息发送者本人；其余来源取本次工作归属用户。
pub(crate) fn resolve_profile_user_id(
    from_role: MessageRole,
    from_id: &str,
    work_root_user_id: Option<&str>,
) -> Option<String> {
    if from_role == MessageRole::User {
        return Some(from_id.to_string());
    }
    work_root_user_id
        .filter(|id| !id.is_empty())
        .map(|id| id.to_string())
}

/// 消息的所属用户（三身份之一）：消息行 `root_user_id` → 用户来源 `from_id`
pub(crate) fn resolve_owner_user_id(message: &Message) -> Option<String> {
    if !message.po.root_user_id.is_empty() {
        return Some(message.po.root_user_id.clone());
    }
    (message.from_role() == MessageRole::User).then(|| message.po.from_id.clone())
}

/// 沿 `reply_to_id` 回溯观测协作链压力（Agent 来源消息专用）
///
/// 知会（`AgentNotify`）是链的边界：回溯到知会父消息即停止，不把旧链疲劳度
/// 继承给重新发起的新话头。
pub(crate) async fn collect_chain_pressure(
    message_domain: &dyn MessageDomain,
    ctx: &RequestContext,
    message: &Message,
) -> (ChainPressure, Vec<ChainMessage>, Option<ChainOrigin>) {
    let mut pressure = ChainPressure::new(PressureConfig::from_system());
    let mut seen_participants: HashSet<String> = HashSet::new();
    let mut hops: Vec<ChainHop> = Vec::new();
    let mut chain_messages: Vec<ChainMessage> = Vec::new();
    let mut origin: Option<ChainOrigin> = None;
    let mut current = Some(message.clone());

    for _ in 0..MAX_CHAIN_TRAVERSAL {
        let Some(current_message) = current else {
            break;
        };
        if current_message.from_role() != MessageRole::Agent {
            origin = Some(ChainOrigin {
                role_label: match current_message.from_role() {
                    MessageRole::User => "用户消息",
                    MessageRole::System => "系统消息",
                    MessageRole::Agent => "Agent 消息",
                },
                from_id: current_message.po.from_id.clone(),
                content: current_message.po.content.clone(),
            });
            break;
        }
        hops.push(ChainHop {
            from_agent: true,
            novelty: classify_chain_novelty(&current_message, &mut seen_participants),
        });
        chain_messages.push(ChainMessage {
            from_id: current_message.po.from_id.clone(),
            from_name: None,
            type_label: chain_type_label(current_message.message_type()),
            content: current_message.po.content.clone(),
            created_at: current_message.po.created_at,
        });
        let Some(prev_id) = current_message.po.reply_to_id.as_deref() else {
            break;
        };
        match message_domain
            .management()
            .get_by_id(ctx.clone(), prev_id)
            .await
        {
            Ok(Some(prev)) => {
                if is_chain_boundary(&prev) {
                    break;
                }
                current = Some(prev);
            }
            Ok(None) => break,
            Err(e) => {
                crate::log_warn!(
                    ctx,
                    "soma.turn",
                    "reply chain traversal failed at message {} (treat as chain end): {}",
                    prev_id,
                    e
                );
                break;
            }
        }
    }

    let traversed = hops.len();
    pressure.observe_backward_chain(hops);
    chain_messages.reverse();
    if traversed >= MAX_CHAIN_TRAVERSAL {
        crate::log_warn!(
            ctx,
            "soma.turn",
            "reply chain traversal reached hard cap {} (possible cycle), pressure observation truncated",
            MAX_CHAIN_TRAVERSAL
        );
    }
    (pressure, chain_messages, origin)
}

/// 回溯链时的边界判定：知会（`AgentNotify`）是对话终点也是下一段对话起点
pub(crate) fn is_chain_boundary(message: &Message) -> bool {
    message.message_type() == common::enums::MessageType::AgentNotify
}

/// 领域对象 → 组件语义标志
pub(crate) fn classify_chain_novelty(
    message: &Message,
    seen_participants: &mut HashSet<String>,
) -> Novelty {
    let is_new = seen_participants.insert(message.po.from_id.clone());
    match message.message_type() {
        common::enums::MessageType::Text | common::enums::MessageType::AgentNotify => {
            if is_new && seen_participants.len() > 2 {
                Novelty::NewParticipant
            } else {
                Novelty::None
            }
        }
        common::enums::MessageType::TaskCompleted
        | common::enums::MessageType::TaskPendingReview
        | common::enums::MessageType::ScheduleTrigger => Novelty::None,
        _ => Novelty::ToolResult,
    }
}

/// 消息类型 → 链内判据的中文短标签
pub(crate) fn chain_type_label(message_type: common::enums::MessageType) -> &'static str {
    use common::enums::MessageType;
    match message_type {
        MessageType::Text => "文本消息",
        MessageType::ToolCallRequest => "工具调用请求",
        MessageType::ToolCallResult => "工具执行结果",
        MessageType::ConfirmRequest => "确认请求",
        MessageType::ConfirmResponse => "确认回复",
        MessageType::TaskAssignment => "任务分配通知",
        MessageType::TaskDispatchNotification => "任务调度通知",
        MessageType::ProjectFollowupNotification => "项目跟进通知",
        MessageType::AgentNotify => "知会",
        MessageType::TaskCompleted => "任务完成回执",
        MessageType::TaskPendingReview => "任务待验收知会",
        MessageType::Image => "图片消息",
        MessageType::File => "文件消息",
        MessageType::Audio => "音频消息",
        MessageType::Video => "视频消息",
        MessageType::ScheduleTrigger => "日程触发通知",
        _ => "其它消息",
    }
}

#[cfg(test)]
#[path = "turn_context_tests.rs"]
mod tests;
