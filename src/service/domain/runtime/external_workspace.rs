//! 外包 Agent 的任务目录与输入索引：派单前准备目录、派单后回收产出
//!
//! 外包 Agent 不访问我方工具/数据库，文件系统是唯一交接面。输入侧**只做索引、不做拷贝**：
//! - 确定路径的附件/产物：直接把磁盘绝对路径写进任务书，外包自行读取；
//! - 未指定路径的产物：告知在项目目录或 Agent 默认工作目录下按名称/ID 查找；
//! - 超长正文：落 `{agent_private}/tasks/{task_id}/inputs/` 并只给路径指针；
//! - 产出：`{agent_private}/tasks/{task_id}/` 根下直接放交付文件；
//! - 回收：派单返回后扫产出目录（跳过 `inputs/`），逐个主动注册为任务产物。
//!
//! 目录锚点见 [`crate::pkg::paths::external_agent_task_dir`]，与
//! `register_artifact_from_path` 的 Agent 私有根口径一致。

use crate::models::message::Message;
use crate::pkg::RequestContext;
use crate::pkg::paths;
use common::api::PaginationParams;
use common::enums::{ArtifactSourceType, FileType};
use std::path::{Component, Path, PathBuf};

/// 单区块进 prompt 的字符上限：超过则落 `inputs/` 并在 prompt 里给路径
pub(crate) const INLINE_SECTION_LIMIT: usize = 12_000;
/// 单个回扫产物大小上限（10MB），防止外包把临时大文件塞进交付目录
const MAX_OUTPUT_BYTES: u64 = 10 * 1024 * 1024;

/// 一次外派的任务目录
#[derive(Debug, Clone)]
pub(crate) struct ExternalTaskWorkspace {
    pub(crate) task_dir: PathBuf,
    pub(crate) inputs_dir: PathBuf,
}

/// 给外包 Agent 的输入索引项（只给路径，不复制文件）
///
/// `path` 为 `None` 表示物理路径不确定，由外包在项目目录或 Agent 默认工作目录下自行查找。
#[derive(Debug, Clone)]
pub(crate) struct InputRef {
    pub(crate) label: String,
    pub(crate) path: Option<PathBuf>,
}

impl ExternalTaskWorkspace {
    /// 准备任务目录与超长正文落盘目录，并清理上一次派单残留的旧正文与旧产出
    ///
    /// 同一任务可能被重复派单（重试 / 补充消息），不清理会把上一轮的产出文件
    /// 重复注册为产物。失败只告警并降级，不阻断派单。
    pub(crate) async fn prepare(ctx: &RequestContext, agent_id: &str, task_id: &str) -> Self {
        let base = crate::config::get().base_data_path();
        let uid = ctx.uid();
        let uid_ref = (!uid.is_empty()).then_some(uid.as_str());
        let task_dir = paths::external_agent_task_dir(&base, uid_ref, agent_id, task_id);
        let inputs_dir = paths::external_agent_task_inputs_dir(&base, uid_ref, agent_id, task_id);
        if let Err(e) = tokio::fs::create_dir_all(&inputs_dir).await {
            log_warn!(ctx, "external_workspace", "创建外包任务目录失败: {:?}", e);
        } else {
            clear_stale_files(&inputs_dir);
        }
        clear_stale_files(&task_dir);
        Self {
            task_dir,
            inputs_dir,
        }
    }

    /// 将超长正文落盘到 `inputs/`，返回绝对路径供 prompt 指引读取
    pub(crate) async fn spill(
        &self,
        ctx: &RequestContext,
        filename: &str,
        content: &str,
    ) -> Option<PathBuf> {
        let path = self.inputs_dir.join(safe_filename(filename));
        if let Err(e) = tokio::fs::write(&path, content).await {
            log_warn!(ctx, "external_workspace", "超长正文落盘失败: {:?}", e);
            return None;
        }
        Some(path)
    }
}

