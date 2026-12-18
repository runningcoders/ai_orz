//! 运行时状态 DTO 组装（runtime-status / runtime-list 共用）
//!
//! 单一转换点：把 `pkg` 层的通路快照（`LaneSnapshot`）转成 `common::api` 的
//! 展示结构（`RuntimeStatusResponse` + `lanes`）。两个 handler 共用，避免口径漂移。

use crate::pkg::agent_runtime_state::{
    LaneSnapshot, RuntimeStatusView, ThinkRuntimeSnapshot, ThinkStatus,
};
use common::api::{LaneRuntimeInfo, RuntimeStatusResponse, ThinkRuntimeInfo};
use common::enums::AgentRuntimeMode;

/// 思考运行时快照 → API 结构
pub(crate) fn think_info(snap: &ThinkRuntimeSnapshot) -> ThinkRuntimeInfo {
    ThinkRuntimeInfo {
        trace_id: snap.trace_id.clone(),
        scene: snap.scene.as_str().to_string(),
        round: snap.round,
        max_rounds: snap.max_rounds,
        tokens_input: snap.tokens_input,
        tokens_output: snap.tokens_output,
        total_tokens: snap.total_tokens,
        tool_call_count: snap.tool_call_count,
        status: match snap.status {
            ThinkStatus::Thinking => "thinking",
            ThinkStatus::Cancelled => "cancelled",
            ThinkStatus::Finished => "finished",
        }
        .to_string(),
        started_at: snap.started_at,
        last_updated_at: snap.last_updated_at,
    }
}

/// 单条通路快照 → API 结构（`primary` 标记是否注意力焦点所在通路）
pub(crate) fn lane_info(snap: &LaneSnapshot, focus: AgentRuntimeMode) -> LaneRuntimeInfo {
    LaneRuntimeInfo {
        lane: snap.lane.as_str().to_string(),
        primary: snap.lane == focus,
        state: snap.state.as_str().to_string(),
        current_message_id: snap.current_message_id.clone(),
        task_id: snap.task_id.clone(),
        project_id: snap.project_id.clone(),
        state_started_at: snap.state_started_at,
        context_length: snap.context_length,
        context_length_threshold: snap.context_length_threshold,
        think_runtime: snap.think_runtime.as_ref().map(think_info),
    }
}

/// 运行时总览 → `RuntimeStatusResponse`
///
/// 顶层字段一律取焦点通路（主路）快照；`lanes` 带出两条通路的完整运行态。
pub(crate) fn status_response(agent_id: &str, view: &RuntimeStatusView) -> RuntimeStatusResponse {
    let focus = view
        .lanes
        .iter()
        .find(|lane| lane.lane == view.focus)
        .or_else(|| view.lanes.first());
    let lanes: Vec<LaneRuntimeInfo> = view
        .lanes
        .iter()
        .map(|l| lane_info(l, view.focus))
        .collect();
    match focus {
        Some(snap) => RuntimeStatusResponse {
            agent_id: agent_id.to_string(),
            state: snap.state.as_str().to_string(),
            mode: view.focus.as_str().to_string(),
            current_message_id: snap.current_message_id.clone(),
            task_id: snap.task_id.clone(),
            project_id: snap.project_id.clone(),
            state_started_at: snap.state_started_at,
            think_runtime: snap.think_runtime.as_ref().map(think_info),
            lanes,
        },
        None => RuntimeStatusResponse {
            agent_id: agent_id.to_string(),
            state: "idle".to_string(),
            mode: view.focus.as_str().to_string(),
            lanes,
            ..Default::default()
        },
    }
}
