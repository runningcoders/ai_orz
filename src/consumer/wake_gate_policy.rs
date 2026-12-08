//! 唤醒前置门闩策略（策略引擎的消息消费领域落地）
//!
//! 判定逻辑全部在策略配置中心的脚本里
//! （`policy_sets.name='builtin.wake_gate.script'`）；本文件只负责：
//! - 把查库得到的事实整理成脚本输入；
//! - 把脚本输出的 policy_id 翻译成可读原因与 [`WakeGateSkip`]。
//!
//! 为什么要有这一层：
//! 项目管理场景下 Owner 会把整张 DAG 一次性全部分派出去，后继任务的
//! TaskAssignment 会先于它的前置任务完成而到达。若无门闩，Agent 会被
//! 唤醒去做一个还轮不到它的任务 —— 纯资源浪费（LLM 往返 + 工具调用），
//! 且大概率产出错误的中间结果。门闩的处理详见 `TaskEventConsumer` 的
//! 依赖就绪补发：跳过不是丢弃，是把这次唤醒推迟到前置完成时重发。
//!
//! 适配器（`MessageConsumer::handle_agent_message`）负责把查库得到的
//! 事实填进 [`WakeGateInput`]，脚本本身零查库。
//!
//! ⚠️ 脚本缺失 / 运行出错 → 放行（`None`）并告警：宁可多唤醒一次，
//! 也不要静默吞掉任务。

use common::enums::TaskStatus;

use crate::models::events::{PolicyExecEvent, summary_from_metrics};
use crate::pkg::policy::Metrics;
use crate::pkg::policy::script_registry;

/// Metrics 键约定（入口统一填充）
pub mod keys {
    /// 任务状态（`TaskStatus::to_i32` 数值；未关联任务时不填）
    pub const TASK_STATUS: &str = "wake.task_status";
    /// 尚未完成的前置任务 id 列表（未就绪即阻塞）
    pub const PENDING_DEPS: &str = "wake.pending_dependencies";
    /// 已终结但非 Completed 的前置任务 id 列表（永不可能就绪）
    pub const STALE_DEPS: &str = "wake.stale_dependencies";
    /// 该 Agent 在该任务上已累计的唤醒次数
    pub const WAKEUP_COUNT: &str = "wake.wakeup_count";
    /// 单任务唤醒次数上限（Agent 级 `max_thinking_depth`；0 = 未启用）
    pub const MAX_WAKEUPS: &str = "wake.max_wakeups";
}

/// 门闩脚本在策略配置中心的名字。
pub const SCRIPT_NAME: &str = crate::pkg::policy::builtin_scripts::WAKE_GATE_SCRIPT_NAME;

/// 「已达单任务唤醒上限」策略 id（consumer 侧据此决定是否通知来源方）
pub const WAKEUP_BUDGET_POLICY_ID: &str = "wakeup_budget_exhausted";
/// 「前置依赖已失效」策略 id（consumer 侧据此把日志升级为 warn —— 这是死锁信号）
pub const STALE_DEPENDENCY_POLICY_ID: &str = "dependency_stale";

/// 唤醒跳过决策
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeGateSkip {
    /// 命中的策略 id（`WAKEUP_BUDGET_POLICY_ID` 等）
    pub policy_id: String,
    /// 跳过原因（人类可读，直接进日志）
    pub reason: String,
}

/// 唤醒门闩的判定输入（适配器查库后填充，策略侧零查询）
pub struct WakeGateInput {
    /// 消息关联的任务状态（普通对话消息为 `None`）
    pub task_status: Option<TaskStatus>,
    /// 尚未完成的前置任务 id
    pub pending_dependencies: Vec<String>,
    /// 已终结但非 Completed 的前置任务 id（撤销 / 归档）
    pub stale_dependencies: Vec<String>,
    /// 该 Agent 在该任务上已累计的唤醒次数（无统计数据时为 `None`）
    pub wakeup_count: Option<u64>,
    /// 单任务唤醒次数上限（0 = 未启用该护栏）
    pub max_wakeups: u64,
}

