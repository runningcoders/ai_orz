---
kind: wiki_knowledge_card
name: AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视
category: pkg agent_runtime_state（纯内存状态全局单例）
scope:
  - "src/pkg/agent_runtime_state.rs"
  - "src/service/domain/runtime/busy_guard.rs"
  - "src/handlers/hr/agent/runtime_status.rs"
  - "src/handlers/hr/agent/runtime_list.rs"
  - "src/handlers/hr/agent/runtime_dto.rs"
  - "src/service/domain/runtime/awakening.rs"
  - "src/service/domain/runtime/think_round/nodes.rs"
  - "src/consumer/message.rs"
  - "common/src/api/runtime.rs"
  - "frontend/src/components/runtime_panel.rs"
source_files:
  - src/pkg/agent_runtime_state.rs（AgentRuntimeInfo = focus 注意力焦点 + 常规通路平铺槽 + ReflexRuntime 反射槽 + cerebellum 共享事实；open 入口 *_in(agent_id, lane, ...)）
  - src/pkg/agent_runtime_state.rs（try_set_busy_in：道内单飞/道间并行；try_set_resting：两路都 Idle 才可全局静默）
  - src/pkg/agent_runtime_state.rs（enter_reflex/exit_reflex：只切 focus 与反射槽锁定 task/project，不碰常规槽、不抢占不取消）
  - src/pkg/agent_runtime_state.rs（cancel_thinking = 焦点通路，cancel_thinking_in(agent, lane) 精确取消）
  - src/pkg/agent_runtime_state.rs（runtime_status_view → RuntimeStatusView{focus, lanes[Standard, Reflex]}；find_busy_agent_by_message → Option<(agent_id, lane)>）
  - src/pkg/agent_runtime_state.rs（aggregate_state：任一通路 Busy 即 Busy；active_snapshot：取忙碌通路、否则回退主路；exit_reflex / set_idle_in(Reflex) 延迟解锁；空串归一化）
  - src/pkg/reflex/routing.rs（routes_to_reflex 单一判据：出队门禁 / handle_agent_message / reflex_shortcut_eligible 共用）
  - src/handlers/finance/message/mod.rs（auto_reply_to_id：trigger_message_id 优先 + 跳过反射哨兵）
  - src/service/domain/runtime/legacy_settle/runner.rs（run_legacy_settle 用 try_set_resting 原子抢占，already_resting 放行）
  - src/service/domain/runtime/busy_guard.rs（BusyGuard::new(agent)=Standard；for_lane(agent, lane) 的 Drop 只清本 lane 的 think_runtime 并只把本 lane 置 Idle）
  - src/service/domain/runtime/lifecycle/reflex.rs（反射 run：try_set_busy_in(Reflex) + BusyGuard::for_lane(Reflex) + init_think_runtime_in(Reflex)）
  - src/service/domain/runtime/awakening.rs（init_think_runtime → init_think_runtime_in(Standard)；上下文阈值与 think_runtime 按 lane 写入）
  - src/service/domain/runtime/think_round/nodes.rs（lane_of_scene(ThinkingScene)：Reflex→Reflex、其余→Standard；record_context_length_in / context_threshold_for 按 accessor 场景定 lane）
  - src/consumer/message.rs（can_dequeue_for 路由：Resting 全局拒；focus=Reflex 且 binding.accepts → 反射通路；否则按常规通路 !is_unavailable 门禁）
  - src/service/domain/message/recall.rs（find_busy_agent_by_message → cancel_thinking_in(agent, lane)）
  - src/handlers/hr/agent/runtime_dto.rs（status_response：顶层=焦点通路快照 + lanes；LaneRuntimeInfo.primary = lane == focus）
  - common/src/api/runtime.rs（RuntimeStatusResponse{ ...焦点快照字段, lanes: Vec<LaneRuntimeInfo> } + LaneRuntimeInfo）
  - frontend/src/components/runtime_panel.rs（注意力视角：主路卡片 + 旁路 LaneRow 只读列表 + 主路取消）
  - src/handlers/hr/agent/runtime_status.rs
  - src/handlers/hr/agent/runtime_list.rs
  - docs/modules/02-Agent运行时/A-设计/runtime_design.md
  - docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md
  - docs/modules/02-Agent运行时/B-落地方案/运行时问题修复.md（核心修复项：BusyGuard RAII 防状态泄漏 + try_set_busy CAS 修复 TOCTOU）
  - docs/modules/02-Agent运行时/B-落地方案/唤醒上下文与睡眠约束.md（ThinkingOptions task_id/project_id 注入 = 业务上下文的源头）
  - docs/modules/11-前端应用/C-知识/思考运行时面板观测接口.md
  - docs/modules/00-总览与架构/C-知识/Runtime 领域编排.md
  - docs/modules/12-基础设施与部署/C-知识/消息消费者.md
  - docs/modules/05-任务与项目/C-知识/Agent 状态管理.md
  - docs/modules/01-组织与权限/C-知识/Agent 管理 API.md
  - docs/modules/02-Agent运行时/C-知识/Agent 生命周期管理.md
  - 【平行卡1】Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报 docs/wiki/knowledge/zh/Agent%20思考运行时%20AgentThinkRuntime：挂载清理取消与每轮快照上报/Agent%20思考运行时%20AgentThinkRuntime：挂载清理取消与每轮快照上报.md
  - 【平行卡2】思考运行时前端观测：runtime-status cancel-thinking runtime-list 接口与 runtime_panel 组件 docs/wiki/knowledge/zh/思考运行时前端观测：runtime-status%20cancel-thinking%20runtime-list%20接口与%20runtime_panel%20组件/思考运行时前端观测：runtime-status%20cancel-thinking%20runtime-list%20接口与%20runtime_panel%20组件.md
  - 【平行卡3】思考退出原因 exit_reason 统计与 ThinkRoundEvent AOP 事件链路 docs/wiki/knowledge/zh/思考退出原因%20exit_reason%20统计与%20ThinkRoundEvent%20AOP%20事件链路/思考退出原因%20exit_reason%20统计与%20ThinkRoundEvent%20AOP%20事件链路.md
