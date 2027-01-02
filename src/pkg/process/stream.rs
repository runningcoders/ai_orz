//! 逐行流式子进程执行原语（「边跑边收」）
//!
//! 与 [`super::exec`] 的分工：
//! - `exec`：短命一次性调用，等进程退出取整段 stdout（超时丢弃缓冲，仅保证「必终止」）；
//! - `exec_streaming`（本模块）：长任务调用，**边跑边逐行回调**，超时或取消时
//!   「终止进程组 + 把已收到的行原样给回调用方」（这正是「超时保输出」的落点）。
//!
//! # 硬约束
//!
//! - **stdout / stderr 各起独立读任务**经有界 mpsc 汇总到主循环：单消费者、
//!   有背压，既不阻塞子进程也不因没人读管道而死锁（`exec` 的「并发读管道」
//!   保证在这里以另一种形态继承）。
//! - **超时 / 取消必终止**：unix 下 `Command::process_group(0)` 让子进程自成
//!   进程组，终止时 `kill(-pgid, SIGKILL)` 整组一起杀（不只父进程），
//!   子进程下的 shell 管道、后台子任务一并清掉；非 unix 退化为单 pid 终止。
//! - **终止后不再等**：`kill_on_drop(true)` 兜底；杀了之后进 `drain` 阶段最多
//!   等 [`DRAIN_GRACE`]，把已写进管道但还没读到的行捞出来，然后返回。
//! - **单行长度有上限**：[`MAX_STREAM_LINE_BYTES`] 处强制切行，防「无换行巨量输出」撑爆内存。
//! - 空行不进回调；末尾无换行的残行照常交付。
//!
//! 本模块**不改** `exec.rs` 的任何语义（老路径继续走老原语）。

use common::error::{Error, Result};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;

/// 单行上限（4 MiB）：超过即强拆成多行，防无换行的巨量输出撑爆内存
pub const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;
/// 行通道容量（有界背压：子进程写满管道会被 OS 挂起，不丢数据）
const LINE_CHANNEL_CAPACITY: usize = 256;
/// 子进程退出 / 被终止后的收尾读窗口（把管道里已写出的余量捞完就返回）
pub const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// 取消信号（`tokio::sync::watch` 接收端；值变为 `true` 即取消）
///
/// 用 [`cancel_channel`] 创建发送/接收两端，发送端 `send(true)` 即触发取消。
pub type CancelSignal = tokio::sync::watch::Receiver<bool>;

/// 创建取消通道（返回 `(发送端, 接收端)`）；发送端 `send(true)` 即取消
pub fn cancel_channel() -> (tokio::sync::watch::Sender<bool>, CancelSignal) {
    tokio::sync::watch::channel(false)
}

/// 输出行的来源流
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamSource {
    /// 标准输出
    Stdout,
    /// 标准错误
    Stderr,
}

impl StreamSource {
    /// 稳定字符串标识（日志 / 断言用）
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

/// 一行输出（已去掉行尾 `\n` / `\r\n`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamLine {
    /// 来源流（stdout / stderr）
    pub source: StreamSource,
    /// 行文本（UTF-8 有损转换）
    pub text: String,
}

/// 流式执行结果
///
/// `lines` 与回调收到的完全一致：**超时 / 取消时也照样带回已收到的行**
/// （这是本原语相对 [`super::exec`] 的核心增值）。
#[derive(Debug, Clone)]
pub struct StreamOutcome {
    /// 子进程 pid
    pub pid: u32,
    /// 是否正常退出（exit code 0）
    pub success: bool,
    /// 退出码（被信号杀死 / 尚未收尸时为 None）
    pub exit_code: Option<i32>,
    /// 是否因超时被终止
    pub timed_out: bool,
    /// 是否因取消信号被终止
    pub cancelled: bool,
    /// 已收到的全部输出行（按到达顺序）
    pub lines: Vec<StreamLine>,
}

