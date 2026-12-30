use super::*;
use crate::models::message::{Message, MessagePo};
use common::enums::{MessageRole, MessageType};

fn msg(id: &str, role: MessageRole, from_id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        from_id: from_id.to_string(),
        to_id: "agent-1".to_string(),
        from_role: role,
        ..Default::default()
    })
}

#[test]
fn profile_user_prefers_sender_for_user_and_root_for_agents() {
    assert_eq!(
        resolve_profile_user_id(MessageRole::User, "user-9", Some("root-1")),
        Some("user-9".to_string())
    );
    assert_eq!(
        resolve_profile_user_id(MessageRole::Agent, "agent-a", Some("root-1")),
        Some("root-1".to_string())
    );
    assert_eq!(
        resolve_profile_user_id(MessageRole::System, "cron", None),
        None
    );
}

#[test]
fn owner_user_falls_back_to_sender_only_for_user_messages() {
    let mut user_msg = msg("m1", MessageRole::User, "user-9");
    assert_eq!(resolve_owner_user_id(&user_msg), Some("user-9".to_string()));
    user_msg.po.root_user_id = "root-1".to_string();
    assert_eq!(resolve_owner_user_id(&user_msg), Some("root-1".to_string()));
    let agent_msg = msg("m2", MessageRole::Agent, "agent-a");
    assert_eq!(resolve_owner_user_id(&agent_msg), None);
}

#[test]
fn novelty_marks_tool_results_and_new_participants() {
    let mut seen = HashSet::new();
    let mut text = msg("m1", MessageRole::Agent, "agent-a");
    text.po.message_type = MessageType::Text;
    assert_eq!(classify_chain_novelty(&text, &mut seen), Novelty::None);

    let mut second = msg("m2", MessageRole::Agent, "agent-b");
    second.po.message_type = MessageType::Text;
    assert_eq!(classify_chain_novelty(&second, &mut seen), Novelty::None);

    let mut third = msg("m3", MessageRole::Agent, "agent-c");
    third.po.message_type = MessageType::Text;
    assert_eq!(
        classify_chain_novelty(&third, &mut seen),
        Novelty::NewParticipant
    );

    let mut tool_result = msg("m4", MessageRole::Agent, "agent-a");
    tool_result.po.message_type = MessageType::ToolCallResult;
    assert_eq!(
        classify_chain_novelty(&tool_result, &mut seen),
        Novelty::ToolResult
    );

    let mut task_completed = msg("m5", MessageRole::Agent, "agent-a");
    task_completed.po.message_type = MessageType::TaskCompleted;
    assert_eq!(
        classify_chain_novelty(&task_completed, &mut seen),
        Novelty::None
    );
}

#[test]
fn chain_boundary_is_agent_notify() {
    let mut notify = msg("m1", MessageRole::Agent, "agent-a");
    notify.po.message_type = MessageType::AgentNotify;
    assert!(is_chain_boundary(&notify));
    assert!(!is_chain_boundary(&msg(
        "m2",
        MessageRole::Agent,
        "agent-a"
    )));
    assert_eq!(chain_type_label(MessageType::AgentNotify), "知会");
}

/// `RuntimeTurnContext::resolve` 的查库路径：消息的 `project_id` / `task_id` → 项目 / 任务上下文。
///
/// 这是 `RuntimeThinkContext::open` → `ThinkingOptions.with_project/with_task` → Prompt
/// 区块【项目上下文】/【任务上下文】的上游（此前只有纯函数单测，无 DB 路径覆盖）。
#[sqlx::test]
async fn resolve_loads_project_and_task_from_message_scope(pool: sqlx::SqlitePool) {
    use crate::service::domain::runtime::soma_business::context::TurnContextProvider;

    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-turn-ctx", pool);

    let project = crate::service::domain::project::domain()
        .project_manage()
        .create(
            ctx.clone(),
            "Turn Context Project".to_string(),
            "项目描述：turn_context 解析".to_string(),
            1,
            vec![],
            None,
            "root-turn-ctx".to_string(),
            "user-turn-ctx".to_string(),
        )
        .await
        .expect("应能创建测试项目");
    let task = crate::service::domain::project::domain()
        .task_manage()
        .create(
            ctx.clone(),
            "Turn Context Task".to_string(),
            "任务描述：turn_context 解析".to_string(),
            1,
            vec![],
            "root-turn-ctx".to_string(),
            common::enums::AssigneeType::Agent,
            "agent-1".to_string(),
            Some(project.po.id.clone()),
            "user-turn-ctx".to_string(),
        )
        .await
        .expect("应能创建测试任务");

    let scoped = Message::from_po(MessagePo {
        id: "m-scoped".to_string(),
        project_id: Some(project.po.id.clone()),
        task_id: Some(task.po.id.clone()),
        from_id: "user-turn-ctx".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        message_type: MessageType::Text,
        root_user_id: "root-turn-ctx".to_string(),
        ..Default::default()
    });
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    let turn = RuntimeTurnContext::new()
        .resolve(&run, &scoped)
        .await
        .expect("project/task 解析不应报错");
    assert_eq!(
        turn.project.as_ref().map(|p| p.po.id.as_str()),
        Some(project.po.id.as_str()),
        "消息 project_id 应解析出项目上下文"
    );
    assert_eq!(
        turn.task.as_ref().map(|t| t.po.id.as_str()),
        Some(task.po.id.as_str()),
        "消息 task_id 应解析出任务上下文"
    );
    assert_eq!(turn.root_user_id.as_deref(), Some("root-turn-ctx"));

    // 反例：消息未挂 project/task → 上下文为空（不报错、不阻断思考）
    let unscoped = Message::from_po(MessagePo {
        id: "m-unscoped".to_string(),
        from_id: "user-turn-ctx".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        message_type: MessageType::Text,
        ..Default::default()
    });
    let turn = RuntimeTurnContext::new()
        .resolve(&run, &unscoped)
        .await
        .expect("缺 project/task 也应成功返回");
    assert!(turn.project.is_none(), "无 project_id 时不应有项目上下文");
    assert!(turn.task.is_none(), "无 task_id 时不应有任务上下文");
}
