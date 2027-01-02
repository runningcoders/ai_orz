//! 逐行流式执行原语的单元测试（Unix 专有语义为主）

use super::*;
use crate::pkg::process::ExecOptions;
use std::time::Duration;

fn sh(script: &str) -> ExecOptions {
    ExecOptions::new("sh", vec!["-c".into(), script.into()])
}

#[tokio::test]
async fn streams_stdout_and_stderr_lines_with_exit_code() {
    let mut seen: Vec<(StreamSource, String)> = Vec::new();
    let out = exec_streaming(&sh("echo out1; echo err1 >&2; echo out2"), None, |line| {
        seen.push((line.source, line.text.clone()))
    })
    .await
    .expect("spawn ok");

    assert!(out.success);
    assert_eq!(out.exit_code, Some(0));
    assert!(!out.timed_out && !out.cancelled);
    assert_eq!(out.lines.len(), 3);
    // 回调与返回值一致
    let from_cb: Vec<(StreamSource, String)> = seen.clone();
    let from_out: Vec<(StreamSource, String)> = out
        .lines
        .iter()
        .map(|l| (l.source, l.text.clone()))
        .collect();
    assert_eq!(from_cb, from_out);
    assert!(
        out.lines
            .iter()
            .any(|l| l.source == StreamSource::Stdout && l.text == "out1")
    );
    assert!(
        out.lines
            .iter()
            .any(|l| l.source == StreamSource::Stderr && l.text == "err1")
    );
    assert!(
        out.lines
            .iter()
            .any(|l| l.source == StreamSource::Stdout && l.text == "out2")
    );
}

#[tokio::test]
async fn timeout_terminates_process_but_keeps_already_produced_lines() {
    let out = exec_streaming(
        &sh("echo before-timeout; sleep 30").timeout(Duration::from_millis(400)),
        None,
        |_| {},
    )
    .await
    .expect("spawn ok");

    assert!(out.timed_out, "超时必须被标记");
    assert!(!out.success);
    let texts: Vec<&str> = out.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(
        texts.contains(&"before-timeout"),
        "超时也要把已产出的行给回调用方，实际：{texts:?}"
    );
}

#[tokio::test]
async fn cancel_terminates_process_but_keeps_already_produced_lines() {
    let (tx, rx) = cancel_channel();
    let handle = tokio::spawn(async move {
        exec_streaming(&sh("echo before-cancel; sleep 30"), Some(rx), |_| {}).await
    });
    // 等首行产出后再取消
    tokio::time::sleep(Duration::from_millis(300)).await;
    tx.send(true).unwrap();
    let out = handle.await.unwrap().expect("spawn ok");

    assert!(out.cancelled, "取消必须被标记");
    assert!(!out.timed_out);
    let texts: Vec<&str> = out.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(
        texts.contains(&"before-cancel"),
        "取消也要把已产出的行带回来，实际：{texts:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_whole_process_group_not_only_parent() {
    // 子进程里再起一个后台孙进程：取消时必须一并被杀（单杀父进程会留下孤儿）
    let (tx, rx) = cancel_channel();
    let pid_file = tempfile::NamedTempFile::new().unwrap();
    let pid_path = pid_file.path().to_path_buf();
    let script = format!(
        "sleep 30 & echo $! > {}; echo ready; wait",
        pid_path.display()
    );
    let handle = tokio::spawn(async move { exec_streaming(&sh(&script), Some(rx), |_| {}).await });
    // 反复取消直到看见 ready（保证孙进程 pid 已落盘）
    let mut grandchild = 0u32;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(text) = std::fs::read_to_string(&pid_path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            grandchild = pid;
            break;
        }
    }
    assert!(grandchild > 0, "测试脚本未写出孙进程 pid");
    tx.send(true).unwrap();
    let _out = handle.await.unwrap().expect("spawn ok");

    // 给内核一点回收时间
    let mut dead = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if !crate::pkg::process::is_alive(grandchild) {
            dead = true;
            break;
        }
    }
    assert!(
        dead,
        "取消必须杀子进程组：孙进程 {grandchild} 仍存活（只杀父进程了）"
    );
}

#[tokio::test]
async fn skips_empty_lines_and_strips_crlf() {
    let out = exec_streaming(&sh("printf 'a\\r\\n\\n\\nb\\n'"), None, |_| {})
        .await
        .expect("spawn ok");
    let texts: Vec<&str> = out.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, vec!["a", "b"]);
}

#[tokio::test]
async fn non_zero_exit_is_reported_without_error() {
    let out = exec_streaming(&sh("echo boom >&2; exit 7"), None, |_| {})
        .await
        .expect("spawn ok");
    assert!(!out.success);
    assert_eq!(out.exit_code, Some(7));
    assert!(!out.timed_out);
    assert!(out.lines.iter().any(|l| l.text == "boom"));
}

#[tokio::test]
async fn spawn_failure_is_err_not_ok() {
    let result = exec_streaming(
        &ExecOptions::new("/nonexistent/binary/for/stream-test", vec![]),
        None,
        |_| {},
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn many_lines_stream_without_deadlock() {
    // 远超管道缓冲区的输出：边读边收，不能死锁
    let out = exec_streaming(
        &sh("i=0; while [ $i -lt 2000 ]; do echo line$i; i=$((i+1)); done"),
        None,
        |_| {},
    )
    .await
    .expect("spawn ok");
    assert!(out.success);
    assert_eq!(out.lines.len(), 2000);
    assert_eq!(out.lines.last().unwrap().text, "line1999");
}
