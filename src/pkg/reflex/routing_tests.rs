//! `routes_to_reflex` 判据单测：专注通路只接显式匹配绑定上下文的消息。
//!
//! 状态管理器用全局单例，每个用例分配独立 agent_id 并在结束时清理，避免相互污染。

use super::*;

fn agent(tag: &str) -> String {
    format!("__reflex_route_{tag}")
}

fn binding() -> ReflexContext {
    ReflexContext::new("proj-r", "task-r", "owner")
}

#[test]
fn standard_agent_never_routes_to_reflex() {
    let id = agent("standard");
    let states = AgentRuntimeStateManager::global();
    states.remove(&id);
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some("proj-r"),
        Some("task-r"),
        Some(&binding())
    ));
    states.remove(&id);
}

#[test]
fn reflex_routes_only_explicit_matching_context() {
    let id = agent("explicit_match");
    let states = AgentRuntimeStateManager::global();
    states.remove(&id);
    assert!(states.enter_reflex(&id, Some("task-r"), Some("proj-r")));
    let b = binding();
    // 两侧都显式携带且与绑定一致 → 命中
    assert!(routes_to_reflex(
        &states,
        &id,
        Some("proj-r"),
        Some("task-r"),
        Some(&b)
    ));
    // 缺任一侧都不算专注上下文
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some("proj-r"),
        None,
        Some(&b)
    ));
    assert!(!routes_to_reflex(
        &states,
        &id,
        None,
        Some("task-r"),
        Some(&b)
    ));
    // 未声明上下文：留在常规通路，不由绑定兜底
    assert!(!routes_to_reflex(&states, &id, None, None, Some(&b)));
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some(""),
        Some(""),
        Some(&b)
    ));
    // 别的上下文
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some("proj-other"),
        Some("task-r"),
        Some(&b)
    ));
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some("proj-r"),
        Some("task-other"),
        Some(&b)
    ));
    states.remove(&id);
}

#[test]
fn reflex_without_binding_does_not_route() {
    let id = agent("no_binding");
    let states = AgentRuntimeStateManager::global();
    states.remove(&id);
    assert!(states.enter_reflex(&id, Some("task-r"), Some("proj-r")));
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some("proj-r"),
        Some("task-r"),
        None
    ));
    states.remove(&id);
}

#[test]
fn resting_agent_does_not_route() {
    let id = agent("resting");
    let states = AgentRuntimeStateManager::global();
    states.remove(&id);
    assert!(states.enter_reflex(&id, Some("task-r"), Some("proj-r")));
    states.set_resting(&id);
    assert!(!routes_to_reflex(
        &states,
        &id,
        Some("proj-r"),
        Some("task-r"),
        Some(&binding())
    ));
    states.remove(&id);
}

#[test]
fn accepts_values_without_expectation_disables_filter() {
    // 调用方未给期望上下文（空/None）时不启用过滤；给了期望就必须显式相等。
    assert!(ReflexContext::accepts_values(
        None,
        None,
        Some("p"),
        Some("t")
    ));
    assert!(ReflexContext::accepts_values(
        Some(""),
        Some(""),
        None,
        None
    ));
    assert!(ReflexContext::accepts_values(
        Some("p"),
        Some("t"),
        Some("p"),
        Some("t")
    ));
    assert!(!ReflexContext::accepts_values(
        Some("p"),
        Some("t"),
        None,
        None
    ));
    assert!(!ReflexContext::accepts_values(
        Some("p"),
        Some("t"),
        Some("p"),
        None
    ));
}
