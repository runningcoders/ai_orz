//! Backup DAL 模块
//!
//! 职责：数据备份与恢复 - 将数据目录压缩成 tar.gz 归档，
//! 排除 `backups/`、`logs/` 与 `users/*/Library` 子树；通过 `_index.json` 索引管理备份元信息。

use crate::config;
use crate::pkg::RequestContext;
use crate::pkg::background_task::TaskProgressCounter;
use common::error::{Error, Result, err};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use flate2::Compression;
use flate2::write::GzEncoder;
use md5::{Digest, Md5};
use tar::Builder;

// ==================== 数据结构 ====================

/// 单个备份的元信息
///
/// 协议化改造：定义收敛到 `common::api::BackupInfo`（前后端共享），
/// 此处保留 re-export 以兼容 domain 层既有导入路径。
pub use common::api::BackupInfo;

/// 备份索引文件（`_index.json`）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BackupIndex {
    /// 索引结构版本
    pub schema_version: u32,
    /// 所有备份记录
    pub backups: Vec<BackupInfo>,
}

impl Default for BackupIndex {
    fn default() -> Self {
        Self {
            schema_version: 1,
            backups: Vec::new(),
        }
    }
}

// ==================== 单例管理 ====================

static BACKUP_DAL: OnceLock<Arc<dyn BackupDal + Send + Sync>> = OnceLock::new();

/// 获取 Backup DAL 单例
pub fn dal() -> Arc<dyn BackupDal + Send + Sync> {
    BACKUP_DAL.get().cloned().unwrap()
}

/// 初始化 Backup DAL
pub fn init() {
    let _ = BACKUP_DAL.set(Arc::new(BackupDalFsImpl));
}

/// 创建 Backup DAL（返回 trait 对象，用于测试或组合构造）
pub fn new() -> Arc<dyn BackupDal + Send + Sync> {
    Arc::new(BackupDalFsImpl)
}

// ==================== DAL 接口 ====================

/// Backup DAL 接口
#[async_trait::async_trait]
pub trait BackupDal: Send + Sync {
    /// 创建一份新备份并返回其元信息（`progress` 上报已归档文件数与步骤）
    async fn create_backup(
        &self,
        ctx: RequestContext,
        progress: &BackupProgress,
    ) -> Result<BackupInfo>;

    /// 列出所有备份（按 version 降序）
    async fn list_backups(&self, ctx: RequestContext) -> Result<Vec<BackupInfo>>;

    /// 删除指定版本的备份
    async fn delete_backup(&self, ctx: RequestContext, version: u64) -> Result<()>;

    /// 生成指定版本的恢复脚本（bash）
    async fn generate_restore_script(&self, ctx: RequestContext, version: u64) -> Result<String>;
}

// ==================== DAL 实现 ====================

/// 基于文件系统的 Backup DAL 实现
struct BackupDalFsImpl;

/// 备份索引文件名（存放在 `backups/` 目录下）
const INDEX_FILE_NAME: &str = "_index.json";
/// 备份子目录名
const BACKUP_DIR_NAME: &str = "backups";
/// 日志子目录名（备份时排除）
const LOGS_DIR_NAME: &str = "logs";
/// 顶层需要排除的子目录（relative 恰为单组件时命中）
const EXCLUDED_TOP_DIRS: &[&str] = &[BACKUP_DIR_NAME, LOGS_DIR_NAME];
/// 备份超时环境变量名（秒）
const BACKUP_TIMEOUT_ENV: &str = "AI_ORZ_BACKUP_TIMEOUT_SECS";
/// 备份超时默认值（秒）
const DEFAULT_BACKUP_TIMEOUT_SECS: u64 = 1800;
/// 备份总步骤数：1 打包 → 2 算 MD5 → 3 写索引
pub const BACKUP_TOTAL_STEPS: usize = 3;