---

# AgentRuntimeInfo 状态机 + BusyGuard RAII + 业务上下文透视

> **⚠️ 部分内容已随图引擎下线作废（2026-12-29）**：本文涉及 `pkg/think_path` / `think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph` 的描述属旧编排层，已于 commit `03f57681` 整批删除。现行实现见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](<docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md>)（相对路径按当前文件层级调整）。原文保留作历史留档。


## §1 整体方案

Agent 运行时状态 = **纯内存全局单例**（`AgentRuntimeStateManager::global()`，DashMap 存 agent_id → AgentRuntimeInfo），不持久化。服务重启后状态自动重置（所有 Agent 相当于"休息完毕 → Idle"）。核心目的：
1. **前端观测**：运行中面板按「状态 / 任务 / 项目」三种视角过滤正在工作的 Agent，并以「主路（注意力焦点）+ 旁路」展示各通路的实时状态。
2. **避免并发唤醒（TOCTOU）**：多实例 consumer 从同一个 Agent 的消息队列取消息时，必须保证只有一条通路的一个 run 能进入 Busy 并唤醒。
3. **状态泄漏零容忍**：无论 awaken 返回/抛错/panic，Busy 状态必须最终退回 Idle。RAII 守卫是关键。
4. **多通路并存**：不同信息交换方式（通路 lane）各自拥有独立运行态槽，道内串行、道间并行，互不干扰。

**通路（lane）模型（2026-12 增量：焦点 + 双槽）**：
- **通路 = 一种信息交换方式**，当前两条：`Standard`（常规通路：消息/任务对话）与 `Reflex`（反射通路：沉浸式专注/实时交互；语音当前仍寄生于反射）。
- **`focus: AgentRuntimeMode` = 注意力焦点（主路）**：只决定「展示以谁为准」与「默认路由兜底」，**不用于抢占 / 取消 / 读写字段的判定**。
- **槽位**：常规通路用 `AgentRuntimeInfo` 顶层平铺字段（`state / current_message_id / state_started_at / task_id / project_id / think_runtime / context_length / context_length_threshold`）；反射通路用独立结构 `ReflexRuntime`（同构字段）；共享层只放与通路无关的事实——`focus` 与 `cerebellum_*`（小脑端点健康）。
- **读写纪律**：写 / 取消 / 门禁一律按通路（owner）寻址——写入口带 lane 后缀 `*_in(agent_id, lane, ...)`，旧的无 lane 方法只服务常规通路；**只有展示层读 `focus`**（`focus_snapshot()` / `runtime_status_view()`）。

