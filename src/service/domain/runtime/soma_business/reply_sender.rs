//! 真实答复路由端口：对齐旧消息消费层的 Final 回发策略
//!
//! 路由判定仍由共享策略模块单一来源（静态路由脚本 / 协作压力 / 小脑内容判定），
//! 本模块只负责把判定接上领域服务与 AOP 留痕，并执行落库投递：
//! - `Peer` → 按来源角色回发用户 / 对端 Agent；
//! - `DeliverToRootUser` → 结论交给消息 / 任务 / 项目的归属用户；
//! - `CloseChainAsNotify` → Final 作为知会送达对端 + 通知归属用户收口；
//! - `SilentClose` → 对端零发送，只通知归属用户；
//! - `Discard` → 无对等回复对象，丢弃。
//!
//! 「本轮工具产物引用回填」在本模块落地（`ReplySender::send` 的 `produced` 参数）：
//! `ThinkSession` 跨轮累积 `OrganismSignal::ToolResult.produced` → `Reply.produced`
//! → 这里在**路由判定之后、落库之前**调 `message::resource_refs::append_missing_resource_refs`
//! 把 final 正文漏写的 `attachment:` / `artifact:` 引用补到末尾（已引用的跳过）。
//!
//! A2A 项目收口放在 [`ReplySender::after_reply`]：本轮无论实际发出回复、
//! 空正文还是 NO_REPLY 哨兵，只要处理完毕就按「无在途任务即完成」收口。

use crate::consumer::message_route_policy::{
    AutoReplyRoute, ReplyObligation, RouteInput, cerebellum_close_route, cerebellum_silent_route,
    chain_close_notice, classify_reply_decision, judge_chain_reply_route, judge_static_reply_route,
    judge_static_reply_route_with_event,
};
use crate::models::agent::Agent;
use crate::models::message::Message;
use crate::pkg::RequestContext;
use crate::pkg::collaboration_pressure::ChainPressure;
use crate::service::dal::agent::AgentFetchOptions;
use crate::service::domain::hr::{self as hr_domain, HrDomain};
use crate::service::domain::message::{
    self as message_domain, MessageDomain, SendToAgentCommand, SendToUserCommand,
};
use crate::service::domain::organization::{self as organization_domain, OrganizationDomain};
use crate::service::domain::project::{self as project_domain, ProjectDomain};
use crate::service::domain::runtime::RuntimeDomain;
use crate::service::domain::runtime::chain_reply::{ChainMessage, ChainOrigin};
use crate::service::domain::runtime::soma::SomaRun;
use crate::service::domain::runtime::soma_business::reply::ReplySender;
use crate::service::domain::runtime::soma_business::turn_context::{
    collect_chain_pressure, resolve_profile_user_id, resolve_work_root_user_id,
};
use async_trait::async_trait;
use common::enums::{MessageRole, MessageType};
use common::error::Result;
use std::sync::Arc;

/// 真实答复投递实现（使用全局 domain 单例）
pub struct RuntimeReplySender {
    runtime_domain: Arc<dyn RuntimeDomain>,
    message_domain: Arc<dyn MessageDomain>,
    hr_domain: Arc<dyn HrDomain>,
    project_domain: Arc<dyn ProjectDomain>,
    organization_domain: Arc<dyn OrganizationDomain>,
}

impl Default for RuntimeReplySender {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeReplySender {
    /// 创建投递器
    pub fn new() -> Self {
        Self {
            runtime_domain: crate::service::domain::runtime::domain(),
            message_domain: message_domain::domain(),
            hr_domain: hr_domain::domain(),
            project_domain: project_domain::domain(),
            organization_domain: organization_domain::domain(),
        }
    }

    /// 加载 Agent 并确保大脑已装配（失败降级为无小脑判定）
    async fn load_agent(&self, ctx: &RequestContext, agent_id: &str) -> Option<Agent> {
        let options = AgentFetchOptions {
            with_runtime_state: Some(false),
            with_tools: Some(false),
            with_skills: Some(false),
            with_stats: Some(false),
            with_model_call_stats: Some(false),
            ..Default::default()
        };
        let mut agent = match self
            .hr_domain
            .agent_manage()
            .get_agent(ctx.clone(), agent_id, options)
            .await
        {
            Ok(Some(agent)) => agent,
            Ok(None) => return None,
            Err(e) => {
                crate::log_warn!(
                    ctx,
                    "soma.reply",
                    agent_id = %agent_id,
                    error = %e,
                    "加载 Agent 失败，跳过小脑判定"
                );
                return None;
            }
        };
        if agent.brain.is_none()
            && !agent.po.kind.is_external()
            && let Err(e) = self
                .runtime_domain
                .awakening()
                .wake_agent_brain(ctx.clone(), &mut agent)
                .await
        {
            crate::log_warn!(
                ctx,
                "soma.reply",
                agent_id = %agent_id,
                error = %e,
                "装配 Agent 大脑失败，跳过小脑判定"
            );
            return None;
        }
        Some(agent)
    }

