//! 语音提交点：`OrganismAction::VoiceTurn` 的效应器与提交器
//!
//! 「一次发言 = 一条消息」的落库处（方案 §3.3）：
//!
//! | 事件 | 记录动作 |
//! |---|---|
//! | 段 1 到 | 不写库（进 turn 缓冲） |
//! | 段 2 到，大脑还没开始回应 | 拼进 turn 缓冲（不新开 turn） |
//! | 段 2 到，大脑正在想或在说 | 拼进 turn 缓冲 + cancel 当前 Think（取消重来） |
//! | 大脑 Final | 写 **user（turn 全文）+ assistant** 两条，**直接 `Processed`** |
//!
//! # 为什么不走 `MessageDal::save_message`
//!
//! `save_message` 写库之后会 `try_deliver_to_reflex`（5 门命中即直投反射快通道）与
//! `publish_message_created`（AOP 事件 → 消费层）。语音通话的这两条消息「**只有记录、
//! 没有待办**」：它们不该再唤醒任何消费者（通话期 Agent 在 Reflex 模式，那条直投没有
//! 终态守卫，会把已 `Processed` 的消息又塞进 reflex guidance）。所以这里直接
//! `MessageDao::insert` 写穿，**不发布事件、不经反射判据、不建向量索引**。
//!
//! # 不经过 `Reply`
//!
//! `OrganismAction::Reply` → `RuntimeReplySender` 会落一条 `Pending` 消息并再触发消费，
//! 违反「直接 Processed、不进 Pending 队列、不做 recovery 重投」。`VoiceTurn` 是独立
//! 动作，`ThinkContext::open` 与 `Reply { to: Arc<Message> }` 的 Message 锚零改动。

use crate::models::message::MessagePo;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::soma::{Effector, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismAction;
use async_trait::async_trait;
use common::enums::{MessageRole, MessageStatus, MessageType};
use common::error::Result;
use std::sync::Arc;

/// 一次语音提交的落库结果（观测 / 断言用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceTurnRecord {
    /// 通话锚
    pub voice_id: String,
    /// user 消息（turn 全文）ID
    pub user_message_id: String,
    /// assistant 消息（答复）ID
    pub assistant_message_id: Option<String>,
    /// 落库的 turn 全文
    pub transcript: String,
    /// 落库的答复正文（已做产出引用回填）
    pub reply: String,
}

/// 语音提交器端口（测试可注入替身）
#[async_trait]
pub trait VoiceTurnCommitter: Send + Sync + 'static {
    /// 写一次发言的两条消息（user 全文 + assistant），两条直接 `Processed`
    async fn commit(
        &self,
        run: &SomaRun,
        action: &OrganismAction,
    ) -> Result<Option<VoiceTurnRecord>>;
}

/// 真实提交器：直接 `MessageDao::insert` 写两条 `Processed` 消息
#[derive(Default)]
pub struct RuntimeVoiceTurnCommitter;

impl RuntimeVoiceTurnCommitter {
    /// 新建提交器
    pub fn new() -> Self {
        Self
    }
}

/// 一条语音提交消息的字段（`voice_message` 的入参收敛，避免 10 参数函数）
struct VoiceMessageSpec<'a> {
    from_id: &'a str,
    to_id: &'a str,
    from_role: MessageRole,
    to_role: MessageRole,
    content: String,
    reply_to_id: Option<String>,
    root_id: Option<String>,
}

/// 构造一条语音提交消息（`status = Processed` 直写）
fn voice_message(ctx: &RequestContext, spec: VoiceMessageSpec<'_>) -> MessagePo {
    let mut po = MessagePo::new(
        common::new_id!(Message),
        ctx.project_id().cloned(),
        ctx.task_id().cloned(),
        spec.from_id.to_string(),
        spec.to_id.to_string(),
        spec.from_role,
        spec.to_role,
        MessageType::Text,
        spec.content,
        None,
        Default::default(),
        spec.reply_to_id,
        spec.root_id,
        ctx.organization_id().cloned(),
        "voice".to_string(),
    );
    // 语音通话的消息「只有记录，没有待办」：直接终态，不进 Pending 队列、不做 recovery 重投
    po.status = MessageStatus::Processed;
    po.root_user_id = ctx.user_id().cloned().unwrap_or_default();
    po
}

