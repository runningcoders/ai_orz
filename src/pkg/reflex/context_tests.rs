use super::ReflexContext;

fn binding() -> ReflexContext {
    ReflexContext::new("proj-reflex", "task-session", "owner")
}

#[test]
fn rejects_unspecified_context() {
    let ctx = binding();
    assert!(
        !ctx.accepts(None, None),
        "未声明上下文不属于专注会话，交由常规通路"
    );
    assert!(!ctx.accepts(Some(""), Some("")), "空串等同未声明，不命中");
    assert!(
        !ctx.accepts(Some("proj-reflex"), None),
        "缺 task 也不算专注上下文"
    );
    assert!(!ctx.accepts(None, Some("task-session")));
}

#[test]
fn accepts_same_project_and_task() {
    let ctx = binding();
    assert!(ctx.accepts(Some("proj-reflex"), Some("task-session")));
}

#[test]
fn with_organization_id_keeps_binding_fields() {
    let ctx = binding().with_organization_id("org-reflex");
    assert_eq!(ctx.project_id, "proj-reflex");
    assert_eq!(ctx.task_id, "task-session");
    assert_eq!(ctx.user_id, "owner");
    assert_eq!(ctx.organization_id, "org-reflex");
    // 默认构造不带组织，旧调用方不受影响
    assert!(binding().organization_id.is_empty());
}

#[test]
fn rejects_any_explicit_foreign_context() {
    let ctx = binding();
    assert!(!ctx.accepts(Some("proj-wechat"), Some("task-session")));
    assert!(!ctx.accepts(Some("proj-reflex"), Some("task-other")));
    assert!(!ctx.accepts(Some("proj-wechat"), None));
    assert!(!ctx.accepts(None, Some("task-other")));
}
