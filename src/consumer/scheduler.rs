//! Cron 触发器消费者（业务层）
//!
//! 作为 AOP 事件中心的订阅者，消费 CRON_TRIGGER 事件。
//! 业务逻辑通过调用 domain 层完成；**重量级动作（如记忆沉淀）只派发事件**，
//! 交给对应的 Async 消费者执行 —— 本消费者是 Sync，跑在 cron 轮询线程里，
//! 在这里做长任务会把其它定时触发器全部堵住。
//!
//! 与 AOP 框架解耦：AOP 只负责事件流转，本模块负责业务编排。

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

use crate::models::events::{AgentSettleEvent, CronTriggerEvent};
use crate::pkg::RequestContext;
use crate::pkg::aop::Event;
use crate::pkg::aop::{ConsumeMode, Consumer, RetryDecision, Subscription};
use crate::pkg::stats::TriggerExecEvent;
use crate::service::dal::message::{MessageDal, RepublishOutcome};
use crate::service::domain::organization::{
    DirectoryReconcileReport, OrganizationDomain, domain as organization_domain,
};
use crate::service::domain::runtime::{RuntimeDomain, domain as runtime_domain};
use common::enums::{EventTopic, TriggerBehavior, TriggerExecStatus};
use common::error::{Error, Result};

// ==================== 消费者实现 ====================

/// 一次触发 attempt 的执行结论（供统计打点）
///
/// 与 `Result` 分开：`Err` 表示需要下轮重捞的失败；`Skipped` 表示配置/条件不满足、
/// 主动放弃但**不重试**（上抛会每 60s 无限重试）。两者在统计表里是不同的 status。
#[derive(Debug)]
struct ExecOutcome {
    status: &'static str,
    /// 跳过原因，或成功但部分子动作失败时的说明（落在 skip_reason 列）
    skip_reason: Option<String>,
    /// 实际派发的下游动作数（Agent 沉淀请求 / 通知消息 / 清理条目…）
    dispatched_count: u64,
}

impl ExecOutcome {
    fn success(dispatched_count: u64) -> Self {
        Self {
            status: TriggerExecStatus::Success.as_str(),
            skip_reason: None,
            dispatched_count,
        }
    }

    /// 成功但有部分子动作失败：status 仍 success（不触发重捞），
    /// 但把失败摘要写进 skip_reason，避免统计把「部分失败」伪装成「全成功」。
    fn success_with_note(dispatched_count: u64, note: impl Into<String>) -> Self {
        Self {
            status: TriggerExecStatus::Success.as_str(),
            skip_reason: Some(note.into()),
            dispatched_count,
        }
    }

    fn skipped(reason: impl Into<String>) -> Self {
        Self {
            status: TriggerExecStatus::Skipped.as_str(),
            skip_reason: Some(reason.into()),
            dispatched_count: 0,
        }
    }
}

/// 本消费者用到的 runtime 能力（窄接口：单测可注入 fake，不把大 domain trait 拖进来）
#[async_trait]
pub trait CronRuntime: Send + Sync {
    /// 全部有待沉淀短期记忆的 Agent id（去重）
    async fn pending_settle_agents(&self, ctx: RequestContext) -> Result<Vec<String>>;
    /// Agent 是否忙（有在跑任务）
    fn is_agent_unavailable(&self, agent_id: &str) -> bool;
}

/// 生产实现：委托 `RuntimeDomain`
pub struct RuntimeCronRuntime(Arc<dyn RuntimeDomain>);

#[async_trait]
impl CronRuntime for RuntimeCronRuntime {
    async fn pending_settle_agents(&self, ctx: RequestContext) -> Result<Vec<String>> {
        use crate::service::dao::memory::{MemoryQuery, MemorySortOrder};
        use common::enums::{MemoryStatus, MemoryType};

        // 索引表规模有限（只含摘要），取全量 Active 短期记忆后去重即可。
        // 上限是防御值：正常远达不到；触达时下次周期会继续处理剩余部分。
        let pending = self
            .0
            .memory()
            .query(
                ctx,
                MemoryQuery {
                    status: Some(MemoryStatus::Active),
                    memory_type: Some(MemoryType::ShortTerm),
                    limit: Some(1000),
                    order: MemorySortOrder::OldestFirst,
                    ..Default::default()
                },
            )
            .await?;
        let mut ids: Vec<String> = pending
            .iter()
            .filter_map(|m| {
                crate::handlers::hr::agent::settle_memory::short_term_of(m)
                    .map(|i| i.agent_id.clone())
            })
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    fn is_agent_unavailable(&self, agent_id: &str) -> bool {
        self.0.is_agent_unavailable(agent_id)
    }
}

/// 重投滞留跟进通知（窄接口）
#[async_trait]
pub trait CronNotifier: Send + Sync {
    async fn republish_created(
        &self,
        ctx: RequestContext,
        message_id: &str,
    ) -> Result<RepublishOutcome>;
}

/// 生产实现：委托 `MessageDal`
pub struct MessageCronNotifier(Arc<dyn MessageDal>);

#[async_trait]
impl CronNotifier for MessageCronNotifier {
    async fn republish_created(
        &self,
        ctx: RequestContext,
        message_id: &str,
    ) -> Result<RepublishOutcome> {
        self.0.republish_created(ctx, message_id).await
    }
}

/// 对端目录对账（窄接口）
#[async_trait]
pub trait CronReconciler: Send + Sync {
    async fn reconcile_directories(&self) -> Result<DirectoryReconcileReport>;
}

/// 生产实现：委托 `OrganizationDomain`
pub struct OrgCronReconciler(Arc<dyn OrganizationDomain>);

#[async_trait]
impl CronReconciler for OrgCronReconciler {
    async fn reconcile_directories(&self) -> Result<DirectoryReconcileReport> {
        self.0
            .organization_manage()
            .reconcile_directories(RequestContext::new_system())
            .await
    }
}

/// Cron 触发器消费者
///
/// 订阅 CRON_TRIGGER 事件，按 payload.action 分发到不同 domain 处理。
/// 作为 AOP 的 Sync 消费者，事件发布时直接调用 on_event。
///
/// 依赖以窄接口注入（`new()` 是生产组合根，`with_deps()` 供测试），
/// 不再在业务方法里直接取 domain/dal 全局单例。
pub struct CronTriggerConsumer {
    runtime: Arc<dyn CronRuntime>,
    notifier: Arc<dyn CronNotifier>,
    reconciler: Arc<dyn CronReconciler>,
}

impl Default for CronTriggerConsumer {
    fn default() -> Self {
        Self::new()
    }
}

impl CronTriggerConsumer {
    /// 生产组合根：把全局单例适配为窄接口（唯一取全局的位置）。
    pub fn new() -> Self {
        Self {
            runtime: Arc::new(RuntimeCronRuntime(runtime_domain())),
            notifier: Arc::new(MessageCronNotifier(crate::service::dal::message::dal())),
            reconciler: Arc::new(OrgCronReconciler(organization_domain())),
        }
    }