**三态 FSM 是「单条通路」的状态机（Idle / Busy / Resting）**：
- **Idle → Busy**：`try_set_busy_in(agent_id, lane, ...)` 道内单飞抢占成功 → 触发该通路 run；参数 task_id/project_id 对常规通路"跟消息走"（写入传入值），对反射通路"进入时锁定优先，缺失才用传入兜底"；`Some("")` / 纯空白一律归一化为 `None`（`non_empty_owned` / `merge_locked_context`），避免无绑定复盘写出幽灵上下文。
- **Busy → Idle**：`BusyGuard::for_lane(agent_id, lane)` drop → 只清本通路的 think_runtime 并只把本通路置 Idle。
- **反射 run 抢占等待（lifecycle/reflex.rs::prepare）**：反射通路已有在飞 run 或全局 Resting（沉淀）时循环等待（200ms 间隔、600s 上限），超时返回 `Conflict` 中止本次思考；**绝不无 guard 继续跑**（否则并发覆盖同一槽的 think_runtime / 留下 Resting 窗口的残影）。抢占成功后立即挂 `BusyGuard::for_lane(Reflex)`，`finish` 显式释放 guard 与 think_runtime（成功/失败/prepare 半途返回都经 TurnRunner 收尾，panic 由字段 Drop 兜底）。
- **Resting = 全局静默**：`Resting` 承载在常规通路状态位上，表示整个 Agent 在睡眠沉淀；`try_set_resting` 要求**两路都空闲**才允许（已有一个通路 Busy/Resting 即返回 false），`set_resting` 为旧兼容入口。沉淀期间两路都不开新 run（`try_set_busy_in` 在入口先判 `entry.state == Resting`）。
- **道内串行、道间并行**：`try_set_busy_in(Reflex)` 只受全局 Resting 与反射槽自身不可用阻挡，**不受常规槽 Busy 阻挡**；反之亦然。常规 run 与反射 run 可同时在跑。
- **Resting 保留业务上下文**：`set_resting` / `try_set_resting` 清 `current_message_id`，保留 `task_id / project_id`（沉淀仍在同一业务上下文）；`set_idle_in` 对常规通路清空 task/project，对反射通路保留进入时锁定的 task/project（**延迟解锁**：若收尾时焦点已切回常规——即退出反射后仍在收尾的 run——此时顺手清空，不留空转旁路）。

**注意力焦点切换（`enter_reflex` / `exit_reflex`）**：
- `enter_reflex(agent_id, task, project)`：只把 `focus` 切到 `Reflex` 并写反射槽的锁定 `task_id/project_id`（空串归一化为 None）；**不触碰常规槽任何字段、不触碰任何通路的 state/think_runtime、不做抢占**。已经是 Reflex 时返回 false 且不覆盖已锁定上下文。
- `exit_reflex(agent_id)`：只把 `focus` 切回 `Standard`；反射通路空闲时立即清空锁定的 task/project，**若仍有在飞反射 run（退出复盘/收尾）则延迟解锁**（保留锁定直到该 run 收尾 `set_idle_in(Reflex)` 时再清）；**不取消仍在收尾的反射 run**（复盘/大脑收尾照常做完）。
- `get_focus` / `get_mode`（兼容旧名）读 `focus`；`list_reflex_agents` 按 `focus == Reflex` 过滤。

