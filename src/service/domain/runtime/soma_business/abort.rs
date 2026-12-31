//! 思考会话异常中断的兜底存档（不依赖 LLM）
//!
//! # 为什么需要它
//!
//! 正常收尾的总结能力（压缩 / 归档 / 轻量记账）都假设「这一轮跑完了」。
//! 循环异常退出（模型 429 / 5xx / 超时，或用户取消）时，`messages` 只在会话里
//! 活着，一 drop 就彻底蒸发：短期记忆里没有，trace 里也没有，下次唤醒的 Agent
//! 不知道「上次做到哪一步」。
//!
//! 因此需要一条**完全不依赖 LLM** 的兜底路径：把用户原始消息、中断原因、
//! 已完成进度与最后输出按规则拼成一段文本，写进短期记忆
//! （`tags = ["loop_abort", <kind>]`）。它不追求文采，只保证信息不丢。
//!
//! # 边界
//!
//! - 只做「存档」：不改错误语义（失败照常向上抛），不改运行时状态；
//! - 落库失败只记 warn（兜底不该成为新的失败源）。

use crate::models::cortex_types::ChatMessage;
use crate::pkg::text_budget;
use crate::pkg::tokens::{estimate_tokens, truncate_to_tokens};

/// 框架落库时给中断存档打的标签（便于识别 / 统计这类记忆，与 `compaction` 区分）
pub(crate) const ABORT_TAG: &str = "loop_abort";

/// 循环非正常退出的两种情形
///
/// 两者性质不同：一个是「失败了」，一个是「人让停的」。摘要里分开表述，
/// 避免下次 Agent 读到「被取消」时误判成故障。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AbortKind {
    /// 执行失败（模型错误 / 超时 / 内部异常）
    Error,
    /// 用户主动取消
    Cancelled,
}

impl AbortKind {
    /// 写进记忆 tag 的短标识
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AbortKind::Error => "error",
            AbortKind::Cancelled => "cancelled",
        }
    }

    /// 摘要标题措辞
    fn title(self) -> &'static str {
        match self {
            AbortKind::Error => "中断的任务",
            AbortKind::Cancelled => "被取消的任务",
        }
    }
}

/// 按 token 预算截断（预算未配置 ⇒ 原样返回，不裁）
///
/// 标注文案里仍报「原文 N 字符」：字符数是人读得懂的原始体量，token 数是模型
/// 口径，两者不冲突；截断本身按 token 判定（[`truncate_to_tokens`] 唯一实现）。
fn clip(text: &str, budget: Option<usize>) -> String {
    match budget {
        Some(budget) => truncate_to_tokens(
            text,
            budget,
            &format!("…（已截断，原文 {} 字符）", text.chars().count()),
        ),
        None => text.to_string(),
    }
}

/// 单条对话快照行的字符上限（与旧 `RoundDigest.transcript` 的逐行口径同量级）
const SNAPSHOT_LINE_CHARS: usize = 200;