    /// 注入式构造（测试/自定义组合根）。
    pub fn with_deps(
        runtime: Arc<dyn CronRuntime>,
        notifier: Arc<dyn CronNotifier>,
        reconciler: Arc<dyn CronReconciler>,
    ) -> Self {
        Self {
            runtime,
            notifier,
            reconciler,
        }
    }
}

#[async_trait]
impl Consumer for CronTriggerConsumer {
    fn name(&self) -> &str {
        "cron_trigger"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        // `.notify_producer()` 是**必需**的：`mark_trigger_executed` 已从生产者的
        // `tick()` 搬到 `CronTriggerProducer::on_consumed`（修 P3），不声明它就永不回调
        // → 触发器再也推进不了 `next_run_at` → 每个 tick 都重复触发同一个触发器。
        //
        // ⚠️ **不能**再声明 `.ordered()`：本消费者是 `ConsumeMode::Sync`，注册期硬校验
        // 会直接 `Err`（内联执行、无队列无门闩，声明 ordered 是谎言）。
        vec![Subscription::new(EventTopic::CronTrigger).notify_producer()]
    }

    fn consume_mode(&self) -> ConsumeMode {
        ConsumeMode::Sync
    }

    /// **永不放弃**：一次执行失败**不能**被当成"这次就算执行过了"
    ///
    /// ⚠️ **必须**覆写默认的 `decide_retry`：默认策略会按「永久性错误码」判 `Discard`，
    /// 而框架对 `Discard` 的处理是 ack + 照常回调 `on_consumed` → 于是失败的那一次
    /// 会被 `mark_trigger_executed` 标记成"已执行"（触发器推进到下一个 cron 点）。
    /// 一次瞬时 DB 抖动就能让一个日级触发器**丢掉一整天**。
    ///
    /// 返回 `Retry` 的语义是「交给下一次机会」：本消费者是 Sync，投递结论没有重投
    /// 驱动者 —— 失败不 mark，但派发项已出队且租约持有 5 分钟，实际靠 60s DB 兜底
    /// 刷新 / 租约过期后重捞重试，不是「下个 tick 立即重来」。
    fn decide_retry(&self, _err: &str, _attempt: u32) -> RetryDecision {
        RetryDecision::Retry
    }

    async fn on_event(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        let started_at = std::time::Instant::now();
        // 反序列化失败时连 trigger_id 都拿不到，无可归因的统计维度；直接上抛。
        let event: CronTriggerEvent = serde_json::from_value(event).map_err(|e| {
            Error::internal(format!("failed to deserialize cron trigger event: {}", e))
        })?;

        // 执行体整体作为一个 attempt：payload 解析等前置错误也在打点范围内，
        // 不再有「事件已解析但 stat 缺账」的漏记路径。
        let dispatch_result = self.execute_attempt(&event).await;

        // 打点维度从 event 推导（解析失败时 action 取顶层列，仍可归因）。
        let behavior = TriggerBehavior::from(event.behavior);
        let action = event.action.clone();
        let (status, skip_reason, dispatched_count) = match dispatch_result.as_ref() {
            Ok(o) => (o.status, o.skip_reason.clone(), o.dispatched_count),
            Err(e) => (TriggerExecStatus::Failed.as_str(), Some(e.to_string()), 0),
        };
        let duration_ms = started_at.elapsed().as_millis() as u64;
        // 统计事件是「尽力而为」：打点失败不能改变业务结论（尤其不能把成功变失败
        // → 触发无谓重捞），故这里用 `let _ =`。Stats 走请求级 ctx，不注入。
        if let Some(stats) = ctx.stats_opt() {
            let _ = stats
                .record(
                    ctx.clone(),
                    TriggerExecEvent {
                        timestamp: chrono::Utc::now().timestamp_millis(),
                        trigger_id: event.trigger_id.clone(),
                        trigger_name: event.trigger_name.clone(),
                        action,
                        behavior: behavior.as_tag().to_string(),
                        status: status.to_string(),
                        skip_reason,
                        org_id: event.org_id.clone(),
                        owner_user_id: event.owner_user_id.clone(),
                        agent_id: event.agent_id.clone(),
                        call_count: 1,
                        duration_ms: Some(duration_ms),
                        dispatched_count,
                        ..Default::default()
                    },
                )
                .await;
        }
        dispatch_result.map(|_| ())
    }
}

impl CronTriggerConsumer {
    /// 一次 attempt 的执行本体：Err 上抛（下轮重捞）；
    /// Ok(outcome) 含成功 / 主动跳过两态。所有错误路径都回到 on_event 统一打点。
    async fn execute_attempt(&self, event: &CronTriggerEvent) -> Result<ExecOutcome> {
        sys_debug!(
            "received cron trigger event: {} (trigger_id: {}, action to be parsed)",
            event.id(),
            event.trigger_id
        );

        // 行为模板从事件读取（默认 SyncMaintenance），不回查表。
        let behavior = TriggerBehavior::from(event.behavior);
        // 系统维护 payload 是 {"action":...} 分派外框，格式错误要报错；
        // 日程按 behavior 分派，payload 只是 Agent 留下的自由信息，消费端不解析、不解释。
        let payload: CronTriggerPayload = if behavior == TriggerBehavior::SyncMaintenance {
            serde_json::from_str(&event.payload).map_err(|e| {
                Error::bad_request(format!(
                    "invalid cron trigger payload for trigger {}: {}",
                    event.trigger_id, e
                ))
            })?
        } else {
            CronTriggerPayload::default()
        };

        // 顶层 action 列优先，存量记录回落 payload.action（A-设计 §2.3 兼容路径）。
        let action = resolve_action(event.action.as_deref(), &payload.action);
        sys_info!(
            "cron trigger fired: {} (trigger_id: {}, action: {}, behavior: {:?})",
            event.trigger_name,
            event.trigger_id,
            action,
            behavior
        );

        match behavior {
            TriggerBehavior::SyncMaintenance => {
                self.dispatch_sync_maintenance(event, action, &payload)
                    .await
            }
            TriggerBehavior::AsyncNotify => self.dispatch_async_notify(event, action).await,
            TriggerBehavior::AsyncAgentWakeup => {
                self.dispatch_async_agent_wakeup(event, action).await
            }
        }
    }
}

// ==================== 业务编排（调用 domain 层）====================

impl CronTriggerConsumer {
    /// 同步维护模板：现有 6 个 action 分支原样保留，零行为回归。
    /// 每个 handler 自报派发数与部分失败说明，统计口径与实际动作一致。
    async fn dispatch_sync_maintenance(
        &self,
        event: &CronTriggerEvent,
        action: &str,
        payload: &CronTriggerPayload,
    ) -> Result<ExecOutcome> {
        let params = payload.action_params();

        match action {
            "agent_rest" => self.handle_agent_rest(event, &params).await,
            "project_followup" => self.handle_project_followup(&params).await,
            "pending_notification_redelivery" => {
                self.handle_pending_notification_redelivery().await
            }
            "tool_log_cleanup" => self.handle_tool_log_cleanup().await,
            "vector_maintenance" => self.handle_vector_maintenance().await,
            "directory_reconcile" => self.handle_directory_reconcile().await,
            _ => {
                sys_warn!(
                    "unknown action '{}' for trigger {} (id: {})",
                    action,
                    event.trigger_name,
                    event.trigger_id
                );
                Ok(ExecOutcome::skipped(format!("unknown action: {action}")))
            }
        }
    }

