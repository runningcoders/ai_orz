//! ExternalPromptBuilder 单元测试

use super::*;
use crate::models::agent::AgentPo;
use crate::models::cortex_types::ChatMessage;
use crate::models::file::FileMeta;
use crate::models::prompt_builder::PriorMessageScope;
use common::enums::{AgentStatus, AssigneeType, MessageRole, MessageType};

fn make_agent() -> Agent {
    let mut po = AgentPo::new(
        "外包工程师".to_string(),
        vec!["contractor".to_string()],
        "独立交付代码与文档".to_string(),
        vec![],
        "严谨、按验收标准交付".to_string(),
        String::new(),
        "u1".to_string(),
    );
    po.id = "agent-ext-001".to_string();
    po.status = AgentStatus::Onboarded;
    Agent::from_po(po)
}

fn make_message(content: &str) -> Message {
    Message::new_with_context(
        "msg-1".to_string(),
        Some("p1".to_string()),
        Some("t1".to_string()),
        "u1".to_string(),
        "agent-ext-001".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "u1".to_string(),
    )
}

fn make_project() -> Project {
    Project::new(
        "p1".to_string(),
        "示例项目".to_string(),
        "项目完整描述".to_string(),
        Some("协作流程正文".to_string()),
        Some("项目指导建议正文".to_string()),
        1,
        vec!["core".to_string()],
        "u1".to_string(),
        None,
        None,
        None,
        None,
        "u1".to_string(),
    )
}

fn make_task() -> Task {
    Task::new(
        "t1".to_string(),
        "完成接口改造".to_string(),
        "任务完整描述：改造所有端点并补单测".to_string(),
        5,
        vec!["backend".to_string()],
        None,
        None,
        None,
        vec!["t0".to_string()],
        "u1".to_string(),
        AssigneeType::Agent,
        "agent-ext-001".to_string(),
        Some("p1".to_string()),
        "u1".to_string(),
    )
    .with_acceptance_criteria("全量测试通过；给出变更清单")
}

fn make_builder() -> ExternalPromptBuilder {
    let mut builder = ExternalPromptBuilder::new();
    builder.current_trace_id("trace-ext-1");
    builder.system_prompt(&make_agent());
    builder.project_context(&make_project());
    builder.task_context(&make_task());
    builder.project_dir(Some(PathBuf::from("/data/projects/p1/workspace")));
    builder.agent_dir(Some(PathBuf::from("/data/users/u1/agents/agent-ext-001")));
    builder.agent_workspace_dir(Some(PathBuf::from(
        "/data/users/u1/agents/agent-ext-001/work",
    )));
    builder.task_dir(PathBuf::from(
        "/data/users/u1/agents/agent-ext-001/tasks/t1",
    ));
    builder.inputs_dir(PathBuf::from(
        "/data/users/u1/agents/agent-ext-001/tasks/t1/inputs",
    ));
    builder.input_refs(vec![
        (
            "需求.docx".to_string(),
            Some(PathBuf::from("/data/artifacts/projects/p1/art-1/需求.docx")),
        ),
        ("产物「旧方案」(ID: art-2)".to_string(), None),
    ]);
    builder.prior_messages(
        &["用户: 先看清楚旧接口".to_string()],
        PriorMessageScope::Chain,
        None,
    );
    builder.memory_recall(&["[m1] 上次改造踩坑记录".to_string()]);
    builder.retrieved_knowledge(&["[k1] 接口规范全文".to_string()]);
    builder.current_message(&make_message("请按任务书完成改造并交付产物"));
    builder
}

#[test]
fn builds_full_task_book_with_paths_and_no_internal_tool_guidance() {
    let prompt = make_builder().build();
    // 人设 / 项目 / 任务完整要求
    assert!(prompt.contains("外包工程师"));
    assert!(prompt.contains("项目完整描述"));
    assert!(prompt.contains("任务完整描述：改造所有端点并补单测"));
    assert!(prompt.contains("全量测试通过；给出变更清单"));
    // 消息 / 记忆 / 知识全文
    assert!(prompt.contains("用户: 先看清楚旧接口"));
    assert!(prompt.contains("[m1] 上次改造踩坑记录"));
    assert!(prompt.contains("[k1] 接口规范全文"));
    assert!(prompt.contains("请按任务书完成改造并交付产物"));
    // 路径化引导：确定路径直接给绝对路径，不确定路径引导自行查找
    assert!(prompt.contains("/data/projects/p1/workspace"));
    assert!(prompt.contains("/data/users/u1/agents/agent-ext-001/work"));
    assert!(prompt.contains("/data/users/u1/agents/agent-ext-001/tasks/t1"));
    assert!(prompt.contains("/data/artifacts/projects/p1/art-1/需求.docx"));
    assert!(prompt.contains("产物「旧方案」(ID: art-2)：未提供确定路径"));
    assert!(prompt.contains("框架不复制文件"));
    // 严禁内部工具/技能引导
    for forbidden in [
        "get_artifact",
        "get_skill",
        "read_file",
        "shell_exec",
        "send_message",
        "list_messages",
        "search_memory",
        "【神经技能】",
        "【已安装技能】",
    ] {
        assert!(!prompt.contains(forbidden), "不得出现内部引导 {forbidden}");
    }
}

#[test]
fn build_is_pure_and_single_flat_user_message() {
    let builder = make_builder();
    assert_eq!(builder.build(), builder.build());
    let messages = builder.build_initial_messages();
    assert_eq!(messages.len(), 1);
    assert!(matches!(messages[0], ChatMessage::User { .. }));
}

#[test]
fn prompt_template_replaces_system_user_and_prompt() {
    let mut builder = make_builder();
    builder.prompt_template = Some("SYS:{system}|USR:{user}".to_string());
    let prompt = builder.build();
    assert!(prompt.starts_with("SYS:"));
    assert!(prompt.contains("|USR:"));
    assert!(!prompt.contains("{prompt}"));
}

#[test]
fn prompt_template_reads_from_agent_po_without_brain() {
    let mut agent = make_agent();
    assert!(agent.brain.is_none());
    agent.po.set_external_config(ExternalAgentConfig::Cli {
        command: "codebuddy".to_string(),
        args: vec![],
        work_dir: "/tmp".to_string(),
        env: vec![],
        timeout_secs: 60,
        prompt_template: Some("外包任务：{prompt}".to_string()),
        options: Default::default(),
    });
    let mut builder = ExternalPromptBuilder::new();
    builder.system_prompt(&agent);
    let prompt = builder.build();
    assert!(prompt.starts_with("外包任务："));
    assert!(prompt.contains("【外包协作契约】"));
}
