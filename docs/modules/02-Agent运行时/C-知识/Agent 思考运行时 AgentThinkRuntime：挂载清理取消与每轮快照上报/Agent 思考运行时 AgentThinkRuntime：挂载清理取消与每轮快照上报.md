---
kind: wiki_knowledge_card
name: Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报
category: Agent状态运行时
scope:
  - "src/pkg/agent_runtime_state.rs"
  - "src/service/domain/runtime/busy_guard.rs"
  - "src/service/domain/runtime/awakening.rs"
  - "src/service/domain/runtime/think_loop.rs"
  - "src/handlers/hr/agent/cancel_thinking.rs"
source_files:
  - src/pkg/agent_runtime_state.rs:Ln-Lm
  - src/service/domain/runtime/busy_guard.rs:Ln-Lm
  - src/service/domain/runtime/awakening.rs:Ln-Lm
  - src/service/domain/runtime/think_loop.rs:Ln-Lm
  - src/handlers/hr/agent/cancel_thinking.rs:Ln-Lm
  - docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md
  - （2026-09-04 清理：superpowers 目录已归档，待 doc-maintainer 跟进）
  - docs/modules/02-Agent运行时/C-知识/运行时领域.md
  - docs/modules/02-Agent运行时/C-知识/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层.md：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层.md
---

# Agent 思考运行时 AgentThinkRuntime

> **⚠️ 部分内容已随图引擎下线作废（2026-12-29）**：本文涉及 `pkg/think_path` / `think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph` 的描述属旧编排层，已于 commit `03f57681` 整批删除。现行实现见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](<docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md>)（相对路径按当前文件层级调整）。原文保留作历史留档。


## §1 整体方案

AgentThinkRuntime 解决三个问题：(a) 前端/API 无法观测「正在思考的 Agent 当前第几轮/用了多少 token/当前在执行什么工具」(b) 无法取消正在思考的 Agent，只能等超时或轮次耗尽 (c) 状态清理路径分散（panic/early return 漏清理）。设计上 ThinkRuntime 作为**每条通路（lane）运行态槽**的扩展字段（2026-12 起常规槽在 `AgentRuntimeInfo.think_runtime`、反射槽在 `AgentRuntimeInfo.reflex.think_runtime`；该通路 Busy 时存在、Idle/Resting 时清理），与策略引擎配合每轮更新快照、暴露 cancel 原子信号。

生命周期总览：`MessageConsumer.awaken()` / 反射 run 入口 → `try_set_busy_in(agent_id, lane, ...)` 成功 → `set_think_runtime_in(agent_id, lane, ...)` 挂载该通路的 AgentThinkRuntime → `BusyGuard::new(agent)`（常规）或 `BusyGuard::for_lane(agent, Reflex)`（反射）RAII 包裹 → run_think_loop **每轮**：写快照（round/elapsed/tokens/current_tool/last_exit_reason）+ 检查 cancel_token（Policy UserCancelPolicy 读）→ 退出/沉淀 → BusyGuard drop → `clear_think_runtime_in(agent_id, lane)`（只清本通路）。Handler POST /agents/{id}/cancel-thinking → 取消**焦点通路**的 cancel_token（下一轮 UserCancelPolicy 命中）；内部精确取消走 `cancel_thinking_in(agent, lane)`。

## §2 关键文件路径表格（读代码直接跳）

| 文件 | 角色 | 关键结构/入口 |
|------|------|-------------|
| [src/pkg/agent_runtime_state.rs](src/pkg/agent_runtime_state.rs) | AgentRuntimeStateManager（焦点 + 双通路槽） | `AgentRuntimeInfo.think_runtime`（常规槽）/ `ReflexRuntime.think_runtime`（反射槽）均为 `Option<Arc<AgentThinkRuntime>>`；`ThinkRuntimeSnapshot`（round/elapsed_ms/total_tokens_input/total_tokens_output/current_tool_call/last_exit_reason/scene）；按通路方法：`set_think_runtime_in(agent, lane, tr)` / `clear_think_runtime_in(agent, lane)` / `get_think_runtime_snapshot_in(agent, lane)` / `cancel_thinking_in(agent, lane) -> bool` / `set_busy_in` / `try_set_busy_in` / `set_idle_in` |
| [src/service/domain/runtime/busy_guard.rs](src/service/domain/runtime/busy_guard.rs) | RAII 清理保护（按 lane） | `BusyGuard::new(agent)` = `for_lane(agent, Standard)`；`BusyGuard::for_lane(agent, lane)` 的 drop 路径：只 `clear_think_runtime_in(agent, lane)` 再 `set_idle_in(agent, lane)`（panic/early return 都只收尾本通路，不误伤另一条通路）|
| [src/service/domain/runtime/awakening.rs](src/service/domain/runtime/awakening.rs) | 挂载/清理入口 + 退出 reason 映射 | `init_think_runtime(agent, trace_id)` 委托 `init_think_runtime_in(agent, trace_id, Standard)`：写对应槽 think_runtime 与上下文阈值；反射 run 由 `lifecycle/reflex.rs` 调 `init_think_runtime_in(agent, run_id, Reflex)`；`ThinkLoopResult` 6 变体（Final / SummaryExit / UserCancel / MaxRoundsExceeded / Timeout / ContextOverflow）→ 写入 AgentAwakeEvent.exit_reason |
| [src/service/domain/runtime/think_loop.rs](src/service/domain/runtime/think_loop.rs) | 每轮快照上报 + cancel 检查 | 每轮 loop 尾部：`think_runtime.write().unwrap().update_snapshot(round, elapsed, tokens, current_tool, None)`；UserCancelPolicy 命中 → update_snapshot.last_exit_reason = "user_cancel" 后 break |
| [src/handlers/hr/agent/cancel_thinking.rs](src/handlers/hr/agent/cancel_thinking.rs) | HTTP 取消入口（POST /agents/{id}/cancel-thinking）| 参数鉴权 → 调 RuntimeDomain 取消**焦点通路**的思考（`cancel_thinking` 语义 = focus lane；Domain/StateManager 内部用 `cancel_thinking_in(agent, focus)`）→ `CancelThinkingResponse { success, message }` |
| 【Wiki 长文】运行时领域.md | 系统化上下文 §5 详细分析 §8 故障排查 | [运行时领域](docs/modules/02-Agent运行时/C-知识/运行时领域.md) |
| 【平行卡】策略引擎框架（策略 UserCancelPolicy 读取 cancel_token）| 关联知识卡（不同切面）| [策略引擎框架卡](docs/modules/02-Agent运行时/C-知识/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层.md) |
| 【① Design】thinking_task_policy_engine_design.md | 决策动机（为什么不用 BackgroundTask 体系接管）| [docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md](docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md) |
| 【② Plan】执行蓝图 | 完整落地步骤 | （2026-09-04 清理：superpowers 目录已归档，待 doc-maintainer 跟进）|

