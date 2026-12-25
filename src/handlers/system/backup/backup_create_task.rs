//! 备份创建后台任务对象
//!
//! 自包含的 `BackgroundTask` 实现：`run` 里调 `domain().backup_manager().create_backup`
//! （DAL 内 tar+gzip 走 `tokio::task::spawn_blocking`），进度经 `BackupProgress` 上报
//! （已归档文件数 + 步骤：打包 → 算 MD5 → 写索引）。
//! 由 `create_backup` handler 注册到全局 registry；完成 result = `BackupInfo` JSON。

use crate::pkg::RequestContext;
use crate::pkg::background_task::BackgroundTask;
use crate::service::dal::backup::{BACKUP_TOTAL_STEPS, BackupProgress};
use crate::service::domain::system::domain;
use async_trait::async_trait;
use common::api::{TaskProgressSnapshot, TaskStatus, TaskType};
use common::error::{Error, Result};
use std::sync::Mutex;

/// 数据备份创建任务
pub struct BackupCreateTask {
    /// 任务唯一 ID
    task_id: String,
    /// 请求上下文（日志用）
    ctx: RequestContext,
    /// 任务状态（Pending → Running → Completed/Failed）
    status: Mutex<TaskStatus>,
    /// 进度句柄（文件计数 + 步骤，DAL 更新、progress() 读取）
    progress: BackupProgress,
    /// 开始时间戳（毫秒）
    started_at: i64,
    /// 结束时间戳（毫秒，运行中为 None）
    finished_at: Mutex<Option<i64>>,
    /// 失败时的错误信息
    error: Mutex<Option<String>>,
    /// 任务结果（完成时写入 BackupInfo JSON）
    result: Mutex<Option<serde_json::Value>>,
}

impl BackupCreateTask {
    /// 创建新的备份任务对象（状态 Pending，等待 registry spawn 后执行）
    pub fn new(ctx: RequestContext) -> Self {
        Self {
            task_id: common::id::TimeId::generate().to_string(),
            ctx,
            status: Mutex::new(TaskStatus::Pending),
            progress: BackupProgress::new(),
            started_at: chrono::Utc::now().timestamp_millis(),
            finished_at: Mutex::new(None),
            error: Mutex::new(None),
            result: Mutex::new(None),
        }
    }

    /// 标记完成并写入结果
    fn set_completed(&self, result: serde_json::Value) {
        *self.status.lock().unwrap() = TaskStatus::Completed;
        *self.finished_at.lock().unwrap() = Some(chrono::Utc::now().timestamp_millis());
        self.progress.set_step(BACKUP_TOTAL_STEPS, "备份完成");
        *self.result.lock().unwrap() = Some(result);
    }

    /// 标记失败
    fn set_failed(&self, error: String) {
        *self.status.lock().unwrap() = TaskStatus::Failed;
        *self.finished_at.lock().unwrap() = Some(chrono::Utc::now().timestamp_millis());
        *self.error.lock().unwrap() = Some(error);
    }
}

#[async_trait]
impl BackgroundTask for BackupCreateTask {
    fn task_id(&self) -> &str {
        &self.task_id
    }

    fn task_type(&self) -> TaskType {
        TaskType::BackupCreate
    }

    fn progress(&self) -> TaskProgressSnapshot {
        // 实时已归档文件数拼进文案（「（已处理 N 个文件）」，同 rebuild_vectors 的条数拼接）
        let mut step_message = self.progress.step_message();
        let processed = self.progress.processed();
        if processed > 0 {
            step_message.push_str(&format!("（已处理 {} 个文件）", processed));
        }
        TaskProgressSnapshot {
            task_id: self.task_id.clone(),
            task_type: self.task_type().as_str().to_string(),
            status: *self.status.lock().unwrap(),
            current_step: self.progress.current_step(),
            total_steps: BACKUP_TOTAL_STEPS,
            step_message,
            started_at: self.started_at,
            finished_at: *self.finished_at.lock().unwrap(),
            error: self.error.lock().unwrap().clone(),
            result: self.result.lock().unwrap().clone(),
        }
    }

    async fn run(&self) -> Result<serde_json::Value> {
        *self.status.lock().unwrap() = TaskStatus::Running;
        let started = std::time::Instant::now();
        log_info!(
            &self.ctx,
            "backup_create",
            "开始创建备份 task_id={}",
            self.task_id
        );

        match domain()
            .backup_manager()
            .create_backup(self.ctx.clone(), &self.progress)
            .await
        {
            Ok(info) => {
                let value = serde_json::to_value(&info)
                    .map_err(|e| Error::internal(format!("序列化备份结果失败: {}", e)))?;
                self.set_completed(value.clone());
                log_info!(
                    &self.ctx,
                    "backup_create",
                    "备份创建完成 task_id={} 耗时={}ms size={} 文件数={}",
                    self.task_id,
                    started.elapsed().as_millis(),
                    info.size_bytes,
                    self.progress.processed()
                );
                Ok(value)
            }
            Err(e) => {
                self.set_failed(e.to_string());
                log_warn!(
                    &self.ctx,
                    "backup_create",
                    error = ?e,
                    "备份创建失败 task_id={}",
                    self.task_id
                );
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn new_task() -> BackupCreateTask {
        crate::pkg::storage::test_support::init_for_test().await;
        BackupCreateTask::new(RequestContext::new_system())
    }

    /// 初始快照：Pending / 0 步 / 总步数 = BACKUP_TOTAL_STEPS / task_type = backup_create
    #[tokio::test]
    async fn new_task_starts_pending_with_total_steps() {
        let task = new_task().await;
        let p = task.progress();
        assert_eq!(p.status, TaskStatus::Pending);
        assert_eq!(p.current_step, 0);
        assert_eq!(p.total_steps, BACKUP_TOTAL_STEPS);
        assert_eq!(p.task_type, "backup_create");
        assert_eq!(p.task_id, task.task_id());
        assert_eq!(task.task_type(), TaskType::BackupCreate);
        assert_eq!(TaskType::BackupCreate.as_str(), "backup_create");
    }

    /// progress()：已归档文件数 > 0 时拼进 step_message
    #[tokio::test]
    async fn progress_message_appends_processed_files() {
        let task = new_task().await;
        task.progress.set_step(1, "正在打包数据");
        task.progress.advance(3);
        let p = task.progress();
        assert_eq!(p.current_step, 1);
        assert!(p.step_message.contains("正在打包数据"));
        assert!(
            p.step_message.ends_with("（已处理 3 个文件）"),
            "{}",
            p.step_message
        );
    }

    /// set_completed：Completed + finished_at + result JSON；set_failed：Failed + error
    #[tokio::test]
    async fn set_completed_and_set_failed_update_snapshot() {
        let task = new_task().await;
        task.set_completed(serde_json::json!({"version": 1}));
        let p = task.progress();
        assert_eq!(p.status, TaskStatus::Completed);
        assert!(p.finished_at.is_some());
        assert_eq!(p.result.as_ref().unwrap()["version"].as_u64(), Some(1));

        let task = new_task().await;
        task.set_failed("boom".to_string());
        let p = task.progress();
        assert_eq!(p.status, TaskStatus::Failed);
        assert_eq!(p.error.as_deref(), Some("boom"));
    }
}
