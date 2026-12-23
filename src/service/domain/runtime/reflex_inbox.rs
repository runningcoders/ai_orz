//! Reflex 旁路的增量收件箱：以触发消息为锚点，按游标从 messages 表拉增量指导。
//!
//! ⚠️ 与主链 `inbox` 的分工：
//! - 主链查 `Pending` + 同源（`from_id`/`from_role` 相等）+ 小脑判相关；
//! - 这里排除已完成（`Processed` / `Recalled`），只拉未消费的 `Pending` /
//!   `Processing`（消息经强链路时已被 `on_started` 领走），来源不限、**不做小脑
//!   判定**——会话已由 per-agent 单飞限定，连发消息按时间顺序进同一思考，不会并发
//!   串写产物。
//!
//! ⚠️ 上下文隔离有两道：消费端只把「显式匹配会话绑定」的消息改道 reflex 信号，
//! 未声明上下文或别的 project/task 走常规通路；这里再用会话绑定做一次 DB 侧过滤，
//! 兜住漏网的信号。没有显式上下文的消息不进入专注会话。
//!
//! ⚠️ 游标存在 [`SharedGuidanceStream`] 里（跨轮、跨 worker 接力单调推进），
//! 本结构只持有定位字段，每次 `drain` 读游标 → 查库 → 推进，无内存正文队列。
//!
//! ⚠️ 每轮 `drain` 两路取数：① `GuidanceStream` 队列**整队取空**（内联内部消息 +
//! 落库消息信号，正文在 `inline` 或按 `message_id` 查库补）；② messages 表按游标
//! 拉增量兜底（信号丢了也不丢正文）。两路按 `id` 去重、游标推进到最晚消费项。
//! 只拉表增量会让内联内部消息滞留队列、被 worker 逐条变成独立 LLM run —— 对局停后
//! 大脑还在一条接一条思考的根因。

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

/// 一条增量指导的取数快照（只留正文，不持整条消息）
#[derive(Debug, Clone)]
pub(crate) struct ReflexGuidance {
    pub content: String,
    /// 本轮携带的视觉输入：内联内部消息带当帧画面，落库用户消息带附件图片。
    pub images: Vec<crate::models::cortex_types::ImagePart>,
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
    /// 会话绑定的项目 / 任务（来自触发信号；无上下文的消息不进专注会话）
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

    /// 内联内部消息（大脑介入 / 退出复盘）触发的思考没有首条落库消息，
    /// 但仍需带同一份 stream：每轮 LLM 前把队列里残留的内联项一并 drain 进当前轮。
    pub fn for_internal(
        agent_id: &str,
        project_id: &str,
        task_id: &str,
        stream: &SharedGuidanceStream,
    ) -> Self {
        Self {
            agent_id: agent_id.to_string(),
            expected_project: non_empty(project_id),
            expected_task: non_empty(task_id),
            stream: Arc::clone(stream),
        }
    }

    /// 把首条消息立为游标起点：它已由 `handle_guidance` 直接注入，后续不再重复。
    pub fn seed_cursor(&self, first: &MessagePo) {
        self.stream.advance_cursor(first.created_at, &first.id);
    }

