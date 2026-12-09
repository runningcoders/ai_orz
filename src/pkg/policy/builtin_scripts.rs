//! 内置策略脚本源码：seed 写入 `policy_sets`（`kind='script'`）的初始版本。
//!
//! 每个引擎的判定**只**由这里的脚本表达；Rust 侧只负责：
//! - 把领域事实整理成脚本输入；
//! - 预计算脚本沙箱算不了的量（如 shell 的正则 / 子命令扫描）；
//! - 把脚本输出翻译回领域类型。
//!
//! 脚本契约统一为：
//!
//! ```text
//! fn evaluate(facts) -> Map | string | array<string>
//! ```
//!
//! 各引擎的输入 / 输出字段见对应常量文档。脚本跑在
//! [`crate::pkg::reflex::script`] 的沙箱里：无 IO / 网络 / 时间 / 随机，
//! 有操作数与容器大小上限；错误由引擎按各自的安全默认处理。

/// think_loop 退出裁决脚本名。
///
/// ⚠️ 与旧规则集 `think_exit` 刻意不同；统一 `builtin.` 前缀后，反射技能
/// `validate_reflex_script_id` 的前缀护栏也能自动阻止它被覆盖。
pub const THINK_EXIT_SCRIPT_NAME: &str = "builtin.think_exit.script";

/// think_loop 退出裁决脚本。
///
/// 顺序即优先级：用户取消 > Final 完成 > 上下文溢出 > 轮次上限 > 超时 >
/// 无进展 > token 预算 > LLM 错误预算。
///
/// 阈值 `0` = 未启用：与旧 `ThresholdPolicy` 的 `threshold > 0` 口径一致。
/// `max_rounds` 来自 Metrics，不做 0 禁用。
pub const THINK_EXIT_SCRIPT: &str = r#"
fn cfg(m, key) {
    if m.contains(key) { m[key] } else { 0 }
}

fn evaluate(m) {
    if m.user_cancel {
        return "user_cancel";
    }
    if m.output_kind == "final" {
        return "final_answer";
    }
    let context_overflow = cfg(m, "cfg.context_overflow");
    if context_overflow >= 1 && m.context_tokens >= context_overflow {
        return "context_overflow";
    }
    if m.round_number >= m.max_rounds {
        return "max_rounds";
    }
    let timeout_secs = cfg(m, "cfg.timeout_secs");
    if timeout_secs >= 1 && m.elapsed_secs >= timeout_secs {
        return "timeout";
    }
    if m.no_progress {
        return "no_progress";
    }
    let token_budget = cfg(m, "cfg.token_budget");
    if token_budget >= 1 && m.total_tokens >= token_budget {
        return "token_budget";
    }
    let llm_error_budget = cfg(m, "cfg.llm_error_budget");
    if llm_error_budget >= 1 && m.llm_consecutive_errors >= llm_error_budget {
        return "llm_error_budget";
    }
    ""
}
"#;
/// shell 拦截脚本名（策略配置中心 `policy_sets.name`）。
pub const SHELL_POLICY_SCRIPT_NAME: &str = "builtin.shell_policy.script";
/// 唤醒门闩脚本名。
pub const WAKE_GATE_SCRIPT_NAME: &str = "builtin.wake_gate.script";
/// Final 回发路由脚本名。
pub const MESSAGE_ROUTE_SCRIPT_NAME: &str = "builtin.message_route.script";
/// 记忆分流（压缩）脚本名。
pub const COMPACTION_SCRIPT_NAME: &str = "builtin.compaction.script";
/// 协作压力档位脚本名。
pub const COLLABORATION_PRESSURE_SCRIPT_NAME: &str = "builtin.collaboration_pressure.script";