    /// 异步通知模板：给用户提醒（不唤醒 Agent），走 `send_to_user` → `message.created`。
    ///
    /// ⚠️ 受众是 `owner_user_id`（归属用户），发送者是 `agent_id`（负责 Agent）——
    /// 推送面 = 受众，不能用创建者冒充发送者（用户经 HTTP 建日程时创建者是用户，
    /// 硬当成 Agent 发送会造出 role 与 id 不一致的消息）。
    /// ctx 用 `new_system()` + `enrich_org_from_project_user` 补 root_user_id：
    /// 少了这一步 `MessagePo.root_user_id=""` → SSE 不推、Final 路由丢失。
    async fn dispatch_async_notify(
        &self,
        event: &CronTriggerEvent,
        action: &str,
    ) -> Result<ExecOutcome> {
        use crate::service::domain::message::SendToUserCommand;
        use crate::service::domain::message::domain as message_domain;

        let to_user_id = event.owner_user_id.as_deref().unwrap_or_default();
        if to_user_id.is_empty() {
            // 配置错误不会自愈：上抛会让每 60s 无限重试，告警后 Ok 跳过更稳。
            sys_error!(
                "schedule trigger {} (behavior=AsyncNotify) has no owner_user_id; skipping",
                event.trigger_id
            );
            return Ok(ExecOutcome::skipped("missing owner_user_id"));
        }

        let ctx = RequestContext::new_system();
        let ctx = crate::consumer::enrich_org_from_project_user(&ctx, to_user_id).await;
        let content = build_schedule_notify_content(event, action);
        // 负责 Agent 发起提醒；纯用户提醒（未指定负责 Agent）用系统哨兵，
        // 由 `send_to_user` 按 ID 推导出 `from_role=System`（不再落成 Agent/system）。
        let from_agent_id = event
            .agent_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(common::constants::message::SYSTEM_SENDER_ID);

        let cmd = SendToUserCommand {
            from_agent_id,
            to_user_id,
            content: &content,
            project_id: None,
            task_id: None,
            reply_to_id: None,
        };
        let sent = message_domain().delivery().send_to_user(ctx, cmd).await?;
        sys_info!(
            "schedule notify delivered: trigger={}, message={}",
            event.trigger_id,
            sent.po.id
        );
        Ok(ExecOutcome::success(1))
    }

