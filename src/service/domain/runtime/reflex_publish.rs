//! 反射产物编译发布：工作区暂存 → 任务产物（权威源）
//!
//! Agent 在工作区 `work/reflex/` 自由编辑（暂存），调用
//! `register_artifact_from_path` 注册索引 `artifact.json` 即触发本模块：
//! 把三份正文 + 框架编译的输入协议快照 upsert 到同一任务产物下，之后宿主只从
//! 任务产物加载（见 `reflex_brain::load_from_task`）。
//!
//! ⚠️ 发布期间不再发布 `artifact.*` 事件：索引事件是唯一入口，兄弟产物直接落库，
//! 避免事件风暴；发布完成后由消费者统一刷新一次快照。

use std::collections::HashMap;

use common::api::PaginationParams;
use common::enums::{ArtifactSourceType, FileType};

use crate::models::reflex_artifact::{
    COMPILED_FILES, REFLEX_GAME_MANUAL_FILE, REFLEX_GAME_MANUAL_NAME, REFLEX_MANUAL_FILE,
    REFLEX_MANUAL_NAME, REFLEX_PROTOCOL_FILE, REFLEX_PROTOCOL_NAME, REFLEX_SCRIPT_FILE,
    REFLEX_SCRIPT_NAME, ReflexArtifact, artifact_path, compiled_path,
};
use crate::pkg::RequestContext;
use crate::pkg::adapter::game::GameProtocol;
use crate::service::domain::project::{self, ListArtifactsParams};

/// 一次编译发布的结果。
///
/// 调用方据此决定是否刷新宿主快照：只有 `Published` 才代表任务产物是完整的新版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishOutcome {
    /// 工作区索引/正文不可读：没有可发布的内容，任务产物保持原样
    Skipped,
    /// 至少一份产物写入失败：任务产物可能处于半更新状态，不要用它替换快照
    Failed,
    /// 全部产物写入成功
    Published,
}

