//! 旁车索引底层的机械层测试（单目录总索引 / 分片 watermark / 存量迁移）

use super::sidecar::{INDEX_FILENAME, JsonlSidecar, LEGACY_INDEX_SUFFIX};
use crate::pkg::jsonl::writer::DailyJsonlWriter;
use serde_json::{Value, json};

fn parse(line: &[u8], _line_no: u64) -> Option<Value> {
    serde_json::from_slice::<Value>(line).ok()
}

fn write_line(dir: &std::path::Path, shard: &str, tag: &str) -> u64 {
    let path = dir.join(format!("{shard}.jsonl"));
    let mut line = serde_json::to_string(&json!({ "tag": tag })).unwrap();
    line.push('\n');
    let len = line.len() as u64;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    use std::io::Write;
    file.write_all(line.as_bytes()).unwrap();
    file.flush().unwrap();
    len
}

#[test]
fn records_from_multiple_shards_share_one_index_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let sidecar = JsonlSidecar::<Value>::new(dir.to_path_buf());

    sidecar
        .append_record("20261202", 0, 10, json!({ "tag": "a" }))
        .unwrap();
    sidecar
        .append_record("20261202-002", 0, 20, json!({ "tag": "b" }))
        .unwrap();

    assert!(dir.join(INDEX_FILENAME).exists());
    assert!(!dir.join(format!("20261202{LEGACY_INDEX_SUFFIX}")).exists());
    let records = sidecar.read_records().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].date, "20261202");
    assert_eq!(records[1].date, "20261202-002");
}

#[test]
fn legacy_shard_indexes_are_merged_then_removed() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let len = write_line(dir, "20261202", "legacy");
    let legacy_name = format!("20261202{LEGACY_INDEX_SUFFIX}");
    std::fs::write(
        dir.join(&legacy_name),
        format!(
            "{}\n",
            json!({ "offset": 0, "len": len, "fields": { "tag": "legacy" } })
        ),
    )
    .unwrap();

    let sidecar = JsonlSidecar::<Value>::new(dir.to_path_buf());
    let records = DailyJsonlWriter::with_append_lock(|| sidecar.records_fresh(parse)).unwrap();

    assert_eq!(records.len(), 1, "旧索引记录应迁进总索引且不重复补齐");
    assert_eq!(records[0].date, "20261202");
    assert_eq!(records[0].fields, json!({ "tag": "legacy" }));
    assert!(!dir.join(&legacy_name).exists(), "迁移后旧分片索引应清理");
    assert!(dir.join(INDEX_FILENAME).exists());
}

#[test]
fn stale_shard_is_backfilled_without_touching_fresh_shards() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let fresh_len = write_line(dir, "20261202", "fresh");
    let first_len = write_line(dir, "20261202-002", "stale-1");
    write_line(dir, "20261202-002", "stale-2");

    let sidecar = JsonlSidecar::<Value>::new(dir.to_path_buf());
    sidecar
        .append_record("20261202", 0, fresh_len, json!({ "tag": "fresh" }))
        .unwrap();
    // 第二个分片只索引了第一行；第二行是待补齐的尾部
    sidecar
        .append_record("20261202-002", 0, first_len, json!({ "tag": "stale-1" }))
        .unwrap();

    let records = DailyJsonlWriter::with_append_lock(|| sidecar.records_fresh(parse)).unwrap();
    assert_eq!(records.len(), 3, "新鲜分片保持原样，落后分片补齐缺失行");
    assert_eq!(records.iter().filter(|r| r.date == "20261202").count(), 1);
    assert_eq!(
        records.iter().filter(|r| r.date == "20261202-002").count(),
        2
    );
    assert!(
        records
            .iter()
            .any(|r| r.date == "20261202-002" && r.fields == json!({ "tag": "stale-2" })),
        "补齐行必须带正确分片键"
    );
}

#[test]
fn legacy_index_is_cleaned_even_when_total_index_already_exists() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let len = write_line(dir, "20261202", "from-raw");

    // 总索引已存在但为空（模拟新路径刚写、旧索引还没迁走）
    std::fs::write(dir.join(INDEX_FILENAME), "").unwrap();
    let legacy_name = format!("20261202{LEGACY_INDEX_SUFFIX}");
    std::fs::write(
        dir.join(&legacy_name),
        format!(
            "{}\n",
            json!({ "offset": 0, "len": len, "fields": { "tag": "legacy" } })
        ),
    )
    .unwrap();

    let sidecar = JsonlSidecar::<Value>::new(dir.to_path_buf());
    let records = DailyJsonlWriter::with_append_lock(|| sidecar.records_fresh(parse)).unwrap();

    assert!(!dir.join(&legacy_name).exists(), "旧索引应被清理");
    assert_eq!(records.len(), 1, "旧记录不合并进新索引时，必须从原文补齐");
    assert_eq!(records[0].fields, json!({ "tag": "from-raw" }));
}

#[test]
fn bad_index_line_triggers_directory_wide_rebuild() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    write_line(dir, "20261202", "one");
    write_line(dir, "20261202-002", "two");

    let sidecar = JsonlSidecar::<Value>::new(dir.to_path_buf());
    std::fs::write(dir.join(INDEX_FILENAME), "not-a-json-line\n").unwrap();

    let records = DailyJsonlWriter::with_append_lock(|| sidecar.records_fresh(parse)).unwrap();
    assert_eq!(
        records.len(),
        2,
        "坏行应触发全量重建，两个分片的记录都要回来"
    );
    assert_eq!(records[0].date, "20261202");
    assert_eq!(records[1].date, "20261202-002");
}
