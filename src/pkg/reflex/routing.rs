//! 消息路由判据的唯一实现：一条消息是否归反射通路（焦点通路）处理。
//!
//! 三个调用点共用同一份判据，避免后续改路由时口径漂移：
//! - 强队列出队门禁：`MessageConsumer::can_dequeue_for`
//! - 消费端改道：`MessageConsumer::handle_agent_message`
//! - 快通道直投：`dal::message::reflex_shortcut_eligible`

use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::reflex::ReflexContext;
use common::enums::{AgentRuntimeMode, AgentRuntimeState};

/// 消息是否应路由到反射通路。
///
/// 判据（全部满足）：
/// 1. 非全局静默：常规通路不是 `Resting`（沉淀期间任何通路都不接活）；
/// 2. 注意力焦点在反射通路（`focus == Reflex`）；
/// 3. 存在会话绑定（`binding.is_some()`）；
/// 4. 消息**显式携带**并匹配该绑定上下文（`binding.accepts(project, task)`）。
///
/// 未声明上下文或声明了别的上下文的消息都不进反射通路，走常规通路（两条通路各管
/// 各的）；常规通路自己的 Busy/Resting 门禁由调用方判定。
pub fn routes_to_reflex(
    states: &AgentRuntimeStateManager,
    agent_id: &str,
    project_id: Option<&str>,
    task_id: Option<&str>,
    binding: Option<&ReflexContext>,
) -> bool {
    if states.get_state(agent_id) == AgentRuntimeState::Resting {
        return false;
    }
    if states.get_focus(agent_id) != AgentRuntimeMode::Reflex {
        return false;
    }
    binding.is_some_and(|b| b.accepts(project_id, task_id))
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
