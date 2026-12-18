//! Agent 运行时展示口径（单一事实源）
//!
//! 所有 Agent 小卡片、信息页、运行时面板、状态条、节点图统一从这里取：
//! - 状态码 ↔ 状态键（`idle` / `busy` / `resting`）
//! - 状态文案 / 徽章 class / 文字色 / 圆点色 / 节点色
//! - 思考场景文案、通路（lane）文案与说明
//! - 主路 / 旁路判定与轮询条件
//!
//! 展示层禁止再按字符串或 i32 各写一份 match：之前同一个 `busy` 在不同页面
//! 同时出现「忙碌 / 思考中」以及红 / 琥珀两套徽章，就是分散映射漂移的典型。

use common::api::{LaneRuntimeInfo, RuntimeStatusResponse};
use common::enums::AgentRuntimeState;

/// i32 运行时状态码 → 状态键（兼容列表 DTO 的 `runtime_state: i32`）
///
/// 单一事实源：字符串由 `AgentRuntimeState::as_str` 提供，
/// 未知编码统一返回 "unknown"（不伪装成 Idle）。
pub fn runtime_state_key(code: i32) -> &'static str {
    AgentRuntimeState::from_i32_opt(code)
        .map(|s| s.as_str())
        .unwrap_or("unknown")
}

/// 状态键 → i32 运行时状态码（兼容旧 DTO 的 i32 字段）
///
/// 未知字符串返回 -1，与 `runtime_state_key` 的 "unknown" 对称。
pub fn runtime_state_code(state: &str) -> i32 {
    AgentRuntimeState::from_str_opt(state)
        .map(|s| s.to_i32())
        .unwrap_or(-1)
}

/// i32 状态码是否命中某个状态键（HUD 过滤等场景）
pub fn runtime_state_matches(code: i32, key: &str) -> bool {
    runtime_state_key(code) == key
}

/// 运行时状态中文文案（字符串态）
pub fn runtime_state_label(state: &str) -> &'static str {
    match state {
        "idle" => "空闲",
        "busy" => "思考中",
        "resting" => "休息中",
        _ => "未知",
    }
}

/// 运行时状态中文文案（i32 态）
pub fn runtime_state_label_i32(code: i32) -> &'static str {
    runtime_state_label(runtime_state_key(code))
}

/// 运行时状态徽章完整 class（直接放进 `class`）
///
/// 语义：空闲=success(绿) / 休息中=neutral(灰) / 思考中=warning(琥珀，≠异常) / 未知=ghost。
pub fn runtime_state_badge(state: &str) -> &'static str {
    match state {
        "idle" => "badge hud-badge badge-sm badge-success",
        "resting" => "badge hud-badge badge-sm badge-neutral",
        "busy" => "badge hud-badge badge-sm badge-warning",
        _ => "badge hud-badge badge-sm badge-ghost",
    }
}

/// 运行时状态徽章完整 class（i32 态）
pub fn runtime_state_badge_i32(code: i32) -> &'static str {
    runtime_state_badge(runtime_state_key(code))
}

/// 状态文字语义色 class（与徽章同色系）
pub fn runtime_state_text_class(state: &str) -> &'static str {
    match state {
        "idle" => "text-success",
        "busy" => "text-warning",
        "resting" => "text-base-content/60",
        _ => "text-base-content/40",
    }
}

/// 状态圆点色 class（HUD 顶部状态条等）
pub fn runtime_state_dot_class(state: &str) -> &'static str {
    match state {
        "idle" => "bg-success",
        "busy" => "bg-warning",
        "resting" => "bg-neutral",
        _ => "bg-base-content/30",
    }
}

/// 状态节点色（Canvas 关系图等，与徽章同语义色系）
pub fn runtime_state_color(state: &str) -> &'static str {
    match state {
        "idle" => "#10b981",
        "resting" => "#6b7280",
        "busy" => "#f59e0b",
        _ => "#9ca3af",
    }
}

/// 状态节点色（i32 态）
pub fn runtime_state_color_i32(code: i32) -> &'static str {
    runtime_state_color(runtime_state_key(code))
}

/// 置底状态气泡文案：Busy（思考中）> Resting（休息中）> 刚发送等待回复 > 不显示。
///
/// 对话页与工作台 dock 共用同一口径；`owner_matches` 归属校验由调用方负责。
pub fn agent_status_line(awaiting_reply: bool, state: i32) -> Option<&'static str> {
    match runtime_state_key(state) {
        "busy" => Some("正在思考中…"),
        "resting" => Some("正在休息，恢复精力…"),
        _ if awaiting_reply => Some("正在等待回复…"),
        _ => None,
    }
}

/// 思考场景 → 中文文案（未知场景原样透出，避免新场景在界面上彻底消失）
pub fn scene_label(scene: &str) -> &str {
    match scene {
        "awaken" => "唤醒",
        "settle" => "沉淀",
        "summary" => "总结",
        "compact" => "压缩",
        "intent-analyze" => "意图分析",
        "reflex" => "专注",
        "" => "待命",
        other => other,
    }
}

/// 信息通路名称（用户侧文案：专注模式对应 `reflex` 通路）
pub fn lane_label(lane: &str) -> &'static str {
    match lane {
        "standard" => "常规通路",
        "reflex" => "专注通路",
        _ => "未知通路",
    }
}

