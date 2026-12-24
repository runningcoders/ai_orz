//! System 域 API - 健康检查、定时触发器、备份管理、日志查询
//!
//! 协议化改造：DTO 全部复用 `common::api` 共享定义（此前本地镜像了一份，存在漂移风险），
//! 此处 re-export 保持既有 `crate::api::system::*` 导入路径可用。

pub use common::api::{
    AopStatsDistributionItem, AopStatsDistributionResponse, AopStatsOverviewResponse,
    AopStatsTimeSeriesPoint, AopStatsTimeSeriesResponse, BackupInfo, CleanupToolLogsRequest,
    CleanupToolLogsResponse, EventDetailResponse, EventSummaryResponse, GetWorkspaceMetricsRequest,
    HealthMetricsResponse, LogEntry, QueryLogsResponse, QueueStatsResponse, TaskIdResponse,
    ToolLogStorageResponse, WechatPollChannelMetrics, WorkspaceMetricsResponse,
};

use super::{
    ApiError, api_delete, api_get, api_get_or_default, api_post, api_post_empty, api_put,
    build_query_string,
};

/// 健康检查（返回纯文本）
pub async fn check_health() -> Result<String, ApiError> {
    super::api_get_text("/health").await
}

// ===== 定时触发器 =====

pub async fn list_cron_triggers(
    req: &common::api::ListCronTriggersRequest,
) -> Result<common::api::ListCronTriggersResponse, ApiError> {
    // 状态 / 行为列表统一逗号分隔；Params 宏按目标类型反序列化，别名由其 serde 名决定。
    fn list_param<T: serde::Serialize>(values: &Option<Vec<T>>) -> Option<String> {
        values.as_ref().filter(|v| !v.is_empty()).map(|items| {
            items
                .iter()
                .filter_map(|v| {
                    serde_json::to_value(v)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_string))
                })
                .collect::<Vec<_>>()
                .join(",")
        })
    }
    let qs = build_query_string(&[
        ("trigger_type", req.trigger_type.map(|v| format!("{v:?}"))),
        ("statuses", list_param(&req.statuses)),
        ("behaviors", list_param(&req.behaviors)),
        ("offset", req.offset.map(|v| v.to_string())),
        ("limit", req.limit.map(|v| v.to_string())),
    ]);
    api_get_or_default(&format!("/api/v1/system/cron-triggers{qs}")).await
}

/// 查询日程实例（相对日期词或显式区间），用于三天 / 周视图
pub async fn query_schedule(
    req: common::api::QueryScheduleRequest,
) -> Result<common::api::QueryScheduleResponse, ApiError> {
    api_post("/api/v1/system/schedules/query", &req).await
}

/// 创建带身份的日程（与系统定时任务的 create_cron_trigger 是两个业务入口）
pub async fn create_schedule(
    req: common::api::ScheduleAgentTaskRequest,
) -> Result<common::api::ScheduleAgentTaskResponse, ApiError> {
    api_post("/api/v1/system/schedules", &req).await
}

/// 更新当前用户归属的日程（时间规则整体替换，其它字段按需传）
pub async fn update_schedule(
    req: common::api::UpdateScheduleRequest,
) -> Result<common::api::UpdateScheduleResponse, ApiError> {
    api_post("/api/v1/system/schedules/update", &req).await
}

pub async fn get_cron_trigger(id: &str) -> Result<common::api::GetCronTriggerResponse, ApiError> {
    api_get(&format!("/api/v1/system/cron-triggers/{}", id)).await
}

pub async fn create_cron_trigger(
    req: common::api::CreateCronTriggerRequest,
) -> Result<common::api::CreateCronTriggerResponse, ApiError> {
    api_post("/api/v1/system/cron-triggers", &req).await
}

pub async fn update_cron_trigger(
    req: common::api::UpdateCronTriggerRequest,
) -> Result<common::api::UpdateCronTriggerResponse, ApiError> {
    api_put(
        &format!("/api/v1/system/cron-triggers/{}", req.trigger_id),
        &req,
    )
    .await
}

