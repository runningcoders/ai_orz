# 小脑快判断（System One）

> **⚠️ 部分内容已随图引擎下线作废（2026-12-29）**：本文涉及 `pkg/think_path` / `think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph` 的描述属旧编排层，已于 commit `03f57681` 整批删除。现行实现见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](<docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md>)（相对路径按当前文件层级调整）。原文保留作历史留档。


<cite>
**本文引用的文件**
- [common/src/api/cerebellum.rs](common/src/api/cerebellum.rs) — System One 协议 DTO（QuestionType/QuestionCriteria/CerebellumQuestion::validate/CerebellumRequest/CerebellumAnswer/CerebellumResponse）+ 降级口径 DegradedReason
- [src/service/dao/cerebellum/mod.rs](src/service/dao/cerebellum/mod.rs) — CerebellumDao trait + SystemOneCerebellumDao 单例 + dao()/init()
- [src/service/dao/cerebellum/client.rs](src/service/dao/cerebellum/client.rs) — resolve_endpoint / resolve_timeout_ms / think_fast 编解码 + 错误分类
- [src/service/dal/brain.rs](src/service/dal/brain.rs) — BrainDal::decide（批量执行决策请求，永不 Err）+ wake_brain Local 分支注入 brain.cerebellum
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs) — 常量集中 + RouteDecision / route() / translate() / route_with_default_dao()（问什么交给 PickOnePolicy）
- [src/pkg/policy/forms/mod.rs](src/pkg/policy/forms/mod.rs) — PickOnePolicy（一次单选形态，本模块的生产用例）
- [src/service/domain/runtime/think_loop.rs](src/service/domain/runtime/think_loop.rs) — run_think_loop 首轮前单点接线
- [src/service/dao/model_provider/sqlite.rs](src/service/dao/model_provider/sqlite.rs) — get_default_cerebellum_provider
- [src/models/brain.rs](src/models/brain.rs) — Brain 的 cerebellum 字段与构造器
- [src/models/agent.rs](src/models/agent.rs) — AgentRuntimeConfig 运行开关
- [common/src/enums/provider.rs](common/src/enums/provider.rs) — ProviderType::Jev=8 / ModelCapability::Decision=2

**更新摘要（2026-11-02，本轮）**：小脑从「快判断专用通道」泛化为「决策策略引擎的一个场景」。协议 DTO 从 `src/models/cerebellum_types.rs` 迁到 `common/src/api/cerebellum.rs`（跨进程共享，`DegradedReason` 也随之下沉）；`BrainDal::think_fast` 换成 `BrainDal::decide`（接 `Vec<DecisionRequest>`，批量、永不 `Err`）；`cerebellum_router` 退化为薄壳——「问什么」交给 `PickOnePolicy`，「答了什么」交给 `translate`，自己只管门禁与三分类；qid 由 `route` 变为 `route.primary`（场景前缀统一）。同时新增第二个生产场景「检索结果精选」（`RankPolicy`，默认关）。

**更新摘要（2026-09-30，base b82d3f7f→8fa050d0）**：本次区间引入「小脑快判断（Cerebellum）」能力全链路。新增 System One 协议 DTO 与 `SystemOneCerebellumDao` client（`src/service/dao/cerebellum/`），新增 `ProviderType::Jev=8` / `ModelCapability::Decision=2` 两个尾部追加枚举变体，新增默认小脑获取（`get_default_cerebellum_provider`）与 Brain 注入（`brain.cerebellum`），并在 think 循环首轮前落地运行时快判断路由三分类（`cerebellum_router.rs` 的 Direct/Inject/Skip + `think_loop.rs` 单点接线）。这是本主题首篇长文。

**本文关联三类文档**
- 【① Design 决策快照】
  - [runtime_design.md](docs/modules/02-Agent运行时/A-设计/runtime_design.md) — Agent 唤醒 + 工具二分整体设计，本能力的宿主运行时设计
- 【② Plan 落地快照】
  - 暂无（本次同步区间未落地对应的 `docs/plan/` 快照件）
- 【④ RAG 原子知识卡】
  - [小脑快判断（Cerebellum）：System One 协议 DTO + SystemOneCerebellumDao client + 默认小脑获取 + 运行时快判断路由三分类](docs/modules/02-Agent运行时/C-知识/小脑快判断（Cerebellum）：System One 协议 DTO + SystemOneCerebellumDao client + 默认小脑获取 + 运行时快判断路由三分类/小脑快判断（Cerebellum）：System One 协议 DTO + SystemOneCerebellumDao client + 默认小脑获取 + 运行时快判断路由三分类.md) — 同主题原子卡，含 §4 硬约束 12 条与三分类决策表
- 【③ 关联 Wiki 长文】
  - [运行时领域.md](docs/modules/02-Agent运行时/C-知识/运行时领域.md) — think_loop 宿主运行时全貌
  - [数据模型.md](docs/modules/13-数据模型/C-知识/数据模型.md) — ModelProvider 实体与枚举口径
