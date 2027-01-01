//! 思考请求的输入字符估算与压缩请求的字符上界（判据 R6 / R7）
//!
//! # 口径（诚实边界）
//!
//! 这里算的是**字符数估算**（`chars().count()`），**不是精确 token 数**。
//! 它的用途是一道**先于 token 水位**的粗粒度闸：事故形态是「请求先把上游撞爆、
//! `last_input_tokens` 根本来不及涨」（成功分支才更新），所以需要在发请求**之前**
//! 就用量级口径把上下文拦下来。
//!
//! 阈值本身由 [`crate::pkg::text_budget::think_input_char_threshold`] 给出
//! （份额表 + 1 MiB 上游硬顶，单一真相源；容量未配 ⇒ `None` ⇒ 不裁）。

use crate::models::cortex_types::{ChatMessage, ToolDescriptor};

/// 单条消息的字符数（按各变体的文本字段累加；图像按 base64 长度计）
pub(crate) fn message_chars(m: &ChatMessage) -> usize {
    match m {
        ChatMessage::System { content } | ChatMessage::User { content } => content.chars().count(),
        ChatMessage::Assistant {
            content,
            tool_calls,
        } => {
            let mut n = content.as_deref().map(|s| s.chars().count()).unwrap_or(0);
            if let Some(calls) = tool_calls {
                for call in calls {
                    n = n
                        .saturating_add(call.id.chars().count())
                        .saturating_add(call.name.chars().count())
                        .saturating_add(call.arguments.to_string().chars().count());
                }
            }
            n
        }
        ChatMessage::Tool {
            tool_call_id,
            content,
        } => tool_call_id
            .chars()
            .count()
            .saturating_add(content.chars().count()),
        ChatMessage::UserMultimodal { text, images } => {
            let mut n = text.chars().count();
            for img in images {
                n = n
                    .saturating_add(img.mime_type.chars().count())
                    .saturating_add(img.data_base64.chars().count());
            }
            n
        }
        ChatMessage::Reasoning { item } => {
            let mut n = 0usize;
            for s in &item.summary {
                n = n.saturating_add(s.chars().count());
            }
            if let Some(enc) = &item.encrypted_content {
                n = n.saturating_add(enc.chars().count());
            }
            n
        }
    }
}

/// 一组消息的字符数
pub(crate) fn messages_chars(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(message_chars(m)))
}

/// 工具描述符的字符数（name + description + parameters JSON）
pub(crate) fn tools_chars(tools: &[ToolDescriptor]) -> usize {
    tools.iter().fold(0usize, |acc, t| {
        acc.saturating_add(t.name.chars().count())
            .saturating_add(t.description.chars().count())
            .saturating_add(t.parameters.to_string().chars().count())
    })
}

/// 本轮请求的输入字符量估算（messages + tools）
pub(crate) fn estimate_think_input_chars(
    messages: &[ChatMessage],
    tools: &[ToolDescriptor],
) -> usize {
    messages_chars(messages).saturating_add(tools_chars(tools))
}

/// 压缩请求裁剪结果（判据 R7 留痕用）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TrimOutcome {
    /// 裁掉的旧消息条数
    pub dropped_messages: usize,
    /// 被截断正文的消息条数（降级第 2 级）
    pub truncated_messages: usize,
    /// 裁剪前字符数
    pub before_chars: usize,
    /// 裁剪后字符数
    pub after_chars: usize,
}

impl TrimOutcome {
    /// 是否真的裁了东西
    pub(crate) fn changed(&self) -> bool {
        self.dropped_messages > 0 || self.truncated_messages > 0
    }
}

