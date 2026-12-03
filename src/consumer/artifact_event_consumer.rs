//! 标准产物事件消费者（AOP 异步）
//!
//! 产物提供方对**所有**产物发布 `artifact.created` / `artifact.updated`；是否与
//! 自己相关由本消费者按 `path`（及 `kind`）判断。发布方不需要知道谁在听，也不与
//! 写文件工具耦合。
//!
//! 目前只有反射产物需要跟进：`path` 命中反射锚点时，触发宿主按固定锚点重载快照。
//! 宿主内部会比对解析后的产物内容，内容未变时直接跳过。

use async_trait::async_trait;
use common::enums::EventTopic;
use common::error::Result;

use crate::models::events::ArtifactEvent;
use crate::models::reflex_artifact::REFLEX_ARTIFACT_SOURCE_PATH;
use crate::pkg::RequestContext;
use crate::pkg::aop::{Consumer, Subscription};
use crate::pkg::reflex::ReflexHost;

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
        // 消费侧过滤：事件是普适的（任何产物都会发），这里只关心反射锚点这一份。
        // `owner_id` 是注册方的 agent_id，正好是宿主刷新快照需要的键。
        let path = event.path.trim().trim_start_matches("./");
        if path != REFLEX_ARTIFACT_SOURCE_PATH {
            return Ok(());
        }
        crate::sys_info!(
            ctx,
            "artifact_event_received",
            kind = %event.kind,
            owner_id = %event.owner_id,
            path = %event.path,
            "产物事件：触发反射快照重载"
        );
        ReflexHost::global()
            .refresh_artifact(&ctx, &event.owner_id)
            .await;
        Ok(())
    }
}
