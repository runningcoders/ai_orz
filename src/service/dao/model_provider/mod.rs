//! Model Provider DAO 模块

use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::pkg::stats::{AggregationRow, StatAggregation, StatEvent, StatFilter, Stats};
use common::api::PagedResult;
use common::enums::{ModelCapability, ModelProviderStatus, ProviderType};
use common::error::Result;
use common::models::{
    CallSummary, ModelCallStats, StatsFetchOptions, StatsInterval, TimeSeriesPoint, TokenSumResult,
};
use serde_json::Value as JsonValue;

/// ModelProvider 查询参数
#[derive(Debug, Clone, Default)]
pub struct ModelProviderQuery {
    pub provider_type: Option<ProviderType>,
    pub capability: Option<ModelCapability>,
    pub status: Option<ModelProviderStatus>,
    pub exclude_status: Option<ModelProviderStatus>,
    pub pagination: common::api::PaginationParams,
}

/// Model Provider DAO 接口
#[async_trait::async_trait]
pub trait ModelProviderDao: Send + Sync {
    async fn insert(&self, ctx: RequestContext, provider: &ModelProviderPo) -> Result<()>;
    async fn find_by_id(&self, ctx: RequestContext, id: &str) -> Result<Option<ModelProviderPo>>;

    /// 通用查询
    async fn query(
        &self,
        ctx: RequestContext,
        query: ModelProviderQuery,
    ) -> Result<PagedResult<ModelProviderPo>>;

    async fn find_all(&self, ctx: RequestContext) -> Result<Vec<ModelProviderPo>>;
    async fn update(&self, ctx: RequestContext, provider: &ModelProviderPo) -> Result<()>;
    async fn delete(&self, ctx: RequestContext, provider: &ModelProviderPo) -> Result<()>;

