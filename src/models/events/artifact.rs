//! 标准产物事件：创建 / 更新两条主题。
//!
//! ⚠️ 发布方是「产物提供方」（pkg / domain 层），不是写文件的工具：
//! 谁最终提供了产物，谁对**所有**产物发事件（不做业务过滤）；消费方按
//! `kind`（产物分类）与 `path`（提供方视角的相对定位）判断是否与自己相关，
//! 避免通用文件写入工具反向依赖某个业务模块，也让事件保持普适。
//!
//! 事件只带**定位信息**（分类 / 归属 / 相对路径 / 修改时间），不带产物正文：
//! 正文由消费方按自己的锚点读取，避免把大文件塞进 AOP 链路。

use crate::pkg::aop::Event;
use common::constants::utils::current_timestamp_ms;
use common::enums::EventTopic;
use common::id::TimeId;
use serde::{Deserialize, Serialize};

/// 产物变更类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactChange {
    Created,
    Updated,
}

/// 产物事件（`artifact.created` / `artifact.updated`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactEvent {
    pub event_id: String,
    /// 产物分类（如按文件类型 `document` / `image`）；消费方可据此粗筛
    pub kind: String,
    /// 产物归属标识（注册方视角，如提供该产物的 agent_id）
    pub owner_id: String,
    /// 产物相对路径（提供方视角的定位，如 `work/reflex/artifact.json`）；
    /// 消费方用它精确定位自己关心的那一份
    pub path: String,
    pub change: ArtifactChange,
    /// 产物文件修改时间（毫秒），供消费侧去重
    pub modified_at_ms: i64,
    pub created_at: i64,
}

impl ArtifactEvent {
    pub fn new(
        kind: impl Into<String>,
        owner_id: impl Into<String>,
        path: impl Into<String>,
        change: ArtifactChange,
        modified_at_ms: i64,
    ) -> Self {
        Self {
            event_id: TimeId::generate().to_string(),
            kind: kind.into(),
            owner_id: owner_id.into(),
            path: path.into(),
            change,
            modified_at_ms,
            created_at: current_timestamp_ms(),
        }
    }
}

impl Event for ArtifactEvent {
    fn kind(&self) -> EventTopic {
        match self.change {
            ArtifactChange::Created => EventTopic::ArtifactCreated,
            ArtifactChange::Updated => EventTopic::ArtifactUpdated,
        }
    }

    fn id(&self) -> &str {
        &self.event_id
    }

    /// 同一产物的变更串行消费
    fn order_key(&self) -> &str {
        &self.owner_id
    }

    fn created_at(&self) -> i64 {
        self.created_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::aop::Event;

    #[test]
    fn artifact_change_maps_to_created_or_updated_topic() {
        let created = ArtifactEvent::new(
            "reflex",
            "agent-1",
            "reflex/ruleset.json",
            ArtifactChange::Created,
            1,
        );
        let updated = ArtifactEvent::new(
            "reflex",
            "agent-1",
            "reflex/ruleset.json",
            ArtifactChange::Updated,
            2,
        );
        assert_eq!(created.kind(), EventTopic::ArtifactCreated);
        assert_eq!(updated.kind(), EventTopic::ArtifactUpdated);
        // 同一产物的变更按归属串行
        assert_eq!(created.order_key(), "agent-1");
        assert_eq!(updated.order_key(), "agent-1");
    }
}
