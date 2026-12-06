//! Final「无需回复」协议哨兵
//!
//! Agent 判断「后续工作与来源方无关」时，让 Final 恰好输出 [`NO_REPLY_SENTINEL`]，
//! 框架检测到后不再把 Final 回发给任何对象。该协议同时被常规 Consumer 路由与
//! Reflex 旁路 Final 回写使用，因此判定必须只有一份实现——任一侧私自扩展词表
//! 都会让「该回的没回」或「不该回的发出去」悄悄回归。
//!
//! ⚠️ 判定一律「归一化后**全等**」，绝不做包含判断：正文中提到「无需回复」
//! 是合法内容（如「这条消息无需回复，但我还有个问题…」），只有独占全文才算哨兵。

/// 无需回复哨兵：Final 恰好输出该词时，框架不回发
pub const NO_REPLY_SENTINEL: &str = "NO_REPLY";

/// 哨兵的等价写法（**封闭集合**，判定见 [`is_no_reply_sentinel`]）
///
/// 除英文主哨兵外，收录模型自作主张写出的表达。2026-10-18 实证：前台
/// Agent 把同一个意图写成「未回复」（全库 grep / git 历史 / seeds 均无该字面量
/// ⇒ 只能来自模型），英文全等不命中，该输出被当作真实回复投给财务总监，
/// 引发两轮无意义往返（一次确认 + 一次澄清）。prompt 只能降低发生率，
/// **确定性防线必须在路由层**。
pub const NO_REPLY_SENTINEL_VARIANTS: &[&str] = &[
    NO_REPLY_SENTINEL,
    "未回复",
    "无需回复",
    "无须回复",
    "勿需回复",
    "不必回复",
    "不需要回复",
    "无需跟进",
    "无回复",
    "不回复",
];

/// 判定时从首尾剥离的字符：模型常给整段输出套句号 / 引号 / markdown 强调
const SENTINEL_TRIM_CHARS: &[char] = &[
    '.', '。', '!', '！', ',', '，', ';', '；', '"', '\'', '`', '*',
];

/// Final 是否命中无需回复哨兵
///
/// 归一化两步：① trim + 剥离收尾标点/引号；② 纯 ASCII 时统一大写
/// （容忍 `no_reply` / `No_Reply`）。
pub fn is_no_reply_sentinel(raw_output: &str) -> bool {
    let normalized = raw_output
        .trim()
        .trim_matches(|c| SENTINEL_TRIM_CHARS.contains(&c));
    let normalized = normalized.trim();
    if normalized.is_empty() {
        return false;
    }
    if NO_REPLY_SENTINEL_VARIANTS.contains(&normalized) {
        return true;
    }
    normalized.is_ascii() && normalized.to_ascii_uppercase() == NO_REPLY_SENTINEL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentinel_exact_match_only() {
        for variant in NO_REPLY_SENTINEL_VARIANTS {
            assert!(is_no_reply_sentinel(variant), "{variant} 应命中哨兵");
            assert!(
                is_no_reply_sentinel(&format!("**{variant}**。")),
                "{variant} 的标点/强调包装应命中哨兵"
            );
        }
        assert!(is_no_reply_sentinel(" no_reply "));
        assert!(!is_no_reply_sentinel(""));
        assert!(!is_no_reply_sentinel("无需回复，但我还有个问题"));
    }
}