    /// 小脑判「这条新消息还有没有信息量、本轮还需不需要自动回发」
    ///
    /// `None` = 不覆盖，继续走静态 / 压力路由；任何降级都只返回 `None` 不抛错。
    #[allow(clippy::too_many_arguments)]
    async fn judge_chain_reply_by_cerebellum(
        &self,
        ctx: &RequestContext,
        message: &Message,
        agent_id: &str,
        raw_output: &str,
        pressure_parts: Option<&(ChainPressure, Vec<ChainMessage>, Option<ChainOrigin>)>,
        brain: Option<&crate::models::brain::Brain>,
        trace_id: &str,
    ) -> Option<AutoReplyRoute> {
        if judge_static_reply_route(RouteInput {
            from_role: message.from_role(),
            from_id: &message.po.from_id,
            agent_id,
            message_type: message.message_type(),
            raw_output,
        })
        .is_some()
        {
            return None;
        }
        let (pressure, chain_messages, chain_origin) = pressure_parts?;
        let brain = brain.filter(|b| b.cerebellum.is_some())?;
        let mut messages = chain_messages.clone();
        self.fill_participant_names(ctx, &mut messages).await;
        let facts = crate::service::domain::runtime::chain_reply::ChainPressureFacts {
            chain_depth: pressure.depth(),
            window_depth: pressure.window_depth(),
            fatigue: pressure.fatigue(),
            soft_fatigue: pressure.config().soft_fatigue,
            hard_fatigue: pressure.config().hard_fatigue,
            hard_window_depth: pressure.config().hard_window_depth,
        };
        let scope = crate::service::domain::runtime::think_trace::TraceSink::new(
            agent_id,
            trace_id,
            common::enums::ThinkingScene::Awaken.as_str(),
        )
        .with_scope(
            ctx.project_id().map(|s| s.as_str()),
            ctx.task_id().map(|s| s.as_str()),
        );
        let verdict =
            crate::service::domain::runtime::chain_reply::judge_chain_reply_with_default_dao(
                ctx,
                Some(brain),
                chain_origin.as_ref(),
                &messages,
                &facts,
                raw_output,
                &scope,
            )
            .await?;
        Some(match verdict {
            crate::service::domain::runtime::chain_reply::ChainReplyVerdict::Close { .. } => {
                cerebellum_close_route(true)?
            }
            crate::service::domain::runtime::chain_reply::ChainReplyVerdict::Silent { .. } => {
                cerebellum_silent_route(true)?
            }
            crate::service::domain::runtime::chain_reply::ChainReplyVerdict::Continue {
                ..
            } => AutoReplyRoute::Peer,
        })
    }