    /// Agent 唤醒模板：定时日程到点唤醒目标 Agent 执行动作。
    ///
    /// 走 `send_to_agent` → `message.created` → Async `agent.awakening`，
    /// 白拿 busy 抢占 / 唤醒门闩 / `order_key=agent_id` 串行 / 去重 / 滞留重投 /
    /// Final 路由六套机制。本消费者是 Sync，只到「消息落库 + 事件发布」为止。
    ///
    /// ⚠️ `external_key` 用 `trigger_id + created_at` 做幂等：租约崩溃重捞时
    /// 同一封套会再次投递，`send_to_agent` 靠它直接返回既有消息，不重复唤醒。
    async fn dispatch_async_agent_wakeup(
        &self,
        event: &CronTriggerEvent,
        action: &str,
    ) -> Result<ExecOutcome> {
        use crate::service::domain::message::SendToAgentCommand;
        use crate::service::domain::message::domain as message_domain;
        use common::enums::{MessageRole, MessageType};

        let to_agent_id = event.agent_id.as_deref().unwrap_or_default();
        if to_agent_id.is_empty() {
            sys_error!(
                "schedule trigger {} (behavior=AsyncAgentWakeup) has no agent_id; skipping",
                event.trigger_id
            );
            return Ok(ExecOutcome::skipped("missing agent_id"));
        }

        let owner = event.owner_user_id.as_deref().unwrap_or_default();
        let ctx = RequestContext::new_system();
        let ctx = crate::consumer::enrich_org_from_project_user(&ctx, owner).await;
        let content = build_schedule_wakeup_content(event, action);
        let external_key = format!("schedule:{}:{}", event.trigger_id, event.created_at);
        let external = common::models::ExternalMessageContext {
            external_key: Some(external_key.clone()),
            ..Default::default()
        };

        let cmd = SendToAgentCommand {
            from_id: "system",
            from_role: MessageRole::System,
            to_agent_id,
            content: &content,
            project_id: None,
            task_id: None,
            reply_to_id: None,
            external,
            attachment_ids: None,
            message_type: MessageType::ScheduleTrigger,
        };
        let sent = message_domain().delivery().send_to_agent(ctx, cmd).await?;
        sys_info!(
            "schedule wakeup delivered: trigger={}, agent={}, message={}",
            event.trigger_id,
            to_agent_id,
            sent.po.id
        );
        Ok(ExecOutcome::success(1))
    }

    /// agent_rest 动作：**只派发沉淀请求**，不在此处执行沉淀
    ///
    /// 作用域：payload 指定 `agent_id` 时只派发该 Agent；**缺省（系统默认触发器）
    /// 则扫描所有存在未沉淀短期记忆的 Agent 逐个派发**。
    ///
    /// 执行交给 `agent.awakening` 消费者（`consumer/message.rs::handle_settle_request`），
    /// 本消费者只做两件事：解析目标 Agent + publish 事件。
    /// **不要在这里改回同步调用 `load_and_settle`**：
    /// - 本消费者是 `ConsumeMode::Sync`，同步跑一场沉淀（LLM 往返，实测数分钟）会把整个
    ///   cron 轮询堵住，其它触发器（工具日志清理 / 目录对账）只能干等
    /// - Agent 忙时同步路径只能「跳过」，而触发器随后就会把 `next_run_at` 推到下一个
    ///   cron 点（日触发 = 次日）→ 一次跳过丢一天。走队列则 `order_key = agent_id`
    ///   使沉淀与发给同一 Agent 的消息落在同一条队列上串行，忙时不丢、也不刷重试日志
    async fn handle_agent_rest(
        &self,
        event: &CronTriggerEvent,
        extra: &Value,
    ) -> Result<ExecOutcome> {
        // payload 非法属于**持久性配置错误**：重试不会自愈，按「主动跳过」处理
        // （只告警、不重捞）。上抛会因 `decide_retry=Retry` 变成每 60s 无限重试，
        // 且 `next_run_at` 永不推进（原实现的「失败只告警」就是为规避这个重试风暴）。
        let payload: AgentRestPayload = match serde_json::from_value(extra.clone()) {
            Ok(payload) => payload,
            Err(e) => {
                sys_error!(
                    "invalid agent_rest payload for trigger {} (id: {}): {}",
                    event.trigger_name,
                    event.trigger_id,
                    e
                );
                return Ok(ExecOutcome::skipped(format!(
                    "invalid agent_rest payload: {e}"
                )));
            }
        };

        let ctx = RequestContext::new_system();
        // 不传 settle_limit 时用自适应上限：实际批量由上下文预算决定，
        // 该字段仅作为条数上限提示（见 common::constants::settle::PENDING_MAX_ITEMS）。
        let settle_limit = payload
            .settle_limit
            .unwrap_or(common::constants::settle::PENDING_MAX_ITEMS);

        // 解析本次要沉淀的 Agent 集合：指定 agent_id → 单个；缺省 → 全部有待沉淀记忆的 Agent
        let agent_ids: Vec<String> = match &payload.agent_id {
            Some(id) => vec![id.clone()],
            None => self.runtime.pending_settle_agents(ctx.clone()).await?,
        };

        sys_info!(
            "agent_rest action triggered by {} (trigger_id: {}, agents: {:?})",
            event.trigger_name,
            event.trigger_id,
            agent_ids
        );

        // 逐个 Agent 派发沉淀请求。order_key = agent_id 与 message.created（接收者为
        // Agent 时）同源，且两者现在同属 agent.awakening 消费者的同一条队列 →
        // 同 Agent 的沉淀与消息在**队列层**就串行，无需依赖运行期抢占失败来兜底。
        for agent_id in &agent_ids {
            crate::pkg::aop::publish(
                &ctx,
                AgentSettleEvent::new(agent_id, settle_limit, &event.trigger_name),
            )
            .await;
        }

        sys_info!(
            "agent_rest 完成: 已派发 {} 个 Agent 的沉淀请求（trigger_id: {}），执行由 agent.awakening 消费者承担",
            agent_ids.len(),
            event.trigger_id
        );

        Ok(ExecOutcome::success(agent_ids.len() as u64))
    }

