//! Handler: POST /api/v1/system/backups - 创建数据备份。
//!
//! 仅 SuperAdmin 可调用（handler 内部二次校验）。
//! 路由层 `require_role_middleware(UserRole::Admin)` 已确保 Admin/SuperAdmin 可进入。
//!
//! 异步化：handler 只做权限校验 → 互斥检查 → 注册后台任务 → 返回 `TaskIdResponse`。
//! 真正的 tar+gzip 在后台任务里跑（DAL 内走 `spawn_blocking`），前端用
//! `GET /api/v1/system/tasks/{task_id}/progress` 轮询进度。

use ai_orz_macros::generate_http_handler;
use common::api::{
    CreateBackupRequest, TaskIdResponse, TaskProgressSnapshot, TaskStatus, TaskType,
};
use common::error::{Error, Result};
use std::sync::Arc;

use crate::pkg::RequestContext;
use crate::pkg::background_task::registry;

use super::backup_create_task::BackupCreateTask;
use super::check_super_admin;

/// 已有 Pending / Running 的备份创建任务 → 409 Conflict
fn ensure_no_active_backup_task(existing: &[TaskProgressSnapshot]) -> Result<()> {
    if let Some(p) = existing
        .iter()
        .find(|p| matches!(p.status, TaskStatus::Pending | TaskStatus::Running))
    {
        return Err(Error::conflict(format!(
            "备份任务正在执行中（task_id={}），请等待完成",
            p.task_id
        )));
    }
    Ok(())
}

#[generate_http_handler]
pub async fn create_backup(
    ctx: RequestContext,
    _params: CreateBackupRequest,
) -> Result<TaskIdResponse> {
    check_super_admin(&ctx)?;

    // 互斥：同一时刻只允许一个备份创建任务（Pending 含排队；Completed / Failed 不挡）
    let existing = registry()
        .list_progress_by_type(TaskType::BackupCreate)
        .await;
    ensure_no_active_backup_task(&existing)?;

    let task = Arc::new(BackupCreateTask::new(ctx));
    let task_id = registry().register(task).await;

    Ok(TaskIdResponse { task_id })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(task_id: &str, status: TaskStatus) -> TaskProgressSnapshot {
        TaskProgressSnapshot {
            task_id: task_id.to_string(),
            task_type: TaskType::BackupCreate.as_str().to_string(),
            status,
            current_step: 1,
            total_steps: crate::service::dal::backup::BACKUP_TOTAL_STEPS,
            step_message: "正在打包数据".to_string(),
            started_at: 0,
            finished_at: None,
            error: None,
            result: None,
        }
    }

    /// 已有 Pending / Running 的备份创建任务 → 409 Conflict（带 task_id）
    #[test]
    fn ensure_no_active_backup_task_conflicts_on_pending_or_running() {
        let existing = vec![
            snapshot("t-done", TaskStatus::Completed),
            snapshot("t-run", TaskStatus::Running),
        ];
        let err = ensure_no_active_backup_task(&existing).expect_err("Running 应判冲突");
        assert_eq!(err.code_enum(), common::error::ErrorCode::Conflict);
        assert!(err.to_string().contains("t-run"), "错误应带 task_id: {err}");

        let pending = vec![snapshot("t-pending", TaskStatus::Pending)];
        assert!(ensure_no_active_backup_task(&pending).is_err());
    }

    /// 只有 Completed / Failed（或空）才放行
    #[test]
    fn ensure_no_active_backup_task_allows_finished_or_empty() {
        let idle = vec![
            snapshot("t-done", TaskStatus::Completed),
            snapshot("t-fail", TaskStatus::Failed),
        ];
        assert!(ensure_no_active_backup_task(&idle).is_ok());
        assert!(ensure_no_active_backup_task(&[]).is_ok());
    }
}
