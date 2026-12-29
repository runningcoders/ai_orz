//! 启动恢复：把上一世遗留的 `Pending` 消息重新投回 `message.created` 链路
//!
//! 进程重启后 AOP 内存队列为空，而 `MessageDalImpl::recover` 只把上一世
//! `Processing` 孤儿重置回 `Pending`（不重发事件）；未发出的普通消息也停在
//! `Pending`。没有本恢复时，这些消息在库里「躺着」，不会触发任何消费者唤醒。
//!
//! 恢复**不直接**把消息喂给 Soma 传感器：那样会绕过消费侧的上下文补齐、唤醒
//! 门闩、反射改道与状态提交。这里统一走 [`MessageDal::republish_created`] 重投
//! 事件，由 `agent.awakening` 消费者按正常链路完成唤醒。
//!
//! 判据：
//! - 只扫 `to_role = Agent` 且 `status = Pending` 的消息（用户/系统收件链路各自
//!   有独立入口，不归本扫描管）；
//! - 只扫创建时间早于「现在 - 宽限期」的消息：跳过刚落库、事件马上要发出的
//!   新消息，避免与 `save_message` 的 publish 竞态造成重复投递；
//! - 队列里已有事件的消息由 `republish_created` 判为 `AlreadyQueued` 跳过。

use crate::models::message::Message;
use crate::pkg::RequestContext;
use crate::service::dal::message::RepublishOutcome;
use async_trait::async_trait;
use common::error::Result;

/// 单次启动恢复的扫描上限（防御值；正常远达不到，触顶时记录告警）
const SCAN_LIMIT: usize = 200;

/// 创建时间宽限期：跳过刚创建的消息，避免与「落库后立即 publish」竞态
const STARTUP_GRACE_MS: i64 = 1_000;

/// 一次启动恢复的统计结果
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// 扫描到的待处理消息数
    pub scanned: usize,
    /// 成功重投事件的消息数
    pub redelivered: usize,
    /// 队列里已有事件、无需重投的消息数
    pub already_queued: usize,
    /// 状态已变化（不再 Pending）而跳过的消息数
    pub skipped: usize,
    /// 重投失败的消息数
    pub failed: usize,
}

/// 启动恢复用的窄数据源（单测可注入替身，不依赖全局单例）
#[async_trait]
trait PendingMessageSource: Send + Sync {
    /// 列出接收方为 Agent、滞留 `Pending` 且早于 `cutoff` 的消息
    async fn list_pending(
        &self,
        ctx: RequestContext,
        cutoff: i64,
        limit: usize,
    ) -> Result<Vec<Message>>;

    /// 重投单条消息的 `message.created` 事件
    async fn republish(&self, ctx: RequestContext, message_id: &str) -> Result<RepublishOutcome>;
}

/// 生产数据源：消息管理域（查询）+ 消息 DAL（重投）
struct RuntimePendingMessageSource;

#[async_trait]
impl PendingMessageSource for RuntimePendingMessageSource {
    async fn list_pending(
        &self,
        ctx: RequestContext,
        cutoff: i64,
        limit: usize,
    ) -> Result<Vec<Message>> {
        use crate::service::dao::message::MessageQuery;
        use crate::service::domain::message::domain as message_domain;
        use common::enums::{MessageRole, MessageStatus};

        message_domain()
            .management()
            .query(
                ctx,
                MessageQuery {
                    to_role: Some(MessageRole::Agent),
                    status_in: Some(vec![MessageStatus::Pending]),
                    created_before: Some(cutoff),
                    order_by: Some("created_at ASC".to_string()),
                    limit: Some(limit),
                    ..Default::default()
                },
            )
            .await
    }

    async fn republish(&self, ctx: RequestContext, message_id: &str) -> Result<RepublishOutcome> {
        crate::service::dal::message::dal()
            .republish_created(ctx, message_id)
            .await
    }
}

/// 在应用启动后扫描并重投所有滞留的待处理 Agent 消息
///
/// 调用时机：`aop::init_all()` 之后（`Producer::recover` 已把上一世 `Processing`
/// 孤儿重置回 `Pending`，队列 worker 也已就绪）。
pub async fn recover_pending_agent_messages() -> Result<RecoveryReport> {
    let ctx = RequestContext::new_system();
    let cutoff = common::constants::utils::current_timestamp_ms() - STARTUP_GRACE_MS;
    let source = RuntimePendingMessageSource;
    let report = recover_from(&source, &ctx, cutoff, SCAN_LIMIT).await?;
    sys_info!(
        "启动恢复：扫描 {} 条待处理 Agent 消息，重投 {} 条，队列在途跳过 {} 条，状态已变跳过 {} 条，失败 {} 条",
        report.scanned,
        report.redelivered,
        report.already_queued,
        report.skipped,
        report.failed
    );
    Ok(report)
}

/// 恢复核心逻辑（与全局单例解耦，供单测直测）
async fn recover_from(
    source: &dyn PendingMessageSource,
    ctx: &RequestContext,
    cutoff: i64,
    limit: usize,
) -> Result<RecoveryReport> {
    let pending = source.list_pending(ctx.clone(), cutoff, limit).await?;
    let mut report = RecoveryReport {
        scanned: pending.len(),
        ..Default::default()
    };
    if pending.len() >= limit {
        sys_warn!(
            "启动恢复：待处理消息达到单轮上限 {}，其余消息请在下一次启动后恢复",
            limit
        );
    }
    for message in pending {
        match source.republish(ctx.clone(), &message.po.id).await {
            Ok(RepublishOutcome::Redelivered) => report.redelivered += 1,
            Ok(RepublishOutcome::AlreadyQueued) => report.already_queued += 1,
            Ok(RepublishOutcome::NotPending) => report.skipped += 1,
            Err(e) => {
                report.failed += 1;
                log_warn!(
                    ctx,
                    "message_recovery",
                    message_id = %message.po.id,
                    agent_id = %message.po.to_id,
                    error = %e,
                    "启动恢复重投待处理消息失败"
                );
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
#[path = "message_recovery_tests.rs"]
mod tests;
