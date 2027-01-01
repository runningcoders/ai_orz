//! Soma 轨迹查询：把中枢写穿的 `soma_trace` JSONL 聚合成「一次 Run 一条」
//!
//! 落盘行是**事件粒度**（`run_started` / `action_emitted` / `tool_dispatched` /
//! `tool_replied` / `run_finished`），这里按 `(agent_id, run_id)` 归并成前端直接
//! 可用的运行视图：轮次（推理 / 模型输出 / 用量 / 强度 / 耗时）+ 每轮工具调用
//! （入参 / 结果 / 状态）+ 收尾状态。
//!
//! 数据来自 [`super::super::soma::SomaTraceObserver`] 的同步写穿（行序即事件序），
//! 因此工具调用按出现顺序挂到最近的轮次上无需时间戳排序；文件按天分片（单日内还会
//! 按大小滚成 `YYYYMMDD-NNN.jsonl`），跨天 / 跨分片的同一条 Run 也会被合并——
//! 扫描顺序见 [`sort_trace_files`]（必须按 `(日期, 分片序号)`，不能靠字典序）。

use crate::service::domain::runtime::soma_business::trace_base_path;
use common::api::{
    MAX_SOMA_TRACE_QUERY_LIMIT, PagedResult, PaginationParams, SomaTraceListItem,
    SomaTraceRoundDto, SomaTraceToolCallDto,
};
use common::enums::ThinkingIntensity;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 单条工具入参 / 结果在轨迹视图里的最大字符数（防止超大工具输出撑爆页面）
const TOOL_TEXT_LIMIT: usize = 8_000;

/// Soma 轨迹查询条件
#[derive(Debug, Clone, Default)]
pub struct SomaTraceQuery {
    pub agent_id: Option<String>,
    /// Agent 集合过滤（与 `agent_id` 同时存在时取交集）
    pub agent_ids: Option<Vec<String>>,
    pub project_id: Option<String>,
    /// 仅未归属项目的轨迹
    pub without_project: bool,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub scene: Option<String>,
    pub started_after: Option<u64>,
    pub started_before: Option<u64>,
    pub pagination: PaginationParams,
}

/// 校验并合并请求上下文作用域（与旧轨迹 / 记忆轨迹同一校验内核）
pub(crate) fn with_context_scope(
    ctx: crate::pkg::RequestContext,
    mut query: SomaTraceQuery,
) -> common::error::Result<SomaTraceQuery> {
    let scope = crate::service::domain::runtime::think_trace_query::with_context_fields(
        ctx,
        crate::service::domain::runtime::think_trace_query::TraceScopeFields {
            agent_id: query.agent_id.clone(),
            agent_ids: query.agent_ids.clone(),
            project_id: query.project_id.clone(),
            without_project: query.without_project,
            task_id: query.task_id.clone(),
            limit: query.pagination.limit,
            max_limit: common::api::MAX_SOMA_TRACE_QUERY_LIMIT,
            allow_project: true,
            noun: "soma trace",
        },
    )?;
    query.agent_id = scope.agent_id;
    query.agent_ids = scope.agent_ids;
    query.project_id = scope.project_id;
    query.task_id = scope.task_id;
    Ok(query)
}

/// 查询 Soma 轨迹（未初始化轨迹基址时返回空页）
pub fn query(query: SomaTraceQuery) -> anyhow::Result<PagedResult<SomaTraceListItem>> {
    let Some(base) = trace_base_path() else {
        return Ok(PagedResult::default());
    };
    query_at(base, &query)
}

/// 在指定基础目录下查询（便于单测隔离）
pub(crate) fn query_at(
    base_data_path: &Path,
    query: &SomaTraceQuery,
) -> anyhow::Result<PagedResult<SomaTraceListItem>> {
    let limit = query
        .pagination
        .limit
        .unwrap_or(common::api::DEFAULT_SOMA_TRACE_QUERY_LIMIT);
    if limit > MAX_SOMA_TRACE_QUERY_LIMIT {
        anyhow::bail!("soma trace query limit exceeds maximum {MAX_SOMA_TRACE_QUERY_LIMIT}");
    }
    let offset = query.pagination.offset.unwrap_or(0);

    let mut runs: HashMap<(String, String), RunAcc> = HashMap::new();
    for (agent_id, trace_dir) in agent_trace_dirs(base_data_path, query)? {
        let Ok(entries) = fs::read_dir(&trace_dir) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
            .collect();
        sort_trace_files(&mut files);
        for file in files {
            let Ok(content) = fs::read_to_string(&file) else {
                continue;
            };
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(row) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let row_agent = row
                    .get("agent_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| agent_id.clone());
                let row_run = row
                    .get("run_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if row_run.is_empty() {
                    continue;
                }
                let acc = runs.entry((row_agent.clone(), row_run)).or_insert_with(|| {
                    RunAcc::new(
                        row_agent,
                        row.get("scene").and_then(Value::as_str).unwrap_or_default(),
                    )
                });
                acc.apply(&row);
            }
        }
    }

    let mut items: Vec<SomaTraceListItem> = runs
        .into_values()
        .map(RunAcc::finish)
        .filter(|item| matches_query(item, query))
        .collect();
    // 最新在前；同毫秒按 run_id 倒序保证分页稳定
    items.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
    let total = items.len();
    let page = items.into_iter().skip(offset).take(limit).collect();
    Ok(PagedResult { items: page, total })
}

