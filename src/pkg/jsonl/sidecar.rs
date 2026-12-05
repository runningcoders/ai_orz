//! JSONL 旁车索引的通用底层（sidecar index）
//!
//! 一个 trace 目录只维护**一个** `{trace_dir}/index.idx`，覆盖目录下所有数据分片
//! （`YYYYMMDD.jsonl` / `YYYYMMDD-NNN.jsonl`）。索引每行是一条 [`IndexRecord<F>`]，
//! 其中 `date` 是所属分片键，`offset`/`len` 是该行在**该分片内**的字节坐标，
//! `fields` 是业务自定义的小过滤字段（不含 input/rounds 这类大文本原文）。
//! 查询只读小索引做过滤/排序/分页，再按 `(分片键, 字节坐标)` seek 回原文只反序列化
//! 命中行——把「全目录 + 全文件 + 每行全量反序列化」降到 O(索引大小 + 命中行载荷)。
//!
//! ## 为什么合并成单索引
//!
//! 索引体量只有原文的个位数百分比（think trace 实测 3~7%），但按大小分片后文件数
//! 会随时间线性增长（本地已有单 agent 40 个 `.idx`、tools 目录 80 个）。每个分片配
//! 一个索引文件带来的 inode / 打开 / 遍历开销远大于索引内容本身，因此把同一目录下
//! 所有分片的索引行合并进一个 `index.idx`，用 `date` 字段区分来源分片。
//!
//! ## 一致性不变量
//!
//! 每个分片 `d` 各自维护 watermark：`index.idx` 中 `date == d` 的最后一条记录的
//! `offset + len` **恒 ≤ 该分片原文文件大小**。
//! - 写时维护在原文 append 成功后、且调用方持有 `APPEND_LOCK` 的临界区内追加索引；
//! - 崩溃 / 索引写失败只会让某个分片的 watermark 落后，由读路径 [`Self::ensure_fresh`]
//!   按分片补齐；
//! - 索引出现坏行时全量重建；索引头部缺失（前缀存在可解析行却未索引）时也重建。
//!   重建是**目录级**的（清空整个索引重扫所有分片），不按分片局部重建：坏行不携带
//!   分片键，无法安全判定它属于哪一段，宁可多扫也不能丢记录。
//!
//! ⚠️ 「索引头部缺失」**不能**用「首条记录 offset != 0」判定：原文首行本身是坏行时，
//! 首条合法记录的 offset 必然 > 0，那样会误判成永久重建，并在并发查询下因反复
//! `set_len(0)` 让另一个查询读到半截索引。正确判定见 [`Self::prefix_has_parseable_line`]。
//!
//! 索引是纯派生数据：删掉 `index.idx` 后下次查询自动重建，不影响原文。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// 单目录总索引的固定文件名（不带分片键）
pub const INDEX_FILENAME: &str = "index.idx";

/// 旧版按分片命名的索引后缀（`YYYYMMDD.jsonl.idx` / `YYYYMMDD-NNN.jsonl.idx`）
///
/// 仅用于首次查询时把存量索引迁移进 `index.idx`，迁移成功后删除旧文件。
pub(crate) const LEGACY_INDEX_SUFFIX: &str = ".jsonl.idx";

/// 一条索引记录：所属分片 + 分片内字节坐标 + 业务过滤字段
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexRecord<F> {
    /// 所属数据分片键（`YYYYMMDD` 或 `YYYYMMDD-NNN`）
    ///
    /// 旧版索引没有该字段，`#[serde(default)]` 让迁移读取时不失败；
    /// 迁移时会按旧文件名补全后再写入总索引。
    #[serde(default)]
    pub date: String,
    pub offset: u64,
    pub len: u64,
    pub fields: F,
}

impl<F> IndexRecord<F> {
    pub fn end_offset(&self) -> u64 {
        self.offset + self.len
    }
}

/// 数据文件名是否是可识别的分片键：`YYYYMMDD` 或 `YYYYMMDD-NNN`。
///
/// 按大小分片后同一天会有多个文件；索引记录用同一个键标记来源，因此这里必须放行
/// 带序号的 stem，否则新增分片对查询不可见（原文写了却永远读不到）。
fn is_shard_stem(stem: &str) -> bool {
    if stem.len() < 8 || !stem.as_bytes()[..8].iter().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if stem.len() == 8 {
        return true;
    }
    stem.as_bytes()[8] == b'-'
        && stem.len() > 9
        && stem.as_bytes()[9..].iter().all(|b| b.is_ascii_digit())
}

