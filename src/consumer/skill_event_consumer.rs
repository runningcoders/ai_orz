//! 技能变更事件消费者（AOP 事件，默认同步内联）
//!
//! 技能域对创建 / 更新 / 删除发布 `skill.created` / `skill.updated` / `skill.deleted`；
//! 是否跟进由本消费者按 `category` + `file_name` 判断，技能域不需要知道谁在听。
//!
//! 当前只跟进**反射技能协议**（`reflex_manual`）：
//! - 协议文件创建 / 更新 → 重编译 `protocol.json`；
//! - 反射技能删除 → 重编译后没有对应协议，产物快照会被替换成空 bindings，
//!   执行注册表随之失效（`translate` 全部返回 None）。
//!
//! 默认同步消费，因此内存快照在工具调用返回前就完成替换。其它技能变更
//! （skill.md、规则集源等）由各自链路负责。

use async_trait::async_trait;
use common::enums::EventTopic;
use common::error::Result;

use crate::models::events::{SkillChange, SkillEvent};
use crate::models::skill::{GAME_PROTOCOL_FILE, REFLEX_SKILL_CATEGORY};
use crate::pkg::RequestContext;
use crate::pkg::aop::{Consumer, Subscription};

pub struct SkillEventConsumer;

impl SkillEventConsumer {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SkillEventConsumer {
    fn default() -> Self {
        Self::new()
    }
}

/// 是否需要重编译反射产物：反射类别 +（删除 或 协议文件变更）。
///
/// 删除也触发：技能不在了，重编译自然拿不到协议，快照会被替换成空 bindings，
/// 从而把陈旧的操作集合从执行注册表里清掉。
fn should_republish(event: &SkillEvent) -> bool {
    event.category == REFLEX_SKILL_CATEGORY
        && (event.change == SkillChange::Deleted
            || event
                .file_name
                .as_deref()
                .is_some_and(|file| file.eq_ignore_ascii_case(GAME_PROTOCOL_FILE)))
}

/// 取消费侧 scope：事件字段优先，缺失时回落到事件携带的请求上下文。
fn event_scope(event: &SkillEvent, ctx: &RequestContext) -> Option<(String, String, String)> {
    let agent_id = event
        .agent_id
        .clone()
        .or_else(|| ctx.agent_id().map(ToString::to_string))?;
    let project_id = event
        .project_id
        .clone()
        .or_else(|| ctx.project_id.clone())?;
    let task_id = event.task_id.clone().or_else(|| ctx.task_id.clone())?;
    Some((agent_id, project_id, task_id))
}

#[async_trait]
impl Consumer for SkillEventConsumer {
    fn name(&self) -> &str {
        "skill_event_reflex_protocol"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![
            Subscription::new(EventTopic::SkillCreated),
            Subscription::new(EventTopic::SkillUpdated),
            Subscription::new(EventTopic::SkillDeleted),
        ]
    }

    async fn on_event(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        let event: SkillEvent = serde_json::from_value(event)
            .map_err(|e| common::error::Error::internal(format!("skill event: {e}")))?;

        // 消费侧过滤：只关心反射技能协议文件 / 反射技能删除。
        if !should_republish(&event) {
            return Ok(());
        }

        let Some((agent_id, project_id, task_id)) = event_scope(&event, &ctx) else {
            crate::sys_warn!(
                ctx,
                "reflex_protocol_scope_missing",
                skill = %event.name,
                "反射协议变更缺少 agent/project/task 上下文，跳过产物重编译"
            );
            return Ok(());
        };

        crate::sys_info!(
            ctx,
            "reflex_protocol_changed",
            skill = %event.name,
            change = ?event.change,
            agent_id = %agent_id,
            project_id = %project_id,
            task_id = %task_id,
            "技能变更：触发反射产物重编译"
        );
        crate::service::domain::runtime::domain()
            .republish_reflex_artifacts(ctx, &agent_id, &project_id, &task_id)
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(change: SkillChange, file_name: Option<&str>, category: &str) -> SkillEvent {
        SkillEvent {
            event_id: "e1".to_string(),
            skill_id: "s1".to_string(),
            name: "bomberman".to_string(),
            category: category.to_string(),
            agent_id: None,
            project_id: None,
            task_id: None,
            file_name: file_name.map(str::to_string),
            change,
            created_at: 1,
        }
    }

    #[test]
    fn only_reflex_protocol_change_or_delete_triggers_republish() {
        assert!(should_republish(&event(
            SkillChange::Updated,
            Some("game.protocol.json"),
            REFLEX_SKILL_CATEGORY
        )));
        // 大小写不敏感，与技能域校验口径一致
        assert!(should_republish(&event(
            SkillChange::Updated,
            Some("GAME.PROTOCOL.JSON"),
            REFLEX_SKILL_CATEGORY
        )));
        assert!(should_republish(&event(
            SkillChange::Deleted,
            None,
            REFLEX_SKILL_CATEGORY
        )));
        assert!(!should_republish(&event(
            SkillChange::Updated,
            Some("skill.md"),
            REFLEX_SKILL_CATEGORY
        )));
        assert!(!should_republish(&event(
            SkillChange::Updated,
            Some("game.protocol.json"),
            "normal"
        )));
    }

    #[tokio::test]
    async fn scope_falls_back_to_context() {
        crate::pkg::storage::test_support::init_for_test().await;
        let ctx = RequestContext::builder()
            .agent_id("agent-1")
            .project_id("p1")
            .task_id("t1")
            .build();
        let mut event = event(SkillChange::Deleted, None, REFLEX_SKILL_CATEGORY);
        assert_eq!(
            event_scope(&event, &ctx),
            Some(("agent-1".to_string(), "p1".to_string(), "t1".to_string()))
        );

        // 事件字段优先于上下文
        event.agent_id = Some("agent-2".to_string());
        assert_eq!(
            event_scope(&event, &ctx).map(|scope| scope.0),
            Some("agent-2".to_string())
        );

        // 两边都没有 → None（调用方告警并跳过）
        event.project_id = None;
        event.agent_id = None;
        assert!(event_scope(&event, &RequestContext::new_system()).is_none());
    }
}
