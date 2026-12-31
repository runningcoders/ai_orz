# 策略引擎与 Shell 拦截层

> **⚠️ 部分内容已随图引擎下线作废（2026-12-29）**：本文涉及 `pkg/think_path` / `think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph` 的描述属旧编排层，已于 commit `03f57681` 整批删除。现行实现见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](<docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md>)（相对路径按当前文件层级调整）。原文保留作历史留档。


<cite>
**本文引用的文件**
- [src/pkg/policy/mod.rs](src/pkg/policy/mod.rs) — Policy trait 完整定义 + PolicyAction 枚举 + PolicyGroup + PolicyBuilder + policy_set! 宏 + 决策分支 DecisionPolicy（默认骨架）
- [src/pkg/policy/builtin.rs](src/pkg/policy/builtin.rs) — 10 个内置策略 / 判据适配器：MaxRounds / Timeout / ContextOverflow / UserCancel / TokenBudget / FinalAnswer / ConsecutiveLlmErrors / NoProgress / Threshold / FieldEquals
- [src/pkg/policy/tests.rs](src/pkg/policy/tests.rs) — PolicyAction 动作测试 + policy_set! 宏 DSL 测试 + 内置策略组合测试
- [src/pkg/policy/decision/mod.rs](src/pkg/policy/decision/mod.rs) — 决策契约：DecisionRequest / QuestionSpec / DecisionValue / DecisionAnswers / Metrics（含 decisions 答案口）
- [src/pkg/policy/forms/mod.rs](src/pkg/policy/forms/mod.rs) — 四种决策形态实现类：RankPolicy / PickOnePolicy / ScorePolicy / PresencePolicy（+ Candidate）
- [src/service/dal/brain.rs](src/service/dal/brain.rs) — BrainDal::decide（唯一执行点：请求 → 协议 → 答案，永不 Err）
- [src/service/domain/runtime/thinking_strength.rs](src/service/domain/runtime/thinking_strength.rs) — `ScorePolicy` 的生产用例（思考强度相对偏移）
- [src/service/domain/runtime/legacy_awaken/memory_relevance.rs](src/service/domain/runtime/legacy_awaken/memory_relevance.rs) — RankPolicy 的第一个生产用例（检索结果精选）
- [src/pkg/policy/builtin_scripts.rs](src/pkg/policy/builtin_scripts.rs) — 6 份内置策略脚本源码的唯一代码副本（`builtin.think_exit.script` / `builtin.shell_policy.script` / `builtin.wake_gate.script` / `builtin.message_route.script` / `builtin.compaction.script` / `builtin.collaboration_pressure.script`）
- [src/pkg/policy/script_registry.rs](src/pkg/policy/script_registry.rs) — 进程级脚本注册表：启动装载、写后全量重载、引擎按名取用
- [src/service/dal/policy.rs](src/service/dal/policy.rs) — `seed_builtin`：启动补缺失 + 升级未手改的系统脚本（`created_by='system'` 且 `updated_by IS NULL`）
- [src/service/domain/system/policy_config.rs](src/service/domain/system/policy_config.rs) — `reload_script_registry` + save / disable 后重载脚本注册表
- [src/service/domain/runtime/think_loop_policy_rules.rs](src/service/domain/runtime/think_loop_policy_rules.rs) — `load_exit_script` / `build_script_exit_policy`：从 `policy_sets` 读 `builtin.think_exit.script` 并接回 Policy
- [src/pkg/tool_registry/shell_policy.rs](src/pkg/tool_registry/shell_policy.rs) — Shell 拦截适配层：Rust 预计算事实（scope 边界 / 正则 / 子命令扫描）+ 按名跑 `builtin.shell_policy.script` + 非法输出 fail-closed；`ShellRulePolicy` 仅保留规则幂等元数据
- [src/pkg/tool_registry/shell_exec.rs#L266-L342](src/pkg/tool_registry/shell_exec.rs#L266-L342) — shell_exec call 内 shell_policy::evaluate + env 注入
- [src/pkg/tool_registry/shell_tool.rs#L122-L178](src/pkg/tool_registry/shell_tool.rs#L122-L178) — shell_tool execute_shell_call 内 shell_policy::evaluate
- [src/service/domain/runtime/think_loop.rs#L16-L230](src/service/domain/runtime/think_loop.rs#L16-L230) — round_metrics / policy_exit / map_triggered_to_result
- [src/pkg/git_workspace.rs](src/pkg/git_workspace.rs) — ensure_workspace_repo + checkpoint_task_commit + commit-msg hook AI_ORZ_TASK_ID/AGENT_ID trailer

**关联 RAG 知识卡**
- [策略引擎 RAG 卡](docs/modules/02-Agent运行时/C-知识/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层/策略引擎：Policy trait + PolicyGroup 嵌套组合 + policy_set! 宏声明式写法 + PolicyAction 动作上浮 + Shell 拦截层.md) — 引擎框架 + 约束红线（**本卡为兄弟视角，策略引擎卡为 SSOT**）
- [Shell 工具全链路 RAG 卡](docs/modules/06-工具与技能/C-知识/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行/Shell 工具全链路：shell_tool 注册 + shell_policy 拦截 + shell_exec 执行.md) — shell_exec / shell_tool / shell_policy 三层架构
- [思考循环异常退出兜底总结 RAG 卡](docs/modules/02-Agent运行时/C-知识/思考循环异常退出兜底总结与错误上报结构化/思考循环异常退出兜底总结与错误上报结构化.md) — abort_summary 兜底路径
- [Agent 思考运行时 RAG 卡](docs/modules/02-Agent运行时/C-知识/Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报/Agent 思考运行时 AgentThinkRuntime：挂载清理取消与每轮快照上报.md) — think_runtime.cancel_flag 与 UserCancelPolicy 驱动

**关联 Wiki 长文**
- [运行时领域.md](docs/modules/02-Agent运行时/C-知识/运行时领域.md) — think_loop 所在的 Runtime Domain 全景
- [Shell执行工具.md](docs/modules/06-工具与技能/C-知识/Shell执行工具.md) — shell_exec 详细安全机制
- [策略引擎设计 Design 文档](docs/modules/02-Agent运行时/A-设计/thinking_task_policy_engine_design.md) — 引擎不感知业务语义的设计哲学

---

## 目录
1. [简介](#简介)
2. [项目结构](#项目结构)
3. [核心组件](#核心组件)
4. [架构总览](#架构总览)
5. [详细组件分析](#详细组件分析)
6. [依赖关系分析](#依赖关系分析)
7. [性能与并发](#性能与并发)
8. [故障排查指南](#故障排查指南)
9. [结论](#结论)
10. [附录：policy_set! 宏 DSL 速查](#附录policy_set-宏-dsl-速查)

## 简介

策略引擎是 pkg 层的通用判断框架（不感知业务语义），解决了两类控制逻辑硬编码分散的问题：

1. **think_loop 退出条件硬编码**（轮次上限/超时/上下文溢出/用户取消/LLM 重试预算）——抽象为 Policy trait + 统一 OR 组 + `policy_exit` 裁决点
2. **Shell 命令拦截硬编码**（scope 结构检查 + 危险命令匹配）——Rust 预计算事实，`builtin.shell_policy.script` 按名做优先级裁决

引擎核心四件套：
- **Policy trait**（`evaluate` 返回命中策略 id 列表，`action` 返回可选处置动作，默认 None 向后兼容）
- **Metrics**（HashMap 封装的运行时算子集，think_loop / shell_policy 各自构造注入）
- **policy_set! 声明宏**（消除 `Box::new` 样板，支持纯 OR / 纯 AND / 混合模式三层 DSL）
- **策略脚本**（`policy_sets.kind='script'`，按名取用；内部判定全部下沉到脚本）

内部策略判定已全部脚本化：策略配置中心 `policy_sets`（`kind='script'`，`body` 存源码）是唯一权威，`src/pkg/policy/builtin_scripts.rs` 只是 seed 初始版本的唯一代码副本。启动时 `PolicyDal::seed_builtin` 补缺失、升级未手改的系统脚本，随后 `reload_script_registry` 全量编译进注册表；配置 save / disable 后立即重载。引擎运行期只按脚本名取用，**不存在静态规则表 / 代码常量兜底，也没有旧规则集兼容路径**。

**可复用脚本片段**（`rule_fragments.kind='script'`，2026-12-08）：片段是纯函数库，`pkg/reflex/script::compile_module` 把它编译成 rhai 静态模块，再以 `register_static_module` 挂成命名空间，脚本里写 `命名空间::函数(...)` 调用。编译期与运行期都注册同一批模块（`ScriptProgram` 持有 `shared` 字段），所以片段表与脚本表必须同批装载（`script_registry::replace_from_sources(sets, fragments)`）。写入面是 4 个工具 `save_policy_fragment` / `list_policy_fragments` / `get_policy_fragment` / `disable_policy_fragment`（tags = `skill_management` + `policy`：前者进工具面，后者进 Reflex 场景白名单 ⇒ 复盘期可沉淀片段）；命名空间必须是合法 rhai 标识符，`builtin.` 前缀系统保留、工具侧只读。

两条写侧约定：**列表走真分页**（`PolicyDefDao::query_fragments`，SQL 里按 `kind` + 关键词过滤、`COUNT` 与 `LIST` 共用同一 WHERE，缺省 50 条）；**同名不同类型直接拒**（`Conflict`，DAL 用 `find_fragment` 含停用行比对 `kind`，不再让 `ON CONFLICT(name)` 把规则树片段静默改写成脚本）。`find_fragment` 同时服务审计回填——重新保存已停用片段不会重置 `created_at` / `created_by`。

`description` 是 Agent 唯一的检索面（`keyword` 只匹配 name / description 两列，没有语义检索），因此按「用途一句话 + 导出函数签名 + 中英文关键词」写，等价于可搜索的代码注释；片段约定是**只加函数、不改已签名**（rhai 编译期不解析命名空间，改签名只会在运行期炸），必须改就换新 name 再迁调用方、最后停用旧片段。

片段可调用 `mem_*`（宿主函数在运行期引擎上全局注册，静态模块内按全局作用域解析；`shared_module_can_call_host_memory` 覆盖），所以缓存 / 去重类公共库可行；但**除 `mem_*` 外不依赖宿主状态**，也不得引用其他片段命名空间——否则注册顺序就成了隐式依赖。

**基础库为什么不用官方 package**：`Engine::new()` 已内置 StandardPackage（数组 `map/filter/reduce/sort`、字符串 `split/contains/to_upper`、数学 `abs/min/max/sign`、`parse_int`、Map `keys/values`）；外部 package（`rhai-fs` / `rhai-rand` / `rhai-chrono` 等）要么需要 IO / 随机 / 时间、与沙箱冲突，要么引入新 crate 与构建期拉取。真正的缺口只有「安全取值 / 路径下钻 / 文本清洗 / 网格几何 / `mem_*` 包装」，因此做成 4 个内置片段（`src/pkg/policy/builtin_fragments.rs` → seed），而不是加依赖。行为由 `builtin_fragments_tests` 逐函数钉死，改实现必须先过这张契约表。

⚠️ 片段名就是 rhai 命名空间，**不能带点**：`builtin_value::dig(...)` 合法，`builtin.value::dig(...)` 会直接语法错误（点被当成属性访问）。所以策略资产用 `builtin.`、脚本片段用 `builtin_`，`validate_fragment_namespace` 两种前缀都拒写。

> ⚠️ rhai **不在编译期解析命名空间**：引用未注册（或已停用）的片段能编译通过，运行期才报 `Module not found` 并降级。因此「停用片段」与「改引用它的脚本」有顺序要求。


PolicyAction 三值枚举（Deny/Confirm/Audit）仍是引擎动作词汇；PolicyGroup 自动上浮首个命中动作的能力继续服务其它 Policy 组合，而 Shell / 门闩 / 路由 / 协作压力由脚本直接返回动作字符串，Rust 翻译成领域类型或 PolicyAction。

## 项目结构

```
pkg/policy/
├── mod.rs            Policy trait + PolicyAction + PolicyGroup + PolicyBuilder + policy_set! 宏 + DecisionPolicy
├── builtin_scripts.rs 6 份内置策略脚本源码（builtin.*.script）—— seed 初始版本的唯一代码副本
├── builtin_fragments.rs 内置脚本片段 = 脚本基础库（builtin_value / builtin_text / builtin_grid / builtin_cache）
├── script_registry.rs 进程级脚本注册表（编译缓存 / 按名取用 / 全量重载）
├── script.rs         ScriptPolicy：把脚本接回 Policy，负责 Facts 注入与输出翻译
├── builtin.rs        内置策略构造器（think_loop 的判据适配 / 通用阈值与字段全等）
├── decision/         决策契约（纯数据，只依赖 serde）
│   └── mod.rs        DecisionRequest / QuestionSpec / DecisionValue / DecisionAnswers / Metrics
├── forms/             四种决策形态实现类（业务只做两端映射）
│   └── mod.rs        RankPolicy / PickOnePolicy / ScorePolicy / PresencePolicy + Candidate
└── tests.rs          单测：PolicyAction 动作 / policy_set! 宏 DSL / 内置策略组合 / 决策骨架
pkg/tool_registry/
├── shell_policy.rs   Rust 预计算事实 + 按名跑 builtin.shell_policy.script + fail-closed
├── shell_exec.rs     shell_exec 内置工具（call 内 evaluate + env 注入）
└── shell_tool.rs     shell_tool 声明式工具（execute_shell_call 内 evaluate）
pkg/git_workspace.rs  Agent 工作区惰性 git init + commit-msg hook trailer + checkpoint 兜底提交
src/service/domain/runtime/
├── think_loop.rs     round_metrics / policy_exit / map_triggered_to_result
├── think_loop_policy_rules.rs load_exit_script（从 DB 读脚本）/ build_script_exit_policy
└── awakening.rs      调用 run_think_loop，传递 policy 参数
src/service/domain/system/
└── policy_config.rs  seed 编排 + reload_script_registry（写后重载）
```

## 核心组件

| 组件 | 位置 | 职责 |
|------|------|------|
| Policy trait | src/pkg/policy/mod.rs#L52-L83 | 基础判断单元；id/name/condition_desc/required_metrics/evaluate/is_triggered/action；action 默认 None |
| PolicyAction | src/pkg/policy/mod.rs#L21-L43 | 三值枚举 Deny/Confirm/Audit + is_blocking() + reason() 辅助 |
| Metrics | src/pkg/policy/decision/mod.rs | HashMap 封装 with/get_u64/get_bool/get_f64/get_str/get_str_list/get_as + `decisions()` / `decision(qid)` 答案口 |
| PolicyGroup | src/pkg/policy/mod.rs#L149-L276 | 自身实现 Policy；And 全部命中 / Or 任一命中；自动聚合 action（And 全部命中取首个 Some，Or 按声明顺序取首个命中且携带动作的） |
| PolicyBuilder | src/pkg/policy/mod.rs#L282-L328 | with_policy + build(And) / or(Or)；消除手工 Box::new 样板 |
| policy_set! 宏 | src/pkg/policy/mod.rs#L375-L431 | 纯 OR `policy_set! { OR { A(), B() } }` / 纯 AND `policy_set! { AND { A(), B() } }` / 混合模式（平铺策略参与外层 AND，OR/AND {} 子组内部按指定关系） |
| 内置策略 builtin | src/pkg/policy/builtin.rs | 10 个：MaxRounds / Timeout / ContextOverflow / UserCancel / TokenBudget / FinalAnswer / ConsecutiveLlmErrors / NoProgress / Threshold / FieldEquals（think_loop 的退出判据已改由脚本裁决，这些策略保留为事实 / Judgement 适配器） |
| DecisionPolicy | src/pkg/policy/mod.rs | 决策型策略分支（super trait = Policy）；固定「问什么 → 读答案 → 判命中」骨架，场景只填 scene/request/judge |
| 决策形态 | src/pkg/policy/forms/mod.rs | RankPolicy（Pick→有序保留集）/ PickOnePolicy（Pick→选中项）/ ScorePolicy（Grade→分数）/ PresencePolicy（Presence→概率）；`impl Policy` 由宏生成 |
| 内置脚本源码 | src/pkg/policy/builtin_scripts.rs | 6 份脚本的唯一代码副本，脚本名统一 `builtin.` 前缀：think_exit / shell_policy / wake_gate / message_route / compaction / collaboration_pressure |
| script_registry | src/pkg/policy/script_registry.rs | 进程级注册表：`install_source` / `get` / `replace_from_sources(sets, fragments)` / `shared_modules()`；引擎按名 `evaluate(name, facts)`，未装载直接报错，不内置静态兜底 |
| policy_sets（DB） | 策略配置中心 | 唯一权威：`kind='script'` + `body` 存脚本源码；`PolicyDal::seed_builtin` 启动补缺失并升级未手改的系统脚本；save / disable 后 `reload_script_registry` 全量重载 |
| 脚本片段（DB） | `rule_fragments.kind='script'` | 可复用纯函数库；`compile_module` → `register_static_module` 挂成命名空间，脚本写 `ns::fn()`；与脚本同批装载，停用即从注册表移除 |
| 内置基础库 | src/pkg/policy/builtin_fragments.rs | 4 个只读系统片段（`builtin_value` / `builtin_text` / `builtin_grid` / `builtin_cache`）：安全取值与路径下钻、文本切分、网格几何、`mem_*` 缓存包装；seed 下发，未手改的随版本升级 |
| 片段工具 | src/handlers/system/policy/ | `save_policy_fragment` / `list_policy_fragments` / `get_policy_fragment` / `disable_policy_fragment`；命名空间须合法标识符，`builtin.` / `builtin_` 只读 |
| ShellRulePolicy | src/pkg/tool_registry/shell_policy.rs | 仅保留规则幂等元数据（`RULE_META`：rule id + idempotent），供授权融合层读取；判定逻辑全部在脚本里 |
| 脚本事实预计算 | src/pkg/tool_registry/shell_policy.rs | `facts_of` 把路径边界 / 正则（灾难级 fs、破坏性 fs）/ git 子命令扫描预计算成 bool（`shell.*`），脚本只做优先级裁决 |
| shell_policy::evaluate | src/pkg/tool_registry/shell_policy.rs | 适配层入口：`facts_of` → `script_registry::evaluate("builtin.shell_policy.script", facts)` → 阻断短路 + 放行场景收集 Audit；脚本缺失 / 运行错误 / 非法 action 一律 fail-closed（Deny） |
| load_exit_script / build_script_exit_policy | src/service/domain/runtime/think_loop_policy_rules.rs | 从 `policy_sets` 读 `builtin.think_exit.script`（缺失 / kind 不对 / 编译失败直接报错），经 ScriptPolicy 接回 Policy；注入 `cfg.*` / `user_cancel` / `no_progress` 事实 |
| policy_exit | src/service/domain/runtime/think_loop.rs#L90-L123 | think_loop 统一退出裁决点；Final 和工具调用都经此，`policy.evaluate` 即跑脚本 |
| map_triggered_to_result | src/service/domain/runtime/think_loop.rs#L132-L178 | 脚本命中 id 列表 → ThinkLoopResult 分派（脚本内声明顺序即优先级） |
| round_metrics | src/service/domain/runtime/think_loop.rs#L19-L40 | 统一构造器：round_number/max_rounds/elapsed_secs/total_tokens/context_tokens/tool_calls.{name}/llm_consecutive_errors |

## 架构总览

```mermaid
graph TB
    subgraph "通用策略引擎 pkg/policy"
        P[Policy trait]
        PA[PolicyAction Deny/Confirm/Audit]
        M[Metrics HashMap 封装]
        PG[PolicyGroup And/Or 组合]
        PB[PolicyBuilder]
        MACRO[policy_set! 宏 DSL]
    end

    subgraph "think_loop 脚本化退出裁决"
        TH_LOOP[run_think_loop]
        RM[round_metrics 统一构造]
        BPFS[load_exit_script + build_script_exit_policy<br/>builtin.think_exit.script]
        PE[policy_exit 统一裁决点]
        MTTR[map_triggered_to_result<br/>脚本声明顺序即优先级]
    end

    subgraph "Shell 拦截层 src/pkg/tool_registry/shell_policy.rs"
        SRP[ShellRulePolicy<br/>仅规则幂等元数据]
        CM[facts_of<br/>Rust 预计算 bool 事实]
        RD[builtin.shell_policy.script<br/>按名裁决 + fail-closed]
        SE[shell_policy::evaluate<br/>facts → script → Verdict]
    end

    subgraph "Shell 执行通道"
        SE_TOOL[shell_exec 内置执行<br/>/bin/sh -c]
        ST_TOOL[shell_tool 声明式工具<br/>argv 逐项传递]
        GW[git_workspace<br/>commit-msg hook trailer]
    end

    subgraph "内置策略 pkg/policy/builtin.rs"
        BUILTIN[事实 / Judgement 适配器]
    end

    P --> PA
    P --> M
    P --> PG
    P --> PB
    MACRO --> PB
    PG --> P

    BPFS --> MACRO
    BPFS --> BUILTIN
    TH_LOOP --> RM
    TH_LOOP --> PE
    BPFS --> PE
    PE --> MTTR

    SRP --> P
    CM --> SE
    RD --> SE
    SE --> M

    SE_TOOL --> SE
    ST_TOOL --> SE
    SE_TOOL --> GW
    GW -->|AI_ORZ_TASK_ID trailer| COMMIT[git commit]

    TH_LOOP -.-> P
```

**策略管线 1：think_loop 退出裁决**

```
每轮循环 → round_metrics 构造 Metrics（+ cfg.* / user_cancel / no_progress 事实）
        → load_exit_script() 从 policy_sets 读 builtin.think_exit.script
        → build_script_exit_policy() 经 ScriptPolicy 接回 Policy
        → policy_exit(metrics) 调 policy.evaluate(metrics)（即脚本 fn evaluate）
        → 命中 id 按脚本内声明顺序 map_triggered_to_result
          user_cancel → final_answer → context_overflow → max_rounds
          → timeout → no_progress → token_budget → llm_error_budget
          → 全未命中 → 继续循环
```

**策略管线 2：Shell 命令拦截**

```
shell_exec / shell_tool call 入口
    → shell_policy::evaluate(ShellPolicyInput)
      1. facts_of：Rust 预计算 shell.catastrophic / outside_allowed / identity_boundary
         / destructive_fs / git_mutating / git_commit（正则与子命令扫描留在 Rust）
      2. script_registry::evaluate("builtin.shell_policy.script", facts)
      3. 脚本返回 #{ action, rule, reason, audits }；Deny/Confirm 短路，Audit 只在放行场景收集
      4. 脚本未装载 / 运行错误 / 非法 action → fail-closed（Deny）
    → 阻断：返回 require_confirmation JSON，不执行
    → 放行：env 注入 AI_ORZ_TASK_ID/AGENT_ID → spawn → 执行
```

## 详细组件分析

### 1. Policy trait + PolicyAction（pkg/policy/mod.rs）

Policy trait 是纯判断框架，禁止在实现里持有 &mut self 或调用 DAO/DAL：

```rust
pub trait Policy: Send + Sync + 'static {
    fn id(&self) -> &str;                       // 唯一 ID（如 "max_rounds"）
    fn name(&self) -> &str;                    // 人类可读
    fn condition_desc(&self) -> &str;         // 条件描述（如 "轮次 >= 365"）
    fn required_metrics(&self) -> Vec<String>; // 声明关注的算子（校验用）
    fn evaluate(&self, metrics: &Metrics) -> Vec<String>; // 返回命中的策略 id 列表
    fn is_triggered(&self, metrics: &Metrics) -> bool { !self.evaluate(metrics).is_empty() } // 默认方法
    fn action(&self, metrics: &Metrics) -> Option<PolicyAction> { None } // 默认 None
}
```

PolicyAction 三值枚举是引擎级通用处置动作——引擎只认识这三个词，不感知具体业务语义（"shell 拦截" / "think_loop 终止"）：

```rust
pub enum PolicyAction {
    Deny(String),    // 拒绝执行
    Confirm(String), // 需要用户确认后才可放行
    Audit(String),   // 放行但记录审计
}
```

向后兼容：action() 默认返回 None——业务侧按命中 id 自行映射；ScriptPolicy 也走命中 id 列表。Shell 拦截的动作来自脚本输出的 `action` 字段（Rust 翻译成 PolicyAction），think_loop 的内置策略都**不覆写 action()**（返回 None），由脚本返回命中 id、`map_triggered_to_result` 按 id 分派 ThinkLoopResult。

### 2. PolicyGroup 组合与 action 聚合

PolicyGroup 自身实现 Policy trait，支持 And/Or 嵌套。关键是 **action 自动上浮**：

- **And 组**：必须全部子策略命中才上浮，按声明顺序 find_map 取首个 Some；任一未命中 → 整体未命中 → action 返回 None
- **Or 组**：按声明顺序 find_map 遍历，取「首个命中且携带动作」的策略；都未命中 → None

```rust
fn action(&self, metrics: &Metrics) -> Option<PolicyAction> {
    match self.relation {
        PolicyRelation::And => {
            let all_hit = self.policies.iter().all(|p| !p.evaluate(metrics).is_empty());
            if !all_hit { return None; }
            self.policies.iter().find_map(|p| p.action(metrics))
        }
        PolicyRelation::Or => self.policies.iter().find_map(|p| {
            if p.evaluate(metrics).is_empty() { None } else { p.action(metrics) }
        }),
    }
}
```

`builtin.shell_policy.script` 内的 if 声明顺序 = 阻断优先级：灾难级 Deny 恒在最前，其后才是 scope / 身份 / 破坏性 fs 的 Confirm；审计在最后统一收集，只有放行场景才收集。复合命令 `git commit -m x && rm -rf /` 时破坏性 fs 的 Confirm 先返回、审计不收集。git 子命令（commit / push / reset / clean）自 2026-11-07 起全部为 Audit，不再阻断。

### 3. policy_set! 宏 DSL

三层 DSL 消除手工 `Box::new` + `PolicyBuilder` 样板：

```rust
// 纯 OR（所有策略任一命中即触发）
let policy = policy_set! {
    OR { UserCancelPolicy(flag), MaxRoundsPolicy(365) }
};

// 纯 AND（全部命中才触发）
let policy = policy_set! {
    AND { MaxRoundsPolicy(365), TimeoutPolicy(3600) }
};

// 混合模式（平铺策略参与外层 AND，OR/AND {} 子组内部按指定关系）
// 等价于：MaxRounds AND Timeout AND (UserCancel OR TokenBudget)
let policy = policy_set! {
    MaxRoundsPolicy(365), TimeoutPolicy(3600),
    OR { UserCancelPolicy(flag), TokenBudgetPolicy(10000) }
};
```

### 4. think_loop 脚本化退出裁决（load_exit_script + policy_exit）

think_loop 的退出裁决不再由 Rust 组装策略组，而是从策略配置中心读 `builtin.think_exit.script`，经 `ScriptPolicy` 接回 `Policy`：

```rust
// 缺失记录 / kind 不是 script / 编译失败 → 直接报错，绝不回退代码常量或规则集
let program = load_exit_script(&ctx).await?;
let mut init_facts = Facts::new();
init_facts.insert("cfg.context_overflow".into(), json!(overflow_threshold));
init_facts.insert("cfg.timeout_secs".into(), json!(timeout_secs));
init_facts.insert("cfg.token_budget".into(), json!(token_budget));
init_facts.insert("cfg.llm_error_budget".into(), json!(LLM_ERROR_RETRY_BUDGET));
let policy = build_script_exit_policy(program, init_facts, cancel_flag, no_progress_judgement);
```

`policy_exit` 是 think_loop 的**唯一退出裁决点**——Final 和工具调用两条路径都经此，错误路径（brain_dal think 失败）也过同一脚本（`llm_consecutive_errors` 因子）。ScriptPolicy 负责把 Metrics、`cfg.*`、`user_cancel`（CancelFactProvider）与 `no_progress`（Judgement 适配）拼成脚本输入：

```rust
// Final 轮
let metrics = round_metrics(...).with("output_kind", "final");
if let Some(exit) = policy_exit(&ctx, policy, &metrics, ...) { return Ok(exit); }

// 工具调用轮
let metrics = round_metrics(...).with("output_kind", "tool_calls");
if let Some(exit) = policy_exit(&ctx, policy, &metrics, ...) { return Ok(exit); }

// 错误路径
llm_consecutive_errors += 1;
if !policy.evaluate(&metrics).is_empty() {
    return Err(e); // 策略命中，传播错误
}
// 预算内，立即重试
```

### 5. Shell 拦截层（shell_policy::evaluate）

Shell 拦截层把「shell 领域事实」与「策略裁决」分开：Rust 预计算事实（脚本沙箱没有 regex），`builtin.shell_policy.script` 只做优先级裁决：

```rust
pub fn evaluate(input: ShellPolicyInput<'_>) -> ShellPolicyVerdict {
    // 1) Rust 预计算：路径 scope / 身份边界 / 正则 / git 子命令扫描 → bool 事实
    let facts = facts_of(input); // shell.catastrophic / outside_allowed / identity_boundary
                                 // / destructive_fs / git_mutating / git_commit
    // 2) 按名取脚本裁决；未装载 / 运行错误 → fail-closed
    let value = match script_registry::evaluate(SCRIPT_NAME, facts) {
        Ok(value) => value,
        Err(e) => return fail_closed(format!("script unavailable: {e}")),
    };
    // 3) 输出翻译：action ∈ deny / confirm / audit / none；非法 action 一律 fail-closed
    let parts = parse_verdict(&value);
    if !is_known_action(&parts.action) {
        return fail_closed(format!("invalid action {:?}", parts.action));
    }
    let blocking = action_of(&parts.action, parts.reason).filter(PolicyAction::is_blocking);
    let audits = if blocking.is_some() { Vec::new() } else { parts.audits };
    ShellPolicyVerdict { blocking, blocking_rule, audits }
}
```

**双执行通道同管线**：shell_exec 和 shell_tool 都调用 `shell_policy::evaluate(ShellPolicyInput)`，拦截逻辑完全一致——灾难级 fs Deny / scope 越界 Confirm / 身份边界越界 Confirm / 破坏性 fs 命令 Confirm / git 变更型子命令（push·reset·clean）Audit / git commit Audit。

**env 注入是结构性出口步骤**：两条执行链路都注入 AI_ORZ_TASK_ID / AI_ORZ_AGENT_ID（不可绕），供 git commit-msg hook（pkg/git_workspace.rs）读取追加 Task-Id / Agent-Id trailer。git commit 这条 Audit 规则正是产物锚点产生时刻的审计标记。

### 6. 内置策略与脚本裁决

think_loop 的退出裁决由 `builtin.think_exit.script` 按声明顺序裁决；Rust 侧只负责把下表的事实注入 Metrics（`required_metrics` 仍由 ScriptPolicy 声明），脚本返回命中 id：

| 命中 id | 评估因子 | 条件 | 禁用条件 | think_loop 映射 |
|------|----|----------|------|----------|-----------------|
| max_rounds | round_number, max_rounds | round ≥ max | 永不禁用 | MaxRoundsExceeded |
| timeout | elapsed_secs | elapsed ≥ timeout_secs | timeout_secs=0 | MaxRoundsExceeded |
| context_overflow | context_tokens | tokens ≥ threshold | threshold=0 | ContextOverflow |
| user_cancel | (无) | CancelFactProvider 投影 | 永不禁用 | Cancelled |
| token_budget | total_tokens | tokens ≥ budget | budget=0 | MaxRoundsExceeded |
| final_answer | output_kind | output_kind="final" | 永不禁用 | Final |
| llm_error_budget | llm_consecutive_errors | errors ≥ budget | budget=0 | 传播错误 |
| no_progress | tool_calls.{name} | 任一受限工具达上限（Judgement 适配） | tool_limits 空 | MaxRoundsExceeded |

另 2 个是通用构造器，供不同场景参数化复用（不自带固定 id）：

| 策略 | 评估因子 | 用法 |
|------|----------|------|
| ThresholdPolicy | 任意数值 key | `new(id, name, metric_key, threshold, label, unit)`——条件描述由构造参数拼出 |
| FieldEqualsPolicy | 任意字符串 key | `new(id, name, metric_key, expected, desc)`——字段全等即命中 |

记忆分流（`ConsolidateNode` 收尾）由 `builtin.compaction.script` 裁决：输入 `turn_tokens`、`rounds_used`、`tool_calls`、`tool_result_tokens` 与 `cfg.threshold_tokens` / `cfg.chain_min_rounds` / `cfg.chain_min_tool_calls` / `cfg.min_tool_tokens`，输出命中的 id 数组（`compaction_threshold` 文本规模 / `compaction_chain` 链路复杂度，可同时命中；空数组 = 原文记账）。⚠️ 老判据只看 `turn_tokens`（用户原文 + 最终回复），会漏掉「短回复 + 长工具链」——原文记账只保留首尾两侧，中间查到的路径 / ID / 参数 / 报错整段丢失。现在由 `measure_turn_chain` 从主循环完整 `messages` 量出事实桶，只统计 `Tool` 结果与 `Assistant.tool_calls`（System 人设 / User 通用上下文等每轮重拼的样板不计入）。小脑判断（`Grade`）后续可作为脚本的第三条判据并入，调用方只管喂事实。

### 7. 决策型策略分支：DecisionPolicy 与四形态

上面这些都是**本地可算**的策略（真值全在 `Metrics` 里）。当判断依据只能由外部模型给（小脑 System One）时，用 [`DecisionPolicy`](src/pkg/policy/mod.rs) 这个分支——它仍是 `Policy`，所以能直接进 `PolicyGroup`，组合语义不变。

```rust
pub trait DecisionPolicy: Policy {
    // —— 场景必须实现：我是谁 / 问什么 / 算不算命中 ——
    fn scene(&self) -> &'static str;
    fn request(&self, metrics: &Metrics) -> Option<DecisionRequest>;
    fn judge(&self, metrics: &Metrics, answers: &DecisionAnswers) -> Vec<String>;

    // —— 默认实现（骨架）：请求摊平 / 无答案语义 / qid 前缀 / 按权重取回 ——
    fn qid(&self, name: &str) -> String;              // "{scene}.{name}"
    fn primary_qid(&self) -> String;                  // "{scene}.primary"
    fn decision_prepare(&self, m: &Metrics) -> Vec<DecisionRequest>;  // 把 Option 摊平成批次
    fn decision_evaluate(&self, m: &Metrics) -> Vec<String>;          // 无答案 → 未命中；有答案 → judge
    fn pick_ranked(&self, m: &Metrics, options: &[&str], threshold: f32, keep: usize) -> Option<Vec<String>>;
    fn pick_one(&self, m: &Metrics, min_confidence: f32) -> Option<PickOne>;
    fn grade(&self, m: &Metrics) -> Option<Grade>;
    fn presence(&self, m: &Metrics) -> Option<f32>;
}
```

**关键约束：答案缺失 ≠ 判断为否。** `Metrics::decision(qid)` 返回 `None` 表示「没问 / 问了没答 / 形态不符」，调用方禁止 `unwrap_or(false)` 或 `unwrap_or_default()` —— 把未知压成否定会静默改变主流程（小脑降级时把「没判断出来」当成「判断为不需要」）。

#### 四种形态（`pkg/policy/forms/`）

排序 / 单选 / 打分 / 概率这四类的输入输出是确定的，因此直接提供可用的实现类，业务只做两端映射：

| 形态 | 题型 | 业务提供 | 拿到 | 自带护栏 |
|------|------|----------|------|----------|
| `RankPolicy` | `Pick`（全选项权重） | `Candidate{id, text}` 列表 | `ranked()`：按权重降序的保留集 | 候选 < 2 不发；阈值 + 上限截断；模型编造 id 丢弃；被选中的那条不因低权重被清空 |
| `PickOnePolicy` | `Pick` | 固定选项 + `with_state_keys` 声明透传字段 | `chosen()`：选中项 + 置信度 | 选项为空不发；置信不足视为未命中 |
| `ScorePolicy` | `Grade` | 2~255 级等级表（协议上限）+ `with_upper()` 业务上限 | `scaled()`：协议原值按等级数归一 × 业务上限 | 等级数越界不发；置信仅观测 |
| `PresencePolicy` | `Presence` | 上下文 | `presence()`：0~1 概率 | — |

多选不单独算一种：排序后按阈值截断就是多选，`RankPolicy::ranked` 一个方法覆盖。四者的 `impl Policy` 由文件内 `impl_policy_for_form!` 宏生成（纯样板），**业务侧零 impl**。

#### 三个生产用例

| 场景 | 形态 | 业务侧剩余代码 |
|------|------|----------------|
| 检索结果精选（`legacy_awaken/memory_relevance.rs`） | `RankPolicy` | `Memory → Candidate` 与 `id → Memory` 两头映射 |
| 思考强度（`thinking_strength.rs`） | `ScorePolicy` | 相对偏移 → 按配置基准折算绝对强度 |

> 历史用例：方法技能精选原由 `legacy_awaken/skill_relevance.rs` 承担（与知识精选同为 `RankPolicy`，`WEIGHT_THRESHOLD=0.08` + `keep` 截断）。**该模块已删除**：技能选择已上移到 Phase 1 大脑——意图阶段按本体与任务需要调用 `search_skills` / `search_skill`，精选最多 3 条写进 `IntentAnalysis.related_skills`，Phase 2 按 `skill_id` 自行 `get_skill` 读全文。retrieve 节点不再做技能召回与小脑排序，避免机械填充与意图 JSON 重复。

现状（`retrieve_node.rs`）：只保留长期知识 / 短期记忆两路补查，且仅在 discover 发现新线索时触发；默认路径短路。技能不再占用 `RankPolicy` 用例。

#### 执行在哪

策略只产出请求契约（`prepare` 是纯函数），**执行唯一发生在 DAL**：`BrainDal::decide(ctx, brain, Vec<DecisionRequest>) -> DecisionOutcome`（永不返回 `Result`——可选增强的失败在类型上无法升级为主流程错误）。答案经 `Metrics::with_decisions` 写回，再由 `evaluate` 消费。当前 `think_loop` 的 `policy_exit` 还没接线，生产上只有节点内的两个直接调用。

## 依赖关系分析

```
pkg/policy ← pkg/tool_registry/shell_policy  (ShellRulePolicy 实现 Policy)
pkg/policy ← service/domain/runtime/think_loop  (load_exit_script 读 DB 脚本 + ScriptPolicy)
pkg/policy ← service/domain/system/policy_config  (启动装载 / 写后全量重载脚本注册表)
pkg/policy/forms → pkg/policy/decision  (形态消费决策契约；同包内单向)
pkg/policy/forms ← cerebellum_router / legacy_awaken::memory_relevance  (RankPolicy / PickOnePolicy 的生产用例)
service/dal/brain ← pkg/policy/decision  (decide 只认请求/答案数据结构，不认 trait)
shell_policy ← shell_exec / shell_tool  (双执行通道同 evaluate)
shell_policy ← pkg/git_workspace  (env 键 ENV_TASK_ID / ENV_AGENT_ID)
git_workspace ← shell_exec call 内 ensure_workspace_repo
think_loop ← AgentThinkRuntime.cancel_flag → UserCancelPolicy
think_loop → brain_dal → LLM 调用失败 → ConsecutiveLlmErrorsPolicy
```

**层级约束**（严格单向）：
- pkg/policy 是 pkg 层纯框架，只能被上层依赖，禁止反向依赖
- shell_policy 依赖 pkg/policy + pkg/tool_registry/tool_security（crosses_agent_workspace / crosses_user_boundary），不允许依赖 Domain/DAL
- git_workspace 只依赖 pkg/paths + pkg/process，是 best-effort 的基础设施
- think_loop 依赖 pkg/policy + Domain 层（brain_dal），禁止 Domain 层反向依赖 think_loop

## 性能与并发

- **Metrics / 事实桶构造开销**：think_loop 每轮构造一次 Metrics（HashMap + serde_json::to_value），ScriptPolicy 再叠加 `cfg.*` / provider 事实；脚本跑在沙箱里，单次裁决受操作数与容器大小上限约束。内置策略数量固定，开销稳定可忽略。
- **PolicyGroup 自动派生字段**：id/name/condition_desc/required_metrics 在 new 时一次性拼接，后续复用不重新派生。
- **shell_policy 正则缓存**：OnceLock 一次性编译 `CATASTROPHIC_PATTERNS` / `DESTRUCTIVE_FS_PATTERNS` 里的 Regex 模式（Rhail 沙箱没有 regex，匹配留在 Rust）。编译失败 fail-fast（panic），绝不静默跳过。
- **脚本注册表**：启动 / 写后一次性编译全部 `kind='script'` 资产，运行期 `RwLock` 按名读取，不在热路径编译；停用资产随全量替换被丢弃，确保「停用即不生效」。
- **git_workspace 惰性 init**：ensure_workspace_repo best-effort，失败只记日志不阻断 shell_exec 主流程。检查 repo 是否存在走 find_git_root 向上遍历（不超过 base 边界），已是 repo 直接返回根。
- **policy_set! 宏展开**：编译期展开，无运行时开销。

## 故障排查指南

### 1. Policy 命中了但 think_loop 没退出
- 检查 `load_exit_script` 是否成功（`policy_sets` 里 `builtin.think_exit.script` 缺失 / kind 不是 script / 编译失败都会直接报错）
- 检查 round_metrics 是否漏了某个 key（特别是 Final 轮的 `output_kind="final"`——脚本读不到就永远不返回 `final_answer`）
- 检查脚本 `required_metrics` 与实际注入的 key 是否一致（大小写敏感，`round_number` vs `rounds` 会 silently miss）

### 2. Shell 命令被 confirm 阻断但不应阻断
- 检查 `builtin.shell_policy.script` 的 if 顺序（脚本内声明顺序即优先级——scope 命中会先返回，后面的命令规则不再执行）
- 在策略配置中心确认脚本未被停用且编译成功；脚本不可用或返回非法 action 时 fail-closed 会给出 `policy_script_unavailable` / `policy_script_invalid`
- 检查 working_dir 是否在 base_root 或 additional_allowed_paths 里（ShellExecConfig.additional_allowed_paths 配置缺失会导致合法路径被阻断）
- 检查身份边界（user_id / agent_id 是否传给了 ShellPolicyInput，缺身份时 crosses_user_boundary 会把 users 树视为越界）

### 3. Shell commit 没产生 Task-Id / Agent-Id trailer
- 检查 env 注入（shell_exec / shell_tool 是否把 AI_ORZ_TASK_ID 传进了 process env）
- 检查 ensure_workspace_repo 是否成功 init（repo 根找不到 hook 模板 → git commit 不会追加 trailer）
- 检查 working_dir 路径（ensure_workspace_repo 对 base 外路径直接跳过，git_workspace::ensure_workspace_repo 会返回 None）

### 4. 连续 LLM 失败重试耗尽但没走 abort_summary
- 检查 `cfg.llm_error_budget`（默认 LLM_ERROR_RETRY_BUDGET=3，配置为 0 则脚本永远不返回 `llm_error_budget` → run_think_loop 直接传播错误 → 调用方走正常 err() 流程而非 abort_summary）
- 检查错误路径是否真的过了 evaluate（brain_dal think 失败后必须先 evaluate，脚本命中才 return Err(e) 传播错误，否则立即重试）

### 5. think_loop 全是工具调用不结束（疲劳提示没注入）
- 检查 `TOOL_NUDGE_AFTER_CONSECUTIVE_ROUNDS`（默认 8）
- 检查 nudge_injected 标志（已注入一次后设为 true，后续不会重复注入；如果 Agent 被新轮次重启该标志也会重置，这是设计行为）
- 注意疲劳提示只是 System 消息，**不强制退出**——如果模型忽略该提醒继续调工具，最终由脚本的 `no_progress` / `max_rounds` 触发退出

## 结论

策略引擎从硬编码的 think_loop 控制逻辑演变为通用 Policy trait + PolicyGroup 组合 + PolicyAction 动作机制，覆盖了 think_loop 退出裁决 + Shell 命令拦截两大业务域。核心设计决策：

1. **引擎不感知业务语义**——Policy trait 只认 Metrics（HashMap）和 PolicyAction（三值枚举）；内部判定已全部下沉到 `policy_sets` 脚本，Rust 只整理事实与翻译输出
2. **声明顺序即优先级**——脚本内 if 声明顺序决定命中优先级；`map_triggered_to_result` 按脚本返回的 id 顺序分派
3. **脚本携带动作**——think_exit / compaction 返回命中 id 数组；shell / 门闩 / 路由 / 协作压力返回结构化裁决（action / skip / route / stage+action），Rust 只做翻译与短路
4. **DB 是唯一权威**——`builtin_scripts.rs` 只是 seed 初始版本；启动补缺失 + 升级未手改的系统脚本，写后全量重载；静态规则表与旧规则集兼容路径全部移除
5. **决策型策略是 Policy 的一个分支，不是平行 trait**——`DecisionPolicy: Policy` 把「请求摊平 / 缺答案语义 / 答案取用」写成默认实现，排序/单选/打分/概率四形态直接给实现类，业务只做两端映射；执行集中在 `BrainDal::decide`，策略本身保持纯函数可测

## 附录：policy_set! 宏 DSL 速查

| DSL | 等价 | 适用场景 |
|-----|------|----------|
| `policy_set! { OR { A(), B() } }` | `PolicyBuilder::new().with_policy(A::new()).with_policy(B::new()).or()` | 任一策略命中即触发（Rust 侧仍需组合策略的场景）|
| `policy_set! { AND { A(), B() } }` | `PolicyBuilder::new().with_policy(A::new()).with_policy(B::new()).build()` | 全部策略命中才触发（严格模式） |
| `policy_set! { A(), B(), OR { C(), D() } }` | `PolicyBuilder::new().with_policy(A::new()).with_policy(B::new()).with(PolicyBuilder::new().with_policy(C::new()).with_policy(D::new()).or()).build()` | 混合：外层 AND，子组内部 OR |

约束：policy_set! 宏自动调用 `$Policy::new($($arg),*)`，所有内置策略必须暴露 `pub fn new(...)` 构造器并返回 Self（不可返回 Result）。特殊构造场景直接使用 PolicyBuilder。