/// 规则化拼出兜底摘要（纯函数，不触碰任何外部状态）
///
/// `capacity_tokens` = 模型上下文容量（provider 推荐值）；`None` ⇒ 各段不裁
/// （与 `text_budget::tokens_of` 的「未配不猜不裁」同一口径）。
pub(crate) fn build_abort_summary(
    kind: AbortKind,
    reason: Option<&str>,
    user_message: &str,
    messages: &[ChatMessage],
    rounds: usize,
    capacity_tokens: Option<u64>,
) -> String {
    let tool_calls = messages
        .iter()
        .filter(|message| matches!(message, ChatMessage::Tool { .. }))
        .count();

    let mut s = String::new();

    // 标题：先说清楚这不是一份正常的工作总结
    s.push_str(&format!(
        "【{}】本轮工作未完成，以下是中断时刻的进度存档。\n\n",
        kind.title()
    ));

    // 1. 用户原始诉求 —— 单独成段，保证任何情况下都不被预算裁掉
    s.push_str("## 用户原始消息\n\n");
    let user_message = user_message.trim();
    if user_message.is_empty() {
        s.push_str("（空消息）");
    } else {
        s.push_str(&clip(
            user_message,
            text_budget::tokens_of(capacity_tokens, text_budget::share::ABORT_USER_MESSAGE_BP),
        ));
    }
    s.push_str("\n\n");

    // 2. 真实中断原因 —— 不吞任何信息
    s.push_str("## 中断原因\n\n");
    match (kind, reason.map(str::trim).filter(|r| !r.is_empty())) {
        (_, Some(reason)) => s.push_str(&clip(
            reason,
            text_budget::tokens_of(capacity_tokens, text_budget::share::ABORT_ERROR_MESSAGE_BP),
        )),
        (AbortKind::Cancelled, None) => {
            s.push_str("用户在思考过程中主动取消了本次任务。");
        }
        (AbortKind::Error, None) => s.push_str("（未知错误）"),
    }
    s.push_str("\n\n");

    // 3. 已完成进度 + 最近对话快照
    s.push_str(&format!(
        "## 已完成进度（{rounds} 轮思考 / {tool_calls} 次工具调用）\n\n"
    ));
    if rounds == 0 {
        s.push_str("尚未产生任何有效轮次：模型在第一轮调用时即中断。\n\n");
    } else {
        // 从尾部往前取（接续更有价值的是「最后一刻做到哪了」），直到用尽预算
        let budget = text_budget::tokens_of(capacity_tokens, text_budget::share::ABORT_SUMMARY_BP);
        let mut lines: Vec<String> = Vec::new();
        let mut used = 0usize;
        for message in messages.iter().rev() {
            if matches!(
                message,
                ChatMessage::System { .. } | ChatMessage::Reasoning { .. }
            ) {
                continue;
            }
            let line = message.to_summary_text(SNAPSHOT_LINE_CHARS);
            let size = estimate_tokens(&line) + 1;
            let over = budget.is_some_and(|budget| !lines.is_empty() && used + size > budget);
            if over {
                break;
            }
            used += size;
            lines.push(line);
        }
        lines.reverse();
        for line in &lines {
            s.push_str(line);
            s.push('\n');
        }
        if lines.is_empty() {
            s.push_str("（无对话快照）\n");
        }
        s.push('\n');
    }

    // 4. 中断前模型最后的话 —— 常常就是它打算接下来做什么
    if let Some(last) = messages.iter().rev().find_map(|message| match message {
        ChatMessage::Assistant {
            content: Some(content),
            ..
        } if !content.trim().is_empty() => Some(content.as_str()),
        _ => None,
    }) {
        s.push_str("## 中断前模型的最后输出\n\n");
        s.push_str(&clip(
            last.trim(),
            text_budget::tokens_of(capacity_tokens, text_budget::share::ABORT_LAST_OUTPUT_BP),
        ));
        s.push_str("\n\n");
    }

    // 5. 给下次自己的指引
    s.push_str("## 后续注意\n\n");
    s.push_str(
        "用户的原始诉求**尚未得到回复**。再次接到相关任务时，请先核对上述进度，\
         直接接着做，不要重复已完成的工作；若失败原因已解除，可从中断处继续。",
    );

    s
}

/// 给用户的一句话进度概览（附在失败通知 / 错误消息尾部）
///
/// 只说「做了多少、存没存下」，不铺细节 —— 用户要的是安抚与可行动性，不是日志。
pub(crate) fn abort_brief(
    kind: AbortKind,
    rounds: usize,
    tool_calls: usize,
    retryable: bool,
) -> String {
    if rounds == 0 && tool_calls == 0 {
        return match kind {
            AbortKind::Error => "本次任务尚未产生有效进展，未留存中途结果。".to_string(),
            AbortKind::Cancelled => "任务在开始执行前即被取消。".to_string(),
        };
    }
    let head = format!("已完成 {rounds} 轮思考、{tool_calls} 次工具调用");
    match kind {
        AbortKind::Error => {
            // 限流 / 服务端错误可以稍后重试，明确告诉用户工作没白做
            let retry_hint = if retryable {
                "，稍后重试时可从中断处继续"
            } else {
                ""
            };
            format!("{head}，中断前的进度已记入记忆{retry_hint}。")
        }
        AbortKind::Cancelled => format!("{head}，已完成的进度已记入记忆。"),
    }
}

#[cfg(test)]
#[path = "abort_tests.rs"]
mod tests;
