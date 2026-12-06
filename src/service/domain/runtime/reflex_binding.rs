//! Reflex 会话的任务上下文绑定（与 `awakening` / `mode` 平级的一组 domain 实现）。
//!
//! 进入 reflex 模式时分配真实的 project/task 作为**兜底上下文**：产物表
//! `project_id NOT NULL`，默认对话的 `__default__` 只是查询哨兵，不能拿来归档；
//! 所以这里为 (用户, Agent) 复用一个 Reflex 项目，并为每次会话建一个宿主任务。
//! 前端项目/任务对话框带来的消息自带真实上下文、优先使用；只有游离消息才落回这里。
//! 「玩某个游戏」等具体事情由旁路大脑在项目下再建任务。

use common::constants::reflex::{REFLEX_PROJECT_TAG, reflex_project_name};
use common::constants::utils::current_timestamp_ms;
use common::enums::AssigneeType;
use common::error::Result;

use crate::models::project::Project;
use crate::models::task::Task;
use crate::pkg::RequestContext;
use crate::pkg::reflex::ReflexContext;
use crate::service::domain::runtime::RuntimeDomainImpl;

impl RuntimeDomainImpl {
    /// 为本次 reflex 会话分配 project/task 上下文；幂等进入时由调用方决定是否复用。
    pub(crate) async fn bind_reflex_context(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        task_title: Option<&str>,
    ) -> Result<ReflexContext> {
        let user_id = ctx
            .user_id()
            .cloned()
            .unwrap_or_else(|| "system".to_string());
        let owner_user_id = user_id.clone();
        let project = self.ensure_reflex_project(ctx, &user_id, agent_id).await?;
        let project_id = project.po.id;

        let task_id = common::new_id!(Task);
        let task = Task::new(
            task_id.clone(),
            host_task_title(task_title),
            format!(
                "Agent {} 的 reflex 模式会话宿主任务：旁路大脑在本项目下管理游戏任务，并把产物归档到本任务",
                agent_id
            ),
            0,
            vec![REFLEX_PROJECT_TAG.to_string()],
            None,
            None,
            None,
            Vec::new(),
            user_id.clone(),
            AssigneeType::Agent,
            agent_id.to_string(),
            Some(project_id.clone()),
            user_id,
        );
        crate::service::dal::task::dal()
            .create(ctx.clone(), &task)
            .await?;

        Ok(ReflexContext::new(project_id, task_id, owner_user_id))
    }

    /// 按 (root_user_id, agent_id) 复用一个 Reflex 项目，避免每次进出都堆新项目。
    async fn ensure_reflex_project(
        &self,
        ctx: &RequestContext,
        user_id: &str,
        agent_id: &str,
    ) -> Result<Project> {
        let dal = crate::service::dal::project::dal();
        let name = reflex_project_name(agent_id);
        if let Some(project) = dal
            .list_by_root_user(ctx.clone(), user_id, Some(200))
            .await?
            .into_iter()
            .find(|p| p.po.name == name)
        {
            return Ok(project);
        }

        let project = Project::new(
            common::new_id!(Project),
            name,
            "Reflex 模式工作区：旁路大脑在此管理游戏任务与产物".to_string(),
            None,
            None,
            0,
            vec![REFLEX_PROJECT_TAG.to_string()],
            user_id.to_string(),
            Some(agent_id.to_string()),
            Some(current_timestamp_ms()),
            None,
            None,
            user_id.to_string(),
        );
        dal.create(ctx.clone(), &project).await?;
        Ok(project)
    }
}

/// 宿主任务标题：用户显式命名优先，否则用本地日期时间，避免一长串毫秒时间戳。
///
/// 与前端 `format_datetime`（`YYYY-MM-DD HH:MM`）同口径；同一分钟开多局时任务名
/// 可能重复，但任务 ID 唯一，不影响产物归属与会话隔离。
fn host_task_title(custom: Option<&str>) -> String {
    custom
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "Reflex 会话 {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M")
            )
        })
}

#[cfg(test)]
mod tests {
    use super::host_task_title;

    #[test]
    fn custom_title_is_trimmed_and_preferred() {
        assert_eq!(host_task_title(Some("  新对局  ")), "新对局".to_string());
        assert!(host_task_title(Some("   ")).contains("Reflex 会话"));
    }

    #[test]
    fn default_title_uses_local_date_time() {
        let title = host_task_title(None);
        assert!(title.starts_with("Reflex 会话 20"), "实际: {title}");
        assert!(title.contains('-') && title.contains(':'), "实际: {title}");
        assert_eq!(title.len(), "Reflex 会话 2026-12-06 10:29".len());
    }
}
