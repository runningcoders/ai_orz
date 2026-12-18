---
kind: wiki_knowledge_card
name: 思考运行时前端观测：runtime-status cancel-thinking runtime-list 接口与 runtime_panel 组件
category: 前端HTTP观测链路
scope:
  - "src/handlers/hr/agent/runtime_*.rs"
  - "src/handlers/hr/agent/cancel_thinking.rs"
  - "common/src/api/runtime.rs"
  - "frontend/src/components/runtime_panel.rs"
  - "frontend/src/utils/agent_runtime.rs"
  - "frontend/src/components/runtime_badge.rs"
  - "src/pkg/agent_runtime_state.rs"
  - "src/handlers/hr/agent/get_agent.rs"
source_files:
  - src/handlers/hr/agent/runtime_status.rs
  - src/handlers/hr/agent/runtime_list.rs
  - src/handlers/hr/agent/runtime_dto.rs（新建：LaneSnapshot → RuntimeStatusResponse/LaneRuntimeInfo 单一转换点）
  - src/handlers/hr/agent/cancel_thinking.rs
  - common/src/api/runtime.rs（RuntimeStatusResponse + lanes: Vec<LaneRuntimeInfo>；LaneRuntimeInfo 含 lane/primary/state/current_message_id/task_id/project_id/state_started_at/context_length/context_length_threshold/think_runtime）
  - frontend/src/utils/agent_runtime.rs（前端运行时展示 SSOT：状态码/文案/徽章/颜色/场景/通路/主路旁路判定）
  - frontend/src/components/runtime_badge.rs（状态徽章展示组件：runtime_badge_i32 / runtime_badge_str）
  - frontend/src/components/runtime_panel.rs（注意力视角：主路卡片 + 旁路 LaneRow 只读列表）
  - frontend/src/pages/workspace/dock.rs（状态条追加「旁路 xxx · 状态」提示）
  - frontend/src/components/workspace_graph.rs（统一复用 agent_runtime 口径）
  - src/pkg/agent_runtime_state.rs（焦点 + 双通路槽；runtime_status_view）
  - src/handlers/hr/agent/get_agent.rs
  - docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md
  - docs/modules/11-前端应用/C-知识/思考运行时面板观测接口.md
  - docs/modules/05-任务与项目/C-知识/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视.md
---

# 思考运行时前端观测接口与面板

## §1 整体方案

观测面 = 3 个 HTTP Handler + 1 组前端组件 + 1 个共用 DTO 转换点：

- **GET /agents/{id}/runtime-status**：查询单 Agent 运行态。返回 `RuntimeStatusResponse`：
  - 顶层字段（`state / current_message_id / task_id / project_id / state_started_at / think_runtime`）是**焦点通路（主路）**的平铺快照，`mode` 字段语义 = 焦点 `"standard" | "reflex"`（兼容旧前端）；
  - **`lanes: Vec<LaneRuntimeInfo>`** 带出全部通路（固定顺序 standard、reflex）的完整运行态，每条含 `lane / primary / state / current_message_id / task_id / project_id / state_started_at / context_length / context_length_threshold / think_runtime`，`primary = (lane == focus)`。
- **GET /agents/runtime-list**：列出运行中 Agent；过滤按**聚合口径**（state：任一通路 Busy 即 busy；task/project：任一通路命中即匹配），每项顶层仍为焦点通路快照并携带 `lanes`（旁路在跑看 `lanes`）。
- 注：Agent 卡片/列表/详情 DTO 的 `runtime_state` 与上下文取自**活跃通路**（聚合态：任一通路 Busy 即忙碌，主路空闲取旁路），`RuntimePanel` 才按主路 + 旁路拆分展示。
- **POST /agents/{id}/cancel-thinking**：取消 **焦点通路** 的思考（`CancelThinkingResponse { success, message }`）。
- **frontend/src/components/runtime_panel.rs**：`RuntimePanel`，以**注意力视角**展示：
  - **主路卡片**（焦点通路）：通路名 + 状态徽标 + 消息/任务/项目三格上下文 + `ThinkRuntimeCard`（场景/轮次/输入输出 token/工具调用/trace）+ 上下文水位进度条（有阈值才展示占比）；取消思考按钮只作用于主路。
  - **旁路区**：列出 `!primary` 且活跃（`state != "idle"` 或带 think_runtime/上下文）的通路，`LaneRow` 只读展示「通路名 + 状态 + 场景轮次 + token + 任务/项目/消息」，不抢主位、无取消入口。
  - 轮询：任一条通路 busy 或含 `think_runtime` 时 3s，否则 30s 降频。
  - 兜底：若服务端未下发 `lanes`（旧版后端），前端用顶层字段合成一条 `primary=true` 的主路，渲染不为空。
