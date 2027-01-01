//! 神经中枢写穿轨迹骨架（[`Observer`] 的标准实现）
//!
//! 新轨迹 schema 以中枢事件为行，落盘到 `{base}/agents/{agent_id}/soma_trace/`：
//! 首片 `{YYYYMMDD}.jsonl`，写满阈值后滚动到 `{YYYYMMDD}-002.jsonl`、`-003` …
//! （`JsonlShardPolicy::MaxBytes`，滚动只发生在行边界）。
//! 不兼容旧图引擎的 `think_trace` 合并规则（新架构没有节点/轮次折叠）；
//! 读侧按 `run_id` 过滤即可还原一次 Run 的完整事件序列。
//!
//! ⚠️ 诚实边界：**分片只把单个文件的大小控住，不限制当日总量**。真出现 runaway
//! 自激时，总量照样能把磁盘写满——防打满靠中枢侧的自循环切断与有界止损
//! （见 `voice/ear.rs` 的 `IdleSession` 与 `system.rs` 的
//! `MAX_ZERO_CONSUME_RESUBMIT_STREAK`），不靠这里。

use super::observer::{Observer, SomaEvent};
use super::run::SomaRun;
use super::signal::{Lane, SomaSignal};
use crate::pkg::jsonl::writer::{DailyJsonlWriter, JsonlShardPolicy};
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::PathBuf;

/// soma_trace 单文件滚动阈值（64 MiB），与 `think_trace` 同档。
///
/// 取 64 MiB 的权衡与 think trace 一致：再小则分片数暴涨（查询侧要顺序读更多文件），
/// 再大则单文件过大、滚动不及时。
pub const SOMA_TRACE_SHARD_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 写穿轨迹观察者：每条中枢事件同步追加一行 JSONL
///
/// 同步写盘保证行序即事件序（append-only），写失败只告警，绝不影响中枢主流程。
/// 落盘走 `MaxBytes` 分片策略（见 [`SOMA_TRACE_SHARD_MAX_BYTES`]）。
pub struct SomaTraceObserver {
    base_data_path: PathBuf,
    shard_max_bytes: u64,
}

impl SomaTraceObserver {
    /// 指定基础数据目录（与运行时其它落盘共用同一 `base_data_path`）
    pub fn new(base_data_path: impl Into<PathBuf>) -> Self {
        Self::with_shard_max_bytes(base_data_path, SOMA_TRACE_SHARD_MAX_BYTES)
    }

    /// 指定滚动阈值（单测注入小阈值用；生产走 [`Self::new`] 的 64 MiB）
    pub fn with_shard_max_bytes(base_data_path: impl Into<PathBuf>, shard_max_bytes: u64) -> Self {
        Self {
            base_data_path: base_data_path.into(),
            shard_max_bytes,
        }
    }

