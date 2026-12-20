//! 语音转写段的展示提取（与后端 `models::transcript` 共用 `common` 里的标记）

use common::constants::message::VOICE_TRANSCRIPT_MARKER;

/// 从附件 `description` 提取语音气泡要显示的转写文本。
///
/// 划区后只取 `[语音转写]` 段，避免把人工说明或标记本身显示给用户；历史无标记
/// 数据整段返回，保证老消息仍能显示转写。
pub fn voice_transcript_text(description: &str) -> &str {
    let trimmed = description.trim();
    match trimmed.split_once(VOICE_TRANSCRIPT_MARKER) {
        Some((_, after)) => {
            let text = after.trim();
            if text.is_empty() { trimmed } else { text }
        }
        None => trimmed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 划区后只显示转写段，不带人工说明和标记。
    #[test]
    fn extracts_transcript_section_only() {
        assert_eq!(
            voice_transcript_text("人工说明不要外泄\n\n[语音转写] 你好，这是转写"),
            "你好，这是转写"
        );
    }

    /// 历史无标记的纯转写整段仍可显示。
    #[test]
    fn keeps_legacy_plain_description() {
        assert_eq!(voice_transcript_text("  旧版纯转写  "), "旧版纯转写");
    }
}
