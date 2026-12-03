//! 技能变更事件：创建 / 更新（含单文件更新）/ 删除。
//!
//! 技能域是唯一生产者；消费方按 `category` / `file_name` 过滤自己关心的变更
//! （例如反射技能协议更新 → 重编译产物），技能域不需要知道谁在听。
//!
//! 事件只带**定位信息**，不带文件正文：正文由消费方按需从技能存储读取。

use crate::models::skill::SkillPo;
use crate::pkg::aop::Event;
use common::constants::utils::current_timestamp_ms;
use common::enums::EventTopic;
use common::id::TimeId;
use serde::{Deserialize, Serialize};

/// 技能变更类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillChange {
    Created,
    Updated,
    Deleted,
}

/// 技能变更事件（`skill.created` / `skill.updated`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillEvent {
    pub event_id: String,
    pub skill_id: String,
    pub name: String,
    pub category: String,
    /// 归属 Agent（Agent 工具链路写入时有值；管理面用户写入时为空）
    #[serde(default)]
    pub agent_id: Option<String>,
    /// 任务上下文：消费方据它定位反射产物
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    /// 本次变更涉及的文件名；创建 / 纯元数据更新为 None。
    /// 批量更新若带了反射协议文件，则为 `game.protocol.json`。
    #[serde(default)]
    pub file_name: Option<String>,
    pub change: SkillChange,
    pub created_at: i64,
}

impl SkillEvent {
    /// 从技能元数据构造事件；归属上下文由生产方用 [`Self::with_scope`] 补齐。
    ///
    /// models 层不依赖 `RequestContext`，避免模型反向依赖 pkg。
    pub fn new(skill: &SkillPo, change: SkillChange, file_name: Option<&str>) -> Self {
        Self {
            event_id: TimeId::generate().to_string(),
            skill_id: skill.id.clone(),
            name: skill.name.clone(),
            category: skill.category.clone(),
            agent_id: None,
            project_id: None,
            task_id: None,
            file_name: file_name.map(str::to_string),
            change,
            created_at: current_timestamp_ms(),
        }
    }

    /// 补归属上下文：Agent 调用时用于消费方定位反射产物。
    pub fn with_scope(
        mut self,
        agent_id: Option<String>,
        project_id: Option<String>,
        task_id: Option<String>,
    ) -> Self {
        self.agent_id = agent_id;
        self.project_id = project_id;
        self.task_id = task_id;
        self
    }
}

impl Event for SkillEvent {
    fn kind(&self) -> EventTopic {
        match self.change {
            SkillChange::Created => EventTopic::SkillCreated,
            SkillChange::Updated => EventTopic::SkillUpdated,
            SkillChange::Deleted => EventTopic::SkillDeleted,
        }
    }

    fn id(&self) -> &str {
        &self.event_id
    }

    /// 有 Agent 归属时按 Agent 串行（一次技能变更可能触发同一 Agent 的产物重编译，
    /// 串行可避免并发读同一份工作区）；管理面写入按技能 ID 串行。
    fn order_key(&self) -> &str {
        self.agent_id.as_deref().unwrap_or(&self.skill_id)
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn po() -> SkillPo {
        SkillPo {
            id: "skill-1".to_string(),
            name: "bomberman".to_string(),
            category: "reflex_manual".to_string(),
            author_id: "agent-1".to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn change_maps_to_created_or_updated_topic() {
        crate::pkg::storage::test_support::init_for_test().await;
        let created = SkillEvent::new(&po(), SkillChange::Created, None);
        let updated = SkillEvent::new(&po(), SkillChange::Updated, Some("game.protocol.json"));
        let deleted = SkillEvent::new(&po(), SkillChange::Deleted, None);
        assert_eq!(created.kind(), EventTopic::SkillCreated);
        assert_eq!(updated.kind(), EventTopic::SkillUpdated);
        assert_eq!(deleted.kind(), EventTopic::SkillDeleted);
        assert_eq!(updated.file_name.as_deref(), Some("game.protocol.json"));
    }

    #[tokio::test]
    async fn order_key_prefers_agent_scope() {
        crate::pkg::storage::test_support::init_for_test().await;
        let event = SkillEvent::new(&po(), SkillChange::Updated, None).with_scope(
            Some("agent-1".to_string()),
            Some("p1".to_string()),
            Some("t1".to_string()),
        );
        assert_eq!(event.order_key(), "agent-1");
        assert_eq!(event.project_id.as_deref(), Some("p1"));
        assert_eq!(event.task_id.as_deref(), Some("t1"));
    }
}
