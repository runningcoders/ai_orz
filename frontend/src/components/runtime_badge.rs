//! Agent 运行时状态徽章（展示组件单一事实源）
//!
//! 所有 Agent 小卡片 / 列表项 / 信息页 / 运行时面板的状态徽章统一走这里，
//! 文案与配色由 `utils::agent_runtime` 提供；调用方不再自行拼 badge class。

use dioxus::prelude::*;

use crate::utils::agent_runtime::{
    runtime_state_badge, runtime_state_badge_i32, runtime_state_label, runtime_state_label_i32,
};

/// 按 i32 运行时状态码渲染徽章（`AgentListItem.runtime_state` / `GetAgentResponse.runtime_state`）
pub fn runtime_badge_i32(state: i32) -> Element {
    rsx! {
        span { class: runtime_state_badge_i32(state), "{runtime_state_label_i32(state)}" }
    }
}

/// 按字符串状态渲染徽章（runtime-status / lanes 的 `state`）
pub fn runtime_badge_str(state: &str) -> Element {
    rsx! {
        span { class: runtime_state_badge(state), "{runtime_state_label(state)}" }
    }
}
