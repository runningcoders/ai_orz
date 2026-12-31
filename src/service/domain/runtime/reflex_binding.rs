//! Reflex 会话的任务上下文绑定（与 `awakening` / `mode` 平级的一组 domain 实现）。
//!
//! 进入 reflex 模式时分配真实的 project/task 作为**专注会话自身的上下文**：产物表
//! `project_id NOT NULL`，默认对话的 `__default__` 只是查询哨兵，不能拿来归档；
//! 所以这里为 (用户, Agent) 复用一个 Reflex 项目，并为每次会话建一个宿主任务。
//! 专注通路只处理显式携带并匹配这份上下文的消息，不为未声明上下文的消息兜底；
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
        let organization_id = ctx.organization_id().cloned().unwrap_or_default();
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

        Ok(ReflexContext::new(project_id, task_id, owner_user_id)
            .with_organization_id(organization_id))
    }

    /// 为一次**语音通话**在 Reflex 项目下开一个**新任务**（通话会话宿主），返回其上下文。
    ///
    /// # 与 `bind_reflex_context` 的分工
    ///
    /// 两者都复用同一个 Reflex 项目（`ensure_reflex_project` 幂等），差别只在任务语义：
    /// `bind_reflex_context` 是「无显式上下文时给会话兜个宿主」，标题由 `host_task_title`
    /// 决定；本方法是「用户按了拨号，这次通话就是一个明确的新任务」，标题形如
    /// `语音通话 YYYY-MM-DD HH:MM`（见 `voice_call_title`）。
    ///
    /// # 为什么是「新建」而不是「复用」
    ///
    /// 一次通话 = 一个任务：转写消息与产物都归到这次通话名下，挂断后还能按任务回看。
    /// 复用同一任务会让第二次通话的产物落到上一次的容器里，这与 AMan 2026-12-13 拍的
    /// 口径（「通话模式就是 reflex 项目下的一个新任务」）相反。
    ///
    /// ⚠️ 本方法**只建任务、不翻状态位**：绑进反射会话由调用方接着调
    /// `enter_reflex_impl` 完成（那里是「已在别的会话 → SwitchRequired」的唯一判据点）。
    pub(crate) async fn start_voice_call_task(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        title: &str,
    ) -> Result<ReflexContext> {
        let user_id = ctx
            .user_id()
            .cloned()
            .unwrap_or_else(|| "system".to_string());
        let organization_id = ctx.organization_id().cloned().unwrap_or_default();
        let project = self.ensure_reflex_project(ctx, &user_id, agent_id).await?;
        let project_id = project.po.id;

        let task_id = common::new_id!(Task);
        let task = Task::new(
            task_id.clone(),
            voice_call_title(title),
            format!(
                "Agent {agent_id} {VOICE_CALL_TASK_DESC_ANCHOR}本次通话的转写消息与产物归到本任务。                 挂断（`/voice/call/end`）只落结束标记，**不改任务状态**——活有没有干完由执行人自己推进"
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
            user_id.clone(),
        );
        crate::service::dal::task::dal()
            .create(ctx.clone(), &task)
            .await?;

        Ok(ReflexContext::new(project_id, task_id, user_id).with_organization_id(organization_id))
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
        // 按 (类型, 负责人) 精确查询复用：类型由 kind 列唯一决定，不再依赖名字/tag 判据。
        // 不再走 list_by_root_user 固定 200 条内存扫描——项目多时反射项目可能落在窗口外，
        // 造成重复创建，破坏「每 (user, agent) 复用一个 Reflex 项目」的约定。
        let existing = dal
            .query(
                ctx.clone(),
                crate::service::dao::project::ProjectQuery {
                    root_user_id: Some(user_id.to_string()),
                    owner_agent_id: Some(agent_id.to_string()),
                    kind: Some(common::enums::ProjectKind::Reflex),
                    pagination: common::api::PaginationParams {
                        limit: Some(1),
                        offset: Some(0),
                    },
                    ..Default::default()
                },
            )
            .await?;
        if let Some(project) = existing.items.into_iter().next() {
            return Ok(project);
        }

        let mut project = Project::new(
            common::new_id!(Project),
            name,
            "Reflex 模式工作区：旁路大脑在此管理游戏任务与产物".to_string(),
            None,
            None,
            0,
            vec![],
            user_id.to_string(),
            Some(agent_id.to_string()),
            Some(current_timestamp_ms()),
            None,
            None,
            user_id.to_string(),
        );
        project.po.kind = common::enums::ProjectKind::Reflex;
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

/// 语音通话宿主任务的描述锚：写入正文与识别判据共用同一份文本（改一处即两处同步）
///
/// 通话任务与 reflex 其他宿主任务（`bind_reflex_context` 建的「reflex 模式会话宿主任务」）
/// 的区分只在描述正文——标题可被用户自定义（`voice_call_title`），不能当判据。
pub(crate) const VOICE_CALL_TASK_DESC_ANCHOR: &str = "的语音通话会话宿主任务：";

/// 该任务是不是一通**语音通话**的宿主任务（判「reflex 绑定的是一次已结束的通话」用）
///
/// 只看描述锚，不看标题（用户可自命名）也不看 tags（`reflex` 标签两者都带）。
/// 存量已落库的通话任务描述本就含该锚（写入正文同源），无需迁移。
pub(crate) fn is_voice_call_task(task: &Task) -> bool {
    task.po.description.contains(VOICE_CALL_TASK_DESC_ANCHOR)
}

/// 语音通话宿主任务标题：调用方显式命名优先，否则用本地日期时间。
///
/// 与 `host_task_title` 同口径（`YYYY-MM-DD HH:MM`），但前缀是「语音通话」而不是
/// 「Reflex 会话」——通话任务在任务列表里要一眼可辨，否则与游戏对局宿主任务混在一起。
/// 同一分钟拨两次号可能重名，但任务 ID 唯一，不影响消息归属与会话隔离。
fn voice_call_title(custom: &str) -> String {
    let trimmed = custom.trim();
    if trimmed.is_empty() {
        format!("语音通话 {}", chrono::Local::now().format("%Y-%m-%d %H:%M"))
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::host_task_title;
    use super::voice_call_title;

    #[test]
    fn custom_title_is_trimmed_and_preferred() {
        assert_eq!(host_task_title(Some("  新对局  ")), "新对局".to_string());
        assert!(host_task_title(Some("   ")).contains("Reflex 会话"));
    }

    #[test]
    fn is_voice_call_task_matches_only_call_host_task() {
        use super::is_voice_call_task;
        let call = crate::models::task::Task::new(
            "t-call".to_string(),
            "自定义标题".to_string(),
            format!(
                "Agent a1 {}本次通话的转写消息与产物归到本任务。",
                super::VOICE_CALL_TASK_DESC_ANCHOR
            ),
            0,
            vec!["reflex".to_string()],
            None,
            None,
            None,
            Vec::new(),
            "u1".to_string(),
            common::enums::AssigneeType::Agent,
            "a1".to_string(),
            Some("p1".to_string()),
            "u1".to_string(),
        );
        assert!(
            is_voice_call_task(&call),
            "自定义标题不妨碍识别（只看描述锚）"
        );
        let mut other = call.clone();
        other.po.description = "Agent a1 的 reflex 模式会话宿主任务：旁路大脑".to_string();
        assert!(
            !is_voice_call_task(&other),
            "普通 reflex 宿主任务不是通话任务"
        );
    }

    #[test]
    fn voice_call_title_prefers_custom_and_trims() {
        assert_eq!(voice_call_title("  开会录音  "), "开会录音".to_string());
    }

    #[test]
    fn voice_call_title_falls_back_to_local_date_time() {
        let title = voice_call_title("   ");
        assert!(title.starts_with("语音通话 20"), "实际: {title}");
        assert_eq!(
            title.len(),
            "语音通话 2026-12-13 10:29".len(),
            "实际: {title}"
        );
    }

    #[test]
    fn default_title_uses_local_date_time() {
        let title = host_task_title(None);
        assert!(title.starts_with("Reflex 会话 20"), "实际: {title}");
        assert!(title.contains('-') && title.contains(':'), "实际: {title}");
        assert_eq!(title.len(), "Reflex 会话 2026-12-06 10:29".len());
    }
}
