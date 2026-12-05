//! 标准产物事件发布口（pkg 层对外接口）
//!
//! 产物提供方（domain / pkg）在**产出最终文件之后**调用这里，发布标准的
//! `artifact.created` / `artifact.updated` 事件；具体的通知动作交给消费者，
//! 发布方不需要知道谁在听，也不依赖任何具体的文件写入工具。
//!
//! ⚠️ 分层约定：只发「定位信息」（分类 / 归属 / 相对路径 / 修改时间），
//! 不带正文。产物内容由消费方按自己的锚点读取。

use crate::models::events::{ArtifactChange, ArtifactEvent, ArtifactEventMeta};
use crate::pkg::RequestContext;

/// 发布任意产物变更事件
pub async fn publish(ctx: &RequestContext, event: ArtifactEvent) {
    crate::pkg::aop::publish(ctx, event).await;
}

/// 发布「产物创建」事件
pub async fn publish_created(
    ctx: &RequestContext,
    kind: &str,
    owner_id: &str,
    path: &str,
    modified_at_ms: i64,
    meta: Option<&ArtifactEventMeta>,
) {
    publish(
        ctx,
        ArtifactEvent::new(
            kind,
            owner_id,
            path,
            ArtifactChange::Created,
            modified_at_ms,
        )
        .with_meta(meta),
    )
    .await;
}

/// 发布「产物更新」事件
pub async fn publish_updated(
    ctx: &RequestContext,
    kind: &str,
    owner_id: &str,
    path: &str,
    modified_at_ms: i64,
    meta: Option<&ArtifactEventMeta>,
) {
    publish(
        ctx,
        ArtifactEvent::new(
            kind,
            owner_id,
            path,
            ArtifactChange::Updated,
            modified_at_ms,
        )
        .with_meta(meta),
    )
    .await;
}
