//! Handler: `POST /api/v1/voice/listen` —— 耳朵（听音频附件/产物 → 文本）
//!
//! # 器官即工具
//!
//! 耳朵不是消息入站时的自动前置转写，而是 Agent 天生自带的工具（`neural`）：
//! - Agent 在消息里看到音频附件引用 → 自己决定调用 `listen_audio(attachment_id=...)`；
//! - 前端 / 外部调用方也可直接 POST 本路由（如收到一段音频想立刻转文字）。
//!
//! 听取对象支持两种形态（二选一）：
//! - `attachment_id`：附件（`finance::attachment_manage`，校验归属与 `FileType::Audio`）；
//! - `artifact_id`：产物（`project::artifact_manage`，校验项目访问与 `FileType::Audio`）。
//!
//! 转写成功后把文本写入目标的 `description`（附件来源 `asr`；产物写入 `description`），
//! 写入失败只降级（`description_updated=false`），不影响把文本返回给调用方。

use crate::models::artifact::transcript_from_description;
use crate::models::attachment::{AttachmentDescriptionUpdate, AttachmentGetOptions};
use crate::pkg::RequestContext;
use crate::service::domain::finance::domain as finance_domain;
use crate::service::domain::project::domain as project_domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{ListenAudioRequest, ListenAudioResponse};
use common::enums::FileType;
use common::error::{Result, bail_err, err};

/// 听音频：用耳朵把音频附件或音频产物转写成文本，并回写目标 description
///
/// `neural` 必需：耳朵是 Agent 天生自带的感官能力，每个 Agent 都要可达；否则模型
/// 看到音频附件引用时无从听取，只能瞎猜内容。
#[register_handler_tool(
    id = "listen_audio",
    name = "Listen Audio",
    description = "Hear an audio attachment or audio artifact with your ear (ASR) and return its transcript. Provide exactly one of attachment_id (from an attachment:<id> reference) or artifact_id (from an artifact:<id> reference); the target must be an audio file. If the target already has a transcript saved in its description, the saved text is returned immediately WITHOUT re-running ASR — you do not need to call this again just to read it (the resource line in the prompt already shows the full transcript). Set force=true ONLY when the transcript is inaccurate or you intentionally want to re-hear / switch models. On a fresh listen the transcript is saved into the target's description (attachment description_source='asr') so later reads see it. Use this whenever a message or task references an audio file whose content you need; do not guess what it says. Omit agent_id to use your own ear.",
    params = "common::api::ListenAudioRequest",
    neural,
    tags = "voice"
)]
#[generate_http_handler]
pub async fn listen_audio(
    ctx: RequestContext,
    params: ListenAudioRequest,
) -> Result<ListenAudioResponse> {
    let target = ListenTarget::parse(&params)?;
    let agent_id = super::organ_agent_id(
        params.agent_id.as_deref(),
        ctx.agent_id().map(String::as_str),
    );
    let force = params.force.unwrap_or(false);
    match target {
        ListenTarget::Attachment(id) => listen_attachment(&ctx, agent_id, &id, force).await,
        ListenTarget::Artifact(id) => listen_artifact(&ctx, agent_id, &id, force).await,
    }
}

/// 听取目标：附件或产物（二选一）
#[derive(Debug, Clone, PartialEq, Eq)]
enum ListenTarget {
    Attachment(String),
    Artifact(String),
}

impl ListenTarget {
    fn parse(params: &ListenAudioRequest) -> Result<Self> {
        let attachment_id = params
            .attachment_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let artifact_id = params
            .artifact_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        match (attachment_id, artifact_id) {
            (Some(id), None) => Ok(Self::Attachment(id.to_string())),
            (None, Some(id)) => Ok(Self::Artifact(id.to_string())),
            (None, None) => bail_err!(
                InvalidRequest,
                "必须提供 attachment_id 或 artifact_id（二选一）"
            ),
            (Some(_), Some(_)) => {
                bail_err!(InvalidRequest, "attachment_id 与 artifact_id 只能二选一")
            }
        }
    }
}

