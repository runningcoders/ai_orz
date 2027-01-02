//! 思考请求的输入 token 估算与压缩请求的 token 上界（判据 R6 / R7）
//!
//! # 口径（唯一真相源）
//!
//! 本模块**不自带字符或 token 算法**：所有估算走
//! [`crate::pkg::tokens::estimate_tokens`]，所有正文截断走
//! [`crate::pkg::tokens::truncate_to_tokens`]。阈值由
//! [`crate::pkg::text_budget::think_input_token_threshold`] 给出（单一真相源；
//! 容量未配 ⇒ `None` ⇒ 不裁）。
//!
//! 这样「发请求前预判」「压缩请求裁剪」「上游回报的 `last_input_tokens`」三者
//! 共用同一 token 口径，不再出现字符估算把不可压缩的工具底座算爆的问题。

use crate::models::cortex_types::{ChatMessage, ToolDescriptor};
use crate::pkg::tokens::{estimate_tokens, truncate_to_tokens};

/// 单条消息的 token 数（按各变体的文本字段累加；图像按 base64 长度计）
pub(crate) fn message_tokens(m: &ChatMessage) -> usize {
    match m {
        ChatMessage::System { content } | ChatMessage::User { content } => estimate_tokens(content),
        ChatMessage::Assistant {
            content,
            tool_calls,
        } => {
            let mut n = content.as_deref().map(estimate_tokens).unwrap_or(0);
            if let Some(calls) = tool_calls {
                for call in calls {
                    n = n
                        .saturating_add(estimate_tokens(&call.id))
                        .saturating_add(estimate_tokens(&call.name))
                        .saturating_add(estimate_tokens(&call.arguments.to_string()));
                }
            }
            n
        }
        ChatMessage::Tool {
            tool_call_id,
            content,
        } => estimate_tokens(tool_call_id).saturating_add(estimate_tokens(content)),
        ChatMessage::UserMultimodal { text, images } => {
            let mut n = estimate_tokens(text);
            for img in images {
                n = n
                    .saturating_add(estimate_tokens(&img.mime_type))
                    .saturating_add(estimate_tokens(&img.data_base64));
            }
            n
        }
        ChatMessage::Reasoning { item } => {
            let mut n = 0usize;
            for s in &item.summary {
                n = n.saturating_add(estimate_tokens(s));
            }
            if let Some(enc) = &item.encrypted_content {
                n = n.saturating_add(estimate_tokens(enc));
            }
            n
        }
    }
}

/// 一组消息的 token 数
pub(crate) fn messages_tokens(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(message_tokens(m)))
}

/// 工具描述符的 token 数（name + description + parameters JSON）
///
/// 这块是**压缩动不了的固定底座**，调用方应从总阈值里扣除后再给 messages 定预算。
pub(crate) fn tools_tokens(tools: &[ToolDescriptor]) -> usize {
    tools.iter().fold(0usize, |acc, t| {
        acc.saturating_add(estimate_tokens(&t.name))
            .saturating_add(estimate_tokens(&t.description))
            .saturating_add(estimate_tokens(&t.parameters.to_string()))
    })
}

/// 本轮请求的输入 token 量估算（messages + tools）
pub(crate) fn estimate_think_input_tokens(
    messages: &[ChatMessage],
    tools: &[ToolDescriptor],
) -> usize {
    messages_tokens(messages).saturating_add(tools_tokens(tools))
}

/// 压缩请求裁剪结果（判据 R7 留痕用）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TrimOutcome {
    /// 裁掉的旧消息条数
    pub dropped_messages: usize,
    /// 被截断正文的消息条数（降级第 2 级）
    pub truncated_messages: usize,
    /// 裁剪前 token 数
    pub before_tokens: usize,
    /// 裁剪后 token 数
    pub after_tokens: usize,
}

impl TrimOutcome {
    /// 是否真的裁了东西
    pub(crate) fn changed(&self) -> bool {
        self.dropped_messages > 0 || self.truncated_messages > 0
    }
}