**聚合口径 vs 焦点口径（2026-12 审核修订）**：
- **焦点口径**（`focus_snapshot()`）：只用于「主路」展示（`RuntimePanel` 主路卡片、dock 当前聚焦条）与 `RuntimeStatusResponse` 顶层字段（`mode` = focus，`lanes` 带全量）；`runtime-status` / `runtime-list` 每项顶层仍按主路。
- **聚合口径**（`aggregate_state()` / `active_snapshot()`）：**任一通路 Busy 即 Busy**；否则任一路 Resting 即 Resting；两路都 Idle 才是 Idle。`active_snapshot()` 取正在忙碌的通路（优先主路，主路空闲则取旁路），都不忙回退主路，保证状态与 `current_message_id / task_id / project_id / context_length` 取自同一条通路。
- 使用聚合口径的入口：`get_agent` / `update_agent_status` 等详情 DTO、`list_agents` / `query_agents` / `search_agents` 的 `runtime_state`、`dal/agent/impl` 的 `runtime_state` 过滤、`workspace_metrics` 三色计数、`scene_projection` 的 `PresenceFacts`、`list_runtime_agents` 的 `state/task_id/project_id` 过滤（task/project 任一通路命中即可）。单卡片 / HUD 计数 / 场景投影因此不会在「主路空闲、旁路在干活」时把它算成空闲。

**路由（按焦点 + 上下文绑定分发，不看单槽忙闲）**：
- 判据单一实现：`pkg/reflex/routing.rs::routes_to_reflex(states, agent_id, project, task, binding)`；三个调用点（`MessageConsumer::can_dequeue_for`、`MessageConsumer::handle_agent_message`、`dal::message::reflex_shortcut_eligible`）共用，避免口径漂移（快捷路径额外要求 `binding.is_some()`）。
- 判据 = 非全局静默（常规槽 ≠ Resting）且 `focus == Reflex` 且存在 `binding` 且 `binding.accepts(project, task)` — 消息必须**显式携带并两侧匹配**专注绑定上下文；未声明上下文或别的上下文都留在常规通路（两条通路各管各的，专注不做兜底）。

| 消息 | 判据 | 落点 |
|------|------|------|
| 任意 | 常规槽 `state == Resting`（全局静默） | 拒绝出队（安静等待，不 nack 不退避） |
| 来自反射通路/AOP 队列 | 命中 `routes_to_reflex` | 放行到反射通路（share 反射单飞，不再按 Busy 拦） |
| 其余消息 | 常规通路门禁 `!states.is_unavailable(agent_id)`（即常规槽非 Busy/Resting） | 走常规通路；`handle_agent_message` 常规链路 `try_set_busy` 常规槽 |

**回复锚点归属（`handlers/finance/message/mod.rs::auto_reply_to_id`）**：
- 按 **run owner** 判定，不看 `focus`：① 显式 `reply_to_id` 优先；② 其次 `ctx.trigger_message_id()`（标准 run 由 `rebuild_context` 注入；反射 guidance worker 在 `pkg/reflex/host.rs::enqueue_guidance_impl` 按 `item.message_id` 写入本次 run 的 ctx；内部指令不写）；③ 兜底才扫通路槽，跳过 `reflex-review` / `reflex-guidance` 哨兵（`pkg::reflex::is_reflex_busy_sentinel`），焦点通路优先。
- 双路并行时常规 run（消息 A）与反射 run（消息 B）各拿自己的 `trigger_message_id`，不会把回复挂到别人的消息线程上。
- **门闩改认 run 执行者（2026-12-25）**：判据从 `caller_role() == Agent` 改为 **`ctx.agent_id()`（非空且非 system 哨兵 `is_system_sender`）**，状态槽 key 也用 `agent_id`（不再是 `caller_id_or_system()`）。⇒ 用户消息唤醒态（`caller_type=User/System`）调 `send_message` / `send_message_to_agent` 不传 `reply_to_id` 时也自动挂 `ctx.trigger_message_id()` 锚点（有话题进话题、没有话题走引用回复，`root_id` / `thread_id` / `chat_id` 沿原继承链）。双路不串线：`trigger 有值 → reply_anchor(trigger)`；无 trigger 且 `caller_role()==Agent` 仍扫 lane；其余不扫（`auto_reply_non_agent_caller_without_trigger_never_scans_lanes`）。