    fn write_line(&self, agent_id: &str, entry: &Value) {
        let dir =
            crate::pkg::paths::agent_data_dir(&self.base_data_path, agent_id).join("soma_trace");
        // ⚠️ 分片策略必须走 with_policy + append_no_position 的 resolve_shard 分支：
        // 前者只换了 policy 不生效（append_no_position 曾在内部写死日期路径），现已在
        // pkg/jsonl/writer.rs 里与该锁内 resolve_shard 对齐。
        let writer =
            DailyJsonlWriter::with_policy(dir, JsonlShardPolicy::MaxBytes(self.shard_max_bytes));
        if let Err(e) = writer.append_no_position(entry) {
            crate::log_warn!("soma 轨迹写穿失败: agent_id={}, err={}", agent_id, e);
        }
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn fill_run(row: &mut Map<String, Value>, run: &SomaRun, lane: Option<Lane>) {
    row.insert("agent_id".into(), run.agent_id.clone().into());
    row.insert("run_id".into(), run.run_id.clone().into());
    row.insert("scene".into(), run.scene.clone().into());
    if let Some(lane) = lane {
        row.insert("lane".into(), lane.as_str().into());
    }
    // 作用域维度随行落盘：查询侧按项目 / 任务过滤，前端展示归属
    if let Some(project_id) = run.ctx.project_id() {
        row.insert("project_id".into(), project_id.clone().into());
    }
    if let Some(task_id) = run.ctx.task_id() {
        row.insert("task_id".into(), task_id.clone().into());
    }
    if let Some(user_id) = run.ctx.user_id() {
        row.insert("user_id".into(), user_id.clone().into());
    }
}

fn insert_serde<T: Serialize>(row: &mut Map<String, Value>, key: &str, value: &T) {
    if let Ok(serialized) = serde_json::to_value(value) {
        row.insert(key.into(), serialized);
    }
}

/// 把中枢事件序列化成一行（纯函数，便于在测试中直接锁死 schema）
fn record<S, A>(event: &SomaEvent<'_, S, A>) -> Option<(String, Value)>
where
    S: SomaSignal + Serialize,
    A: Serialize,
{
    let mut row = Map::new();
    row.insert("ts".into(), Value::from(now_ms()));
    row.insert("kind".into(), Value::from("soma_event"));
    let agent_id = match event {
        SomaEvent::RunStarted { lane, run } => {
            row.insert("event".into(), Value::from("run_started"));
            fill_run(&mut row, run, Some(*lane));
            run.agent_id.clone()
        }
        SomaEvent::RunFinished {
            lane,
            run,
            end,
            error,
        } => {
            row.insert("event".into(), Value::from("run_finished"));
            row.insert("end".into(), Value::from(end.as_str()));
            if let Some(error) = error {
                row.insert("error".into(), Value::from(*error));
            }
            fill_run(&mut row, run, Some(*lane));
            run.agent_id.clone()
        }
        SomaEvent::SignalDelivered { lane, run, signal } => {
            row.insert("event".into(), Value::from("signal_delivered"));
            fill_run(&mut row, run, Some(*lane));
            insert_serde(&mut row, "signal", signal);
            run.agent_id.clone()
        }
        SomaEvent::SignalIgnored { agent_id, signal } => {
            row.insert("event".into(), Value::from("signal_ignored"));
            insert_serde(&mut row, "signal", signal);
            agent_id.to_string()
        }
        SomaEvent::SignalRejected {
            agent_id,
            signal,
            guard,
            reason,
        } => {
            row.insert("event".into(), Value::from("signal_rejected"));
            row.insert("guard".into(), Value::from(*guard));
            row.insert("reason".into(), Value::from(*reason));
            insert_serde(&mut row, "signal", signal);
            agent_id.to_string()
        }
        SomaEvent::SignalDropped { agent_id, reason } => {
            row.insert("event".into(), Value::from("signal_dropped"));
            row.insert("reason".into(), Value::from(*reason));
            agent_id.to_string()
        }
        SomaEvent::ToolDispatched {
            run,
            call,
            correlation,
        } => {
            row.insert("event".into(), Value::from("tool_dispatched"));
            row.insert("correlation".into(), Value::from(*correlation));
            fill_run(&mut row, run, None);
            insert_serde(&mut row, "call", call);
            run.agent_id.clone()
        }
        SomaEvent::ToolReplied {
            run,
            lane,
            result,
            correlation,
        } => {
            row.insert("event".into(), Value::from("tool_replied"));
            row.insert("correlation".into(), Value::from(*correlation));
            fill_run(&mut row, run, Some(*lane));
            insert_serde(&mut row, "result", result);
            run.agent_id.clone()
        }
        SomaEvent::ActionEmitted { run, action } => {
            row.insert("event".into(), Value::from("action_emitted"));
            fill_run(&mut row, run, None);
            insert_serde(&mut row, "action", action);
            run.agent_id.clone()
        }
    };
    if agent_id.is_empty() {
        return None;
    }
    Some((agent_id, Value::Object(row)))
}

impl<S, A> Observer<S, A> for SomaTraceObserver
where
    S: SomaSignal + Serialize,
    A: Send + Sync + 'static + Serialize,
{
    fn name(&self) -> &str {
        "soma-trace"
    }

    fn observe(&self, event: &SomaEvent<'_, S, A>) {
        if let Some((agent_id, row)) = record(event) {
            self.write_line(&agent_id, &row);
        }
    }
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
