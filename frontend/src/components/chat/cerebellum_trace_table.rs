//! 小脑决策留痕的文案映射（实时事件流 / 轨迹面板共用）
//!
//! 这里只保留场景与降级原因的稳定词表；旧的思考轨迹卡片组件已随 `think_trace`
//! 面板一起下线，新轨迹用 `soma_trace` 的轮次 / 工具事件表达同一事实。

/// 小脑留痕 → 中文场景文案
///
/// 与 `think_traces_tab::scene_label`（思考场景）刻意分开：两套 scene 词表不同
/// （那边是 awaken/settle/compact，这边是 entry_gate/thinking_strength.* /
/// chain_reply），混用一个 match 会不断往里塞不相干的分支。
pub fn cerebellum_scene_label(scene: &str) -> &str {
    match scene {
        "bootstrap" => "装配检查",
        "entry_gate" => "入口门",
        "entry_pool" => "候选池",
        "chain_reply" => "链深收敛",
        "memory_relevance" => "记忆精选",
        "skill_relevance" => "技能精选",
        "inbox_relevance" => "收件箱相关性",
        "thinking_strength.awaken" => "强度·唤醒",
        "thinking_strength.intent" => "强度·意图",
        "thinking_strength.summary" => "强度·总结",
        "thinking_strength.compact" => "强度·压缩",
        "thinking_strength.settle" => "强度·沉淀",
        "reflex_decision" => "反射动作",
        // 词表只覆盖已知场景；新场景原样透出，不能被「其他」吞掉
        other => other,
    }
}

/// 平表里「降级」列的文案（`None` = 正常出结论）
pub fn degraded_label(degraded: Option<&str>) -> &str {
    match degraded {
        None => "-",
        Some("ceiling_forced") => "绝对天花板",
        Some("circuit_open") => "熔断开闸",
        Some("capacity_too_small") => "容量过小",
        Some("budget_exhausted") => "预算耗尽",
        Some("empty_input") => "空输入",
        Some("pool_fallback") => "池兜底",
        Some("timeout") => "超时",
        Some("transport") => "传输失败",
        // 后端 `DegradedReason::as_str()` 与强度场景的五种成因：不补齐词表，
        // 这些真实原因会全部塌成笼统的「降级」，排查时看不出是哪一环出的问题。
        Some("no_provider") => "无小脑",
        Some("disabled") => "已关闭",
        Some("no_user_message") => "无用户消息",
        Some("call_error") => "调用失败",
        Some("low_confidence") => "置信不足",
        Some("unsupported_answer") => "答案不符",
        Some("no_usable_answer") => "无可用答案",
        Some("no_answer") => "无答案",
        Some("bad_option") => "选项异常",
        Some("empty_requests") => "空请求",
        // 未知降级原因也要原样透出：列头已经标明「降级」，不必靠文案重复标注
        Some(other) => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_labels_cover_contract_values_used_by_backend() {
        assert_eq!(cerebellum_scene_label("bootstrap"), "装配检查");
        assert_eq!(cerebellum_scene_label("entry_gate"), "入口门");
        assert_eq!(cerebellum_scene_label("entry_pool"), "候选池");
        assert_eq!(cerebellum_scene_label("inbox_relevance"), "收件箱相关性");
        assert_eq!(cerebellum_scene_label("chain_reply"), "链深收敛");
        assert_eq!(
            cerebellum_scene_label("thinking_strength.intent"),
            "强度·意图"
        );
        assert_eq!(
            cerebellum_scene_label("unknown_scene"),
            "unknown_scene",
            "未知场景原样透出，不能在界面上消失"
        );
    }

    #[test]
    fn degraded_label_passes_through_unknown_reason() {
        assert_eq!(degraded_label(None), "-");
        assert_eq!(degraded_label(Some("circuit_open")), "熔断开闸");
        assert_eq!(
            degraded_label(Some("something_new")),
            "something_new",
            "未知原因原样透出，保留排障信息"
        );
    }
}
