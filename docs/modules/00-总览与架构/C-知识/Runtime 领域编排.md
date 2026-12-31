# Runtime 领域编排

> **⚠️ 部分内容已随图引擎下线作废（2026-12-29）**：本文涉及 `pkg/think_path` / `think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph` 的描述属旧编排层，已于 commit `03f57681` 整批删除。现行实现见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](<docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md>)（相对路径按当前文件层级调整）。原文保留作历史留档。


<cite>
**本文引用的文件**
- [src/service/domain/runtime/mod.rs](src/service/domain/runtime/mod.rs)
- [src/service/domain/runtime/awakening.rs](src/service/domain/runtime/awakening.rs)
- [src/service/domain/runtime/think_loop.rs](src/service/domain/runtime/think_loop.rs)
- [src/service/domain/runtime/memory.rs](src/service/domain/runtime/memory.rs)
- [src/service/domain/runtime/compaction.rs](src/service/domain/runtime/compaction.rs)
- [src/service/domain/runtime/tool_execution.rs](src/service/domain/runtime/tool_execution.rs)
- [src/service/domain/runtime/busy_guard.rs](src/service/domain/runtime/busy_guard.rs)
- [src/pkg/agent_runtime_state.rs](src/pkg/agent_runtime_state.rs)
- [src/pkg/policy/mod.rs](src/pkg/policy/mod.rs)
- [src/pkg/policy/builtin.rs#L203-L262](src/pkg/policy/builtin.rs#L203-L262)
- [common/src/enums/thinking_scene.rs](common/src/enums/thinking_scene.rs)
- [common/src/api/runtime.rs](common/src/api/runtime.rs)
- [src/models/cortex_types.rs#L135-L195](src/models/cortex_types.rs#L135-L195)
- [src/handlers/hr/agent/runtime_status.rs](src/handlers/hr/agent/runtime_status.rs)
- [src/handlers/hr/agent/runtime_list.rs](src/handlers/hr/agent/runtime_list.rs)
- [src/handlers/hr/agent/cancel_thinking.rs](src/handlers/hr/agent/cancel_thinking.rs)
- [src/handlers/hr/agent/query_think_traces.rs](src/handlers/hr/agent/query_think_traces.rs)
- [src/handlers/hr/agent/query_memory_traces.rs](src/handlers/hr/agent/query_memory_traces.rs)
- [src/service/domain/runtime/think_trace_query.rs](src/service/domain/runtime/think_trace_query.rs)
- [src/service/domain/runtime/memory_trace_query.rs](src/service/domain/runtime/memory_trace_query.rs)
- [src/service/domain/runtime/think_trace.rs](src/service/domain/runtime/think_trace.rs)
- [src/service/dal/memory/trace.rs](src/service/dal/memory/trace.rs)
- [src/service/dao/memory/sqlite/trace.rs](src/service/dao/memory/sqlite/trace.rs)
- [frontend/src/components/chat/agent_trace_panel.rs](frontend/src/components/chat/agent_trace_panel.rs)
- [src/models/events/think_round.rs](src/models/events/think_round.rs)
- [src/consumer/think_round_stats_consumer.rs](src/consumer/think_round_stats_consumer.rs)
- [src/consumer/agent_loop_consumer.rs](src/consumer/agent_loop_consumer.rs)
- [src/service/dal/agent/mod.rs](src/service/dal/agent/mod.rs)
- [src/service/dal/agent/builder/default.rs](src/service/dal/agent/builder/default.rs)
- [src/service/dal/agent/builder/flat.rs](src/service/dal/agent/builder/flat.rs)
- [src/service/domain/runtime/types.rs](src/service/domain/runtime/types.rs)
- [src/service/domain/runtime/tool_call_query.rs](src/service/domain/runtime/tool_call_query.rs)
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)

**更新摘要 2026-08-29**：① 补充 NoProgressPolicy 作为第六个内置策略（builtin.rs#L203-L262），退出条件从仅 MaxRounds 单一防线升级为纵深防御链（疲劳提示 8 轮 → NoProgressPolicy 20 次单工具触发 → 365 轮上限）；② PromptBuilder trait 从扁平 prompt 升级为 System/User 消息分层（ChatMessage::System 变体），首次符合 Chat Completions API 规范；③ agent.rs 拆分为 agent/mod.rs + agent/builder/*.rs 子模块；④ summary.rs 删除，新增 compaction.rs 上下文压缩模块；⑤ awaken() 移除 Phase 1 IntentAnalyze 强制调用（intent_analyze.rs 保留为独立工具，不再是 awaken 必经路径），简化为单阶段直接执行；⑥ PromptBuilder trait 新增 build_final_response_guidance() 方法，注入 §0-§5 回复规则（审题 SOP + 何时直接回复 + send_message 正确用途 + 闲聊豁免 + 检索空结果 + 禁止假忙），放在 System 消息尾部；⑦ 新增 recursive_settle_call 递归拦截（compaction.rs / think_loop.rs is_recursive_settle_call），防止 Agent 在上下文压缩过程中再次触发 settle_memory 导致无限递归。

**更新摘要 2026-09-19**（commit 5b52c72c → 08c3e720，本体词表注入 + Prompt 前缀缓存优化）：① awakening.rs 唤醒入口新增 ontology_lexicon 词表注入调用链——OntologyDal::try_dal() 可选依赖降级 → load_lexicon_summary 三表 Active 全量 → builder.ontology_lexicon()（本体子系统未初始化自动跳过不阻断）；② PromptBuilder.build() 区块从 8 块重排为 11 块，按稳定性递减排序，本体词表固定为第 4 块；③ build_sleep_prompt / build_summary_prompt 静态指令块前置 + 易变数据（Trace/轮次/摘要/trace_ids）统一收尾，指令用"见文末【XXX】"引用；④ Project/Task Prompt 时间字段从 relative_duration（"5 小时前"）改为 format_datetime（"2026-09-15 10:30"），消除分钟级漂移导致的前缀缓存作废；⑤ 三个 *_initial_messages 变体补缓存友好注释防回退。cite 区补两个新 RAG 卡引用（本体词表治理卡 + PromptBuilder 前缀缓存优化卡），关联文档补 ontology_knowledge_sedimentation_design.md。

**更新摘要 2026-10-23（BASE dccbb402 → HEAD 481a8bbb，思考/记忆轨迹查询链路）**：① Runtime 领域新增两个只读轨迹编排入口 `query_think_traces` / `query_memory_traces` + 单条详情 `get_memory_trace`，全部走 `think_trace_query.rs` / `memory_trace_query.rs` 的统一作用域门闩 `with_context_fields` / `with_context_scope`；② 门闩规则：User 调用时 Admin/SuperAdmin 可全量，普通组织成员必须显式 `agent_id`（think 还允许 `project_id`），Agent/System 必须以上下文作用域为准且不得与入参冲突；limit 上限 think=100 / memory=100，超限直接 bad_request；③ 思考轨迹来自 `runtime/think_trace.rs` 的每日 JSONL（`agents/{agent_id}/think_trace/YYYYMMDD.jsonl`），记忆轨迹来自 `dao/memory/sqlite/trace.rs` 扫描 `agents/{agent_id}/memory/YYYYMMDD.jsonl`；④ memory DAO/DAL 目录化后轨迹查询分别落在 `dao/memory/sqlite/trace.rs` 与 `dal/memory/trace.rs`。

**本文关联三类文档**
- 【① Design 决策快照】[thinking_task_policy_engine_design.md](docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md) — trait 聚合与接口层数据流
- 【② Plan 落地快照】占位：（2026-09-04 清理：superpowers 目录已归档，待 doc-maintainer 跟进）
- 【④ RAG 原子知识卡】
  - [策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层](docs/modules/02-Agent运行时/C-知识/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层.md)
  - [Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报](docs/modules/02-Agent运行时/C-知识/Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报/Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报.md)
  - [思考运行时前端观测：runtime-status cancel-thinking runtime-list 接口与 runtime_panel 组件](docs/modules/02-Agent运行时/C-知识/思考运行时前端观测：runtime-status cancel-thinking runtime-list 接口与 runtime_panel 组件/思考运行时前端观测：runtime-status cancel-thinking runtime-list 接口与 runtime_panel 组件.md)
  - [思考退出原因 exit_reason 统计与 ThinkRoundEvent AOP 事件链路](docs/modules/10-异步基建(AOP)/C-知识/思考退出原因 exit_reason 统计与 ThinkRoundEvent AOP 事件链路/思考退出原因 exit_reason 统计与 ThinkRoundEvent AOP 事件链路.md)
- 【③ Wiki 关联长文】
  - [运行时领域.md](docs/modules/02-Agent运行时/C-知识/运行时领域.md) — 业务视角系统化说明
  - [思考运行时面板观测接口.md](docs/modules/11-前端应用/C-知识/思考运行时面板观测接口.md) — 前端组件 + Handler 编排
  - [思考轮次统计消费者.md](docs/modules/12-基础设施与部署/C-知识/思考轮次统计消费者.md) — AOP 消费链路
- [AgentRuntimeInfo 状态机 + BusyGuard RAII：Idle/Busy/Resting 三态转换 + task_id/project_id 业务上下文 + 前端 runtime-list 过滤](docs/modules/05-任务与项目/C-知识/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视/AgentRuntimeInfo 三态状态机 + BusyGuard RAII：Idle Busy Resting 转换 + task_id project_id 业务上下文透视.md)
- [运行时诊断工具注册为 Agent 可调用工具：runtime-status cancel-thinking runtime-list 三接口工具化](docs/modules/02-Agent运行时/C-知识/运行时诊断工具注册为 Agent 可调用工具：runtime-status cancel-thinking runtime-list 三接口工具化/运行时诊断工具注册为 Agent 可调用工具：runtime-status cancel-thinking runtime-list 三接口工具化.md)
- [A2A Client + 外部 Agent Runtime：A2aRuntimeDao HTTP 调用 + ExternalCortexDao 桥接 + A2aCallbackDao Push 推送](docs/modules/02-Agent运行时/C-知识/A2A Client + 外部 Agent Runtime：A2aRuntimeDao HTTP 调用 + ExternalCortexDao 桥接 + A2aCallbackDao Push 推送/A2A Client + 外部 Agent Runtime：A2aRuntimeDao HTTP 调用 + ExternalCortexDao 桥接 + A2aCallbackDao Push 推送.md)
- [Intent 感知两阶段唤醒：IntentAnalyze Phase1 七字段意图分析 + 6 级 JSON 降级兜底 + Awaken Phase2 正式执行串联](docs/modules/02-Agent运行时/C-知识/Intent 感知两阶段唤醒：IntentAnalyze Phase1 七字段意图分析 + 6 级 JSON 降级兜底 + Awaken Phase2 正式执行串联/Intent 感知两阶段唤醒：IntentAnalyze Phase1 七字段意图分析 + 6 级 JSON 降级兜底 + Awaken Phase2 正式执行串联.md)
- [ChatMessage::System 消息角色：人设·指令·规则 与 对话内容分层传递给 Chat Completions API](docs/modules/04-对话与消息/C-知识/ChatMessage::System 消息角色：人设·指令·规则 与 对话内容分层传递给 Chat Completions API/ChatMessage::System 消息角色：人设·指令·规则 与 对话内容分层传递给 Chat Completions API.md)
- [Handler 宏工具 ToolPo config 与 parameters_schema 字段分离：运行时行为配置（无进展限制）与参数 JSON Schema 各归其位](docs/modules/13-数据模型/C-知识/Handler 宏工具 ToolPo config 与 parameters_schema 字段分离：运行时行为配置（无进展限制）与参数 JSON Schema 各归其位/Handler 宏工具 ToolPo config 与 parameters_schema 字段分离：运行时行为配置（无进展限制）与参数 JSON Schema 各归其位.md)
  - [本体词表漂移治理与 Prompt 注入：OntologyDal load_lexicon_summary + common 纯函数解析 + 写后认证 + DuckDB 漂移记账](docs/modules/08-搜索/C-知识/本体词表漂移治理与 Prompt 注入：OntologyDal load_lexicon_summary + common 纯函数解析 + 写后认证 + DuckDB 漂移记账/本体词表漂移治理与 Prompt 注入：OntologyDal load_lexicon_summary + common 纯函数解析 + 写后认证 + DuckDB 漂移记账.md) — 2026-09-19 增量：Runtime 唤醒入口调 OntologyDal::try_dal() → load_lexicon_summary → builder.ontology_lexicon() 注入词表区块
  - [PromptBuilder 工作空间与本体词表注入 + 前缀缓存优化：workspace_context, ontology_lexicon, 稳定性递减排序）](docs/modules/08-搜索/C-知识/PromptBuilder 工作空间与本体词表注入 + 前缀缓存优化：workspace_context, ontology_lexicon, 稳定性递减排序/PromptBuilder 工作空间与本体词表注入 + 前缀缓存优化：workspace_context, ontology_lexicon, 稳定性递减排序.md) — 2026-09-19 增量：区块重排 8→11 + 场景 prompt 静态指令块前置 + 绝对时间优化 + 前缀缓存原则
  - [ThinkTrace 轮级轨迹：JSONL 落盘 + query_think_traces 作用域守门 + 轮次时间线与轨迹面板](docs/modules/02-Agent运行时/C-知识/ThinkTrace 轮级轨迹：JSONL 落盘 + query_think_traces 作用域守门 + 轮次时间线与轨迹面板/ThinkTrace 轮级轨迹：JSONL 落盘 + query_think_traces 作用域守门 + 轮次时间线与轨迹面板.md) — 2026-10-23 增量：§5 轨迹查询领域编排
  - [记忆轨迹查询链路：MemoryTrace JSONL 分页扫描 + scope 守门 + 单条详情展开](docs/modules/03-记忆系统/C-知识/记忆轨迹查询链路：MemoryTrace JSONL 分页扫描 + scope 守门 + 单条详情展开/记忆轨迹查询链路：MemoryTrace JSONL 分页扫描 + scope 守门 + 单条详情展开.md) — 2026-10-23 增量：§5 记忆轨迹任务作用域与分页
- 【① Design 决策快照】[ontology_knowledge_sedimentation_design.md](docs/modules/08-搜索/A-设计/ontology_knowledge_sedimentation_design.md) — 2026-09-19 增量：本体与知识图谱合一（TBox/ABox）、三段沉淀闭环、漂移不物化、Prompt 词表注入设计决策
- 【③ Wiki 关联长文（2026-10-23 增量）】[原始记忆追踪.md](docs/modules/03-记忆系统/C-知识/原始记忆追踪.md) — 记忆轨迹 JSONL 结构与查询链路
</cite>

## 目录
1. [简介](#简介)
2. [项目结构](#项目结构)
3. [核心组件](#核心组件)
4. [架构总览](#架构总览)
5. [详细组件分析](#详细组件分析)
6. [依赖关系分析](#依赖关系分析)
7. [性能与稳定性](#性能与稳定性)
8. [故障排查指南](#故障排查指南)
9. [结论](#结论)
10. [附录：编排示例](#附录编排示例)

## 更新摘要
**Batch1 2026-08-17 增量同步**：针对 RuntimeDomain trait 聚合新增 3 个观测/编排入口（runtime_status/runtime_list/cancel_thinking）、策略引擎 policy_set! 按场景装配、AgentThinkRuntime 与状态管理器协作、AgentAwakeEvent.exit_reason 归一化事件 4 个增量模块完成增量更新。§5 新增「RuntimeDomain 暴露的三个观测/编排接口」小节，§8 故障排查补 2 条。cite 区补四类文档互引闭环。

## 简介
本文件面向 Runtime 领域的「运行时编排」，聚焦 Agent 唤醒机制、策略引擎按场景装配、3 个观测/编排 HTTP Handler 对接、记忆管理、工具执行、忙闲保护等关键能力，并围绕 Runtime trait 聚合方式、运行时状态管理、资源调度、并发控制展开说明。文档同时给出 Agent 生命周期编排、策略装配、观测接口 DTO 链路、记忆存取编排、工具调用编排的业务模式与流程图示，帮助读者理解如何在高并发场景下保证高性能与稳定性。

## 项目结构
Runtime 领域位于 service/domain/runtime，采用 trait + impl 的聚合式组织方式：
- mod.rs：定义 RuntimeDomain 及其子能力 trait（记忆、唤醒、工具执行），并提供单例入口与实现类。
- awakening.rs：Agent 唤醒主流程、思考循环、上下文压缩与总结退出。
- memory.rs：运行时记忆读写薄封装，复用 DAL 层接口。
- tool_execution.rs：工具协议路由、授权校验、错误映射与追踪查询。
- busy_guard.rs：基于 RAII 的忙闲状态清理保障。
- pkg/agent_runtime_state.rs：全局内存态管理器，提供 Idle/Busy/Resting 状态与原子 try_set_busy。

```mermaid
graph TB
subgraph "Runtime Domain"
M["mod.rs<br/>RuntimeDomain 聚合"]
A["awakening.rs<br/>唤醒/思考循环"]
R["memory.rs<br/>记忆薄封装"]
T["tool_execution.rs<br/>工具执行路由"]
G["busy_guard.rs<br/>RAII 忙闲守卫"]
end
subgraph "运行时状态"
S["pkg/agent_runtime_state.rs<br/>AgentRuntimeStateManager"]
end
subgraph "消费者"
C["consumer/agent_loop_consumer.rs<br/>AOP 事件消费"]
end
M --> A
M --> R
M --> T
A --> S
A --> C
T --> C
R --> C
```

图表来源
- [src/service/domain/runtime/mod.rs:31-49](src/service/domain/runtime/mod.rs#L31-L49)
- [src/service/domain/runtime/awakening.rs:151-363](src/service/domain/runtime/awakening.rs#L151-L363)
- [src/service/domain/runtime/memory.rs:10-119](src/service/domain/runtime/memory.rs#L10-L119)
- [src/service/domain/runtime/tool_execution.rs:12-186](src/service/domain/runtime/tool_execution.rs#L12-L186)
- [src/pkg/agent_runtime_state.rs:31-157](src/pkg/agent_runtime_state.rs#L31-L157)
- [src/consumer/agent_loop_consumer.rs:26-96](src/consumer/agent_loop_consumer.rs#L26-L96)

章节来源
- [src/service/domain/runtime/mod.rs:1-469](src/service/domain/runtime/mod.rs#L1-L469)
- [docs/ARCHITECTURE.md:150-227](docs/ARCHITECTURE.md#L150-L227)

## 核心组件
- RuntimeDomain 聚合器：统一暴露 memory()/awakening()/tool_execution() 三个能力视图，并提供 agent_runtime_state/is_agent_unavailable 查询。
- RuntimeAwakening：负责装配 Brain、awaken/sleep_and_settle、共享 think loop、上下文压缩与总结退出。
- RuntimeMemory：对 DAL Memory 的薄封装，提供 get_recent_context/write_thinking_trace/search/query/traverse_graph 等。
- RuntimeToolExecution：按协议路由到 MCP/Builtin/Http 工具执行，维护授权、错误映射与追踪查询。
- BusyGuard：确保任何路径（包括 panic）都释放 Busy/Resting 状态为 Idle。
- AgentRuntimeStateManager：内存态 DashMap，提供 set_idle/set_resting/set_busy/try_set_busy 及状态变更事件发布。

章节来源
- [src/service/domain/runtime/mod.rs:31-49](src/service/domain/runtime/mod.rs#L31-L49)
- [src/service/domain/runtime/awakening.rs:151-363](src/service/domain/runtime/awakening.rs#L151-L363)
- [src/service/domain/runtime/memory.rs:10-119](src/service/domain/runtime/memory.rs#L10-L119)
- [src/service/domain/runtime/tool_execution.rs:12-186](src/service/domain/runtime/tool_execution.rs#L12-L186)
- [src/service/domain/runtime/busy_guard.rs:1-33](src/service/domain/runtime/busy_guard.rs#L1-L33)
- [src/pkg/agent_runtime_state.rs:31-157](src/pkg/agent_runtime_state.rs#L31-L157)

## 架构总览
Runtime 遵循严格分层：Adapter → Domain → DAL → DAO。Runtime 作为 Domain 层，组合多个 DAL（BrainDal、ToolDal、McpToolDal、AgentDal、CodexAgentDal、A2aAgentDal），并通过 AOP 事件中心对外发布 AgentLoopEvent 与 ThinkRoundEvent，供消费者记录日志与指标。

```mermaid
sequenceDiagram
participant Caller as "调用方(Consumer/Handler)"
participant RT as "RuntimeDomain"
participant AW as "RuntimeAwakening"
participant MEM as "RuntimeMemory"
participant BR as "BrainDal"
participant TL as "ToolDal/McpToolDal"
participant AOP as "AOP 事件中心"
Caller->>RT : awaken(ctx, agent, message, options)
RT->>AW : awaken(...)
AW->>MEM : get_recent_context(agent_id, limit)
AW->>BR : think(prompt, tool_descriptors)
alt 模型返回 ToolCall
BR-->>AW : ThinkResult : : ToolCall
AW->>TL : execute_auto/execute_manual(tool, args)
TL-->>AW : (value, entry)
AW->>AOP : publish(ThinkRoundEvent)
else Final
BR-->>AW : ThinkResult : : Final
end
AW->>MEM : write_thinking_trace(trace)
AW->>AOP : publish(AgentLoopEvent started/finished)
AW-->>Caller : AwakeningResult
```

图表来源
- [src/service/domain/runtime/awakening.rs:415-748](src/service/domain/runtime/awakening.rs#L415-L748)
- [src/service/domain/runtime/memory.rs:14-67](src/service/domain/runtime/memory.rs#L14-L67)
- [src/consumer/agent_loop_consumer.rs:26-96](src/consumer/agent_loop_consumer.rs#L26-L96)

章节来源
- [docs/ARCHITECTURE.md:229-242](docs/ARCHITECTURE.md#L229-L242)
- [src/service/domain/runtime/mod.rs:248-399](src/service/domain/runtime/mod.rs#L248-L399)

## 详细组件分析

### 唤醒与思考循环（RuntimeAwakening）
- 统一 think loop：run_think_loop 封装超时、多轮迭代、工具调用分发、上下文压缩检测与统计事件发布。
- 上下文压缩：当 input_tokens 达到阈值时中断循环，走 compact_context 就地压缩后继续（Agent 保持 Busy）；累计轮次跨压缩保持。
- 总结退出：当达到最大轮次限制时进入 summary 流程，让 Agent 总结当前工作并发送/记录结果。
- 状态保护：awaken 设置 Busy，sleep_and_settle 设置 Resting，均通过 BusyGuard 在 Drop 时恢复 Idle。

```mermaid
flowchart TD
Start(["开始"]) --> SetBusy["设置 Busy/Resting"]
SetBusy --> ReadMem["读取最近短期记忆"]
ReadMem --> BuildPrompt["构建 Prompt(含系统/技能/历史/业务上下文)"]
BuildPrompt --> Think["调用模型推理(think)"]
Think --> Result{"结果类型"}
Result --> |Final| WriteTrace["写入思考 Trace"]
Result --> |ToolCall| ExecTool["执行工具(自动/手动)"]
ExecTool --> AppendMsg["追加工具消息到对话"]
AppendMsg --> CheckOverflow{"是否上下文超限?"}
CheckOverflow --> |是| Compress["sleep_and_settle 沉淀"]
Compress --> Retry["重建 Prompt 继续循环"]
CheckOverflow --> |否| NextRound["下一轮"]
Result --> |MaxRoundsExceeded| Summary["总结退出流程"]
WriteTrace --> Stats["记录统计事件"]
Stats --> End(["结束"])
Retry --> Think
NextRound --> Think
Summary --> End
```

图表来源
- [src/service/domain/runtime/awakening.rs:151-363](src/service/domain/runtime/awakening.rs#L151-L363)
- [src/service/domain/runtime/awakening.rs:415-748](src/service/domain/runtime/awakening.rs#L415-L748)
- [src/service/domain/runtime/busy_guard.rs:1-33](src/service/domain/runtime/busy_guard.rs#L1-L33)

章节来源
- [src/service/domain/runtime/awakening.rs:151-363](src/service/domain/runtime/awakening.rs#L151-L363)
- [src/service/domain/runtime/awakening.rs:415-748](src/service/domain/runtime/awakening.rs#L415-L748)

### RuntimeDomain 暴露的三个观测/编排接口：runtime_status、runtime_list、cancel_thinking
- **接口归属（严格分层）**：HTTP Handler（Adapter 层）→ RuntimeDomain.awakening() 或新增的 runtime 查询方法（Domain 层）→ AgentRuntimeStateManager（pkg 基础设施层）。Handler 只做鉴权（组织下成员可见，SuperAdmin 不受限）+ 参数校验（Pagination/Path/Body 结构体化），禁止直接访问 DashMap。
- **runtime_status（GET /agents/{id}/runtime-status）**：RuntimeDomain 返回 AgentRuntimeInfo（三态 + 业务上下文 message_id/task_id/project_id）+ think_runtime Option<ThinkRuntimeSnapshot>（如果 Busy 态 Some）；DTO 组装成 common/src/api/runtime.rs RuntimeStatusResponse。实现：只读 StateManager，不写任何内存状态，完全读无副作用。
- **runtime_list（GET /agents/runtime-list）**：Query 参数：organization_id（从 ctx 解析，不得前端传入伪造其他组织）+ status filter（Busy/Resting/All）+ pagination。严格遵循通用 count 规范（§4.9）：返回 PagedResult<RuntimeListItem>，count 与 list 复用同一套过滤条件（即使是内存态 DashMap 也要保持 PagedResult 形状，将来落盘 Handler/前端零改动）。
- **cancel_thinking（POST /agents/{id}/cancel-thinking）**：Handler 只做权限校验，调 RuntimeDomain.awakening().cancel_think(ctx, agent_id) → StateManager.cancel_think()（只做 Arc<AtomicBool>.store(true) + 返回当前 think_runtime 是否 Some 的 was_thinking）。严格禁止 cancel 路径上的任何 await 阻塞、任何 DAL/DAO 事件发布。事件由 think_loop 下一轮命中 UserCancelPolicy 后统一 publish(AgentAwakeEvent exit_reason=user_cancel)。
- **DTO 单一事实源**：所有结构体定义在 common/src/api/runtime.rs（RuntimeStatusRequest/RuntimeStatusResponse/RuntimeListRequest/RuntimeListResponse/RuntimeListItem/CancelThinkingResponse/ThinkRuntimeSnapshotDTO），禁止前端/handler 本地镜像；禁止裸响应（CancelThinkingResponse 即使只有 success/was_thinking 两字段也结构体化，符合 AGENTS.md §4.11 API 协议规范）。

**章节来源**
- [src/service/domain/runtime/mod.rs:248-399](src/service/domain/runtime/mod.rs#L248-L399)
- [common/src/api/runtime.rs](common/src/api/runtime.rs)
- [src/handlers/hr/agent/runtime_status.rs](src/handlers/hr/agent/runtime_status.rs)
- [src/handlers/hr/agent/runtime_list.rs](src/handlers/hr/agent/runtime_list.rs)
- [src/handlers/hr/agent/cancel_thinking.rs](src/handlers/hr/agent/cancel_thinking.rs)
- [src/pkg/agent_runtime_state.rs:31-157](src/pkg/agent_runtime_state.rs#L31-L157)
- [src/pkg/policy/builtin.rs:Ln-Lm](src/pkg/policy/builtin.rs#L1-L180)（UserCancelPolicy 实现）
- [src/models/events/think_round.rs](src/models/events/think_round.rs)

### 轨迹查询领域编排（think-traces / memory-traces）
- **统一作用域门闩**：`think_trace_query.rs` 与 `memory_trace_query.rs` 共享同一套判定模型——`TraceScopeFields` 描述本次查询的 agent_id/project_id/task_id/limit/max_limit/allow_project/noun，`with_context_fields` 按调用者身份收敛作用域，`with_context_scope` 只是带默认值的薄包装。
- **User 调用**：Admin / SuperAdmin 可以不带作用域做全量视图；普通组织成员必须显式给出 `agent_id`（think 额外允许 `project_id`，`allow_project=true`），否则 400。`project_id` 在 memory 链路上被显式忽略（`allow_project=false`）。
- **Agent / System 调用**：必须以 RequestContext 自带作用域为准（上下文 agent/project/task），若入参声明了与上下文不同的作用域则直接拒绝（`ensure_scope_does_not_conflict`），保持 fail-closed。
- **limit 校验**：`ensure_limit` 统一比对 `max_limit`，think / memory 均为 `MAX_*_TRACE_QUERY_LIMIT = 100`，超限 bad_request；未传则回落到各链路默认值（think 20 / memory 20）。
- **调用链**：Handler 只做 DTO → Query 转换；Domain 只做作用域门闩；think 轨迹直接读 `runtime/think_trace.rs` 的 JSONL 扫描器，memory 轨迹经 `dal/memory/trace.rs` 透传到 `dao/memory/sqlite/trace.rs`。HTTP 路由为 `GET /agents/think-traces`、`GET /agents/memory-traces`、`GET /agents/memory-traces/{trace_id}`，静态段全部排在 `/agents/{id}` 参数路由之前。
- **前端消费**：Agent 详情「🧭 轨迹」Tab 使用 `AgentTracePanel`——左侧按 `PAGE_SIZE=20` 分页拉 `query_think_traces`，右侧上段按 `run_id`（= MemoryTrace.id）回查记忆详情，下段渲染 `ThinkRoundsTimeline`；仅 awaken / settle / compact 三类场景存在记忆条目。

```mermaid
sequenceDiagram
participant H as "Handler"
participant D as "Domain trace_query"
participant P as "runtime/think_trace.rs"
participant DAL as "dal/memory/trace.rs"
participant DAO as "dao/memory/sqlite/trace.rs"
H->>D : "query_think_traces(ctx, ThinkTraceQuery)"
D->>D : "with_context_scope(allow_project=true)"
D->>P : "think_trace::query"
P-->>D : "PagedResult<ThinkTraceEntry>（含 rounds/routes）"
H->>D : "query_memory_traces(ctx, MemoryTraceQuery)"
D->>D : "with_context_scope(allow_project=false)"
D->>DAL : "query_traces"
DAL->>DAO : "query_traces_at"
DAO-->>D : "PagedResult<MemoryTrace>"
```

图表来源
- [think_trace_query.rs:35-159](src/service/domain/runtime/think_trace_query.rs#L35-L159)
- [memory_trace_query.rs:15-33](src/service/domain/runtime/memory_trace_query.rs#L15-L33)
- [think_trace.rs](src/service/domain/runtime/think_trace.rs)
- [dal/memory/trace.rs:11-26](src/service/dal/memory/trace.rs#L11-L26)
- [agent_trace_panel.rs:24-120](frontend/src/components/chat/agent_trace_panel.rs#L24-L120)

章节来源
- [query_think_traces.rs:27-108](src/handlers/hr/agent/query_think_traces.rs#L27-L108)
- [query_memory_traces.rs:31-108](src/handlers/hr/agent/query_memory_traces.rs#L31-L108)
- [think_trace_query.rs:35-159](src/service/domain/runtime/think_trace_query.rs#L35-L159)
- [memory_trace_query.rs:15-33](src/service/domain/runtime/memory_trace_query.rs#L15-L33)
- [src/router.rs:654-668](src/router.rs#L654-L668)

### 记忆管理（RuntimeMemory）
- 最近短期记忆：get_recent_context 通过 DAL 查询 ShortTerm 记忆，限制条数用于 prompt 历史注入。
- 思考 Trace 写入：write_thinking_trace 统一补全 log_id/user_id/organization_id/task_id 后写入，并返回 Memory。
- 公开查询：search/query/recommend_seed_nodes/create/update/delete/traverse_graph 全部透传至 DAL。

```mermaid
classDiagram
class RuntimeMemory {
+get_recent_context(ctx, agent_id, limit) Vec~Memory~
+write_thinking_trace(ctx, trace) Memory
+search(ctx, search) Vec~Memory~
+query(ctx, query) Vec~Memory~
+recommend_seed_nodes(ctx, agent_id, topic, limit) SeedNodeRecommendationResult
+create(ctx, params) Vec~Memory~
+update(ctx, memory) Memory
+delete(ctx, memory) void
+traverse_graph(ctx, seed_node_ids, max_depth, max_breadth, strategy) Vec~Memory~
}
```

图表来源
- [src/service/domain/runtime/memory.rs:10-119](src/service/domain/runtime/memory.rs#L10-L119)

章节来源
- [src/service/domain/runtime/memory.rs:10-119](src/service/domain/runtime/memory.rs#L10-L119)

### 工具执行（RuntimeToolExecution）
- 协议路由：根据 ToolProtocol 选择 McpToolDal 或通用 ToolDal 执行。
- 授权校验：call_manual_tool_for_agent 校验工具绑定、ControlMode=Manual、以及 neural/installed_tags 过滤。
- 错误映射：MCP 错误规范化提示，Builtin/Http 脱敏底层细节，保留 field/source 信息。
- 追踪查询：基于 ToolCallLogger 提供列表与按 call_id 查询，且受 RequestContext 作用域约束。

```mermaid
sequenceDiagram
participant Client as "调用方"
participant RTE as "RuntimeToolExecution"
participant TDL as "ToolDal"
participant MDL as "McpToolDal"
participant LOG as "ToolCallLogger"
Client->>RTE : call_tool_by_id(tool_id, args)
RTE->>TDL : get_by_id(tool_id)
alt 找到工具
RTE->>RTE : ensure_tool_enabled(status)
alt protocol == Mcp
RTE->>MDL : call_tool(tool, args)
else Builtin/Http
RTE->>TDL : call_tool(tool, args)
end
MDL-->>RTE : (value, entry) or Error
TDL-->>RTE : (value, entry) or Error
RTE->>LOG : 记录/查询(可选)
RTE-->>Client : ToolExecutionResult
else 未找到
RTE-->>Client : Error
end
```

图表来源
- [src/service/domain/runtime/tool_execution.rs:12-186](src/service/domain/runtime/tool_execution.rs#L12-L186)

章节来源
- [src/service/domain/runtime/tool_execution.rs:12-186](src/service/domain/runtime/tool_execution.rs#L12-L186)

### 忙闲保护与状态管理（BusyGuard + AgentRuntimeStateManager）
- BusyGuard：RAII 守卫，Drop 时调用 set_idle，避免异常路径导致状态泄漏。
- AgentRuntimeStateManager：内存态管理，支持 set_idle/set_resting/set_busy/try_set_busy；try_set_busy 解决 TOCTOU 竞态，防止同一 Agent 被并发唤醒。
- 状态事件：状态变更通过 AOP 同步发布 AgentStateEvent，供监控与前端展示。

```mermaid
stateDiagram-v2
[*] --> Idle
Idle --> Busy : "set_busy(message_id)"
Idle --> Resting : "set_resting()"
Busy --> Idle : "BusyGuard.drop -> set_idle()"
Resting --> Idle : "BusyGuard.drop -> set_idle()"
```

图表来源
- [src/service/domain/runtime/busy_guard.rs:1-33](src/service/domain/runtime/busy_guard.rs#L1-L33)
- [src/pkg/agent_runtime_state.rs:51-107](src/pkg/agent_runtime_state.rs#L51-L107)

章节来源
- [src/service/domain/runtime/busy_guard.rs:1-33](src/service/domain/runtime/busy_guard.rs#L1-L33)
- [src/pkg/agent_runtime_state.rs:31-157](src/pkg/agent_runtime_state.rs#L31-L157)

## 依赖关系分析
- RuntimeDomainImpl 组合多个 DAL：BrainDal、ToolDal、McpToolDal、AgentDal、CodexAgentDal、A2aAgentDal，并通过 ToolCallLogger 进行追踪。
- awakening 依赖 memory、brain_dal、tool_dal/mcp_tool_dal 完成思考与工具调用。
- tool_execution 依赖 tool_dal/mcp_tool_dal 与 tool_call_logger。
- 状态管理通过 pkg/agent_runtime_state 全局单例，所有唤醒/沉睡流程共享。

```mermaid
graph LR
RD["RuntimeDomainImpl"] --> BD["BrainDal"]
RD --> TD["ToolDal"]
RD --> MTD["McpToolDal"]
RD --> AD["AgentDal"]
RD --> CAD["CodexAgentDal"]
RD --> RAD["A2aAgentDal"]
RD --> TCL["ToolCallLogger"]
AW["awakening"] --> RD
TE["tool_execution"] --> RD
RM["memory"] --> RD
AG["AgentRuntimeStateManager"] --> AW
AG --> TE
```

图表来源
- [src/service/domain/runtime/mod.rs:248-399](src/service/domain/runtime/mod.rs#L248-L399)
- [src/service/domain/runtime/awakening.rs:151-363](src/service/domain/runtime/awakening.rs#L151-L363)
- [src/service/domain/runtime/tool_execution.rs:12-186](src/service/domain/runtime/tool_execution.rs#L12-L186)
- [src/pkg/agent_runtime_state.rs:31-157](src/pkg/agent_runtime_state.rs#L31-L157)

章节来源
- [src/service/domain/runtime/mod.rs:248-399](src/service/domain/runtime/mod.rs#L248-L399)

## 性能与稳定性
- 超时与轮次保护：think loop 内置 300s 超时与最大轮次限制，避免长尾任务拖垮服务。
- 上下文压缩：input_tokens 达到阈值即就地压缩当前对话，降低后续轮次的上下文压力，提升吞吐。
- 并发安全：try_set_busy 原子尝试设置 Busy，避免同一 Agent 被重复唤醒；BusyGuard 确保状态回收。
- 错误隔离：工具执行失败不阻塞主流程（如总结失败仅告警），统计写入失败不影响业务返回。
- 事件解耦：AOP 事件同步转发但消费端异步处理，降低主链路延迟。

[本节为通用指导，无需特定文件引用]

## 故障排查指南
- Agent 永远 Busy：检查 awaken 中 set_busy 后是否有异常提前返回导致 BusyGuard 未释放；确认 BusyGuard 已正确构造（set_busy_with_think_runtime 之后立即构造，中间不能有任何可能提前 return 的语句）。
- Policy required_metrics 声明的 key 在 think_loop 构造 Metrics 时漏注入：新增 Policy 的 required_metrics() 有哪些 key，think_loop 开头 Metrics::new().with() 必须全部注入（即使是 0/false）；缺 key 不会导致运行时 panic，但会导致策略永不命中（比如 MaxRoundsPolicy 读不到"rounds"）。可以从 pkg/policy/tests.rs 的 required_metrics 声明完整性测试中反查漏注入。
- runtime-list count 与 list 数量不一致（分页显示错误）：确认 DAO/Domain 的 count(query) 和 list(query) 复用了**完全相同的 push_query_filters**；即使是内存态 DashMap 也要抽独立的过滤函数，count 与 list 都调用（禁止 count 单独写一套过滤逻辑）。
- 上下文溢出频繁：调整 ModelProvider 的 recommended_context_length 或 max_context_length，或优化 prompt 长度；可考虑把 ContextOverflowPolicy 从独立的 Or 策略升级为与 compact_context 的溢出阈值严格对齐（目前 run_think_loop 有独立溢出判断逻辑，后续可整合进策略引擎统一）。
- 工具执行失败：查看 tool_execution 的错误映射逻辑，区分 MCP 超时/服务器不可用/工具禁用等情况；核对 ControlMode 与标签过滤。
- 统计缺失：确认 AOP 事件发布成功，消费者正常注册；若统计写入失败，关注警告日志但不影响业务。
- 轨迹列表为空或 400：先用调用者身份判断——普通组织成员不带 `agent_id` 一定 400（不是空列表）；Agent/System 调用若入参作用域与上下文不一致也会被拒绝，应改为使用上下文作用域或不传；确认 JSONL 目录分别为 `agents/{agent_id}/think_trace/` 与 `agents/{agent_id}/memory/`，且查询时间区间单位是秒。
- 轨迹分页顺序抖动：think 按 `created_at desc, run_id desc`、memory 按 `created_at desc, id desc`；同一秒内的并列必须依赖第二排序键，前端翻页时不要自行重排。

章节来源
- [src/service/domain/runtime/busy_guard.rs:1-33](src/service/domain/runtime/busy_guard.rs#L1-L33)
- [src/service/domain/runtime/think_trace_query.rs:35-159](src/service/domain/runtime/think_trace_query.rs#L35-L159)
- [src/service/domain/runtime/awakening.rs:151-363](src/service/domain/runtime/awakening.rs#L151-L363)
- [src/service/domain/runtime/tool_execution.rs:188-219](src/service/domain/runtime/tool_execution.rs#L188-L219)
- [src/consumer/agent_loop_consumer.rs:26-96](src/consumer/agent_loop_consumer.rs#L26-L96)

## 结论
Runtime 领域通过清晰的 trait 抽象与 DAL 组合，实现了 Agent 唤醒、记忆沉淀、工具执行与状态保护的完整编排。think loop 的超时、轮次与上下文压缩机制保障了在高负载下的稳定性；BusyGuard 与 try_set_busy 解决了并发与状态泄漏问题；AOP 事件将可观测性融入主线流程。整体设计兼顾了高性能与可维护性，便于后续扩展更多 Agent 类型与工具协议。

[本节为总结性内容，无需特定文件引用]

## 附录：编排示例

### 示例一：Agent 唤醒流程
- 步骤要点：
  - 设置 Busy，构造 MemoryTrace 获取 trace_id。
  - 读取近期短期记忆，构建 Prompt（系统/技能/历史/业务上下文）。
  - 执行 think loop，处理 Final/ToolCall/ContextOverflow/MaxRoundsExceeded。
  - 写入思考 Trace，发布 AgentLoopEvent 与 ThinkRoundEvent。
  - 正常完成后触发总结写入短期记忆。

```mermaid
sequenceDiagram
participant C as "调用方"
participant A as "RuntimeAwakening"
participant M as "RuntimeMemory"
participant B as "BrainDal"
participant E as "AOP"
C->>A : awaken(ctx, agent, message, options)
A->>M : get_recent_context(...)
A->>B : think(prompt, tools)
B-->>A : Final/ToolCall/Overflow/MaxRounds
A->>E : publish(ThinkRoundEvent)
A->>M : write_thinking_trace(trace)
A->>E : publish(AgentLoopEvent finished)
A-->>C : AwakeningResult
```

图表来源
- [src/service/domain/runtime/awakening.rs:415-748](src/service/domain/runtime/awakening.rs#L415-L748)
- [src/service/domain/runtime/memory.rs:14-67](src/service/domain/runtime/memory.rs#L14-L67)
- [src/consumer/agent_loop_consumer.rs:26-96](src/consumer/agent_loop_consumer.rs#L26-L96)

章节来源
- [src/service/domain/runtime/awakening.rs:415-748](src/service/domain/runtime/awakening.rs#L415-L748)

### 示例二：记忆检索优化
- 使用 get_recent_context 限制条数，减少 prompt 体积。
- 通过 search/query 精准检索相关片段，避免全量加载。
- 知识图谱遍历 traverse_graph 以种子节点出发，按需扩展深度与宽度。

章节来源
- [src/service/domain/runtime/memory.rs:14-119](src/service/domain/runtime/memory.rs#L14-L119)

### 示例三：工具执行监控
- 工具执行前校验启用状态与控制模式。
- 错误映射规范化，便于定位 MCP/HTTP 问题。
- 通过 ToolCallLogger 查询调用轨迹，结合 RequestContext 作用域限制访问范围。

章节来源
- [src/service/domain/runtime/tool_execution.rs:12-186](src/service/domain/runtime/tool_execution.rs#L12-L186)

### 本文关联的三类文档（四类互引闭环，Batch11 精确对齐）
#### ① Design 决策快照
- [intent_aware_two_stage_awaken_design.md](docs/modules/02-Agent运行时/A-设计/intent_aware_two_stage_awaken_design.md) — Runtime 两阶段编排总纲：RuntimeDomain::analyze_input_intent 独立可调用 trait + awaken 内部 Phase1/Phase2 数据流边界
#### ② Plan 落地快照
- [唤醒上下文与睡眠约束.md](docs/modules/02-Agent运行时/B-落地方案/唤醒上下文与睡眠约束.md) — ThinkingOptions scene 分发 + awaken/sleep_and_settle 签名统一
#### ④ RAG 原子知识卡
- [Intent 感知两阶段唤醒：IntentAnalyze Phase1 七字段意图分析 + 6 级 JSON 降级兜底 + Awaken Phase2 正式执行串联](docs/modules/02-Agent运行时/C-知识/Intent 感知两阶段唤醒：IntentAnalyze Phase1 七字段意图分析 + 6 级 JSON 降级兜底 + Awaken Phase2 正式执行串联/Intent 感知两阶段唤醒：IntentAnalyze Phase1 七字段意图分析 + 6 级 JSON 降级兜底 + Awaken Phase2 正式执行串联.md) — §2 RuntimeDomain trait 方法签名表 + §3 数据流（Phase1/1.5/2 三步串联 + Prompt 仅供参考原则）