- **dock 状态条**（`frontend/src/pages/workspace/dock.rs`）：主路摘要后追加「· 旁路 {lane} · {state}」提示，让用户不打开面板也能感知并行通路。
- **前端展示口径统一**：`frontend/src/utils/agent_runtime.rs` 是全部 Agent 状态展示的唯一事实源（状态码 ↔ 键、文案、徽章/文字/圆点/节点色、场景、通路、主路旁路判定、轮询判定、置底状态气泡文案）；`frontend/src/components/runtime_badge.rs` 提供 `runtime_badge_i32` / `runtime_badge_str` 渲染徽章。RuntimePanel、dock、HUD Agent 列表与顶部状态条、project_agents_tab、agent_summary（头像气泡/侧栏/详情共用）、workspace_graph 节点色、reflex_launch_modal、思考轨迹场景标签全部复用，禁止再各自 match。统一文案：状态「空闲 / 思考中 / 休息中」；场景 `compact=压缩`、`intent-analyze=意图分析`、`reflex=专注`；通路 `reflex=专注通路`。

**DTO 链路**：Handler → `RuntimeDomain.get_runtime_status` / `list_runtime_agents` → `AgentRuntimeStateManager.runtime_status_view(agent_id)`（返回 `RuntimeStatusView { focus, lanes: [LaneSnapshot] }`）→ `handlers/hr/agent/runtime_dto.rs::status_response` 统一转成 `RuntimeStatusResponse`。两个 Handler 共用同一转换点，避免口径漂移。

**与旧文档的差异（2026-12 增量，以此为准）**：`ThinkRuntimeSnapshot` 已不在 `AgentRuntimeInfo` 顶层单槽，而是每条通路槽各自持有 `think_runtime: Option<Arc<AgentThinkRuntime>>`；`runtime-status` 增加 `lanes`；前端不再是"一个状态 + 一个思考快照"，而是「主路卡片 + 旁路列表」；轮询为 3s/30s（不是 500ms/2s）。

## §2 关键文件路径表格（读代码直接跳）

| 文件 | 角色 | 关键结构/入口 |
|------|------|-------------|
| [src/handlers/hr/agent/runtime_status.rs](src/handlers/hr/agent/runtime_status.rs) | GET /agents/{id}/runtime-status | 鉴权 → `runtime.get_runtime_status(agent_id)` → `runtime_dto::status_response` |
| [src/handlers/hr/agent/runtime_list.rs](src/handlers/hr/agent/runtime_list.rs) | GET /agents/runtime-list | `list_runtime_agents`（聚合口径过滤：任一通路 busy / task / project 命中）+ 每项 `runtime_dto::status_response`（顶层焦点握手） |
| [src/handlers/hr/agent/runtime_dto.rs](src/handlers/hr/agent/runtime_dto.rs) | DTO 转换单一事实点 | `state_str` / `think_info` / `lane_info(&LaneSnapshot, focus)` / `status_response(agent_id, &RuntimeStatusView)` |
| [src/handlers/hr/agent/cancel_thinking.rs](src/handlers/hr/agent/cancel_thinking.rs) | POST /agents/{id}/cancel-thinking | `cancel_thinking(agent_id)` = 焦点通路；结构化 `CancelThinkingResponse` |
| [common/src/api/runtime.rs](common/src/api/runtime.rs) | DTO 单一事实源 | `RuntimeStatusResponse`（顶层=焦点快照 + `lanes`）；`LaneRuntimeInfo`；`ThinkRuntimeInfo` |
| [frontend/src/utils/agent_runtime.rs](frontend/src/utils/agent_runtime.rs) | 前端展示口径 SSOT | `runtime_state_key/code/label/badge/color`、`scene_label`、`lane_label/title`、`focus_lane_of`、`side_lanes_of`、`lane_is_active`、`any_lane_busy`、`agent_status_line` |
| [frontend/src/components/runtime_badge.rs](frontend/src/components/runtime_badge.rs) | 状态徽章展示组件 | `runtime_badge_i32`（列表 DTO）/ `runtime_badge_str`（runtime-status） |
| [frontend/src/components/runtime_panel.rs](frontend/src/components/runtime_panel.rs) | 注意力视角面板 | `RuntimePanel` 主路卡片 + 旁路 / `LaneRow` / `ThinkRuntimeCard`（helper 统一取自 utils::agent_runtime） |
| [frontend/src/pages/workspace/dock.rs](frontend/src/pages/workspace/dock.rs) | 工作台 dock 状态条 | 主路摘要 + 旁路 `· 旁路 {lane} · {state}` 提示；置底气泡复用 `agent_status_line` |
| [src/pkg/agent_runtime_state.rs](src/pkg/agent_runtime_state.rs) | 状态来源 | `RuntimeStatusView { focus, lanes }`；`focus_snapshot` / `lane_snapshot`；`runtime_status_view` |
| [src/handlers/hr/agent/get_agent.rs](src/handlers/hr/agent/get_agent.rs) | Agent 详情 | 从 `info.focus_snapshot()` 读 state/current_message/task/project/context_length 等 |
| [docs/modules/05-任务与项目/C-知识/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视.md](docs/modules/05-任务与项目/C-知识/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视.md) | 状态机与通路模型 SSOT 卡 |
| [docs/modules/11-前端应用/C-知识/思考运行时面板观测接口.md](docs/modules/11-前端应用/C-知识/思考运行时面板观测接口.md) | 前端观测长文 | 见下 |
| 【平行卡】Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报 | think_runtime 生命周期 | 同目录 C-知识 |