/// 按策略 id 生成可读原因（需要拼任务 id / 计数，所以留在 Rust）。
fn describe(policy_id: &str, metrics: &Metrics) -> String {
    match policy_id {
        "task_terminal" => format!(
            "task status is terminal (status={})",
            metrics.get_u64(keys::TASK_STATUS).unwrap_or_default()
        ),
        "dependency_unmet" => format!(
            "pending prerequisites: {}",
            metrics.get_str_list(keys::PENDING_DEPS).join(", ")
        ),
        STALE_DEPENDENCY_POLICY_ID => format!(
            "stale prerequisites (cancelled or archived, will never be satisfied): {}",
            metrics.get_str_list(keys::STALE_DEPS).join(", ")
        ),
        WAKEUP_BUDGET_POLICY_ID => format!(
            "wakeup budget exhausted for this task ({}/{})",
            metrics.get_u64(keys::WAKEUP_COUNT).unwrap_or(0),
            metrics.get_u64(keys::MAX_WAKEUPS).unwrap_or(0)
        ),
        other => format!("wake gate policy {other}"),
    }
}

fn metrics_of(input: &WakeGateInput) -> Metrics {
    let mut metrics = Metrics::new();
    if let Some(status) = input.task_status {
        metrics = metrics.with(keys::TASK_STATUS, status.to_i32() as u64);
    }
    if !input.pending_dependencies.is_empty() {
        metrics = metrics.with(keys::PENDING_DEPS, input.pending_dependencies.clone());
    }
    if !input.stale_dependencies.is_empty() {
        metrics = metrics.with(keys::STALE_DEPS, input.stale_dependencies.clone());
    }
    if let Some(count) = input.wakeup_count {
        metrics = metrics.with(keys::WAKEUP_COUNT, count);
    }
    metrics.with(keys::MAX_WAKEUPS, input.max_wakeups)
}

/// 判断本次消息是否应当跳过唤醒
///
/// 返回 `None` 表示放行（正常唤醒），返回 `Some(skip)` 表示应当跳过。
/// 判定顺序全部在 `builtin.wake_gate.script` 里：
///
/// | 场景 | 规则 | 理由 |
/// |------|------|------|
/// | 任务已完结 | `task_terminal` | 任务是一次性的，重复唤醒只会重做 |
/// | 前置未完成 | `dependency_unmet` | DAG 后继还没轮到，等前置完成时重发任务分配 |
/// | 前置已失效 | `dependency_stale` | 前置被撤销/归档，等待不会结束，需人工介入 |
/// | 唤醒预算耗尽 | `wakeup_budget_exhausted` | 单任务唤醒次数上限，防无限自唤醒 |
pub fn judge_wake_gate(input: WakeGateInput) -> Option<WakeGateSkip> {
    judge_wake_gate_with_event(input).0
}

/// 同 [`judge_wake_gate`]，额外返回一条 `PolicyExecEvent` 供调用方发布。
pub fn judge_wake_gate_with_event(input: WakeGateInput) -> (Option<WakeGateSkip>, PolicyExecEvent) {
    let metrics = metrics_of(&input);
    let facts = serde_json::to_value(metrics.to_facts()).unwrap_or(serde_json::Value::Null);
    let value = match script_registry::evaluate(SCRIPT_NAME, facts) {
        Ok(value) => value,
        Err(e) => {
            crate::sys_warn!("唤醒门闩脚本不可用，放行本次唤醒：{}", e);
            return (
                None,
                PolicyExecEvent::new(SCRIPT_NAME, summary_from_metrics(&metrics), "error", false)
                    .with_meta("script", 0, "[]"),
            );
        }
    };
    let policy_id = value
        .get("skip")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let hit = !policy_id.is_empty();
    let event = PolicyExecEvent::new(
        SCRIPT_NAME,
        summary_from_metrics(&metrics),
        if hit {
            policy_id.clone()
        } else {
            "none".to_string()
        },
        hit,
    )
    .with_meta("script", 0, "[]");
    if !hit {
        return (None, event);
    }
    let reason = describe(&policy_id, &metrics);
    (Some(WakeGateSkip { policy_id, reason }), event)
}

#[cfg(test)]
#[path = "wake_gate_policy_tests.rs"]
mod tests;
