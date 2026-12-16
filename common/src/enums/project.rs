//! Project status enum

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[cfg(feature = "sqlx")]
use sqlx::Type;

/// Project status
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(type_name = "INTEGER"))]
pub enum ProjectStatus {
    /// Deleted (soft deleted, filtered out by default)
    Deleted = 0,
    /// InProgress (work is ongoing; creation means started, start_at auto-written)
    #[default]
    InProgress = 1,
    /// Completed (work is done)
    Completed = 2,
    /// Archived (archived to history)
    Archived = 3,
}

impl From<i32> for ProjectStatus {
    fn from(v: i32) -> Self {
        match v {
            0 => ProjectStatus::Deleted,
            1 => ProjectStatus::InProgress,
            2 => ProjectStatus::Completed,
            3 => ProjectStatus::Archived,
            _ => ProjectStatus::default(),
        }
    }
}

impl ProjectStatus {
    /// Convert from i32
    pub fn from_i32(v: i32) -> Self {
        v.into()
    }

    /// Convert to i32
    pub fn to_i32(&self) -> i32 {
        (*self).into()
    }
}

impl From<ProjectStatus> for i32 {
    fn from(s: ProjectStatus) -> i32 {
        s as i32
    }
}

impl From<i64> for ProjectStatus {
    fn from(v: i64) -> Self {
        (v as i32).into()
    }
}

/// 项目类型（`projects.kind` 持久化列，TEXT 存枚举名 snake_case）
///
/// 项目按「是否 Reflex 工作区」等业务类型分类；类型是项目的一等属性，创建时确定、
/// 不随后续标签/改名变化。新增项目类型只需扩展本枚举与对应迁移默认值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "sqlx", derive(Type))]
#[cfg_attr(feature = "sqlx", sqlx(rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    /// 普通项目（默认）
    #[default]
    Normal,
    /// Reflex 工作区项目（运行时按 (user, agent) 复用创建）
    Reflex,
}

impl ProjectKind {
    /// 持久化字符串（与 `projects.kind` 列及 serde snake_case 同口径；SQL 查询、
    /// 向量 payload `entity_type` 映射共用，避免各处手写字面量）
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Reflex => "reflex",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_str_matches_serde() {
        for kind in [ProjectKind::Normal, ProjectKind::Reflex] {
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::String(kind.as_str().to_string()),
                "as_str 应与 serde 序列化同口径"
            );
        }
    }
}