/// 把工作区暂存编译发布到任务产物。
///
/// 失败只告警不抛错：发布是编译动作，坏产物不应打断事件消费。返回 [`PublishOutcome`]
/// 让调用方区分「跳过」「部分失败」「成功」，避免拿半更新产物覆盖运行中的快照。
pub(crate) async fn publish_workspace(
    ctx: &RequestContext,
    agent_id: &str,
    project_id: &str,
    task_id: &str,
) -> PublishOutcome {
    let base = crate::config::get().base_data_path();
    // ⚠️ 工作区锚点是用户维度私有根，与 fs_write / 产物注册同口径。
    let user_id = ctx.uid();
    let index_path = artifact_path(&base, &user_id, agent_id);
    let index_text = match tokio::fs::read_to_string(&index_path).await {
        Ok(text) => text,
        Err(e) => {
            crate::sys_warn!(
                ctx,
                "reflex_publish_index_missing",
                agent_id = %agent_id,
                err = %e,
                "工作区产物索引不可读，跳过编译发布"
            );
            return PublishOutcome::Skipped;
        }
    };
    let artifact = match serde_json::from_str::<ReflexArtifact>(&index_text) {
        Ok(artifact) => artifact,
        Err(e) => {
            crate::sys_warn!(
                ctx,
                "reflex_publish_index_invalid",
                agent_id = %agent_id,
                err = %e,
                "工作区产物索引 JSON 解析失败，跳过编译发布"
            );
            return PublishOutcome::Skipped;
        }
    };

    let mut bodies: Vec<String> = Vec::with_capacity(COMPILED_FILES.len());
    for filename in COMPILED_FILES {
        let path = compiled_path(&base, &user_id, agent_id, filename);
        match tokio::fs::read_to_string(&path).await {
            Ok(body) => bodies.push(body),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => bodies.push(String::new()),
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_publish_body_unreadable",
                    agent_id = %agent_id,
                    file = %filename,
                    err = %e,
                    "工作区编译产物不可读，跳过编译发布"
                );
                return PublishOutcome::Skipped;
            }
        }
    }

    // 脚本是唯一决策入口：缺文件或空内容都不能发布，否则会产出无法运行的空壳产物。
    if bodies[2].trim().is_empty() {
        crate::sys_warn!(
            ctx,
            "reflex_publish_script_empty",
            agent_id = %agent_id,
            "决策脚本 script.rhai 缺失或为空，跳过编译发布"
        );
        return PublishOutcome::Skipped;
    }

    // 协议快照：从技能 IDL 的 bindings 编译，是「平台侧基础操作集合」的权威清单。
    let protocols = crate::service::domain::runtime::reflex_brain::load_game_protocols(
        ctx, agent_id, &artifact,
    )
    .await;
    let snapshot = protocol_snapshot(&artifact, &protocols);
    if snapshot.bindings.is_empty() && !artifact.game_id.trim().is_empty() && !protocols.is_empty()
    {
        crate::sys_warn!(
            ctx,
            "reflex_protocol_game_mismatch",
            game_id = %artifact.game_id,
            available = ?protocols.iter().map(|p| p.game_id.as_str()).collect::<Vec<_>>(),
            "产物 game_id 与所选技能协议不匹配，发布空协议快照"
        );
    }
    let protocol_text = serde_json::to_string_pretty(&snapshot).unwrap_or_default();

    // 工作区留一份可读副本（Prompt 只给路径），Agent 可 fs_read 但不该手改。
    let protocol_path = compiled_path(&base, &user_id, agent_id, REFLEX_PROTOCOL_FILE);
    if let Some(parent) = protocol_path.parent()
        && let Err(e) = tokio::fs::create_dir_all(parent).await
    {
        crate::sys_warn!(
            ctx,
            "reflex_publish_protocol_dir_failed",
            path = %parent.display(),
            err = %e,
            "协议快照目录创建失败（不阻断任务产物发布）"
        );
    }
    if let Err(e) = tokio::fs::write(&protocol_path, protocol_text.as_bytes()).await {
        crate::sys_warn!(
            ctx,
            "reflex_publish_protocol_write_failed",
            path = %protocol_path.display(),
            err = %e,
            "协议快照写回工作区失败（不阻断任务产物发布）"
        );
    }

    // 一次列表查出任务下已有产物，避免每份产物各查一次。
    let existing = match load_existing_artifacts(ctx, project_id, task_id).await {
        Ok(existing) => existing,
        Err(e) => {
            crate::sys_warn!(
                ctx,
                "reflex_publish_query_failed",
                task_id = %task_id,
                err = %e,
                "查询任务产物失败，跳过本次编译发布"
            );
            return PublishOutcome::Failed;
        }
    };

    let mut all_ok = true;
    for (name, file_name, text, mime) in [
        (
            REFLEX_MANUAL_NAME,
            REFLEX_MANUAL_FILE,
            bodies[0].as_str(),
            "text/markdown",
        ),
        (
            REFLEX_GAME_MANUAL_NAME,
            REFLEX_GAME_MANUAL_FILE,
            bodies[1].as_str(),
            "text/markdown",
        ),
        (
            REFLEX_SCRIPT_NAME,
            REFLEX_SCRIPT_FILE,
            bodies[2].as_str(),
            "text/plain",
        ),
        (
            REFLEX_PROTOCOL_NAME,
            REFLEX_PROTOCOL_FILE,
            protocol_text.as_str(),
            "application/json",
        ),
    ] {
        if !upsert_task_artifact(
            ctx, project_id, task_id, &existing, name, file_name, text, mime,
        )
        .await
        {
            all_ok = false;
        }
    }

    if !all_ok {
        return PublishOutcome::Failed;
    }
    crate::sys_info!(
        ctx,
        "reflex_publish_done",
        agent_id = %agent_id,
        project_id = %project_id,
        task_id = %task_id,
        game_id = %artifact.game_id,
        protocol_actions = ?snapshot.bindings.keys().collect::<Vec<_>>(),
        "反射产物已编译发布到任务产物"
    );
    PublishOutcome::Published
}

/// 选出与产物 `game_id` 匹配的协议。
///
/// 匹配不上时**不能**随便拿第一份：那会把别的游戏的操作集合发布成当前协议。
/// 只有产物还没判断出游戏（game_id 为空）时才取第一份；否则给空快照。
fn protocol_snapshot(artifact: &ReflexArtifact, protocols: &[GameProtocol]) -> GameProtocol {
    let matched = if artifact.game_id.trim().is_empty() {
        protocols.first()
    } else {
        protocols
            .iter()
            .find(|p| p.game_id.eq_ignore_ascii_case(&artifact.game_id))
    };
    matched.cloned().unwrap_or_else(|| GameProtocol {
        game_id: artifact.game_id.trim().to_string(),
        ..Default::default()
    })
}