/// 按产物来源类型解析真实绝对路径；路径不确定 / 远程产物返回 `None`
///
/// 与 `ArtifactPo::resolve_file_abs_path` 同口径：
/// - `GeneratedContent` 在 `{base}/artifacts/projects/{pid}/{aid}/{file_path}`；
/// - `Attachment` 的 `file_path` 相对 `{base}`（`attachments/...`）；
/// - `RemoteUrl` 无本地文件。
pub(crate) fn artifact_abs_path(
    base: &Path,
    source_type: ArtifactSourceType,
    project_id: &str,
    artifact_id: &str,
    file_path: &str,
) -> Option<PathBuf> {
    let relative = Path::new(file_path.trim());
    if relative.as_os_str().is_empty()
        || relative.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    match source_type {
        ArtifactSourceType::GeneratedContent => {
            let path = paths::artifact_path(base, project_id, artifact_id).join(relative);
            path.starts_with(paths::artifacts_dir(base)).then_some(path)
        }
        ArtifactSourceType::Attachment => {
            let path = base.join(relative);
            path.starts_with(paths::attachments_dir(base))
                .then_some(path)
        }
        ArtifactSourceType::RemoteUrl => None,
    }
}

/// 清空目录顶层残留文件（保留 `inputs/` 等子目录，避免删掉交接目录本身）
fn clear_stale_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if matches!(entry.file_type(), Ok(t) if t.is_file() || t.is_symlink()) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 收集消息附件、任务与消息引用产物的路径索引，不复制任何文件
pub(crate) async fn resolve_input_refs(
    ctx: &RequestContext,
    options: &super::types::ThinkingOptions,
    message: &Message,
) -> Vec<InputRef> {
    use crate::models::attachment::AttachmentGetOptions;
    use crate::service::domain::finance;

    let base = crate::config::get().base_data_path();
    let mut refs = Vec::new();
    let mut seen_att = std::collections::HashSet::new();

    for attachment_id in message.attachment_ref_ids() {
        if !seen_att.insert(attachment_id.clone()) {
            continue;
        }
        let fetched = match finance::domain()
            .attachment_manage()
            .get_attachment(
                ctx.clone(),
                &attachment_id,
                AttachmentGetOptions {
                    include_file_content: false,
                },
            )
            .await
        {
            Ok(Some(att)) => Some(att),
            _ => None,
        };
        let label = fetched
            .as_ref()
            .map(|a| a.po.original_name.clone())
            .unwrap_or_else(|| attachment_id.clone());
        let path = fetched.and_then(|a| a.file_abs_path().ok().filter(|p| p.is_file()));
        refs.push(InputRef { label, path });
    }

    let mut artifact_rows: Vec<(String, String, String, String, ArtifactSourceType)> = options
        .task
        .as_ref()
        .and_then(|t| t.artifacts.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|a| (a.id, a.project_id, a.name, a.file_path, a.source_type))
        .collect();
    let mut seen_art: std::collections::HashSet<String> =
        artifact_rows.iter().map(|r| r.0.clone()).collect();
    let (_, ref_arts) = message.resource_ref_ids();
    for id in ref_arts {
        if !seen_art.insert(id.clone()) {
            continue;
        }
        if let Ok(Some(art)) = crate::service::dal::artifact::dal()
            .find_by_id(ctx.clone(), &id)
            .await
        {
            artifact_rows.push((
                art.po.id,
                art.po.project_id,
                art.po.name,
                art.po.file_meta.0.file_path,
                art.po.source_type,
            ));
        }
    }
    for (id, project_id, name, file_path, source_type) in artifact_rows {
        let path = artifact_abs_path(&base, source_type, &project_id, &id, &file_path);
        refs.push(InputRef {
            label: format!("产物「{name}」(ID: {id})"),
            path,
        });
    }
    refs
}

/// 仅保留文件名安全字符，防止路径穿越/非法字符
pub(crate) fn safe_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("file");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let cleaned = cleaned.trim_matches('.');
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned.to_string()
    }
}

/// 扫产出目录顶层文件（跳过 `inputs/`、隐藏文件、符号链接与超限文件）
///
/// 使用 `DirEntry::metadata()`（不跟随符号链接），防止外包放软链指向任意本地文件被读走注册。
pub(crate) fn scan_output_files(task_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(task_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let name = entry.file_name().to_string_lossy().to_string();
            (meta.is_file()
                && !meta.file_type().is_symlink()
                && !name.starts_with('.')
                && meta.len() <= MAX_OUTPUT_BYTES)
                .then(|| entry.path())
        })
        .collect();
    files.sort();
    files
}