</cite>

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
10. [附录：协议编解码与关键流程](#附录协议编解码与关键流程)

## 简介
本章节面向「AI Agent 运行时」的读者，介绍 AI Orz 的「System One 快判断」能力（代号小脑 Cerebellum）。核心语义是：在进入大脑（cortex）主循环之前，让小脑（`jev` / TypeSafe AI System One 决策模型）用一次亚秒级调用给出「琐碎直回 / 需完整思考」的路由结论，从而为寒暄、客套、简单确认类请求省掉完整多轮 cortex 主循环的 token 与延迟成本。

小脑不兼容 OpenAI 的 `chat/completions` 协议，走独立的 `POST {base}/systemone`（`base` 必须由 Provider 显式配置，自带版本前缀，如 `https://<你的网关域名>/v1`；后端不内置任何默认域名；Bearer 鉴权）；系统为此新增 `ProviderType::Jev = 8` 与 `ModelCapability::Decision = 2` 两个用途枚举，二者均为 `#[repr(i32)]` 尾部追加变体，免 DB migration。整条链路由「协议 DTO → System One client → 默认小脑获取 → Brain 注入 → 运行时路由三分类 → think_loop 单点接线」六段构成，任何异常都收敛为「静默跳过 = 现状」，并可通过管理面停用默认小脑实现一键全局回滚（零代码、零重启）。

> 📌 源码口径说明：本能力的 System One 协议口径依据官方公开文档多来源交叉实证，**未经真实端点实测**；连通性 Spike 顺延至凭据到位后二期启动前集中纠偏（见 [common/src/api/cerebellum.rs](common/src/api/cerebellum.rs) 模块头注释）。

## 项目结构
小脑相关代码按分层架构分布：

- **Models 层**：`common/src/api/cerebellum.rs`（协议 DTO 单一事实源，跨进程共享）、`src/models/brain.rs`（Brain 的 `cerebellum` 字段）、`src/models/agent.rs`（运行开关）。
- **DAO 层**：`src/service/dao/cerebellum/`（`mod.rs` 门面 + `client.rs` HTTP client）、`src/service/dao/model_provider/sqlite.rs`（默认小脑获取）。
- **DAL 层**：`src/service/dal/brain.rs`（Brain 装配注入 + `decide` 批量执行：门禁 → 协议 → 答案）。
- **策略层**：`src/pkg/policy/{decision,forms}/`（决策契约 + 四种形态）；本场景用 `PickOnePolicy`。
- **Domain 层**：`src/service/domain/runtime/cerebellum_router.rs`（门禁 + 三分类翻译）。
- **Common 枚举**：`common/src/enums/provider.rs`（`ProviderType::Jev` / `ModelCapability::Decision`）。

```mermaid
graph TB
subgraph "Models"
CT["协议 DTO<br/>common/api/cerebellum.rs"]
BR["Brain<br/>brain.rs"]
AG["AgentRuntimeConfig<br/>agent.rs"]
end
subgraph "DAO"
CD["小脑 DAO 门面<br/>dao/cerebellum/mod.rs"]
CC["System One client<br/>dao/cerebellum/client.rs"]
MP["默认小脑获取<br/>dao/model_provider/sqlite.rs"]
end
subgraph "DAL"
BD["BrainDal<br/>dal/brain.rs"]
end
subgraph "Domain"
CR["快判断路由<br/>runtime/cerebellum_router.rs"]
TL["think_loop 接线<br/>runtime/think_loop.rs"]
end
EN["枚举<br/>common/src/enums/provider.rs"]
CT --> CD
CD --> CC
MP --> BD
BR --> BD
AG --> TL
BD --> CR
CR --> TL
EN --> MP
EN --> CT
```

**图表来源**
- [common/src/api/cerebellum.rs](common/src/api/cerebellum.rs)
- [src/service/dao/cerebellum/mod.rs#L29-L87](src/service/dao/cerebellum/mod.rs#L29-L87)
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)

## 核心组件
- **协议 DTO（`common/src/api/cerebellum.rs`）**：三类问题/答案一一对应——`noul`（可选 `{true,false}` 判据对象，输出 0~1 概率，无 confidence）/ `choice`（≤255 选项，输出 choice + confidence + probabilities）/ `score`（2~255 级有序等级，输出 score + probabilities + legend + confidence，`legend` 为「等级序号 → 描述」对象）。⚠️ `score` 是**服务端已加权的 0-based 等级序号期望值**（值域 `[0, levels-1]`，不是 0~1、也不是 0~255），客户端只经 `score_to_unit(score, level_count)` 归一到 0~1 再乘业务上限，禁止拿 `probabilities` 再加权一次。`CerebellumQuestion::validate` 前置执行「类型 × criteria 形态 + 数量边界」硬校验。放 `common` 而非 `src/models`：它是跨进程线格式，前端以后也要用；引擎侧的进程内契约（`DecisionRequest` 等）在 `pkg/policy/decision`，两者的互相映射在能力 DAO（`service/dao/cerebellum`）一处完成——DAL 只表达「问什么 / 拿到什么」。
- **System One client（`dao/cerebellum/`）**：`CerebellumDao` trait + `SystemOneCerebellumDao` 单例（`OnceLock`）。无状态、全配置随 `&ModelProviderPo` 传入；`client.rs` 负责端点/超时解析、请求编解码、响应结构校验与错误分类。
- **默认小脑获取（`get_default_cerebellum_provider`）**：与 embedding 版同构，查询 `capability = Decision AND status = Normal AND api_key 非空` 取第一条；语义即「status 单启用即默认」。
- **Brain 注入（`dal/brain.rs` + `models/brain.rs`）**：`wake_brain` 在 Local 分支注入 `brain.cerebellum`；无启用记录则为 `None`，行为与现状逐字节一致。
- **决策执行（`BrainDal::decide`）**：唯一执行点。收 `Vec<DecisionRequest>`（引擎契约），在 DAL 内转成协议 DTO、取 provider/dao、包超时、发请求、再转回 `DecisionAnswers`。**永不返回 `Result`**——把 `degraded: Option<DegradedReason>` 写在 `DecisionOutcome` 里，让「可选增强失败」在类型上无法升级为主流程错误。
- **运行时路由（`cerebellum_router.rs`）**：`route_policy()` 用 `PickOnePolicy` 声明一次单选（场景 `route`、两选项 `trivial_direct` / `cortex_needed`、阈值 0.85、`with_state_keys` 限定三铁律字段）；`route()` 只管门禁 → `dal.decide` → `translate()` 三分类。
- **think_loop 接线（`think_loop.rs`）**：`run_think_loop` 首轮前单点接线，四场景（awaken/sleep_and_settle/summary/intent_analyze）自动全覆盖。

**章节来源**
- [common/src/api/cerebellum.rs](common/src/api/cerebellum.rs)
- [src/service/dao/cerebellum/mod.rs#L29-L87](src/service/dao/cerebellum/mod.rs#L29-L87)
- [src/service/dao/model_provider/sqlite.rs#L236-L262](src/service/dao/model_provider/sqlite.rs#L236-L262)
- [src/models/brain.rs#L16-L76](src/models/brain.rs#L16-L76)
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)

## 架构总览
下图展示一次 Agent 唤醒中，小脑快判断如何嵌在 cortex 主循环之前。

```mermaid
sequenceDiagram
participant Consumer as "MessageConsumer"
participant Awaken as "RuntimeDomain.awakening"
participant Brain as "BrainDal.wake_brain"
participant PL as "run_think_loop"
participant Router as "cerebellum_router.route"
participant Cere as "SystemOneCerebellumDao"
Consumer->>Awaken : "awaken(ctx, agent, message, options)"
Awaken->>Brain : "wake_brain(agent, memories)"
Brain->>Brain : "get_default_cerebellum_provider → brain.cerebellum"
Awaken->>PL : "run_think_loop(params)"
PL->>PL : "brain.cerebellum 判空 + 定位最后一条 User 文本"
PL->>Router : "route_with_default_dao(ctx, brain, enabled, ...)"
Router->>Router : "route_policy().prepare(metrics) → Vec<DecisionRequest>"
Router->>Brain : "dal.decide(ctx, brain, requests)"
Brain->>Brain : "门禁：cerebellum None / api_key 空 / dao 未初始化 → NoProvider（零调用）"
Brain->>Cere : "think_fast(...) / POST {base}/systemone"
Cere-->>Brain : "ThinkFastResult{answers, usage}"
Brain-->>Router : "DecisionOutcome{answers, degraded, usage, latency_ms}"
Router-->>PL : "RouteDecision: Direct / Inject / Skip"
alt Inject
PL->>PL : "messages.insert(0, System{增强提示})"
else Direct 且开关开
PL-->>Awaken : "ThinkLoopResult::Final（短路主循环）"
else Skip
PL->>PL : "空操作，进入正常主循环"
end
```

**图表来源**
- [src/service/dal/brain.rs](src/service/dal/brain.rs)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/domain/runtime/think_loop.rs#L288-L337](src/service/domain/runtime/think_loop.rs#L288-L337)

## 详细组件分析

### 协议 DTO：三类型问题与答案
`QuestionType` 定义 `Noul` / `Choice` / `Score` 三型；`QuestionCriteria` 用 `#[serde(untagged)]` 承载双形态（choice→选项对象、score→有序等级数组），`CerebellumQuestion::validate` 强制「类型与 criteria 形态匹配」并校验数量边界（choice ∈ [1,255]、score ∈ [2,255]、noul 可选 `{true,false}` 判据对象且不允许数组），不合规直接 `ConfigInvalid`。响应侧 `CerebellumAnswer` 用 `#[serde(tag = "type")]` 区分三型，并提供 `as_noul` / `as_choice` / `as_score` 取值器；`CerebellumResponse` 的 `usage` 缺失时容错为零值。量纲换算的单一真相是 `common::api::cerebellum::score_to_unit(score, level_count)`：`score` 是 0-based 等级序号的加权期望（实测 3 级 → 1.27、11 级 → 6.95、101 级 → 31.38），分母取 `level_count - 1` 而非固定的 255；再乘业务上限即可映射到任意刻度（`thinking_strength` 用 11 级**相对偏移**锚点 × 100 分力度分，减中位 50 得 `delta`，再按配置基准的剩余空间折算回 0–100 绝对强度；见 2026-11-12 更新摘要）。

**章节来源**
- [common/src/api/cerebellum.rs](common/src/api/cerebellum.rs)

### System One client：编解码与错误分类
`resolve_endpoint` 要求 `provider.base_url` **显式配置**（不同付费渠道/代理网关域名不同，后端不提供任何默认域名兜底；缺失直接 `ConfigInvalid` 并指向 `base_url`），**`api_key` 为空同样是硬错误**（与 cortex `validate_provider_for_request` 口径一致）。`resolve_timeout_ms` 以 `config.timeout_ms` 优先，缺省/脏 config 兜底 `DEFAULT_CEREBELLUM_TIMEOUT_MS = 3000`。`think_fast` 先做 questions 非空 + 逐个 validate 的硬校验，再发请求；响应结构校验「顶层必须携带对象形态的 answers」（硬错误），而单个答案解析失败走容错跳过并 `log_warn!`（协议版本演进容忍）。错误分类与 cortex 同口径：429 → `ModelRateLimited`、401|403 → `ModelAuth`、4xx → `ModelBadRequest`（含内容过滤 → `ModelContentFiltered`）、5xx → `ModelServerError`。

**章节来源**
- [src/service/dao/cerebellum/client.rs#L23-L219](src/service/dao/cerebellum/client.rs#L23-L219)
- [src/service/dao/cerebellum/mod.rs#L24-L87](src/service/dao/cerebellum/mod.rs#L24-L87)

### 默认小脑获取与 Brain 注入
默认小脑与 embedding 版同构：`get_default_cerebellum_provider` 查询 `capability = Decision AND status = Normal` 取候选列表后过滤 `api_key` 非空项（limit 100 足以覆盖绝大多数组织规模）。`wake_brain` 在 Local 分支调用该查询并写入 `brain.cerebellum`（查询失败向上传播、无启用记录 → `None`）；Cli/Remote 外部 Agent 维持 `None`。`BrainDal::decide` 收引擎契约（`Vec<DecisionRequest>`），在 DAL 内做四道门禁（空请求 / 未装配 / `api_key` 空 / DAO 未初始化 → `NoProvider` 且零调用）、转协议 DTO、包超时、调 `dao::cerebellum::dao()` 单例（快判断无状态、全配置随 `&ModelProviderPo` 传入），再把答案转回 `DecisionAnswers`。这条路径使 domain 层 `cerebellum_router` 只依赖 `BrainDal` trait（测试可注入 mock），也让「问什么」与「怎么发包」彻底解耦。

**章节来源**
- [src/service/dao/model_provider/sqlite.rs#L236-L283](src/service/dao/model_provider/sqlite.rs#L236-L283)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)
- [src/models/brain.rs#L16-L76](src/models/brain.rs#L16-L76)

### 运行时路由三分类
`route()` 先判总开关与用户消息是否存在，再用 `Metrics` 装入**轻量上下文**（只带 `agent_id` / `agent_name` / `last_user_message` 三项，不取全量记忆与完整会话历史），交给 `PickOnePolicy::prepare` 产出请求，调 `dal.decide`；`translate()` 纯函数把答案翻译为 `Direct` / `Inject` / `Skip` 三分类。provider 判空与批次级超时预算在 DAL；协议双向映射（题型 / 答案 / 视觉降级）在能力 DAO（`service/dao/cerebellum`）。超时取值链：场景覆盖 > `config.timeout_ms` > 缺省 5000ms；本层不再包 timeout。

所有降级原因走 `common::api::cerebellum::DegradedReason`（`Disabled` / `NoProvider` / `NoUserMessage` / `Timeout` / `CallError` / `LowConfidence` / `UnsupportedAnswer`），由 `as_str()` 统一为观测口径。两个容易混淆的：

- `Disabled` 由 Domain 判（`enable_cerebellum_route=false`），`NoProvider` 由 DAL 判（`brain.cerebellum=None` / `api_key` 空 / DAO 未初始化），后者零网络调用；
- `LowConfidence`（`Pick` 但置信不足）与 `UnsupportedAnswer`（没答 / 题型不符 / 模型编造选项）必须分开——两者在排查时含义不同。

```mermaid
flowchart TD
Start(["route 入口"]) --> Enabled{"enable_cerebellum_route ?"}
Enabled --> |否| SkipDisabled["Skip{Disabled}<br/>零网络调用"]
Enabled --> |是| HasUser{"存在最后一条 User 消息 ?"}
HasUser --> |否| SkipNoUser["Skip{NoUserMessage}"]
HasUser --> |是| Prepare["route_policy().prepare<br/>一次 Pick（qid=route.primary）"]
Prepare --> Decide["dal.decide（内部超时/协议/门禁）"]
Decide --> Degraded{"degraded 非空 ?"}
Degraded --> |NoProvider| SkipNoProv["Skip{NoProvider}"]
Degraded --> |Timeout| SkipTimeout["Skip{Timeout}"]
Degraded --> |CallError| SkipErr["Skip{CallError}"]
Degraded --> |无| Translate["translate 三分类"]
Translate --> PickOk{"pick_one 命中（含置信≥0.85）?"}
PickOk --> |否且是 Pick| SkipLow["Skip{LowConfidence}"]
PickOk --> |否且非 Pick| SkipUnsup["Skip{UnsupportedAnswer}"]
PickOk --> |是| Which{"选项 ?"}
Which --> |cortex_needed| Inject["Inject{CORTEX_BOOST_TEMPLATE}"]
Which --> |trivial_direct| Direct["Direct{TRIVIAL_DIRECT_TEMPLATE}"]
```

**图表来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)

**章节来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)

### think_loop 接线与结果处理
`run_think_loop` 在首轮前做单点接线：`brain.cerebellum` 为 `Some` 时，取 messages 中最后一条 `User` 文本 → `route_with_default_dao`；`Direct` + `cerebellum_trivial_direct=true` → 提前 `return ThinkLoopResult::Final`；`Inject` → `messages.insert(0, ChatMessage::System{增强提示})`；`Skip` → 空操作。因接线位于 `run_think_loop`（而非各调用点），四场景自动全覆盖。结果只增强不替代：`Inject` 只是在消息序列头部追加一条 System 提示，cortex 主循环照常执行；只有显式打开 `cerebellum_trivial_direct` 才会短路主循环。

**章节来源**
- [src/service/domain/runtime/think_loop.rs#L288-L337](src/service/domain/runtime/think_loop.rs#L288-L337)
- [src/models/agent.rs#L80-L148](src/models/agent.rs#L80-L148)

### 枚举与运行开关
`ProviderType::Jev = 8`（Display `"jev"`）与 `ModelCapability::Decision = 2`（含 `is_decision()`，Display `"decision"`）均为 `#[repr(i32)]` 尾部追加变体，避免存量 DB 判别值错位。`AgentRuntimeConfig` 新增两个开关：`enable_cerebellum_route`（serde default `true`，有启用小脑即自动参与路由）与 `cerebellum_trivial_direct`（serde default `false`，TRIVIAL 直回默认关闭，需 Spike 实测 + 灰度后另行拍板放开）。

**章节来源**
- [common/src/enums/provider.rs#L14-L56](common/src/enums/provider.rs#L14-L56)
- [common/src/enums/provider.rs#L126-L151](common/src/enums/provider.rs#L126-L151)
- [src/models/agent.rs#L80-L148](src/models/agent.rs#L80-L148)

## 依赖关系分析
- 严格单向：Adapter → Domain → DAL → DAO → Models，禁止跨层/同层互调。小脑链路中 `cerebellum_router`（Domain）只依赖 `BrainDal`（DAL trait）+ `pkg/policy` 的形态（纯框架），DAL 转协议并透传 DAO 单例，DAO 依赖 `ModelProviderPo`（Models）。
- ⚠️ `pkg/policy/decision` 是**进程内**契约（`Pick/Grade/Presence` 只有引擎认识），与 `common` 的线格式 DTO 各管一段，映射只在**能力 DAO**（`service/dao/cerebellum`）一处发生——两者不合并，否则引擎会被绑死在 common 版本上；映射不下沉到 DAL，否则业务层又要认报文。
- `cerebellum_router` 通过 `Arc<dyn BrainDal>` 注入依赖，生产入口 `route_with_default_dao` 绑定 `dal::brain::dal()`，测试注入 `MockBrainDal`（见 `cerebellum_router.rs` 单测）。
- 枚举 `ProviderType` / `ModelCapability` 贯穿 Models、DAO 与展示层，保证用途过滤（Decision 与 Agent/Embedding 隔离）类型一致。

```mermaid
graph LR
TL["think_loop（Domain）"] --> CR["cerebellum_router（Domain）"]
CR -->|Arc dyn BrainDal| BD["BrainDal（DAL）"]
BD -->|透传单例| CD["cerebellum::dao（DAO）"]
CD --> CC["SystemOneCerebellumDao.client（DAO）"]
MP["model_provider DAO"] -->|get_default_cerebellum_provider| BD
CT["api/cerebellum（common）"] --> CD
EN["provider 枚举（Common）"] --> MP
EN --> CT
```

**图表来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)
- [src/service/dao/cerebellum/mod.rs#L45-L87](src/service/dao/cerebellum/mod.rs#L45-L87)

**章节来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)

## 性能与并发
- **批次预算单点**：整批共享一份超时预算，取值链「场景覆盖（`DecisionRequest.timeout_ms`）> `config.timeout_ms` > `DEFAULT_CEREBELLUM_TIMEOUT_MS`（5000ms）」，取值入口是 `dao::cerebellum::provider_timeout_ms` + DAL 的梯子函数。协议层另有同值的 reqwest 单请求超时（同一份配置、同一常量派生），脏 config 只在协议层告警一次。超时收敛为 `Skip{Timeout}`，不阻塞主循环。
- **单次请求并行评估**：System One 协议在单次请求内并行独立评估多个类型化问题（`CerebellumRequest.questions` 为 qid → question 映射），路由目前只发一个 `route.primary` 问题，成本与延迟可控。
- **轻量上下文铁律**：`state` 只携带三项轻量信息，保证调用是「亚秒快判断」而非「第二个大脑」，避免把记忆检索/历史拼装成本引入快判断路径。
- **零调用降级**：无启用小脑或总开关关闭时不发起任何网络调用，既省成本也保住「停用即回滚」语义。
- **单例复用**：`SystemOneCerebellumDao` 通过 `OnceLock` 全局单例，`reqwest::Client` 复用连接池（`pkg::http::presets::llm()`）。

**章节来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/dal/brain.rs](src/service/dal/brain.rs)
- [src/service/dao/cerebellum/client.rs#L23-L38](src/service/dao/cerebellum/client.rs#L23-L38)
- [src/service/dao/cerebellum/mod.rs#L45-L57](src/service/dao/cerebellum/mod.rs#L45-L57)

## 故障排查指南
- **症状一：小脑路由完全未生效（日志中无 `cerebellum_route` 记录，请求行为与未接入时一致）**
  - 起始锚点：[src/service/domain/runtime/think_loop.rs](src/service/domain/runtime/think_loop.rs) 的 `brain.cerebellum` 判空分支（未装配直接不进路由）。
  - 次级排查：确认默认小脑是否真的装配成功——查 `get_default_cerebellum_provider`（[src/service/dao/model_provider/sqlite.rs](src/service/dao/model_provider/sqlite.rs)）的条件：`capability=Decision` + `status=Normal` + `api_key` 非空。⚠️ 生产路径外层已判 `brain.cerebellum.is_some()`，所以现场看不到 `NoProvider` 里的「未装配」分支；能看到的只有「已装配但 `api_key` 为空 / DAO 单例未初始化」。其次确认 `enable_cerebellum_route` 是否被显式关为 `false`（Agent 级回滚开关，日志会写 `degraded_reason=disabled`），以及 `wake_brain` 是否走了 Local 分支（Cli/Remote 恒为 `None`）。

- **症状二：路由频繁 `Skip{CallError}` / `Skip{Timeout}`（小脑结果从不被采纳）**
  - 起点锚点：[src/service/dal/brain.rs](src/service/dal/brain.rs) 的超时/失败分级（`Timeout` / `CallError` 在 DAL 判定）+ [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs) 的降级日志。
  - 次级排查：① 检查 provider 配置——`api_key` 或 `base_url` 为空都会在 `resolve_endpoint` 直接硬错误（[src/service/dao/cerebellum/client.rs#L46-L70](src/service/dao/cerebellum/client.rs#L46-L70)），后端不提供默认域名；② 检查 `config.timeout_ms` 是否被设得过小而频繁触发超时，或所配端点连通性/鉴权问题（`skip` 日志的 `degraded_reason=timeout` vs `call_error` 可区分）；③ 关注 `model_call_error` 映射的 401/403（鉴权）与 5xx（服务端）提示。

- **症状三：小脑返回正常但始终 `Skip{UnsupportedAnswer}`（决策永不生效）**
  - 起点锚点：[src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs) 的 `translate()` 纯函数。
  - 次级排查：① 响应 `answers` 的键必须等于 `route_policy().primary_qid()` 的返回值，即 **`route.primary`**（`{scene}.primary` 约定，scene 常量 = `ROUTE_SCENE`）——键字面量漂移会被 `pick_one` 当成「没答」；选项 id 必须是 `trivial_direct` / `cortex_needed`，否则落入 `_ => Skip{UnsupportedAnswer}`；② 确认答案类型为 `choice`（`score`/`noul` 会被判为不支持）；③ 若顶层缺 `answers` 或 `answers` 非对象，client 会直接硬错误（[src/service/dao/cerebellum/client.rs](src/service/dao/cerebellum/client.rs)）。

- **症状四：`trivial_direct` 高置信结论不直回（仍进入完整主循环）**
  - 起点锚点：[src/service/domain/runtime/think_loop.rs#L308-L324](src/service/domain/runtime/think_loop.rs#L308-L324) 的 `Direct` 分支。
  - 次级排查：`Direct` 只有当 `cerebellum_trivial_direct=true` 才会短路主循环；该开关默认 `false`（[src/models/agent.rs#L80-L86](src/models/agent.rs#L80-L86)），开关关闭时「既不直回也不注入」属保守口径而非故障。

- **症状五：`Inject` 未按预期改变回答质量（增强提示似乎没生效）**
  - 起点锚点：[src/service/domain/runtime/think_loop.rs#L326-L333](src/service/domain/runtime/think_loop.rs#L326-L333) 的 `Inject` 分支。
  - 次级排查：`Inject` 只向消息序列头部插入一条 `ChatMessage::System`（`CORTEX_BOOST_TEMPLATE`），cortex 主循环照常执行——若误期望其「替代主循环」则属认知偏差；`Direct` 与 `Inject` 的阈值同为 `CEREBELLUM_ROUTE_CONFIDENCE_THRESHOLD = 0.85`，低置信两向都不动作。

**章节来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/domain/runtime/think_loop.rs#L288-L337](src/service/domain/runtime/think_loop.rs#L288-L337)
- [src/service/dao/cerebellum/client.rs#L45-L58](src/service/dao/cerebellum/client.rs#L45-L58)
- [src/service/dao/model_provider/sqlite.rs#L236-L262](src/service/dao/model_provider/sqlite.rs#L236-L262)
- [src/models/agent.rs#L80-L86](src/models/agent.rs#L80-L86)

## 结论
小脑快判断以「协议 DTO（common）→ client → 默认小脑获取 → Brain 注入 → 决策执行（`BrainDal::decide`）→ 运行时三分类」六段实现了一次几乎零成本的意图快判断。它自 2026-11 起同时是「决策策略引擎」的第一个信号型场景：问什么由 `PickOnePolicy` 声明，执行在 DAL，翻译在 Domain。它让寒暄/简单确认类请求不必付出完整多轮 cortex 主循环的 token 与延迟成本，同时保持绝对安全——三层降级（无小脑 / 调用失败或超时 / 低置信）全部收敛为「静默跳过 = 现状」，且可通过管理面停用默认小脑一键全局回滚（`brain.cerebellum` 变 `None` 即断链，零代码零重启）。结果默认只增强不替代（`Inject` 插 System 提示、`Direct` 直回默认关），把「是否放开直回」的决策留给 Spike 实测与灰度。协议口径当前未经真实端点实测，连通性 Spike 顺延至凭据到位后集中纠偏。

## 附录：协议编解码与关键流程

### System One 协议编解码链路
```mermaid
flowchart LR
Q["CerebellumQuestion<br/>{type, instructions, criteria?}"] --> V{"validate()<br/>类型×criteria 形态 + 数量边界"}
V --> |不合规| E1["ConfigInvalid（本地硬错误）"]
V --> |合规| Req["CerebellumRequest<br/>{model=po.model_name, state, questions}"]
Req --> Post["POST {base}/systemone<br/>Bearer api_key, timeout=config.timeout_ms ?? 5000ms"]
Post --> Resp["CerebellumResponse<br/>{model, answers, usage?}"]
Resp --> SV{"顶层 answers 存在且为对象 ?"}
SV --> |否| E2["硬错误 Internal"]
SV --> |是| Parse["逐答案解析：失败容错跳过 + log_warn"]
Parse --> Res["ThinkFastResult{answers, usage}"]
```

**图表来源**
- [common/src/api/cerebellum.rs](common/src/api/cerebellum.rs)
- [src/service/dao/cerebellum/client.rs#L60-L157](src/service/dao/cerebellum/client.rs#L60-L157)

### 路由决策三分类与 think_loop 动作对照
```mermaid
stateDiagram-v2
[*] --> Skip
Skip --> Direct : trivial_direct 且 confidence>=0.85
Skip --> Inject : cortex_needed 且 confidence>=0.85
Direct --> FinalReturn : 开关 cerebellum_trivial_direct=true
Direct --> Continue : 开关关闭：不直回不注入
Inject --> Continue : messages.insert(0, System)
Continue --> [*] : 进入 cortex 主循环
FinalReturn --> [*] : ThinkLoopResult：Final
```

**图表来源**
- [src/service/domain/runtime/cerebellum_router.rs](src/service/domain/runtime/cerebellum_router.rs)
- [src/service/domain/runtime/think_loop.rs#L308-L337](src/service/domain/runtime/think_loop.rs#L308-L337)

---

### 本文关联的文档
- 📐 Design: docs/design/runtime_design.md
- 🎴 RAG 卡: docs/wiki/knowledge/zh/小脑快判断（Cerebellum）：System One 协议 DTO + SystemOneCerebellumDao client + 默认小脑获取 + 运行时快判断路由三分类/小脑快判断（Cerebellum）：System One 协议 DTO + SystemOneCerebellumDao client + 默认小脑获取 + 运行时快判断路由三分类.md
- 📄 关联长文: docs/wiki/zh/content/核心模块/服务层/领域层/运行时领域.md

---

### 更新摘要（2026-09-30，base b82d3f7f→8fa050d0）
**主题**：小脑快判断（Cerebellum / System One）能力首次落地
**关键变更**：
1. 新增 System One 协议 DTO 与 client（`src/models/cerebellum_types.rs` + `src/service/dao/cerebellum/{mod,client}.rs`）
2. 新增枚举 `ProviderType::Jev=8` / `ModelCapability::Decision=2`（尾部追加免 migration）
3. 新增默认小脑获取 `get_default_cerebellum_provider` + `Brain.cerebellum` 字段与 `wake_brain` 注入
4. 新增运行时路由三分类 `cerebellum_router.rs`（Direct/Inject/Skip + 三层降级）与 `think_loop.rs` 首轮前单点接线
5. `AgentRuntimeConfig` 新增 `enable_cerebellum_route`(默认 true) / `cerebellum_trivial_direct`(默认 false) 双开关
**涉及 RAG 卡**：小脑快判断（Cerebellum）卡（本次新建）

---

### 更新摘要（2026-11-12，思考强度改「相对偏移」）
**主题**：`thinking_strength` 不再让小脑凭空给 0–100 绝对分，改为以当前配置基准为锚判相对偏移
**触发**：线上实测（2026-11-12）73 次选中全部落在 19–58、中位 46、置信中位 0.81，连 34K token 的长任务也只给 58；且 `runner::resolve_call_options` 把小脑绝对分排在显式配置前面，管理员配的 `thinking_intensity=100` 被静默换成 46（实际下发中位 56）。绝对值题的语义锚点上端太重 + `score` 概率加权向中回归 ⇒ 判别力被压平。**这是「判据与量纲」的错配，与下一条摘要的「state 信息不足」是两件独立的事，两处都要修**
**关键变更**：
1. `common/src/enums/thinking_intensity.rs`——新增 `offset_with_headroom(delta, max_delta)`：`shift = clamp(delta, ±max_delta) × min(1, headroom/max_delta)`，朝上的 headroom=`100-base`、朝下=`base`。基准越近极值越难朝该方向动（base=100 正向不动、反向不放大），结果恒在 0–100
2. `src/service/domain/runtime/thinking_strength.rs`——`LEVELS` 换成 11 条相对偏移锚点（-50…0…+50）；`instructions(base)` 动态生成判据，写明**当前配置基准值**、**0–100 值域 / 100 是最大值**、偏移按剩余空间折算；`strength_base(brain)` 成为配置基准唯一取值口（Agent 覆盖 → Provider → DEFAULT=50）；力度分减 50 得 `delta`，折算后产出 `ThinkingIntensity`，日志新增 `delta` / `base` / `force`。**state 的块序见下一条摘要**（本次提交时的「当前场景」单键已被多块装配取代）
3. `src/pkg/policy/forms/mod.rs`——`ScorePolicy.instructions` 从 `&'static str` 放宽为 `String`（`new` 收 `impl Into<String>`），让判据可携带本次运行事实；其余形态仍是编译期常量
4. `src/service/domain/runtime/think_round/runner.rs`——`resolve_call_options` 的基准降级路径改走 `strength_base`，能力开关 / 场景偏移 / 动态偏移 / 绝对强度通道全部不动
**口径**：`base=50` 时新映射与旧线性偏移逐位等价（旧断言不变）；`base=100` 时正向 `delta` 完全不动、负向一个量程最多减 50 分。相对判断下 `score` 的向中回归变成 `delta≈0` ⇒ 保持配置基准，判不准则不动（旧链路是拉到 46）
**护栏**：common 3 条（中位 1:1 / 极值不越界 / 力度钳制）+ `thinking_strength_tests.rs` 6 条（量程对齐、题面带基准与上限、配置 100 正反方向、中位 1:1、同力度近上限压缩、基准取值链）
**边界**：只改强度判据与折算，不动题型（`score`）、不动超时 / 配额 / 降级链、不动轨迹 `decision`（仍是折算后的绝对分，看板不用改）；生产库里显式配的 100 不改数据

---

### 更新摘要（2026-11-12，思考强度小脑补齐节点上下文）
**主题**：`thinking_strength` 的 state 从「只塞最后一条 User 文本」升级为「节点现场 + 强度原值 + 输入要点」的多块装配，判据以节点目标与输入要点为主要依据
**触发**：上一条改造只换了判据量纲，输入面没动。旧 `select` 把 `last_user_text` 单独塞进单键 `context`，五个 `ThinkingScene` 共用「请判断用户这条消息需要多深的思考」题面；而 `summary` / `compact` / `settle` 根本没有「用户这条消息」——那条 User 是整份拼装 Prompt（工作摘要 / 完整对话 / 待沉淀队列），34K token 的长输入就是这么来的。没有节点位置、目标、原值与背景，模型只能按文本长短给分，五个 phase 中位全是 46
**关键变更**：
1. `src/service/domain/runtime/think_loop.rs`——新增 `StrengthNodeContext<'a>` 透传节点现场：`messages`（大脑实际看到的整个序列，含 System / Tool / 历史）、`tool_count`、`start_round` / `max_rounds`（跨压缩累计的轮次进度）、`dynamic_offset`、`force_intensity`。全是借用 / 标量，`select` 只在本次决策期间读，不改消息
2. `src/service/domain/runtime/thinking_strength.rs`——新增**专用装配** `render_strength_context(...)`，不复用 `context::render_for`：其余五个通用决策点只要「有没有价值 / 要不要回」，一条用户消息够用；强度要判「这个节点这一次该多深」，块序不同，硬塞进通用装配会把新块排到最先被砍的尾部。块序固定为 ①「当前节点」②「强度原值」③「节点输入要点」④「当前用户消息」（带语义标注）⑤「会话身份」⑥「最近对话」
3. 同文件新增 `node_goal(thought)`：五个场景各自写清「节点位置 + 真实目标 + 预期产出」（awaken 多轮执行 / intent-analyze 单轮轻量 / summary 覆盖与忠实 / compact 信息保全、规模是主要负担 / settle 关联与抽象且已有 +30 偏移）；`user_message_semantics(thought)` 逐场景标注那条 User 到底是不是用户原话
4. 同文件新增 `baseline_block(...)`：相对判断的锚点**不是裸 `base`**，而是「不调整时的下发值」`base.offset(场景固定偏移 + 意图动态偏移)`——只报 base 会拿一个永远不会真正出现的值当参照（settle 的 +30 上尤其失真）。块内同时给出基准来源（Agent 覆盖 / Provider / 平台默认 50，与 `strength_base` 同一条取值链）、可调空间、可用工具数、`force_intensity` 覆盖时「本次判断不会下发、仅留痕」
5. `src/service/domain/runtime/cerebellum_context.rs`——新增 `node_message_facts(messages, snippet_tokens)` + `collect_section_titles` / `section_excerpt`：从传入节点的消息序列结构化提取消息条数与角色分布、估算 token、大脑已注入的 `【…】` 背景区块标题、任务上下文 / 项目上下文 / 输入理解结果摘要、已发起的工具调用与工具名计数、最近动作（时间正序）。复用 `ChatMessage::to_summary_text`，**不把 base64 图片 / `encrypted_content` 带进小脑请求**
6. `src/service/domain/runtime/thinking_strength.rs`——`instructions(base)` 补上 state 各块的**优先级**与「以『当前节点的目标 + 节点输入要点』为主要依据，不要只看用户消息的文字长短或措辞」；少了优先级说明，模型会退回只看最后一条消息
7. 容量治理：`ContextBundle::render_within` 是**从尾部整块砍**，所以高价值块前置；但只靠它不够——过长的要点块会被连根砍掉，故 `node_facts_body` 先裁到「正文池的一半」、`truncated_user_message` 按 `PENDING_REPLY_BP` 份额自截，两者都带可见截断标注。容量未配（`None`）⇒ 不截，与 `render_within` / `node_message_facts` 同口径。日志新增 `context_tokens` / `node_messages` / `tool_count`
8. `select(...)` / `select_with_default_dao(...)` 增加 `node: StrengthNodeContext<'_>` 参数；`thinking_strength_tests.rs` / `cerebellum_log_tests.rs` 的调用点补 `StrengthNodeContext::default()`
**口径**：题型仍是 `score` + 11 条相对锚点，折算仍走 `offset_with_headroom`；`runner::resolve_call_options` 与轨迹 `decision` 不动。通用 `render_for` 继续服务其余五个决策点，本次只给强度开专用装配，不把新块塞进公共路径
**护栏**（`thinking_strength_tests.rs` +6）：`strength_context_puts_high_value_blocks_before_user_message` / `node_goal_differs_across_all_five_stages` / `baseline_block_reports_the_value_that_would_actually_be_sent` / `node_message_facts_extract_structure_without_secrets` / `tight_capacity_keeps_node_baseline_and_facts_and_truncates_long_prompt` / `instructions_prioritize_node_goal_and_input_facts`
**验证状态**（2026-11-12 放行后补齐，全绿）：`cargo test -p ai_orz --lib thinking_strength` **30 passed**（含本次 6 条新护栏）；`cargo test -p ai_orz --lib` **2848 passed**；`cargo test -p ai_orz` 全部 **38 个 target ok**（集成测试 + doctest，真实退出码 0、失败关键字 0）；`cargo test -p common --lib` **419 passed**；`make test-fe` **452 passed**；`make clippy` / `make clippy-fe` / `make fmt-check` 全部通过；`make docs-lint` 704 文件 0 违规；`make wiki-index && make wiki-check` 673 篇 / 192 篇元数据全绿
**clippy 修正**：首次 clippy 报出一处 `derivable_impls`——`StrengthNodeContext<'a>` 的手写 `Default`（`messages: &[]` 等）与 derive 逐字段等价，已改为 `#[derive(Debug, Clone, Copy, Default)]` 并删除手写 impl；行为不变，`thinking_strength_tests` 的 `StrengthNodeContext::default()` 调用点不受影响

---

### 更新摘要（2026-11-12，题面必须携带运行时裁决事实）
**主题**：把「题面讲原则、裁决按另一套数字」列为小脑判据的通用错配，并在 `chain_reply` 落地；`PickOnePolicy` 的题面同时放宽为可携带运行事实
**触发**：与上面两条强度改造同源的第二类事故。`chain_reply` 题面写「`window_depth` / `fatigue` 仅作辅助参考，不得仅因数字偏大选 close」，裁决层却把 `continue` 采纳门槛按窗口深度从 0.60 抬到 0.90 —— 模型看题面以为深度不重要，实际是深度决定它能不能 `continue`。同日生产两次 `close_default(low_confidence)` 都在 `window_depth=1` 且证据完整（`included=1, omitted=0`），不是裁剪误杀，而是「参照系缺失 + 题面裁决错位」
**关键变更**：
1. `src/pkg/policy/forms/mod.rs`——`PickOnePolicy.instructions` 从 `&'static str` 放宽为 `String`（`new` 收 `impl Into<String>`），与 2026-11-12 早些时候改过的 `ScorePolicy` 同一形态。至此**单选 / 分级两种形态都能把本次运行事实写进题面**；其余 6 个 `PickOnePolicy` 接入点仍传编译期字面量，逐字节不变
2. `src/service/domain/runtime/chain_reply.rs`——`decision_frame_note(facts)` / `instructions_for(facts)` 生成完整题面（常量判据 + 本次 `window_depth`、三档实际门槛、低于门槛会按 `close` 兜底收口、深度只决定置信要求）；`pressure_body` 补 `continue_threshold` 行，与题面同源走 `continue_threshold_at`
3. **总账必须跟着题面走**：`question_frame_tokens(instructions)` / `state_pool_tokens(input, instructions)` / `chain_budget_tokens(..., instructions)` 全部按本次题面现算。题面变长后仍按常量段（@4000 实测 573 token）算，会让 `state + 题面` 静默越过 provider 容量 —— 这是「题面动态化」最容易漏的一步
4. state 侧同步补 `## 已交付信息`（全链要点索引 + 重复正文）与 `## 对端视角`（对端身份 / 已收到 / 最新诉求 / 判断主语），给「上文没有的新事实」建立对照面、给 `close` vs `silent` 补上主语；两块按 `VIEWS_BP=5%` 同池分账并计入固定开销。详细块序、容量派生与 6 条护栏见 [消息领域.md](<../../04-对话与消息/C-知识/消息领域.md>) 同日最后一条更新摘要
**口径**：与强度场景 `instructions(base)` 是同一手法，但事实类型不同 —— `base` 是**判据锚点**（判相对偏移必须知道基准），`continue_threshold` 是**裁决参数**（判据不变，只决定采纳要求）。两者都写进题面，state 里再放一份便于模型直接读
**边界**：题型仍是 `PickOne` 三选项、门槛阶梯仍是 0.60→0.90、降级链与 `decision` 值域不动；本次只统一「上下文里写了什么」与「最终按什么裁决」
**验证状态**（2026-11-12，全绿）：`chain_reply` **65 passed**（含 6 条新护栏）；`make ci` 真实退出码 0（后端 lib 2853 / common 419 / 前端 452，`inline_test_lint` 0 违规）；`make wiki-check` 673 篇 / 192 元数据；`dx check` No issues

---

### 更新摘要（2026-11-12，强度锚点单一出口：判断后不再二次叠加场景偏移）【已废弃：被下节「场景重要度先验与兜底分离」取代】
**主题**：场景固定偏移与意图动态偏移既然已写进题面/state 作为节点事实，就必须在**判断之前**并入折算锚点；`runner` 直接采用小脑结论，不再叠加一次
**触发**：重启后实测 8 次新逻辑决策，`base` 全为 100（生产 Agent 显式配 `thinking_intensity=100`），`score` 落在 **98–100、中位 100、均值 99.62**。但 `delta` 其实是 **−2…+29** 且按阶段分层（awaken +24…+29 / intent-analyze +7…+15 / summary −2…−1、置信中位 0.84）—— **判别力已经恢复，是基准顶格让 `offset_with_headroom` 的向上 headroom=0，正偏移全被吃掉**，不是又压平了。顺着排查发现更深一层的口径错配：题面与 `## 强度原值` 都报「不调整时的下发值 = base + 场景/意图偏移」并据此给出可调空间，裁决却按**裸 `base`** 折算，再由 `runner::resolve_call_options` 补一次 `.offset(场景偏移 + 动态偏移)` —— 同一份场景信息用了两次；`settle(+30)` 会把小脑刻意压低的结论整段顶回 100
**关键变更**：
1. `thinking_strength.rs`——新增 `strength_anchor(base, thought, node) = base.offset(场景固定偏移 + 意图动态偏移)` 作为**唯一锚点取值口**；`instructions(anchor)` / `baseline_block` / `select` 的 `offset_with_headroom` / 日志都取这一份。`instructions` 补两句：该数值「已含场景固定偏移与意图动态偏移，即不调整时真正下发的值」、「判断结果**就是最终下发值**，不会再叠加场景或意图偏移」。`LEVELS`、题型、折算公式不动
2. `StrengthChoice` 新增 `anchor: u8`（`base` 保留为配置原值），日志新增 `anchor` 字段；排障可一眼区分「配置原值 / 判断锚点 / 最终下发值」三者
3. `think_round/runner.rs`——`resolve_call_options` 有结论时 **直接返回 `cerebellum_strength`**；仅降级（`None`）时由 runner 自己重建 `strength_base(brain).offset(场景偏移 + 动态偏移)`。`force_intensity` 绝对通道与 Provider 能力开关（未配 `thinking_intensity` 则整链不下发）逐字节不变
4. `runner.rs` / `think_loop.rs` / `types.rs` / `chain_reply.rs` 的链路注释同步改为「配置基准 + 场景/意图偏移 = 锚点 → 相对偏移折算 = 最终下发值」
**口径**：`settle(+30)` 的 `base=60` 例子——旧口径按裸 base 折算 `60+16=76` 再 `+30` ⇒ **100**（小脑判断被抹平）；新口径锚点 90、向上剩余 10/50 ⇒ `+20` 只兑现 `+4` ⇒ **94**。配置原值 100 时向上饱和是设计结果（基准权威），要更大区分度应把基准调到中间值，而不是改折算规则
**运维观察**：基准顶格时小脑等价于「只能减、不能加」的单向调节器。以本次 8 条 `delta` 反推，基准 70 ⇒ 下发约 68–87（跨度 19）、基准 60 ⇒ 58–83（跨度 25）、基准 50 ⇒ 48–79（跨度 31，双向 1:1）。且基准降低后 `settle` 的锚点不再顶到 100，沉降阶段的判断才真正生效。生产库配置属数据侧操作，本次**未改动**
**边界**：不改题型、不改 `LEVELS`、不改 `offset_with_headroom`、不改降级链 / `force_intensity` / 能力开关、不改轨迹 `decision` 值域（仍是最终下发值，看板不用改）
**护栏**（+5）：`strength_anchor_includes_scene_and_intent_offsets` / `settle_anchor_folds_delta_without_second_offset`（94 vs 旧口径 100 的反事实）/ `instructions_use_anchor_not_raw_base` / `select_folds_delta_on_scene_anchor_and_reports_it`（端到端 Settle）/ `cerebellum_strength_is_final_and_not_offset_again`（runner 侧反事实）；`runner_tests` 原「小脑值之后仍叠加场景偏移」断言改写为「小脑值即最终值」，降级路径仍单独钉死
**验证状态**（2026-11-12，全绿）：`cargo test -p ai_orz --lib thinking_strength` **34 passed**（含 4 条新护栏）、`--lib runner` **13 passed**；`make ci` 真实退出码 **0**（fmt-check / clippy / clippy-fe / docs-lint / inline-test-lint 全过；后端 lib、common、前端 452 与各集成 / doctest target 全 ok）；`make wiki-index && make wiki-check` 673 篇 / 192 篇元数据全合规。首轮 `make ci` 曾因新增模块头注释的 doc 列表续行缩进报 2 处 `clippy::doc_lazy_continuation`，已把「`+ 场景固定偏移`」改成「`加场景固定偏移与意图动态偏移`」消除列表解析后重跑通过

---

### 更新摘要（2026-11-12，场景重要度先验与兜底分离：小脑结论优先）【现行口径】
**主题**：既然场景上下文已经进题面/state，就把「场景重要度」直接告诉小脑；判断有结论时完全以它为准，默认场景偏移只在判断失败 / 降级时兜底生效
**触发**：上一节把场景/意图偏移在判断前硬并入锚点后，生产仍观察到 `score` 98–100 的顶格饱和；进一步分析发现「默认偏移被当成基准的一部分」会让模型倾向选「与基准相当」，且基准顶格时向上 headroom=0、正偏移根本兑现不了。AMan 二次拍板：把偏移从硬加成改成「重要度提示 + 默认建议值」，以小脑结论为准，失败才用默认偏移兜底
**口径**：
```text
base     = Agent 覆盖 → Provider 基准 → DEFAULT(50)    （判断/折算锚点）
fallback = base.offset(场景固定偏移 + 意图动态偏移)     （默认建议值，仅无结论时下发）
delta    = 小脑相对偏移，量程 [-50, +50]
result   = base.offset_with_headroom(delta, 50)        （最终下发值）
```
**关键变更**：
1. `thinking_strength.rs`——`strength_anchor` 改名 `strength_fallback(base, fixed, dynamic)`，语义从「唯一折算锚点」变成「默认建议值 / 兜底值」；`select` 的折算改回**裸 `base`**，`fallback` 不参与有结论时的计算。新增 `scene_importance(thought)` 为五个阶段各写一句重要度说明（Settle 明确「高 / 默认建议 +30」），题面与 `## 强度原值` 同源
2. `instructions(base, fallback, importance)`——报裸基准，写明场景重要度与默认建议值，并明确「默认建议只是先验、**不是必须兑现**：若本次不需要那么深就直接给负值或选与基准相当，以你的判断为准；只有本次没给出可用结论时系统才回退到默认建议值」；保留「0–100、100 是最大值」「按剩余空间折算」「判断结果就是最终下发值、不再叠加偏移」。`baseline_block` 的「可调空间」改按裸 `base` 报
3. `StrengthChoice.anchor: u8` 改名 `fallback: u8`，日志 `anchor` 改 `fallback`；`base` 仍是配置原值兼折算锚点。排障看 `base` / `fallback` / `delta` / `force` / `score`
4. `think_round/runner.rs`——有结论仍直接采用；`None` 时改调 `strength_fallback(strength_base(brain), scene.thinking_intensity_offset(), dynamic_offset)`，与题面/state 共用同一取值口。`force_intensity` 绝对通道与 Provider 能力开关不变
5. `types.rs` / `common/enums/thinking_intensity.rs` / `wake_gate.rs` / `legacy_awaken/backend.rs` / `chain_reply.rs` 的链路注释同步
**反事实**：`base=60` + Settle(+30) + `delta=+20`：硬并入锚点时代下发 **94**（锚点 90 只剩 10/50 空间），现在按裸基准 60 折算 ⇒ **76**，明显低于默认建议 90；`delta=-30` 且 `fallback=100` 时下发 **30**，默认建议不托底
**边界**：题型 `score`、`LEVELS`(-50…+50)、`offset_with_headroom`、配额/超时/降级链、`force_intensity`、Provider 能力开关、轨迹 `decision` 值域全部不动；生产库配置未改
**护栏**（新增/改写 8 条）：`strength_fallback_includes_scene_and_intent_offsets` / `fallback_does_not_fold_into_the_judgment_anchor`（76 vs 旧 94 的反事实）/ `instructions_use_raw_base_and_report_fallback_as_advice` / `select_folds_delta_on_raw_base_and_reports_fallback` / `shallow_judgment_beats_the_default_advice`（fallback=100 却下发 30）/ `scene_importance_explains_the_default_offset`（五阶段去重）/ `instructions_declare_current_base_and_the_ceiling` / `baseline_block_separates_judgment_base_from_default_advice`；`runner_tests` 的「小脑值即最终值」与降级兜底断言保留
**验证状态**：聚焦 `thinking_strength` **36 passed**、`runner` **13 passed**；全量门禁与 wiki 校验见本日工作日志

---

### 更新摘要（2026-12-09，删除入口门 / 入口池路由）【现行口径】
**主题**：移除 `entry_gate` / `entry_pool` 两个决策点（`cerebellum_router.rs` 整模块），节省每次思考循环固定多付的一次小脑调用
**触发**：入口门只对「在线性询问 / 连通性测试 / 纯标点」三类判无价值，其余全部 `Proceed`（空操作）；它挂在 `run_think_loop` 上，而 compact / summary / settle / intent / reflex 也共用该函数，这些场景的「最后一条 User」是整份拼装 Prompt，判据几乎必然 `Proceed`，属纯浪费。同时它与 `wake_gate`（浅答 = 1 轮真回答）功能重叠，误判成本却更高（用户只收到固定话术），并与 `thinking_strength` / `memory_relevance` 抢同一本 per-run 配额
**关键变更**：
1. 删除 `src/service/domain/runtime/cerebellum_router.rs` 与其单测；`run_think_loop` 去掉入口门 / 池接线（约 110 行）及 `brain_dal` 的强制取用
2. `bootstrap`（装配为空）留痕常量内联到 `think_loop.rs`，语义与取值不变
3. 前端的 `entry_gate` / `entry_pool` 场景文案保留，仅用于渲染历史轨迹；新轨迹不再产生这两个 scene
4. 琐碎消息的「省成本」职责由 `wake_gate` 浅答承接：仍是 1 轮真实回复，而不是固定话术
**边界**：`thinking_strength` / `memory_relevance` / `inbox_*` / `chain_reply` / `relevance_gate` / `reflex_decision` 全部保留，题型、超时、配额与降级链不动
**验证**：`cargo check -p ai_orz --lib`、`make clippy`、`make fmt-check`、`make docs-lint` 全通过；`cargo test -p ai_orz --lib think_loop` **24 passed**

---

### 更新摘要（2026-12-12，删除 intent_gate / wake_gate 两个成本门）【现行口径】
**主题**：移除意图分析前置门与唤醒后浅答门，消除与意图识别阶段的重复分流。
**触发**：意图识别阶段（Phase 1）已经产出三样分流结论——`direct_answer`（直答短路，从 `intent` 直连 `consolidate`）、`thinking_intensity_offset`（强度分流，按意图类型给出相对偏移）、`retrieved_context`/`related_skills`（检索裁剪）。在此之前用小脑判「值不值得做意图分析」（`intent_gate`）、之后用小脑判「能不能浅答」（`wake_gate`），都是对同一条消息再把一次关，白付两次小脑调用；而且这两个门的降级路径一律走原逻辑，配了也只在命中狭窄黑名单时才改变行为，性价比极低。
**关键变更**：
1. 删除 `intent_gate.rs` + 单测、`wake_gate.rs` + 单测；`analyze_input_intent_inner` 入口只保留**纯本地判空**零信息量短路（零调用、零配额），不做任何语义价值判断。
2. `DeliberateNode` 的轮次上限直接用 `effective_max_rounds()`，不再问小脑；`force_intensity` 绝对强度通道（types / backend / runner / think_loop / thinking_strength / 集成测试）整条删除——它只有浅答门一个写入方，留着就是永远 `None` 的死参数。
3. `DeliberateNodeInput` 上只被浅答门用到的 `message` / `trace_sink` / `brain_dal` 三个 trait 方法一并删除。
**边界**：`thinking_strength` / `chain_reply` / `summary_gate` / `memory_relevance` / `inbox_*` / `reflex_decision` 全部保留——它们判断的是「思考多深 / 要不要续答 / 要不要压记忆 / 消息相关性」，不是意图阶段已经做过的选路，题型、超时、配额与降级链不动。`consumer/wake_gate_policy` 是同名不同物（任务依赖门闩，不调小脑），也不受影响。
**验证**：`cargo check -p ai_orz --all-targets` 零 warning 零 error；全量门禁见当日工作日志。

---

### 更新摘要（2026-12-12，思考强度「一轮判一次」）【现行口径】
**主题**：强度判定从「每个 think loop 入口各判一次」收敛为「意图之后判一次、本轮后续节点复用」，直接砍掉一轮里重复的决策模型调用。
**触发**：一次用户唤醒会串起 intent-analyze → deliberate → discover → compact 多个 `run_think_loop`，旧实现每次入口都判一次强度（直答轮在意图阶段白判一次然后短路，更浪费）。意图识别已经产出 `direct_answer`（直答 / 澄清在 `intent_node` 短路）与 `thinking_intensity_offset`，强度判定理应排在它之后，且只需一次。
**关键变更**：
1. `GraphRuntime` 新增强度槽位 `StrengthSlot`（三态：`Pending` / `Selected(intensity)` / `Degraded`），生命周期随 awaken 图；`StrengthSlot` 是 `Arc<Mutex<_>>` 包装，克隆共享同一把锁，锁中毒按 `Degraded` 处理（杜绝失败后重复问小脑）。
2. `run_think_loop` 入口判定收敛到 `resolve_thinking_strength`：槽里已判（含降级）直接复用；`IntentAnalyze` / `Settle` 不判，走 `resolve_call_options` 的 `fallback`；awaken 主链首次（deliberate）判一次写槽；Reflex / 无槽场景每次各判一次（每次唤醒实际情况不同，判定仍有价值）。
3. `ThinkLoopParams` 新增独立 `strength_slot` 字段——与 `runtime` 分开，后者控制轮级图是否插 `poll_round`，给 discover / compact 用了会误插节点。deliberate / discover / 图内 compact 都透传同一槽，后者不再各自判。
4. 睡眠场景偏移 `ThinkingScene::thinking_intensity_offset()`：`Settle +30 → +50`（大脑最活跃、无人值守地归纳知识 / 技能，固定走基准 +50；不再判小脑）。`summary` / `compact` 偏移仍为 0。
**边界**：题型 `score`、`LEVELS`(-50…+50)、`offset_with_headroom`、裸基准折算、Provider 能力开关、trace 值域全部不动；`select()` 仍是唯一判定实现，场景化题面保留（Reflex 仍走它）。直答 / 澄清继续在 `intent_node` 短路，零强度判定。
**验证**：`thinking_strength_tests` 新增 2 条槽位护栏（Pending→Selected 共享、Degraded 不被重判）；全量门禁见当日工作日志。

---

### 更新摘要（2026-12-12，回意图 = 新轮次：结转审题 + 新判定覆盖）【现行口径】
**主题**：`poll` 判定「用户否定意图」而回 `intent` 时算**新一轮**。上一轮 deliberate 的判定值结转下来供新轮 intent 审题用（取与基准的更大值），新轮 deliberate 带完整历史重新判一次、判出什么就用什么（后续全轮沿用）。
**触发**：回意图通常由「上次结论有问题」或「有新输入」触发，两者都需要带着上一轮的上下文继续思考。若新输入让问题更复杂，思考强度不该降；若上一轮判得深、新一轮审题反而变浅也不合理。故审题取 `max(上一轮, 基准)`；执行阶段小脑已看到旧输入+新输入，新判定是更完整的结论，直接覆盖、不再与旧值比大小。
**关键变更**：
1. `StrengthSlot` 从单 verdict 扩为 `{verdict, carried}` 两把锁：`carry_to_new_round()` 把上一轮 `Selected(v)` → `carried=v`、verdict 打回 `Pending`（`Degraded`/`Pending` → carried 清空或保留旧值，连续回意图不丢值）。
2. `PollNodeInput::advance_revision`（回 intent 的语义入口）附带结转：`AwakenDeps` 实现里先 `carry_strength_to_new_round()` 再推进收件箱游标；`poll_front` / `poll_exit` 两条 reinterpret 边共用此入口。supplement 回 prepare 仍属同一轮，不结转。
3. 意图阶段（`IntentAnalyze`）带槽（`IntentPhaseInput.strength`，仅回意图重入传、首轮生命周期意图传 `None`）：`resolve_thinking_strength` 把 `IntentAnalyze` 分支提到 verdict 复用之前，用纯函数 `intent_strength(carried, base) = max(carried, base)` 审题，**不判小脑、不写槽**；首轮无 carried ⇒ 配置基准。
4. 新轮 deliberate 读到 verdict=Pending ⇒ 重新判一次并覆盖 verdict（`Selected(new)` 直接落，不与 carried 比大小——新判定已含旧输入+新输入）。discover / 图内 compact 继续复用这一轮的新值。
**边界**：compact 回环、supplement 回 prepare 仍属同一轮，强度照旧复用；意图阶段永远只读 carried、不复用 verdict；`carried` 只影响审题、绝不参与执行阶段的新旧取舍。题型、折算、Provider 能力开关、Reflex 各判各的，均不动。
**验证**：`thinking_strength_tests` 新增 5 条护栏（Selected 结转+重置、新判定低于 carried 仍覆盖、Degraded 清空、Pending 保留、intent_strength 取大）；全量门禁见当日工作日志。

---

### 更新摘要（2026-12-21，awaken 思考强度改由意图识别直出推荐偏移）【现行口径】
**主题**：主思考链（awaken）不再在意图识别之后额外调用小脑判强度——`IntentAnalyze` 已读完输入、前序消息与检索结果，直接在 `IntentAnalysis` JSON 里给出 `thinking_intensity_offset`（-50..+50 相对配置基准的推荐偏移），`resolve_thinking_strength` 按剩余空间折算成最终下发值并写入 `StrengthSlot`，同轮 deliberate / discover / compact / summary 全量复用。
**关键变更**：
1. `src/models/intent_analysis.rs`——新增字段 `thinking_intensity_offset: i32`（`serde(default)`，缺省 0）；删除由 `intent_type` / `confidence` 推导偏移的确定性启发式方法（那只是「意图类型分流」，不是真正的强度推荐）。
2. `src/service/dal/agent/builder/default.rs`——意图 Prompt 字段说明 / 示例 JSON / 增量修订合并协议补 `thinking_intensity_offset`（0 = 与配置基准相当；刻度比照小脑 11 档压缩为 -50/-30/-10/+10/+30/+40/+50 语义锚点；复杂多步取正、简单闲聊取负、拿不准填 0，直答填 0；「按基准剩余空间折算后直接下发」）。同时在静态 SOP 之后、增量修订之前渲染【思考强度配置基准】区块（基准分 + 向上/向下可调空间），基准由 `PromptBuilder::set_thinking_intensity_base` 在 `RuntimeDomainImpl::prompt_builder()` 唯一工厂从 `agent.brain` 注入（`FlatPromptBuilder` 显式转发；未装配大脑跳过不猜）。
3. `src/service/domain/runtime/think_loop.rs`——`resolve_thinking_strength` 新增 `Awaken` 分支：槽位 `Pending` 时用意图推荐偏移经 `strength_from_offset`（`offset_with_headroom(base, offset, 50)`）折算并写 `Selected`，不再调用 `thinking_strength::select`；`Reflex`（无意图阶段）与独立 `Summary`/`Compact` 仍走小脑；`Settle` 仍走配置偏移兜底。
4. `src/service/domain/runtime/legacy_awaken/nodes.rs`——`DeliberateNode` 直接读 `intent.thinking_intensity_offset`；`intent_analyze.rs` 宽容解析同步接该字段。
**边界**：配置基准取值链（Agent → Provider → 50）、剩余空间折算、Provider 能力开关、`strength_fallback`（小脑降级/无槽兜底）均不动；`thinking_strength::select` 与 11 级偏移锚点保留给 Reflex 等场景；`IntentAnalyze` 自身仍不判小脑（首轮 base、回意图 `max(carried, base)`）。
**验证**：`cargo check --all-targets`、`cargo clippy -D warnings`、`cargo fmt --check`、`inline-test-lint` 全绿；`models::intent_analysis` 2 passed、`thinking_strength`/`prompt_builder` 相关 97 passed、`legacy_awaken` 90 passed。
