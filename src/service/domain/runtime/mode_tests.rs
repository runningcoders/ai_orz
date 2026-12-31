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
// ==================== P0-4 契约：runtime-status 顶层 == ReflexContext binding ====================

/// 建一条真实 agent 行（`enter_reflex_impl` 首行 `ensure_agent_exists` 会查它）
async fn seed_agent(ctx: &crate::pkg::RequestContext, name: &str) -> String {
    let po = crate::models::agent::AgentPo::new(
        name.to_string(),
        vec!["worker".to_string()],
        String::new(),
        Vec::new(),
        String::new(),
        "provider-test".to_string(),
        ctx.user_id()
            .cloned()
            .unwrap_or_else(|| "admin".to_string()),
    );
    let agent = crate::models::agent::Agent::from_po(po);
    let id = agent.po.id.clone();
    crate::service::dal::agent::dal()
        .create(ctx.clone(), &agent)
        .await
        .expect("seed agent");
    id
}

/// 契约：`enter_reflex(binding{P,T})` 之后，**前端现查的 runtime-status 顶层**
/// `project_id` / `task_id` 必须逐字等于路由判据采用的 `ReflexContext` binding，
/// 且 `routes_to_reflex` 对同一 `(P, T)` 判 true（两侧相等 ⇒ 展示与判据不会分叉）。
///
/// 断的是「求值源一致性」：顶层字段来自状态管理器焦点通路快照
/// （`runtime_dto::status_response`），路由判据来自 `ReflexHost` 绑定上下文；
/// 这条用例把两者钉在同一个 `(P, T)` 上，并附一条「不匹配上下文判 false」的反证，
/// 避免 `routes_to_reflex` 恒真让断言失去信息量。
#[sqlx::test]
async fn runtime_status_top_level_equals_reflex_binding_contract(pool: sqlx::sqlite::SqlitePool) {
    use crate::service::domain::runtime::mode::RuntimeModeOutcome;

    crate::pkg::request_context_test_support::init_service_for_test();
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    let agent_id = seed_agent(&ctx, "p04-contract-agent").await;

    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    manager.remove(&agent_id);

    let runtime = crate::service::domain::runtime::domain();
    let outcome = runtime
        .enter_reflex(
            ctx.clone(),
            &agent_id,
            Some("proj-p04"),
            Some("task-p04"),
            None,
        )
        .await
        .expect("enter_reflex 不该失败");
    assert_eq!(
        outcome,
        RuntimeModeOutcome::Entered,
        "前置：首次进入必须是 Entered"
    );

    let binding = crate::service::domain::runtime::soma_business::ReflexHost::global()
        .context(&agent_id)
        .expect("前置：enter_reflex 必须写入 ReflexContext binding");

    let view = runtime.get_runtime_status(&agent_id);
    let resp = crate::handlers::hr::agent::runtime_dto::status_response(&agent_id, &view);

    assert_eq!(resp.mode, "reflex", "前置：注意力焦点必须在 reflex");
    // ① 顶层 == 显式传入的 (P, T)
    assert_eq!(resp.project_id.as_deref(), Some("proj-p04"));
    assert_eq!(resp.task_id.as_deref(), Some("task-p04"));
    // ② 顶层 == ReflexContext binding（契约本体）
    assert_eq!(
        resp.project_id,
        Some(binding.project_id.clone()),
        "契约：runtime-status 顶层 project_id 必须等于 ReflexContext binding"
    );
    assert_eq!(
        resp.task_id,
        Some(binding.task_id.clone()),
        "契约：runtime-status 顶层 task_id 必须等于 ReflexContext binding"
    );
    // ③ 路由判据对同一 (P, T) 判 true
    assert!(
        crate::pkg::reflex::routing::routes_to_reflex(
            manager.as_ref(),
            &agent_id,
            Some(&binding.project_id),
            Some(&binding.task_id),
            Some(&binding),
        ),
        "契约：routes_to_reflex 必须对该 (P,T) 判 true（两侧相等）"
    );
    // 反证：别的上下文不得判 true（否则上面的 true 无信息量）
    assert!(
        !crate::pkg::reflex::routing::routes_to_reflex(
            manager.as_ref(),
            &agent_id,
            Some("proj-other"),
            Some("task-other"),
            Some(&binding),
        ),
        "反证：不匹配的上下文不得判 true"
    );

    crate::service::domain::runtime::soma_business::ReflexHost::global()
        .stop(&agent_id)
        .await;
    manager.remove(&agent_id);
}