/// 附件形态：读字节 → 耳朵转写 → 回写附件 description
async fn listen_attachment(
    ctx: &RequestContext,
    agent_id: &str,
    id: &str,
    force: bool,
) -> Result<ListenAudioResponse> {
    let Some(attachment) = finance_domain()
        .attachment_manage()
        .get_attachment(
            ctx.clone(),
            id,
            AttachmentGetOptions {
                include_file_content: true,
            },
        )
        .await?
    else {
        bail_err!(NotFound, "Attachment {} not found", id);
    };
    if attachment.po.file_type != FileType::Audio {
        bail_err!(
            InvalidRequest,
            "Attachment {} 不是音频文件（file_type={:?}），无法用耳朵听取",
            id,
            attachment.po.file_type
        );
    }
    // 已有转写且未强制重听 → 直接复用转写段，跳过 ASR。
    // 意图阶段与正式唤醒阶段会对同一段音频各调一次耳朵：缓存复用让第二次不再
    // 产生真实的模型调用；`force=true` 才重新听（换模型 / 转写不准时）。
    // 取 `voice_transcript()` 而非整段 description——后者可能含人工说明。
    if !force && let Some(cached) = attachment.po.voice_transcript() {
        return Ok(cached_listen_response(cached));
    }
    let bytes = attachment
        .read_results
        .first()
        .map(|r| r.bytes.as_slice())
        .unwrap_or(&[]);
    if bytes.is_empty() {
        bail_err!(InvalidRequest, "Attachment {} 内容为空，无法转写", id);
    }
    let transcript =
        crate::service::domain::senses::transcribe_for(ctx.clone(), agent_id, bytes).await?;
    let text = transcript.text.trim().to_string();
    let description_updated = persist_attachment_transcript(ctx, &attachment, &text).await;
    if description_updated {
        // 写入即上屏：转写已落进附件 description，推一条轻量更新给归属用户，
        // 前端语音气泡据此重拉附件详情并立即显示图注（无需等轮询 / 重挂载）。
        push_description_update(ctx, id).await;
    }
    Ok(ListenAudioResponse {
        text,
        sentences: transcript.sentences,
        description_updated,
    })
}

/// 推送「附件描述已更新」的 SSE 事件（best-effort，失败不影响工具返回）
async fn push_description_update(ctx: &RequestContext, attachment_id: &str) {
    let user_id = ctx.uid().to_string();
    if user_id.is_empty() {
        return;
    }
    let event = common::api::MessageUpdateEvent::attachment_description(attachment_id);
    let _ = crate::service::domain::message::domain()
        .delivery()
        .push_message_update(ctx.clone(), &user_id, event)
        .await;
}

/// 转写回写附件 description（失败只 warn 降级，不阻断把文本返回给调用方）
///
/// 只替换 `[语音转写]` 段：人工说明与用途/模型/来源消息一并保留，`force=true`
/// 重听也不会冲掉先前 `save_attachment_description` 写下的内容。
async fn persist_attachment_transcript(
    ctx: &RequestContext,
    attachment: &crate::models::attachment::Attachment,
    text: &str,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let po = &attachment.po;
    let mut update = AttachmentDescriptionUpdate::from_voice_transcript_merged(
        &po.description,
        &po.description_source,
        text,
    );
    update.usage = po.description_usage.clone();
    update.model = po.description_model.clone();
    update.message_id = po.description_message_id.clone();
    let id = &po.id;
    match finance_domain()
        .attachment_manage()
        .describe_attachment(ctx.clone(), id, update)
        .await
    {
        Ok(_) => true,
        Err(e) => {
            log_warn!(
                ctx,
                "voice_listen_audio",
                "回写附件 description 失败（转写仍返回）：attachment_id={} err={}",
                id,
                e
            );
            false
        }
    }
}

