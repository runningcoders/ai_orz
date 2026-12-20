//! 语音转写段的通用分段工具。
//!
//! 音频附件与音频产物的 `description` 都可能同时含「人工说明」与「耳朵听写的转写」。
//! 统一划区：人工说明在前，`[语音转写]` 段在后、延伸到结尾。这样 `force=true`
//! 重听只替换转写段、不冲掉人工说明；提取与合并共用同一拆分判据，避免口径漂移。

/// `description` 里语音转写段的起始标记。
pub const TRANSCRIPT_MARKER: &str = common::constants::message::VOICE_TRANSCRIPT_MARKER;

/// 把 `description` 拆成「人工说明」与「转写段」两段。
///
/// 转写段以 [`TRANSCRIPT_MARKER`] 起、延伸到结尾；没有该标记时整段都算人工说明、
/// 转写为 `None`。
pub fn split_description(description: &str) -> (&str, Option<&str>) {
    let trimmed = description.trim();
    match trimmed.split_once(TRANSCRIPT_MARKER) {
        Some((before, after)) => {
            let text = after.trim();
            (before.trim(), (!text.is_empty()).then_some(text))
        }
        None => (trimmed, None),
    }
}

/// 从 `description` 中提取已写入的语音转写全文。
///
/// 不截断——`description` 里的转写本身就是完整事实源。
pub fn transcript_from_description(description: &str) -> Option<&str> {
    split_description(description).1
}

/// 把语音转写并入 `description`，返回新的完整描述；已含同一段转写则返回 `None`。
///
/// 已有人工说明时保留说明、只替换转写段：`force=true` 重听更新为新文本，
/// 绝不会把新旧两段叠在一起被当成缓存读出。
pub fn merge_transcript(existing: &str, transcript: &str) -> Option<String> {
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return None;
    }
    let (human, old) = split_description(existing);
    if old == Some(transcript) {
        return None;
    }
    let block = format!("{TRANSCRIPT_MARKER} {transcript}");
    Some(if human.is_empty() {
        block
    } else {
        format!("{human}\n\n{block}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 无标记时整段是人工说明，不能被当成转写缓存。
    #[test]
    fn split_without_marker_treats_all_as_human_text() {
        assert_eq!(split_description("  演示音频  "), ("演示音频", None));
        assert_eq!(transcript_from_description("演示音频"), None);
        assert_eq!(transcript_from_description(""), None);
    }

    /// 转写段（纯段 / 人工说明后追加）都要完整提取，不截断。
    #[test]
    fn extract_returns_full_transcript_not_truncated() {
        let full = "你好，这是很长很长的转写内容。".repeat(20);
        assert_eq!(
            transcript_from_description(&format!("[语音转写] {full}")),
            Some(full.as_str())
        );
        assert_eq!(
            transcript_from_description(&format!("人工说明\n\n[语音转写] {full}")),
            Some(full.as_str())
        );
    }

    /// 写入一律带标记；空说明直接成段，重复写同一段返回 `None`。
    #[test]
    fn merge_marks_and_dedups() {
        assert_eq!(
            merge_transcript("", "你好"),
            Some("[语音转写] 你好".to_string())
        );
        assert_eq!(
            merge_transcript("演示音频", "你好"),
            Some("演示音频\n\n[语音转写] 你好".to_string())
        );
        assert_eq!(
            merge_transcript("演示音频\n\n[语音转写] 你好", "你好"),
            None
        );
        assert_eq!(merge_transcript("演示音频", "   "), None);
    }

    /// force 重听替换旧段而非叠加，且保留人工说明。
    #[test]
    fn force_relisten_replaces_old_segment_keeps_human_text() {
        let first = merge_transcript("演示音频", "旧转写").unwrap();
        let second = merge_transcript(&first, "新转写").unwrap();
        assert_eq!(second, "演示音频\n\n[语音转写] 新转写");
        assert_eq!(transcript_from_description(&second), Some("新转写"));
        assert!(!second.contains("旧转写"));
    }

    fn audio_po(description: &str, source: &str) -> crate::models::attachment::AttachmentPo {
        use crate::models::attachment::AttachmentPo;
        use common::enums::FileType;
        let mut po = AttachmentPo::new(
            "att-1".to_string(),
            "a.mp3".to_string(),
            "stored.mp3".to_string(),
            "u1/stored.mp3".to_string(),
            "audio/mpeg".to_string(),
            FileType::Audio,
            8,
            String::new(),
            "u1".to_string(),
            "u1".to_string(),
        );
        po.description = description.to_string();
        po.description_source = source.to_string();
        po
    }

    /// 耳朵回写保留人工说明，force 重听只换转写段。
    #[test]
    fn attachment_writeback_preserves_human_description() {
        use crate::models::attachment::AttachmentDescriptionUpdate;
        let update = AttachmentDescriptionUpdate::from_voice_transcript_merged(
            "人工说明\n\n[语音转写] 旧转写",
            "asr",
            "新转写",
        );
        assert_eq!(update.description, "人工说明\n\n[语音转写] 新转写");
        assert_eq!(update.source, "asr");

        // 非 asr 来源：人工摘要不被误当旧转写丢弃。
        let update = AttachmentDescriptionUpdate::from_voice_transcript_merged(
            "Agent 写的内容描述",
            "agent_tool",
            "耳朵听到",
        );
        assert_eq!(
            update.description,
            "Agent 写的内容描述\n\n[语音转写] 耳朵听到"
        );
    }

    /// 历史无标记的纯 asr description 整段是旧转写，重听替换而非叠加。
    #[test]
    fn attachment_writeback_replaces_legacy_plain_asr() {
        use crate::models::attachment::AttachmentDescriptionUpdate;
        let update =
            AttachmentDescriptionUpdate::from_voice_transcript_merged("旧纯转写", "asr", "新转写");
        assert_eq!(update.description, "[语音转写] 新转写");
    }

    /// 提取只返回转写段，不带人工说明；历史纯 asr 整段仍可复用。
    #[test]
    fn attachment_voice_transcript_extracts_section_and_legacy() {
        let po = audio_po("人工说明\n\n[语音转写] 转写正文", "asr");
        assert_eq!(po.voice_transcript(), Some("转写正文"));
        assert_eq!(audio_po("人工说明", "agent_tool").voice_transcript(), None);
        assert_eq!(
            audio_po("旧版纯转写", "asr").voice_transcript(),
            Some("旧版纯转写")
        );
    }
}