/// shell 拦截脚本。
///
/// 输入（Rust 预计算，脚本只做优先级裁决）：
/// - `shell.catastrophic`：灾难级命令（`mkfs` / 直写块设备）
/// - `shell.outside_allowed`：工作目录不在 base_root 与附加白名单内
/// - `shell.identity_boundary`：工作目录越过用户树 / Agent 工作区边界
/// - `shell.destructive_fs`：宽泛目标递归删除
/// - `shell.git_mutating`：`git push/reset/clean`
/// - `shell.git_commit`：`git commit`
///
/// 输出：
/// - 阻断：`#{ action: "deny"|"confirm", rule, reason, audits: [] }`
/// - 放行：`#{ action: "none", rule: "", reason: "", audits: [#{rule, reason}] }`
///
/// 声明顺序即优先级：灾难级 Deny 恒在最前（双命中时 Deny 先上浮）。
pub const SHELL_POLICY_SCRIPT: &str = r#"
fn evaluate(f) {
    if f["shell.catastrophic"] {
        return #{ action: "deny", rule: "destructive_fs_catastrophic", reason: "Catastrophic filesystem operation (formatting or raw-write to a block device). Denied at source; cannot be unlocked by any approval.", audits: [] };
    }
    if f["shell.outside_allowed"] {
        return #{ action: "confirm", rule: "workspace_outside_allowed_paths", reason: "Working directory is not in allowed paths. Execution requires explicit user confirmation.", audits: [] };
    }
    if f["shell.identity_boundary"] {
        return #{ action: "confirm", rule: "workspace_identity_boundary", reason: "Working directory belongs to another user/agent workspace. You MUST STOP and ask the user for explicit confirmation before using it.", audits: [] };
    }
    if f["shell.destructive_fs"] {
        return #{ action: "confirm", rule: "destructive_fs", reason: "Command matches a broad-target destructive deletion pattern. Explicit user confirmation is required.", audits: [] };
    }
    let audits = [];
    if f["shell.git_mutating"] {
        audits.push(#{ rule: "git_mutating_ops_audit", reason: "git mutating subcommand (push/reset/clean) executed; interception removed by owner decision on 2026-11-07 - audit only." });
    }
    if f["shell.git_commit"] {
        audits.push(#{ rule: "git_commit_audit", reason: "git commit executed; task-scoped trailer is injected via commit-msg hook" });
    }
    #{ action: "none", rule: "", reason: "", audits: audits }
}
"#;

/// 唤醒门闩脚本。
///
/// 输入：`wake.task_status`（数值，缺省不填）、`wake.pending_dependencies`、
/// `wake.stale_dependencies`、`wake.wakeup_count`（缺统计数据时不填）、
/// `wake.max_wakeups`（0 = 未启用）。
///
/// 输出：`#{ skip: "<policy_id>" }`；`skip` 为空 = 放行。
/// 原因文案由 Rust 侧按 policy_id 生成（需要拼任务 id / 计数）。
pub const WAKE_GATE_SCRIPT: &str = r#"
fn evaluate(f) {
    if "wake.task_status" in f {
        let s = f["wake.task_status"];
        if s == 0 || s == 3 || s == 4 || s == 5 {
            return #{ skip: "task_terminal" };
        }
    }
    if "wake.pending_dependencies" in f && f["wake.pending_dependencies"].len > 0 {
        return #{ skip: "dependency_unmet" };
    }
    if "wake.stale_dependencies" in f && f["wake.stale_dependencies"].len > 0 {
        return #{ skip: "dependency_stale" };
    }
    if "wake.wakeup_count" in f {
        let max = f["wake.max_wakeups"];
        if max > 0 && f["wake.wakeup_count"] >= max {
            return #{ skip: "wakeup_budget_exhausted" };
        }
    }
    #{ skip: "" }
}
"#;

/// Final 回发路由脚本。
///
/// 无需回复哨兵是**协议硬护栏**，由 Rust 在进入脚本前判定（必须恒为最高优先级），
/// 脚本只处理其余来源 / 类型规则。
///
/// 输入：`route.from_role`、`route.from_id`、`route.agent_id`、
/// `route.message_type`、`route.raw_output`。
///
/// 输出：`#{ policy: "<id>", route: "peer"|"discard"|"deliver_root"|"none", reason: "<reason_id>" }`
/// （`reason_id` 由 Rust 映射回稳定的理由常量，避免脚本文案漂移）。
pub const MESSAGE_ROUTE_SCRIPT: &str = r#"
fn evaluate(f) {
    let mt = if "route.message_type" in f { f["route.message_type"] } else { -1 };
    let role = if "route.from_role" in f { f["route.from_role"] } else { -1 };
    let from_id = if "route.from_id" in f { f["route.from_id"] } else { "" };
    let agent_id = if "route.agent_id" in f { f["route.agent_id"] } else { "" };
    let same = from_id == agent_id;

    if mt == 14 {
        return #{ policy: "task_completed_notify", route: "discard", reason: "task_completed" };
    }
    if mt == 15 {
        return #{ policy: "task_pending_review_notify", route: "discard", reason: "task_pending_review" };
    }
    if mt == 9 && same {
        return #{ policy: "task_self_assignment", route: "deliver_root", reason: "" };
    }
    if mt == 9 {
        return #{ policy: "task_assignment_delivery", route: "peer", reason: "" };
    }
    if mt == 10 || mt == 11 || mt == 16 {
        return #{ policy: "owner_briefing", route: "deliver_root", reason: "" };
    }
    if role == 0 {
        return #{ policy: "user_origin", route: "peer", reason: "" };
    }
    if role == 2 {
        return #{ policy: "system_origin", route: "discard", reason: "system_origin" };
    }
    if same {
        return #{ policy: "self_trigger", route: "discard", reason: "self_trigger" };
    }
    if mt == 12 {
        return #{ policy: "agent_notify", route: "discard", reason: "agent_notify" };
    }
    #{ policy: "", route: "none", reason: "" }
}
"#;

/// 记忆分流（是否走 LLM 压缩）脚本。
///
/// 输入：`turn_tokens`、`rounds_used`、`tool_calls`、`tool_result_tokens`，
/// 以及配置阈值 `cfg.threshold_tokens`、`cfg.min_tool_tokens`、
/// `cfg.chain_min_rounds`、`cfg.chain_min_tool_calls`（0 = 该维度未启用）。
///
/// 输出：命中的策略 id 数组；空数组 = 走轻量原文记账。
pub const COMPACTION_SCRIPT: &str = r#"
fn evaluate(f) {
    let out = [];
    let threshold = if "cfg.threshold_tokens" in f { f["cfg.threshold_tokens"] } else { 0 };
    if threshold > 0 && f.turn_tokens >= threshold {
        out.push("compaction_threshold");
    }
    let min_rounds = if "cfg.chain_min_rounds" in f { f["cfg.chain_min_rounds"] } else { 0 };
    let min_tool_calls = if "cfg.chain_min_tool_calls" in f { f["cfg.chain_min_tool_calls"] } else { 0 };
    let min_tool_tokens = if "cfg.min_tool_tokens" in f { f["cfg.min_tool_tokens"] } else { 0 };
    let chain = (min_rounds > 0 && f.rounds_used >= min_rounds)
        || (min_tool_calls > 0 && f.tool_calls >= min_tool_calls)
        || (min_tool_tokens > 0 && f.tool_result_tokens >= min_tool_tokens);
    if chain {
        out.push("compaction_chain");
    }
    out
}
"#;

/// 协作压力档位脚本。
///
/// 输入：`collab.chain_depth`、`collab.window_depth`、`collab.fatigue`、
/// `collab.novelty_count`、`collab.recovery_count`、`collab.soft_fatigue`、
/// `collab.hard_fatigue`、`collab.hard_window_depth`。
///
/// 输出：`#{ policy_id, stage, action, condition, prompt_hint, recovery_hint }`。
/// `stage ∈ {fresh, recovered, pressured, exhausted}`，
/// `action ∈ {continue, nudge, escalate}`；文案与动作在同一行脚本里维护。
pub const COLLABORATION_PRESSURE_SCRIPT: &str = r#"
fn evaluate(f) {
    if f["collab.hard_fatigue"] > 0 && f["collab.fatigue"] >= f["collab.hard_fatigue"] {
        return #{
            policy_id: "pressure_fatigue_exhausted",
            stage: "exhausted",
            action: "escalate",
            condition: "fatigue >= hard_fatigue",
            prompt_hint: "协作已连续多轮无有效新信息、疲劳度触顶。本轮是本链最后一跳：Final 仍会作为**知会**完整送达来源方（对方不会再自动回发，框架也不会再唤醒你），请一次性给出可独立读懂的最终结论，不要期待下一轮，也不要把上一轮换个说法重发；若后续工作与来源 Agent 无关，让 Final 恰好只输出 NO_REPLY（那就不发知会）。",
            recovery_hint: "只有用户补充、工具/任务结果或新参与方注入才能开启新窗口；确需继续这段讨论，由一方主动重新发起新消息（新链从第 1 跳重新计数），而不是在旧链上回发。"
        };
    }
    if f["collab.hard_window_depth"] > 0 && f["collab.window_depth"] >= f["collab.hard_window_depth"] {
        return #{
            policy_id: "pressure_window_exhausted",
            stage: "exhausted",
            action: "escalate",
            condition: "window_depth >= hard_window_depth",
            prompt_hint: "连续无新信息窗口已达上限，本轮回发会**收口为知会**（本链最后一跳，结果照常送达对方）。请直接给出完整结论；若来源是 Agent 且后续无关，让 Final 恰好只输出 NO_REPLY。",
            recovery_hint: "回血会把连续窗口清零，因此带新信息的往返不会撞这条硬墙；收口后要续接，请主动发起新消息重新开链。"
        };
    }
    if f["collab.soft_fatigue"] > 0 && f["collab.fatigue"] >= f["collab.soft_fatigue"] {
        return #{
            policy_id: "pressure_nudge",
            stage: "pressured",
            action: "nudge",
            condition: "fatigue >= soft_fatigue",
            prompt_hint: "信息疲劳度偏高：连续往返尚未引入新信息。请优先给出结论或引入新事实，不要把上一轮换个说法再发一次；若来源是 Agent 且后续工作与来源 Agent 无关，让 Final 恰好只输出 NO_REPLY。",
            recovery_hint: "本轮若带来工具/任务结果或新参与方，疲劳度回血且连续窗口清零，协作可以合法继续；纯文本重复往返会继续累积疲劳度。"
        };
    }
    if f["collab.recovery_count"] > 0 {
        return #{
            policy_id: "pressure_recovered",
            stage: "recovered",
            action: "continue",
            condition: "recovery_count > 0",
            prompt_hint: "本轮已注入新信息，疲劳度回血、连续窗口重新计数，可以继续协作；但请只在确实有新结论或新事实时才回复。",
            recovery_hint: "已发生回血，当前连续窗口从 0 重新计数；再次进入纯文本往返会重新累积疲劳度。"
        };
    }
    #{
        policy_id: "pressure_fresh",
        stage: "fresh",
        action: "continue",
        condition: "fatigue < soft_fatigue && window_depth < hard_window_depth",
        prompt_hint: "协作链刚开始，正常回复即可；若来源是 Agent 且后续工作与来源 Agent 无关，让 Final 恰好只输出 NO_REPLY。",
        recovery_hint: "引入工具/任务结果、新参与方或用户输入会降低疲劳度并重置连续窗口，允许在硬墙之外继续协作。"
    }
}
"#;
