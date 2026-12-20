//! 语音消息正文组件（`MessageType::Audio` 专用，富消息与备用气泡共用）
//!
//! 展示口径与图片附件对齐：
//! - 音频附件 → 原生 `<audio controls>`（`/file` 原始字节流）
//! - 转写文本以附件 `description` 为事实源（与图片摘要同字段、同图注位置），
//!   挂载时经 `get_attachment` 拉取；description 划区为「人工说明 + `[语音转写]` 段」，
//!   气泡只取转写段，不展示人工说明与标记（历史无标记数据整段兼容）。
//!   发送/入站不自动转写，Agent 调 `listen_audio` 按需回写；回写前仅展示播放器，
//!   正文自带转写（渠道平台转写）时为兜底副本。
//!
//! 附件摘要更新后气泡自动生效，同时不因首屏请求失败而丢文字。

use dioxus::prelude::*;

use crate::api::finance::get_attachment;
use crate::components::collapsible_content::CollapsibleContent;
use crate::components::markdown::MarkdownRenderer;
use crate::store::message_updates::{message_update_revision, use_message_updates};
use crate::utils::file::format_file_size;
use crate::utils::transcript::voice_transcript_text;

/// 拉取到的语音附件元信息快照
#[derive(Clone, Debug, Default, PartialEq)]
struct VoiceAttachmentMeta {
    /// 附件摘要（语音转写文本；空串 = 未写入）
    description: String,
    /// 附件字节数
    size: u64,
}

/// 语音消息正文：音频播放器 + 附件摘要图注
#[component]
pub fn VoiceMessageBody(
    /// 音频附件 ID（新形态取正文 attachment 引用；历史存量取 `file_meta` 口径）
    #[props(default)]
    audio_id: Option<String>,
    /// 音频文件名（播放器上方展示）
    audio_name: String,
    /// 历史存量 `file_meta` 里的字节数（新形态由附件详情补齐）
    #[props(default)]
    size: Option<u64>,
    /// 正文里的转写文案（仅渠道平台自带转写场景；附件详情拉到前 / 失败时兜底展示）
    #[props(default)]
    fallback_transcript: String,
    /// 长转写折叠高度
    collapse_height: u32,
    /// 消息身份签名：乐观气泡被库里的真实消息替换后变化，触发重拉附件详情。
    /// `audio_id` 取自正文，乐观消息与真实消息相同，单靠它感知不到回填。
    #[props(default)]
    refresh_key: String,
) -> Element {
    // 消息增量更新总线：SSE 收到本附件的 description 更新后 revision 递增，
    // 纳入下方 effect 依赖即触发重拉详情 → 转写文字「写入即上屏」。
    let updates = use_message_updates();
    let revision = audio_id
        .as_deref()
        .map(|id| message_update_revision(updates, id))
        .unwrap_or(0);
    let meta = use_signal(|| None::<VoiceAttachmentMeta>);
    use_effect(use_reactive(
        &(audio_id.clone(), refresh_key, revision),
        move |(audio_id, _, _): (Option<String>, String, u64)| {
            let mut meta = meta;
            meta.set(None);
            let Some(id) = audio_id.filter(|id| !id.trim().is_empty()) else {
                return;
            };
            spawn(async move {
                let Ok(detail) = get_attachment(&id).await else {
                    return;
                };
                meta.set(Some(VoiceAttachmentMeta {
                    description: voice_transcript_text(&detail.description).to_string(),
                    size: detail.size,
                }));
            });
        },
    ));
    // 一次性克隆，避免 read guard 跨 rsx 持有
    let fetched = meta.read().clone();
    let transcript = fetched
        .as_ref()
        .map(|m| m.description.as_str())
        .filter(|d| !d.is_empty())
        .unwrap_or(fallback_transcript.as_str())
        .to_string();
    let shown_size = size.or_else(|| fetched.as_ref().map(|m| m.size).filter(|s| *s > 0));
    let audio_src = audio_id
        .as_ref()
        .map(|id| format!("/api/v1/finance/attachments/{id}/file"));

    rsx! {
        if let Some(src) = audio_src {
            div { class: "flex items-center gap-2 text-xs opacity-70",
                span { "🎵" }
                span { class: "truncate max-w-[180px]", "{audio_name}" }
                if let Some(bytes) = shown_size {
                    span { class: "opacity-60", "· {format_file_size(bytes)}" }
                }
            }
            audio {
                src: "{src}",
                controls: "true",
                class: "w-full",
                preload: "metadata",
            }
        }
        if !transcript.is_empty() {
            CollapsibleContent {
                len: transcript.chars().count(),
                max_height: collapse_height,
                span { class: "message-text",
                    MarkdownRenderer { content: transcript.clone(), compact: true }
                }
            }
        }
    }
}