    /// 给小脑链内消息补发送方显示名
    async fn fill_participant_names(
        &self,
        ctx: &RequestContext,
        chain_messages: &mut [ChainMessage],
    ) {
        const MAX_NAME_LOOKUPS: usize = 4;
        let mut ids: Vec<String> = chain_messages.iter().map(|m| m.from_id.clone()).collect();
        ids.sort();
        ids.dedup();
        let mut names = std::collections::BTreeMap::new();
        for id in ids.into_iter().take(MAX_NAME_LOOKUPS) {
            let options = AgentFetchOptions {
                with_runtime_state: Some(false),
                with_tools: Some(false),
                with_skills: Some(false),
                with_stats: Some(false),
                with_model_call_stats: Some(false),
                ..Default::default()
            };
            match self
                .hr_domain
                .agent_manage()
                .get_agent(ctx.clone(), &id, options)
                .await
            {
                Ok(Some(agent)) => {
                    names.insert(id, agent.po.name);
                }
                Ok(None) => {}
                Err(e) => crate::log_warn!(
                    ctx,
                    "soma.reply",
                    agent_id = %id,
                    error = %e,
                    "参与方名称查询失败（回退为 id）"
                ),
            }
        }
        for message in chain_messages.iter_mut() {
            message.from_name = names.get(&message.from_id).cloned();
        }
    }
}

#[async_trait]
impl ReplySender for RuntimeReplySender {
    async fn send(
        &self,
        run: &SomaRun,
        to: &Message,
        content: &str,
        produced: &[crate::models::produced_resource::ProducedResource],
    ) -> Result<()> {
        let agent_id = run.agent_id.as_str();
        let raw_output = content.trim();
        if raw_output.is_empty() {
            return Ok(());
        }
        let mut ctx = run.ctx.clone();

        // 归属用户：消息行 → 任务 → 项目
        let task = match to.po.task_id.as_deref() {
            Some(task_id) => match self
                .project_domain
                .task_manage()
                .get(ctx.clone(), task_id)
                .await
            {
                Ok(task) => task,
                Err(e) => {
                    crate::log_warn!(
                        &ctx,
                        "soma.reply",
                        agent_id = %agent_id,
                        task_id = %task_id,
                        error = %e,
                        "加载任务失败，跳过归属用户回退"
                    );
                    None
                }
            },
            None => None,
        };
        let project = match to.po.project_id.as_deref() {
            Some(project_id) => match self
                .project_domain
                .project_manage()
                .get(ctx.clone(), project_id)
                .await
            {
                Ok(project) => project,
                Err(e) => {
                    crate::log_warn!(
                        &ctx,
                        "soma.reply",
                        agent_id = %agent_id,
                        project_id = %project_id,
                        error = %e,
                        "加载项目失败，跳过归属用户回退"
                    );
                    None
                }
            },
            None => None,
        };
        let work_root_user_id = resolve_work_root_user_id(to, task.as_ref(), project.as_ref());

        // 上下文补齐：组织优先由画像用户兜底，归属用户由 root_user_id 回填
        if let Some(profile_user_id) =
            resolve_profile_user_id(to.from_role(), &to.po.from_id, work_root_user_id.as_deref())
            && ctx.organization_id().is_none()
            && let Ok(Some(user)) = self
                .organization_domain
                .user_manage()
                .get_user_by_id(ctx.clone(), &profile_user_id)
                .await
            && !user.organization_id.is_empty()
        {
            ctx = ctx
                .to_builder()
                .organization_id(user.organization_id.clone())
                .build();
        }
        if ctx.user_id().is_none()
            && let Some(root_user_id) = work_root_user_id.as_deref()
        {
            ctx = ctx.to_builder().user_id(root_user_id.to_string()).build();
        }

        // 静态路由执行留痕（命中 / 未命中都发）
        let (_, static_route_event) = judge_static_reply_route_with_event(RouteInput {
            from_role: to.from_role(),
            from_id: &to.po.from_id,
            agent_id,
            message_type: to.message_type(),
            raw_output,
        });
        crate::pkg::aop::publish(&ctx, static_route_event).await;

        // 协作压力观测：只对 Agent 来源消息
        let reply_obligation =
            ReplyObligation::of(to.from_role(), &to.po.from_id, agent_id, to.message_type());
        let pressure_parts = if reply_obligation.is_some() {
            let (pressure, chain_messages, origin) =
                collect_chain_pressure(self.message_domain.as_ref(), &ctx, to).await;
            Some((pressure, chain_messages, origin))
        } else {
            None
        };

        let agent = self.load_agent(&ctx, agent_id).await;
        let is_external = agent
            .as_ref()
            .map(|agent| agent.po.kind.is_external())
            .unwrap_or(false);
        if !is_external && let Some((pressure, _, _)) = &pressure_parts {
            crate::pkg::aop::publish(&ctx, pressure.exec_event()).await;
        }

        let cerebellum_route = self
            .judge_chain_reply_by_cerebellum(
                &ctx,
                to,
                agent_id,
                raw_output,
                pressure_parts.as_ref(),
                agent.as_ref().and_then(|agent| agent.brain.as_ref()),
                &run.run_id,
            )
            .await;
        let route = match cerebellum_route {
            Some(route) => route,
            None => {
                let pressure = pressure_parts.as_ref().map(|(pressure, _, _)| pressure);
                resolve_auto_reply_route(to, agent_id, raw_output, pressure)
            }
        };
        crate::log_info!(
            &ctx,
            "soma.reply",
            agent_id = %agent_id,
            "auto-reply decision: {:?}, obligation={:?}, route={:?}, from_id={}, type={:?}",
            classify_reply_decision(raw_output),
            reply_obligation,
            route,
            to.po.from_id,
            to.po.message_type
        );

        // §6 工程兜底：本轮工具创建过附件 / 产物，但模型可能在 final 正文漏写
        // 引用（对方就拿不到）。产出清单随 `OrganismAction::Reply.produced` 交过来
        // （旧链由 `AwakeningResult.collected` 移交），这里把未被正文引用的补到末尾
        // （已引用的跳过）——与路由判定同源、在其之后（NO_REPLY 等哨兵判定已结束，
        // 不受影响）；且在落库之前，站内正文与外部渠道的附件提取都读到补过的版本。
        let backfilled =
            crate::service::domain::message::resource_refs::append_missing_resource_refs(
                raw_output, produced,
            );
        let raw_output = backfilled.as_str();

        let project_id = to.po.project_id.as_deref();
        let task_id = to.po.task_id.as_deref();
        let reply_to_id = Some(to.po.id.as_str());
        let send_result: Result<()> = match route {
            AutoReplyRoute::Peer => match to.from_role() {
                MessageRole::User => self
                    .message_domain
                    .delivery()
                    .send_to_user(
                        ctx.clone(),
                        SendToUserCommand {
                            from_agent_id: agent_id,
                            to_user_id: &to.po.from_id,
                            content: raw_output,
                            project_id,
                            task_id,
                            reply_to_id,
                        },
                    )
                    .await
                    .map(|_| ()),
                MessageRole::Agent => self
                    .message_domain
                    .delivery()
                    .send_to_agent(
                        ctx.clone(),
                        SendToAgentCommand {
                            from_id: agent_id,
                            from_role: MessageRole::Agent,
                            to_agent_id: &to.po.from_id,
                            content: raw_output,
                            project_id,
                            task_id,
                            reply_to_id,
                            external: Default::default(),
                            attachment_ids: None,
                            message_type: MessageType::Text,
                        },
                    )
                    .await
                    .map(|_| ()),
                MessageRole::System => Ok(()),
            },
            AutoReplyRoute::DeliverToRootUser => match work_root_user_id.as_deref() {
                Some(root_user_id) => {
                    crate::log_info!(
                        &ctx,
                        "soma.reply",
                        agent_id = %agent_id,
                        root_user_id = %root_user_id,
                        task_id = ?task_id,
                        "agent Final delivered to root user (self-assignment / owner briefing)"
                    );
                    self.message_domain
                        .delivery()
                        .send_to_user(
                            ctx.clone(),
                            SendToUserCommand {
                                from_agent_id: agent_id,
                                to_user_id: root_user_id,
                                content: raw_output,
                                project_id,
                                task_id,
                                reply_to_id,
                            },
                        )
                        .await
                        .map(|_| ())
                }
                None => {
                    crate::log_warn!(
                        &ctx,
                        "soma.reply",
                        agent_id = %agent_id,
                        task_id = ?task_id,
                        "agent Final dropped: no root_user_id on message / task / project"
                    );
                    Ok(())
                }
            },
            AutoReplyRoute::SilentClose { reason } => {
                crate::log_info!(
                    &ctx,
                    "soma.reply",
                    "chain closed silently ({}), no message to peer {}, owner notified only",
                    reason,
                    to.po.from_id
                );
                match work_root_user_id.as_deref() {
                    Some(owner_user_id) => self
                        .message_domain
                        .delivery()
                        .send_to_user(
                            ctx.clone(),
                            SendToUserCommand {
                                from_agent_id: agent_id,
                                to_user_id: owner_user_id,
                                content: &format!(
                                    "ℹ️ 小脑判定本条消息里没有需要对方知道的内容，已**静默收口**：对端 Agent {} 一条消息都没有收到（既未回发、也未发知会），该协作链到此终止。\n\n如需继续这段讨论，回复本条并补充新信息、或直接让相关 Agent 重新发起新消息即可（新链重新计数）；若无需继续，忽略本条即可。",
                                    to.po.from_id
                                ),
                                project_id,
                                task_id,
                                reply_to_id,
                            },
                        )
                        .await
                        .map(|_| ()),
                    None => {
                        crate::log_warn!(
                            &ctx,
                            "soma.reply",
                            "no owner user to notify silent chain close (no task/project root_user_id)"
                        );
                        Ok(())
                    }
                }
            }
            AutoReplyRoute::Discard { reason } => {
                crate::log_debug!(
                    &ctx,
                    "soma.reply",
                    "skip auto-reply ({}), from_id={}, type={:?}, final len={}",
                    reason,
                    to.po.from_id,
                    to.po.message_type,
                    raw_output.len()
                );
                Ok(())
            }
            AutoReplyRoute::CloseChainAsNotify { reason } => {
                crate::log_warn!(
                    &ctx,
                    "soma.reply",
                    "chain closed as notify ({}), from_agent={}, final len={}",
                    reason,
                    to.po.from_id,
                    raw_output.len()
                );
                let notify_result: Result<()> = if to.from_role() == MessageRole::Agent {
                    self.message_domain
                        .delivery()
                        .send_to_agent(
                            ctx.clone(),
                            SendToAgentCommand {
                                from_id: agent_id,
                                from_role: MessageRole::Agent,
                                to_agent_id: &to.po.from_id,
                                content: raw_output,
                                project_id,
                                task_id,
                                reply_to_id,
                                external: Default::default(),
                                attachment_ids: None,
                                message_type: MessageType::AgentNotify,
                            },
                        )
                        .await
                        .map(|_| ())
                } else {
                    crate::log_warn!(
                        &ctx,
                        "soma.reply",
                        "chain-close notify skipped: source role is {:?}, not Agent",
                        to.from_role()
                    );
                    Ok(())
                };
                if let Err(e) = &notify_result {
                    crate::log_warn!(
                        &ctx,
                        "soma.reply",
                        "chain-close notify to {} failed: {:?}",
                        to.po.from_id,
                        e
                    );
                }
                let owner_result = match work_root_user_id.as_deref() {
                    Some(owner_user_id) => self
                        .message_domain
                        .delivery()
                        .send_to_user(
                            ctx.clone(),
                            SendToUserCommand {
                                from_agent_id: agent_id,
                                to_user_id: owner_user_id,
                                content: &chain_close_notice(reason, agent_id, &to.po.from_id),
                                project_id,
                                task_id,
                                reply_to_id,
                            },
                        )
                        .await
                        .map(|_| ()),
                    None => {
                        crate::log_warn!(
                            &ctx,
                            "soma.reply",
                            "no owner user to notify chain close (no task/project root_user_id)"
                        );
                        Ok(())
                    }
                };
                notify_result.and(owner_result)
            }
        };

        if let Err(e) = send_result {
            crate::log_warn!(
                &ctx,
                "soma.reply",
                "auto-reply (role={:?} → to={}) failed (non-fatal, will not retry awaken): {:?}",
                to.from_role(),
                to.po.from_id,
                e
            );
        }

        Ok(())
    }