/// 反例：换绑被拦下（`SwitchRequired`）与退出（`exit_reflex`）之后，顶层与
/// binding 仍保持一致、不漂移 —— 换绑被拦时两者都停在旧 `(P, T)`（不得漂到目标），
/// 退出后两者同为 `None`（不得残留旧上下文）。
#[sqlx::test]
async fn runtime_status_stays_aligned_with_binding_after_switch_required_and_exit(
    pool: sqlx::sqlite::SqlitePool,
) {
    use crate::service::domain::runtime::mode::RuntimeModeOutcome;

    crate::pkg::request_context_test_support::init_service_for_test();
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("admin", pool);
    let agent_id = seed_agent(&ctx, "p04-contract-agent-counter").await;

    let manager = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
    manager.remove(&agent_id);
    let host = crate::service::domain::runtime::soma_business::ReflexHost::global();

    let runtime = crate::service::domain::runtime::domain();
    let entered = runtime
        .enter_reflex(
            ctx.clone(),
            &agent_id,
            Some("proj-p04"),
            Some("task-p04"),
            None,
        )
        .await
        .expect("enter_reflex 不该失败");
    assert_eq!(entered, RuntimeModeOutcome::Entered);

    // 反例一：换绑被拦下（SwitchRequired）→ 顶层仍 == binding == 旧 (P, T)，不漂移到目标
    let switched = runtime
        .enter_reflex(
            ctx.clone(),
            &agent_id,
            Some("proj-other"),
            Some("task-other"),
            None,
        )
        .await
        .expect("冲突是 outcome，不是错误");
    assert!(
        matches!(switched, RuntimeModeOutcome::SwitchRequired(_)),
        "前置：已在 Reflex + 显式不同任务必须返 SwitchRequired"
    );

    let binding = host.context(&agent_id).expect("冲突后会话绑定必须仍在");
    let view = runtime.get_runtime_status(&agent_id);
    let resp = crate::handlers::hr::agent::runtime_dto::status_response(&agent_id, &view);
    assert_eq!(
        (resp.project_id.clone(), resp.task_id.clone()),
        (
            Some(binding.project_id.clone()),
            Some(binding.task_id.clone())
        ),
        "换绑被拦下后：顶层必须仍等于 binding，不得漂移到目标上下文"
    );
    assert_eq!(resp.project_id.as_deref(), Some("proj-p04"));
    assert_eq!(resp.task_id.as_deref(), Some("task-p04"));

    // 反例二：退出（exit_reflex）→ 绑定清空，顶层随之清空（不得残留旧上下文）
    let exited = runtime
        .exit_reflex(ctx.clone(), &agent_id)
        .await
        .expect("exit_reflex 不该失败");
    assert_eq!(exited, RuntimeModeOutcome::Exited);

    assert!(
        host.context(&agent_id).is_none(),
        "退出后 ReflexContext 绑定必须清除"
    );
    let view = runtime.get_runtime_status(&agent_id);
    let resp = crate::handlers::hr::agent::runtime_dto::status_response(&agent_id, &view);
    assert_eq!(
        (resp.project_id, resp.task_id),
        (None, None),
        "退出后顶层不得残留旧 project_id/task_id（与 binding 同为 None）"
    );
    assert_eq!(resp.mode, "standard");

    manager.remove(&agent_id);
}
