---
kind: 落地方案
module: 02-Agent运行时
name: Provider协议层与能力DAO解耦重构
title: Provider 协议层与能力 DAO 解耦重构
status: 已完成
scope:
  - src/pkg/provider/**
  - src/service/dao/cortex/**
  - src/service/dao/cerebellum/**
  - src/service/dao/audio/**
  - src/service/domain/runtime/reflex_audio_bridge.rs
  - common/src/enums/provider.rs
related:
  - runtime_design.md
---

# Provider 协议层与能力 DAO 解耦重构

## Context

当前模型接入把三个维度压在两个字段上：

| 维度 | 语义 | 载体 | 现状 |
|---|---|---|---|
| 能力 capability | 业务如何使用（决策/对话/向量/耳朵/嘴巴） | `ModelCapability` | ✅ 已独立 |
| 协议 protocol | 按什么 wire 协议/端点族适配下游 | ✅ 由 provider 实现决定 | ✅ 收敛进 provider（`config.protocol` 已删除） |
| 厂商 provider | 是谁、凭据归谁 | `ProviderType` | ✅ 纯身份标签 |

三处焊死点违反「能力 = 协议交互 → 一个 gateway；provider = 该能力线里的实现选择」：

1. **Jev ↔ Decision + SystemOne**：`cortex/native/mod.rs::provider_type_dao` 对 Jev `panic!`；`get_default_cerebellum_provider` 只按 capability 选却无条件喂 SystemOne client（`{base}/systemone`）。
2. **DoubaoVision ↔ Embedding + multimodal path**：`cortex/native/openai.rs::embed` 里 `if provider_type == DoubaoVision` 改走 `/embeddings/multimodal`。
3. **FastEmbed ↔ Embedding + 本地 transport**：base_url 豁免散落 create/update/initialize 三处 handler；`provider_type_dao` 里 FastEmbed 还是 TODO fallback 到 openai_compatible（实现悬空）。

后果：配置错配能落库、只在运行时炸；新厂商/新协议要改多处 `match`；本地 provider 不自然。

## 目标架构（双轴解耦）

```
业务归一化 + 分发         service/dao（能力 DAO，每能力一个）
  cortex(think) ─┐
  embedding     ─┤── 按 provider_type 选 provider struct ──┐
  decision      ─┤                                          │
                 │                                          ▼
                 │                                   pkg/provider（协议层，纯）
                 │                                   provider struct × 能力 trait
                 │                                   默认方法 = OpenAI 兼容兜底
                 │                                   特殊 provider override path/参数/协议
  asr / tts ─────┴── AsrDao/TtsDao（各自独立 trait + DAO；codec 在 pkg::adapter::audio）
```

- `pkg/provider` 基建层：**不依赖 service/dao**（现状协议实现只依赖 models/pkg/common，已核实），不带业务逻辑（打点留在 DAO/DAL）。
- provider struct 实现哪几个能力 trait，就具备哪几种能力 —— 能力集合由类型系统表达，不再运行时 `match` 猜。
- Rust 无继承：用 **trait 默认方法 + 组合** 实现「继承基础实现 + override」；特殊 provider 可先调默认再改 path/参数（模板方法）。
- `api_flavor`（Responses/ChatCompletions）**保留**：那是同一厂商的同一能力真的有两套 chat 协议，属于 provider 内部的变体选择，DAO 不感知。
- **`config.protocol` 已删除**（2026-12-11 终裁）：协议由「厂商 = 哪套实现」决定，不需要用户再选一次。
  语音能力当前只有 DashScope 原生族一个实现，`openai_compatible` 分支此前只会报 `protocol_mismatch`——
  一个只有唯一正确值的配置项，本质是把实现细节泄漏成用户负担。新增异协议厂商时加 provider struct +
  分发表一行即可，不需要复活配置字段。存量 config JSON 里的 `"protocol"` 键由 serde 忽略，无迁移。

## 能力 trait 分布

`pkg/provider` 里五条协议能力 trait（provider struct 实现集合即能力集合，trait 默认方法 = 兼容兜底）：

| 能力 trait | 方法 | 默认实现 | 特殊 override |
|---|---|---|---|
| `ChatProvider` | `chat(...)` | OpenAI 兼容 chat_completions | Responses flavor；vision 降级在 DAO |
| `EmbeddingProvider` | `embed(...)` | 标准 `/embeddings` | DoubaoVision 多模态；FastEmbed 本地 |
| `DecisionProvider` | `decide(...)` | System One `/systemone` | 未来兼容族决策 provider |
| `AsrProvider` | `transcribe(...)` | DashScope 原生 ASR | 未来异协议 ASR provider |
| `TtsProvider` | `synthesize(...)` | DashScope 原生 TTS | 未来异协议 TTS provider |

业务层（`service/dao`）耳朵/嘴巴两条独立业务线各自一个能力 trait，DAO 实现**不带厂商名**、内部按 provider 分发给上面的协议 trait；codec 在 `pkg::adapter::audio`、transport 在 `pkg::provider::audio_transport`：

| 业务 trait | 方法 | DAO 实现 | 分发目标 |
|---|---|---|---|
| `AsrDao` | `transcribe(...)` | `AsrDaoImpl` | `asr_provider(provider_type)` → `AsrProvider` |
| `TtsDao` | `synthesize(...)` | `TtsDaoImpl` | `tts_provider(provider_type)` → `TtsProvider` |

⚠️ **分层纪律**：DAO 不感知协议（路径 / Bearer 头 / SSE 开关 / base_url 归一全在 `pkg::provider::audio`），只做「按 provider 分发 + 注入 transport」。这是 2026-12-11 二次修正的重点——初版把厂商名与协议编排塞进 DAO，违反双轴解耦，已全部下沉。

## 分阶段落地（每阶段可编译）

- **P0 骨架** ✅：`pkg/provider` 建 3 个能力 trait（Chat/Embedding/Decision）+ provider struct 能力矩阵；纯协议函数 `http.rs`/`responses.rs`/`systemone.rs` 用 `git mv` 下沉（保留历史）；打点留在 DAO。Asr/Tts 在 P3 单独拆为 `AsrDao`/`TtsDao`。
- **P1 Embedding** ✅：DoubaoVision 走 `EmbeddingProvider` override（多模态 path），删 openai.rs 的 `if provider_type`；FastEmbed 不声明远程协议 → 分发返回 None（旧 TODO fallback 消除）。
- **P2 Decision** ✅：SystemOne 作为 `DecisionProvider` 实现；`get_default_cerebellum_provider` 按协议可实现性过滤错配（capability=Decision 但 OpenAI 类型不再被选为默认小脑）。
  ⚠️ 协议族按协议复用，不按厂商白名单：Jev 与通义千问（百炼 MaaS）都打 `/systemone`，两者都必须登记进决策分发表。
  曾只登记 Jev，后果是库里已配好的 Qwen 决策模型在矩阵里「无决策能力」（创建表单不列出）、
  默认小脑自检把它筛掉（`brain.cerebellum = None` → 思考轨迹记「小脑未装配」），而详情页下拉早列了 Qwen。
- **P3 Asr/Tts 双轴解耦** ✅（2026-12-11，含二次修正）：
  - 一次拆 trait：`AudioGateway`（一个 trait 两方向 + 反向 `UnsupportedOperation`）→ `AsrDao`/`TtsDao` 两条业务线；消费方 `reflex_audio_bridge` 从 `Arc<dyn AudioGateway>` 收窄为 `Arc<dyn TtsDao>`，类型系统挡住错配。
  - 二次修正（本次）：初版 DAO 实现用了厂商名（`DashScopeAsrDao`）且自己跑协议编排，违反「DAO 不感知协议」。重做为 —— 协议层 `pkg/provider/audio.rs` 承载校验/base_url/组包/发包/解码 + `AsrProvider`/`TtsProvider` trait + `DashScopeProvider`；`AudioTransport` 与 resolve_* helper 一并下沉到 pkg（`git mv` 保留历史）；DAO 实现改 `AsrDaoImpl`/`TtsDaoImpl`（不带厂商名），只按 provider 分发 + 注入 transport。
  - 收益：加新语音厂商只加 pkg/provider 的 provider struct + 分发表加一行，DAO 与消费方零改动。
- **P4 收敛** ✅：base_url 豁免收敛到 `requires_http_transport(provider_type)` 单一事实源（create/update/initialize 三处调用）；Jev panic 与 FastEmbed 静默 fallback 均改为入口 `Unsupported` 自检。
- **P5 验证** ✅：fmt/clippy/make ci/inline-test-lint 全绿；wiki 索引；工作日志；commit（不 push）。
- **P6 去协议字段 + 能力矩阵** ✅（2026-12-11 追加）：
  - 删除 `AudioProtocol` 枚举、`ModelCapability::requires_explicit_protocol`、`ModelProviderConfig.protocol` 与 `resolve_protocol`、API DTO/handler 的四处 `protocol`、`pkg/provider/audio` 的协议校验与 `protocol_mismatch`。
  - `pkg/provider` 新增能力矩阵单一事实源：`supports_capability` / `supported_capabilities` / `provider_capability_matrix`
    （判据 = **各能力协议分发表确有实现**，不另写映射表、也不收「已声明未接入」的占位）。
  - 新增 `GET /api/v1/finance/model-providers/capabilities` 输出矩阵；`create_model_provider` 用 `supports_capability` 做组合校验（客户端绕过前端也能挡住）。
    初始化向导（`initialize_system`）**同样套用**矩阵（`ensure_capability`）：它走自己的编排、不经过创建 handler，
    若不校验，API 调用方可以把系统初始化成「能配但跑不了」的状态（历史上 FastEmbed 与 OpenAI 决策模型都能这样进库）。
  - 前端创建表单改为**先选提供商 → 再选能力**（能力下拉只渲染矩阵给出的项，并显示「当前组合可用」），删除协议下拉与「能力 → 自动改厂商」的反向纠正；详情页删除协议展示/编辑。
  - **FastEmbed 如实判为无能力**（2026-12-12 审核修正）：本地引擎（`fastembed` crate 已在依赖里、实现尚未落地）
    意味着**运行时根本没有这条能力**。曾用一张 `LOCAL_CAPABILITIES`（「没有协议但声明具备」）与分发表取并集，
    后果是创建放行、`CortexDao::embed` 立刻 `UnsupportedOperation`，而引导页还把 FastEmbed 设成默认向量模型
    ——新用户的第一条路径就撞在这里，正是矩阵要防的「前端放行、运行时 Unsupported」。现已删除该表：
    矩阵只查分发表，FastEmbed 能力清单为空、创建入口明确拒绝、引导页不再提供该选项；
    `requires_http_transport` 的 base_url 豁免保留（它是「本地引擎无 HTTP」这一事实的正确表述，本地实现接入后自动生效）。
    本地引擎落地时：加 `FastEmbedProvider` 并 `impl EmbeddingProvider`，在 `embedding_provider` 分发表加一行即可。
- **P7 配置项 × 能力矩阵** ✅（2026-12-11 追加，同一收敛线的第二维）：
  能力矩阵只回答了「这个厂商能不能配这个能力」；再往里还有一层：**同一个能力下，哪些可选配置项才有意义**。
  此前这一维是散装判据（前端 `if is_agent_cap` / `if !is_embedding` / `if !is_asr && !is_tts`，
  后端完全不做归一化，传什么写什么），已经出过两类错：

  | 配置项 | 旧判据 | 错在哪 |
  |---|---|---|
  | `access_mode` | 前端 `!is_embedding()` 显示、上送时又三元强制 Stream | Decision/Asr/Tts 看到无作用的下拉；「显示条件」与「落盘条件」还不是同一套 |
  | `supports_vision` | 前端 `Agent \|\| Decision` | 漏了 **Embedding 的多模态向量**（`DoubaoVision` 走 `/embeddings/multimodal`）；同判据又让 Asr/Tts 的隐藏变成偶然而非声明 |
  | `api_flavor` / `thinking_intensity` | 前端 `is_agent`，后端无条件落盘 | 客户端绕过前端即可把 chat 专属配置写进 Embedding config（历史上就是把向量化路由错协议的那条路） |
  | `voice` | 前端 `is_tts`，后端无条件落盘且注释自认「依赖不可达」 | 非 Tts 的 config 里躺着永远不生效的键，排障时无法分辨哪条配置真在起作用 |
  | `max_context_length` | 前端判据含 Embedding，后端只做必填校验 | **判反了**：Embedding 的 token 上限是真实输入约束（超长报错/截断），却被当成噪声；真正需要必填的 Asr/Tts 反而被强制要求填 |

  - **单一事实源**：`common::enums::ProviderConfigField`（6 项）+ `ModelCapability::supports_field`，
    真值表写在枚举文档里、由 `config_field_matrix_tests` 逐格锁死（5 能力 × 6 字段）：

    | 配置项 | Agent | Embedding | Decision | Asr | Tts |
    |---|---|---|---|---|---|
    | `ContextWindow` | ✅ | ✅ | ✅ | ❌ | ❌ |
    | `AccessMode` | ✅ | ❌ | ❌ | ❌ | ❌ |
    | `ApiFlavor` | ✅ | ❌ | ❌ | ❌ | ❌ |
    | `SupportsVision` | ✅ | ✅ | ✅ | ❌ | ❌ |
    | `ThinkingIntensity` | ✅ | ❌ | ❌ | ❌ | ❌ |
    | `Voice` | ❌ | ❌ | ❌ | ❌ | ✅ |

    依据（每条都能指出运行时消费点）：`ContextWindow` = Agent 压缩阈值 / Decision 小脑 prompt 预算 /
    **Embedding 输入上限**；`SupportsVision` = Agent chat 多模态消息 / **Embedding 多模态向量端点** /
    Decision 的 state 视觉 part（`dal/brain.rs` 按该能力位剥图并留占位）；`AccessMode`/`ApiFlavor`/
    `ThinkingIntensity` 只存在于 chat 报文；`Voice` 是 TTS 合成参数。
    通用项（`name` / `model_name` / `api_key` / `base_url` / `description`）不进枚举——每个能力都要填，没有矩阵可言。
  - **「可配」≠「必填」**：`supports_field(ContextWindow)` 回答能不能配，
    `requires_context_window()` 回答必不必填；后者是前者的**子集**（有测试锁死）。
    Agent / Decision 必填（缺失 → 压缩阈值退化为 0 → 永不压缩）；Embedding 可配但非必填
    （存量配置没有该字段，强制必填会把已跑通的向量模型判成残缺）。
  - **后端归一化**：`create_model_provider` 对不适用的字段一律 `filter` 成 `None`（**不落盘**，不是 400——config 是稀疏 JSON，
    缺失即缺省）；`update_model_provider` 对不适用的字段**整块跳过**（保持原值，否则「改个名字」会把 thinking_intensity 清掉）。
    capability 在 update 里不可变更，判据恒取库里的现值。
  - **前端同源**：创建表单与详情页/列表徽标全部改调 `cap.supports_field(...)`，删除 `!is_embedding` 这类负面判据
    （负面判据每新增一个能力就静默扩大范围，语音五官当初就是被它误伤成「对话类」）；上送侧从「隐藏时强制塞默认值」
    改为 `then_some(..)`，不再往无关能力的 config 里写 `access_mode:"stream"` / `supports_vision:false` / `api_flavor:"responses"`。
  - **测试口径**：`non_applicable_fields_are_not_persisted` / `update_skips_fields_the_capability_does_not_accept`
    断言的是**落盘 JSON** 而非 DTO——DTO 读侧走 `_or_default()`，「没写」与「写了默认值」在 DTO 上完全同形（假绿陷阱）。
    旧的 `non_tts_voice_is_ignored_not_rejected`（断言「存了但不生效」）已被这条语义取代并删除。

### 收敛 3：业务层不碰 wire 形态（「pkg 换实现，上层零改动」的实测验证）

前两轮把**能力**和**配置项**对齐到了同一判据，但「**参数怎么变成报文**」仍散在业务层。核查后按三类归档：

| 参数类别 | 例子 | 归属 | 判据 |
|---|---|---|---|
| wire 对齐 | 路径、字段名、`type: choice\|score\|noul`、`image_url` part、流式解析 | `pkg/provider` | 只与下游长什么样有关 |
| 调用意图 | 是否带图、超时取哪个、失败怎么翻译、打点 | 能力 DAO | 「我们的参数 → 这次怎么调」，需要读 config 但不需要协议知识 |
| 业务语义 | 压缩阈值、场景选择、重试决策 | DAL / Domain | 产品规则，不是出站转换 |

四处越界与修法：

1. **决策链路的协议翻译整体下沉 DAO**（收益最大）。`CerebellumDao` 原接口收 `(state: Value, questions: BTreeMap<String, CerebellumQuestion>)`、
   返回 `ThinkFastResult { answers: BTreeMap<String, CerebellumAnswer> }` —— 请求和响应两侧都是协议 DTO，
   于是 DAL 里长出了三样东西：`to_protocol`（`QuestionSpec` → `type`/`criteria`）、`to_decision_value`（三型答案 → `DecisionValue`）、
   `downgrade_state_without_vision`（剥 `image_url`）。这三样**没有一样是业务规则**，全部是「下游要什么」。
   现接口改为收 [`DecisionRequest`]、返回 `DecisionCallResult { answers: DecisionAnswers, usage }`，
   三样映射随实现迁入 `dao/cerebellum`（契约测试一并迁走）。DAL 现在一个 `common::api::cerebellum` DTO 都不 import
   （只剩 `CerebellumUsage` / `DegradedReason` 两个**已归一**的计量与降级枚举）。
2. **provider 配置解析收成一个入口**。`pkg/provider/{systemone,openai}` 与 `dao/cortex/native` 各自写
   `serde_json::from_str::<ModelProviderConfig>` + 各自的容错日志；快照侧 `ModelProviderDef` 又写第五份。
   现在统一 `models::model_provider::parse_config`：`ModelProviderPo::config()`（缺省兜底）/ `try_config()`（保留告警）
   都转发它，快照校验也用它 —— 反序列化口径只有一处，不会出现「PO 认、快照不认」（能创建但导不进去）。
3. **「provider 是否启用思考强度」收成 PO 语义方法**。Domain 原写法是 `po.config().thinking_intensity.is_some()`，
   等于让领域层认识配置结构；改为 `po.supports_thinking_intensity()`，开关口径只定义一次。
4. **厂商能力/端点元数据经 DAO 目录暴露**。handler 原直连 `pkg::provider::{supports_capability, requires_http_transport, provider_capability_matrix}`。
   新增 `service/dao/model_provider/catalog.rs` 作为上层唯一查询面，并做一次**语义翻译**：
   `requires_http_transport`（协议事实：走不走网络）→ `requires_base_url`（业务结论：表单这一栏必不必填）。
   目录只转发、不重写判据（有测试逐厂商断言与协议层一致）。

**不动的边界**：wire 字段名与路径不进 DAO（否则新厂商无法复用协议实现）；压缩阈值这类业务规则不下沉
（DAO 一旦有业务逻辑就是规范点名的反模式）；`common::api` 里 `CerebellumUsage` / `DegradedReason` 保持原址
（已被协议层归一成业务口径，挪动只会制造无收益的扇出）。

## 实测记录

- 协议层测试 `pkg::provider::`（含搬迁的 openai/responses/systemone 全部协议单测）：80 passed，零回归。
- 能力矩阵测试 `provider_tests`：6 passed（含 Jev 仅决策、FastEmbed 无远程向量、Responses flavor 切换等回归锁）。
- 关键回归捕获：`chat_provider(Jev, responses_flavor=true)` 初版绕过能力门禁 → 已修为「先判能力集合、再选协议变体」，测试锁死。

## 红线

- ❌ 不改 DB 枚举 `#[repr(i32)]` 判别值（尾部追加约束）。
- ❌ 不再引入「协议」配置字段：协议由 provider 实现决定（同一 provider 有两套协议时在 provider 内部做变体选择，如 `api_flavor`）。
- ❌ 不新增散装的「能力 → 配置项」判据：字段显隐与落盘一律问 `ModelCapability::supports_field(ProviderConfigField)`；
  尤其禁止 `!is_embedding()` 这类负面判据（新增能力时静默扩大范围）与「隐藏时强制塞默认值」（把噪声写进 config）。
- ❌ `pkg/provider` 不依赖 `service/dao|dal|domain`；打点/业务归一化不进协议层。
- ❌ 业务层不 import `pkg/provider` 的协议实现：能力/端点元数据走 `dao::model_provider::catalog`，
  报文形态转换走能力 DAO（决策链路的题型/答案/视觉降级都在 `dao/cerebellum`）。
- ❌ 不各自写 `serde_json::from_str::<ModelProviderConfig>`：解析入口只有 `models::model_provider::parse_config`。
- ❌ 统计打点数量与口径不变（一次 HTTP 一条事件）。
- ✅ 每阶段编译通过、测试不回归；`#[cfg(test)] mod` 放文件末尾；inline test 单文件 ≤200 行。

## 遗留跨任务（已独立落地）

- `video-frame 4 tests`（reflex/video 功能域，纯测试增量）已独立 commit `567b5502`，不混入本协议重构。

## 已知遗留（未在本轮改，需迁移窗口）

- `ProviderType::DoubaoVision` 是**伪厂商**：它表达的是「豆包的多模态向量协议」，而不是一个新的
  服务商，所以会出现在「先选提供商」下拉里。同厂商双协议的另一处（Responses）用的是
  `api_flavor` 变体选择——两种建模方式并存，属于同一语义的两种表达。
  合并方案（`Doubao` + `embedding_flavor`）需要改枚举值并迁移存量 `provider_type=7` 的记录
  （`from_i32` 未知值会落 `default=OpenAI`，静默走错协议），因此本轮不动，待在迁移窗口内做。
- ~~详情页「提供商类型」下拉仍按能力硬编码三组~~ **已修**：改为与创建表单同源的矩阵驱动
  （`provider_type_options` 按 `capabilities` 过滤），顺带解决 ASR / TTS 记录三组都不命中、
  下拉渲染零个 option（类型显示为空且无法更换）的问题；当前存量类型不在矩阵时补一项保回显，
  换类型由后端 update 的「类型 × 能力」校验兜底。

## 验证

```bash
SQLX_OFFLINE=true cargo check --workspace --exclude frontend
cargo clippy -p ai_orz --all-targets -- -D warnings
make ci   # 含 inline-test-lint
```