**取消 / 撤回 / 反查按通路**：
- `cancel_thinking(agent_id)` = 取消**焦点通路**（前端"当前看到的那条"）；`cancel_thinking_in(agent_id, lane)` 精确取消指定通路。
- `find_busy_agent_by_message(message_id)` 扫描两槽返回 `(agent_id, lane)`；撤回入口用它定位在飞消息，再 `cancel_thinking_in(agent, lane)`。
- `remove(agent_id)` 取消两槽的 think_runtime 后移除条目。
- `is_unavailable` 是常规槽旧门禁语义；`is_any_lane_unavailable` 两路任一不可用（沉淀跳过判定等"Agent 是否真的空闲"场景用）。

**上下文/思考上报按 run 归属通路**：
- `lane_of_scene(ThinkingScene)`：`ThinkingScene::Reflex` → 反射通路，其余（awaken/compact/settle/...）→ 常规通路。
- `init_think_runtime_in(agent, trace_id, lane)` 写对应槽 `think_runtime` 并记录阈值；think_round 每轮 `record_context_length_in(agent, lane, usage)`、`context_threshold_for(agent, scene)` 读对应通路快照。

**共享事实（不属于任何通路）**：
- `cerebellum_consecutive_failures` / `cerebellum_skipped_since_probe`：小脑端点健康熔断计数，不随状态转换清空。

**信息字段速查（常规槽平铺 / 反射槽 `reflex` 同构）**：
| 字段 | 语义 | 何时清空 |
|------|-----|--------|
| state: AgentRuntimeState | Idle/Busy/Resting（反射槽只 Idle/Busy） | （转换时改）|
| current_message_id: Option\<String\> | 当前处理哪条消息 | 常规 set_idle；反射 set_idle_in；set_resting 清空 |
| state_started_at: i64 | 进入当前状态毫秒时间戳 | 每次状态写入重设 |
| **task_id: Option\<String\>** | 业务上下文：常规跟消息走；反射进入时锁定（空串归一化为 None） | 常规 set_idle_in 清空、set_resting 保留；反射聚焦期 set_idle_in 保留、exit_reflex 空闲时立即清 / 在飞时收尾清 |
| **project_id: Option\<String\>** | 同 task_id | 同上 |
| think_runtime: Option\<Arc\<AgentThinkRuntime\>\> | 该通路当前思考运行时 | 对应通路 clear_think_runtime_in / BusyGuard drop；set_idle_in |
| context_length / context_length_threshold | 该通路最近 LLM 输入 token 与压缩阈值 | 随槽存在，写入覆盖；set_idle_in 是否清参照实现 |

**TOCTOU 修复（try_set_busy_in 原子性）**：旧代码 consumer 先 `is_unavailable` 再 `set_busy`，中间空窗会被其他 worker 插入导致并发唤醒。现在 `try_set_busy_in` 在同一个 DashMap entry 可变借用内完成「全局 Resting 判定 + 本通路空闲判定 + 置 Busy + 写上下文」，成功返回 true，失败返回 false，consumer 跳过该消息。

**BusyGuard RAII Drop 语义**：
```rust
// 常规通路
let _guard = BusyGuard::new(agent_id.clone());              // = for_lane(agent_id, Standard)
// 反射通路
let _guard = BusyGuard::for_lane(agent_id.clone(), AgentRuntimeMode::Reflex);
// Drop：只 clear_think_runtime_in(本 lane) 并 set_idle_in(本 lane)
//   任何返回路径（正常 / ? / panic）都只收尾自己那条通路，绝不误伤另一条通路
```

**前端观测三接口（HTTP Handler + register_handler_tool 双暴露，既可前端调用也可作为 LLM 工具）**：
1. `runtime_status(id) → RuntimeStatusResponse`：顶层字段 = **焦点通路快照**（`mode` 语义 = focus）+ `lanes: Vec<LaneRuntimeInfo>`（两条通路，`primary = lane == focus`），由 `runtime_dto::status_response` 组装。
2. `runtime_list(state?, task_id?, project_id?) → RuntimeListResponse`：过滤按**聚合口径**（state = 任一通路 Busy 即 busy；task/project 任一通路命中），返回项顶层字段仍=焦点通路快照（`lanes` 带全量，旁路在跑请看 `lanes`）。
3. `cancel_thinking(id) → CancelThinkingResponse`：取消**焦点通路**的思考（原子置 cancel_flag）；`remove` / 撤回按通路精确取消。