    /// project_followup 动作：对停滞且无人正在处理的项目发送跟进通知
    ///
    /// 定时补偿场景（Agent Loop Engine 场景 3）：扫描所有 InProgress 且
    /// owner_agent_id 非空的项目，向 Owner Agent 发送 ProjectFollowupNotification
    /// 消息，驱动其检查项目进度并处理阻塞任务。
    ///
    /// 判据（循环内按代价从低到高，全部是**确定性判据**）：
    /// ⓪ Reflex 工作区项目豁免（由反射 poll 自驱动，催办只会打断会话）；
    /// ① status InProgress 且有 owner（候选查询已保证）；
    /// ② 距上次跟进 < `min_followup_interval` 则跳过（节流）；
    /// ③ 该项目已有 Pending 跟进通知则跳过（一次批量查询，循环内只查 HashSet）；
    /// ④ 数据层面停滞（`assess_stall`）：最近无活动 < `stall_threshold` 则跳过。
    ///
    /// ⚠️ 曾经还有「项目内无 Busy Agent」「Owner 运行态可用」两道关，已删除：
    /// 巡检是机械性兜底，不该被「可能有人正在处理」的猜测抑制（论证见
    /// `task_event_consumer.rs` 文件头「为什么不再用『谁在忙』来决定是否通知」）。
    /// 投递后若接收方确实占线，消息留在 `Pending` 由
    /// [`Self::handle_pending_notification_redelivery`] 定时重投。
    async fn handle_project_followup(&self, _extra: &Value) -> Result<ExecOutcome> {
        use crate::service::dao::message::MessageQuery;
        use crate::service::domain::message::SendToAgentCommand;
        use crate::service::domain::message::builder::build_project_finalize_content;
        use crate::service::domain::message::builder::build_project_followup_content;
        use crate::service::domain::message::domain as message_domain;
        use crate::service::domain::project::domain as project_domain;
        use common::constants::utils;
        use common::enums::{MessageRole, MessageStatus, MessageType};
        use std::collections::HashSet;

        let ctx = RequestContext::new_system();
        let cfg = crate::config::get();
        let stall_threshold_seconds = cfg.project_followup.stall_threshold_seconds;
        let min_followup_interval_seconds = cfg.project_followup.min_followup_interval_seconds;

        // 1. 查询所有进行中且有 Owner Agent 的项目
        let projects = project_domain()
            .project_manage()
            .list_in_progress_with_owner(ctx.clone())
            .await?;

        // 2. 一次批量查询「已有在途跟进通知」的项目集合（替代循环内逐个查询的 N+1）
        //
        // 为什么以**项目**为去重作用域而不是 Agent：Owner 带多个项目时，按 Agent 去重会让
        // 第一个项目一直占着门（每次 tick 都从列表头部命中它），后面的项目永远排不上。
        //
        // ⚠️ 判据是**未完成**（`Pending | Processing`）：已被 Owner 领走（`Processing`）的
        // 跟进通知仍在途，漏掉它会导致同一项目被重复投跟进通知。
        let candidate_ids: Vec<String> = projects.iter().map(|p| p.po.id.clone()).collect();
        let pending_project_ids: HashSet<String> = if candidate_ids.is_empty() {
            HashSet::new()
        } else {
            let pending = message_domain()
                .management()
                .query(
                    ctx.clone(),
                    MessageQuery {
                        project_ids: Some(candidate_ids.clone()),
                        message_type: Some(MessageType::ProjectFollowupNotification),
                        status_in: Some(vec![MessageStatus::Pending, MessageStatus::Processing]),
                        limit: Some(candidate_ids.len().max(1)),
                        ..Default::default()
                    },
                )
                .await?;
            pending
                .iter()
                .filter_map(|m| m.po.project_id.clone())
                .collect()
        };

        let now = utils::current_timestamp_ms();
        let mut sent = 0u64;
        let mut issues: Vec<String> = Vec::new();

        for project in projects {
            let owner_agent_id = match &project.po.owner_agent_id {
                Some(id) => id,
                None => continue,
            };

            // ⓪ Reflex 工作区豁免：这类项目由反射 poll 循环自驱动（游戏任务/产物快照），
            // 判定「停滞」是误判——它没有常规协作活动，也不该被催办消息打断会话。
            // 判据与前端同源（名字前缀或 tag），兼容早期未打 tag 的存量项目。
            if common::constants::reflex::is_reflex_project(
                &project.po.name,
                &project.po.get_tags(),
            ) {
                sys_info!("Reflex 工作区项目 {} 跳过停滞巡检催办", project.po.id);
                continue;
            }

            // 不再判「项目内有没有 Agent 在忙」「Owner 是否 Busy/Resting」：
            // 巡检与任务完成通知同属**机械性兜底**，用一个「可能有人处理过」的猜测
            // 去抑制它，会让项目在「别人忙完却没产生新事件」时永久停在原地。
            // 真正需要抑制的是「同一项目已有未处理通知」（⑤）—— 那是确定性判据。
            //
            // 投递失败/接收方占线不会丢消息：落库为 Pending，AOP 退避重投失败后
            // 仍停在 Pending，由 `handle_pending_notification_redelivery` 定时兜底。

            // ④ 节流：距上次跟进不足 min_followup_interval 则跳过
            // `last_followup_at` 为 None（从未跟进）时不触发节流。
            if let Some(last_followup_at) = project.po.last_followup_at {
                let elapsed = now.saturating_sub(last_followup_at);
                if elapsed < min_followup_interval_seconds * 1000 {
                    sys_info!(
                        "项目 {} 距上次跟进仅 {}s（< {}s），跳过本次跟进",
                        project.po.id,
                        elapsed / 1000,
                        min_followup_interval_seconds
                    );
                    continue;
                }
            }
            // ⑤ 去重：该项目已有「未处理」的跟进通知 → 本次不再重复发
            //
            // 上面的 `is_unavailable` 只看**运行态内存**，看不见「已投递但还堵在队列里」
            // 的消息。Agent 长时间占线（一次巡检跑 20 分钟是常态）时，每个 tick 都会
            // 再追加一条，队列里叠出一串**同项目**的跟进通知 —— 之后每消化一条就要重跑
            // 一遍长巡检。以落库状态为准查一次（循环前已批量预取），把它「合并」成一条。
            if pending_project_ids.contains(&project.po.id) {
                sys_info!(
                    "项目 {} 已有未处理的跟进通知（owner={}），跳过本次投递",
                    project.po.id,
                    owner_agent_id
                );
                continue;
            }

            // ⑥ 数据层面停滞判据：项目最近无活动 < stall_threshold 则跳过（下沉 domain 复用）
            let assess = project_domain()
                .project_manage()
                .assess_stall(ctx.clone(), &project, stall_threshold_seconds)
                .await?;
            if !assess.stalled {
                sys_info!(
                    "项目 {} 最近活动距今仅 {}s（< {}s），未停滞，跳过跟进",
                    project.po.id,
                    now.saturating_sub(assess.last_activity_at) / 1000,
                    stall_threshold_seconds
                );
                continue;
            }

            // 构建消息内容（意图指令嵌入消息本体；带上预取的进度快照省去 Agent 一跳查询）
            //
            // 分支：项目仍有任务但已全部终态（无任何可推进的活跃任务）→ 大概率卡在
            // 收尾环节（状态流转 + 最终汇报），切换为「收尾」语义而非「催办进度」，
            // 避免 Agent 对着 100% 快照困惑地乱建任务。空项目（total==0）不命中，
            // 维持原「去推进」跟进。
            let content = if assess.progress_summary.all_tasks_terminal() {
                build_project_finalize_content(&project.po.name, &assess.progress_summary)
            } else {
                build_project_followup_content(&project.po.name, Some(&assess.progress_summary))
            };

            // 补齐上下文：归属用户（工具凭据 / 画像 / 投递归属）+ 组织（见 helper 说明）
            let ctx =
                crate::consumer::enrich_org_from_project_user(&ctx, &project.po.root_user_id).await;

            // 【三身份】巡检是**系统**触发的动作，派发者就是 system；结论由
            // 路由规则 `owner_briefing` 交给项目归属用户（不再借 from 位中继）。
            // `ctx.user_id` 已由上面的 helper 补成归属用户 ⇒ 消息行
            // `root_user_id` 与工具凭据都指向同一个人。
            let cmd = SendToAgentCommand {
                from_id: "system",
                from_role: MessageRole::System,
                to_agent_id: owner_agent_id,
                content: &content,
                project_id: Some(&project.po.id),
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::ProjectFollowupNotification,
            };

            match message_domain()
                .delivery()
                .send_to_agent(ctx.clone(), cmd)
                .await
            {
                Ok(_) => {
                    sent += 1;
                    // 发送成功后记账，供下一轮节流判据使用（失败不记，下个 tick 会重试）
                    if let Err(e) = project_domain()
                        .project_manage()
                        .record_followup(ctx.clone(), &project.po.id)
                        .await
                    {
                        sys_warn!(
                            "项目跟进成功但记账 last_followup_at 失败: project={}, err={}",
                            project.po.id,
                            e
                        );
                        issues.push(format!("followup accounting failed: {}", project.po.id));
                    }
                }
                Err(e) => {
                    sys_warn!("发送项目跟进消息失败: agent={}, err={}", owner_agent_id, e);
                    issues.push(format!("followup send failed: {}", owner_agent_id));
                }
            }
        }

        if issues.is_empty() {
            Ok(ExecOutcome::success(sent))
        } else {
            Ok(ExecOutcome::success_with_note(sent, issues.join("; ")))
        }
    }

