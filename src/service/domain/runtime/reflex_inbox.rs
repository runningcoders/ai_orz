//! Reflex 旁路的增量收件箱：以触发消息为锚点，按游标从 messages 表拉增量指导。
//!
//! ⚠️ 与主链 `inbox` 的分工：
//! - 主链查 `Pending` + 同源（`from_id`/`from_role` 相等）+ 小脑判相关；
//! - 这里排除已完成（`Processed` / `Recalled`），只拉未消费的 `Pending` /
//!   `Processing`（消息经强链路时已被 `on_started` 领走），来源不限、**不做小脑
//!   判定**——会话已由 per-agent 单飞限定，连发消息按时间顺序进同一思考，不会并发
//!   串写产物。
//!
//! ⚠️ 上下文隔离有两道：消费端先把「显式声明了别的 project/task」的消息暂缓，
//! 不投 reflex 信号；这里再用会话绑定做一次 DB 侧过滤，兜住漏网的信号。
//! 未声明上下文（NULL）的消息属于本会话，由绑定兜底。
//!
//! ⚠️ 游标存在 [`SharedGuidanceStream`] 里（跨轮、跨 worker 接力单调推进），
//! 本结构只持有定位字段，每次 `drain` 读游标 → 查库 → 推进，无内存正文队列。

use std::sync::Arc;

use crate::models::message::{Message, MessagePo};
use crate::pkg::RequestContext;
use crate::pkg::reflex::context::ReflexContext;
use crate::pkg::reflex::stream::{GuidanceCursor, SharedGuidanceStream};
use crate::service::dao::message::MessageQuery;
use common::enums::{MessageRole, MessageStatus};
use common::error::Result;

/// 单次增量查库上限（防止一次拉太多撑爆旁路上下文）
const REFLEX_DRAIN_LIMIT: usize = 32;

/// 一条增量指导的取数快照（只留正文与游标定位，不持整条消息）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReflexGuidance {
    pub id: String,
    pub created_at: i64,
    pub content: String,
}

impl ReflexGuidance {
    /// 渲染成对话尾插的用户消息（带序号，口径与主链 `InjectedMessage` 一致）
    pub fn numbered_text(&self, index: usize) -> String {
        format!("（补充输入 #{}）\n{}", index + 1, self.content)
    }
}

/// Reflex 增量收件箱（domain 值对象，由思考循环持有）
#[derive(Debug, Clone)]
pub(crate) struct ReflexInbox {
    /// 接收方 Agent（`to_id`）——reflex 会话按它唯一标识
    agent_id: String,
    /// 会话绑定的项目 / 任务（来自触发信号，游离消息已由它兜底）
    expected_project: Option<String>,
    expected_task: Option<String>,
    /// 跨轮游标（复用 host 的 per-agent 锚点）
    stream: SharedGuidanceStream,
}

impl ReflexInbox {
    /// 用首条消息定位接收方，用信号里的会话绑定定位上下文。
    pub fn new(
        first: &MessagePo,
        project_id: &str,
        task_id: &str,
        stream: &SharedGuidanceStream,
    ) -> Self {
        Self {
            agent_id: first.to_id.clone(),
            expected_project: non_empty(project_id),
            expected_task: non_empty(task_id),
            stream: Arc::clone(stream),
        }
    }

    /// 把首条消息立为游标起点：它已由 `handle_guidance` 直接注入，后续不再重复。
    pub fn seed_cursor(&self, first: &MessagePo) {
        self.stream.advance_cursor(first.created_at, &first.id);
    }

    /// 读游标 → 查库拉增量 → 推进游标，返回本轮可尾插的指导。
    ///
    /// status 只排除已完成（`Processed` / `Recalled`），未消费的都能拉；
    /// 来源不限、同毫秒用 id 做 tie-break。
    pub async fn drain(&self, ctx: &RequestContext) -> Result<Vec<ReflexGuidance>> {
        let cursor: GuidanceCursor = self.stream.cursor();
        let query = MessageQuery {
            to_id: Some(self.agent_id.clone()),
            to_role: Some(MessageRole::Agent),
            organization_id: None,
            // 只过滤已完成：Pending（直投）与 Processing（经强链路领走）都要拉到，
            // 否则经消费者的反射消息会永远进不了旁路。
            status_in: Some(vec![MessageStatus::Pending, MessageStatus::Processing]),
            created_after: Some(cursor.0.saturating_sub(1)),
            order_by: Some("created_at ASC, id ASC".to_string()),
            limit: Some(REFLEX_DRAIN_LIMIT),
            ..Default::default()
        };
        let rows = crate::service::dal::message::dal()
            .query(ctx.clone(), query)
            .await?;

        // ⚠️ 游标必须推进到「本轮实际查到的最末一条」，而不是「过滤后最后一条」。
        // 否则显式声明了别的 project/task 的消息（会被下面的隔离判据过滤）若一直是
        // 最新若干条，游标就永远推不过去；一旦堆积超过单次上限，之后同会话的新消息
        // 会被这批陈旧行永久挡在窗口外（饥饿）。
        let last_examined = rows
            .last()
            .map(|m: &Message| (m.po.created_at, m.po.id.clone()));

        let batch: Vec<ReflexGuidance> = rows
            .into_iter()
            .filter(|m: &Message| is_after(&cursor, &m.po))
            .filter(|m: &Message| {
                ReflexContext::accepts_values(
                    self.expected_project.as_deref(),
                    self.expected_task.as_deref(),
                    m.po.project_id.as_deref(),
                    m.po.task_id.as_deref(),
                )
            })
            .filter(|m: &Message| !m.content().trim().is_empty())
            .map(|m: Message| {
                let content = m.content().to_string();
                ReflexGuidance {
                    id: m.po.id,
                    created_at: m.po.created_at,
                    content,
                }
            })
            .collect();

        if let Some((created_at, id)) = last_examined {
            self.stream.advance_cursor(created_at, &id);
        }

        // 拉进本轮 = 真正消费，此时才把消息翻成 Processed（投递 / 改道时不翻，
        // 信号丢了还能靠下一轮游标兜底）。失败只告警：收件箱是增强项，不能中断思考。
        for item in &batch {
            if let Err(e) = crate::service::dal::message::dal()
                .update_status(
                    ctx.clone(),
                    &item.id,
                    common::enums::MessageStatus::Processed,
                )
                .await
            {
                crate::sys_warn!(
                    ctx,
                    "reflex_inbox_mark_processed_failed",
                    message_id = %item.id,
                    err = %e,
                    "收件箱消息状态回写失败"
                );
            }
        }
        Ok(batch)
    }
}

fn non_empty(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_string())
}

/// 游标严格之后的消息（同毫秒用 id tie-break）
fn is_after(cursor: &GuidanceCursor, po: &MessagePo) -> bool {
    po.created_at > cursor.0 || (po.created_at == cursor.0 && po.id > cursor.1)
}

#[cfg(test)]
#[path = "reflex_inbox_tests.rs"]
mod tests;