    /// A2A project 按「做完才关」判定收口（无关联任务的一次性问答：回复即完成）
    ///
    /// 与是否真正发出回复无关：空正文 / NO_REPLY 哨兵同样属于「本轮处理完毕」。
    async fn after_reply(&self, run: &SomaRun, to: &Message) -> Result<()> {
        let agent_id = run.agent_id.as_str();
        let ctx = run.ctx.clone();
        if to.from_role() == MessageRole::User
            && to.po.task_id.is_none()
            && let Some(project_id) = &to.po.project_id
            && let Ok(Some(project)) = self
                .project_domain
                .project_manage()
                .get(ctx.clone(), project_id)
                .await
            && serde_json::from_str::<Vec<String>>(&project.po.tags)
                .map(|tags| tags.iter().any(|t| t == "a2a"))
                .unwrap_or(false)
        {
            let tasks = self
                .project_domain
                .task_manage()
                .list(ctx.clone(), Some(project_id), None, None, None, None)
                .await
                .unwrap_or_default();
            let has_in_flight = tasks.iter().any(|t| {
                matches!(
                    t.po.status,
                    common::enums::TaskStatus::Pending | common::enums::TaskStatus::InProgress
                )
            });
            if !has_in_flight
                && let Err(e) = self
                    .project_domain
                    .project_manage()
                    .complete(ctx.clone(), project_id, agent_id.to_string())
                    .await
            {
                crate::log_warn!(
                    &ctx,
                    "soma.reply",
                    project_id = %project_id,
                    error = %e,
                    "A2A project auto-complete failed"
                );
            }
        }
        Ok(())
    }
}

/// 计算 Final 自动回发的最终路由（静态判定 + 协作压力机械判定）
fn resolve_auto_reply_route(
    message: &Message,
    agent_id: &str,
    raw_output: &str,
    chain_pressure: Option<&ChainPressure>,
) -> AutoReplyRoute {
    if let Some(route) = judge_static_reply_route(RouteInput {
        from_role: message.from_role(),
        from_id: &message.po.from_id,
        agent_id,
        message_type: message.message_type(),
        raw_output,
    }) {
        return route;
    }
    chain_pressure
        .map(judge_chain_reply_route)
        .unwrap_or(AutoReplyRoute::Peer)
}

#[cfg(test)]
#[path = "reply_sender_tests.rs"]
mod tests;