    /// pending_notification_redelivery 动作：重投「滞留 Pending」的跟进类通知
    ///
    /// # 为什么需要它
    ///
    /// 跟进通知（任务完成驱动 / 定时巡检驱动）是项目推进的**机械性兜底**：它不该
    /// 被「可能有人在处理」抑制，所以两道「谁在忙」的门禁已经删掉。但投递出去之后
    /// 还有一段路：消费侧要先用 `try_set_busy` 抢占接收方，抢不到就 nack 重投，
    /// 退避若干次仍失败则 `Discard` —— 此时 AOP 队列已移除事件，而框架仍会回调
    /// `on_consumed` ⇒ 消息落 `Processed` 终态。**本动作救不了这条路径**（详见下文
    /// 「兜底边界」），它兜的是另一类问题。
    ///
    /// 本动作就是补上这个确定性兜底：**消息表是权威待办，队列只是加速器**。
    ///
    /// # 兜底边界（哪些丢它能救、哪些救不了）
    ///
    /// - ✅ **能救「事件没了但消息还在」**：进程重启（`in_memory` 队列全丢）、
    ///   `publish` 时无订阅者、`on_consumed` 写库失败。这些场景下消息停在 `Pending`，
    ///   重投能把它捡回来。
    /// - ❌ **救不了「消费一直失败直到 Discard」**：那类消息是 `Processed` 终态，
    ///   本扫描**刻意不碰**（碰了等于把坏事件反复拉回来，每 5 分钟炸一次日志）。
    ///   跟进通知本身就是冗余兜底，Owner 忙完通常会自己推进，且下一轮任务完成事件
    ///   仍会重新派发 —— 这是「尽力而为」而非「绝对不丢」的取舍。
    ///
    /// # 判据为什么这么定
    ///
    /// - **状态必须只看 `Pending`**：窄口径。`Processing` 表示已被领走、正在跑，
    ///   捞它重投会造成同一条消息并发消费两次（去重要宽、重投要窄，见
    ///   `MessageStatus::is_unfinished` 的对照表）；
    /// - **滞留时间窗**（`STALE_AFTER_MS`）：双重保险 —— 既避免捞到刚创建还没来得及
    ///   被消费的消息，也让 crashes 留下来的孤儿有时间自己走完重试；
    /// - **队列可见性才是主判据**：即便消息仍停在 `Pending`，只要队列里还有它的事件，
    ///   就说明它没丢（`RepublishOutcome::AlreadyQueued`）—— 状态可能写失败、也可能
    ///   还没轮到写，两者本就不同步；
    /// - **接收方必须空闲**：占线时重投只会被 nack，白刷日志还占着 `order_key` 门闩，
    ///   等它空出来的下一轮即可；
    /// - **只看跟进类**（`TaskDispatchNotification` / `ProjectFollowupNotification`）：
    ///   普通对话的「重投」应由用户重发决定，框架不该替用户复活一条闲聊；
    ///   而 `TaskAssignment` 有 `dispatch_ready_successors` 这个更精确的补发方。
    ///
    /// 重投复用 `MessageDal::republish_created`（与首次投递共用事件构造点），
    /// 消费侧还有 `status == Processed` 幂等守卫兜底，故即便队列判重漏掉也安全。
    async fn handle_pending_notification_redelivery(&self) -> Result<ExecOutcome> {
        use crate::service::domain::message::domain as message_domain;

        /// 滞留阈值：留足一次完整 LLM 会话的余量（巡检类会话实测可能十几分钟）
        const STALE_AFTER_MS: i64 = 15 * 60 * 1000;
        /// 单轮重投上限：防御值，正常远达不到；触顶时下个周期继续
        const SCAN_LIMIT: usize = 50;

        let ctx = RequestContext::new_system();
        let stale = message_domain()
            .list_stale_pending_notifications(ctx.clone(), STALE_AFTER_MS, SCAN_LIMIT)
            .await?;

        if stale.is_empty() {
            return Ok(ExecOutcome::success(0));
        }

        let mut already_queued = 0usize;
        let mut redelivered = 0usize;
        let mut busy_skipped = 0usize;
        let mut failed = 0usize;

        for message in &stale {
            let agent_id = &message.po.to_id;
            if self.runtime.is_agent_unavailable(agent_id) {
                busy_skipped += 1;
                continue;
            }

            match self
                .notifier
                .republish_created(ctx.clone(), &message.po.id)
                .await
            {
                Ok(RepublishOutcome::Redelivered) => {
                    redelivered += 1;
                    sys_info!(
                        "重投滞留跟进通知: message_id={}, agent={}, type={:?}, created_at={}",
                        message.po.id,
                        agent_id,
                        message.message_type(),
                        message.po.created_at
                    );
                }
                // 队列里还有它的事件 ⇒ 它没丢，只是还没轮到 / 正在跑。
                // 这是**健康信号**，与「已处理完」语义完全不同 —— 必须单独计数，
                // 否则「重投 0 条」这条日志无法判断到底该不该紧张。
                Ok(RepublishOutcome::AlreadyQueued) => {
                    already_queued += 1;
                }
                // 状态在这一瞬间变了（被别的路径处理掉）→ 正常现象，不算失败
                Ok(RepublishOutcome::NotPending) => {}
                Err(e) => {
                    failed += 1;
                    sys_warn!(
                        "重投滞留跟进通知失败: message_id={}, agent={}, err={}",
                        message.po.id,
                        agent_id,
                        e
                    );
                }
            }
        }

        sys_info!(
            "pending_notification_redelivery 完成: 扫描 {} 条滞留通知，重投 {} 条，队列在途跳过 {} 条，接收方占线跳过 {} 条，失败 {} 条",
            stale.len(),
            redelivered,
            already_queued,
            busy_skipped,
            failed
        );
        if failed == 0 {
            Ok(ExecOutcome::success(redelivered as u64))
        } else {
            Ok(ExecOutcome::success_with_note(
                redelivered as u64,
                format!("{failed} redeliveries failed"),
            ))
        }
    }

