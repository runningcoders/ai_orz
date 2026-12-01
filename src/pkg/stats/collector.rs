//! Top-level Stats struct implementation

use std::any::TypeId;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::config::StatsConfig;
use common::error::{Error, Result};
use common::models::{StatsInterval, TimeSeriesPoint};
use duckdb::types::Value;
use duckdb::{Connection, ToSql};
use serde_json::{self, Value as JsonValue};

use super::agent_awake::AgentAwakeStatTable;
use super::default::DefaultStatTable;
use super::erased::{ErasedBuffer, ErasedStatTable, ErasedWrapper};
use super::model_call::ModelCallStatTable;
use super::ontology_drift::OntologyDriftStatTable;
use super::policy_decision::PolicyDecisionStatTable;
use super::project_event::ProjectStatTable;
use super::task_event::TaskStatTable;
use super::tool_call::ToolCallStatTable;
use super::traits::{StatEvent, StatTable};
use super::trigger_exec::TriggerExecStatTable;
use crate::pkg::request_context::RequestContext;

/// 类型安全的 SQL 参数枚举（Send + Sync，替代 `dyn ToSql`）
///
/// 用于解决 `dyn ToSql` 不是 `Send`/`Sync` 导致 async Future 无法跨线程的问题。
/// 在 `query()` 内部转换为 `&dyn ToSql` 传给 duckdb。
#[derive(Debug, Clone)]
pub enum StatParam {
    /// 整数参数（时间戳等）
    Int(i64),
    /// 浮点数参数（范围过滤的 min/max）
    Double(f64),
    /// 字符串参数（JSON 值的字符串表示）
    Str(String),
}

impl ToSql for StatParam {
    fn to_sql(&self) -> duckdb::Result<duckdb::types::ToSqlOutput<'_>> {
        match self {
            StatParam::Int(v) => v.to_sql(),
            StatParam::Double(v) => v.to_sql(),
            StatParam::Str(v) => v.to_sql(),
        }
    }
}

/// Filter condition for querying statistics
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum StatFilter {
    /// Equal match on a tag field
    Equals { key: String, value: JsonValue },
    /// Range match on a numeric field (timestamp or metric)
    Range {
        key: String,
        min: Option<f64>,
        max: Option<f64>,
    },
}

/// Aggregation function to apply
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum StatAggregation {
    /// Count all matching events
    Count,
    /// Sum of a metric
    Sum(String),
    /// Average of a metric
    Avg(String),
}

/// One row of aggregation result
#[derive(Debug, Clone, serde::Serialize)]
pub struct AggregationRow {
    /// Group by key values
    pub groups: HashMap<String, JsonValue>,
    /// Aggregation results
    pub aggregations: HashMap<String, f64>,
}

type StatsTableEntry = (String, Arc<dyn ErasedStatTable>, ErasedBuffer);

/// Top-level Stats instance
///
/// Manages multiple statistic tables, provides automatic batching and flushing.
/// Each event type is bound to exactly one table.
///
/// 所有写操作通过内部可变性（`Mutex<HashMap>`）实现，
/// 因此 `record` / `register_table` / `flush_*` 等方法均只需 `&self`，
/// 可直接通过 `RequestContext::stats()` 返回的不可变引用调用。
#[derive(Debug)]
pub struct Stats {
    /// DuckDB connection
    conn: Mutex<Connection>,
    /// Batch size for automatic flush
    batch_size: usize,
    /// Registered tables: event TypeId → (table name, erased table, erased buffer)
    tables: Mutex<HashMap<TypeId, StatsTableEntry>>,
    /// Registered tables by name: table name → erased table
    tables_by_name: Mutex<HashMap<String, Arc<dyn ErasedStatTable>>>,
    /// 周期落盘任务是否已启动（幂等保护，避免重复调用堆积后台任务）
    flush_started: AtomicBool,
}