/// 任务下已有产物索引：`(name, file_path) → artifact_id`。
type ExistingArtifacts = HashMap<(String, String), String>;

/// 一次列表拿全任务产物，供后续按名称约定 upsert。
async fn load_existing_artifacts(
    ctx: &RequestContext,
    project_id: &str,
    task_id: &str,
) -> common::error::Result<ExistingArtifacts> {
    let page = project::domain()
        .artifact_manage()
        .list(
            ctx.clone(),
            ListArtifactsParams {
                project_id: project_id.to_string(),
                task_id: Some(task_id.to_string()),
                file_type: None,
                source_type: Some(ArtifactSourceType::GeneratedContent),
                pagination: PaginationParams {
                    limit: Some(200),
                    offset: Some(0),
                },
            },
        )
        .await?;
    Ok(page
        .items
        .into_iter()
        .map(|a| {
            (
                (a.po.name.clone(), a.po.file_meta.0.file_path.clone()),
                a.po.id,
            )
        })
        .collect())
}

/// 按名称约定 upsert 单份任务产物：存在则覆盖正文，不存在则新建。
///
/// 返回是否写入成功；任何失败只告警，由调用方汇总为 `PublishOutcome::Failed`。
#[allow(clippy::too_many_arguments)]
async fn upsert_task_artifact(
    ctx: &RequestContext,
    project_id: &str,
    task_id: &str,
    existing: &ExistingArtifacts,
    name: &str,
    file_name: &str,
    content: &str,
    mime_type: &str,
) -> bool {
    let manage = project::domain();
    if let Some(id) = existing.get(&(name.to_string(), file_name.to_string())) {
        match manage
            .artifact_manage()
            .update_artifact(
                ctx.clone(),
                id,
                Some(content.as_bytes().to_vec()),
                None,
                None,
                None,
                None,
            )
            .await
        {
            Ok(_) => true,
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_publish_update_failed",
                    name = %name,
                    artifact_id = %id,
                    err = %e,
                    "更新任务产物失败"
                );
                false
            }
        }
    } else {
        match manage
            .artifact_manage()
            .create_generated_artifact(
                ctx.clone(),
                project_id.to_string(),
                Some(task_id.to_string()),
                name.to_string(),
                "反射编译产物（框架自动生成，勿手改）".to_string(),
                content.as_bytes().to_vec(),
                file_name.to_string(),
                mime_type.to_string(),
                FileType::Document,
                vec!["reflex".to_string()],
                ctx.uid(),
            )
            .await
        {
            Ok(_) => true,
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_publish_create_failed",
                    name = %name,
                    task_id = %task_id,
                    err = %e,
                    "创建任务产物失败"
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protocol(game_id: &str) -> GameProtocol {
        GameProtocol {
            game_id: game_id.to_string(),
            version: 1,
            bindings: HashMap::new(),
            batch: None,
            state: None,
        }
    }

    #[test]
    fn snapshot_prefers_matching_game_case_insensitive() {
        let artifact = ReflexArtifact {
            game_id: "Bomberman".to_string(),
            ..Default::default()
        };
        let protocols = [protocol("tetris"), protocol("bomberman")];
        assert_eq!(
            protocol_snapshot(&artifact, &protocols).game_id,
            "bomberman"
        );
    }

    #[test]
    fn snapshot_uses_first_only_when_game_unknown() {
        let artifact = ReflexArtifact::default();
        let protocols = [protocol("tetris"), protocol("bomberman")];
        assert_eq!(protocol_snapshot(&artifact, &protocols).game_id, "tetris");
    }

    #[test]
    fn snapshot_stays_empty_on_game_mismatch() {
        let artifact = ReflexArtifact {
            game_id: "contra".to_string(),
            ..Default::default()
        };
        let protocols = [protocol("tetris")];
        let snapshot = protocol_snapshot(&artifact, &protocols);
        assert_eq!(snapshot.game_id, "contra");
        assert!(snapshot.bindings.is_empty());
    }
}