    /// 一次 drain = 队列全取 + messages 表增量兜底，按 `message_id` 去重后合并。
    ///
    /// - 队列项：worker 首条之外的全部残留（内联指令 + 落库消息信号），正文在
    ///   `inline` 或按 `message_id` 查库补齐；一次取走 ⇒ worker 不再逐条起新轮；
    /// - 表增量：游标之后的未消费消息，兜住队列里漏掉 / 信号丢失的指导；
    /// - 两者按 `id` 去重，游标推进到本轮实际消费的最晚一条，杜绝重复注入。
    pub async fn drain(&self, ctx: &RequestContext) -> Result<Vec<ReflexGuidance>> {
        let cursor: GuidanceCursor = self.stream.cursor();
        let mut seen_ids = std::collections::HashSet::new();
        let mut from_queue: Vec<ReflexGuidance> = Vec::new();
        let mut db_ids: Vec<String> = Vec::new();
        let mut cursor_candidates: Vec<(i64, String)> = Vec::new();

        // ⚠️ 整个队列一次取空：内联项正文自带，落库项只有 message_id、按 id 查库补正文。
        // 只取 inline 会让落库消息项留在队列里被 worker 逐条再起一轮；只信队列又会
        // 丢信号丢失的消息——两路并存、按 id 去重才是完备消费。
        for item in self.stream.drain_pending() {
            if !ReflexContext::accepts_values(
                self.expected_project.as_deref(),
                self.expected_task.as_deref(),
                non_empty(&item.project_id).as_deref(),
                non_empty(&item.task_id).as_deref(),
            ) {
                continue;
            }
            if let Some(content) = item.inline {
                if content.trim().is_empty() {
                    continue;
                }
                from_queue.push(ReflexGuidance {
                    content,
                    images: item.images,
                });
                continue;
            }
            if item.message_id.trim().is_empty() {
                continue;
            }
            let Some(msg) = crate::service::dal::message::dal()
                .find_by_id(ctx.clone(), &item.message_id)
                .await
                .ok()
                .flatten()
            else {
                continue;
            };
            // 已消费 / 已撤回的直接丢：直投与补投改道可能对同一条消息产生多个触发项。
            if !matches!(
                msg.po.status,
                MessageStatus::Pending | MessageStatus::Processing
            ) {
                continue;
            }
            let content = msg.content().to_string();
            if content.trim().is_empty() {
                continue;
            }
            let id = msg.po.id.clone();
            // 同一消息可能因直投 + 补投产生多个队列项；按 id 去重，避免正文注入两次。
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            db_ids.push(id.clone());
            cursor_candidates.push((msg.po.created_at, id.clone()));
            let images = load_message_images(ctx, &msg, item.images).await;
            from_queue.push(ReflexGuidance { content, images });
        }

        // messages 表增量兜底：队列里的信号丢了也能靠游标把滞留消息带上。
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

        let mut batch: Vec<ReflexGuidance> = Vec::new();
        for m in rows {
            if !is_after(&cursor, &m.po)
                || !ReflexContext::accepts_values(
                    self.expected_project.as_deref(),
                    self.expected_task.as_deref(),
                    m.po.project_id.as_deref(),
                    m.po.task_id.as_deref(),
                )
                || m.content().trim().is_empty()
                // 队列里已按 message_id 取过的不再注入（同一消息可能既有队列信号又在表增量窗口里）。
                || seen_ids.contains(&m.po.id)
            {
                continue;
            }
            let id = m.po.id.clone();
            seen_ids.insert(id.clone());
            let content = m.content().to_string();
            db_ids.push(id.clone());
            let images = load_message_images(ctx, &m, Vec::new()).await;
            batch.push(ReflexGuidance { content, images });
        }

        // 游标推进到本轮**实际消费**的最晚位置：DB 增量窗口 + 队列落库项取较大者，
        // 避免下一轮再把队列里已消费的落库消息当增量重复注入。
        let mut cursor_point = last_examined;
        for (created_at, id) in cursor_candidates {
            let later = cursor_point
                .as_ref()
                .is_none_or(|(at, last)| created_at > *at || (created_at == *at && id > *last));
            if later {
                cursor_point = Some((created_at, id));
            }
        }
        if let Some((created_at, id)) = cursor_point {
            self.stream.advance_cursor(created_at, &id);
        }

        // 队列项先注入（更及时），表增量项随后；两者已按 id 去重。
        let mut all = from_queue;
        all.append(&mut batch);

        // 拉进本轮 = 真正消费，此时才把落库消息翻成 Processed（投递 / 改道时不翻，
        // 信号丢了还能靠下一轮游标兜底）。inline 项无 DB 状态。失败只告警：收件箱是
        // 增强项，不能中断思考。
        for id in &db_ids {
            if let Err(e) = crate::service::dal::message::dal()
                .update_status(ctx.clone(), id, common::enums::MessageStatus::Processed)
                .await
            {
                crate::sys_warn!(
                    ctx,
                    "reflex_inbox_mark_processed_failed",
                    message_id = %id,
                    err = %e,
                    "收件箱消息状态回写失败"
                );
            }
        }
        Ok(all)
    }
}

/// 增量消息若来自用户，补齐附件图片：思考期间新发的截图也要作为视觉输入注入，
/// 不能只剩文字。与触发消息共用同一套附件解析和单条数量上限。
async fn load_message_images(
    ctx: &RequestContext,
    msg: &Message,
    mut images: Vec<crate::models::cortex_types::ImagePart>,
) -> Vec<crate::models::cortex_types::ImagePart> {
    if msg.from_role() != MessageRole::User
        || images.len() >= super::awakening::MAX_IMAGES_PER_MESSAGE
    {
        return images;
    }
    let (attached, _) =
        super::awakening::resolve_injected_images(ctx, &msg.attachment_ref_ids()).await;
    for image in attached {
        if images.len() >= super::awakening::MAX_IMAGES_PER_MESSAGE {
            break;
        }
        if !images
            .iter()
            .any(|existing| existing.data_base64 == image.data_base64)
        {
            images.push(image);
        }
    }
    images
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