/// 备份操作互斥锁（create / delete 共用）：同一时刻只允许一个备份/删除操作
static BACKUP_OP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 备份过程进度句柄（任务层创建 → DAL 更新 → 任务快照读取）
///
/// - 文件计数：`TaskProgressCounter`，每归档一个文件 `advance(1)`
/// - 步骤：`current_step` + `step_message`（打包 → 算 MD5 → 写索引）
#[derive(Debug, Clone)]
pub struct BackupProgress {
    counter: TaskProgressCounter,
    current_step: Arc<AtomicUsize>,
    step_message: Arc<Mutex<String>>,
}

impl BackupProgress {
    /// 创建进度句柄（计数 0、步骤 0、文案「等待开始」）
    pub fn new() -> Self {
        Self {
            counter: TaskProgressCounter::new(),
            current_step: Arc::new(AtomicUsize::new(0)),
            step_message: Arc::new(Mutex::new("等待开始".to_string())),
        }
    }

    /// 已归档文件数
    pub fn processed(&self) -> usize {
        self.counter.processed()
    }

    /// 文件计数 +count（每归档一个文件调用一次）
    pub fn advance(&self, count: usize) {
        self.counter.advance(count);
    }

    /// 当前步骤编号（1-based，0 表示尚未开始）
    pub fn current_step(&self) -> usize {
        self.current_step.load(Ordering::SeqCst)
    }

    /// 当前步骤描述
    pub fn step_message(&self) -> String {
        self.step_message.lock().unwrap().clone()
    }

    /// 更新当前步骤（DAL 内部调用）
    pub fn set_step(&self, step: usize, message: &str) {
        self.current_step.store(step, Ordering::SeqCst);
        *self.step_message.lock().unwrap() = message.to_string();
    }
}

impl Default for BackupProgress {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl BackupDal for BackupDalFsImpl {
    async fn create_backup(
        &self,
        ctx: RequestContext,
        progress: &BackupProgress,
    ) -> Result<BackupInfo> {
        // 互斥：create / delete 共用一把锁；拿不到（已有备份 / 删除在跑）→ 409 Conflict
        let _guard = BACKUP_OP_LOCK
            .try_lock()
            .map_err(|_| Error::conflict("备份/删除操作进行中，请稍后再试"))?;

        let data_dir = config::get().base_data_path();
        let progress = progress.clone();

        // tar+gzip 全流程是同步阻塞 IO：整段丢到 blocking 线程池，不占 tokio worker。
        // `_guard` 跨 spawn_blocking + await 持有（tokio MutexGuard 是 Send）。
        let result =
            tokio::task::spawn_blocking(move || create_backup_blocking(&data_dir, &progress))
                .await
                .map_err(|e| Error::internal(format!("backup task join error: {}", e)))?;

        match result {
            Ok(info) => {
                log_info!(
                    ctx,
                    "backup_create",
                    "备份归档完成 file={} size_bytes={}",
                    info.file_name,
                    info.size_bytes
                );
                Ok(info)
            }
            Err(e) => {
                log_warn!(ctx, "backup_create", error = ?e, "备份失败");
                Err(e)
            }
        }
    }

    async fn list_backups(&self, ctx: RequestContext) -> Result<Vec<BackupInfo>> {
        let _ = ctx;
        let data_dir = config::get().base_data_path();
        let backups_dir = data_dir.join(BACKUP_DIR_NAME);

        if !backups_dir.exists() {
            return Ok(Vec::new());
        }

        let index = read_index(&backups_dir)?;
        if index.backups.is_empty() {
            // 防御性：索引为空时扫描 backups 目录重建
            let rebuilt = rebuild_index(&backups_dir)?;
            return Ok(rebuilt);
        }

        // 按 version 降序返回
        let mut backups = index.backups;
        backups.sort_by_key(|x| std::cmp::Reverse(x.version));
        Ok(backups)
    }

