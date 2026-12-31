//! 标准产物事件消费者（AOP 异步）
//!
//! 产物提供方对**所有**产物发布 `artifact.created` / `artifact.updated`；是否与
//! 自己相关由本消费者按 `path`（及 `kind`）判断。发布方不需要知道谁在听，也不与
//! 写文件工具耦合。
//!
//! 目前只有反射产物需要跟进：事件带任务产物元数据（`name` / project / task）时，
//! 按名称约定 `reflex-*` 识别；索引事件先触发「工作区 → 任务产物」编译发布，
//! 再按任务上下文重载宿主快照。宿主内部会比对解析后的产物内容，内容未变时跳过。

use async_trait::async_trait;
use common::enums::EventTopic;
use common::error::Result;

use crate::models::events::ArtifactEvent;
use crate::models::reflex_artifact::{REFLEX_ARTIFACT_NAME, ReflexArtifactScope};
use crate::pkg::RequestContext;
use crate::pkg::aop::{Consumer, Subscription};
use crate::service::domain::runtime::soma_business::ReflexHost;

pub struct ArtifactEventConsumer;

impl ArtifactEventConsumer {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ArtifactEventConsumer {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Consumer for ArtifactEventConsumer {
    fn name(&self) -> &str {
        "artifact_event_notify"
    }

    fn subscriptions(&self) -> Vec<Subscription> {
        vec![
            Subscription::new(EventTopic::ArtifactCreated),
            Subscription::new(EventTopic::ArtifactUpdated),
        ]
    }

    async fn on_event(&self, ctx: RequestContext, event: serde_json::Value) -> Result<()> {
        let event: ArtifactEvent = serde_json::from_value(event)
            .map_err(|e| common::error::Error::internal(format!("artifact event: {e}")))?;
        if event.owner_id.is_empty() {
            return Ok(());
        }
        // 消费侧过滤：按任务产物名称约定识别反射产物，不再依赖工作区路径。
        // `owner_id` 是注册方的 agent_id，正好是宿主刷新快照需要的键。
        let name = event.name.as_deref().unwrap_or_default();
        if !name.starts_with("reflex-") {
            return Ok(());
        }
        let project_id = event.project_id.clone().or_else(|| ctx.project_id.clone());
        let task_id = event.task_id.clone().or_else(|| ctx.task_id.clone());
        let (Some(project_id), Some(task_id)) = (project_id, task_id) else {
            crate::sys_warn!(
                ctx,
                "reflex_artifact_scope_missing",
                name = %name,
                owner_id = %event.owner_id,
                "反射任务产物缺少 project/task 上下文，跳过刷新"
            );
            return Ok(());
        };

        // 索引是编译发布入口：先把工作区产物登记为任务产物，再从任务产物加载。
        // 其它 reflex-* 产物（正文/规则集/协议）只做刷新，不重复发布。
        if name == REFLEX_ARTIFACT_NAME {
            let outcome = crate::service::domain::runtime::reflex_publish::publish_workspace(
                &ctx,
                &event.owner_id,
                &project_id,
                &task_id,
            )
            .await;
            if outcome == crate::service::domain::runtime::reflex_publish::PublishOutcome::Failed {
                // 半更新的任务产物不覆盖上一版可用快照；等下一次成功发布再刷新。
                crate::sys_warn!(
                    ctx,
                    "reflex_publish_incomplete",
                    owner_id = %event.owner_id,
                    task_id = %task_id,
                    "反射产物发布未全部成功，保留上一版快照"
                );
                return Ok(());
            }
        }
        crate::sys_info!(
            ctx,
            "artifact_event_received",
            kind = %event.kind,
            owner_id = %event.owner_id,
            name = %name,
            project_id = %project_id,
            task_id = %task_id,
            "产物事件：触发反射任务产物刷新"
        );
        let scope = ReflexArtifactScope {
            project_id,
            task_id,
        };
        ReflexHost::global()
            .refresh_artifact_scoped(&ctx, &event.owner_id, &scope)
            .await;
        Ok(())
    }
}