/// 信息通路一句话说明
pub fn lane_title(lane: &str) -> &'static str {
    match lane {
        "standard" => "常规通路 · 消息与任务对话",
        "reflex" => "专注通路 · 沉浸式专注 / 实时交互",
        _ => "未知通路",
    }
}

/// 旁路是否「值得展示」：在跑、有思考快照，或仍挂着上下文（收尾中）
pub fn lane_is_active(lane: &LaneRuntimeInfo) -> bool {
    lane.state != "idle"
        || lane.think_runtime.is_some()
        || lane.task_id.is_some()
        || lane.project_id.is_some()
        || lane.current_message_id.is_some()
}

/// 取主路（注意力焦点）快照：优先 `lanes` 里 `primary=true` 的那条；
/// 旧版服务端未下发 lanes 时用顶层字段兜底合成一条，保证渲染不空。
pub fn focus_lane_of(status: &RuntimeStatusResponse) -> LaneRuntimeInfo {
    status
        .lanes
        .iter()
        .find(|l| l.primary)
        .cloned()
        .unwrap_or_else(|| LaneRuntimeInfo {
            lane: status.mode.clone(),
            primary: true,
            state: status.state.clone(),
            current_message_id: status.current_message_id.clone(),
            task_id: status.task_id.clone(),
            project_id: status.project_id.clone(),
            state_started_at: status.state_started_at,
            think_runtime: status.think_runtime.clone(),
            ..Default::default()
        })
}

/// 注意力之外、仍在活动的旁路（只读展示用）
pub fn side_lanes_of(status: &RuntimeStatusResponse) -> Vec<LaneRuntimeInfo> {
    status
        .lanes
        .iter()
        .filter(|l| !l.primary && lane_is_active(l))
        .cloned()
        .collect()
}

/// 是否存在任一条通路在思考（轮询频率判定：主路与旁路都算）
pub fn any_lane_busy(status: &RuntimeStatusResponse) -> bool {
    status.state == "busy"
        || status
            .lanes
            .iter()
            .any(|l| l.state == "busy" || l.think_runtime.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_state_mapping_is_single_source_for_code_and_key() {
        for (code, key, label, badge_fragment) in [
            (0, "idle", "空闲", "badge-success"),
            (1, "resting", "休息中", "badge-neutral"),
            (2, "busy", "思考中", "badge-warning"),
        ] {
            assert_eq!(runtime_state_key(code), key);
            assert_eq!(runtime_state_code(key), code);
            assert_eq!(runtime_state_label(key), label);
            assert_eq!(runtime_state_label_i32(code), label);
            assert!(runtime_state_badge(key).contains(badge_fragment));
            assert_eq!(runtime_state_badge_i32(code), runtime_state_badge(key));
            assert!(runtime_state_matches(code, key));
        }
        assert_eq!(runtime_state_label("unknown"), "未知");
        assert_eq!(
            runtime_state_badge("unknown"),
            "badge hud-badge badge-sm badge-ghost"
        );
        assert_eq!(runtime_state_code("unknown"), -1);
    }

    #[test]
    fn scene_and_lane_labels_are_shared() {
        assert_eq!(scene_label("awaken"), "唤醒");
        assert_eq!(scene_label("settle"), "沉淀");
        assert_eq!(scene_label("summary"), "总结");
        assert_eq!(scene_label("compact"), "压缩");
        assert_eq!(scene_label("intent-analyze"), "意图分析");
        assert_eq!(scene_label("reflex"), "专注");
        assert_eq!(scene_label(""), "待命");
        assert_eq!(scene_label("new-scene"), "new-scene");

        assert_eq!(lane_label("standard"), "常规通路");
        assert_eq!(lane_label("reflex"), "专注通路");
        assert!(lane_title("reflex").contains("专注通路"));
        assert_eq!(lane_label("other"), "未知通路");
    }

    #[test]
    fn focus_and_side_lanes_follow_attention() {
        let status = RuntimeStatusResponse {
            agent_id: "a".to_string(),
            state: "idle".to_string(),
            mode: "reflex".to_string(),
            lanes: vec![
                LaneRuntimeInfo {
                    lane: "standard".to_string(),
                    primary: false,
                    state: "busy".to_string(),
                    current_message_id: Some("m-1".to_string()),
                    ..Default::default()
                },
                LaneRuntimeInfo {
                    lane: "reflex".to_string(),
                    primary: true,
                    state: "idle".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let focus = focus_lane_of(&status);
        assert_eq!(focus.lane, "reflex");
        assert!(focus.primary);
        let sides = side_lanes_of(&status);
        assert_eq!(sides.len(), 1);
        assert_eq!(sides[0].lane, "standard");
        assert!(any_lane_busy(&status));
    }

    #[test]
    fn focus_falls_back_when_backend_has_no_lanes() {
        let status = RuntimeStatusResponse {
            agent_id: "a".to_string(),
            state: "busy".to_string(),
            mode: "standard".to_string(),
            task_id: Some("t-1".to_string()),
            ..Default::default()
        };
        let focus = focus_lane_of(&status);
        assert_eq!(focus.lane, "standard");
        assert_eq!(focus.state, "busy");
        assert_eq!(focus.task_id.as_deref(), Some("t-1"));
        assert!(focus.primary);
        assert!(side_lanes_of(&status).is_empty());
        assert!(any_lane_busy(&status));
    }
}