    async fn delete_backup(&self, ctx: RequestContext, version: u64) -> Result<()> {
        // 互斥：与 create 共用一把锁（拿不到 → 409）
        let _guard = BACKUP_OP_LOCK
            .try_lock()
            .map_err(|_| Error::conflict("备份/删除操作进行中，请稍后再试"))?;
        let _ = ctx;
        let data_dir = config::get().base_data_path();
        let backups_dir = data_dir.join(BACKUP_DIR_NAME);

        let mut index = read_index(&backups_dir)?;
        let pos = index
            .backups
            .iter()
            .position(|b| b.version == version)
            .ok_or_else(|| err!(ResourceNotFound, "Backup version {} not found", version))?;

        let info = index.backups.remove(pos);
        let file_path = backups_dir.join(&info.file_name);
        if file_path.exists() {
            std::fs::remove_file(&file_path)?;
        }
        // sidecar `.md5` 随归档一并删除（不存在就跳过）
        let md5_path = md5_sidecar_path(&backups_dir, &info.file_name);
        if md5_path.exists() {
            std::fs::remove_file(&md5_path)?;
        }

        write_index(&backups_dir, &index)?;
        Ok(())
    }

    async fn generate_restore_script(&self, ctx: RequestContext, version: u64) -> Result<String> {
        let _ = ctx;
        let data_dir = config::get().base_data_path();
        let backups_dir = data_dir.join(BACKUP_DIR_NAME);

        let index = read_index(&backups_dir)?;
        let info = index
            .backups
            .iter()
            .find(|b| b.version == version)
            .ok_or_else(|| err!(ResourceNotFound, "Backup version {} not found", version))?;

        let backup_file_path = backups_dir.join(&info.file_name);
        let data_dir_str = data_dir.to_string_lossy();

        let script = format!(
            r#"#!/bin/bash
# ai_orz 数据恢复脚本 - 恢复到版本 v{version}
# ⚠️ 警告：此操作将覆盖当前所有数据！

set -e

BACKUP_FILE="{backup_file}"
DATA_DIR="{data_dir}"

echo "请先停止 ai_orz 服务..."

# 备份当前数据
if [ -d "$DATA_DIR" ]; then
    mv "$DATA_DIR" "${{DATA_DIR}}.bak.$(date +%Y%m%d%H%M%S)"
fi

# 创建数据目录并解压
mkdir -p "$DATA_DIR"
tar -xzf "$BACKUP_FILE" -C "$DATA_DIR"

echo "恢复完成，请重启 ai_orz 服务"
"#,
            version = version,
            backup_file = backup_file_path.to_string_lossy(),
            data_dir = data_dir_str,
        );

        Ok(script)
    }
}

// ==================== 辅助函数 ====================

/// 读取备份索引文件。如果文件不存在，返回默认空索引。
fn read_index(backups_dir: &Path) -> Result<BackupIndex> {
    let index_path = backups_dir.join(INDEX_FILE_NAME);
    if !index_path.exists() {
        return Ok(BackupIndex::default());
    }
    let content = std::fs::read_to_string(&index_path)?;
    let index: BackupIndex = serde_json::from_str(&content)
        .map_err(|e| err!(Internal, "Failed to parse backup index: {}", e))?;
    Ok(index)
}

/// 写入备份索引文件（原子写：先写 `_index.json.tmp` 再 rename，防 list_backups 读到半截 JSON）
fn write_index(backups_dir: &Path, index: &BackupIndex) -> Result<()> {
    let index_path = backups_dir.join(INDEX_FILE_NAME);
    let content = serde_json::to_string_pretty(index)
        .map_err(|e| err!(Internal, "Failed to serialize backup index: {}", e))?;
    let tmp_path = backups_dir.join(format!("{}.tmp", INDEX_FILE_NAME));
    std::fs::write(&tmp_path, content)?;
    if let Err(e) = std::fs::rename(&tmp_path, &index_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    Ok(())
}

/// 排除判据：相对 data root 的路径是否整棵排除（纯函数）
///
/// - 顶层 `backups` / `logs`（relative 恰为单组件）→ 排除；
/// - `users/<任意>/Library` 前三段（`Library/Caches`、`Library/pnpm` 等都在树下）→ 整棵排除；
/// - 其余一律不排（`users/<uid>/personal`、`users/<uid>/.cargo` 之类不碰）。
fn is_excluded(relative: &Path) -> bool {
    let comps: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if comps.len() == 1 && EXCLUDED_TOP_DIRS.contains(&comps[0].as_str()) {
        return true;
    }
    comps.len() >= 3 && comps[0] == "users" && comps[2] == "Library"
}

/// 递归把目录内容添加到 tar builder
///
/// - `builder`: tar Builder
/// - `root`: 数据根目录（用于计算归档内相对路径与排除判据）
/// - `current`: 当前正在遍历的目录
/// - `deadline`: 打包截止时刻（循环内逐条检查，到点 Err，文本含 timeout）
/// - `progress`: 进度句柄（每归档一个文件 `advance(1)`）
fn append_dir_recursive<W: std::io::Write>(
    builder: &mut Builder<W>,
    root: &Path,
    current: &Path,
    deadline: Instant,
    progress: &BackupProgress,
) -> Result<()> {
    let entries = std::fs::read_dir(current)?;
    for entry in entries {
        if Instant::now() >= deadline {
            return Err(err!(
                Internal,
                "backup timeout: 打包超时（已归档 {} 个文件）",
                progress.processed()
            ));
        }
        let entry = entry?;
        let path = entry.path();

        // 归档内相对路径（用正斜杠以保证跨平台解压）
        let relative = path.strip_prefix(root).unwrap_or(&path);
        // 排除判据：顶层 backups/logs + users/*/Library 整棵
        if is_excluded(relative) {
            continue;
        }
        let tar_path = to_tar_path(relative);

        let metadata = std::fs::symlink_metadata(&path)?;
        let file_type = metadata.file_type();

        if file_type.is_dir() {
            builder.append_dir(&tar_path, &path)?;
            append_dir_recursive(builder, root, &path, deadline, progress)?;
        } else if file_type.is_file() {
            let mut file = std::fs::File::open(&path)?;
            builder.append_file(&tar_path, &mut file)?;
            // 已归档文件数 +1（任务 step_message 拼「（已处理 N 个文件）」）
            progress.advance(1);
        } else if file_type.is_symlink()
            && let Ok(target) = std::fs::read_link(&path)
        {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_mtime(system_time_to_secs(metadata.modified().ok()));
            header.set_link_name(target.as_path())?;
            header.set_cksum();
            let mut empty = std::io::empty();
            builder.append_data(&mut header, &tar_path, &mut empty)?;
        }
        // 其他类型（fifo、socket 等）跳过
    }
    Ok(())
}

/// 把 `SystemTime` 转为 unix 秒数
fn system_time_to_secs(t: Option<std::time::SystemTime>) -> u64 {
    match t {
        Some(t) => t
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        None => 0,
    }
}

/// 把 `&Path` 转换为正斜杠分隔的字符串，作为 tar 内部路径
fn to_tar_path(p: &Path) -> String {
    p.components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

/// 计算文件的 MD5 哈希（十六进制小写）
fn compute_file_md5(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Md5::new();
    let mut buffer = [0u8; 8192];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let digest = hasher.finalize();
    Ok(format!("{:x}", digest))
}

/// 扫描 `backups/` 目录下的 `.tar.gz` 文件，重建索引（防御性）
fn rebuild_index(backups_dir: &Path) -> Result<Vec<BackupInfo>> {
    let mut backups = Vec::new();
    let entries = std::fs::read_dir(backups_dir)?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".tar.gz") {
            continue;
        }
        // 从文件名解析版本号 `v{version}_...`
        let version = name
            .strip_prefix('v')
            .and_then(|s| s.split('_').next())
            .and_then(|s| s.parse::<u64>().ok());
        let metadata = std::fs::metadata(&path)?;
        let modified = metadata
            .modified()
            .ok()
            .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_default();
        // md5 从 sidecar `.md5` 读（缺失 → 空串）；不再全量读归档算 MD5（rebuild 不再慢）
        let md5 = read_md5_sidecar(backups_dir, &name);
        backups.push(BackupInfo {
            version: version.unwrap_or(0),
            timestamp: modified,
            file_name: name,
            size_bytes: metadata.len(),
            md5,
        });
    }
    backups.sort_by_key(|x| std::cmp::Reverse(x.version));
    Ok(backups)
}

/// sidecar MD5 文件路径：`<file_name>.md5`
fn md5_sidecar_path(backups_dir: &Path, file_name: &str) -> PathBuf {
    backups_dir.join(format!("{}.md5", file_name))
}

/// 写 MD5 sidecar（单行 32 hex，内容就是刚算好的 md5）
fn write_md5_sidecar(backups_dir: &Path, file_name: &str, md5: &str) -> Result<()> {
    std::fs::write(md5_sidecar_path(backups_dir, file_name), md5)?;
    Ok(())
}

/// 读 MD5 sidecar（缺失 / 读失败 → 空串 ""）
fn read_md5_sidecar(backups_dir: &Path, file_name: &str) -> String {
    match std::fs::read_to_string(md5_sidecar_path(backups_dir, file_name)) {
        Ok(s) => s.trim().to_string(),
        Err(_) => String::new(),
    }
}

/// 备份超时秒数（`AI_ORZ_BACKUP_TIMEOUT_SECS`；缺失 / 非法 / 0 → 默认 1800）
fn backup_timeout_secs() -> u64 {
    parse_backup_timeout(std::env::var(BACKUP_TIMEOUT_ENV).ok().as_deref())
}

/// 解析备份超时秒数（纯函数）
fn parse_backup_timeout(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_BACKUP_TIMEOUT_SECS)
}