/// 把消息集裁到字符上界内（判据 R7：压缩请求自身的字符上界）
///
/// 降级顺序（**不丢** System 前导段与最后一条消息——末条是压缩指令）：
/// 1. 从最旧开始丢「非 System」的消息；丢掉 `Assistant(tool_calls)` 时连带丢掉
///    紧随其后的 `Tool` 回执（避免留下无主的工具回执）；
/// 2. 还不够（System / 长正文占比过大）⇒ 截断**非末条**消息的正文：
///    先截非 System 段，再截 System 段；末条压缩指令永不截。
///
/// `budget == 0` 或未超限 ⇒ 原样不动（no-op）。
pub(crate) fn trim_messages_to_char_budget(
    messages: &mut Vec<ChatMessage>,
    budget: usize,
) -> TrimOutcome {
    let before_chars = messages_chars(messages);
    let mut outcome = TrimOutcome {
        before_chars,
        after_chars: before_chars,
        ..Default::default()
    };
    if budget == 0 || before_chars <= budget {
        return outcome;
    }

    // 前导 System 区块保留（人设 / 压缩上下文注入）
    let lead = messages
        .iter()
        .take_while(|m| matches!(m, ChatMessage::System { .. }))
        .count();

    // 1) 从最旧丢到未超限为止；永不丢最后一条（压缩指令）
    loop {
        if messages_chars(messages) <= budget || messages.len() <= lead + 1 {
            break;
        }
        let idx = lead;
        let drop_tools = matches!(
            &messages[idx],
            ChatMessage::Assistant {
                tool_calls: Some(_),
                ..
            }
        );
        messages.remove(idx);
        outcome.dropped_messages += 1;
        if drop_tools {
            // 连带丢掉这条 assistant 名下的 Tool 回执（保持协议配对）
            while messages.len() > lead + 1 && matches!(messages[lead], ChatMessage::Tool { .. }) {
                messages.remove(lead);
                outcome.dropped_messages += 1;
            }
        }
    }

    // 2) 仍然超限（System / 长正文占比过大）⇒ 截断非末条消息的正文
    //    （先非 System 段，再 System 段；末条是压缩指令，绝不截）
    let last = messages.len().saturating_sub(1);
    for i in (lead..last).chain(0..lead) {
        let total = messages_chars(messages);
        if total <= budget {
            break;
        }
        let over = total - budget;
        if shrink_message(&mut messages[i], over) {
            outcome.truncated_messages += 1;
        }
    }

    outcome.after_chars = messages_chars(messages);
    outcome
}