**注入链路**：consumer/message.rs 的 `handle_agent_message` 先用 `routes_to_reflex` 判断归属：命中反射通路 → `relay_to_reflex`（worker 为每条真实消息把 `item.message_id` 写入 `ctx.trigger_message_id`）；否则常规链路；task_id 从消息取、project_id 由 TaskDAL 反查，组装 ThinkingOptions 传给 awaken。

**沉淀抢占修订（2026-12 审核）**：`legacy_settle::runner::run_legacy_settle` 改用 `try_set_resting` 原子抢占——调用方 `settle_agent_exclusive` 已抢先置 Resting 时幂等放行（`already_resting`），其余抢不到（预检到此处之间常规/反射通路新起 run）直接跳过本次沉淀（返回 `blocked: Some("agent busy or resting")`），绝不把在飞 run 硬改写成 Resting。

## §2 关键文件路径表格

| 文件 | 角色 | 关键结构/入口 |
|------|------|-------------|
| [pkg/agent_runtime_state.rs](src/pkg/agent_runtime_state.rs) | 全局单例 + 焦点/双槽 + 三态 | `AgentRuntimeInfo` / `ReflexRuntime` / `LaneSnapshot` / `RuntimeStatusView`；`*_in(agent_id, lane, ...)` 写入口；`try_set_busy_in`、`try_set_resting`；`enter_reflex`/`exit_reflex`；`lane_snapshot`/`focus_snapshot`/`runtime_status_view`；`find_busy_agent_by_message`；`cancel_thinking_in`；单元测试 ~1100 起 |
| [runtime/busy_guard.rs](src/service/domain/runtime/busy_guard.rs) | RAII（按 lane 收尾）| `BusyGuard::new(agent_id)` = Standard；`BusyGuard::for_lane(agent_id, lane)`；Drop 调 `clear_think_runtime_in` + `set_idle_in` 对应 lane |
| [runtime/lifecycle/reflex.rs](src/service/domain/runtime/lifecycle/reflex.rs) | 反射 run 接入 | `prepare` 循环等待 `try_set_busy_in(agent, Reflex, ...)`（200ms/600s 上限，超时 Conflict 中止）→ `BusyGuard::for_lane(agent, Reflex)` → `init_think_runtime_in(agent, run_id, Reflex)`；`finish` 释放 guard 与 think_runtime |
| [pkg/reflex/routing.rs](src/pkg/reflex/routing.rs) | 消息路由判据单一实现 | `routes_to_reflex(states, agent_id, project, task, binding)`（Resting 拒 + focus==Reflex + binding 存在 + 消息显式匹配绑定上下文；未声明/别的上下文留在常规通路），被出队门禁/改道/快通道共用 |
| [pkg/reflex/mod.rs](src/pkg/reflex/mod.rs) | 哨兵常量 | `REFLEX_REVIEW_BUSY_ID` / `REFLEX_GUIDANCE_BUSY_ID` / `is_reflex_busy_sentinel(id)` |
| [runtime/awakening.rs](src/service/domain/runtime/awakening.rs) | 挂载/清理入口 | `init_think_runtime(agent, trace_id)` → `init_think_runtime_in(agent, trace_id, Standard)`；新 `init_think_runtime_in(agent, trace_id, lane)` 写对应槽 think_runtime 与阈值 |
| [runtime/think_round/nodes.rs](src/service/domain/runtime/think_round/nodes.rs) | 轮次上下文上报 | `lane_of_scene(scene)`；`record_context_length_in`；`context_threshold_for(agent, scene)` 读对应通路快照 |
| [consumer/message.rs](src/consumer/message.rs) | 出队门禁 + 反射改道 | `can_dequeue_for`：Resting 全局拒 → focus=Reflex 且 binding.accepts → 放行；否则 `!is_unavailable`；`handle_agent_message` focus=Reflex 且命中 → `relay_to_reflex` |
| [service/dal/message.rs](src/service/dal/message.rs) | 反射快捷路径资格 | `reflex_shortcut_eligible` 用 `get_focus`；Resting 全局静默；其他上下文走常规通路 |
| [service/domain/message/recall.rs](src/service/domain/message/recall.rs) | 撤回精确取消 | `find_busy_agent_by_message` → `(agent_id, lane)` → `cancel_thinking_in` |
| [handlers/hr/agent/runtime_dto.rs](src/handlers/hr/agent/runtime_dto.rs) | DTO 组装 | `lane_info(&LaneSnapshot, focus)`（`primary = lane == focus`）；`status_response(agent_id, &RuntimeStatusView)` |
| [common/src/api/runtime.rs](common/src/api/runtime.rs) | DTO 单一事实源 | `RuntimeStatusResponse`（顶层=焦点通路 + `lanes: Vec<LaneRuntimeInfo>`）；`LaneRuntimeInfo` 字段与 `LaneSnapshot` 对应 |
| [frontend/src/components/runtime_panel.rs](frontend/src/components/runtime_panel.rs) | 前端注意力面板 | 主路卡片（焦点通路状态/上下文三格/ThinkRuntimeCard/水位）+ 旁路 `LaneRow` 只读列表；取消只对主路；轮询 busy/有 think_runtime 3s，否则 30s |
| [handlers/runtime_status.rs](src/handlers/hr/agent/runtime_status.rs) | 单 Agent 状态接口 | `runtime.get_runtime_status` → `runtime_dto::status_response` |
| [handlers/runtime_list.rs](src/handlers/hr/agent/runtime_list.rs) | 列表接口 | `list_runtime_agents`（聚合口径过滤：state 任一通路忙即 busy、task/project 任一通路命中）+ 每项 `RuntimeStatusView`（顶层仍主路） |
| [handlers/finance/message/mod.rs](src/handlers/finance/message/mod.rs) | 回复锚点归属 | `auto_reply_to_id`：显式 → `ctx.trigger_message_id()` → 兜底扫通路槽（跳过反射哨兵，焦点优先）；门闩认 `ctx.agent_id()`（2026-12-25 起，槽 key=agent_id） |
| [legacy_settle/runner.rs](src/service/domain/runtime/legacy_settle/runner.rs) | 沉淀状态抢占 | `run_legacy_settle` 用 `try_set_resting`（already_resting 幂等放行）；抢不到跳过沉淀并标 `blocked` |
| 【① Design 1】runtime_design.md | 状态机设计 | docs/modules/02-Agent运行时/A-设计/runtime_design.md |
| 【① Design 2】thinking_task_policy_engine_design.md | 业务上下文字段归属决策 | docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md |
| 【③ Wiki 长文 1】思考运行时面板观测接口.md | 前端调用 runtime_status/runtime_list 的面板说明 | docs/modules/11-前端应用/C-知识/思考运行时面板观测接口.md |
| 【③ Wiki 长文 2】运行时领域.md | awaken 全流程编排中状态转换位置 | docs/modules/02-Agent运行时/C-知识/运行时领域.md |
| 【③ Wiki 长文 3】Agent 管理 API.md | runtime_status / runtime_list 接口文档 | docs/modules/01-组织与权限/C-知识/Agent 管理 API.md |
| 【③ Wiki 长文 4】消息消费者.md | consumer 的 try_set_busy 用法说明 | docs/modules/10-异步基建(AOP)/C-知识/消息消费者.md |
| 【③ Wiki 长文 5】Agent 状态管理.md | Idle/Busy/Resting 三态转换用户视角 | docs/modules/05-任务与项目/C-知识/Agent 状态管理.md |
| 【平行卡 1~3】AgentThinkRuntime 挂载清理、前端观测、exit_reason 统计 | 思考运行时相关三张卡 | 本卡 source_files 尾绝对路径 3 条 |

