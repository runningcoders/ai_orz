//! Handler: register_artifact_from_path - Register a file as artifact

use super::mime_util;
use super::response;
use crate::pkg::RequestContext;
use crate::pkg::paths;
use crate::service::domain::project;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::artifact::{ArtifactDetail, RegisterArtifactFromPathParams};
use common::error::{Result, bail_err, err};

/// Register an existing file (in agent's directory) as an artifact.
///
/// The file will be **copied** to artifact storage. Source file is preserved
/// so the agent can continue working on it.
///
/// 幂等注册：同 project/task 下已存在「同名 + 同文件名」的 GeneratedContent 产物时，
/// 本次调用按**更新**处理（覆盖既有产物的正文与元数据），不新建重复记录。
/// 这让「先写好文件、每轮再注册」的反射产物不会在任务里堆出大量同名产物。
#[register_handler_tool(
    id = "register_artifact_from_path",
    name = "Register Local File as Artifact",
    description = "Register a file that already exists in the calling agent's private workspace as a project artifact: source_path is relative to users/<uid>/agents/<agent_id> and keeps the work/ prefix (e.g. work/reflex/artifact.json, the same file fs_write writes as reflex/artifact.json). The file is copied into artifact storage while the original stays in place. Idempotent: if an artifact with the same name and file name already exists in the same project/task, its stored content is replaced instead of creating a duplicate. Returns the artifact detail, whose ID can be referenced in messages as [name](artifact:id). Requires an agent and user context; missing files or paths escaping the agent's private directory are rejected.",
    params = "common::api::RegisterArtifactFromPathParams",
    // Reflex 产物发布链路：先 fs_write 落索引、再本工具注册触发编译发布。
    // 只挂 project_management 时与 fs_read/fs_write 的 `fs` 包在预置 Agent 上没有交集
    // ⇒ 提示词里的发布步骤是静默空引导。与写侧同挂 fs，装 fs 包即得完整链路。
    tags = "project_management, fs"
)]
#[generate_http_handler]
pub async fn register_artifact_from_path(
    ctx: RequestContext,
    params: RegisterArtifactFromPathParams,
) -> Result<ArtifactDetail> {
    let agent_id = ctx.agent_id().ok_or_else(|| {
        err!(
            InvalidRequest,
            "agent_id is required for register_artifact_from_path"
        )
    })?;

    let current_user_id = ctx.uid();
    if current_user_id.is_empty() {
        bail_err!(InvalidRequest, "当前请求缺少用户上下文");
    }
    if params.project_id.trim().is_empty() {
        bail_err!(InvalidRequest, "project_id不能为空");
    }
    if params.name.trim().is_empty() {
        bail_err!(InvalidRequest, "name不能为空");
    }
    if params.source_path.trim().is_empty() {
        bail_err!(InvalidRequest, "source_path不能为空");
    }

    // 根对齐 fs_write：写侧落 users/{uid}/agents/{aid}/work/reflex/artifact.json，
    // 对应 source_path=work/reflex/artifact.json（相对 users/{uid}/agents/{aid}）。
    // 历史实现拿系统维度的 agents/{aid} 作根，与写侧分裂，文件明明存在却报「源文件不存在」。
    let base = crate::config::get().base_data_path();
    let agent_dir = paths::user_agent_data_dir(&base, &current_user_id, agent_id);
    let source_path = agent_dir.join(&params.source_path);

    // Security: source path must be under agent's private directory (prevent traversal)
    let source_canonical = source_path.canonicalize().map_err(|_| {
        err!(
            InvalidRequest,
            "源文件不存在或无法访问: {}",
            params.source_path
        )
    })?;
    let agent_dir_canonical = agent_dir
        .canonicalize()
        .map_err(|_| err!(Internal, "Agent private directory not accessible"))?;
    if !source_canonical.starts_with(&agent_dir_canonical) {
        bail_err!(
            InvalidRequest,
            "source_path 越界：必须在 agent 私有目录之下"
        );
    }

    // Validate source file exists and is a file
    let file_metadata = std::fs::metadata(&source_canonical)
        .map_err(|_| err!(InvalidRequest, "源文件不存在: {}", params.source_path))?;
    if !file_metadata.is_file() {
        bail_err!(
            InvalidRequest,
            "source_path 不是文件: {}",
            params.source_path
        );
    }

    // Derive file_name and mime_type
    let file_name = params
        .file_name
        .unwrap_or_else(|| mime_util::basename(&params.source_path));
    // 显式给的 mime 若只是泛型 `application/octet-stream`（非浏览器调用方的常见写法），
    // 与「没给」等价，按文件名后缀补齐真实类型——否则产物详情页会把它当二进制下载。
    let mime_type = common::mime::normalize_or_infer(
        params.mime_type.as_deref().unwrap_or_default(),
        &file_name,
    );
    let file_type = params
        .file_type
        .unwrap_or_else(|| mime_util::infer_file_type(&mime_type));

    // 幂等注册：同 project/task、同名且同文件名的 GeneratedContent 产物视为同一条，
    // 覆盖其正文（“先写好文件再更新”），避免每轮反思都新建一条重复归档。
    // 文件名也要一致：文件名不同说明是另一份产物，仍走新建。
    let existing_id = project::domain()
        .artifact_manage()
        .list(
            ctx.clone(),
            project::ListArtifactsParams {
                project_id: params.project_id.clone(),
                task_id: params.task_id.clone(),
                file_type: None,
                source_type: Some(common::enums::ArtifactSourceType::GeneratedContent),
                pagination: common::api::PaginationParams {
                    limit: Some(100),
                    offset: Some(0),
                },
            },
        )
        .await?
        .items
        .into_iter()
        .find(|artifact| {
            artifact.po.name == params.name
                && artifact.po.task_id == params.task_id
                && artifact.po.file_meta.0.file_path == file_name
        })
        .map(|artifact| artifact.po.id);

    if let Some(artifact_id) = existing_id {
        let content = std::fs::read(&source_canonical)
            .map_err(|e| err!(InvalidRequest, "读取源文件失败: {}", e))?;
        let updated = project::domain()
            .artifact_manage()
            .update_artifact(
                ctx.clone(),
                &artifact_id,
                Some(content),
                None,
                params.description,
                params.tags,
                None,
            )
            .await?;
        // 标准产物事件：无论什么产物都发布，是否相关由消费方按 kind/path 判断。
        let meta = crate::models::events::ArtifactEventMeta::from_artifact(&updated);
        crate::pkg::artifact_events::publish_updated(
            &ctx,
            artifact_kind(file_type),
            agent_id,
            &params.source_path,
            common::constants::utils::current_timestamp_ms(),
            Some(&meta),
        )
        .await;
        return Ok(response::to_detail(&updated));
    }

    let artifact = project::domain()
        .artifact_manage()
        .create_generated_artifact_from_file(
            ctx.clone(),
            params.project_id,
            params.task_id,
            params.name,
            params.description.unwrap_or_default(),
            source_canonical,
            file_name,
            mime_type,
            file_type,
            params.tags.unwrap_or_default(),
            current_user_id,
        )
        .await?;

    // 标准产物事件：无论什么产物都发布，是否相关由消费方按 kind/path 判断。
    let meta = crate::models::events::ArtifactEventMeta::from_artifact(&artifact);
    crate::pkg::artifact_events::publish_created(
        &ctx,
        artifact_kind(file_type),
        agent_id,
        &params.source_path,
        common::constants::utils::current_timestamp_ms(),
        Some(&meta),
    )
    .await;

    Ok(response::to_detail(&artifact))
}

/// 产物分类（标准产物事件的 `kind`）：按文件类型给通用分类，不绑定具体业务。
fn artifact_kind(file_type: common::enums::FileType) -> &'static str {
    match file_type {
        common::enums::FileType::Document => "document",
        common::enums::FileType::Image => "image",
        common::enums::FileType::Audio => "audio",
        common::enums::FileType::Video => "video",
        common::enums::FileType::Binary => "binary",
    }
}
