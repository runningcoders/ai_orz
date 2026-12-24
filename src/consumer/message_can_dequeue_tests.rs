//! `MessageConsumer::can_dequeue_for` 的门禁判据单测。
//!
//! 这里只测纯判据（状态管理器 + 可选会话绑定由入参注入），不碰 ReflexHost 全局，
//! 避免启动真实 tick 会话；`ReflexContext::accepts` 的字段语义另有 context_tests 覆盖。

use super::*;
use crate::pkg::reflex::ReflexContext;

/// 每个用例用独立 agent_id，避免全局状态管理器里的状态互相污染。
fn agent(tag: &str) -> String {
    format!("__gate_test_{tag}")
}

fn cleanup(agent_id: &str) {
    AgentRuntimeStateManager::global().remove(agent_id);
}

#[test]
fn standard_idle_agent_is_allowed() {
    let id = agent("idle");
    cleanup(&id);
    assert!(MessageConsumer::can_dequeue_for(
        &id,
        Some("p1"),
        Some("t1"),
        &AgentRuntimeStateManager::global(),
        None,
    ));
    cleanup(&id);
}

#[test]
fn standard_busy_agent_is_blocked() {
    let id = agent("busy");
    cleanup(&id);
    AgentRuntimeStateManager::global().set_busy(&id, "m1", None, None);
    assert!(!MessageConsumer::can_dequeue_for(
        &id,
        None,
        None,
        &AgentRuntimeStateManager::global(),
        None,
    ));
    cleanup(&id);
}

#[test]
fn reflex_ignores_busy_state() {
    let id = agent("reflex_busy");
    cleanup(&id);
    AgentRuntimeStateManager::global().set_busy(&id, "m1", None, None);
    AgentRuntimeStateManager::global().enter_reflex(&id, Some("t1"), Some("p1"));
    let binding = ReflexContext::new("p1", "t1", "u1");
    assert!(MessageConsumer::can_dequeue_for(
        &id,
        Some("p1"),
        Some("t1"),
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));
    cleanup(&id);
}

#[test]
fn reflex_routes_foreign_context_to_standard_lane() {
    let id = agent("reflex_foreign");
    cleanup(&id);
    let binding = ReflexContext::new("p1", "t1", "u1");
    AgentRuntimeStateManager::global().enter_reflex(&id, None, None);

    // 别的上下文的消息不进反射通路，走常规通路；常规通路空闲 → 放行（道间并行）
    assert!(MessageConsumer::can_dequeue_for(
        &id,
        Some("p2"),
        Some("t1"),
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));
    assert!(MessageConsumer::can_dequeue_for(
        &id,
        Some("p1"),
        Some("t2"),
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));

    // 常规通路自己在忙时，常规通路的消息按常规槽门禁暂缓；反射上下文内的仍放行
    AgentRuntimeStateManager::global().set_busy(&id, "m-std", None, None);
    assert!(!MessageConsumer::can_dequeue_for(
        &id,
        Some("p2"),
        Some("t1"),
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));
    assert!(MessageConsumer::can_dequeue_for(
        &id,
        Some("p1"),
        Some("t1"),
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));
    cleanup(&id);
}

#[test]
fn reflex_allows_explicit_same_context_only() {
    let id = agent("reflex_same");
    cleanup(&id);
    AgentRuntimeStateManager::global().enter_reflex(&id, None, None);
    let binding = ReflexContext::new("p1", "t1", "u1");

    // 常规通路在忙时：只有显式匹配专注上下文的才走反射通路放行
    AgentRuntimeStateManager::global().set_busy(&id, "m-std", None, None);
    assert!(MessageConsumer::can_dequeue_for(
        &id,
        Some("p1"),
        Some("t1"),
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));
    // 未声明 / 空串不再命中专注（留在常规通路），常规通路忙时按常规门禁暂缓
    for (project, task) in [(None, None), (Some(""), Some(""))] {
        assert!(!MessageConsumer::can_dequeue_for(
            &id,
            project,
            task,
            &AgentRuntimeStateManager::global(),
            Some(&binding),
        ));
    }
    cleanup(&id);
}

#[test]
fn reflex_blocks_while_settling() {
    let id = agent("reflex_resting");
    cleanup(&id);
    AgentRuntimeStateManager::global().enter_reflex(&id, None, None);
    AgentRuntimeStateManager::global().set_resting(&id);
    let binding = ReflexContext::new("p1", "t1", "u1");

    // 沉淀是一次完整 LLM 会话（Resting）：旁路不和它并发，等沉淀结束自然继续。
    assert!(!MessageConsumer::can_dequeue_for(
        &id,
        None,
        None,
        &AgentRuntimeStateManager::global(),
        Some(&binding),
    ));
    cleanup(&id);
}

#[test]
fn empty_agent_id_is_always_allowed() {
    assert!(MessageConsumer::can_dequeue_for(
        "",
        Some("p2"),
        Some("t2"),
        &AgentRuntimeStateManager::global(),
        None,
    ));
}