## §3 架构约定

1. **先定 owner（lane），再读写**：写 / 抢占 / 取消 / 门禁一律显式按通路寻址（`*_in(agent_id, lane, ...)`）；`focus` 只服务展示与默认路由兜底，**读字段做业务判断前先问"这是哪条通路的字段"**。
2. **道内串行、道间并行**：同一通路用 `try_set_busy_in` 原子抢占（单飞）；不同通路可同时 Busy（常规 run 与反射 run 并存互不阻挡，反射自身靠 `GuidanceStream.running` 单飞）。
3. **BusyGuard 必须与 lane 配对**：常规 run `BusyGuard::new`，反射 run `BusyGuard::for_lane(agent_id, Reflex)`；禁止用另一条通路的 guard 收尾。
4. **Resting 是全局静默且保留业务上下文**：`try_set_resting` 要求两路都 Idle；清 `current_message_id`、保留 `task_id/project_id`；`set_idle_in(Standard)` 才清 task/project。
5. **跨通路不互相踩**：`enter_reflex`/`exit_reflex` 只切 `focus` 与反射槽锁定上下文，不动常规槽、不抢占、不取消在飞 run；反射 `set_idle_in(Reflex)` 保留锁定的 task/project。
6. **上下文与思考快照按 run 归属通路写入**：`lane_of_scene` 定 lane；`init_think_runtime_in` / `record_context_length_in` / `context_threshold_for` 全走对应槽。
7. **取消与反查按通路**：`cancel_thinking` = 焦点通路；需要精确目标时用 `cancel_thinking_in`；撤回按 `find_busy_agent_by_message` 返回的 `(agent_id, lane)` 定位。
8. **前端展示以 `lanes` 为准**：主路取 `primary=true` 的那条（`runtime-status` 顶层字段是它的平铺镜像，兼容旧前端；无 `lanes` 时前端用顶层字段合成主路）；旁路只读展示；取消按钮只对主路。

