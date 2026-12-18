//! `mode.rs` 的纯逻辑单测：进入反射模式时显式任务上下文的解析。
//!
//! 这里只测不依赖 DAL / ReflexHost 的纯函数；涉及绑定重绑的端到端行为由
//! 生产逻辑的幂等语义保证（见 `enter_reflex_impl` 注释）。

use super::{explicit_reflex_context, needs_mode_switch, review_ctx_for_agent};
use crate::pkg::reflex::context::ReflexContext;

#[test]
fn explicit_context_requires_both_fields() {
    // 两者齐全才算显式指定
    assert_eq!(
        explicit_reflex_context(Some("p1"), Some("t1")),
        Some(("p1", "t1"))
    );
    // 缺任一字段都按「未指定」处理，避免半绑定
    assert_eq!(explicit_reflex_context(Some("p1"), None), None);
    assert_eq!(explicit_reflex_context(None, Some("t1")), None);
    assert_eq!(explicit_reflex_context(None, None), None);
}

#[test]
fn explicit_context_rejects_empty_strings() {
    // 空串视为未指定（前端可能传空，不该污染产物归属）
    assert_eq!(explicit_reflex_context(Some(""), Some("t1")), None);
    assert_eq!(explicit_reflex_context(Some("p1"), Some("")), None);
    assert_eq!(explicit_reflex_context(Some(""), Some("")), None);
}

/// 退出复盘 ctx 同样必须带绑定里的 organization_id，保证复盘回复落库后刷新可见。
#[tokio::test]
async fn review_ctx_carries_binding_organization_id() {
    crate::pkg::storage::test_support::init_for_test().await;
    let binding = ReflexContext::new("p1", "t1", "u1").with_organization_id("org-1");
    let ctx = review_ctx_for_agent("agent-1", Some(&binding));
    assert_eq!(ctx.organization_id(), Some(&"org-1".to_string()));
    assert_eq!(ctx.user_id(), Some(&"u1".to_string()));

    let legacy = ReflexContext::new("p1", "t1", "u1");
    let ctx = review_ctx_for_agent("agent-1", Some(&legacy));
    assert_eq!(ctx.organization_id(), None);
}

#[test]
fn switch_required_only_for_already_reflex_and_different_target() {
    let binding = ReflexContext::new("p1", "t1", "u1");
    let same_target = Some(("p1", "t1"));

    // 未在 Reflex：直接进入，不需要切换流程
    assert!(!needs_mode_switch(same_target, false, Some(&binding)));
    // 无显式上下文（Agent 卡片 / 工具自切 / 深链重复进入）：幂等不重绑
    assert!(!needs_mode_switch(None, true, Some(&binding)));
    // 同一任务重复点击：幂等回显，不弹窗打扰
    assert!(!needs_mode_switch(same_target, true, Some(&binding)));

    // 已在 Reflex 且目标不同：必须提示用户先退出旧会话
    assert!(needs_mode_switch(Some(("p2", "t2")), true, Some(&binding)));
    // 仅项目或仅任务变化也算切换（半绑定由显式解析挡掉，这里只验判据）
    assert!(needs_mode_switch(Some(("p2", "t1")), true, Some(&binding)));
    assert!(needs_mode_switch(Some(("p1", "t2")), true, Some(&binding)));
    // 已在 Reflex 但当前无会话绑定：旧会话仍需先退出，不能直接绑新任务
    assert!(needs_mode_switch(same_target, true, None));
}
