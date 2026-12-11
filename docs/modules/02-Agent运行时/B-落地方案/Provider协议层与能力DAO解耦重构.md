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
| 协议 protocol | 按什么 wire 协议/端点族适配下游 | `config.api_flavor` / `config.protocol` | ✅ 已独立、配置驱动 |
| 厂商 provider | 是谁、凭据归谁 | `ProviderType` | ❌ 混入了协议语义 |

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
- `api_flavor`（Responses/ChatCompletions）和 `protocol`（兼容族/原生族）**保留**，降级为 provider struct 内部的协议变体选择，能力 DAO 不感知。存量数据零迁移。

## 能力 trait 分布

`pkg/provider` 里三条协议能力 trait（provider struct 实现集合即能力集合，trait 默认方法 = OpenAI 兼容兜底）：

| 能力 trait | 方法 | 默认实现 | 特殊 override |
|---|---|---|---|
| `ChatProvider` | `chat(...)` | OpenAI 兼容 chat_completions | Responses flavor；vision 降级在 DAO |
| `EmbeddingProvider` | `embed(...)` | 标准 `/embeddings` | DoubaoVision 多模态；FastEmbed 本地 |
| `DecisionProvider` | `decide(...)` | OpenAI 兼容决策（或 unsupported） | Jev SystemOne `/systemone` |

语音两条业务线各自独立成 DAO 层能力 trait（耳朵/嘴巴是两套业务，共享的只是 codec/transport 基建；这样不同 provider 可各自只实现对应能力，类型系统挡住错配）：

| 能力 trait | 方法 | 实现 | 
|---|---|---|
| `AsrDao` | `transcribe(...)` | `DashScopeAsrDao`（DashScope 原生 ASR） |
| `TtsDao` | `synthesize(...)` | `DashScopeTtsDao`（DashScope 原生 TTS） |

codec 在 `pkg::adapter::audio`（纯函数）、协议由 `config.protocol` 显式选择——与上面三条 trait 同属「能力 = 协议交互、provider 只选实现」范式，但不造空 provider trait（YAGNI）。

## 分阶段落地（每阶段可编译）

- **P0 骨架** ✅：`pkg/provider` 建 3 个能力 trait（Chat/Embedding/Decision）+ provider struct 能力矩阵；纯协议函数 `http.rs`/`responses.rs`/`systemone.rs` 用 `git mv` 下沉（保留历史）；打点留在 DAO。Asr/Tts 在 P3 单独拆为 `AsrDao`/`TtsDao`。
- **P1 Embedding** ✅：DoubaoVision 走 `EmbeddingProvider` override（多模态 path），删 openai.rs 的 `if provider_type`；FastEmbed 不声明远程协议 → 分发返回 None（旧 TODO fallback 消除）。
- **P2 Decision** ✅：SystemOne 作为 `DecisionProvider` 实现；`get_default_cerebellum_provider` 按协议可实现性过滤错配（capability=Decision 但 OpenAI 类型不再被选为默认小脑）。
- **P3 Asr/Tts 拆分** ✅（2026-12-11 追加）：`AudioGateway`（一个 trait 两个方向 + 反向 `UnsupportedOperation`）拆成 `AsrDao` / `TtsDao` 两个独立能力 trait；实现 struct 按标准 DAO 命名 `AsrGateway`→`DashScopeAsrDao`、`TtsGateway`→`DashScopeTtsDao`。通用基建（transport / codec / 错误构造 / resolve_*）留在 `audio/mod.rs` 共享。消费方 `reflex_audio_bridge` 从 `Arc<dyn AudioGateway>` 收窄为 `Arc<dyn TtsDao>`（类型上就拿不到 ASR 能力），测试替身同步只实现 `TtsDao`。收益：耳朵/嘴巴两套业务彻底解耦，不同 provider 可各自只实现对应能力 trait，不被迫实现反向方法。
- **P4 收敛** ✅：base_url 豁免收敛到 `requires_http_transport(provider_type)` 单一事实源（create/update/initialize 三处调用）；Jev panic 与 FastEmbed 静默 fallback 均改为入口 `Unsupported` 自检。
- **P5 验证** ✅：fmt/clippy/make ci/inline-test-lint 全绿；wiki 索引；工作日志；commit（不 push）。

## 实测记录

- 协议层测试 `pkg::provider::`（含搬迁的 openai/responses/systemone 全部协议单测）：80 passed，零回归。
- 能力矩阵测试 `provider_tests`：6 passed（含 Jev 仅决策、FastEmbed 无远程向量、Responses flavor 切换等回归锁）。
- 关键回归捕获：`chat_provider(Jev, responses_flavor=true)` 初版绕过能力门禁 → 已修为「先判能力集合、再选协议变体」，测试锁死。

## 红线

- ❌ 不改 DB 枚举 `#[repr(i32)]` 判别值（尾部追加约束）。
- ❌ 不新增协议配置字段；已有 `api_flavor`/`protocol` 只降级不删除。
- ❌ `pkg/provider` 不依赖 `service/dao|dal|domain`；打点/业务归一化不进协议层。
- ❌ 统计打点数量与口径不变（一次 HTTP 一条事件）。
- ✅ 每阶段编译通过、测试不回归；`#[cfg(test)] mod` 放文件末尾；inline test 单文件 ≤200 行。

## 遗留跨任务（已独立落地）

- `video-frame 4 tests`（reflex/video 功能域，纯测试增量）已独立 commit `567b5502`，不混入本协议重构。

## 验证

```bash
SQLX_OFFLINE=true cargo check --workspace --exclude frontend
cargo clippy -p ai_orz --all-targets -- -D warnings
make ci   # 含 inline-test-lint
```