pub async fn delete_cron_trigger(id: &str) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/system/cron-triggers/{}", id)).await
}

pub async fn pause_cron_trigger(id: &str) -> Result<(), ApiError> {
    // 用 common 强类型 DTO 替代手写 json!({})，避免绕过单一事实源
    api_post_empty(
        &format!("/api/v1/system/cron-triggers/{}/pause", id),
        &common::api::PauseCronTriggerRequest {
            trigger_id: id.to_string(),
        },
    )
    .await
}

pub async fn resume_cron_trigger(id: &str) -> Result<(), ApiError> {
    api_post_empty(
        &format!("/api/v1/system/cron-triggers/{}/resume", id),
        &common::api::ResumeCronTriggerRequest {
            trigger_id: id.to_string(),
        },
    )
    .await
}

/// 查询某触发器执行概览与时序分布（与明细分页独立拉取）
pub async fn query_trigger_exec_stats(
    trigger_id: &str,
    start_at: Option<i64>,
    end_at: Option<i64>,
    bucket_minutes: Option<i64>,
) -> Result<common::api::QueryTriggerExecStatsResponse, ApiError> {
    let qs = build_query_string(&[
        ("start_at", start_at.map(|v| v.to_string())),
        ("end_at", end_at.map(|v| v.to_string())),
        ("bucket_minutes", bucket_minutes.map(|v| v.to_string())),
    ]);
    api_get(&format!(
        "/api/v1/system/cron-triggers/{trigger_id}/exec-stats{qs}"
    ))
    .await
}

/// 查询某触发器（日程维度）的执行明细（分页）
pub async fn query_trigger_exec(
    trigger_id: &str,
    start_at: Option<i64>,
    end_at: Option<i64>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<common::api::QueryTriggerExecResponse, ApiError> {
    let qs = build_query_string(&[
        ("start_at", start_at.map(|v| v.to_string())),
        ("end_at", end_at.map(|v| v.to_string())),
        ("offset", offset.map(|v| v.to_string())),
        ("limit", limit.map(|v| v.to_string())),
    ]);
    api_get(&format!(
        "/api/v1/system/cron-triggers/{trigger_id}/exec-records{qs}"
    ))
    .await
}

// ===== 备份管理 =====

/// 列出所有备份（按 version 降序）
pub async fn list_backups() -> Result<Vec<BackupInfo>, ApiError> {
    api_get_or_default("/api/v1/system/backups").await
}

/// 创建新备份（异步后台任务，返回 task_id）
///
/// 接口只负责登记任务并立刻返回；进度与结果走
/// `GET /api/v1/system/tasks/{task_id}/progress` 轮询
/// （`crate::api::background_task::get_task_progress`）。
pub async fn create_backup() -> Result<TaskIdResponse, ApiError> {
    let body = serde_json::json!({});
    api_post("/api/v1/system/backups", &body).await
}

/// 删除指定版本的备份
pub async fn delete_backup(version: u64) -> Result<(), ApiError> {
    api_delete(&format!("/api/v1/system/backups/{}", version)).await
}

/// 获取指定版本的恢复脚本（POST，返回纯文本 bash 脚本）
///
/// 后端以 text/plain 返回，不经过 ApiResponse 包装，
/// 因此直接使用底层 reqwest 客户端处理。
pub async fn get_restore_script(version: u64) -> Result<String, ApiError> {
    let path = format!("/api/v1/system/backups/{}/restore", version);
    let url = crate::config::current_config().api_url(&path);
    let body = serde_json::json!({});
    let resp = super::client()
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| super::network_err(e, &path))?;
    let status = resp.status();
    if !status.is_success() {
        super::handle_unauthorized(status.as_u16());
        return Err(super::parse_error_response(resp, &path).await);
    }
    resp.text().await.map_err(|e| ApiError {
        http_status: 200,
        error_code: None,
        message: e.to_string(),
    })
}

// ===== 日志查询 =====