/// 按 `(日期, 分片序号)` 排序 `soma_trace` 文件
///
/// 字典序 `files.sort()` 会把 `20270101-002.jsonl` 排到 `20270101.jsonl` **之前**
/// （`'-'` 0x2D < `'.'` 0x2E），而 [`RunAcc::apply`] 依赖「行序即事件序」（`rounds`
/// 按出现顺序 push）→ 分片后的轨迹会被读乱。因此这里显式按
/// `(8 位日期, 分片序号)` 升序：纯日期名视为第 1 片，`YYYYMMDD-NNN` 取 `NNN`。
///
/// 非 `YYYYMMDD(.jsonl)` / `YYYYMMDD-NNN.jsonl` 形态的文件（历史杂文件）排在最后，
/// 并按文件名稳定排序，避免与分片混序。
fn sort_trace_files(files: &mut [PathBuf]) {
    files.sort_by(|a, b| {
        let ka = trace_file_sort_key(a);
        let kb = trace_file_sort_key(b);
        ka.cmp(&kb)
    });
}

fn trace_file_sort_key(path: &Path) -> (u8, String, usize, String) {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    let stem = name.strip_suffix(".jsonl").unwrap_or(&name);
    // 纯日期 YYYYMMDD → 首片（序号 1）
    if stem.len() == 8 && stem.bytes().all(|b| b.is_ascii_digit()) {
        return (0, stem.to_string(), 1, name);
    }
    // YYYYMMDD-NNN → (日期, 序号)
    if let Some((date, suffix)) = stem.split_once('-')
        && date.len() == 8
        && date.bytes().all(|b| b.is_ascii_digit())
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
        && let Ok(seq) = suffix.parse::<usize>()
    {
        return (0, date.to_string(), seq, name);
    }
    (1, String::new(), usize::MAX, name)
}