/// 逐行流式执行子进程：每收到一行就回调一次，超时 / 取消时终止进程组并返回已收到的行
///
/// # 契约
///
/// - `on_line` 对每一条非空行调用一次（stdout / stderr 合并按到达顺序）；同一行也会进
///   [`StreamOutcome::lines`]。
/// - 超时（[`super::ExecOptions::effective_timeout`]）或 `cancel` 触发：
///   **终止整个进程组**，进 [`DRAIN_GRACE`] 收尾后返回 `timed_out` / `cancelled` + 已收到的行；
///   这两种终止**不返回 `Err`**（由调用方决定语义）。
/// - 仅 spawn 失败返回 `Err`（分类与 [`super::exec`] 一致：NotFound / Forbidden / Internal）。
/// - stdin 注入 best-effort（Broken pipe 属合法行为）。
pub async fn exec_streaming<F>(
    options: &super::ExecOptions,
    mut cancel: Option<CancelSignal>,
    mut on_line: F,
) -> Result<StreamOutcome>
where
    F: FnMut(&StreamLine),
{
    let mut command = Command::new(&options.program);
    command
        .args(&options.args)
        .stdin(if options.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // unix：子进程自成进程组（pgid == 子进程 pid），取消/超时才能整组终止
    #[cfg(unix)]
    {
        command.process_group(0);
    }

    if let Some(dir) = &options.current_dir {
        command.current_dir(dir);
    }
    for (key, value) in &options.env {
        command.env(key, value);
    }

    let mut child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            Error::not_found(format!("binary '{}' not found: {e}", options.program))
        }
        std::io::ErrorKind::PermissionDenied => {
            Error::forbidden(format!("binary '{}' not executable: {e}", options.program))
        }
        _ => Error::internal(format!("spawn '{}' failed: {e}", options.program)),
    })?;
    let pid = child.id().unwrap_or_default();

    // stdin 注入（best-effort）：Broken pipe = 命令未读 stdin 即退出，合法
    if let Some(input) = &options.stdin
        && let Some(mut stdin) = child.stdin.take()
    {
        use tokio::io::AsyncWriteExt;
        if let Err(e) = stdin.write_all(input).await
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            sys_warn!(
                "exec_streaming stdin write to '{}' failed: {}",
                options.program,
                e
            );
        }
        drop(stdin); // 关闭写端，子进程读到 EOF
    }

    // 两个读任务 → 同一个有界通道 → 主循环
    let (tx, mut rx) = mpsc::channel::<StreamLine>(LINE_CHANNEL_CAPACITY);
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(read_lines(stdout, StreamSource::Stdout, tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(read_lines(stderr, StreamSource::Stderr, tx.clone()));
    }
    drop(tx); // 主循环只持接收端：所有读任务结束 → 通道关闭

    let mut lines: Vec<StreamLine> = Vec::new();
    let emit = |line: StreamLine, lines: &mut Vec<StreamLine>, on_line: &mut F| {
        on_line(&line);
        lines.push(line);
    };

    let deadline = tokio::time::Instant::now() + options.effective_timeout();
    let mut timed_out = false;
    let mut cancelled = false;
    let mut status: Option<std::process::ExitStatus> = None;
    let mut rx_open = true;

    // 相位 1：等子进程退出，期间逐行收
    let wait_fut = child.wait();
    tokio::pin!(wait_fut);
    loop {
        if cancel.as_ref().is_some_and(|c| *c.borrow()) {
            cancelled = true;
            break;
        }
        tokio::select! {
            line = rx.recv(), if rx_open => match line {
                Some(line) => emit(line, &mut lines, &mut on_line),
                None => rx_open = false,
            },
            res = &mut wait_fut => {
                status = res.ok();
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                timed_out = true;
                break;
            }
            _ = wait_cancel(&mut cancel) => {
                cancelled = true;
                break;
            }
        }
    }

    // 相位 2：超时 / 取消 → 终止整个进程组，并收尸
    if timed_out || cancelled {
        kill_process_group(pid);
        // 进程组已被 SIGKILL：此处只是收尸（最多等 1s，不卡调用方；kill_on_drop 兜底）
        if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_secs(1), &mut wait_fut).await {
            status = Some(s);
        }
    }

    // 相位 3：收尾读窗口（把已写进管道、还没读到的余量捞出来）
    if rx_open {
        let drain_deadline = tokio::time::Instant::now() + DRAIN_GRACE;
        loop {
            tokio::select! {
                line = rx.recv() => match line {
                    Some(line) => emit(line, &mut lines, &mut on_line),
                    None => break,
                },
                _ = tokio::time::sleep_until(drain_deadline) => break,
            }
        }
    }

    Ok(StreamOutcome {
        pid,
        success: status.is_some_and(|s| s.success()),
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        cancelled,
        lines,
    })
}

/// 等待取消信号（`None` 则永不触发）
///
/// 发送端被丢弃（`changed()` 返回 `Err`）**不等于取消**：此时转为永不就绪，
/// 避免「调用方只是把发送端丢了」被误判成取消。真正取消是 `send(true)` 或
/// 发送前已置 `true`（值在 `watch` 里保留，由主循环的值检查捕获）。
async fn wait_cancel(cancel: &mut Option<CancelSignal>) {
    match cancel {
        Some(rx) => {
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// 终止整个进程组（unix：`kill(-pgid, SIGKILL)`；非 unix：退化为单 pid）
fn kill_process_group(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        // SAFETY: 只读 pid 数值、发 SIGKILL 系统调用，无内存安全风险。
        // pgid == 子进程 pid（spawn 时 `process_group(0)` 设定）。
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = super::terminate(pid);
    }
}

/// 读任务：把一个流切成行送进通道（空行跳过；末尾残行照常交付；超长行强拆）
async fn read_lines<R: AsyncRead + Unpin>(
    mut reader: R,
    source: StreamSource,
    tx: mpsc::Sender<StreamLine>,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        let mut data = &chunk[..n];
        while let Some(pos) = data.iter().position(|b| *b == b'\n') {
            buf.extend_from_slice(&data[..pos]);
            if !send_line(&tx, source, &mut buf).await {
                return;
            }
            data = &data[pos + 1..];
        }
        buf.extend_from_slice(data);
        if buf.len() >= MAX_STREAM_LINE_BYTES {
            // 无换行的超长输出：强拆一行，控制内存
            if !send_line(&tx, source, &mut buf).await {
                return;
            }
        }
    }
    if !buf.is_empty() {
        let _ = send_line(&tx, source, &mut buf).await;
    }
}

/// 把缓冲区内容作为一行发出并清空；空行 / 通道已关闭返回 false（空行仍清空）
async fn send_line(tx: &mpsc::Sender<StreamLine>, source: StreamSource, buf: &mut Vec<u8>) -> bool {
    let mut end = buf.len();
    if end > 0 && buf[end - 1] == b'\r' {
        end -= 1; // 去 CRLF 的 \r
    }
    let text = String::from_utf8_lossy(&buf[..end]).into_owned();
    buf.clear();
    if text.is_empty() {
        return true;
    }
    tx.send(StreamLine { source, text }).await.is_ok()
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