/// 产物形态：按来源定位文件 → 耳朵转写 → 回写产物 description
async fn listen_artifact(
    ctx: &RequestContext,
    agent_id: &str,
    id: &str,
    force: bool,
) -> Result<ListenAudioResponse> {
    let Some(artifact) = project_domain()
        .artifact_manage()
        .get(ctx.clone(), id)
        .await?
    else {
        bail_err!(NotFound, "Artifact {} not found", id);
    };
    if artifact.po.file_type != FileType::Audio {
        bail_err!(
            InvalidRequest,
            "Artifact {} 不是音频产物（file_type={:?}），无法用耳朵听取",
            id,
            artifact.po.file_type
        );
    }
    // 产物已有转写段且未强制重听 → 直接复用，跳过 ASR。
    if !force && let Some(cached) = transcript_from_description(&artifact.po.description) {
        return Ok(cached_listen_response(cached));
    }
    let abs_path = artifact.resolve_file_abs_path(&crate::config::get().base_data_path())?;
    let bytes = tokio::fs::read(&abs_path)
        .await
        .map_err(|e| err!(InvalidRequest, "读取音频产物文件失败: {} ({})", id, e))?;
    if bytes.is_empty() {
        bail_err!(InvalidRequest, "Artifact {} 内容为空，无法转写", id);
    }
    let transcript =
        crate::service::domain::senses::transcribe_for(ctx.clone(), agent_id, &bytes).await?;
    let text = transcript.text.trim().to_string();
    let description_updated = persist_artifact_transcript(ctx, &artifact, &text).await;
    Ok(ListenAudioResponse {
        text,
        sentences: transcript.sentences,
        description_updated,
    })
}

/// 转写并入产物 description（失败只 warn 降级，不阻断把文本返回给调用方）
///
/// 产物 `description` 常已有人工说明，不能整段覆盖：已有内容时以 `[语音转写]` 段落
/// 追加；重复听取同一段音频则不再写入（返回 `None` = 已记录）。
async fn persist_artifact_transcript(
    ctx: &RequestContext,
    artifact: &crate::models::artifact::Artifact,
    text: &str,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let Some(description) =
        crate::models::artifact::merge_artifact_transcript(&artifact.po.description, text)
    else {
        return true;
    };
    let id = &artifact.po.id;
    match project_domain()
        .artifact_manage()
        .update_artifact(ctx.clone(), id, None, None, Some(description), None, None)
        .await
    {
        Ok(_) => true,
        Err(e) => {
            log_warn!(
                ctx,
                "voice_listen_audio",
                "回写产物 description 失败（转写仍返回）：artifact_id={} err={}",
                id,
                e
            );
            false
        }
    }
}

/// 命中缓存时的响应：整段转写作为唯一一句返回，`description_updated=false`
/// （文本早已落库，无需再写、也无需再推 SSE 上屏）。
fn cached_listen_response(cached: &str) -> ListenAudioResponse {
    ListenAudioResponse {
        text: cached.to_string(),
        sentences: vec![cached.to_string()],
        description_updated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(att: Option<&str>, art: Option<&str>) -> ListenAudioRequest {
        ListenAudioRequest {
            attachment_id: att.map(str::to_string),
            artifact_id: art.map(str::to_string),
            agent_id: None,
            force: None,
        }
    }

    #[test]
    fn listen_target_requires_exactly_one_id() {
        assert_eq!(
            ListenTarget::parse(&req(Some(" att_1 "), None)).unwrap(),
            ListenTarget::Attachment("att_1".to_string())
        );
        assert_eq!(
            ListenTarget::parse(&req(None, Some("art_1"))).unwrap(),
            ListenTarget::Artifact("art_1".to_string())
        );
        assert!(ListenTarget::parse(&req(None, None)).is_err());
        assert!(ListenTarget::parse(&req(Some("  "), Some(""))).is_err());
        assert!(ListenTarget::parse(&req(Some("att_1"), Some("art_1"))).is_err());
    }

    /// 缓存命中：整段转写作为唯一句返回，标记未回写（无需再推 SSE）。
    #[test]
    fn cached_listen_response_returns_full_text_without_write() {
        let full = "你好，这是完整的转写文本。".repeat(10);
        let resp = cached_listen_response(&full);
        assert_eq!(resp.text, full);
        assert_eq!(resp.sentences, vec![full]);
        assert!(!resp.description_updated);
    }
}
