---
kind: rag_card
name: 策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层 + PolicyAction 动作上浮 + Shell 拦截层
category: pkg层基础设施
scope:
- src/pkg/policy/**
- src/pkg/tool_registry/shell_policy.rs
- src/service/domain/runtime/think_loop.rs
- src/service/domain/runtime/types.rs
source_files:
- src/pkg/policy/mod.rs#L17-L442
- src/pkg/policy/builtin_scripts.rs
- src/pkg/policy/script_registry.rs
- src/pkg/policy/script.rs
- src/pkg/policy/builtin.rs#L1-L361
- src/pkg/policy/tests.rs#L1-L618
- src/pkg/tool_registry/shell_policy.rs#L1-L359
- src/service/domain/runtime/think_loop_policy_rules.rs
- src/service/domain/runtime/think_loop.rs#L16-L230
- src/service/dal/policy.rs
- src/service/domain/system/policy_config.rs
- docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md
- docs/modules/02-Agent运行时/C-知识/运行时领域.md
- docs/modules/02-Agent运行时/C-知识/策略引擎与 Shell 拦截层.md
- docs/modules/06-工具与技能/C-知识/Shell执行工具.md
- docs/modules/06-工具与技能/C-知识/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行.md：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行.md
- docs/modules/10-异步基建(AOP)/C-知识/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发.md：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发.md
---

# 策略引擎框架（通用判断引擎 + Shell 拦截层落地）

> **⚠️ 部分内容已随图引擎下线作废（2026-12-29）**：本文涉及 `pkg/think_path` / `think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph` 的描述属旧编排层，已于 commit `03f57681` 整批删除。现行实现见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](<docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md>)（相对路径按当前文件层级调整）。原文保留作历史留档。


> 📌 视角声明（AGENTS §2.1.3 Level 3 互补视角平行卡）：本卡与 [Shell 工具全链路](docs/modules/06-工具与技能/C-知识/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行.md) + [唤醒前置门闩与依赖补发闭环](docs/modules/10-异步基建(AOP)/C-知识/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发.md) 构成「策略引擎领域落地」的互补视角；按 AGENTS §2.1.3 Level 3 保留平行卡。本卡讲引擎本体 + think_loop / Shell 两处落地，消费侧唤醒门闩见兄弟卡。

## §1 概述

策略引擎是 pkg 层纯框架（不感知业务语义），核心三件套：**Policy trait**（基础判断单元，`evaluate` 返回命中策略 id 列表）、**Metrics**（HashMap 封装的运行时算子集，think_loop / shell_policy 各自构造注入）、**policy_set! 声明宏**（消除 `Box::new` 样板，支持纯 OR / 纯 AND / 混合模式）。引擎级 **PolicyAction** 三值枚举（Deny/Confirm/Audit）仍是动作词汇：PolicyGroup 可自动上浮首个命中策略的动作；业务侧也可忽略 action 按命中 id 映射。

⚠️ **内部判定已全部脚本化（2026-12-08）**：策略配置中心 `policy_sets`（`kind='script'`，`body` 存源码）是唯一权威。`src/pkg/policy/builtin_scripts.rs` 只是 6 份脚本 seed 初始版本的唯一代码副本，脚本名统一 `builtin.` 前缀：`builtin.think_exit.script` / `builtin.shell_policy.script` / `builtin.wake_gate.script` / `builtin.message_route.script` / `builtin.compaction.script` / `builtin.collaboration_pressure.script`。启动时 `PolicyDal::seed_builtin` 补缺失并升级未手改的系统脚本（`created_by='system'` 且 `updated_by IS NULL`），随后 `reload_script_registry` 全量编译进进程注册表；save / disable 后重载。引擎按名取用，**没有静态规则表 / 代码常量兜底，也没有旧规则集兼容路径**。

两轮集成闭环：
1. **think_loop 脚本化**：`load_exit_script` 从 `policy_sets` 读 `builtin.think_exit.script`，`build_script_exit_policy` 经 ScriptPolicy 接回 Policy；Final 与工具调用**统一经 `policy_exit` 裁决**，脚本返回命中 id（user_cancel → final_answer → context_overflow → max_rounds → timeout → no_progress → token_budget → llm_error_budget），Rust 只注入 Metrics / `cfg.*` / `user_cancel` / `no_progress` 事实。错误路径（brain_dal think 失败）也过同一脚本。
2. **Shell 拦截层落地**：Rust 预计算事实（scope / 正则 / 子命令扫描）→ `builtin.shell_policy.script` 只做优先级裁决 → 输出 `#{action, rule, reason, audits}`；脚本缺失 / 运行错误 / 非法 action 一律 fail-closed（Deny）。两条执行通道（shell_exec / shell_tool）复用同一个 `shell_policy::evaluate`。

## §2 关键文件路径表格

| 文件 | 角色 | 关键结构/宏/入口 |
|------|------|----------------|
| [src/pkg/policy/mod.rs](src/pkg/policy/mod.rs) | 策略引擎核心 | `Policy` trait（id/name/condition_desc/required_metrics/evaluate/is_triggered/action）；`PolicyAction`（Deny/Confirm/Audit + is_blocking/reason 辅助）；`Metrics`（HashMap 封装 with/get_u64/get_bool/get_f64/get_str/get_str_list）；`PolicyGroup`（自身实现 Policy，And/Or 嵌套 + 自动聚合 action）；`PolicyBuilder` with_policy + build/or；`policy_set!` 宏（纯 OR / 纯 AND / 混合模式三层 DSL） |
| [src/pkg/policy/builtin.rs](src/pkg/policy/builtin.rs) | 内置策略 / 判据适配器（10 个） | `MaxRoundsPolicy`（id=max_rounds）、`TimeoutPolicy`（id=timeout）、`ContextOverflowPolicy`（id=context_overflow，threshold=0 恒不命中）、`UserCancelPolicy`（Arc<AtomicBool>，id=user_cancel）、`TokenBudgetPolicy`（id=token_budget，budget=0 恒不命中）、`FinalAnswerPolicy`（id=final_answer）、`ConsecutiveLlmErrorsPolicy`（id=llm_error_budget）、`NoProgressPolicy`（id=no_progress）、`ThresholdPolicy` / `FieldEqualsPolicy`（通用构造器）。think_loop 的退出裁决已改由脚本执行，这些策略保留为事实 / Judgement 适配器 |
| [src/pkg/policy/builtin_scripts.rs](src/pkg/policy/builtin_scripts.rs) | 6 份内置策略脚本源码 | 唯一代码副本：`builtin.think_exit.script` / `builtin.shell_policy.script` / `builtin.wake_gate.script` / `builtin.message_route.script` / `builtin.compaction.script` / `builtin.collaboration_pressure.script`；文件头注释即脚本输入 / 输出契约 |
| [src/pkg/policy/script_registry.rs](src/pkg/policy/script_registry.rs) | 进程级脚本注册表 | `install_source` / `get(name)` / `replace_from_sources`；`evaluate(name, facts)` 跑 `fn evaluate`，未装载直接报错；全量替换丢弃停用资产 |
| [src/pkg/policy/tests.rs](src/pkg/policy/tests.rs) | 策略引擎单元测试 | 三档覆盖：PolicyAction 动作测试（默认 None 向后兼容、Or 组首个 Some 上浮、And 组全部命中才上浮、is_blocking/reason 辅助）；policy_set! 宏 DSL 测试（纯 OR / 纯 AND / 混合模式平铺+子组 / 多子组 / AND 子组嵌套）；内置策略各自的命中/未命中/禁用条件测试 + PolicyGroup/PolicyBuilder 组合测试 |
| [src/pkg/tool_registry/shell_policy.rs](src/pkg/tool_registry/shell_policy.rs) | Shell 拦截适配层 | `facts_of`（Rust 预计算 `shell.catastrophic` / `outside_allowed` / `identity_boundary` / `destructive_fs` / `git_mutating` / `git_commit`）+ `script_registry::evaluate("builtin.shell_policy.script")` + 非法输出 fail-closed；`ShellRulePolicy` / `RULE_META` 仅保留规则幂等元数据 |
| [src/service/domain/runtime/think_loop_policy_rules.rs](src/service/domain/runtime/think_loop_policy_rules.rs) | 退出裁决脚本装载 | `load_exit_script`（DB 缺失 / kind 不对 / 编译失败直接报错）+ `build_script_exit_policy`（ScriptPolicy + CancelFactProvider + no_progress Judgement + `cfg.*` 事实）；不做代码常量 / 规则集回退 |
| [src/service/domain/runtime/think_loop.rs](src/service/domain/runtime/think_loop.rs) | think_loop 驱动循环 | `round_metrics`（统一构造器）；`policy_exit`（统一退出裁决点，Final 和工具调用都经此）；`map_triggered_to_result`（按脚本返回顺序映射为 ThinkLoopResult）；错误路径（brain_dal think 失败 → 计入 llm_consecutive_errors → 脚本 evaluate → 预算内重试，预算耗尽传播错误）；疲劳提示（连续 8 轮工具调用注入 System 提醒，只注入一次） |
| [src/service/dal/policy.rs](src/service/dal/policy.rs) + [src/service/domain/system/policy_config.rs](src/service/domain/system/policy_config.rs) | 策略资产写侧 / 装载 | `seed_builtin` 补缺失 + 升级未手改的系统脚本；`reload_script_registry` 启动全量装载；save / disable 后重载脚本注册表 |
| 【Design】thinking_task_policy_engine_design.md | 决策背景 | 引擎不感知业务语义的设计哲学、PolicyAction 引入时向后兼容的决策 |
| 【Wiki 长文】运行时领域.md | 系统化上下文 | [运行时领域](docs/modules/02-Agent运行时/C-知识/运行时领域.md) §5 详细组件分析 |
| 【Wiki 长文】策略引擎与 Shell 拦截层.md | 架构图 + Shell 拦截完整链路 | [策略引擎与 Shell 拦截层](docs/modules/02-Agent运行时/C-知识/策略引擎与 Shell 拦截层.md) |
| 【兄弟卡】Shell 工具全链路 | Shell 工具注册 + 拦截 + 执行完整链路 | [Shell 工具全链路](docs/modules/06-工具与技能/C-知识/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行.md) |

## §3 架构约定

1. **Policy 是纯判断框架，不感知业务 action**：禁止在 Policy 实现里直接调用 DAO/DAL/Domain；所有外部输入通过 Metrics.with(...) 注入，Policy 只读 Metrics。
2. **PolicyGroup 自身是 Policy（组合模式）**：And 要求全部子策略命中才命中（且合并 hit ids），Or 只要任一命中就收集全部子策略命中；嵌套深度不限。PolicyGroup.action 自动上浮：And 全部命中时取首个 Some，Or 按声明顺序取「首个命中且携带动作」的策略。
3. **action() 默认 None，向后兼容**：Policy trait 级 action() 返回 None = 不携带动作，业务侧按命中 id 自行映射（think_loop 走这条）；ScriptPolicy 也返回命中 id，shell 等脚本裁决的动作由适配层翻译成 PolicyAction。PolicyAction.is_blocking() 判断是否需要短路执行。
4. **policy_set! 宏支持三层 DSL**：① 纯 OR `policy_set! { OR { A(), B() } }` ② 纯 AND `policy_set! { AND { A(), B() } }` ③ 混合模式——平铺策略参与外层 AND，OR/AND {} 子组内部按指定关系。消除手工 `Box::new` 样板。
5. **think_loop 统一评估点**：`builtin.think_exit.script` 是退出判据的单一真相（`final_answer` 命中 → ThinkLoopResult::Final），工具调用轮 + 错误路径 + Final 轮，三条路径**全部经 `policy_exit` → `evaluate`**。这是架构级收敛，杜绝「某条退出路径忘了过策略」的遗漏。
6. **Shell 拦截层 = 事实预计算 + 脚本裁决**：Rust 只做沙箱算不了的量（路径边界 / 正则 / 子命令扫描）并整理成 bool 事实；`builtin.shell_policy.script` 按声明顺序返回动作，Rust 翻译成 PolicyAction 并短路。脚本缺失 / 运行错误 / 非法 action 一律 fail-closed。shell_exec 和 shell_tool 两条执行链路复用同一个 evaluate。
7. **Metrics 与 required_metrics 配对**：Policy.required_metrics() 返回的 key，调用方构造 Metrics 时必须全部 with 注入（即使 0 / false）。
8. **NoProgressPolicy 数据源严格走 ToolPo.config**：从 agent.tools() 遍历读取每个工具的 po.config_no_progress_max_calls()，只收集配置了该键的工具进入限制表；未配置的工具不参与限制（代码执行类高频工具天然免疫）。
9. **think_loop 疲劳提示只注入一次**：连续 8 轮全是工具调用时注入 System 提醒（TOOL_NUDGE_AFTER_CONSECUTIVE_ROUNDS=8），使用 nudge_injected 标志防重注入。

## §4 硬约束（红线，违反即打回）

1. ❌ **禁止 Policy 实现持有 &mut self**：Policy 必须是无状态纯判断（&self），所有可变状态放到 Metrics / 调用方上下文（如 AgentThinkRuntime.cancel_flag）。Policy 可跨线程/跨轮次复用，不允许内部 mut。
2. ❌ **禁止在脚本之外散落判定**：think_loop 退出判据只在 `builtin.think_exit.script`，shell 规则只在 `builtin.shell_policy.script`，门闩 / 路由 / 压缩 / 协作压力同理；Rust 只准做事实预计算与输出翻译。新增判据改策略配置中心脚本，禁止在 evaluate / consumer 里手工加 if/else 规则。
3. ✅ **新增判据流程**：① 在 `builtin_scripts.rs` 更新 seed 脚本（或直接在策略配置中心改脚本，DB 优先）→ ② 需要新事实时补 Rust 预计算并写进脚本契约注释 → ③ 同步测试。新增脚本必须使用 `builtin.` 前缀，避免被反射技能覆盖。
4. ✅ **Policy.evaluate 未命中 = Vec::new()**：命中 = 所有参与命中的子策略 id 列表（And 全部子策略 id / Or 所有命中子策略 id / 单策略只含自己的 id）。这是下游 map_triggered_to_result 的分派基础。
5. ✅ **测试强约束**：每个 Policy 至少 3 个测试（命中/未命中/禁用条件）；PolicyAction 覆写至少 2 个测试（默认 None 向后兼容 / 携带动作时的短路）；policy_set! 宏 DSL 每种模式至少 1 个测试。
6. ✅ **Shell 拦截层与 shell_exec 同策略管线**：shell_exec 和 shell_tool 两条执行链路必须调用同一个 shell_policy::evaluate；禁止 shell_tool 绕开 shell_policy 自己做拦截检查。env 注入（AI_ORZ_TASK_ID / AI_ORZ_AGENT_ID）也必须两条链路都走。
7. ❌ **禁止在 policy_set! 里写业务自定义逻辑**：policy_set! 只允许组合内置策略；业务自定义判断必须先在 Metrics 构造阶段注入算子（with("custom_flag", true)），再包装成独立 Policy 结构体。
8. ✅ **声明顺序即优先级**：脚本内 if 声明顺序就是命中优先级；think_loop 的 `map_triggered_to_result` 按脚本返回的 id 顺序取首个可分派的。如果「A 与 B 都命中时 A 胜出」，把 A 的分支放在 B 前面。

---

## §5 历史演进（变更摘要）

- **【2026-12-08 内部判定全部脚本化】**：6 份内置脚本（`builtin.think_exit.script` / `builtin.shell_policy.script` / `builtin.wake_gate.script` / `builtin.message_route.script` / `builtin.compaction.script` / `builtin.collaboration_pressure.script`）以 `policy_sets`（`kind='script'`）为唯一权威，`builtin_scripts.rs` 只是 seed 初始版本；启动补缺失 + 升级未手改的系统脚本，写后全量重载。静态规则表、代码常量与旧规则集兼容路径**全部移除**（脚本名统一 `builtin.` 前缀，有意与旧规则集记录不同名，避免同名挡住 seed）。
- **原始设计（thinking_task_policy_engine_design.md）**：Policy trait + PolicyGroup + PolicyBuilder 基础框架，think_loop 每轮 evaluate → 映射 ThinkLoopResult。
- **action() 可选动作（历史）**：PolicyAction 三值枚举 + trait action() 默认 None + PolicyGroup 自动上浮首个命中动作。该能力仍保留给 Rust 侧策略组合；Shell 已改为脚本直接返回 action 字符串，由 Rust 翻译成 PolicyAction。
- **think_loop 全策略化（历史，已被脚本化取代）**：原按场景装配统一 OR 组的入口已移除，改由 `load_exit_script` + `build_script_exit_policy` 从 DB 读脚本；Final 和工具调用仍统一经 policy_exit。
- **Shell 拦截层（历史，已被脚本化取代）**：原 `ShellRulePolicy` + 静态规则表已移除，判定移入 `builtin.shell_policy.script`；shell_exec 与 shell_tool 仍复用同一 evaluate。
- **【已移除 2026-09-07】PolicyMixed 硬软分层**：旧版策略引擎有 PolicyMixed { hard: PolicyGroup, soft: PolicyGroup } 双层 evaluate，hard_hit 强制退出 / soft_hit 只写日志。本轮迭代简化为单一 Or 组 + 统一 policy_exit，不再分层。**现存代码中 mixed.rs 已不存在**，本卡不再引用旧 Plan。
- **【已移除 2026-09-07】policy_set! 场景 DSL**：旧版有 `policy_set!(Scene::Awaken => [...])` DSL 按 ThinkingScene 变体分 arm；该按场景装配入口与对应统一 OR 组装配函数均已移除。
- **【已移除 2026-09-07】TokenCostPolicy**：替换为 TokenBudgetPolicy（budget=0 语义：未启用），id=token_budget（而非 token_cost）。
