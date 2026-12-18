use super::ReflexContext;

fn binding() -> ReflexContext {
    ReflexContext::new("proj-reflex", "task-session", "owner")
}

#[test]
fn accepts_unspecified_context_as_session_guidance() {
    let ctx = binding();
    assert!(ctx.accepts(None, None), "默认对话的游离消息归本会话");
    assert!(ctx.accepts(Some(""), Some("")), "空串等同未声明");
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
