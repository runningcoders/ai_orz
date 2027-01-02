//! token 估算与按预算截断（纯函数 + 内存中的真实响应校准比例）
//!
//! 不引真实 tokenizer：唯一参数是 `chars_per_token`（每 token 对应字符数），
//! 以合理初值起步，按真实模型响应 `完整请求体字符数 / usage.input_tokens`
//! 在内存中 EMA 更新；重启后回到初值，几个大请求即可重新收敛。
//! 压缩触发与上下文水位一律直读模型回报，不经过本模块的估算。
//!
//! ## 为什么在 pkg
//!
//! 使用方横跨数层：运行时（压缩 / 思考强度 / 小脑 state 裁剪）、dal（prompt
//! 组装）、producer（入站上下文裁剪）。原先长在 `domain::runtime::compaction`
//! 里，导致 `dal → domain`、`producer → domain` 反向依赖。它们是**纯算法**，
//! 没有领域语义，唯一正确的位置是底层共享。
//!
//! 份额表（各消费点占上下文容量的比例）见 [`crate::pkg::text_budget`]。

use std::sync::atomic::{AtomicU64, Ordering};

/// 初始比例（字符/token ×1000）
///
/// 由线上偏差反推：旧启发式在中文 + JSON 混合语料下 `chars/estimate ≈ 1.7`，
/// 实测 `estimate/真实 ≈ 2.6` ⇒ `chars/真实 ≈ 4.4`，取 4.5。
/// 首个真实模型响应即自动校准，无需精确初值。
const DEFAULT_RATIO_MILLI: u64 = 4_500;
const MIN_RATIO_MILLI: u64 = 1_000;
const MAX_RATIO_MILLI: u64 = 8_000;
/// 只信真实规模的请求：过小样本（如单测 mock）的比值抖动大，不参与校准
const MIN_CALIBRATION_CHARS: usize = 4_000;
const MIN_CALIBRATION_TOKENS: u64 = 500;

static RATIO_MILLI: AtomicU64 = AtomicU64::new(DEFAULT_RATIO_MILLI);

/// EMA 更新（权重 1/5），纯函数便于单测
fn ema_ratio(old_milli: u64, sample_milli: u64) -> u64 {
    ((old_milli * 4 + sample_milli) / 5).clamp(MIN_RATIO_MILLI, MAX_RATIO_MILLI)
}

/// 当前校准比例（字符/token）
///
/// 生产路径不再需要直接读它（压缩触发只认模型回报），仅保留给单测按比例构造输入。
#[cfg(test)]
pub(crate) fn chars_per_token() -> f64 {
    RATIO_MILLI.load(Ordering::Relaxed) as f64 / 1000.0
}

/// 用一次真实响应校准：`request_chars` 是发给模型的完整请求体字符数，
/// `input_tokens` 是同一请求的 `usage.input_tokens`。仅更新进程内比例，EMA 权重 1/5。
pub(crate) fn calibrate_from_response(request_chars: usize, input_tokens: u64) {
    if request_chars < MIN_CALIBRATION_CHARS || input_tokens < MIN_CALIBRATION_TOKENS {
        return;
    }
    let sample = ((request_chars as u128 * 1000) / input_tokens as u128) as u64;
    if !(MIN_RATIO_MILLI..=MAX_RATIO_MILLI).contains(&sample) {
        return;
    }
    let _ = RATIO_MILLI.try_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
        Some(ema_ratio(old, sample))
    });
}

fn tokens_with_ratio(chars: usize, ratio_milli: u64) -> usize {
    ((chars as u128 * 1000).div_ceil(ratio_milli as u128)) as usize
}

/// 估算一段文本的 token 数（按真实响应校准的 `chars_per_token` 折算）
pub(crate) fn estimate_tokens(text: &str) -> usize {
    tokens_with_ratio(text.chars().count(), RATIO_MILLI.load(Ordering::Relaxed))
}

/// 按 token 预算截断到最大可行前缀，并留下调用方指定的截断标注
///
/// 标注本身的 token 也计入 `budget`：否则「正好截到预算」再拼一段标注就会越界。
/// 返回值恒满足 `estimate_tokens(..) <= budget`。
///
/// **唯一实现**：链内正文裁剪（`chain_reply`）、小脑 state 裁剪（`dal::brain`）、
/// 入站上下文裁剪（`producer::inbound_filter`）共用本函数，只差标注文案——
/// 各调用点文案语义不同，故由调用方传入，不写死。
pub(crate) fn truncate_to_tokens(text: &str, budget: usize, suffix: &str) -> String {
    if estimate_tokens(text) <= budget {
        return text.to_string();
    }
    let body_budget = budget.saturating_sub(estimate_tokens(suffix));
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let prefix: String = chars[..mid].iter().collect();
        if estimate_tokens(&prefix) <= body_budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    // 预算连一个字符都装不下：只留标注，保证「有内容被截」这一事实可见
    if lo == 0 {
        return suffix.to_string();
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push_str(suffix);
    out
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_RATIO_MILLI, MAX_RATIO_MILLI, MIN_RATIO_MILLI, calibrate_from_response,
        chars_per_token, ema_ratio, estimate_tokens, tokens_with_ratio, truncate_to_tokens,
    };

    #[test]
    fn estimate_uses_calibrated_ratio() {
        assert_eq!(tokens_with_ratio(4_500, DEFAULT_RATIO_MILLI), 1_000);
        assert_eq!(tokens_with_ratio(4, DEFAULT_RATIO_MILLI), 1, "向上取整");
        assert_eq!(tokens_with_ratio(0, DEFAULT_RATIO_MILLI), 0);
        assert_eq!(tokens_with_ratio(10_000, 2_000), 5_000);
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn calibrate_moves_ratio_and_ignores_outliers() {
        let before = chars_per_token();
        calibrate_from_response(0, 100);
        calibrate_from_response(100, 0);
        calibrate_from_response(1_000, 100);
        assert_eq!(chars_per_token(), before, "过小样本不校准");
        // 极端异常比例会被区间过滤
        calibrate_from_response(1_000_000, 1);
        assert_eq!(chars_per_token(), before, "越界样本不污染");
        // EMA 纯函数：4.5 向 6.0 走 1/5 ⇒ 4.8；到达边界时被 clamp
        assert_eq!(ema_ratio(4_500, 6_000), 4_800);
        assert_eq!(ema_ratio(4_500, 100), 3_620);
        assert_eq!(ema_ratio(MIN_RATIO_MILLI, 100), MIN_RATIO_MILLI);
        assert_eq!(ema_ratio(MAX_RATIO_MILLI, 99_999), MAX_RATIO_MILLI);
    }

    #[test]
    fn truncate_keeps_within_budget_and_marks_cut() {
        let text = "中".repeat(100);
        let out = truncate_to_tokens(&text, 10, "…");
        assert!(estimate_tokens(&out) <= 10, "截断后必须满足预算");
        assert!(out.ends_with('…'), "必须留下截断标注");
    }

    #[test]
    fn short_text_is_returned_verbatim() {
        assert_eq!(truncate_to_tokens("短文本", 10, "…"), "短文本");
    }

    #[test]
    fn suffix_larger_than_budget_keeps_only_suffix() {
        assert_eq!(truncate_to_tokens(&"中".repeat(50), 0, "…"), "…");
    }
}