    /// tool_log_cleanup 动作：清理超期工具运行日志（① 运行时输出 TTL）
    ///
    /// 保留天数读 `[tool_log].retention_days` 配置（0 = 不清理）；
    /// Running 进程日志所在日期目录受保护跳过（见 tool_log_retention 模块）。
    async fn handle_tool_log_cleanup(&self) -> Result<ExecOutcome> {
        let config = crate::config::get();
        let retention_days = config.tool_log.retention_days;
        if retention_days == 0 {
            sys_info!("tool_log_cleanup: retention_days = 0，跳过清理");
            return Ok(ExecOutcome::skipped("retention_days = 0"));
        }

        let base_path = config.base_data_path();
        let report = tokio::task::spawn_blocking(move || {
            crate::pkg::tool_log_retention::cleanup_tool_logs(&base_path, retention_days)
        })
        .await
        .map_err(|e| Error::internal(format!("tool log cleanup task join error: {}", e)))?;

        sys_info!(
            "tool_log_cleanup 完成: 扫描 {} 个日志根，删除 {} 个日期目录 / {} 个文件，释放 {} 字节，{} 个目录因 Running 保护跳过",
            report.scanned_roots,
            report.removed_dirs,
            report.removed_files,
            report.freed_bytes,
            report.skipped_dirs
        );
        Ok(ExecOutcome::success(
            (report.removed_dirs + report.removed_files) as u64,
        ))
    }

    /// vector_maintenance 动作：合并向量表碎片并回收超过保留窗口的旧版本
    ///
    /// LanceDB 每次写入都会产生新版本（manifest 只追加不回收），长期运行后
    /// `_versions/` 会远大于真实数据；碎片不合并还会让查询退化为全量扫描。
    /// 保留窗口由 [`crate::pkg::storage::VectorMaintenanceOptions::default`] 决定。
    async fn handle_vector_maintenance(&self) -> Result<ExecOutcome> {
        let report = match crate::pkg::storage::get()
            .vector()
            .maintain(crate::pkg::storage::VectorMaintenanceOptions::default())
            .await
        {
            Ok(report) => report,
            Err(e) => {
                log_error!("vector_maintenance 执行失败: {}", e);
                return Err(e);
            }
        };

        log_info!(
            "vector_maintenance 完成: collections={}, failed={}, fragments_removed={}, bytes_removed={}, old_versions_removed={}",
            report.collections,
            report.failed,
            report.fragments_removed,
            report.bytes_removed,
            report.old_versions_removed
        );
        let dispatched = report.fragments_removed as u64 + report.old_versions_removed;
        if report.failed == 0 {
            Ok(ExecOutcome::success(dispatched))
        } else {
            Ok(ExecOutcome::success_with_note(
                dispatched,
                format!("{} collections failed", report.failed),
            ))
        }
    }

