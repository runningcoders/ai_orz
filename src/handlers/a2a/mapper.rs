//! A2A v1.0 协议实体 ↔ ai_orz 内部实体转换
//!
//! 所有转换逻辑集中在此模块，domain 层不感知 A2A 概念。

use chrono::{SecondsFormat, Utc};
use common::api::a2a::{
    A2aArtifact, A2aMessage, A2aMessageRole, A2aPart, A2aTask, A2aTaskState, A2aTaskStatus,
};
use common::enums::ProjectStatus;

use crate::models::artifact::Artifact;
use crate::models::message::Message;

/// 将 ai_orz ProjectStatus 转为 A2A v1.0 TaskState
pub fn project_status_to_a2a_state(status: ProjectStatus) -> A2aTaskState {
    match status {
        ProjectStatus::InProgress => A2aTaskState::Working,
        ProjectStatus::Completed => A2aTaskState::Completed,
        ProjectStatus::Archived => A2aTaskState::Canceled,
        ProjectStatus::Deleted => A2aTaskState::Failed,
    }
}

/// 将 ai_orz Message 转为 A2A v1.0 Message
pub fn message_to_a2a(msg: &Message, task_id: &str) -> A2aMessage {
    use common::enums::MessageRole;
    let role = if msg.from_role() == MessageRole::User {
        A2aMessageRole::User
    } else {
        A2aMessageRole::Agent
    };

    A2aMessage {
        message_id: msg.po.id.clone(),
        role,
        parts: vec![A2aPart::text(msg.content())],
        context_id: None,
        task_id: Some(task_id.to_string()),
        metadata: None,
        extensions: vec![],
        reference_task_ids: vec![],
    }
}

/// 将 ai_orz Artifact 转为 A2A v1.0 Artifact
pub fn artifact_to_a2a(artifact: &Artifact) -> A2aArtifact {
    A2aArtifact {
        artifact_id: artifact.po.id.clone(),
        parts: vec![A2aPart::text(artifact.po.description.clone())],
        name: Some(artifact.po.name.clone()),
        description: None,
        metadata: None,
        extensions: vec![],
    }
}

/// 构建 A2A v1.0 Task
pub fn build_a2a_task(
    task_id: &str,
    project_status: ProjectStatus,
    messages: &[Message],
    artifacts: &[Artifact],
    context_id: Option<String>,
) -> A2aTask {
    let state = project_status_to_a2a_state(project_status);
    let history: Vec<A2aMessage> = messages
        .iter()
        .map(|m| {
            let mut msg = message_to_a2a(m, task_id);
            msg.context_id = context_id.clone();
            msg
        })
        .collect();
    let a2a_artifacts: Vec<A2aArtifact> = artifacts.iter().map(artifact_to_a2a).collect();

    A2aTask {
        id: task_id.to_string(),
        context_id,
        status: A2aTaskStatus {
            state,
            message: None,
            timestamp: Some(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
        },
        artifacts: a2a_artifacts,
        history,
        metadata: None,
    }
}

/// 从 A2A Message 提取文本内容（拼接所有 text part）
pub fn extract_text_from_a2a_message(msg: &A2aMessage) -> String {
    msg.parts
        .iter()
        .filter_map(A2aPart::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 从 A2A Task 提取结果文本
///
/// v1.0 规定任务结果以 Artifact 交付；同时兼容把结果放在 ROLE_AGENT 消息中的实现。
pub fn extract_text_from_a2a_task(task: &A2aTask) -> Option<String> {
    let mut texts: Vec<&str> = task
        .artifacts
        .iter()
        .flat_map(|a| a.parts.iter().filter_map(A2aPart::as_text))
        .collect();
    if texts.is_empty() {
        texts = task
            .history
            .iter()
            .filter(|m| m.role == A2aMessageRole::Agent)
            .flat_map(|m| m.parts.iter().filter_map(A2aPart::as_text))
            .collect();
    }
    (!texts.is_empty()).then(|| texts.join("\n"))
}