## §3 架构约定

1. **AgentThinkRuntime 按通路存在、只在该通路 Busy 时存在**：`lane_snapshot(lane).think_runtime` 仅在对应通路 Busy 时 Some；该通路 Idle/Resting 时为 None。任何读取快照的方法（runtime-status 接口 / frontend panel / think_round）必须按通路取并 `if let Some(...)`，否则返回「未在思考」；不要默认读常规槽。
2. **cancel_token 用 Arc<AtomicBool>（零新增依赖）**：设计文档原方案是 tokio_util::CancellationToken，但考虑依赖体积改为等价实现；禁止把 cancel 做成 Mutex 包裹的 bool（不必要的锁开销）。
3. **每轮写一次快照（think_loop 末尾）**：不在中间状态写，避免前端读到半写入；如果某轮发生 panic，本通路的 BusyGuard drop 会清理掉该通路的 ThinkRuntime，所以不会留下脏快照。
4. **Runtime 与策略引擎协作关系单向**：Runtime 暴露 cancel_token 和 update_snapshot() 给 Policy/think_loop 调用，Policy 只"读"Runtime 状态 + 通过 awakening 的 exit_reason 写"外部结果"，Policy 不持有 Runtime 引用（保持纯 pkg 框架定位）。
5. **清理路径优先级：本通路 BusyGuard.drop > run 内显式清理**：退出路径若显式 `clear_think_runtime_in(lane)`，BusyGuard.drop 再调一次保证幂等（clear 本身幂等，二次 no-op）；关键是不能用错 lane，否则会清到另一条通路的 ThinkRuntime。

## §4 约束清单（最高权重，硬红线）

1. ❌ **禁止在 think_loop 之外更新 ThinkRuntimeSnapshot**：只能在 run_think_loop 每轮末尾统一写一次；awakening() 入口初始化写 scene + thinking_options 配置快照（round=0），退出写 last_exit_reason 后不再更新。
2. ❌ **禁止取消路径上做非原子操作 / 阻塞等待**：`cancel_thinking_in(agent, lane)` 只能做 `cancel_token.store(true, Ordering::SeqCst)` + 返回该通路是否在思考；不能等待 think_loop 退出，不能调用 DAL/DAO 发事件（AOP 事件由 think_loop 命中 UserCancelPolicy 后统一 emit）。
3. ✅ **幂等性强约束**：以下操作全幂等（调 N 次效果相同），写 Handler/Domain 时必须保证：① `set_think_runtime_in`（如果对应 lane 已有 think_runtime 则跳过再次挂载，复用现有 cancel_token）② `clear_think_runtime_in` ③ `cancel_thinking_in`（已取消再调返回 false / 当前是否仍在思考按实现语义）。
4. ✅ **退出时 last_exit_reason 完整语义**：所有 ThinkLoopResult 变体都要对应写 snapshot.last_exit_reason 字符串（`user_cancel` / `max_rounds_exceeded` / `timeout` / `context_overflow` / `summary_exit` / `final`），**AgentAwakeEvent.exit_reason 字段与 snapshot.last_exit_reason 完全一致**（统计维度不允许两张来源）。
5. ✅ **RwLock 不持有跨 await**：读取/写入 ThinkRuntimeSnapshot 时 `{ let mut s = rt.write().unwrap(); update... }` 块内只做字段赋值，绝对不持有 RwLockWriteGuard 跨越 .await 点（否则死锁：Handler cancel 路径读锁 + think_loop 写锁交叉）。
6. ✅ **四类互引闭环**：本卡 source_files[] 含 wiki 绝对路径 1 条 + Design 1 + Plan 占位 + 平行策略引擎卡；Wiki 长文 cite 段回链本卡绝对路径。
