//! 压力档位判定：**判据 + 行为动作 + 配套提示词 + 回血话术** 的单一真相
//!
//! 判定逻辑在策略配置中心的 `builtin.collaboration_pressure.script` 里：
//! 脚本按声明顺序返回第一个命中的档位（policy_id / stage / action / 提示词）。
//! 阈值来自 [`Metrics`]，所以改配置立刻生效，不需要重启缓存。
//!
//! 本文件只负责把脚本输出翻译成领域枚举与 [`StageOutcome`]。

use serde::Serialize;

use crate::models::events::{PolicyExecEvent, summary_from_metrics};
use crate::pkg::policy::Metrics;
use crate::pkg::policy::script_registry;

/// 脚本的兜底档位 id：脚本必然返回它，但它代表「未命中任何压力规则」，
/// 不能计入命中率（见 `docs/modules/04-对话与消息/A-设计/collaboration_pressure_design.md`）。
pub(super) const FALLBACK_POLICY_ID: &str = "pressure_fresh";

/// 压力档位（记录与提示词共用的语义标签）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PressureStage {
    /// 正常协作
    Fresh,
    /// 发生回血后的可续协作
    Recovered,
    /// 压力带：施压但未终止
    Pressured,
    /// 硬红线：本轮回发收口为知会（最后一跳）并升级给归属方
    Exhausted,
}

impl PressureStage {
    pub fn label(self) -> &'static str {
        match self {
            PressureStage::Fresh => "fresh",
            PressureStage::Recovered => "recovered",
            PressureStage::Pressured => "pressured",
            PressureStage::Exhausted => "exhausted",
        }
    }
}

/// 档位对应的行为动作（业务侧据此映射路由 / 循环控制，组件不感知具体协议）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PressureAction {
    /// 正常放行
    Continue,
    /// 放行但伴随提示词施压，让模型主动收敛
    Nudge,
    /// 升级：本轮回发**收口为知会**（最后一跳，信息照常送达）并通知归属方
    ///
    /// ⚠️ 不是「丢回包」也不是「照常回发」：前者让结论凭空消失，后者把乒乓推高一跳。
    /// 行为落点在 `message_route_policy::AutoReplyRoute::CloseChainAsNotify`，
    /// 文案必须同步说明「本轮仍会送达」，否则模型会以为发不出去。
    Escalate,
}

impl PressureAction {
    pub fn label(self) -> &'static str {
        match self {
            PressureAction::Continue => "continue",
            PressureAction::Nudge => "nudge",
            PressureAction::Escalate => "escalate",
        }
    }
}

/// 压力档位脚本在策略配置中心的名字。
pub const SCRIPT_NAME: &str =
    crate::pkg::policy::builtin_scripts::COLLABORATION_PRESSURE_SCRIPT_NAME;

/// 一次裁决的档位产出（父模块据此组装 [`super::PressureDecision`]）
pub(super) struct StageOutcome {
    pub stage: PressureStage,
    pub action: PressureAction,
    pub policy_id: String,
    pub condition_desc: String,
    pub prompt_hint: String,
    pub recovery_hint: String,
    pub policy_hits: Vec<String>,
}

fn field<'a>(value: &'a serde_json::Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
}

fn stage_of(label: &str) -> PressureStage {
    match label {
        "exhausted" => PressureStage::Exhausted,
        "pressured" => PressureStage::Pressured,
        "recovered" => PressureStage::Recovered,
        _ => PressureStage::Fresh,
    }
}

fn action_of(label: &str) -> PressureAction {
    match label {
        "escalate" => PressureAction::Escalate,
        "nudge" => PressureAction::Nudge,
        _ => PressureAction::Continue,
    }
}

/// 脚本不可用时的兜底档位：放行（宁可少施压，也不误收口）。
fn fallback_outcome() -> StageOutcome {
    StageOutcome {
        stage: PressureStage::Fresh,
        action: PressureAction::Continue,
        policy_id: FALLBACK_POLICY_ID.to_string(),
        condition_desc: "fatigue < soft_fatigue && window_depth < hard_window_depth".to_string(),
        prompt_hint: "协作链刚开始，正常回复即可；若来源是 Agent 且后续工作与来源 Agent 无关，让 Final 恰好只输出 NO_REPLY。".to_string(),
        recovery_hint: "引入工具/任务结果、新参与方或用户输入会降低疲劳度并重置连续窗口，允许在硬墙之外继续协作。".to_string(),
        policy_hits: Vec::new(),
    }
}

/// 跑脚本，取声明序最高的命中档位；缺失 / 出错按 Fresh 兜底并告警。
pub(super) fn judge_stage(metrics: &Metrics) -> StageOutcome {
    judge_stage_with_event(metrics).0
}

/// 同 [`judge_stage`]，额外产出执行事件供 async 调用方发布。
pub(super) fn judge_stage_with_event(metrics: &Metrics) -> (StageOutcome, PolicyExecEvent) {
    let facts = serde_json::to_value(metrics.to_facts()).unwrap_or(serde_json::Value::Null);
    let value = match script_registry::evaluate(SCRIPT_NAME, facts) {
        Ok(value) => value,
        Err(e) => {
            crate::sys_warn!("协作压力脚本不可用，按 Fresh 放行：{}", e);
            return (
                fallback_outcome(),
                PolicyExecEvent::new(SCRIPT_NAME, summary_from_metrics(metrics), "error", false)
                    .with_meta("script", 0, "[]"),
            );
        }
    };

    let policy_id = field(&value, "policy_id").to_string();
    // 兜底档位代表「未命中」：脚本总会返回它，不能按非空 id 记成命中。
    let hit = !policy_id.is_empty() && policy_id != FALLBACK_POLICY_ID;
    let event = PolicyExecEvent::new(
        SCRIPT_NAME,
        summary_from_metrics(metrics),
        if hit {
            policy_id.clone()
        } else {
            "none".to_string()
        },
        hit,
    )
    .with_meta("script", 0, "[]");
    let policy_hits = if hit {
        vec![policy_id.clone()]
    } else {
        Vec::new()
    };
    (
        StageOutcome {
            stage: stage_of(field(&value, "stage")),
            action: action_of(field(&value, "action")),
            policy_id,
            condition_desc: field(&value, "condition").to_string(),
            prompt_hint: field(&value, "prompt_hint").to_string(),
            recovery_hint: field(&value, "recovery_hint").to_string(),
            policy_hits,
        },
        event,
    )
}