/// 查询日志
pub async fn query_logs(req: &common::api::LogQueryRequest) -> Result<QueryLogsResponse, ApiError> {
    let qs = super::build_query_string(&[
        ("keyword", req.keyword.clone()),
        ("log_id", req.log_id.clone()),
        ("level", req.level.clone()),
        ("start_time", req.start_time.map(|v| v.to_string())),
        ("end_time", req.end_time.map(|v| v.to_string())),
        ("page", req.page.map(|v| v.to_string())),
        ("page_size", req.page_size.map(|v| v.to_string())),
    ]);
    api_get(&format!("/api/v1/system/logs{}", qs)).await
}

// ===== AOP 队列监控 =====

/// 获取所有队列统计
pub async fn get_all_queue_stats() -> Result<Vec<QueueStatsResponse>, ApiError> {
    api_get_or_default("/api/v1/system/aop/stats").await
}

/// 获取指定消费者队列统计
#[allow(dead_code)]
pub async fn get_queue_stats(consumer: &str) -> Result<QueueStatsResponse, ApiError> {
    api_get(&format!("/api/v1/system/aop/{}/stats", consumer)).await
}

/// 查询事件列表
pub async fn list_events(
    req: common::api::ListEventsRequest,
) -> Result<Vec<EventSummaryResponse>, ApiError> {
    let qs = super::build_query_string(&[
        ("order_key", req.order_key.clone()),
        ("status", req.status.clone()),
        ("limit", req.limit.map(|v| v.to_string())),
        ("offset", req.offset.map(|v| v.to_string())),
    ]);
    let url = format!("/api/v1/system/aop/{}/events{}", req.consumer, qs);
    api_get_or_default(&url).await
}

/// 获取事件详情
pub async fn get_event(req: common::api::GetEventRequest) -> Result<EventDetailResponse, ApiError> {
    api_get(&format!(
        "/api/v1/system/aop/{}/events/{}",
        req.consumer, req.event_id
    ))
    .await
}

// ===== AOP 实时统计 =====

/// 获取 AOP 统计概览
pub async fn get_aop_stats_overview() -> Result<AopStatsOverviewResponse, ApiError> {
    api_get("/api/v1/system/aop/stats/overview").await
}

/// 获取 AOP 统计时序数据
pub async fn get_aop_stats_time_series(
    req: common::api::GetStatsTimeSeriesRequest,
) -> Result<AopStatsTimeSeriesResponse, ApiError> {
    let qs = super::build_query_string(&[
        // 请求侧是严格枚举（common::enums::EventTopic），按线格式字符串传参
        ("event_kind", req.event_kind.map(|t| t.as_str().to_string())),
        ("consumer_name", req.consumer_name.clone()),
        ("status", req.status.clone()),
    ]);
    api_get(&format!("/api/v1/system/aop/stats/time-series{}", qs)).await
}

/// 获取 AOP 统计分布
pub async fn get_aop_stats_distribution(
    req: common::api::GetStatsDistributionRequest,
) -> Result<AopStatsDistributionResponse, ApiError> {
    let qs = super::build_query_string(&[
        ("group_by", Some(req.group_by.clone())),
        ("status", req.status.clone()),
    ]);
    api_get(&format!("/api/v1/system/aop/stats/distribution{}", qs)).await
}

// ===== 系统健康指标（HUD 仪表盘墙用） =====

/// 获取系统健康指标（HUD 仪表盘墙用）
pub async fn get_health_metrics() -> Result<HealthMetricsResponse, ApiError> {
    api_get("/api/v1/system/health/metrics").await
}

// ===== 工作台顶栏聚合指标 =====

/// 获取工作台顶栏聚合指标（概览计数 + 运行态三色 + 窗口统计 + 队列积压）
///
/// 单一端点覆盖顶栏全部数字，30 秒轮询即可；注意统计事件是批次刷盘，
/// 最近 1~2 分钟可能尚未落库，读数偏低属预期。
pub async fn get_workspace_metrics(
    req: GetWorkspaceMetricsRequest,
) -> Result<WorkspaceMetricsResponse, ApiError> {
    let qs = super::build_query_string(&[("minutes", req.minutes.map(|m| m.to_string()))]);
    api_get(&format!("/api/v1/system/workspace/metrics{}", qs)).await
}