#[async_trait]
impl VoiceTurnCommitter for RuntimeVoiceTurnCommitter {
    async fn commit(
        &self,
        run: &SomaRun,
        action: &OrganismAction,
    ) -> Result<Option<VoiceTurnRecord>> {
        let OrganismAction::VoiceTurn {
            voice_id,
            seq,
            transcript,
            reply,
            produced,
        } = action
        else {
            return Ok(None);
        };
        let ctx = &run.ctx;
        let agent_id = run.agent_id.as_str();
        let Some(user_id) = ctx.user_id().cloned() else {
            // 与 asr 的「没有发送人就不落库」同口径：说话人身份不能编
            crate::log_warn!(
                ctx,
                "voice_turn_commit_no_sender",
                agent_id = %agent_id,
                voice_id = %voice_id,
                "语音提交跳过：Run 上下文没有 user_id，无法确定说话人"
            );
            return Ok(None);
        };
        if transcript.trim().is_empty() {
            crate::log_warn!(
                ctx,
                "voice_turn_commit_empty_transcript",
                agent_id = %agent_id,
                voice_id = %voice_id,
                seq = *seq,
                "语音提交跳过：turn 全文为空"
            );
            return Ok(None);
        }

        // 工具产出的引用回填：final 正文漏写 `attachment:` / `artifact:` 时补到末尾
        let reply_text =
            crate::service::domain::message::resource_refs::append_missing_resource_refs(
                reply, produced,
            );

        let dao = crate::service::dao::message::dao();

        // ① user：turn 全文（一条消息就是「一次发言」）
        let user_po = voice_message(
            ctx,
            VoiceMessageSpec {
                from_id: &user_id,
                to_id: agent_id,
                from_role: MessageRole::User,
                to_role: MessageRole::Agent,
                content: transcript.clone(),
                reply_to_id: None,
                root_id: None,
            },
        );
        let user_id_msg = user_po.id.clone();
        // 新链首条：root_id = 自身 id（与既有「新消息链的首条消息 root_id = 自身 id」同口径）
        let mut user_po = user_po;
        user_po.root_id = Some(user_id_msg.clone());
        dao.insert(ctx.clone(), &user_po).await?;

        // ② assistant：答复（reply_to 指向 user 那条，同链）
        let mut assistant_id = None;
        if !reply_text.trim().is_empty() {
            let assistant_po = voice_message(
                ctx,
                VoiceMessageSpec {
                    from_id: agent_id,
                    to_id: &user_id,
                    from_role: MessageRole::Agent,
                    to_role: MessageRole::User,
                    content: reply_text.clone(),
                    reply_to_id: Some(user_id_msg.clone()),
                    root_id: Some(user_id_msg.clone()),
                },
            );
            assistant_id = Some(assistant_po.id.clone());
            dao.insert(ctx.clone(), &assistant_po).await?;
        }

        crate::log_info!(
            ctx,
            "voice_turn_committed",
            agent_id = %agent_id,
            voice_id = %voice_id,
            seq = *seq,
            user_message_id = %user_id_msg,
            assistant_message_id = ?assistant_id,
            transcript_chars = transcript.chars().count(),
            reply_chars = reply_text.chars().count(),
            "语音发言已提交（user + assistant 两条，直接 Processed）"
        );
        Ok(Some(VoiceTurnRecord {
            voice_id: voice_id.clone(),
            user_message_id: user_id_msg,
            assistant_message_id: assistant_id,
            transcript: transcript.clone(),
            reply: reply_text,
        }))
    }
}

/// 语音提交效应器：只吃 `OrganismAction::VoiceTurn`
pub struct VoiceTurnEffector {
    committer: Arc<dyn VoiceTurnCommitter>,
}

impl VoiceTurnEffector {
    /// 绑定提交器
    pub fn new(committer: Arc<dyn VoiceTurnCommitter>) -> Self {
        Self { committer }
    }
}

#[async_trait]
impl Effector<OrganismAction> for VoiceTurnEffector {
    fn name(&self) -> &str {
        "voice-turn-effector"
    }

    fn supports(&self, action: &OrganismAction) -> bool {
        matches!(action, OrganismAction::VoiceTurn { .. })
    }

    async fn execute(&self, run: &SomaRun, action: OrganismAction) -> Result<()> {
        let Some(record) = self.committer.commit(run, &action).await? else {
            return Ok(());
        };
        if record.assistant_message_id.is_none() {
            crate::log_warn!(
                &run.ctx,
                "voice_turn_commit_no_reply",
                agent_id = %run.agent_id,
                voice_id = %record.voice_id,
                "语音提交：答复正文为空，只落了 user 一条"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "commit_tests.rs"]
mod tests;