/// 确定要扫描的 `(agent_id, soma_trace 目录)` 列表
fn agent_trace_dirs(
    base: &Path,
    query: &SomaTraceQuery,
) -> anyhow::Result<Vec<(String, std::path::PathBuf)>> {
    let agents_root = base.join("agents");
    let Ok(entries) = fs::read_dir(&agents_root) else {
        return Ok(Vec::new());
    };
    let allowed_ids: Option<Vec<&str>> = query.agent_ids.as_ref().map(|ids| {
        ids.iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect()
    });
    let mut out = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(agent_id) = query.agent_id.as_deref()
            && name != agent_id
        {
            continue;
        }
        if let Some(ids) = allowed_ids.as_deref()
            && !ids.contains(&name.as_str())
        {
            continue;
        }
        let dir = entry.path().join("soma_trace");
        if dir.is_dir() {
            out.push((name, dir));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn matches_query(item: &SomaTraceListItem, query: &SomaTraceQuery) -> bool {
    if let Some(agent_id) = query.agent_id.as_deref()
        && item.agent_id != agent_id
    {
        return false;
    }
    if let Some(ids) = query.agent_ids.as_deref()
        && !ids.iter().any(|id| id == &item.agent_id)
    {
        return false;
    }
    if let Some(project_id) = query.project_id.as_deref()
        && item.project_id.as_deref() != Some(project_id)
    {
        return false;
    }
    if query.without_project && item.project_id.is_some() {
        return false;
    }
    if let Some(task_id) = query.task_id.as_deref()
        && item.task_id.as_deref() != Some(task_id)
    {
        return false;
    }
    if let Some(run_id) = query.run_id.as_deref()
        && item.run_id != run_id
    {
        return false;
    }
    if let Some(scene) = query.scene.as_deref()
        && item.scene != scene
    {
        return false;
    }
    if let Some(after) = query.started_after
        && item.started_at < after
    {
        return false;
    }
    if let Some(before) = query.started_before
        && item.started_at > before
    {
        return false;
    }
    true
}

/// 单条 Run 的聚合状态
struct RunAcc {
    run_id: String,
    agent_id: String,
    scene: String,
    lane: Option<String>,
    project_id: Option<String>,
    task_id: Option<String>,
    started_at: Option<u64>,
    finished_at: Option<u64>,
    end: Option<String>,
    error: Option<String>,
    final_reply: Option<String>,
    rounds: Vec<RoundAcc>,
    tool_index: HashMap<String, (usize, usize)>,
}

#[derive(Default)]
struct RoundAcc {
    round: usize,
    reasoning: String,
    assistant_text: Option<String>,
    tool_calls: Vec<SomaTraceToolCallDto>,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    reasoning_tokens: u64,
    duration_ms: u64,
    thinking_intensity: Option<u8>,
    detail: Option<Value>,
}

impl RunAcc {
    fn new(agent_id: String, scene: &str) -> Self {
        Self {
            run_id: String::new(),
            agent_id,
            scene: scene.to_string(),
            lane: None,
            project_id: None,
            task_id: None,
            started_at: None,
            finished_at: None,
            end: None,
            error: None,
            final_reply: None,
            rounds: Vec::new(),
            tool_index: HashMap::new(),
        }
    }

    fn apply(&mut self, row: &Value) {
        if self.run_id.is_empty()
            && let Some(run_id) = row.get("run_id").and_then(Value::as_str)
        {
            self.run_id = run_id.to_string();
        }
        if let Some(scene) = row.get("scene").and_then(Value::as_str)
            && !scene.is_empty()
        {
            self.scene = scene.to_string();
        }
        if let Some(lane) = row.get("lane").and_then(Value::as_str) {
            self.lane = Some(lane.to_string());
        }
        if let Some(project_id) = row.get("project_id").and_then(Value::as_str) {
            self.project_id = Some(project_id.to_string());
        }
        if let Some(task_id) = row.get("task_id").and_then(Value::as_str) {
            self.task_id = Some(task_id.to_string());
        }
        let ts = row.get("ts").and_then(Value::as_u64);
        match row.get("event").and_then(Value::as_str) {
            Some("run_started") => {
                if self.started_at.is_none() {
                    self.started_at = ts;
                }
            }
            Some("action_emitted") => {
                if let Some(action) = row.get("action") {
                    self.apply_action(action);
                }
            }
            Some("tool_dispatched") => {
                if let Some(call) = row.get("call") {
                    self.apply_tool_call(call);
                }
            }
            Some("tool_replied") => {
                if let Some(result) = row.get("result") {
                    self.apply_tool_result(result);
                }
            }
            Some("run_finished") => {
                self.finished_at = ts;
                self.end = row.get("end").and_then(Value::as_str).map(str::to_string);
                self.error = row.get("error").and_then(Value::as_str).map(str::to_string);
            }
            _ => {}
        }
        if self.started_at.is_none() {
            self.started_at = ts;
        }
    }

    fn apply_action(&mut self, action: &Value) {
        match action.get("type").and_then(Value::as_str) {
            Some("think_round") | Some("reflex_decision") => {
                let is_reflex =
                    action.get("type").and_then(Value::as_str) == Some("reflex_decision");
                let usage = action.get("usage");
                let round_no = action
                    .get("round")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(self.rounds.len());
                let reasoning = action
                    .get("reasoning")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let content = action
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.rounds.push(RoundAcc {
                    round: round_no,
                    reasoning,
                    assistant_text: (!content.trim().is_empty()).then_some(content),
                    tool_calls: Vec::new(),
                    input_tokens: usage
                        .and_then(|u| u.get("input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    output_tokens: usage
                        .and_then(|u| u.get("output_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cached_tokens: usage
                        .and_then(|u| u.get("cached_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    reasoning_tokens: usage
                        .and_then(|u| u.get("reasoning_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    duration_ms: action
                        .get("duration_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    thinking_intensity: action
                        .get("thinking_intensity")
                        .and_then(Value::as_u64)
                        .and_then(|v| u8::try_from(v).ok()),
                    detail: if is_reflex {
                        Some(action.clone())
                    } else {
                        None
                    },
                });
            }
            Some("reply") => {
                if let Some(content) = action.get("content").and_then(Value::as_str) {
                    self.final_reply = Some(content.to_string());
                }
            }
            _ => {}
        }
    }

    fn apply_tool_call(&mut self, call: &Value) {
        let call_id = call
            .get("call_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let name = call
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (intent, arguments) = intent_and_arguments_preview(call.get("arguments"));
        if self.rounds.is_empty() {
            // 极少数只有工具事件没有轮次动作的场景：补一个占位轮，保证信息不丢
            self.rounds.push(RoundAcc {
                round: self.rounds.len(),
                ..Default::default()
            });
        }
        let round_idx = self.rounds.len() - 1;
        self.rounds[round_idx]
            .tool_calls
            .push(SomaTraceToolCallDto {
                call_id: call_id.clone(),
                name,
                arguments,
                intent,
                result: None,
                status: "pending".to_string(),
            });
        if let Some(call_id) = call_id {
            self.tool_index.insert(
                call_id,
                (round_idx, self.rounds[round_idx].tool_calls.len() - 1),
            );
        }
    }

    fn apply_tool_result(&mut self, result: &Value) {
        let Some(call_id) = result.get("call_id").and_then(Value::as_str) else {
            return;
        };
        let Some(&(round_idx, tool_idx)) = self.tool_index.get(call_id) else {
            return;
        };
        let is_error = result
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(tool) = self
            .rounds
            .get_mut(round_idx)
            .and_then(|r| r.tool_calls.get_mut(tool_idx))
        {
            tool.result = result.get("content").and_then(Value::as_str).map(clip);
            tool.status = if is_error { "error" } else { "ok" }.to_string();
        }
    }

    fn finish(self) -> SomaTraceListItem {
        let started_at = self.started_at.unwrap_or(0);
        let finished = self.end.is_some();
        let duration_ms = self.finished_at.map(|end| end.saturating_sub(started_at));
        SomaTraceListItem {
            run_id: self.run_id,
            agent_id: self.agent_id,
            scene: self.scene,
            lane: self.lane,
            project_id: self.project_id,
            task_id: self.task_id,
            started_at,
            finished_at: self.finished_at,
            finished,
            end: self.end,
            error: self.error,
            duration_ms,
            final_reply: self.final_reply,
            rounds: self
                .rounds
                .into_iter()
                .map(|r| SomaTraceRoundDto {
                    round: r.round + 1,
                    assistant_text: r.assistant_text,
                    reasoning: r.reasoning,
                    tool_calls: r.tool_calls,
                    input_tokens: r.input_tokens,
                    output_tokens: r.output_tokens,
                    cached_tokens: r.cached_tokens,
                    reasoning_tokens: r.reasoning_tokens,
                    duration_ms: r.duration_ms,
                    thinking_intensity: r.thinking_intensity.map(ThinkingIntensity::new),
                    detail: r.detail,
                })
                .collect(),
        }
    }
}

/// 从 `tool_dispatched` 的 `arguments` 取「意图 + 入参预览」
///
/// - `arguments` 可能是 JSON 对象（soma 新链），也可能是 JSON 文本（老数据 / 文本直存）；
///   文本非法 JSON 或解析结果不是对象时，退化保留原文（经 `clip`），绝不 panic；
/// - 意图复用 [`common::llm_schema::read_call_intent`]（只读不改），口径与旧链
///   `think_round/state.rs` 一致；
/// - 预览里剥掉 `internal_intent` 键（对齐旧链 `tool_arguments_preview`：
///   clone → remove → to_string → clip），业务字段原样保留。
fn intent_and_arguments_preview(raw: Option<&Value>) -> (Option<String>, String) {
    let value = match raw {
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => Value::Object(map),
            // 非法 JSON 或解析结果不是对象：退化保留原文
            _ => return (None, clip(text)),
        },
        Some(other) => other.clone(),
        None => return (None, String::new()),
    };
    let intent = common::llm_schema::read_call_intent(&value);
    let preview = match value {
        Value::Object(mut map) => {
            map.remove(common::llm_schema::CALL_INTENT_KEY);
            serde_json::to_string(&Value::Object(map)).unwrap_or_default()
        }
        other => other.to_string(),
    };
    (intent, clip(&preview))
}

fn clip(text: &str) -> String {
    if text.chars().count() <= TOOL_TEXT_LIMIT {
        return text.to_string();
    }
    let head: String = text.chars().take(TOOL_TEXT_LIMIT).collect();
    format!("{head}…")
}

#[cfg(test)]
#[path = "trace_query_tests.rs"]
mod tests;
