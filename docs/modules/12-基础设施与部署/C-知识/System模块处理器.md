# System模块处理器

<cite>
**本文引用的文件**
- [src/handlers/system/mod.rs](src/handlers/system/mod.rs)
- [src/handlers/system/backup/mod.rs](src/handlers/system/backup/mod.rs)
- [src/handlers/system/backup/create_backup.rs](src/handlers/system/backup/create_backup.rs)
- [src/handlers/system/backup/list_backups.rs](src/handlers/system/backup/list_backups.rs)
- [src/handlers/system/backup/restore_backup.rs](src/handlers/system/backup/restore_backup.rs)
- [src/handlers/system/cron_trigger/mod.rs](src/handlers/system/cron_trigger/mod.rs)
- [src/handlers/system/cron_trigger/create_cron_trigger.rs](src/handlers/system/cron_trigger/create_cron_trigger.rs)
- [src/handlers/system/logs/query_logs.rs](src/handlers/system/logs/query_logs.rs)
- [src/handlers/system/process/mod.rs](src/handlers/system/process/mod.rs)
- [src/handlers/system/process/shell_list.rs](src/handlers/system/process/shell_list.rs)
- [src/handlers/system/process/shell_status.rs](src/handlers/system/process/shell_status.rs)
- [src/handlers/system/process/shell_kill.rs](src/handlers/system/process/shell_kill.rs)
- [src/handlers/system/seed/mod.rs](src/handlers/system/seed/mod.rs)
- [src/handlers/system/aop.rs](src/handlers/system/aop.rs)
- [src/handlers/system/aop_stats.rs](src/handlers/system/aop_stats.rs)
- [src/handlers/system/health_metrics.rs](src/handlers/system/health_metrics.rs)
- [common/src/api/system.rs](common/src/api/system.rs)
- [src/router.rs](src/router.rs)
- [src/handlers/system/workspace_metrics.rs](src/handlers/system/workspace_metrics.rs)

**本文关联的文档（四类互引闭环）**
- 【① Design 决策快照】
  - [workspace_topbar_metrics_design.md](docs/modules/09-统计与监控/A-设计/workspace_topbar_metrics_design.md) — 聚合端点放 system handler 域的决策 + 5s/30s 合并为单 30s 节奏的理由
- 【④ RAG 原子知识卡】
  - [工作台顶栏聚合指标：system handler 跨域编排 + 前端 30s 单轮询](docs/modules/05-任务与项目/C-知识/工作台顶栏聚合指标：system handler 跨域编排 + 前端 30s 单轮询/工作台顶栏聚合指标：system handler 跨域编排 + 前端 30s 单轮询.md)
</cite>

## 更新摘要
**变更内容**
- 新增进程管理处理器章节，涵盖 shell_list、shell_status、shell_kill 三个双暴露处理器
- 更新系统API结构，增加进程管理相关的请求和响应类型
- 补充路由配置中进程管理端点的注册信息
- 增强权限控制和Agent范围过滤说明
- 新增工作台顶栏聚合 handler（`workspace_metrics.rs`），单一端点跨域编排 project/hr/runtime/finance/system 五域能力，前端 30s 单轮询即可拿到顶栏全部数字