## §4 约束清单（最高权重，硬红线）

1. ❌ **禁止把 `focus` 当门禁/抢占/取消判断**：典型反模式 `get_mode() == Reflex ⇒ Agent 不可用 / 拒绝常规消息`。门禁看具体通路状态（常规槽 `is_unavailable`、反射绿灯看 binding + `GuidanceStream` 单飞、全局看 Resting）。
2. ❌ **禁止无 lane 的新写入走错通路**：`set_busy` / `try_set_busy` / `set_idle` / `set_think_runtime` / `clear_think_runtime` / `cancel_thinking` / `record_context_length*` / `get_think_runtime_snapshot` 等旧无 lane 方法**只服务常规通路**；反射 run 一律用对应 `*_in(..., Reflex)`。
3. ❌ **禁止 BusyGuard 错配 lane**：反射 run 必须 `BusyGuard::for_lane(agent_id, Reflex)`；否则 drop 会清掉常规通路的 think_runtime / 把常规通路置 Idle，导致串扰。
4. ❌ **禁止跨通路写字段**：反射 run 不得写常规槽的 `task_id / project_id / state / think_runtime`，常规 run 也不得碰 `reflex.*`；`enter_reflex` 不得改 `state`/`think_runtime`（否则重演"进入反射打断常规 run"的旧 bug）。
5. ❌ **禁止在 `enter_reflex`/`exit_reflex` 中取消或等待 run**：焦点切换是纯视图/路由状态切换（O(1) 单条目修改），退出反射不取消反射 run 的收尾复盘。
6. ❌ **禁止在业务代码手动调用 `set_idle_in`**（BusyGuard Drop 是唯一收尾入口，测试/恢复逻辑除外并注明原因）。例外：`remove` 等管理路径按需取消并移除。
7. ✅ **`try_set_resting` 必须两路都空闲**才允许进入 Resting；判断"Agent 是否真的空闲"用 `is_any_lane_unavailable`，不要只看常规槽。
8. ✅ **新增第三条通路（如 voice）时必须同步**：`AgentRuntimeInfo` 加槽 + `lane_snapshot` 分支 + `runtime_status_view().lanes` + `lane_of_scene` + `runtime_panel` 展示映射；禁止只加一个 mode 枚举值而漏掉槽位与门禁。
9. ✅ **四类互引闭环**：本卡 source_files[] 含 wiki 长文 + 2 Design + 平行卡；对应 Wiki 长文 cite 段回链本卡。