## §3 架构约定

1. **Handler 只做鉴权+参数校验**：不直接访问 `AgentRuntimeStateManager`；通过 `RuntimeDomain` 取 `RuntimeStatusView`，再由 `runtime_dto` 转 DTO（分层单向，pkg 不依赖 handler）。
2. **DTO 单一事实源在 `common/src/api/runtime.rs`**：前后端共用；`LaneRuntimeInfo` 字段与 `LaneSnapshot` 一一对应；前端不做手工字段重命名映射（只用中文 label 展示 `lane`/`state`/`scene`）。
3. **顶层字段 = 焦点通路快照**：为兼容旧前端保留；新前端应优先读 `lanes`（主路 = `primary=true`），顶层字段只作兜底。
4. **展示读焦点、操作按通路**：面板默认只对主路提供操作（取消思考 = 后端焦点语义）；旁路只读。需要操作旁路时必须显式切换到该通路，不提供隐式"取消所有通路"按钮。
5. **轮询退避**：任一通路 busy 或带 think_runtime → 3s；否则 30s。轮询间隔常量 `POLL_INTERVAL_BUSY_MS` / `POLL_INTERVAL_IDLE_MS`。
6. **取消请求期间按钮 disable + loading**（`cancelling` signal），避免重复提交。
7. **前后端字段命名一致**：`state` 字符串 `"idle" / "busy" / "resting"`；`lane` 字符串 `"standard" / "reflex"`；`mode` 字符串 `"standard" / "reflex"`（= focus）。

## §4 约束清单（最高权重，硬红线）

1. ❌ **禁止 runtime-status/runtime-list 返回敏感信息**：只暴露统计值、场景、trace_id、任务/项目/消息 ID；禁止暴露完整 prompt / 历史消息内容。
2. ❌ **禁止前端在 `lanes` 存在时仍按顶层字段猜旁路**：旁路列表必须来自 `lanes` 中 `!primary` 的条目；顶层字段仅当 `lanes` 为空时用于合成主路兜底。
3. ❌ **禁止把 `mode` 当"互斥模式开关"展示**：`mode` 只是焦点；界面文案用「主路/注意力」，不写"已切换到反射模式（常规已暂停）"这类误导语。
4. ❌ **禁止在旁路行提供取消/切换入口**：旁路只读；取消按钮只出现在主路卡片（`focus_busy` 时）。
5. ✅ **`primary` 标记以后端 focus 为准**：前端 `focus_lane_of` 优先取 `primary=true`；退出反射后本地回显同步更新 `lanes[].primary = lane == new_focus`，不等 30s 轮询。
6. ✅ **任一通路有活动就必须保持高频轮询**：`any_busy` 判定需遍历 `lanes`（`state == "busy"` 或 `think_runtime.is_some()`），不能只看顶层 `state`（否则主路空闲时旁路刷新滞后）。
7. ✅ **DTO 变更必须同步前后端**：`common/src/api/runtime.rs` 新增字段带 `#[serde(default)]` 保持向后兼容；handler 与 frontend 通过 `common` 类型编译期对齐。
8. ✅ **测试覆盖**：runtime_dto 的单测/接口测覆盖「主路 standard + 旁路 reflex 同时 busy」「反射槽 idle 但保留锁定 task/project」两类快照；前端至少验证无 `lanes` 时的兜底渲染。