## 目录
1. [简介](#简介)
2. [项目结构](#项目结构)
3. [核心组件](#核心组件)
4. [架构总览](#架构总览)
5. [详细组件分析](#详细组件分析)
6. [依赖关系分析](#依赖关系分析)
7. [性能考量](#性能考量)
8. [故障排查指南](#故障排查指南)
9. [结论](#结论)
10. [附录：API示例与最佳实践](#附录api示例与最佳实践)

## 简介
本文件面向 System（系统管理）模块的 HTTP 处理器，覆盖备份恢复、日志查询、定时任务、种子数据管理、AOP 队列监控与实时统计、系统健康指标聚合以及后台进程管理等系统级能力。文档从四层单向调用视角说明 Handler → Domain → DAL → DAO 的职责边界，解释管理员权限控制、系统资源管理、异步任务调度与监控指标收集的实现方式，并给出运维最佳实践与安全建议。

**更新** 新增后台进程管理功能，提供统一的进程列表查询、状态监控和终止操作，支持HTTP端点和LLM工具双暴露模式。

## 项目结构
System 模块按功能域拆分到 handlers/system 下，每个子域进一步按方法粒度拆分为独立文件，便于权限校验、路由绑定与维护。

```mermaid
graph TB
subgraph "HTTP 处理器层"
A["system/mod.rs"]
B["backup/*"]
C["cron_trigger/*"]
D["logs/*"]
E["process/*"]
F["seed/*"]
G["aop.rs / aop_stats.rs"]
W["workspace_metrics.rs<br/>工作台顶栏聚合"]
H["health_metrics.rs"]
end
subgraph "领域服务层"
I["service::domain::system::domain()"]
end
subgraph "共享 API DTO"
J["common::api::system::*"]
end
A --> B
A --> C
A --> D
A --> E
A --> F
A --> G
A --> W
A --> H
B --> I
C --> I
D --> I
E --> I
F --> I
G --> I
W --> I
H --> I
B --> J
C --> J
D --> J
E --> J
F --> J
G --> J
W --> J
H --> J
```

图表来源
- [src/handlers/system/mod.rs:1-14](src/handlers/system/mod.rs#L1-L14)
- [common/src/api/system.rs:1-328](common/src/api/system.rs#L1-L328)

章节来源
- [src/handlers/system/mod.rs:1-14](src/handlers/system/mod.rs#L1-L14)

## 核心组件
- 备份恢复：创建备份、列出备份、生成恢复脚本；高危操作二次校验 SuperAdmin。
- 日志查询：分页、关键词、级别、时间范围过滤的应用日志检索。
- 定时任务：一次性与间隔触发器创建与管理（Cron 表达式暂不支持）。
- 种子数据：导出/导入组织、用户、模型 Provider、Agent、Skill 的快照，支持差异对比与敏感字段注入。
- AOP 队列监控：查看各消费者队列状态、事件列表与详情。
- AOP 实时统计：概览、时序、分布三类内存统计接口。
- 健康指标：聚合后端在线、AOP 队列积压、活跃 Agent/项目/任务数、运行时长等。
- **新增** 进程管理：后台进程列表查询、状态监控、进程终止，支持Agent范围过滤和探活刷新。
- 工作台顶栏聚合（workspace_metrics.rs）：单一响应覆盖项目/Agent 概览 + 运行态三色 + 模型/工具窗口读数 + AOP 积压；降级策略为单维度失败按 0 呈现

章节来源
- [src/handlers/system/backup/mod.rs:1-33](src/handlers/system/backup/mod.rs#L1-L33)
- [src/handlers/system/logs/query_logs.rs:1-29](src/handlers/system/logs/query_logs.rs#L1-L28)
- [src/handlers/system/cron_trigger/create_cron_trigger.rs:1-68](src/handlers/system/cron_trigger/create_cron_trigger.rs#L1-L68)
- [src/handlers/system/seed/mod.rs:1-675](src/handlers/system/seed/mod.rs#L1-L675)
- [src/handlers/system/aop.rs:1-145](src/handlers/system/aop.rs#L1-L144)
- [src/handlers/system/aop_stats.rs:1-73](src/handlers/system/aop_stats.rs#L1-L73)
- [src/handlers/system/health_metrics.rs:1-135](src/handlers/system/health_metrics.rs#L1-L135)
- [src/handlers/system/process/shell_list.rs:1-144](src/handlers/system/process/shell_list.rs#L1-L143)
- [src/handlers/system/process/shell_status.rs:1-39](src/handlers/system/process/shell_status.rs#L1-L38)
- [src/handlers/system/process/shell_kill.rs:1-31](src/handlers/system/process/shell_kill.rs#L1-L30)
- [common/src/api/system.rs:240-328](common/src/api/system.rs#L240-L328)

## 架构总览
System 模块严格遵循 Adapter→Domain→DAL→DAO 单向调用。Handler 仅负责参数解析、权限校验与编排；Domain 封装业务规则；DAL/DAO 负责持久化。

```mermaid
sequenceDiagram
participant Client as "客户端"
participant Handler as "System Handler"
participant Domain as "System Domain"
participant DAL as "DAL/DAO"
Client->>Handler : "HTTP 请求"
Handler->>Handler : "权限校验(Admin/SuperAdmin)"
Handler->>Domain : "调用领域方法"
Domain->>DAL : "数据访问"
DAL-->>Domain : "结果"
Domain-->>Handler : "业务实体/响应"
Handler-->>Client : "JSON/文本响应"
```

图表来源
- [src/handlers/system/backup/create_backup.rs:1-27](src/handlers/system/backup/create_backup.rs#L1-L25)
- [src/handlers/system/seed/mod.rs:273-409](src/handlers/system/seed/mod.rs#L273-L409)
- [src/handlers/system/aop.rs:14-41](src/handlers/system/aop.rs#L14-L41)

## 详细组件分析

### 备份恢复
- 职责：提供备份创建、备份列表、恢复脚本生成；对创建/删除/恢复等高危操作进行 SuperAdmin 二次校验。创建备份为异步任务（task_type=backup_create，返回 TaskIdResponse，进度经 GET /api/v1/system/tasks/{task_id}/progress 轮询）。
- 权限：路由层要求 Admin/SuperAdmin；handler 内部 check_super_admin 再次限制为 SuperAdmin。
- 存储：备份信息通过 DAL 返回，恢复脚本以 text/plain 返回供运维执行。

```mermaid
sequenceDiagram
participant Admin as "管理员"
participant Handler as "create_backup_handler"
participant Domain as "backup_manager"
participant DAL as "DAL"
Admin->>Handler : "POST /api/v1/system/backups"
Handler->>Handler : "check_super_admin() → 有活跃备份任务 → 409 → registry().register(BackupCreateTask)"
Handler-->>Admin : "200 OK + TaskIdResponse{task_id}"
Admin->>Handler : "GET /api/v1/system/tasks/{task_id}/progress（轮询）"
Handler->>Domain : "（后台）create_backup(ctx, progress)"
Domain->>DAL : "写入备份元数据/归档（spawn_blocking）"
DAL-->>Domain : "BackupInfo"
Domain-->>Handler : "BackupInfo（task.result）"
```

图表来源
- [src/handlers/system/backup/create_backup.rs:1-27](src/handlers/system/backup/create_backup.rs#L1-L25)
- [src/handlers/system/backup/mod.rs:19-32](src/handlers/system/backup/mod.rs#L19-L32)

章节来源
- [src/handlers/system/backup/mod.rs:1-33](src/handlers/system/backup/mod.rs#L1-L33)
- [src/handlers/system/backup/create_backup.rs:1-27](src/handlers/system/backup/create_backup.rs#L1-L25)
- [src/handlers/system/backup/list_backups.rs:1-22](src/handlers/system/backup/list_backups.rs#L1-L20)
- [src/handlers/system/backup/restore_backup.rs:1-36](src/handlers/system/backup/restore_backup.rs#L1-L35)

### 日志查询
- 职责：分页查询应用日志，支持关键词、日志 ID、级别、起止时间过滤。
- 权限：路由层要求 Admin/SuperAdmin。
- 数据流：Handler 组装 LogQuery 后交由 Domain.log_query().query_logs 处理。

```mermaid
flowchart TD
Start(["进入 query_logs"]) --> Build["组装 LogQuery<br/>keyword/log_id/level/time/page"]
Build --> CallDomain["调用 domain.log_query().query_logs"]
CallDomain --> Result{"查询成功?"}
Result -- 否 --> Err["返回错误"]
Result -- 是 --> Return["返回 LogPageResult"]
Err --> End(["结束"])
Return --> End
```

图表来源
- [src/handlers/system/logs/query_logs.rs:1-29](src/handlers/system/logs/query_logs.rs#L1-L28)

章节来源
- [src/handlers/system/logs/query_logs.rs:1-29](src/handlers/system/logs/query_logs.rs#L1-L28)

### 定时任务（Cron Trigger）
- 职责：创建一次性或间隔型触发器；Cron 表达式类型当前不支持。
- 权限：路由层要求 Admin/SuperAdmin。
- 行为：根据类型计算 next_run_at，持久化触发器并返回详情。

```mermaid
sequenceDiagram
participant Admin as "管理员"
participant Handler as "create_cron_trigger"
participant Domain as "cron_manager"
Admin->>Handler : "POST /api/v1/system/cron-triggers"
Handler->>Handler : "校验参数/计算 next_run_at"
Handler->>Domain : "create_trigger(trigger)"
Domain-->>Handler : "trigger_id"
Handler->>Domain : "get_trigger(trigger_id)"
Domain-->>Handler : "TriggerDetail"
Handler-->>Admin : "200 OK + Detail"
```

图表来源
- [src/handlers/system/cron_trigger/create_cron_trigger.rs:1-68](src/handlers/system/cron_trigger/create_cron_trigger.rs#L1-L68)

章节来源
- [src/handlers/system/cron_trigger/mod.rs:1-21](src/handlers/system/cron_trigger/mod.rs#L1-L20)
- [src/handlers/system/cron_trigger/create_cron_trigger.rs:1-68](src/handlers/system/cron_trigger/create_cron_trigger.rs#L1-L68)

### 种子数据管理
- 职责：导出/导入组织、用户、模型 Provider、Agent、Skill 的快照；支持差异对比、DryRun、敏感字段注入与跳过策略。
- 权限：路由层要求 Admin/SuperAdmin；load/apply-default/delete 等高危操作在 handler 内二次校验 SuperAdmin。
- 关键流程：
  - 导出：assemble_snapshot_from_db[_with_progress] 拉取多域数据并组装 SeedSnapshot。
  - 导入：apply_snapshot_to_db[_with_progress] 按策略 upsert，支持 DryRun 仅计算 diff。
  - 技能文件：resolve_skill_file_content 支持 content/ref_path/url 三种来源，url 抓取限 30s/1MB。

```mermaid
flowchart TD
S["开始"] --> Mode{"模式"}
Mode -- "导出" --> Assemble["assemble_snapshot_from_db_with_progress"]
Assemble --> Snapshot["得到 SeedSnapshot"]
Mode -- "导入-DryRun" --> Diff["diff_snapshots(current, snapshot)"]
Diff --> RespDiff["返回 diff + 计数"]
Mode -- "导入-写入" --> Validate["validate_sensitive_fields"]
Validate --> WriteUsers["写入用户"]
WriteUsers --> WriteProviders["写入模型 Provider"]
WriteProviders --> WriteAgents["写入 Agent"]
WriteAgents --> WriteSkills["写入 Skill(含文件内容)"]
WriteSkills --> RespWrite["返回 created/updated/skipped"]
RespDiff --> End["结束"]
RespWrite --> End
```

图表来源
- [src/handlers/system/seed/mod.rs:273-409](src/handlers/system/seed/mod.rs#L273-L409)
- [src/handlers/system/seed/mod.rs:420-671](src/handlers/system/seed/mod.rs#L420-L671)

章节来源
- [src/handlers/system/seed/mod.rs:1-675](src/handlers/system/seed/mod.rs#L1-L675)

### AOP 队列监控
- 职责：查看所有消费者队列统计、按消费者查询队列、列出事件与获取事件详情。
- 权限：由路由层统一保护（通常为 Admin/SuperAdmin）。
- 数据源：SystemDomain.aop_monitor() 提供队列与事件读取。

```mermaid
sequenceDiagram
participant Admin as "管理员"
participant Handler as "aop.rs"
participant Domain as "aop_monitor"
Admin->>Handler : "GET /api/v1/system/aop/stats"
Handler->>Domain : "all_queue_stats()"
Domain-->>Handler : "Vec<QueueStats>"
Handler-->>Admin : "200 OK"
Admin->>Handler : "GET /api/v1/system/aop/{consumer}/events?status=..."
Handler->>Domain : "list_events(consumer, filter)"
Domain-->>Handler : "EventSummary[]"
Handler-->>Admin : "200 OK"
```

图表来源
- [src/handlers/system/aop.rs:14-145](src/handlers/system/aop.rs#L14-L144)

章节来源
- [src/handlers/system/aop.rs:1-145](src/handlers/system/aop.rs#L1-L144)
- [common/src/api/system.rs:55-191](common/src/api/system.rs#L55-L191)

### AOP 实时统计
- 职责：提供概览、时序、分布三类统计，直接读取内存中的 AopStatsCollector 快照，零 DB 查询。
- 权限：由路由层统一保护。
- 特点：毫秒级响应，适合前端仪表盘刷新。

```mermaid
sequenceDiagram
participant Frontend as "前端"
participant Handler as "aop_stats.rs"
participant Domain as "aop_stats"
Frontend->>Handler : "GET stats/overview"
Handler->>Domain : "overview(ctx)"
Domain-->>Handler : "Overview"
Handler-->>Frontend : "200 OK"
Frontend->>Handler : "GET stats/time-series?event_kind=...&consumer_name=...&status=..."
Handler->>Domain : "time_series(...)"
Domain-->>Handler : "Points[]"
Handler-->>Frontend : "200 OK"
```

图表来源
- [src/handlers/system/aop_stats.rs:1-73](src/handlers/system/aop_stats.rs#L1-L73)

章节来源
- [src/handlers/system/aop_stats.rs:1-73](src/handlers/system/aop_stats.rs#L1-L73)
- [common/src/api/system.rs:100-239](common/src/api/system.rs#L100-L239)

### 系统健康指标
- 职责：聚合后端在线、AOP 队列积压、活跃 Agent/项目/任务数、进程运行时长等，供 HUD 展示。
- 实现要点：
  - uptime_secs：首次调用时初始化 OnceLock<Instant> 近似进程运行时长。
  - 各维度通过对应 Domain 的 count_* 接口聚合，失败降级为 0。
- 权限：由路由层统一保护。

```mermaid
sequenceDiagram
participant UI as "HUD 前端"
participant Handler as "health_metrics.rs"
participant Sys as "system domain"
participant Hr as "hr domain"
participant Proj as "project domain"
UI->>Handler : "GET /api/v1/system/health/metrics"
Handler->>Sys : "all_queue_stats()"
Handler->>Hr : "count_agents(...)"
Handler->>Proj : "count_projects(...), count_tasks(...)"
Handler-->>UI : "HealthMetricsResponse"
```

图表来源
- [src/handlers/system/health_metrics.rs:1-135](src/handlers/system/health_metrics.rs#L1-L135)

章节来源
- [src/handlers/system/health_metrics.rs:1-135](src/handlers/system/health_metrics.rs#L1-L135)
- [common/src/api/system.rs:1-33](common/src/api/system.rs#L1-L33)

### 后台进程管理（新增）
- 职责：提供后台进程的列表查询、状态监控和终止操作，支持Agent范围过滤和探活刷新。
- 权限：路由层要求 Admin/SuperAdmin；Agent调用方仅可见自己启动的进程。
- 特性：
  - 双暴露：同时作为HTTP端点和LLM工具（shell_list、shell_status、shell_kill）
  - 探活刷新：列表查询时对Running状态的进程进行存活检查
  - 范围过滤：Agent上下文自动过滤仅显示该Agent启动的进程
  - 日志关联：每个进程关联call_id，便于追踪完整的工具调用链

```mermaid
sequenceDiagram
participant Admin as "管理员/Agent"
participant Handler as "shell_list/status/kill"
participant Domain as "process_manager"
participant Registry as "进程注册中心"
Admin->>Handler : "GET /api/v1/system/processes"
Handler->>Domain : "list_processes(ctx)"
Domain->>Registry : "获取进程列表"
Registry-->>Domain : "ProcessEntry[]"
Domain->>Registry : "refresh(pid) 探活"
Registry-->>Domain : "更新后的状态"
Domain-->>Handler : "ProcessInfo[]"
Handler-->>Admin : "ListProcessesResponse"
```

图表来源
- [src/handlers/system/process/shell_list.rs:19-49](src/handlers/system/process/shell_list.rs#L19-L49)
- [src/handlers/system/process/shell_status.rs:19-38](src/handlers/system/process/shell_status.rs#L19-L38)
- [src/handlers/system/process/shell_kill.rs:18-30](src/handlers/system/process/shell_kill.rs#L18-L30)

章节来源
- [src/handlers/system/process/mod.rs:1-6](src/handlers/system/process/mod.rs#L1-L5)
- [src/handlers/system/process/shell_list.rs:1-144](src/handlers/system/process/shell_list.rs#L1-L143)
- [src/handlers/system/process/shell_status.rs:1-39](src/handlers/system/process/shell_status.rs#L1-L38)
- [src/handlers/system/process/shell_kill.rs:1-31](src/handlers/system/process/shell_kill.rs#L1-L30)
- [common/src/api/system.rs:240-328](common/src/api/system.rs#L240-L328)

## 依赖关系分析
- Handler 仅依赖 common::api DTO 与 crate::pkg::RequestContext，并通过 service::domain::system::domain() 访问领域服务。
- 备份、日志、定时任务、种子数据、AOP 监控与健康指标均通过同一入口 domain() 解耦具体实现。
- 权限控制采用"路由层角色检查 + handler 内部高危操作二次校验"的组合策略。
- **新增** 进程管理处理器依赖进程注册中心和Agent范围过滤机制。

```mermaid
graph LR
H1["backup/*"] --> D["system::domain"]
H2["cron_trigger/*"] --> D
H3["logs/*"] --> D
H4["process/*"] --> D
H5["seed/*"] --> D
H6["aop.rs"] --> D
H7["aop_stats.rs"] --> D
H8["health_metrics.rs"] --> D
D --> DAL["DAL/DAO"]
```

图表来源
- [src/handlers/system/backup/create_backup.rs:1-27](src/handlers/system/backup/create_backup.rs#L1-L25)
- [src/handlers/system/cron_trigger/create_cron_trigger.rs:1-68](src/handlers/system/cron_trigger/create_cron_trigger.rs#L1-L68)
- [src/handlers/system/logs/query_logs.rs:1-29](src/handlers/system/logs/query_logs.rs#L1-L28)
- [src/handlers/system/process/shell_list.rs:23-48](src/handlers/system/process/shell_list.rs#L23-L48)
- [src/handlers/system/seed/mod.rs:273-409](src/handlers/system/seed/mod.rs#L273-L409)
- [src/handlers/system/aop.rs:14-41](src/handlers/system/aop.rs#L14-L41)
- [src/handlers/system/aop_stats.rs:17-30](src/handlers/system/aop_stats.rs#L17-L30)
- [src/handlers/system/health_metrics.rs:33-49](src/handlers/system/health_metrics.rs#L33-L49)

章节来源
- [src/handlers/system/mod.rs:1-14](src/handlers/system/mod.rs#L1-L14)

## 性能考量
- AOP 实时统计：直接读取内存统计，无 DB 查询，适合高频刷新。
- 健康指标：对跨域统计做失败降级为 0，避免单点慢查询拖垮整体响应。
- 种子数据导入：支持进度回调与 DryRun，便于大对象导入时的可观测性与回滚前验证。
- 日志查询：分页默认 page_size 较小，避免大数据量传输。
- **新增** 进程管理：列表查询时逐条探活可能带来额外开销，但确保状态准确性；Agent范围过滤减少不必要的数据传输。

[本节为通用指导，不直接分析具体文件]

## 故障排查指南
- 权限不足：确认路由层已配置 require_role_middleware(UserRole::Admin)，高危操作需满足 SuperAdmin 二次校验。
- 备份恢复失败：检查备份是否存在、恢复脚本是否被正确执行；关注文本响应是否为 text/plain。
- 定时任务未触发：确认 trigger_type 与 next_run_at 计算是否正确；Cron 表达式类型当前不支持。
- 种子导入异常：优先使用 DryRun 查看 diff；检查敏感字段是否补齐；注意 SkipExisting 策略会跳过已有记录。
- AOP 队列堆积：通过 all_queue_stats 与 list_events 定位消费者与事件状态，结合下游消费能力扩容或优化。
- **新增** 进程管理问题：
  - 进程列表为空：检查Agent上下文是否正确设置，确认进程是否已注册到注册中心
  - 进程状态不准确：确认探活刷新逻辑是否正常执行
  - 权限问题：Agent只能看到自己启动的进程，确认agent_id是否正确设置

章节来源
- [src/handlers/system/backup/mod.rs:19-32](src/handlers/system/backup/mod.rs#L19-L32)
- [src/handlers/system/backup/restore_backup.rs:18-35](src/handlers/system/backup/restore_backup.rs#L18-L35)
- [src/handlers/system/cron_trigger/create_cron_trigger.rs:19-37](src/handlers/system/cron_trigger/create_cron_trigger.rs#L19-L37)
- [src/handlers/system/seed/mod.rs:420-480](src/handlers/system/seed/mod.rs#L420-L480)
- [src/handlers/system/aop.rs:73-117](src/handlers/system/aop.rs#L73-L117)
- [src/handlers/system/process/shell_list.rs:110-143](src/handlers/system/process/shell_list.rs#L110-L143)

## 结论
System 模块以清晰的 Handler→Domain→DAL→DAO 分层实现了备份恢复、日志查询、定时任务、种子数据管理、AOP 监控与实时统计、健康指标聚合以及后台进程管理等系统级能力。通过路由层角色校验与 handler 内部二次校验保障安全，通过内存统计与降级策略保障性能，通过 DryRun 与进度回调提升可维护性。新增的进程管理功能为系统运维提供了更强大的工具支持。建议在生产环境结合监控告警与审计日志，形成闭环的系统运维体系。

[本节为总结性内容，不直接分析具体文件]

## 附录：API示例与最佳实践

- 备份恢复
  - 创建备份：POST /api/v1/system/backups（SuperAdmin）
  - 列出备份：GET /api/v1/system/backups（Admin/SuperAdmin）
  - 恢复脚本：GET /api/v1/system/backups/{version}/restore（SuperAdmin，text/plain）
- 日志查询
  - 查询日志：GET /api/v1/system/logs?keyword=&log_id=&level=&start_time=&end_time=&page=&page_size=
- 定时任务
  - 创建触发器：POST /api/v1/system/cron-triggers（Once/Interval；Cron 表达式暂不支持）
- 种子数据
  - 导出快照：调用 assemble_snapshot_from_db[_with_progress]
  - 导入快照：调用 apply_snapshot_to_db[_with_progress]，支持 DryRun 与敏感字段注入
- AOP 监控
  - 队列统计：GET /api/v1/system/aop/stats
  - 消费者统计：GET /api/v1/system/aop/{consumer}/stats
  - 事件列表：GET /api/v1/system/aop/{consumer}/events?order_key=&status=&limit=&offset=
  - 事件详情：GET /api/v1/system/aop/{consumer}/events/{event_id}
- 实时统计
  - 概览：GET /api/v1/system/aop/stats/overview
  - 时序：GET /api/v1/system/aop/stats/time-series?event_kind=&consumer_name=&status=
  - 分布：GET /api/v1/system/aop/stats/distribution?group_by=&status=
- 健康指标
  - 聚合指标：GET /api/v1/system/health/metrics
- **新增** 进程管理
  - 进程列表：GET /api/v1/system/processes（Admin/SuperAdmin，Agent仅见自己的进程）
  - 进程状态：GET /api/v1/system/processes/{pid}?tail_lines=（支持日志尾部查询）
  - 终止进程：POST /api/v1/system/processes/{pid}/kill（SIGKILL信号）

安全与运维建议
- 所有系统管理端点均需通过路由层角色中间件保护；高危操作在 handler 内二次校验 SuperAdmin。
- 备份恢复脚本以纯文本返回，应在受控环境中执行，并配合审计日志。
- 种子导入优先使用 DryRun 验证差异，再执行实际写入；必要时分阶段导入（用户/Provider/Agent/Skill）。
- 监控告警：基于 AOP 实时统计与健康指标建立阈值告警（如队列积压、任务堆积、Agent/项目数量异常）。
- 性能优化：合理设置日志分页大小；对跨域统计做降级；避免在大事务中执行耗时 IO。
- **新增** 进程管理最佳实践：
  - 定期清理已退出的进程记录，避免注册中心膨胀
  - 监控长时间运行的进程，及时干预异常进程
  - 利用call_id关联完整的工具调用链，便于问题追踪
  - Agent调用时注意进程生命周期管理，避免僵尸进程

章节来源
- [src/handlers/system/backup/mod.rs:19-32](src/handlers/system/backup/mod.rs#L19-L32)
- [src/handlers/system/backup/create_backup.rs:16-25](src/handlers/system/backup/create_backup.rs#L16-L25)
- [src/handlers/system/backup/list_backups.rs:13-20](src/handlers/system/backup/list_backups.rs#L13-L20)
- [src/handlers/system/backup/restore_backup.rs:18-35](src/handlers/system/backup/restore_backup.rs#L18-L35)
- [src/handlers/system/logs/query_logs.rs:13-27](src/handlers/system/logs/query_logs.rs#L13-L27)
- [src/handlers/system/cron_trigger/create_cron_trigger.rs:14-66](src/handlers/system/cron_trigger/create_cron_trigger.rs#L14-L66)
- [src/handlers/system/seed/mod.rs:273-409](src/handlers/system/seed/mod.rs#L273-L409)
- [src/handlers/system/seed/mod.rs:420-671](src/handlers/system/seed/mod.rs#L420-L671)
- [src/handlers/system/aop.rs:14-145](src/handlers/system/aop.rs#L14-L144)
- [src/handlers/system/aop_stats.rs:17-71](src/handlers/system/aop_stats.rs#L17-L71)
- [src/handlers/system/health_metrics.rs:33-133](src/handlers/system/health_metrics.rs#L33-L133)
- [src/handlers/system/process/shell_list.rs:19-49](src/handlers/system/process/shell_list.rs#L19-L49)
- [src/handlers/system/process/shell_status.rs:19-38](src/handlers/system/process/shell_status.rs#L19-L38)
- [src/handlers/system/process/shell_kill.rs:18-30](src/handlers/system/process/shell_kill.rs#L18-L30)
- [src/router.rs:739-751](src/router.rs#L739-L751)
- [common/src/api/system.rs:240-328](common/src/api/system.rs#L240-L328)