/// 把外包产出主动注册为任务产物（同 project/task 同名同文件名走覆盖，幂等）
///
/// 返回已注册产物的资源引用清单，供 `AwakeningResult.collected` 在回发正文里补引用；
/// 单个文件失败只告警，不阻断其余产物与派单回执。
pub(crate) async fn register_outputs(
    ctx: &RequestContext,
    project_id: &str,
    task_id: Option<&str>,
    agent_id: &str,
    files: &[PathBuf],
) -> Vec<crate::models::produced_resource::ProducedResource> {
    if files.is_empty() || project_id.is_empty() || ctx.uid().is_empty() {
        return Vec::new();
    }
    let project_domain = crate::service::domain::project::domain();
    // 分页拉全量既有产物，避免同任务 >100 条时同名覆盖检测失效
    let mut existing = Vec::new();
    let mut offset = 0usize;
    loop {
        match project_domain
            .artifact_manage()
            .list(
                ctx.clone(),
                crate::service::domain::project::ListArtifactsParams {
                    project_id: project_id.to_string(),
                    task_id: task_id.map(str::to_string),
                    file_type: None,
                    source_type: Some(ArtifactSourceType::GeneratedContent),
                    pagination: PaginationParams {
                        limit: Some(100),
                        offset: Some(offset),
                    },
                },
            )
            .await
        {
            Ok(page) => {
                let count = page.items.len();
                let total = page.total;
                existing.extend(page.items);
                offset += count;
                if count == 0 || existing.len() >= total {
                    break;
                }
            }
            Err(e) => {
                log_warn!(
                    ctx,
                    "external_artifact_register",
                    "查询既有产物失败: {:?}",
                    e
                );
                break;
            }
        }
    }

    let mut registered = Vec::new();
    for path in files {
        let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let name = file_name.clone();
        let mime = common::mime::normalize_or_infer("", &file_name);
        let file_type = infer_file_type(&mime);
        let existing_id = existing
            .iter()
            .find(|a| {
                a.po.name == name
                    && a.po.task_id == task_id.map(str::to_string)
                    && a.po.file_meta.0.file_path == file_name
            })
            .map(|a| a.po.id.clone());
        let is_update = existing_id.is_some();
        let result = if let Some(id) = existing_id {
            match std::fs::read(path) {
                Ok(content) => {
                    project_domain
                        .artifact_manage()
                        .update_artifact(ctx.clone(), &id, Some(content), None, None, None, None)
                        .await
                }
                Err(e) => Err(common::error::err!(InvalidRequest, "读取产出失败: {}", e)),
            }
        } else {
            project_domain
                .artifact_manage()
                .create_generated_artifact_from_file(
                    ctx.clone(),
                    project_id.to_string(),
                    task_id.map(str::to_string),
                    name,
                    String::new(),
                    path.clone(),
                    file_name.clone(),
                    mime.clone(),
                    file_type,
                    Vec::new(),
                    ctx.uid(),
                )
                .await
        };
        match result {
            Ok(artifact) => {
                let meta = crate::models::events::ArtifactEventMeta::from_artifact(&artifact);
                let path_arg = &path.to_string_lossy();
                let now = common::constants::utils::current_timestamp_ms();
                if is_update {
                    crate::pkg::artifact_events::publish_updated(
                        ctx,
                        artifact_kind(file_type),
                        agent_id,
                        path_arg,
                        now,
                        Some(&meta),
                    )
                    .await;
                } else {
                    crate::pkg::artifact_events::publish_created(
                        ctx,
                        artifact_kind(file_type),
                        agent_id,
                        path_arg,
                        now,
                        Some(&meta),
                    )
                    .await;
                }
                registered.push(crate::models::produced_resource::ProducedResource {
                    scheme: "artifact",
                    id: artifact.po.id,
                    name: artifact.po.name,
                });
            }
            Err(e) => log_warn!(
                ctx,
                "external_artifact_register",
                "注册外包产出 {} 失败: {:?}",
                file_name,
                e
            ),
        }
    }
    registered
}

fn infer_file_type(mime_type: &str) -> FileType {
    if mime_type.starts_with("image/") {
        FileType::Image
    } else if mime_type.starts_with("video/") {
        FileType::Video
    } else if mime_type.starts_with("audio/") {
        FileType::Audio
    } else if matches!(
        mime_type,
        "application/zip" | "application/gzip" | "application/x-tar"
    ) {
        FileType::Binary
    } else {
        FileType::Document
    }
}

fn artifact_kind(file_type: FileType) -> &'static str {
    match file_type {
        FileType::Document => "document",
        FileType::Image => "image",
        FileType::Audio => "audio",
        FileType::Video => "video",
        FileType::Binary => "binary",
    }
}

#[cfg(test)]
#[path = "external_workspace_tests.rs"]
mod tests;