    /// 获取默认的 Embedding Provider（第一个可用的）
    async fn get_default_embedding_provider(
        &self,
        ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>>;

    /// 获取当前启用的 Embedding Provider（用于唯一性校验）
    async fn find_enabled_embedding_provider(
        &self,
        ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>>;

    /// 获取默认的小脑 Provider（第一个可用的 Decision 记录）
    ///
    /// 与 `get_default_embedding_provider` 同构：「capability=Decision + status=Normal」
    /// 单启用记录即默认小脑标记（无 tag/is_default 字段，model_providers 表零 migration）；
    /// api_key 为空的记录不可用，跳过。无启用记录返回 None（合法：运行时兜底归二期）。
    async fn get_default_cerebellum_provider(
        &self,
        ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>>;

    /// 获取当前启用的小脑 Provider（用于单启用守卫校验）
    async fn find_enabled_decision_provider(
        &self,
        ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>>;

    // ==================== 能力参数化默认取法（P0a 语音五官） ====================
    //
    // 下面两个方法是 **trait 默认实现**：body 只调 `self.query(...)`，因此
    // sqlite impl 与全仓 8 处 mock impl（dal/tool_test.rs、dal/memory/test_support.rs
    // 的 :79 与 :279、dal/skill/test_support.rs、dal/message_test.rs、
    // dal/agent/agent_test.rs、dal/project_test.rs、dal/task_test.rs）
    // **一行都不用改**。若改成强制方法，这 8 处必须同步实现——只剩成本没有收益。
    //
    // 形参化后还能覆盖未来任何新能力：以后加「眼睛」之类不必再加一对方法。
    // 既有四个方法（embedding / cerebellum 各一 default + 各一 enabled）
    // 保持原样不动：它们已被 8 处 mock 实现，动它们就要删 8 处同名方法。

    /// 按能力取默认 provider：第一个 `status=Normal`、`api_key` 非空且协议已有实现的记录
    ///
    /// 与 `get_default_embedding_provider` / `get_default_cerebellum_provider`
    /// 同口径（后两者逐步并入本口径），过滤规则统一见
    /// [`crate::pkg::provider::provider_record_usable`]：状态 / 能力 / api_key / 协议实现。
    /// 无可用记录返回 `None`（合法，由调用方决定降级策略）。
    async fn get_default_provider_by_capability(
        &self,
        ctx: RequestContext,
        capability: ModelCapability,
    ) -> Result<Option<ModelProviderPo>> {
        let page = self
            .query(
                ctx,
                ModelProviderQuery {
                    capability: Some(capability),
                    status: Some(ModelProviderStatus::Normal),
                    pagination: common::api::PaginationParams {
                        limit: Some(100),
                        offset: None,
                    },
                    ..Default::default()
                },
            )
            .await?;
        Ok(page
            .items
            .into_iter()
            .find(|p| crate::pkg::provider::provider_record_usable(p, capability)))
    }

    /// 按能力取当前启用的 provider（单启用守卫用）：第一个 `status=Normal` 记录
    ///
    /// 与 `find_enabled_embedding_provider` / `find_enabled_decision_provider`
    /// 同口径（limit 1，**不**过滤 api_key——守卫关心的是「有没有第二条被标成
    /// 启用的记录」，空 key 也算占了启用位，否则会出现两条 Normal 并存的破窗）。
    async fn find_enabled_provider_by_capability(
        &self,
        ctx: RequestContext,
        capability: ModelCapability,
    ) -> Result<Option<ModelProviderPo>> {
        let page = self
            .query(
                ctx,
                ModelProviderQuery {
                    capability: Some(capability),
                    status: Some(ModelProviderStatus::Normal),
                    pagination: common::api::PaginationParams {
                        limit: Some(1),
                        offset: None,
                    },
                    ..Default::default()
                },
            )
            .await?;
        Ok(page.items.into_iter().next())
    }
}

/// ModelProvider 统计查询参数（统一结构体，覆盖所有查询场景）
///
/// 支持按多个维度过滤，所有维度都是可选的，可以组合使用。
#[derive(Debug, Clone, Default)]
pub struct ModelProviderStatsQuery {
    /// ModelProvider ID（可选）
    pub model_provider_id: Option<String>,
    /// Agent ID（可选，按 Agent 维度过滤）
    pub agent_id: Option<String>,
    /// Project ID（可选，按 Project 维度过滤）
    pub project_id: Option<String>,
    /// Task ID（可选，按 Task 维度过滤）
    pub task_id: Option<String>,
    /// User ID（可选，按触发用户维度过滤；Agent 自主思考等无用户上下文的调用不计入）
    pub user_id: Option<String>,
    /// 调用场景（可选）：chat / embedding。None 时默认只查 chat，
    /// 向量化统计仅由向量模型详情页显式指定。
    pub call_kind: Option<String>,
    /// 额外过滤条件
    pub filters: Vec<StatFilter>,
    /// 时间范围（毫秒，None 表示不限）
    pub time_range: Option<(i64, i64)>,
    /// 分组字段（聚合查询专用）
    pub group_by: Vec<String>,
    /// 聚合函数（聚合查询专用）
    pub aggregations: Vec<StatAggregation>,
    /// 时间间隔（时序查询专用）
    pub interval: Option<StatsInterval>,
}

/// ModelProvider 统计 DAO 接口
#[async_trait::async_trait]
pub trait ModelProviderStatsDao: Send + Sync {
    type ModelCallEvent: StatEvent + 'static + Send + Sync;

    fn model_call_table_name(&self, stats: &Stats) -> Option<String> {
        stats.get_table_name::<Self::ModelCallEvent>()
    }

    async fn query_model_calls(
        &self,
        ctx: RequestContext,
        query: ModelProviderStatsQuery,
    ) -> Result<Vec<JsonValue>>;

    async fn query_model_call_aggregation(
        &self,
        ctx: RequestContext,
        query: ModelProviderStatsQuery,
    ) -> Result<Vec<AggregationRow>> {
        let group_by = query.group_by.clone();
        let rows = self.query_model_calls(ctx, query).await?;
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            result.push(parse_aggregation_row(&row, &group_by));
        }
        Ok(result)
    }

    async fn query_model_call_time_series(
        &self,
        ctx: RequestContext,
        mut query: ModelProviderStatsQuery,
    ) -> Result<Vec<TimeSeriesPoint>> {
        if query.interval.is_none() {
            query.interval = Some(StatsInterval::Daily);
        }
        let rows = self.query_model_calls(ctx, query).await?;
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            result.push(parse_time_series_point(&row));
        }
        Ok(result)
    }

    async fn sum_tokens(
        &self,
        ctx: RequestContext,
        mut query: ModelProviderStatsQuery,
    ) -> Result<TokenSumResult> {
        query.group_by = vec![];
        query.aggregations = vec![
            StatAggregation::Sum("tokens_input".into()),
            StatAggregation::Sum("tokens_output".into()),
            StatAggregation::Sum("cached_tokens".into()),
            StatAggregation::Sum("reasoning_tokens".into()),
            StatAggregation::Count,
        ];
        query.interval = None;
        let rows = self.query_model_calls(ctx, query).await?;
        if rows.is_empty() {
            return Ok(TokenSumResult {
                total_tokens_input: 0,
                total_tokens_output: 0,
                total_calls: 0,
                total_cached_tokens: 0,
                total_reasoning_tokens: 0,
            });
        }
        let row = &rows[0];
        Ok(TokenSumResult {
            total_tokens_input: row
                .get("tokens_input")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64,
            total_tokens_output: row
                .get("tokens_output")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64,
            total_calls: row.get("count").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64,
            // 明细列由 `model_call.rs` 的 ALTER 幂等补出；存量行是 NULL，
            // SUM 忽略 NULL 且外层有 COALESCE(...)=0，缺失即 0。
            total_cached_tokens: row
                .get("cached_tokens")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64,
            total_reasoning_tokens: row
                .get("reasoning_tokens")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as u64,
        })
    }

    async fn get_stats(
        &self,
        ctx: RequestContext,
        query: ModelProviderStatsQuery,
        options: StatsFetchOptions,
    ) -> Result<ModelCallStats> {
        let mut stats = ModelCallStats {
            call_summary: None,
            token_summary: None,
            model_call_time_series: None,
            avg_duration_ms: None,
            duration_sample_count: 0,
        };

        if options.with_call_summary {
            let total_calls = self.sum_calls(ctx.clone(), query.clone()).await?;
            let now = chrono::Utc::now().timestamp_millis();
            let instant_query = ModelProviderStatsQuery {
                time_range: Some((now - 1000, now)),
                ..query.clone()
            };
            let instant_calls = self.sum_calls(ctx.clone(), instant_query).await?;
            let instant_qps = instant_calls as f64;

            let avg_qps = if let Some((start, end)) = options.time_range {
                let range_query = ModelProviderStatsQuery {
                    time_range: Some((start, end)),
                    ..query.clone()
                };
                let range_calls = self.sum_calls(ctx.clone(), range_query).await?;
                let duration_secs = (end - start) as f64 / 1000.0;
                if duration_secs > 0.0 {
                    Some(range_calls as f64 / duration_secs)
                } else {
                    None
                }
            } else {
                None
            };

            stats.call_summary = Some(CallSummary {
                total_calls,
                avg_qps,
                instant_qps,
            });
        }

        if options.with_token_summary {
            stats.token_summary = Some(self.sum_tokens(ctx.clone(), query.clone()).await?);
        }

        if options.with_time_series {
            let mut ts_query = query;
            ts_query.time_range = options.time_range;
            ts_query.interval = options.interval.or(Some(StatsInterval::Daily));
            let points = self.query_model_call_time_series(ctx, ts_query).await?;
            // 汇总卡的「平均耗时」从同一批桶**加权**派生，零额外查询：
            // 加权平均 ≡ 全窗口 AVG，故汇总卡与折线图不会互相打架。
            let (avg_duration_ms, duration_sample_count) = weighted_avg_duration_ms(&points);
            stats.avg_duration_ms = avg_duration_ms;
            stats.duration_sample_count = duration_sample_count;
            stats.model_call_time_series = Some(points);
        }

        Ok(stats)
    }

    async fn sum_calls(
        &self,
        ctx: RequestContext,
        mut query: ModelProviderStatsQuery,
    ) -> Result<u64> {
        query.group_by = vec![];
        query.aggregations = vec![StatAggregation::Count];
        query.interval = None;
        let rows = self.query_model_calls(ctx, query).await?;
        if rows.is_empty() {
            return Ok(0);
        }
        Ok(rows[0].get("count").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64)
    }
}

/// 解析 JSON 为 AggregationRow
fn parse_aggregation_row(row: &JsonValue, group_by: &[String]) -> AggregationRow {
    use std::collections::HashMap;
    let obj = match row {
        JsonValue::Object(o) => o,
        _ => {
            return AggregationRow {
                groups: HashMap::new(),
                aggregations: HashMap::new(),
            };
        }
    };

    let mut groups = HashMap::new();
    let mut aggregations = HashMap::new();

    for (key, value) in obj {
        if group_by.contains(key) {
            groups.insert(key.clone(), value.clone());
        } else {
            let f = match value {
                JsonValue::Number(n) => n.as_f64().unwrap_or(0.0),
                _ => 0.0,
            };
            aggregations.insert(key.clone(), f);
        }
    }

    AggregationRow {
        groups,
        aggregations,
    }
}

/// 解析 JSON 为 TimeSeriesPoint
fn parse_time_series_point(row: &JsonValue) -> TimeSeriesPoint {
    let obj = match row.as_object() {
        Some(o) => o,
        _ => {
            return TimeSeriesPoint {
                interval_start: 0,
                tokens_input: 0,
                tokens_output: 0,
                tokens_cached: 0,
                tokens_reasoning: 0,
                call_count: 0,
                avg_duration_ms: None,
                duration_sample_count: 0,
            };
        }
    };

    TimeSeriesPoint {
        interval_start: obj
            .get("interval_start")
            .and_then(|v| v.as_i64())
            .unwrap_or(0),
        tokens_input: obj
            .get("tokens_input")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64,
        tokens_output: obj
            .get("tokens_output")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64,
        tokens_cached: obj
            .get("tokens_cached")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64,
        tokens_reasoning: obj
            .get("tokens_reasoning")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64,
        call_count: obj
            .get("call_count")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64,
        // 显式保留 None：`as_f64()` 对 JSON null 返回 None，「桶内无耗时样本」不能被
        // 压成 0.0（0 毫秒是有效数据，会拉低均值）。
        avg_duration_ms: obj.get("avg_duration_ms").and_then(|v| v.as_f64()),
        duration_sample_count: obj
            .get("duration_sample_count")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u64,
    }
}

/// 由时序桶按**样本数加权**求全窗口平均耗时
///
/// `Σ(桶均值 × 桶样本数) / Σ桶样本数` 在数学上恒等于「全窗口 `AVG(duration_ms)`」，
/// 因此它与折线图**同源**、可被独立实现路径复算（DuckDB 直查可对照），
/// 不需要为汇总卡再发一次查询。
///
/// 返回 `(None, 0)` 表示该窗口没有任何带耗时的记录——**不是 0 毫秒**：
/// 0 是「一次调用瞬时返回」，两者在展示层必须分开（前者显示「无数据」）。
///
/// 桶均值为 `Some` 而样本数为 0 属数据不一致（SQL 侧不可能产出：AVG 非空的桶
/// COUNT 必 > 0），遇到时跳过而不是按 0 样本计入，避免把不一致放大成错误的均值。
fn weighted_avg_duration_ms(points: &[TimeSeriesPoint]) -> (Option<f64>, u64) {
    let mut weighted_sum = 0.0_f64;
    let mut total_samples = 0_u64;
    for p in points {
        let Some(avg) = p.avg_duration_ms else {
            continue;
        };
        if p.duration_sample_count == 0 {
            continue;
        }
        weighted_sum += avg * p.duration_sample_count as f64;
        total_samples += p.duration_sample_count;
    }
    if total_samples == 0 {
        (None, 0)
    } else {
        (Some(weighted_sum / total_samples as f64), total_samples)
    }
}

pub mod catalog;

mod sqlite;
pub use self::sqlite::{dao, init, try_dao};

pub mod stats_duckdb;
pub use self::stats_duckdb::{stats_dao, stats_init, stats_new};

#[cfg(test)]
mod sqlite_test;

#[cfg(test)]
mod stats_duckdb_test;
