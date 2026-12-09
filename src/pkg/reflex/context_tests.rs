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
fn rejects_any_explicit_foreign_context() {
    let ctx = binding();
    assert!(!ctx.accepts(Some("proj-wechat"), Some("task-session")));
    assert!(!ctx.accepts(Some("proj-reflex"), Some("task-other")));
    assert!(!ctx.accepts(Some("proj-wechat"), None));
    assert!(!ctx.accepts(None, Some("task-other")));
}
