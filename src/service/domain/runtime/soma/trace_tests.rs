//! `soma_trace` 落盘分片测试（A4）
//!
//! 盯住两件事：
//! 1. `SomaTraceObserver` 的落盘**真的**按 `MaxBytes` 滚动（不是只换了构造参数就完事——
//!    历史实现里 `append_no_position` 根本不走 `resolve_shard`，换 policy 不生效）；
//! 2. 滚动只发生在行边界，且**跨分片的行序 == 写入序**（查询侧依赖「行序即事件序」）。

use super::*;
use serde_json::json;

fn pad_entry(i: usize) -> Value {
    json!({
        "ts": 1000 + i,
        "kind": "soma_event",
        "event": "action_emitted",
        "agent_id": "agent-1",
        "run_id": "run-1",
        "seq": i,
        // 约 140 字节载荷，让阈值很小就能触发滚动
        "pad": "x".repeat(140),
    })
}

/// 目录下按 (日期, 分片序号) 排好序的分片名（测试侧独立实现，不复用被测逻辑）
fn ordered_shard_names(trace_dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(trace_dir)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".jsonl"))
        .collect();
    names.sort_by_key(|name| {
        let stem = name.trim_end_matches(".jsonl");
        match stem.split_once('-') {
            Some((_, seq)) => seq.parse::<usize>().unwrap_or(0),
            None => 1, // 纯日期名 = 第 1 片
        }
    });
    names
}

/// 同一日内：写满阈值后真的滚到 `YYYYMMDD-002.jsonl`，且行序不跨分片颠倒
#[test]
fn soma_trace_rolls_to_shard_two_when_threshold_exceeded() {
    let dir = tempfile::tempdir().expect("临时目录");
    // 一行约 250 字节 → 阈值取 200 时每片 1 行，5 行必然滚出多个分片
    let observer = SomaTraceObserver::with_shard_max_bytes(dir.path(), 200);
    let date = chrono::Local::now().format("%Y%m%d").to_string();

    for i in 0..5 {
        observer.write_line("agent-1", &pad_entry(i));
    }

    let trace_dir = crate::pkg::paths::agent_data_dir(dir.path(), "agent-1").join("soma_trace");
    let names = ordered_shard_names(&trace_dir);

    assert_eq!(
        names.first().map(String::as_str),
        Some(format!("{date}.jsonl").as_str()),
        "首片必须仍是纯日期名（兼容存量）：{names:?}"
    );
    assert!(
        names.len() >= 3,
        "写满阈值必须真的滚到 -002/-003（append_no_position 必须走 resolve_shard）：{names:?}"
    );
    assert!(
        names.iter().any(|n| n == &format!("{date}-002.jsonl")),
        "必须出现 -002 分片：{names:?}"
    );

    // 每个文件各自是合法 JSONL，按分片序拼起来必须等于写入序
    let mut seqs = Vec::new();
    for name in &names {
        let content = std::fs::read_to_string(trace_dir.join(name)).expect("读取分片");
        for line in content.lines() {
            let row: Value = serde_json::from_str(line).expect("分片行应为合法 JSON");
            seqs.push(row["seq"].as_u64().expect("seq") as usize);
        }
    }
    assert_eq!(seqs, vec![0, 1, 2, 3, 4], "跨分片的行序必须等于写入序");

    // 单文件被阈值控住：一行就超过阈值 → 每片只能装 1 行（滚动只发生在行边界）
    for name in &names {
        let content = std::fs::read_to_string(trace_dir.join(name)).expect("读取分片");
        assert_eq!(
            content.lines().count(),
            1,
            "分片 {name} 必须受阈值约束（每行已超阈值，只能装 1 行）"
        );
    }
    assert_eq!(names.len(), 5, "5 行 / 每片 1 行 → 5 个分片：{names:?}");
}

/// 阈值未触发时行为与 Daily 一致：全部写进首片，不产生 -002
#[test]
fn soma_trace_stays_in_single_file_below_threshold() {
    let dir = tempfile::tempdir().expect("临时目录");
    let observer = SomaTraceObserver::with_shard_max_bytes(dir.path(), 64 * 1024 * 1024);
    let date = chrono::Local::now().format("%Y%m%d").to_string();

    for i in 0..3 {
        observer.write_line("agent-1", &pad_entry(i));
    }

    let trace_dir = crate::pkg::paths::agent_data_dir(dir.path(), "agent-1").join("soma_trace");
    assert_eq!(
        ordered_shard_names(&trace_dir),
        vec![format!("{date}.jsonl")],
        "未达阈值不应分片（保持存量形态）"
    );
    let content =
        std::fs::read_to_string(trace_dir.join(format!("{date}.jsonl"))).expect("读取首片");
    assert_eq!(content.lines().count(), 3);
}

/// 生产默认阈值是 64 MiB（与 think_trace 同档），不是 0 / 不滚动
#[test]
fn soma_trace_default_shard_threshold_is_64_mib() {
    assert_eq!(SOMA_TRACE_SHARD_MAX_BYTES, 64 * 1024 * 1024);
    let observer = SomaTraceObserver::new(std::path::PathBuf::from("/tmp/unused"));
    assert_eq!(observer.shard_max_bytes, 64 * 1024 * 1024);
}