/// 打包写临时文件 `<file_name>.tmp`（gzip tar）。调用方负责 rename / 失败清理。
fn write_archive_tmp(
    tmp_path: &Path,
    data_dir: &Path,
    deadline: Instant,
    progress: &BackupProgress,
) -> Result<()> {
    let file = std::fs::File::create(tmp_path)?;
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(encoder);
    append_dir_recursive(&mut builder, data_dir, data_dir, deadline, progress)?;
    // 关闭 builder 与 encoder，写出 gzip 尾部
    let encoder = builder.into_inner()?;
    let mut file = encoder.finish()?;
    file.flush()?;
    Ok(())
}

/// 备份全流程（打包 → 算 MD5 → 写 sidecar → 写索引），在 `spawn_blocking` 线程里跑
fn create_backup_blocking(data_dir: &Path, progress: &BackupProgress) -> Result<BackupInfo> {
    let backups_dir = data_dir.join(BACKUP_DIR_NAME);
    std::fs::create_dir_all(&backups_dir)?;

    // 读取现有索引，计算下一个版本号
    let mut index = read_index(&backups_dir)?;
    let next_version = index.backups.iter().map(|b| b.version).max().unwrap_or(0) + 1;

    // 生成时间戳与文件名
    let now = Utc::now();
    let timestamp = now.to_rfc3339();
    let file_name = format!("v{}_{}.tar.gz", next_version, now.format("%Y%m%d_%H%M%S"));
    let backup_file_path = backups_dir.join(&file_name);
    // 原子写：先写 `<file_name>.tmp`（后缀不是 .tar.gz → rebuild_index 不会把半成品扫成备份），
    // 写完再 rename 到最终名；中途 Err 删掉 .tmp 不留垃圾。
    let tmp_path = backups_dir.join(format!("{}.tmp", file_name));

    // 步骤 1/3：打包
    progress.set_step(1, "正在打包数据");
    let deadline = Instant::now() + Duration::from_secs(backup_timeout_secs());
    if let Err(e) = write_archive_tmp(&tmp_path, data_dir, deadline, progress) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp_path, &backup_file_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    // 步骤 2/3：算 MD5
    progress.set_step(2, "正在计算 MD5");
    let metadata = std::fs::metadata(&backup_file_path)?;
    let size_bytes = metadata.len();
    let md5 = compute_file_md5(&backup_file_path)?;
    // sidecar `.md5`：rebuild_index 直接读它，不再全量读归档算 MD5
    write_md5_sidecar(&backups_dir, &file_name, &md5)?;

    let info = BackupInfo {
        version: next_version,
        timestamp,
        file_name,
        size_bytes,
        md5,
    };

    // 步骤 3/3：写索引（追加新记录后原子写）
    progress.set_step(3, "正在写索引");
    index.backups.push(info.clone());
    write_index(&backups_dir, &index)?;

    Ok(info)
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
