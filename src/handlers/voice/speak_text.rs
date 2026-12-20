//! Handler: `POST /api/v1/voice/speak` —— 嘴巴（文本 → 合成音频附件）
//!
//! # 器官即工具
//!
//! 嘴巴与耳朵对称：不是内部隐藏管道，而是 Agent 天生自带的工具（`neural`）：
//! - Agent 想把一段文字「说出来」→ 调 `speak_text(text=...)`，拿回音频附件 ID 与
//!   Markdown 引用，再写进消息/产物；
//! - 前端 / 外部调用方也可直接 POST 本路由（如测试某段文字读出来什么效果）。
//!
//! 输出固定为 TTS 下行格式 mp3（`pkg::adapter::audio::{TTS_AUDIO_FORMAT, TTS_AUDIO_MIME}`），
//! 落为普通音频附件（`purpose=message`）；朗读文本写入附件 `description`（来源 `tts`），
//! 与耳朵转写同字段。

use crate::models::attachment::{AttachmentDescriptionUpdate, AttachmentUpload};
use crate::pkg::RequestContext;
use crate::pkg::adapter::audio::{TTS_AUDIO_FORMAT, TTS_AUDIO_MIME};
use crate::service::domain::finance::domain as finance_domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{SpeakTextRequest, SpeakTextResponse};
use common::error::{Result, bail_err};
use common::markdown_protocol::{ProtocolRef, format_ref};

/// 嘴巴工具：朗读文本 → 音频附件
///
/// `neural` 必需：嘴巴是 Agent 天生自带的感官能力，每个 Agent 都要可达；否则模型
/// 无法自行把文本变成可播放的语音资产。
#[register_handler_tool(
    id = "speak_text",
    name = "Speak Text",
    description = "Speak a text aloud with your mouth (TTS) and save the audio as an attachment you can reference in messages or artifacts. Returns the new audio attachment's ID, name, mime_type, size and a ready-to-use markdown reference `[name](attachment:id)`. The spoken text is also saved into the attachment description (description_source='tts'). Omit agent_id to use your own voice.",
    params = "common::api::SpeakTextRequest",
    neural,
    tags = "voice"
)]
#[generate_http_handler]
pub async fn speak_text(
    ctx: RequestContext,
    params: SpeakTextRequest,
) -> Result<SpeakTextResponse> {
    let text = params.text.trim();
    if text.is_empty() {
        bail_err!(InvalidRequest, "text 不能为空，无法合成语音");
    }
    if ctx.uid().is_empty() {
        bail_err!(InvalidRequest, "当前请求缺少用户上下文");
    }
    let agent_id = super::organ_agent_id(
        params.agent_id.as_deref(),
        ctx.agent_id().map(String::as_str),
    );
    // 嘴巴是 domain 门面的统一能力：handler 只交 agent_id + 文本，不碰 DAO / 流块。
    let bytes = crate::service::domain::senses::synthesize_for(ctx.clone(), agent_id, text).await?;
    if bytes.is_empty() {
        bail_err!(InvalidRequest, "语音合成未产出音频数据");
    }
    let size = bytes.len() as u64;
    let created = finance_domain()
        .attachment_manage()
        .create_attachment(
            ctx.clone(),
            AttachmentUpload {
                original_name: speak_file_name(common::constants::utils::current_timestamp_ms()),
                mime_type: TTS_AUDIO_MIME.to_string(),
                purpose: "message".to_string(),
                bytes,
            },
        )
        .await?;
    if let Err(e) = finance_domain()
        .attachment_manage()
        .describe_attachment(
            ctx.clone(),
            &created.po.id,
            AttachmentDescriptionUpdate::from_speech_text(text),
        )
        .await
    {
        log_warn!(
            &ctx,
            "voice_speak_text",
            "回写附件 description 失败（音频仍可用）：attachment_id={} err={}",
            created.po.id,
            e
        );
    }
    let reference = format_ref(
        &ProtocolRef::attachment(&created.po.id),
        &created.po.original_name,
    );
    Ok(SpeakTextResponse {
        attachment_id: created.po.id.clone(),
        name: created.po.original_name.clone(),
        mime_type: created.po.mime_type.clone(),
        size,
        reference,
    })
}

/// 嘴巴生成的音频附件文件名（固定 mp3 扩展名，与 [`TTS_AUDIO_FORMAT`] 同源）
fn speak_file_name(now_ms: i64) -> String {
    format!("voice-{now_ms}.{TTS_AUDIO_FORMAT}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speak_file_name_keeps_mp3_suffix_matching_tts_format() {
        let name = speak_file_name(1_700_000_000_000);
        assert_eq!(name, "voice-1700000000000.mp3");
        assert!(name.ends_with(&format!(".{TTS_AUDIO_FORMAT}")));
    }

    #[tokio::test]
    async fn speak_text_rejects_blank_text_before_assembling_mouth() {
        let ctx = RequestContext::builder().user_id("user-1").build();
        let err = speak_text(
            ctx,
            SpeakTextRequest {
                text: "   ".to_string(),
                agent_id: None,
            },
        )
        .await
        .expect_err("空文本必须在装配嘴巴前被拒绝");
        assert!(err.to_string().contains("text 不能为空"), "实际: {err}");
    }
}