    /// directory_reconcile 动作：逐 Active 对端双向目录同步（推本地 + 拉对端）
    ///
    /// 兑底推送丢失/失败的场景，保证目录最终一致（变更推送由
    /// FederationDirectoryConsumer 消费 organization.changed 事件承担时效性）。
    async fn handle_directory_reconcile(&self) -> Result<ExecOutcome> {
        let report = self.reconciler.reconcile_directories().await?;

        sys_info!(
            "directory_reconcile 完成: peers={} pushed={} pulled_written={}",
            report.peers,
            report.pushed,
            report.pulled_written
        );
        Ok(ExecOutcome::success(
            (report.pushed + report.pulled_written) as u64,
        ))
    }
}

// ==================== 辅助类型 ====================

/// Cron 触发器 payload 外框：`{"action":"<动作>","extra":{...}}`
///
/// ⚠️ `extra` 必须是**具名字段**，不能改回 `#[serde(flatten)]`：flatten 会把 `extra`
/// 这个键名本身也收进 `Value`，得到 `{"extra":{"settle_limit":10}}` 再往下传，
/// 于是 `AgentRestPayload` 解析时 `agent_id` / `settle_limit` 全部静默降级为 `None`
/// —— 表现为「指定单个 Agent 的沉淀退化成全局扫描，且 settle_limit 永远被忽略」，
/// 且**不报错**。存量 payload 形态见 `.ai_orz/ai_orz.db::cron_triggers` 与
/// `docs/wiki/.../定时任务 API.md`（系统默认触发器 seed 见
/// `service/domain/system/mod.rs::ensure_system_cron_triggers`）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct CronTriggerPayload {
    /// 系统维护动作标识；缺省视为空标签（兼容历史缺字段的外框）
    #[serde(default)]
    action: String,
    /// 动作参数；缺省（历史用户只写 `{"action":"x"}`）时为空对象语义
    #[serde(default)]
    extra: Value,
}

/// 动作标签归一：顶层 `action` 列优先，空值/缺失回落 payload 内 action。
/// 存量 6 条系统触发器只有 payload.action，新记录两者都有且以顶层为准。
fn resolve_action<'a>(top_level: Option<&'a str>, payload_action: &'a str) -> &'a str {
    match top_level {
        Some(action) if !action.is_empty() => action,
        _ => payload_action,
    }
}

/// 日程信息附段：Agent 在日程上留下的自由 JSON **原样**随消息回灌。
///
/// 框架对内容没有协议——不解析、不解释、不赋字段含义，读者是 Agent 自己；
/// 消费端不做 parse → 再序列化（那会改动键序、空格与换行）。
/// 前端展示给人看时再格式化即可；这里只跳过缺省的空对象 / null / 空串。
fn schedule_payload_section(payload: &str) -> String {
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
        return String::new();
    }
    format!("\n- 日程信息 / 备注（自由 JSON，Agent 自定义，原样回灌）：\n```json\n{payload}\n```\n")
}

/// 构造 Agent 唤醒正文：至少含日程 ID、用户原始意图、期望动作、完成后如何汇报。
///
/// 抽成纯函数是为了能单测口径——Agent 靠正文判断「该做什么」，这是日程链路
/// 唯一的行为载体（`message_type` 只影响路由/话术/去重，不携带指令语义）。
fn build_schedule_wakeup_content(event: &CronTriggerEvent, action: &str) -> String {
    let intent = if event.description.trim().is_empty() {
        "(未填写意图说明)"
    } else {
        event.description.trim()
    };
    let expected = if action.trim().is_empty() {
        "按日程标题执行"
    } else {
        action.trim()
    };
    // 身份三字段要随唤醒正文一起交给 Agent：它需要知道「谁安排的、算谁的、
    // 自己是谁」，才能判断要不要以委托人口径汇报、以及能不能代表其行事。
    // 只落库不传递，Agent 到点就只剩一句 description，「谁安排的」等于没建。
    format!(
        "【日程触发】{}\n\
         - 日程 ID：{}\n\
         - 安排者：{}\n\
         - 归属用户：{}\n\
         - 负责 Agent：{}\n\
         - 用户原始意图：{}\n\
         - 期望动作：{}\n\
         {}\
         请根据原始意图执行上述动作；完成后通过消息向归属用户汇报结果。",
        event.trigger_name,
        event.trigger_id,
        creator_label(event),
        or_dash(event.owner_user_id.as_deref()),
        or_dash(event.agent_id.as_deref()),
        intent,
        expected,
        schedule_payload_section(&event.payload)
    )
}

/// 安排者可读身份：`用户/xxx`、`Agent/xxx` 或 `系统`
fn creator_label(event: &CronTriggerEvent) -> String {
    use common::enums::CreatorType;
    let kind = event
        .creator_type
        .map(CreatorType::from)
        .unwrap_or(CreatorType::System);
    let name = match kind {
        CreatorType::User => "用户",
        CreatorType::Agent => "Agent",
        CreatorType::System => "系统",
    };
    match event.creator_id.as_deref().filter(|s| !s.is_empty()) {
        Some(id) => format!("{name}/{id}"),
        None => name.to_string(),
    }
}

fn or_dash(value: Option<&str>) -> &str {
    value.filter(|s| !s.is_empty()).unwrap_or("-")
}

/// 构造用户提醒正文：不含唤醒话术，只告知到点要做的事。
fn build_schedule_notify_content(event: &CronTriggerEvent, action: &str) -> String {
    let detail = if event.description.trim().is_empty() {
        action.trim()
    } else {
        event.description.trim()
    };
    let detail = if detail.is_empty() {
        "到点提醒"
    } else {
        detail
    };
    format!(
        "【日程提醒】{}：{}{}",
        event.trigger_name,
        detail,
        schedule_payload_section(&event.payload)
    )
}

impl CronTriggerPayload {
    /// 动作参数（保证拿到的是对象，缺省/`null` 归一为空对象）
    fn action_params(&self) -> Value {
        if self.extra.is_object() {
            self.extra.clone()
        } else {
            Value::Object(serde_json::Map::new())
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AgentRestPayload {
    /// 目标 Agent；缺省 = 系统级全局沉淀（扫描所有存在未沉淀短期记忆的 Agent）
    #[serde(default)]
    agent_id: Option<String>,
    settle_limit: Option<usize>,
}
#[cfg(test)]
#[path = "scheduler_tests.rs"]
mod tests;