// ===== 工具日志存储监控与清理（① 运行时输出层治理） =====

/// 工具日志存储占用统计（按天分区 + 保留策略）
pub async fn get_tool_log_storage() -> Result<ToolLogStorageResponse, ApiError> {
    api_get("/api/v1/system/storage/tool-logs").await
}

/// 手动清理超期工具日志（retention_days 缺省读服务端 [tool_log] 配置）
pub async fn cleanup_tool_logs(
    req: common::api::CleanupToolLogsRequest,
) -> Result<CleanupToolLogsResponse, ApiError> {
    api_post("/api/v1/system/storage/tool-logs/cleanup", &req).await
}

// ===== 统一后台进程管理（shell_list / shell_status / shell_kill 的 HTTP 面） =====

/// 列出后台进程（可见范围由后端按调用方身份过滤）
pub async fn list_processes() -> Result<common::api::ListProcessesResponse, ApiError> {
    api_get("/api/v1/system/processes").await
}

/// 查询单个进程状态（探活 + 日志尾部）
pub async fn get_process_status(
    pid: u32,
    tail_lines: Option<usize>,
) -> Result<common::api::ShellStatusResponse, ApiError> {
    let qs = super::build_query_string(&[("tail_lines", tail_lines.map(|v| v.to_string()))]);
    api_get(&format!("/api/v1/system/processes/{}{}", pid, qs)).await
}

/// 终止进程（killed=false 表示进程已退出）
pub async fn kill_process(pid: u32) -> Result<common::api::ShellKillResponse, ApiError> {
    api_post(
        &format!("/api/v1/system/processes/{}/kill", pid),
        &serde_json::json!({}),
    )
    .await
}

// ===== 向量索引重建 =====

/// 触发向量索引重建（仅 SuperAdmin），返回后台任务 ID
///
/// `entities` 收窄重建范围（技能库页面传 `["skill"]`，缺省 = 全部 8 类）；
/// `mode` 决定重建形态：
/// - `Missing`（查漏补缺）：不清空集合，逐条比 hash，只补缺失/已变条目 —— 便宜；
/// - `Force`（强制重建）：清空后全量重算，每条都真实调 embedding —— 贵但最彻底；
/// - `Auto`（幂等）：口径没变就整体跳过，只给自动触发用，不要放在按钮上。
///
/// 拿到 `task_id` 后用 `crate::api::background_task::get_task_progress` 轮询进度。
pub async fn rebuild_vectors(
    req: common::api::RebuildVectorsRequest,
) -> Result<common::api::TaskIdResponse, ApiError> {
    api_post("/api/v1/system/vector-rebuild", &req).await
}

/// 触发向量重建并轮询到终态（2s 间隔，连续 3 次查询失败则放弃）。
///
/// `on_progress` 用于接收最近一次进度快照；成功返回 `Ok(())`，失败返回错误信息。
pub async fn rebuild_vectors_and_wait(
    req: common::api::RebuildVectorsRequest,
    mut on_progress: impl FnMut(&common::api::TaskProgressSnapshot),
) -> Result<(), String> {
    let resp = rebuild_vectors(req).await.map_err(|e| e.to_string())?;
    let mut consecutive_errors = 0u32;
    loop {
        match super::background_task::get_task_progress(&resp.task_id).await {
            Ok(progress) => {
                consecutive_errors = 0;
                let finished = progress.status == common::api::TaskStatus::Completed;
                let failed = progress.status == common::api::TaskStatus::Failed;
                let error = progress.error.clone();
                on_progress(&progress);
                if finished {
                    return Ok(());
                }
                if failed {
                    return Err(error.unwrap_or_else(|| "未知错误".to_string()));
                }
            }
            Err(e) => {
                consecutive_errors += 1;
                if consecutive_errors >= 3 {
                    return Err(format!("进度查询连续失败: {}", e));
                }
            }
        }
        gloo_timers::future::sleep(std::time::Duration::from_secs(2)).await;
    }
}