/// 校验结果（内部，目录级聚合）
struct Inspect {
    /// 每个分片的 watermark（`offset + len` 最大值），键为分片键
    watermarks: HashMap<String, u64>,
    /// 每个分片首条索引记录的 offset（用于判定「头部缺失」）
    first_offsets: HashMap<String, u64>,
    /// 索引文件自身含无法反序列化的坏行
    bad_record: bool,
}

/// 旁车索引句柄：只持有 trace 目录，无全局状态，便于临时目录隔离测试
#[derive(Debug, Clone)]
pub struct JsonlSidecar<F> {
    trace_dir: PathBuf,
    _marker: PhantomData<fn() -> F>,
}

impl<F> JsonlSidecar<F>
where
    F: Serialize + DeserializeOwned,
{
    pub fn new(trace_dir: PathBuf) -> Self {
        Self {
            trace_dir,
            _marker: PhantomData,
        }
    }

    fn data_path(&self, date: &str) -> PathBuf {
        self.trace_dir.join(format!("{date}.jsonl"))
    }

    fn index_path(&self) -> PathBuf {
        self.trace_dir.join(INDEX_FILENAME)
    }

    /// 列出有原文的分片键（`YYYYMMDD` 或 `YYYYMMDD-NNN`，按文件名排序保证恢复顺序稳定）
    pub fn data_dates(&self) -> Result<Vec<String>> {
        let mut dates = Vec::new();
        if !self.trace_dir.exists() {
            return Ok(dates);
        }
        for entry in fs::read_dir(&self.trace_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext == "jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !is_shard_stem(stem) {
                continue;
            }
            dates.push(stem.to_string());
        }
        dates.sort();
        Ok(dates)
    }

    /// 写时维护：在原文已写、且调用方持有 `APPEND_LOCK` 的临界区内追加一条索引。
    ///
    /// 索引写失败返回 Err，但调用方只告警不传播——原文已落盘，最多索引落后，
    /// 读路径会按分片补齐。本方法自身不拿锁（已在锁内），避免重入死锁。
    pub fn append_record(&self, date: &str, offset: u64, len: u64, fields: F) -> Result<()> {
        let record = IndexRecord {
            date: date.to_string(),
            offset,
            len,
            fields,
        };
        let mut line = serde_json::to_string(&record)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.index_path())?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(())
    }

    /// 读总索引全部记录（坏行跳过）。正常路径只读这个轻量文件，不碰原文大载荷。
    pub fn read_records(&self) -> Result<Vec<IndexRecord<F>>> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        let file = File::open(path)?;
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<IndexRecord<F>>(&line) {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// 按字节坐标精确读回一行原文并反序列化（O(命中行载荷)，不扫整文件）
    pub fn read_line_at<T: DeserializeOwned>(
        &self,
        date: &str,
        offset: u64,
        len: u64,
    ) -> Result<T> {
        let mut file = File::open(self.data_path(date))?;
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; len as usize];
        file.read_exact(&mut buf)?;
        let line = std::str::from_utf8(&buf)?.trim_end_matches('\n');
        Ok(serde_json::from_str(line)?)
    }

    /// **在 `APPEND_LOCK` 临界区内**一次性完成「迁移存量 + 恢复 + 读取」。
    ///
    /// 把 `ensure_fresh`（可能 `set_len(0)` 全量重建）与 `read_records` 绑进同一把锁，
    /// 消除「线程 A 重建清空索引 / 线程 B 正读到半截」的竞态。三类适配层的查询统一走这里。
    pub fn records_fresh(
        &self,
        parse: impl Fn(&[u8], u64) -> Option<F>,
    ) -> Result<Vec<IndexRecord<F>>> {
        self.migrate_legacy_if_needed()?;
        self.ensure_fresh(parse)?;
        self.read_records()
    }

    /// 把旧版分片索引（`{date}.jsonl.idx`）合并进总索引后删除。
    ///
    /// 只在检测到旧文件且总索引尚不存在时迁移；已有总索引说明新路径已生效，
    /// 旧文件直接清理即可（索引是派生数据，缺失记录会在 `ensure_fresh` 按分片补齐）。
    /// 调用方必须持有 `APPEND_LOCK`。
    fn migrate_legacy_if_needed(&self) -> Result<()> {
        if !self.trace_dir.exists() {
            return Ok(());
        }
        let mut legacy: Vec<(String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.trace_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(date) = name.strip_suffix(LEGACY_INDEX_SUFFIX) else {
                continue;
            };
            if !is_shard_stem(date) {
                continue;
            }
            legacy.push((date.to_string(), entry.path()));
        }
        if legacy.is_empty() {
            return Ok(());
        }

        let index_path = self.index_path();
        if !index_path.exists() {
            let mut migrated = Vec::new();
            for (date, path) in &legacy {
                let file = File::open(path)?;
                for line in BufReader::new(file).lines() {
                    let line = line?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Ok(mut record) = serde_json::from_str::<IndexRecord<F>>(&line) {
                        if record.date.is_empty() {
                            record.date = date.clone();
                        }
                        migrated.push(record);
                    }
                }
            }
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&index_path)?;
            for record in migrated {
                let mut encoded = serde_json::to_string(&record)?;
                encoded.push('\n');
                file.write_all(encoded.as_bytes())?;
            }
            file.flush()?;
        }
        // 索引是纯派生数据：迁移完成（或已有总索引）后旧文件已无价值，清理掉避免
        // 每分片一个索引文件的 inode 开销继续累积。
        for (_, path) in legacy {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// 读索引，检查其自身完整性与**各分片** watermark。调用方必须持有 `APPEND_LOCK`。
    fn inspect(&self) -> Result<Inspect> {
        let mut watermarks: HashMap<String, u64> = HashMap::new();
        let mut first_offsets: HashMap<String, u64> = HashMap::new();
        let path = self.index_path();
        if !path.exists() {
            return Ok(Inspect {
                watermarks,
                first_offsets,
                bad_record: false,
            });
        }
        let file = File::open(path)?;
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<IndexRecord<F>>(&line) {
                Ok(record) => {
                    let end = record.end_offset();
                    let watermark = watermarks.entry(record.date.clone()).or_insert(0);
                    *watermark = (*watermark).max(end);
                    first_offsets.entry(record.date).or_insert(record.offset);
                }
                Err(_) => {
                    return Ok(Inspect {
                        watermarks: HashMap::new(),
                        first_offsets: HashMap::new(),
                        bad_record: true,
                    });
                }
            }
        }
        Ok(Inspect {
            watermarks,
            first_offsets,
            bad_record: false,
        })
    }

    /// 原文 `[0, prefix_len)` 内是否存在可解析行。
    ///
    /// 用于精确判定「索引头部缺失」：若这段原文里有能解析成 `F` 的行，说明本该被索引
    /// 却不在索引里（头部被删/截断）→ 需要重建；若整段都是坏行，则是原文首行损坏的
    /// 正常结果 → 不重建。彻底替代会误判的 `first_offset != 0`。
    fn prefix_has_parseable_line(
        &self,
        data_path: &Path,
        prefix_len: u64,
        parse: &impl Fn(&[u8], u64) -> Option<F>,
    ) -> Result<bool> {
        let file = File::open(data_path)?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut pos = 0u64;
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 || pos + read as u64 > prefix_len {
                break;
            }
            if parse(&line, 0).is_some() {
                return Ok(true);
            }
            pos += read as u64;
        }
        Ok(false)
    }

    /// 数原文前 `end` 字节内的换行符个数 = 这段区间覆盖的物理行数。
    ///
    /// 增量补齐的物理行号起点用这个真实值，而非「索引合法记录数」——后者在原文含坏行时
    /// 会偏小（坏行不落索引却占物理行），导致 memory 引用链的 `line_number` 错位读到别的行。
    fn count_physical_lines(&self, data_path: &Path, end: u64) -> Result<u64> {
        let mut file = File::open(data_path)?;
        let mut buf = [0u8; 8192];
        let mut remaining = end;
        let mut count = 0u64;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let seg_start = end - remaining;
            file.seek(SeekFrom::Start(seg_start))?;
            let read = file.read(&mut buf[..want])?;
            if read == 0 {
                break;
            }
            count += buf[..read].iter().filter(|&&b| b == b'\n').count() as u64;
            remaining -= read as u64;
        }
        Ok(count)
    }

    /// 确保总索引与**所有分片**同步。**调用方必须持有 `APPEND_LOCK`**（防与写并发）。
    ///
    /// `parse` 把原文行字节 + 该行的物理行号（0-based，分片内）解析成过滤字段 `F`；
    /// 返回 `None` 表示该行不可解析，跳过（与读索引跳过坏行同口径）。行号按物理行
    /// 递增（坏行也占号），与 append-only 原文严格对齐——memory 的引用链坐标依赖它。
    /// 只索引到每个分片最后一个完整 `\n`，残片留给下次。
    pub fn ensure_fresh(&self, parse: impl Fn(&[u8], u64) -> Option<F>) -> Result<()> {
        let dates = self.data_dates()?;
        if dates.is_empty() {
            return Ok(());
        }
        let inspect = self.inspect()?;

        // 逐分片判断是否需要全量重建：头部缺失或 watermark 超过文件长度。
        // 坏行不带分片键，一旦出现就只能目录级全量重建。
        let mut need_rebuild = inspect.bad_record;
        for date in &dates {
            let data_path = self.data_path(date);
            if !data_path.exists() {
                continue;
            }
            let data_len = fs::metadata(&data_path)?.len();
            let watermark = inspect.watermarks.get(date).copied().unwrap_or(0);
            if watermark > data_len {
                need_rebuild = true;
                break;
            }
            let head_missing = inspect.first_offsets.get(date).is_some_and(|offset| {
                *offset > 0
                    && self
                        .prefix_has_parseable_line(&data_path, *offset, &parse)
                        .unwrap_or(true)
            });
            if head_missing {
                need_rebuild = true;
                break;
            }
        }

        // 没有重建需求时，逐分片检查是否有尾部增量要补。
        if !need_rebuild {
            let all_fresh = dates.iter().all(|date| {
                let data_path = self.data_path(date);
                let data_len = fs::metadata(&data_path).map(|m| m.len()).unwrap_or(0);
                let watermark = inspect.watermarks.get(date).copied().unwrap_or(0);
                watermark == data_len
            });
            if all_fresh {
                return Ok(());
            }
        }

        let index_path = self.index_path();
        let mut index_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&index_path)?;
        if need_rebuild {
            // 全量重建：清空总索引后按分片顺序重扫。append 模式下 set_len(0) 即从头写。
            index_file.set_len(0)?;
        }

        for date in dates {
            let data_path = self.data_path(&date);
            if !data_path.exists() {
                continue;
            }
            let data_len = fs::metadata(&data_path)?.len();
            let watermark = inspect.watermarks.get(&date).copied().unwrap_or(0);
            let start = if need_rebuild || watermark > data_len {
                0
            } else {
                watermark
            };
            if start == data_len {
                continue;
            }
            self.backfill_shard(&mut index_file, &date, start, &parse)?;
        }
        index_file.flush()?;
        Ok(())
    }

    /// 从分片原文的 `start` 字节开始补齐索引（调用方持锁、文件已打开）
    fn backfill_shard(
        &self,
        index_file: &mut File,
        date: &str,
        start: u64,
        parse: &impl Fn(&[u8], u64) -> Option<F>,
    ) -> Result<()> {
        let data_path = self.data_path(date);
        // 增量补齐的物理行号起点 = 原文 [0, start) 的真实物理行数（数 \n）。
        // 全量重建从 0 起算。坏行也占物理行，故与写时口径一致。
        let mut line_no = if start == 0 {
            0
        } else {
            self.count_physical_lines(&data_path, start)?
        };
        let data_file = File::open(&data_path)?;
        let mut reader = BufReader::new(data_file);
        reader.seek(SeekFrom::Start(start))?;
        let mut pos = start;
        loop {
            let mut line = Vec::new();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 || !line.ends_with(b"\n") {
                // 文件结尾残片（无换行）不索引，watermark 不前进到它
                break;
            }
            if let Some(fields) = parse(&line, line_no) {
                let record = IndexRecord {
                    date: date.to_string(),
                    offset: pos,
                    len: read as u64,
                    fields,
                };
                let mut encoded = serde_json::to_string(&record)?;
                encoded.push('\n');
                index_file.write_all(encoded.as_bytes())?;
            }
            pos += read as u64;
            line_no += 1;
        }
        Ok(())
    }
}