/// 把消息集裁到 token 上界内（判据 R7：压缩请求自身的 token 上界）
///
/// 降级顺序（**不丢** System 前导段与最后一条消息——末条是压缩指令）：
/// 1. 从最旧开始丢「非 System」的消息；丢掉 `Assistant(tool_calls)` 时连带丢掉
///    紧随其后的 `Tool` 回执（避免留下无主的工具回执）；
/// 2. 还不够（System / 长正文占比过大）⇒ 调用 `truncate_to_tokens` 截断
///    **非末条**消息的正文：先截非 System 段，再截 System 段；末条压缩指令永不截。
///
/// `budget == 0` 或未超限 ⇒ 原样不动（no-op）。
pub(crate) fn trim_messages_to_token_budget(
    messages: &mut Vec<ChatMessage>,
    budget: usize,
) -> TrimOutcome {
    let before_tokens = messages_tokens(messages);
    let mut outcome = TrimOutcome {
        before_tokens,
        after_tokens: before_tokens,
        ..Default::default()
    };
    if budget == 0 || before_tokens <= budget {
        return outcome;
    }

    // 前导 System 区块保留（人设 / 压缩上下文注入）
    let lead = messages
        .iter()
        .take_while(|m| matches!(m, ChatMessage::System { .. }))
        .count();

    // 1) 从最旧丢到未超限为止；永不丢最后一条（压缩指令）
    loop {
        if messages_tokens(messages) <= budget || messages.len() <= lead + 1 {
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
        let total = messages_tokens(messages);
        if total <= budget {
            break;
        }
        let over = total - budget;
        if shrink_message(&mut messages[i], over) {
            outcome.truncated_messages += 1;
        }
    }

    outcome.after_tokens = messages_tokens(messages);
    outcome
}

/// 把一条消息的文本字段缩短 `reduce` 个 token（保留头部）；返回是否真的缩短了
///
/// 截断统一委托 [`truncate_to_tokens`]，只动「最长的那个文本字段」。
fn shrink_message(m: &mut ChatMessage, reduce: usize) -> bool {
    if reduce == 0 {
        return false;
    }
    match m {
        ChatMessage::System { content }
        | ChatMessage::User { content }
        | ChatMessage::Tool { content, .. } => {
            let keep = estimate_tokens(content).saturating_sub(reduce).max(1);
            let next = truncate_to_tokens(content, keep, "");
            let changed = next != *content;
            *content = next;
            changed
        }
        ChatMessage::Assistant { content, .. } => {
            let Some(text) = content else {
                return false;
            };
            let keep = estimate_tokens(text).saturating_sub(reduce).max(1);
            let next = truncate_to_tokens(text, keep, "");
            let changed = next != *text;
            *text = next;
            changed
        }
        ChatMessage::UserMultimodal { text, .. } => {
            let keep = estimate_tokens(text).saturating_sub(reduce).max(1);
            let next = truncate_to_tokens(text, keep, "");
            let changed = next != *text;
            *text = next;
            changed
        }
        ChatMessage::Reasoning { item } => {
            let mut changed = false;
            for s in item.summary.iter_mut() {
                let keep = estimate_tokens(s).saturating_sub(reduce).max(1);
                let next = truncate_to_tokens(s, keep, "");
                changed |= next != *s;
                *s = next;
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
        ChatMessage::tool(id.to_string(), "字".repeat(n))
    }

    #[test]
    fn estimate_counts_messages_and_tools_in_tokens() {
        let msgs = vec![ChatMessage::system("中文"), ChatMessage::user("abcd")];
        let tools = vec![ToolDescriptor {
            name: "t".into(),
            description: "中文描述".into(),
            parameters: json!({"type": "object"}),
        }];
        // "中文" = 2 token, "abcd" = 1 token
        assert_eq!(messages_tokens(&msgs), 3);
        assert_eq!(estimate_tokens(&tools[0].name), 1);
        assert_eq!(estimate_tokens(&tools[0].description), 4);
        assert!(estimate_think_input_tokens(&msgs, &tools) > 3);
    }

    #[test]
    fn trim_is_noop_when_under_budget_or_disabled() {
        let mut msgs = vec![ChatMessage::system("s"), ChatMessage::user("u")];
        let before = msgs.clone();
        // budget == 0 ⇒ 不裁
        let out = trim_messages_to_token_budget(&mut msgs, 0);
        assert!(!out.changed());
        assert_eq!(messages_tokens(&msgs), messages_tokens(&before));
        // 未超限 ⇒ 不裁
        let out = trim_messages_to_token_budget(&mut msgs, 10_000);
        assert!(!out.changed());
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn trim_drops_oldest_but_keeps_system_and_last() {
        let mut msgs = vec![
            ChatMessage::system("SYS"),
            ChatMessage::user("字".repeat(50)),
            ChatMessage::user("字".repeat(50)),
            ChatMessage::user("INSTR"),
        ];
        let before = messages_tokens(&msgs);
        let out = trim_messages_to_token_budget(&mut msgs, 40);
        assert!(out.changed());
        assert!(out.after_tokens <= 40, "after={} ", out.after_tokens);
        assert!(out.after_tokens < before);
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
        let out = trim_messages_to_token_budget(&mut msgs, 10);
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
        let out = trim_messages_to_token_budget(&mut msgs, 20);
        assert!(out.changed());
        assert!(
            out.after_tokens <= 20,
            "必须收敛到预算内：{}",
            out.after_tokens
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
        let out = trim_messages_to_token_budget(&mut msgs, 30);
        assert!(out.changed());
        assert!(out.after_tokens <= 30, "after={}", out.after_tokens);
        assert_eq!(out.dropped_messages, 1, "最旧的工具回执先被整条丢弃");
        assert!(
            matches!(msgs.last(), Some(ChatMessage::User { content }) if content == "INSTR"),
            "最后一条压缩指令必须保留"
        );
        // 压到只剩 System + 指令且 System 仍超限 ⇒ 必须截断 System 正文
        let mut msgs = vec![
            ChatMessage::system("字".repeat(500)),
            ChatMessage::user("INSTR"),
        ];
        let out = trim_messages_to_token_budget(&mut msgs, 30);
        assert!(out.truncated_messages >= 1, "System 正文必须被截断");
        assert!(out.after_tokens <= 30, "after={}", out.after_tokens);
    }
}