impl Stats {
    /// Open a new Stats database（纯构造，不启动任何后台行为）
    ///
    /// 只负责打开 DuckDB 连接；建表见 `initialize_default()`，运行期落盘策略见
    /// `open_and_init()`。测试里只需裸库时用这个入口，不会附带后台任务。
    pub async fn open(path: &str, batch_size: usize) -> Result<Self> {
        let conn = Connection::open(path)
            .map_err(|e| Error::internal(format!("Failed to open DuckDB: {}", e)))?;

        Ok(Self {
            conn: Mutex::new(conn),
            batch_size,
            tables: Mutex::new(HashMap::new()),
            tables_by_name: Mutex::new(HashMap::new()),
            flush_started: AtomicBool::new(false),
        })
    }

    /// 打开统计库并完成初始化：建默认表 + 启动周期落盘
    ///
    /// 统计库的全部运行期行为在此闭环 —— `batch_size` 决定「缓冲攒满自动落盘」的
    /// 阈值，`flush_interval_secs` 决定「周期主动落盘」的节奏（0 = 关闭）。调用方
    /// （`Storage::new()`）只需传入 `StatsConfig`，不需要知道落盘策略细节。
    ///
    /// 与「缓冲攒满 batch_size 自动 flush」「进程退出前 flush_all」形成三重保障：
    /// 低频实例长期攒不满 `batch_size`，没有周期落盘时 DuckDB 会停留在旧快照，
    /// 看板/趋势图查不到近期数据（表现为「刚发消息但统计无记录」）。
    pub async fn open_and_init(path: &str, config: &StatsConfig) -> Result<Arc<Self>> {
        let stats = Arc::new(Self::open(path, config.batch_size).await?);
        stats.initialize_default()?;
        stats.spawn_periodic_flush(config.flush_interval_secs);
        Ok(stats)
    }

    /// 启动周期落盘任务（幂等；`interval_secs == 0` 表示关闭）
    ///
    /// 任务只持有 `Weak<Self>`：库被释放时任务自行退出，不构成引用环，也不持有
    /// DuckDB 连接 —— 因此即使在测试中被多次调用，也不会泄漏后台任务或拖住连接。
    /// 无 tokio 运行时时安静跳过，不因后台任务导致调用方 panic。
    fn spawn_periodic_flush(self: &Arc<Self>, interval_secs: u64) {
        if interval_secs == 0 {
            sys_warn!("stats.flush_interval_secs = 0，已关闭统计缓冲周期落盘");
            return;
        }
        // 幂等：重复调用只保留第一个任务
        if self.flush_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            sys_warn!("无 tokio 运行时，已跳过统计缓冲周期落盘任务");
            return;
        };

        let weak = Arc::downgrade(self);
        handle.spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
            // 落盘节奏可容忍漂移：错过调度时顺延而非补跑，避免关停期集中 flush
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // interval 首拍立即就绪，先消费掉，避免启动瞬间空跑一次
            ticker.tick().await;