/// 把一条消息的文本字段缩短 `reduce` 个字符（保留头部）；返回是否真的缩短了
///
/// 只动「最长的那个文本字段」，一次调用最多缩 `reduce` 字符。
fn shrink_message(m: &mut ChatMessage, reduce: usize) -> bool {
    if reduce == 0 {
        return false;
    }
    match m {
        ChatMessage::System { content }
        | ChatMessage::User { content }
        | ChatMessage::Tool { content, .. } => {
            let cur = content.chars().count();
            let keep = cur.saturating_sub(reduce).max(1);
            if keep >= cur {
                return false;
            }
            *content = content.chars().take(keep).collect();
            true
        }
        ChatMessage::Assistant { content, .. } => {
            let cur = content.as_deref().map(|s| s.chars().count()).unwrap_or(0);
            let keep = cur.saturating_sub(reduce).max(1);
            if keep >= cur {
                return false;
            }
            if let Some(text) = content {
                *text = text.chars().take(keep).collect();
                return true;
            }
            false
        }
        ChatMessage::UserMultimodal { text, .. } => {
            let cur = text.chars().count();
            let keep = cur.saturating_sub(reduce).max(1);
            if keep >= cur {
                return false;
            }
            *text = text.chars().take(keep).collect();
            true
        }
        ChatMessage::Reasoning { item } => {
            let mut changed = false;
            for s in item.summary.iter_mut() {
                let cur = s.chars().count();
                let keep = cur.saturating_sub(reduce).max(1);
                if keep < cur {
                    *s = s.chars().take(keep).collect();
                    changed = true;
                }
            }
            changed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::cortex_types::ToolCallRequest;
    use serde_json::json;

    fn tool_msg(id: &str, n: usize) -> ChatMessage {
        ChatMessage::tool(id.to_string(), "x".repeat(n))
    }

    #[test]
    fn estimate_counts_messages_and_tools() {
        let msgs = vec![ChatMessage::system("abc"), ChatMessage::user("de")];
        let tools = vec![ToolDescriptor {
            name: "t".into(),
            description: "desc".into(),
            parameters: json!({"type": "object"}),
        }];
        let n = estimate_think_input_chars(&msgs, &tools);
        assert!(n > 5, "应把消息与工具都算进去：{n}");
        assert_eq!(messages_chars(&msgs), 5);
    }

    #[test]
    fn trim_is_noop_when_under_budget_or_disabled() {
        let mut msgs = vec![ChatMessage::system("s"), ChatMessage::user("u")];
        let before = msgs.clone();
        // budget == 0 ⇒ 不裁
        let out = trim_messages_to_char_budget(&mut msgs, 0);
        assert!(!out.changed());
        assert_eq!(messages_chars(&msgs), messages_chars(&before));
        // 未超限 ⇒ 不裁
        let out = trim_messages_to_char_budget(&mut msgs, 10_000);
        assert!(!out.changed());
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn trim_drops_oldest_but_keeps_system_and_last() {
        let mut msgs = vec![
            ChatMessage::system("SYS"),
            ChatMessage::user("a".repeat(50)),
            ChatMessage::user("b".repeat(50)),
            ChatMessage::user("INSTR"),
        ];
        let before = messages_chars(&msgs);
        let out = trim_messages_to_char_budget(&mut msgs, 100);
        assert!(out.changed());
        assert!(out.after_chars <= 100, "after={} ", out.after_chars);
        assert!(out.after_chars < before);
        // System 与最后一条（压缩指令）必须保留
        assert!(matches!(&msgs[0], ChatMessage::System { content } if content == "SYS"));
        assert!(
            matches!(msgs.last(), Some(ChatMessage::User { content }) if content == "INSTR"),
            "最后一条压缩指令必须保留：{msgs:?}"
        );
    }

    #[test]
    fn trim_keeps_tool_pairing_when_dropping_assistant() {
        let mut msgs = vec![
            ChatMessage::system("SYS"),
            ChatMessage::Assistant {
                content: None,
                tool_calls: Some(vec![ToolCallRequest {
                    id: "c1".into(),
                    name: "echo".into(),
                    arguments: json!({}),
                }]),
            },
            tool_msg("c1", 40),
            ChatMessage::user("INSTR"),
        ];
        let out = trim_messages_to_char_budget(&mut msgs, 20);
        assert!(out.changed());
        // assistant 与其 Tool 回执成对消失，不留下无主回执
        assert!(
            !msgs.iter().any(|m| matches!(m, ChatMessage::Tool { .. })),
            "不应留下无主的工具回执：{msgs:?}"
        );
        assert!(matches!(&msgs[0], ChatMessage::System { .. }));
        assert!(
            matches!(msgs.last(), Some(ChatMessage::User { content }) if content == "INSTR"),
            "最后一条压缩指令必须保留"
        );
    }

    /// System 单独就超限（压缩请求常见：人设很长）⇒ 仍要收敛到预算内
    #[test]
    fn trim_converges_even_when_system_alone_exceeds_budget() {
        let mut msgs = vec![
            ChatMessage::system("S".repeat(500)),
            ChatMessage::user("U".repeat(200)),
            ChatMessage::user("INSTR"),
        ];
        let out = trim_messages_to_char_budget(&mut msgs, 60);
        assert!(out.changed());
        assert!(
            out.after_chars <= 60,
            "必须收敛到预算内：{}",
            out.after_chars
        );
        assert!(
            matches!(msgs.last(), Some(ChatMessage::User { content }) if content == "INSTR"),
            "最后一条压缩指令必须完整保留"
        );
    }

    #[test]
    fn trim_truncates_bodies_when_dropping_insufficient() {
        // System 很大（不可丢）+ 一条大工具回执 + 指令 ⇒ 只丢一条后仍超限，靠截断收敛
        let mut msgs = vec![
            ChatMessage::system("S".repeat(50)),
            tool_msg("c1", 500),
            ChatMessage::user("INSTR"),
        ];
        let out = trim_messages_to_char_budget(&mut msgs, 80);
        assert!(out.changed());
        assert!(out.after_chars <= 80, "after={}", out.after_chars);
        assert_eq!(out.dropped_messages, 1, "最旧的工具回执先被整条丢弃");
        assert!(
            matches!(msgs.last(), Some(ChatMessage::User { content }) if content == "INSTR"),
            "最后一条压缩指令必须保留"
        );
        // 压到只剩 System + 指令且 System 仍超限 ⇒ 必须截断 System 正文
        let mut msgs = vec![
            ChatMessage::system("S".repeat(500)),
            ChatMessage::user("INSTR"),
        ];
        let out = trim_messages_to_char_budget(&mut msgs, 80);
        assert!(out.truncated_messages >= 1, "System 正文必须被截断");
        assert!(out.after_chars <= 80, "after={}", out.after_chars);
    }
}