            loop {
                ticker.tick().await;
                let Some(stats) = weak.upgrade() else {
                    // 统计库已释放（进程关停或测试结束），任务自行退出
                    return;
                };
                if let Err(e) = stats.flush_all(RequestContext::new_system()).await {
                    sys_error!("Stats periodic flush error: {}", e);
                }
            }
        });
    }

    /// Initialize default tables for DefaultStatEvent, ModelCallEvent, and ToolCallEvent
    ///
    /// - default_events: 通用事件表，保留给灵活场景使用
    /// - model_call_events: 模型调用专用表
    /// - tool_call_events: 工具调用专用表
    /// - agent_awake_events: Agent 唤醒专用表
    /// - project_events: Project 业务事件专用表
    /// - task_events: Task 业务事件专用表
    /// - ontology_drift_events: 本体漂移词元原文专用表
    pub fn initialize_default(&self) -> Result<()> {
        self.register_table(DefaultStatTable)?;
        self.register_table(ModelCallStatTable)?;
        self.register_table(ToolCallStatTable)?;
        self.register_table(AgentAwakeStatTable)?;
        self.register_table(ProjectStatTable)?;
        self.register_table(TaskStatTable)?;
        self.register_table(OntologyDriftStatTable)?;
        self.register_table(TriggerExecStatTable)?;
        self.register_table(PolicyDecisionStatTable)?;
        Ok(())
    }

    /// Register a statistic table for a specific event type
    ///
    /// Each event type can be registered to exactly one table.
    /// If registered before, it will be replaced.
    pub fn register_table<E, T>(&self, table: T) -> Result<()>
    where
        E: StatEvent + 'static + Send + Sync,
        T: StatTable<E> + 'static,
    {
        let type_id = TypeId::of::<E>();
        let table_name = table.table_name().to_string();
        let erased: Arc<dyn ErasedStatTable> = Arc::new(ErasedWrapper {
            table,
            _marker: std::marker::PhantomData,
        });

        // Create table if not exists
        let mut conn_guard = self
            .conn
            .lock()
            .map_err(|e| Error::internal(format!("Failed to lock connection: {}", e)))?;
        erased.create_table(&mut conn_guard)?;

        let mut tables = self
            .tables
            .lock()
            .map_err(|e| Error::internal(format!("Failed to lock tables: {}", e)))?;
        tables.insert(
            type_id,
            (table_name.clone(), erased.clone(), ErasedBuffer::new()),
        );

        let mut tables_by_name = self
            .tables_by_name
            .lock()
            .map_err(|e| Error::internal(format!("Failed to lock tables_by_name: {}", e)))?;
        tables_by_name.insert(table_name, erased);

        Ok(())
    }

    /// Get the registered table name for a specific event type
    ///
    /// Returns None if no table is registered for this event type.
    pub fn get_table_name<E>(&self) -> Option<String>
    where
        E: StatEvent + 'static + Send + Sync,
    {
        let type_id = TypeId::of::<E>();
        let tables = self.tables.lock().ok()?;
        tables.get(&type_id).map(|(name, _, _)| name.clone())
    }

    /// Get the registered table by table name
    ///
    /// Returns None if no table is registered with this name.
    pub fn get_table_by_name(&self, name: &str) -> Option<Arc<dyn ErasedStatTable>> {
        let tables_by_name = self.tables_by_name.lock().ok()?;
        tables_by_name.get(name).cloned()
    }

    /// Record a statistic event
    ///
    /// Automatically looks up the table registered for this event type.
    /// If no custom table registered, uses DefaultStatTable.
    /// Automatically flushes when buffer reaches batch_size.
    pub async fn record<E>(&self, ctx: RequestContext, mut event: E) -> Result<()>
    where
        E: StatEvent + 'static + Send + Sync,
    {
        // 审计维度自动注入：联邦请求路径 ctx 带 caller_organization_id（a2a_auth
        // 中间件写入），本地 JWT 路径恒 None。仅声明了该字段的事件类型实际接收。
        event.apply_caller_organization(ctx.caller_organization_id().cloned());

        let type_id = TypeId::of::<E>();
        let need_flush = {
            let mut tables = self
                .tables
                .lock()
                .map_err(|e| Error::internal(format!("Failed to lock tables: {}", e)))?;
            let (_, _, buffer) = tables.get_mut(&type_id).ok_or_else(|| {
                Error::internal(format!(
                    "No table registered for event type {:?}",
                    std::any::type_name::<E>()
                ))
            })?;

            buffer.push(event);
            buffer.len() >= self.batch_size
        };

        // Check if we need to flush
        if need_flush {
            self.flush_event_type::<E>()?;
        }

        Ok(())
    }

    /// Record with explicit table (backward compatibility / explicit override)
    pub async fn record_with_table<E, T>(
        &self,
        _ctx: RequestContext,
        _table: &T,
        event: E,
    ) -> Result<()>
    where
        E: StatEvent + 'static + Send + Sync,
        T: StatTable<E>,
    {
        self.record(_ctx, event).await
    }

    /// Flush all pending events in all tables
    pub async fn flush_all(&self, _ctx: RequestContext) -> Result<()> {
        // Get all type_ids first to avoid borrowing issue
        let type_ids: Vec<TypeId> = {
            let tables = self
                .tables
                .lock()
                .map_err(|e| Error::internal(format!("Failed to lock tables: {}", e)))?;
            tables.keys().cloned().collect()
        };
        for type_id in type_ids {
            self.flush_type_id(type_id)?;
        }
        Ok(())
    }

    /// Flush pending events for a specific event type
    fn flush_event_type<E>(&self) -> Result<()>
    where
        E: StatEvent + 'static,
    {
        let type_id = TypeId::of::<E>();
        self.flush_type_id(type_id)
    }

    /// Flush by type_id
    fn flush_type_id(&self, type_id: TypeId) -> Result<()> {
        // 持有 tables 锁期间完成 take events + 锁 conn + 批量插入。
        // 锁顺序固定为 tables → conn，避免死锁。
        let mut tables = self
            .tables
            .lock()
            .map_err(|e| Error::internal(format!("Failed to lock tables: {}", e)))?;
        let (_, erased, buffer) = tables.get_mut(&type_id).ok_or_else(|| {
            Error::internal(format!("No table registered for type id {:?}", type_id))
        })?;

        if buffer.is_empty() {
            return Ok(());
        }

        let events = buffer.take();

        let mut conn_guard = self
            .conn
            .lock()
            .map_err(|e| Error::internal(format!("Failed to lock connection: {}", e)))?;

        erased.bulk_insert_erased(&mut conn_guard, events)?;

        Ok(())
    }

    /// Get pending buffer length for an event type
    pub fn pending_buffer_len<E>(&self) -> usize
    where
        E: StatEvent + 'static,
    {
        let type_id = TypeId::of::<E>();
        self.tables
            .lock()
            .ok()
            .and_then(|tables| tables.get(&type_id).map(|(_, _, buf)| buf.len()))
            .unwrap_or(0)
    }

    /// Get number of registered event types (tables)
    pub fn registered_table_count(&self) -> usize {
        self.tables.lock().map(|tables| tables.len()).unwrap_or(0)
    }

    /// Generic aggregation query with filters, grouping, and aggregations
    ///
    /// Works on the specified table where all model call events are stored
    /// with tags and metrics in JSON columns.
    /// If table_name is None, defaults to "default_events".
    pub async fn query_aggregation(
        &self,
        ctx: RequestContext,
        table_name: Option<&str>,
        filters: &[StatFilter],
        group_by: &[&str],
        aggregations: &[StatAggregation],
        time_range: Option<(i64, i64)>,
    ) -> Result<Vec<AggregationRow>> {
        let table = table_name.unwrap_or("default_events");
        let (sql, params) =
            self.build_aggregation_query(table, filters, group_by, aggregations, time_range)?;

        let json_rows = self.query(ctx, &sql, &params).await?;

        // Convert JSON rows to AggregationRow
        let mut result = Vec::with_capacity(json_rows.len());
        for json_row in json_rows {
            let obj = match json_row {
                JsonValue::Object(obj) => obj,
                _ => continue,
            };

            let mut groups = HashMap::new();
            let mut aggr_results = HashMap::new();

            for (key, value) in obj {
                if group_by.contains(&key.as_str()) {
                    groups.insert(key, value);
                } else {
                    // Convert to f64 for aggregation result
                    let f = match value {
                        JsonValue::Number(n) => n.as_f64().unwrap_or(0.0),
                        _ => 0.0,
                    };
                    aggr_results.insert(key, f);
                }
            }

            result.push(AggregationRow {
                groups,
                aggregations: aggr_results,
            });
        }

        Ok(result)
    }

    /// Build SQL query string and parameters from filters/grouping/aggregations
    fn build_aggregation_query(
        &self,
        table_name: &str,
        filters: &[StatFilter],
        group_by: &[&str],
        aggregations: &[StatAggregation],
        time_range: Option<(i64, i64)>,
    ) -> Result<(String, Vec<StatParam>)> {
        let table = self
            .get_table_by_name(table_name)
            .ok_or_else(|| Error::internal(format!("Table not found: {}", table_name)))?;
        let mut sql = String::from("SELECT ");
        let mut params: Vec<StatParam> = Vec::new();

        // Add group by columns
        for (i, col) in group_by.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&format!("{} AS {}", table.column_sql(col), col));
        }

        // Add aggregations
        if (!group_by.is_empty() || !aggregations.is_empty()) && !group_by.is_empty() {
            sql.push_str(", ");
        }
        for (i, agg) in aggregations.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            match agg {
                StatAggregation::Count => {
                    sql.push_str("COUNT(*) AS count");
                }
                StatAggregation::Sum(metric) => {
                    sql.push_str(&format!(
                        "COALESCE(SUM(CAST({} AS DOUBLE)), 0) AS {}",
                        table.metric_sql(metric),
                        metric
                    ));
                }
                StatAggregation::Avg(metric) => {
                    sql.push_str(&format!(
                        "COALESCE(AVG(CAST({} AS DOUBLE)), 0) AS {}",
                        table.metric_sql(metric),
                        metric
                    ));
                }
            }
        }

        // FROM clause
        sql.push_str(&format!(" FROM {} WHERE 1=1", table_name));

        // Add time range filter if provided
        if let Some((start, end)) = time_range {
            sql.push_str(" AND timestamp >= ? AND timestamp <= ?");
            params.push(StatParam::Int(start));
            params.push(StatParam::Int(end));
        }

        // Add other filters
        let mut sql = self.append_filters(sql, filters, &mut params, table.as_ref());

        // Add GROUP BY if needed
        if !group_by.is_empty() {
            sql.push_str(" GROUP BY ");
            for (i, col) in group_by.iter().enumerate() {
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push_str(col);
            }
            sql.push_str(" ORDER BY ");
            sql.push_str(group_by[0]);
        }

        Ok((sql, params))
    }

    /// Query time series data with specified interval
    ///
    /// If table_name is None, defaults to "default_events".
    ///
    /// `extra_metrics` 追加额外**求和**的指标列（如 `cached_tokens` / `reasoning_tokens`），
    /// 结果写回 [`TimeSeriesPoint`] 的固定字段。不传时这两项恒为 0；
    /// 只有确有该列的专用表才能声明，否则 SQL 会因未知列报错。
    ///
    /// ⚠️ `extra_metrics` 的口径是 **SUM**（`COALESCE(SUM(CAST(col AS DOUBLE)), 0)`），
    /// 它既表达不了平均值，也丢掉了「真实 0」与「无数据」的区分。需要平均请走
    /// `avg_duration`，不要往 `extra_metrics` 里塞列名硬凑。
    // 参数已按职责分组（目标表 / 过滤 / 时间窗 / 两个取数扩展），再抽一个结构体只会把
    // 唯一调用点的构造搬长而不减少概念数——本函数是统计模块的底层取数原语，刻意保持扁平。
    #[allow(clippy::too_many_arguments)]
    pub async fn query_time_series(
        &self,
        ctx: RequestContext,
        table_name: Option<&str>,
        filters: &[StatFilter],
        interval: StatsInterval,
        time_range: (i64, i64),
        extra_metrics: &[&str],
        avg_duration: bool,
    ) -> Result<Vec<TimeSeriesPoint>> {
        let table = table_name.unwrap_or("default_events");
        let table_meta = self
            .get_table_by_name(table)
            .ok_or_else(|| Error::internal(format!("Table not found: {}", table)))?;

        // ⚠️ 必须用模减法而非 `timestamp / n`：DuckDB 的 `/` 是浮点除（BIGINT/BIGINT → DOUBLE），
        // 浮点聚合既按事件逐条分组（失去 bucket 语义），返回值还带精度误差，
        // 经 parse_time_series_point 的 as_i64() 解析会整体落 0。
        let truncate_func = match interval {
            StatsInterval::Minutely => "(timestamp - (timestamp % 60000))",
            StatsInterval::Hourly => "(timestamp - (timestamp % 3600000))",
            StatsInterval::Daily => "(timestamp - (timestamp % 86400000))",
        };

        let tokens_input_col = table_meta.metric_sql("tokens_input");
        let tokens_output_col = table_meta.metric_sql("tokens_output");
        let mut extra_cols = String::new();
        for metric in extra_metrics {
            extra_cols.push_str(&format!(
                ",
                COALESCE(SUM(CAST({} AS DOUBLE)), 0) AS {}",
                table_meta.metric_sql(metric),
                metric
            ));
        }

        // 平均耗时：口径与上面的 SUM 不同——`duration_ms` 是**可空**列，AVG 与 COUNT
        // 都忽略 NULL，且这里**故意不加 COALESCE**：桶内一条带耗时的记录都没有时，
        // NULL 才是正确表达（写成 0 等于伪造「调用瞬时返回」）。COUNT 一并取出，
        // 供上层按样本数加权求全窗口平均，避免「对桶均值再求简单平均」的错误口径。
        let avg_cols = if avg_duration {
            let dur = table_meta.metric_sql("duration_ms");
            format!(
                ",
                AVG(CAST({dur} AS DOUBLE)) AS avg_duration_ms,
                COUNT({dur}) AS duration_sample_count"
            )
        } else {
            String::new()
        };

        let sql = format!(
            "SELECT
                {} AS interval_start,
                COALESCE(SUM(CAST({} AS DOUBLE)), 0) AS tokens_input,
                COALESCE(SUM(CAST({} AS DOUBLE)), 0) AS tokens_output{extra_cols}{avg_cols},
                COUNT(*) AS call_count
             FROM {}
             WHERE timestamp >= ? AND timestamp <= ?",
            truncate_func, tokens_input_col, tokens_output_col, table
        );

        let mut params: Vec<StatParam> =
            vec![StatParam::Int(time_range.0), StatParam::Int(time_range.1)];

        // Add additional filters
        let sql = self.append_filters(sql, filters, &mut params, table_meta.as_ref());

        // Group by interval
        let sql = format!("{} GROUP BY interval_start ORDER BY interval_start", sql);

        let json_rows = self.query(ctx, &sql, &params).await?;

        let mut result = Vec::with_capacity(json_rows.len());
        for json_row in json_rows {
            let obj = match json_row {
                JsonValue::Object(o) => o,
                _ => continue,
            };

            let interval_start = obj
                .get("interval_start")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let tokens_input = obj
                .get("tokens_input")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64;
            let tokens_output = obj
                .get("tokens_output")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64;
            let tokens_cached = obj
                .get("cached_tokens")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64;
            let tokens_reasoning = obj
                .get("reasoning_tokens")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64;
            let call_count = obj
                .get("call_count")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64;

            // NULL → None：`as_f64()` 对 JSON null 返回 None，正是「该桶无耗时样本」。
            // 这里不能 `unwrap_or(0.0)`，那会把「没数据」压成「0 毫秒」。
            let avg_duration_ms = obj.get("avg_duration_ms").and_then(|v| v.as_f64());
            let duration_sample_count = obj
                .get("duration_sample_count")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64;

            result.push(TimeSeriesPoint {
                interval_start,
                tokens_input,
                tokens_output,
                tokens_cached,
                tokens_reasoning,
                call_count,
                avg_duration_ms,
                duration_sample_count,
            });
        }

        Ok(result)
    }

    /// Helper: append filter conditions to SQL and collect params
    fn append_filters(
        &self,
        mut sql: String,
        filters: &[StatFilter],
        params: &mut Vec<StatParam>,
        table: &dyn ErasedStatTable,
    ) -> String {
        for filter in filters {
            match filter {
                StatFilter::Equals { key, value } => {
                    sql.push_str(&format!(" AND {} = ?", table.filter_equals_sql(key)));
                    let s = match value {
                        JsonValue::String(s) => s.clone(),
                        _ => value.to_string(),
                    };
                    params.push(StatParam::Str(s));
                }
                StatFilter::Range { key, min, max } => {
                    if let Some(min_val) = min {
                        sql.push_str(&format!(
                            " AND CAST({} AS DOUBLE) >= ?",
                            table.filter_range_sql(key)
                        ));
                        params.push(StatParam::Double(*min_val));
                    }
                    if let Some(max_val) = max {
                        sql.push_str(&format!(
                            " AND CAST({} AS DOUBLE) <= ?",
                            table.filter_range_sql(key)
                        ));
                        params.push(StatParam::Double(*max_val));
                    }
                }
            }
        }
        sql
    }

    /// Execute a custom SQL query and return results as JSON rows
    pub async fn query(
        &self,
        _ctx: RequestContext,
        sql: &str,
        params: &[StatParam],
    ) -> Result<Vec<JsonValue>> {
        // 将类型安全的 StatParam 转换为 duckdb 需要的 &dyn ToSql
        // 此转换在同步作用域内完成，避免 dyn ToSql（非 Send）跨 .await 边界
        let param_refs: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();

        let conn_guard = self
            .conn
            .lock()
            .map_err(|e| Error::internal(format!("Failed to lock connection: {}", e)))?;

        let mut stmt = conn_guard
            .prepare(sql)
            .map_err(|e| Error::internal(format!("Failed to prepare query: {}", e)))?;

        // duckdb-rs 1.4: need to execute first before getting column info
        // collect rows in a block to drop rows before accessing column_count
        let raw_rows: Result<Vec<Vec<Option<Value>>>> = {
            let mut rows = match stmt.query(param_refs.as_slice()) {
                Ok(r) => r,
                Err(e) => return Err(Error::internal(format!("Failed to execute query: {}", e))),
            };

            let mut raw_rows = Vec::new();
            loop {
                match rows.next() {
                    Ok(None) => break,
                    Ok(Some(row)) => {
                        let mut raw_row = Vec::new();
                        for i in 0.. {
                            match row.get(i) {
                                Ok(cell) => raw_row.push(cell),
                                Err(_) => break,
                            }
                        }
                        raw_rows.push(raw_row);
                    }
                    Err(e) => return Err(Error::internal(format!("Failed to fetch row: {}", e))),
                }
            }

            Ok(raw_rows)
        };

        let raw_rows = raw_rows?;

        // Now rows are dropped, we can safely get column info because stmt has result set
        let column_count = stmt.column_count();
        let mut column_names = Vec::with_capacity(column_count);
        for i in 0..column_count {
            let name = stmt.column_name(i);
            let name = name.cloned().unwrap_or_default();
            column_names.push(name);
        }

        // Convert to JSON
        let mut json_rows = Vec::with_capacity(raw_rows.len());
        for raw_row in raw_rows {
            let mut json_row = JsonValue::Object(serde_json::Map::new());
            for (i, value) in raw_row.into_iter().enumerate() {
                let name = column_names[i].clone();
                let json_value = match value {
                    None => JsonValue::Null,
                    Some(v) => match v {
                        Value::Null => JsonValue::Null,
                        Value::Boolean(b) => JsonValue::Bool(b),
                        Value::TinyInt(i) => JsonValue::from(i as i64),
                        Value::SmallInt(i) => JsonValue::from(i as i64),
                        Value::Int(i) => JsonValue::from(i as i64),
                        Value::BigInt(i) => JsonValue::from(i),
                        Value::Float(f) => JsonValue::from(f as f64),
                        Value::Double(d) => JsonValue::from(d),
                        Value::Text(s) => JsonValue::String(s.clone()),
                        Value::Blob(_) => JsonValue::Null,
                        _ => JsonValue::Null,
                    },
                };
                json_row.as_object_mut().unwrap().insert(name, json_value);
            }
            json_rows.push(json_row);
        }

        Ok(json_rows)
    }
}
