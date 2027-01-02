//! # 架构说明

> 🎯 **本文档定位**：唯一权威架构总纲（核心概念、实体关系、分层边界、设计哲学）；禁止任何代码细节、禁止 Rust/SQL/bash 代码块——所有 trait/struct/enum 形状定义请直接读对应源文件或 docs/design/ 文档。
>
> 状态：v1.4（2026-10-31 最后更新）
>
> 查阅场景：
> - 讨论架构变更、跨领域影响分析时的共同参照语言
> - 不确定某功能应该放 Domain/DAL/DAO 哪一层时，先查本文 §分层章节再对照 LAYERED 实践文档
> - 理解核心概念（Agent/Brain/Memory/Organization 等实体关系）
>
> 关联文档：
> - [CODE_STANDARDS.md](./CODE_STANDARDS.md) — 编码规范 SSOT（命名/分层/宏/错误/日志等全量规范）
> - [AGENTS.md](AGENTS.md) — Agent 快速入门手册（架构速览 + 开发规范路由表）
> - [LAYERED_ARCHITECTURE_PRACTICE.md](./LAYERED_ARCHITECTURE_PRACTICE.md) — 分层实践与避坑（反模式/实例化展开）
> - [docs/modules/](./modules/) — 15 个能力域知识库，字段级实现细节以 modules/源文件为准
> - [docs/diagrams/ai-orz-architecture.html](docs/diagrams/ai-orz-architecture.html) — 容器级架构总图（模块清单 + 专题子图索引）
> - [docs/diagrams/ai-orz-ontology.html](docs/diagrams/ai-orz-ontology.html) — 本体子系统专题图
> - [docs/diagrams/ai-orz-think-path.html](docs/diagrams/ai-orz-think-path.html) — Soma 神经中枢与轨迹专题图（2026-12-29 图引擎下线后重画：信号 → 中枢路由 → 五 Lane（含 Voice 耳器官）→ round_runner 轮次内核 → 动作效应器 → VoiceOutputEffector 口器官（ThinkDelta → 句读 → 流式 TTS）→ soma_trace 写穿 → query_soma_traces 归并 → 前端时间线；2027-01-01 补工具就绪即派（ThinkStreamEvent::ToolCallReady → emit ToolCall → 中枢直投 ToolPort）；2027-01-01 补瞬时失败有界重试（ThinkError::Transient · THINK_MAX_RETRIES=2 指数退避+抖动 · streamed=正文增量||已早派）与真实 token 水位（压缩只认模型回报 usage.input_tokens，达标后下一轮主动压缩 · text_budget 份额表（容量 100%，不再叠加本地硬顶） · 本地估算改为真实响应校准的 chars_per_token 比例（内存 EMA 更新），压缩整体输入与总结输出直读 usage.input_tokens / usage.output_tokens，发前不做本地裁剪））
> - [docs/diagrams/ai-orz-memory.html](docs/diagrams/ai-orz-memory.html) — 记忆子系统专题图
> - [docs/diagrams/ai-orz-tools.html](docs/diagrams/ai-orz-tools.html) — 工具与技能专题图（三层调用 / 工具壳与子命令 / 动态注入模板 / 策略判定与授权 / 技能装配）
> - [docs/diagrams/ai-orz-tool-context.html](docs/diagrams/ai-orz-tool-context.html) — 工具调用上下文（身份）数据流转专题图（声明 / 解析 / 注入 / 使用四层 + 对局变量注入）
> - [docs/diagrams/ai-orz-aop.html](docs/diagrams/ai-orz-aop.html) — 异步基建专题图（AOP 生产消费事件中心 · 23 个消费者注册）
> - [docs/diagrams/ai-orz-reflex.html](docs/diagrams/ai-orz-reflex.html) — 专注模式专题图（五段主链路 / 脚本主路径与四档决策阶梯 act·cerebellum·tactic·brain / 批量帧协议 / 三型关键帧 / 载体分工 / 主动拉取 / 动作组与元动作 / 对局变量注入 / 反射走 Soma 中枢 Lane::Reflex：ReflexHost 每 Agent 装配 SomaSystem（ReflexProcessor + ReflexFrameSensor + ReflexOutputEffector）；2026-12-29 reflex_graph 已删）
> - [docs/diagrams/ai-orz-org-federation.html](docs/diagrams/ai-orz-org-federation.html) — 组织与权限专题图（含联邦组网）
> - [docs/diagrams/ai-orz-task-project.html](docs/diagrams/ai-orz-task-project.html) — 任务与项目专题图（六态状态机 / 验收闭环 / DAG 依赖就绪判定 / 入口存在性校验 / 制品 / `projects.kind` 项目类型）
> - [docs/diagrams/ai-orz-messaging.html](docs/diagrams/ai-orz-messaging.html) — 对话与消息专题图（渠道入站 / 入站过滤 / 消息编排 / SSE / @ 绑定上下文 / 哨兵单点判定 / 读侧收窄与分页一律下推 SQL / 语音消息一等类型 Audio：仅 1 个音频附件 + 正文 1 条引用，入站不自动 ASR / 消息 SSE 增量更新 message_update：转写回写后按 target_id 通知前端重拉，写入即上屏 / 转写划区（description = 人工说明 + [语音转写] 段）+ listen_audio 缓存复用（force 才重听）+ 资源行注入转写全文（正文已含则只指路） / 项目 ↔ 群会话绑定（message_channel_conversations.project_id / chat_type / display_name，入站 upsert 不覆盖用户绑定）+ 入站「会话绑定优先、渠道 scope_project 兜底」+ 入站身份三级归属（会话绑定行 user_id → 专属渠道 (app_id, open_id) → 渠道归属者；专属渠道拒非绑定发送者）+ 私聊绑用户（message_channel_conversations.user_id，p2p-only、与 project_id 互斥、会话优先覆盖；出站无群目标无引用回复时按 user_id 定向 p2p 会话绑定直发）+ 出站「引用回复 → 来源群（chat_id 反查本 Agent 活跃群渠道）→ 跨渠道唯一值派生 → 项目绑群（逐候选 continue）→ 私聊兜底」（群直发前过渠道 Agent 归属门闩：渠道 agent_id 须等于产出方，不一致降级私聊 / 投影跳过，查渠道失败不放行）+ Agent↔Agent 消息统一在 send_to_agent 里镜像进群（来源群优先，无群上下文不投影；external_key 去重）+ PUT /message-channels/{id}/conversations 对 Agent 开放；投递上下文继承 resolve_message_context（未填继承 ctx · 缺侧仅同项目/同任务补齐 · 空串折叠） / 机器人进群 im.chat.member.bot.added_v1 → lark.bot.added → 群会话记录自动建档（bind_bot_added_conversation）；消息上下文三期（2026-12-26）：链根 trigger 继承（无 reply_to 时从 ctx.trigger_message_id 继承 root/thread/chat，不设 reply_to）+ 知会/框架直发补 reply_to 锚（notify_message_source / notify_agent_failure → message.po.id；A2A 回投 → task.trigger_message_id）+ 发消息工具 / 协作沟通技能 / 提示词补「有明确上下文就补齐 project_id / task_id」；出站引用回复链根兜底（2026-12-27）：`resolve_reply_target` 在父消息无 `external_key`（站内消息）时沿 `root_id` 上溯一次链根（guard：无 root / `root == message.id` / `root == parent_id` → `None`），链根带 `external_key` → 用链根三元组（`external_key` / `thread_id` / `chat_id`）构造 `ReplyTarget`（仍 reply 端点 + `in_thread=true` 落回原话题），链根也无键 → `None` 降级，父有键走原路不变 · 取消思考（2026-12-27）：MessageStatus::Cancelled=5 终态·照常展示（不复活）+ 取消提示消息 cancel_notice 进消息链（to_role=User）+ 前序消息〔用户已取消〕标记与「已取消消息」引导 + 前端「已取消」角标
> - [docs/diagrams/ai-orz-a2a.html](docs/diagrams/ai-orz-a2a.html) — 外部 Agent 接入专题图（A2A v1.0.1 JSON-RPC：SendMessage / GetTask / CancelTask / SendStreamingMessage / 轮询兜底 / 联邦签名）
> - [docs/diagrams/ai-orz-search.html](docs/diagrams/ai-orz-search.html) — 搜索专题图（三路召回 / 属性过滤 / 存储面）
> - [docs/diagrams/ai-orz-stats.html](docs/diagrams/ai-orz-stats.html) — 统计与监控专题图（事件采集 / 聚合 / 看板）
> - [docs/diagrams/ai-orz-schedule.html](docs/diagrams/ai-orz-schedule.html) — 日程与定时调度专题图（四组参数 / occurrence 展开 / 事件驱动派发 / 执行留痕）
> - [docs/diagrams/ai-orz-frontend.html](docs/diagrams/ai-orz-frontend.html) — 前端应用专题图（Dioxus WASM / 页面 / API 客户端 / 专注统一入口弹窗 / 左栏项目列表真分页与按 kind 分型 / 消息 SSE 两类 payload 分流 + 乐观消息同 ID 回填 / Global 无上下文＝与接待 Agent 的 1v1 跨项目上下文；task 锚点三态闸门 · 专注首帧同步派生 · 退出专注/通话即清 URL 场景后缀）
> - [docs/diagrams/ai-orz-infra.html](docs/diagrams/ai-orz-infra.html) — 基础设施与部署专题图（启动装配 / 存储 / 发布）
> - [docs/diagrams/ai-orz-data-model.html](docs/diagrams/ai-orz-data-model.html) — 数据模型 ER 图（三族九表 / 字段来自现网 schema / `projects.kind` 项目类型列 / `agents` 三列器官 provider 绑定：cerebellum·ear·mouth）
> - [docs/diagrams/ai-orz-testing.html](docs/diagrams/ai-orz-testing.html) — 测试与门禁专题图（五道关 / 测试分层 / 文档机检）
> - [docs/diagrams/ai-orz-voice-call.html](docs/diagrams/ai-orz-voice-call.html) — 语音五官专题图（ASR / TTS / 通话 WS 双向流 / 资源生命周期基建 / 面板可见判据 / 2026-12-31 耳·口器官入驻 soma：VoiceProcessor 常驻 Lane::Voice + Utterance → Lane::Think + VoiceOutputEffector 吃 ThinkDelta → 句读 → 复用 tts_stream 流式 TTS + barge-in 取消 Think 通道 / 器官绑定 ear·mouth provider + 标准音色档位（协议层翻译）/ 器官即工具 listen_audio·speak_text / 语音消息一等类型 Audio / 转写划区（description = 人工说明 + [语音转写] 段）+ listen_audio 缓存复用（force 才重听）+ 资源行注入转写全文（正文已含则只指路）；拨号在飞离场 DialFlight + 通话结束三出口 on_call_ended 清 URL 后缀；2027-01-01 事故修复：Voice 空 Run 自循环切断（IdleSession 排空 inbox + 零消费 re-submit 有界止损 MAX=3）· 挂断释放麦克风轨道（MicCapture Drop/release_tracks）· soma_trace MaxBytes 64 MiB 分片 + 查询按 (日期, 分片序号) 保序；2027-01-02 视觉帧通道（ORZV）：一条 WS binary 两个魔数分道 · 640×360 q0.5 3s 节拍抽帧 → [ORZV][kind] → 复用 send_binary 出口 · 帧槽 latest-wins + Think 直注 ImagePart · 下行 0x01 云端画面预留不实现）
>
//! > 最后更新：2026-10-31

## 项目愿景

将 Agent 以组织化形式管理，可以共同完成任务。组织可以通过组网的形式完成更高级别的协作任务。

---

## 项目整体架构：三级 cargo workspace

```
ai_orz/
├── **common** 🎯 独立公共 crate
│   ├── src/api/              # 所有前后端共用 API DTO（按功能分组）
│   ├── src/constants/        # 公共常量、基础类型
│   ├── src/enums/            # 公共枚举（UserRole 等）
│   └── src/error.rs          # 前后端/工具调用共享错误类型（ErrorCode + Error）
│
├── **ai-orz-macros** 自定义宏 crate
│   └── src/lib.rs            # 日志宏、统计事件宏
│
├── **src** 后端服务
│   ├── models/               # 持久化实体 PO + 业务实体
│   ├── handlers/             # HTTP 接口层（按业务域/功能分组，每个方法对应一个用户 Action）
│   ├── service/
│   │   ├── dao/              # 数据访问层 DAO（单一数据源操作）
│   │   ├── dal/              # 业务数据访问层 DAL（组合 DAO 提供业务级数据操作）
│   │   └── domain/           # 领域层（核心业务逻辑）
│   ├── middleware/           # Axum 中间件（JWT认证、RequestContext注入）
│   ├── consumer/             # 异步消费者系统（通用消费者框架 + Message Topic 三层分发）
│   └── pkg/                  # 公共工具包
│
└── **frontend** 前端 Dioxus 应用
    ├── index.html              # 全局 CSS 设计系统（Mistral 暖色调变量 + 组件类）
    ├── src/
    │   ├── api/                # 统一 API 客户端（OnceLock 单例 + JWT 注入 + 7 个业务域）
    │   ├── components/         # 基础 UI 组件库（Button/Modal/State alerts）
    │   ├── config.rs           # 前端运行时配置管理（localStorage 读写）
    │   ├── layouts/            # 布局组件（Navbar with Router Link + AppLayout）
    │   ├── pages/              # 页面模块（按 organization/hr/finance/project/message/system/user 分组）
    │   └── store/              # 全局状态管理（AuthState + token 持久化）
    └── ...
    > 前端详细架构请查看 [docs/design/frontend_architecture.md](docs/modules/11-前端应用/A-设计/frontend_architecture.md)
```

**common crate 设计原则：**
- ✅ 所有前后端共用的 request/response DTO 都放在 `common/src/api/`，消除重复定义
- ✅ 通用响应包装 `ApiResponse<T>` 也只保留在 `common::api`，Handler 不再定义本地响应包装
- ✅ 所有公共枚举都放在 common，保证前后端类型一致
- ✅ 统一错误类型：`common::error::{ErrorCode, Error, Result}` 作为前后端、HTTP handler 宏、LLM 工具调用共享错误契约；详见 `docs/modules/12-基础设施与部署/A-设计/common_error_type.md`
- ✅ PO 实体保持在后端 `models/`，不移动到 common（只需要前端看到 DTO）
- ✅ 后端数据库枚举字段直接使用 common 中的枚举类型，实现编译期类型安全

**Handler 层设计原则：**
- ✅ Handler 与用户 Action / HTTP API 直接对应，每个接口按自身需求完成请求级编排
- ✅ Handler 负责 DTO 解析、`RequestContext` 参数补全、DTO ↔ Command/Query 转换、响应 DTO 组装
- ✅ 复用优先通过组织 Command/Query 参数和调用 Domain 能力完成
- ✅ 管理面 API 补齐先按 Domain 能力盘点，再对照 Handler/Router 覆盖，不按 DAO/DAL 表结构生成接口
- ✅ 状态变更统一为 status update action，由请求参数传目标状态，避免 `/start`、`/complete`、`/enable`、`/disable` 等路由膨胀
- ❌ 不抽象 `BaseHandler` / `GenericActionHandler`，不通过 Handler 间互调复用逻辑
- ❌ 复杂业务规则、状态流转、权限语义放到 Domain，不写在 Handler 中

> 管理面 API 补齐方案见：`docs/handler_management_api_plan.md`

---

## 核心概念

### 1. Agent（智能体）
- **定义**：独立的执行单元，可以接收任务、执行操作、与其他 Agent 通信
- **关系**：直接持有装配好的 Brain，每个 Agent 属于一个组织，有角色字段

### 2. Brain（大脑）
- **定义**：聚合根，包含思考执行环境（思考推理 + 记忆）
- **结构与链路**：Brain 结构定义见 [src/models/brain.rs::Brain](src/models/brain.rs#L16-L31)（当前实现含 Agent 分发依据 kind/agent_id/agent_name/runtime_config；外部 Cli/Remote 类型的 model_provider 为 Option）；思考链路见 [src/service/domain/runtime/awakening.rs](src/service/domain/runtime/awakening.rs)

### 3. Memory（记忆系统）
- **定义**：分层记忆系统，按照人类认知设计（Core / Working / Short-term / Long-term 四层）
- **结构**：Memory 业务实体定义见 [src/models/memory.rs::Memory](src/models/memory.rs#L371-L379)（内部持有 MemoryPo，分层存储在 PO 中落实）；Agent 核心认知（灵魂 soul + 能力 capabilities 字段）见 [src/models/agent.rs::AgentPo](src/models/agent.rs#L354-L356)

### 4. Cortex（大脑皮层）
- **定义**：具体的思考推理执行，包含模型配置 + 推理实例
- **关系**：一个 ModelProvider 对应一个 Cortex

### 5. ModelProvider（模型提供商）
- **定义**：保存 LLM 模型配置信息，可以被多个 Agent 复用，属于一个组织

### 6. Organization（组织）
- **定义**：顶级租户，包含多个用户、多个 Agent、多个 ModelProvider
- **角色体系**：SuperAdmin → Admin → Member，支持权限控制

### 7. User（用户）
- **定义**：登录用户，属于一个组织，有角色和状态

### 8. AOP Event Center（AOP 事件中心）
- **定义**：纯框架级事件生产-订阅-调度中心，支持同步/异步消费、轮询生产者、顺序保证
- **设计文档**：详见 [docs/modules/10-异步基建(AOP)/A-设计/consumer_architecture.md](./modules/10-异步基建(AOP)/A-设计/consumer_architecture.md)
- **关键约束**：AOP 框架零业务依赖，业务事件的生产者（`producer/`）和消费者（`consumer/`）分别注册到 AOP

---

## 组织用户权限体系

```
Organization (组织)
  └─► User (用户，通过 organization_id 关联)
       ├─► SuperAdmin (超级管理员 - 系统初始化时创建)
       ├─► Admin (管理员)
       └─► Member (普通成员)
```

**认证方案：** JWT + HttpOnly Cookie，适配单实例部署场景
- 公共路由：健康检查、初始化、登录、登出、获取组织列表 → 无需认证
- 保护路由：所有业务接口 → 需要 JWT 认证
- RequestContext 自动注入当前登录用户信息和组织 ID

**中间件洋葱模型顺序**（关键约束）：

```
请求 → [JWT 认证（外层，先执行）] → [RequestContext 注入（内层，后执行）] → Handler
```

- `jwt_auth_middleware`（外层）：验证 JWT，将 `user_id`/`username`/`organization_id`/`role` 写入请求头
- `request_context_middleware`（内层）：从请求头提取信息，创建 `RequestContext` 并通过 `Extension` 注入

> **顺序约束**：JWT 必须先于 RequestContext 执行，否则 RequestContext 会读不到 JWT 注入的用户身份，导致受保护路由返回 401/403。Axum 0.8 中后添加的 `layer` 在更内层，因此 `router.rs` 中 `request_context_middleware` 先 add、`jwt_auth_middleware` 后 add 才能保证 JWT 在外层先执行。详见 [docs/modules/13-数据模型/A-设计/unified_idl_http_handler.md](./modules/13-数据模型/A-设计/unified_idl_http_handler.md) 与 `src/router.rs`。

---

## 🧠 记忆系统最终架构

记忆系统按照人类认知分为四层，设计原则：
- ✅ 核心认知在 Brain 内存，每次调用全部拼入 prompt
- ✅ 当前会话工作记忆在 Brain 内存，每次调用全部拼入 prompt
- ✅ 短期记忆索引存在 SQLite，需要时检索相关片段拼入
- ✅ 长期记忆知识图谱存在 SQLite，需要时检索相关片段拼入
- ✅ 原始细节按天存储为 JSONL 文件，人类可读 + 程序易解析
- ✅ 用户偏好双源沉淀：users.preferences（自报声明式）+ 知识图谱 `user_preference` tag（Agent 观测推断），统一注入 prompt

| 层级 | 位置 | 存储 | 访问方式 | 内容 |
|------|------|------|----------|------|
| **Core Memory** 🎨 | Brain 内存 | 内存 + AgentPo 数据库 | 每次调用 **全部拼入 prompt** | 我是谁，我会做什么，我的性格 → 基础认知底色 |
| **Working Memory** ⚡ | Brain 内存 | 只在内存 | 每次调用 **全部拼入 prompt** | 当前会话正在进行的对话 |
| **Short-Term Memory** 📝 | SQLite 索引 + 按天 JSONL 存原始细节 | 需要时检索相关摘要拼入 | 最近一段时间对话的归纳摘要；支持 task_id 注意力聚焦；trace_ids 强制写入 |
| **Long-Term Knowledge** 📚 | SQLite 知识图谱 + 按天 JSONL 存原始细节 | 语义 + FTS + 图谱关系混合检索，支持种子节点推荐与遍历 | 归纳总结后的知识图谱节点，包含关系；支持用户偏好标签（`user_preference`）沉淀 |

### 文件存储结构（原始细节）

```
data/
  ├── ai_orz.db              # 主数据库（存索引和知识图谱）
  └── memory_traces/         # 记忆原始细节（MemoryTrace、图谱变更等）
        └── {YYYYMMDD}.jsonl # 一天一个 JSONL 文件，追加写入，人类可读 + 程序易解析
```

**优点**：
- ✅ 文件数量极少 → 一年才 365 个文件，完全不会多
- ✅ 原始细节人类可读 → 直接打开就能看今天所有记忆事件
- ✅ JSONL 结构化 → 统计分析/回溯重放都方便，比 markdown 更易解析
- ✅ append-only 写入 → 不覆盖历史，天然版本控制
- ✅ 迁移简单 → 整个 data 目录打包就带走

---

## ⚡ Runtime Memory 运行时记忆架构（2026-05-16 新增）

### 设计目标

为 Agent 运行时提供统一的记忆读写接口，实现三层架构 100% 复用：
- **PO 层**：`Memory` / `MemoryCreateParams` / `MemoryTrace` - 持久化实体
- **DAL 层**：`MemorySearch` / `MemoryQuery` - 业务查询参数
- **Runtime 层**：最薄封装，零重复定义

### 核心接口设计

> RuntimeMemory trait 完整定义见：[src/service/domain/runtime/mod.rs::RuntimeMemory](src/service/domain/runtime/mod.rs#L84-L140)（当前实现已演进为 8+ 个能力方法：get_recent_context、write_thinking_trace、query_memory、create_short_term、mark_short_term_settled 等；全部复用 PO/DAL 层定义实现「最薄封装 + 零重复」）

### 实现模式

| 模式 | 说明 |
|------|------|
| **最薄封装** | Runtime 层不新增任何结构体，全部复用 PO/DAL 层定义 |
| **零转换成本** | 参数直接透传给 DAL，无字段映射开销 |
| **100% 兼容** | PO/DAL 新增字段时，Runtime 层自动获得支持 |
| **单例访问** | `runtime_memory()` 返回 `&'static Arc<dyn RuntimeMemory>` |

### 架构优势

1. **职责清晰**：Runtime 层只做统一入口，业务逻辑完全在 DAL 层
2. **维护成本低**：一处修改，三层同步受益，无重复代码
3. **可扩展性强**：后续新增语法糖在 Runtime 层追加方法，不修改核心契约
4. **对齐规范**：与 `tool_execution` 实现风格完全一致，保持 Domain 层架构统一

---

## 🧩 认知架构分层：大脑不止 Cortex（2026-10-31 新增）

> 一句话：Brain 是**容器**，不是「一个模型 + 一段 prompt」。一次唤醒里并存三层不同成本的思考路径，按「便宜的先上、贵的兜底」串行编排；任一快路径失败都**静默降级**到下一层，不把错误抛给用户。

| 层 | 定位 | 落点 | 关键形态 |
|------|------|------|----------|
| **Brain（容器）** | 聚合根：把「模型能力 + 思考编排 + 记忆」装配成一次可执行的思考环境 | [src/models/brain.rs](src/models/brain.rs#L16-L31) | 持有 model_provider（外部 Cli/Remote 型为 Option）、cerebellum、memories |
| **Cortex（慢思考 / System Two）** | 多轮工具调用 + 上下文装配 + 收敛判断，真正的「想清楚再动手」 | [src/service/dao/cortex/](src/service/dao/cortex/)（3,797 行 / 9 文件） | 受三层思考预算约束；每轮产出可观测的阶段轨迹 |
| **Cerebellum（快思考 / System One）** | 亚秒级结构化判断，按场景给受约束结论（思考强度 / 记忆精选 / 收件箱相关性 / 链深收口） | [src/service/dao/cerebellum/](src/service/dao/cerebellum/)（563 行）、[src/pkg/policy/forms/](src/pkg/policy/forms/) | 场景以 `DecisionPolicy` 形态声明「问什么」，统一走 `BrainDal::decide`；决策超时缺省 **3000ms**（`chain_reply` 场景级覆盖 5000ms）；降级一律**静默走原逻辑** |
| **Reflex（反射弧）** | 零 I/O 短路：命中即返回，不装载上下文、不调模型 | [src/pkg/reflex/route.rs](src/pkg/reflex/route.rs)（route_signal 来源分流）、[src/service/domain/runtime/soma_business/reflex/processor.rs](src/service/domain/runtime/soma_business/reflex/processor.rs)（ReflexProcessor） | 快通路：`OrganismSignal::ReflexFrame` → `Lane::Reflex` → 脚本 `decide` 每批唯一决策 → 四档决策阶梯（act / cerebellum / tactic / brain） |

**三层思考预算**（2026-10-31 重构）是这套分层的时间刻度，分别约束三个不同量级的轮次：

- `max_thinking_rounds` —— 单次唤醒内的总轮次
- `max_thinking_depth` —— 单任务跨唤醒的累计轮次（达到即停止唤醒并通知来源方）
- `summary_max_rounds` —— 轮次耗尽后「收尾总结」的轮次

> ⚠️ **2026-12-29 起本节半数口径已废**：旧图引擎 `pkg/think_path` 与旧编排层（`think_loop` / `think_round` / `graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `reflex_graph`）已整批删除（commit `03f57681`）。「七相位」「十分区 ContextKey」「ActivationBudget 回环预算」这些词**不再存在**；现行口径见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md)。本节保留「三层认知分层（Cortex / Cerebellum / Reflex）+ 三层思考预算」这两条仍然成立的结论。

专题图：[docs/diagrams/ai-orz-think-path.html](docs/diagrams/ai-orz-think-path.html)（视图「认知分层」）

---

## 🔤 本体子系统：知识图谱的 TBox（2026-10-31 新增）

> 定位：本体**不是业务模块**，是知识图谱的**模式层（TBox）**——回答「允许用哪些词、某个节点能挂哪些属性、哪些连接是合法的」。业务代码写图谱（ABox）时受它约束，治理看板读它做体检。全仓 110 个 `.rs` 出现 ontology 字样；文件名含 ontology 的专属落点 15 个文件 / 12,004 行。

### 四条能力线

| 能力线 | 解决什么 | 主落点 |
|--------|----------|--------|
| **受控词表** | 实体类 / 关系词 / 同义映射的唯一声明源；注入 prompt 时裁成词表视图（关系词优先、实体类次之、同义样本再次，按 token 预算裁剪） | [src/service/dal/ontology.rs](src/service/dal/ontology.rs)、[src/service/dao/ontology/](src/service/dao/ontology/) |
| **属性定义 + 写入期门闩** | 属性挂到实体上时逐条体检：越界**记账但不阻断** | [src/service/dal/memory/properties.rs](src/service/dal/memory/properties.rs)、[common/src/ontology_property.rs](common/src/ontology_property.rs) |
| **骨架三元组** | 「类 -关系→ 类」的形状声明，写边前校验；不匹配只记漂移不阻断 | [src/service/dao/ontology/](src/service/dao/ontology/) |
| **治理看板** | 漂移看板（关系词覆盖率 / 属性域覆盖率）+ 属性有效性（众数占比） | [src/service/dal/ontology.rs](src/service/dal/ontology.rs)、[src/handlers/hr/ontology/](src/handlers/hr/ontology/) |

### 写入期五道门闩与软硬边界

| 门闩 | 判据 | 触发结果 |
|------|------|----------|
| 0 | 属性未在本体定义 | 软：记 `UndefinedProperty`，按值自身类型兜底写入 |
| 1 | 载体不匹配（`applies_to`：node / relation） | 软：记 `TargetNotAllowed`，照写 |
| 1.5 | 实体类不在 `domain_classes`（空清单 = 不限） | 软：记 `DomainClassNotAllowed`，照写 |
| 2 + 3 | 值类型 / 值域（枚举白名单、数值区间） | **类型错 = 硬拒**；值域越界 = 软 |
| 4 | 基数（单值冲突 / 超上限） | 硬：记 `CardinalityExceeded` 并跳过该条 |

> 设计取向：**硬拦只留给「数据不可解释」的情形**（类型错、基数冲突），其余一律「记录 + 照常写入」——让不合规变成**可见、可计数、可归因的证据**，而不是让一次无关字段的修改因存量越界而整条失败。

### 全链落点

| 层 | 位置 | 规模 |
|------|------|------|
| Adapter | [src/handlers/hr/ontology/](src/handlers/hr/ontology/) | 26 个文件 / 1,087 行（实测未变） |
| Domain | [src/service/domain/hr/ontology.rs](src/service/domain/hr/ontology.rs) | 1,478 行（以薄透传为主） |
| DAL | [src/service/dal/ontology.rs](src/service/dal/ontology.rs) | 1,366 行 |
| DAO | [src/service/dao/ontology/](src/service/dao/ontology/) | 5 个文件 / 2,184 行 |
| 契约 | [common/src/api/ontology.rs](common/src/api/ontology.rs)（962 行）、[common/src/ontology_property.rs](common/src/ontology_property.rs)（503 行 · 实测未变） | 前后端唯一 DTO 来源 |
| 前端 | [frontend/src/pages/hr/ontology_panel.rs](frontend/src/pages/hr/ontology_panel.rs) | 3,497 行 |

治理口径（2026-11-13 实测，与现网接口同源）：属性域覆盖率 = 域内 **1,624** / 域外 **18** / 总 **1,642** = **0.9890**（阈值 0.95 → **未触发告警**）；属性有效性 **94 组中 49 组** 众数占比 > 0.90（标黄，其中 24 组样本不足 `total<3`）；关系口径覆盖 canonical **1,230** / drift **23** / 同义归并 **1** = **0.9817**，节点漂移 **0**。

> 口径纪律：`1,103 / 124 / 0.8989` 与 `91 组 / 51 组` 是 2026-11-05 的**旧快照**（分母含 knowledge_property 全表口径），与现网 `get_ontology_drift_dashboard`、`get_property_effectiveness` 不同源，**不可跨口径替换**，本行已按现网口径重取。

专题图：[docs/diagrams/ai-orz-ontology.html](docs/diagrams/ai-orz-ontology.html)；长文见 [docs/wiki/zh/content/架构设计/本体子系统架构.md](docs/modules/00-总览与架构/C-知识/本体子系统架构.md)

---

## 🌀 思维轨迹子系统：Runtime 的一等产物（2026-10-31 新增，2026-12-29 按 soma 口径重写）

> 定位：思考轨迹**不是日志副产品**，而是与记忆并列的 Runtime 一等产物——它回答「这一轮到底怎么想的」，可回放、可统计、可前端可视化。
>
> 2026-12-29：旧图编排链（`think_loop` / `think_round` / `pkg/think_path` / `graph_runtime`）已删；轨迹改由**神经中枢 `SomaTraceObserver` 写穿 `soma_trace`**。一节一句结论：**信号进来 → 中枢路由 → 通路会话跑轮次 → 动作出效应器（投影 / 运行态 / 答复）→ 事件行落盘 → 查询侧归并**。

### 一次唤醒的轨迹链路

触发（QQ / 飞书 / REST / A2A / 定时）→ 消费层 `wake_with_soma` → `OrganismHost` 取常驻 `SomaSystem` → 提交 `OrganismSignal::Message` → `OrganismRouter` 派 `Lane::Think` → `ThinkProcessor`（`think_session.rs`）循环 `round_runner::run_round` → 动作 `ThinkDelta` / `ThinkRound` 经 `ThinkOutputEffector` 投影 → 中枢事件经 `SomaTraceObserver` 写穿 `agents/{agent_id}/soma_trace/{YYYYMMDD}.jsonl` → `query_soma_traces` 读回归并 → 前端时间线。

| 环节 | 落点 | 备注 |
|------|------|------|
| 中枢机制 | [src/service/domain/runtime/soma/](src/service/domain/runtime/soma/) | 13 文件 / 3,684 行：信号通路、收件箱（`DEFAULT_INBOX_CAPACITY=64`）、按 Run 调度、`CancelToken`、观察者 |
| 业务器官 | [src/service/domain/runtime/soma_business/](src/service/domain/runtime/soma_business/) | 约 40 文件 / 13,675 行：`OrganismSignal` / `OrganismAction` / `OrganismRouter` / `assembly` / `host` |
| 轮次内核 | [src/service/domain/runtime/soma_business/round_runner.rs](src/service/domain/runtime/soma_business/round_runner.rs) | 一次流式模型调用 → `RoundTurn::{Final, ToolCalls, Cancelled, Failed}`；三条慢通路共用 |
| 慢通路会话 | `think_session.rs`（Awaken）/ `settle.rs`（沉睡沉淀）/ `reflex_brain.rs`（反射旁路大脑） | 各自持状态，共用轮次内核 |
| 落盘出口 | [src/service/domain/runtime/soma/trace.rs](src/service/domain/runtime/soma/trace.rs)（`SomaTraceObserver`） | 事件粒度（`run_started` / `action_emitted` / `tool_dispatched` / `tool_replied` / `run_finished`），同步写穿 |
| 查询入口 | [src/handlers/hr/agent/query_soma_traces.rs](src/handlers/hr/agent/query_soma_traces.rs) | `GET /api/v1/hr/agents/soma-traces`，也注册为工具 `query_soma_traces`；`soma_business/trace_query.rs` 按 `(agent_id, run_id)` 归并成「一次 Run 一条」 |
| 统计消费 | [src/consumer/think_round_stats_consumer.rs](src/consumer/think_round_stats_consumer.rs) | 订阅轮次事件做用量统计（事件名沿用，口径未变） |
| 前端消费 | `frontend/src/components/chat/` 下的轨迹时间线、轨迹面板与小脑轨迹表 | 旧的 `frontend/src/utils/think_path_graph.rs` 已删 |

### 两条 JSONL、两棵目录树（易混点）

| 产物 | 路径 | 内容 | 语义 |
|------|------|------|------|
| 记忆原始细节 | `agents/{agent_id}/memory/{YYYYMMDD}.jsonl` | 记忆写入、图谱变更等事件 | 「我记了什么」 |
| 思考轨迹 | `agents/{agent_id}/soma_trace/{YYYYMMDD}.jsonl`（64 MiB 滚动到 `{YYYYMMDD}-002.jsonl` …） | 中枢事件行（run_started / action_emitted / tool_dispatched / tool_replied / run_finished） | 「我怎么想的」 |

两者共用同一套按天 JSONL 写入设施（`pkg/jsonl/writer`），但**目录树不同、语义不同、生命周期不同**——不要按「记忆文件」一个口径去统计（路径常量见 [src/pkg/paths.rs](src/pkg/paths.rs)）。旧的 `think_trace/{YYYYMMDD}.jsonl` 与 `query_think_traces` 已随旧思考链路下线（`think_trace.rs` 仅剩 `#[allow(dead_code)]` 的类型留档）。

### 设计取向

- **append-only**：轨迹只追加不改写，保证历史可回放；纠错靠新增而非覆写。
- **事件粒度落盘 + 查询侧归并**：落盘行是事件，不是「一次 Run 一条」；归并在 `trace_query` 做（行序即事件序）。
- **落盘不阻塞主流程**：写轨迹失败不影响本轮回答（可观测性优先于强一致）。
- **作用域即权限**：查询入口按 agent / project / task 收口，不做「全库随便翻」。

专题图：[docs/diagrams/ai-orz-think-path.html](docs/diagrams/ai-orz-think-path.html)（2026-12-29 已按 soma 口径重画）；长文见 [Soma 神经中枢：信号通路 · 器官端口 · 三慢通路](docs/modules/02-Agent运行时/C-知识/Soma 神经中枢：信号通路 · 器官端口 · 三慢通路.md)

---

## 🗺️ 专题子图导航（2026-10-31 建立，2026-11-01 扩充至 16 张，2026-11-09 增至 17 张）

总图只到**容器级**（有哪些模块、怎么连）；单个子系统的设计下沉到专题图，图内 3~4 个视图可切换：

| 专题图 | 讲什么 | 视图 |
|--------|--------|------|
| [docs/diagrams/ai-orz-architecture.html](docs/diagrams/ai-orz-architecture.html) | 总图：三级 workspace、四层单向调用、存储与外部系统、认知架构分层 | 主请求路径 / 异步与 Agent 运行时 / 持久化 |
| [docs/diagrams/ai-orz-ontology.html](docs/diagrams/ai-orz-ontology.html) | 本体子系统：四条能力线 + 五道门闩 + 治理看板 | 读侧 / 写入门闩 / 治理面 |
| [docs/diagrams/ai-orz-think-path.html](docs/diagrams/ai-orz-think-path.html) | 思维轨迹（2026-12-29 按 soma 神经中枢重画：信号 → 中枢路由 → 三条慢通路共用轮次内核 → 动作投影 → soma_trace 写穿 → query_soma_traces；旧图引擎七相位/十分区口径已废。以下为 2026-12-27 前的历史描述）：两阶段唤醒（注入面＝前序消息 + 语义召回记忆摘要；整块历史对话索引与 `MemoryIndexPlan` 阶梯已退场） → 快判断 → 输入注入（两层判据：结构同上下文（2026-12-26 判据 v3 三档：有 task 严格同 project+task ｜ 无 task 有 project 同链+同 project ｜ 无 project 同链且候选无 project，`chain_root`/`same_chain`）+ 小脑 Choice 多选相关性 → 再 Pick 二选一判意图偏移，循环分批 + token 预算总账，无时间窗、双向缓存、降级放行；跨节点共享状态收在图级运行总线 GraphRuntime）→ 轮次（跨周期收集 + 收尾守卫）→ 相位 → 两段式落盘 → 查询（旁车索引 + seek，PagedResult 分页 + 无项目口径）→ 前端（专注浮层可读到可读思考：Responses 索取 summary、Chat 合成 reasoning_content 展示项）；含思考强度判相对偏移、先验与兜底分离（awaken 主链改由意图识别直出 IntentAnalysis.thinking_intensity_offset，Reflex / Summary / Compact 仍走小脑），强度随 think.output 事件下发；图引擎激活预算 = 1 + Σ 所在回环上限（declared_loops 推导）+ 总线公开面 30 方法登记；小脑判定全程留痕（inbox_relevance 七类出口各写一条，detail 承接平表装不下的场景上下文）；2026-12-12 删除 intent_gate（意图前置门）与 wake_gate（唤醒浅答门）两个成本门及其唯一产物 force_intensity，决策点收敛为七场景取消思考（2026-12-27）：watch 通道广播 + race_cancel 抢占在飞 await（thinking_strength / think / 工具 / 跨周期收集 / compact await）；取消出口 EXIT_CANCELLED；压缩/总结豁免取消（局部 think_runtime 不注册全局；compact await 期间取消 → 主链不等它，tokio::spawn detach 后台跑完）；取消提示消息 cancel_notice 写消息链（to_role=User 只投递不唤醒） | 五条 Lane（含 Voice）+ 动作与效应器 / 轨迹链路（2027-01-01 重渲染：18 组件 / 19 连线 / 4 视图 / 18 卡片，evidence revision aad51630；新增「工具就绪即派」卡） |
| [docs/diagrams/ai-orz-memory.html](docs/diagrams/ai-orz-memory.html) | 记忆子系统：四层记忆 + 两条 JSONL + 融合分排序 + 三层沉淀（图谱 / 技能 / Soul）；唤醒注入面＝前序消息（链头+N-1 / 同会话最近 N）+ 语义召回记忆摘要（top_k），旧四档索引阶梯已退场 | 四层 / 存储面 / 检索与沉淀 |
| [docs/diagrams/ai-orz-tools.html](docs/diagrams/ai-orz-tools.html) | 工具与技能：三层调用 + **工具壳与子命令**（HTTP / MCP 收敛为「一个壳 + 一组 action」：模型只见 `{action, arguments}`；`help` 本地渲染不落库不依赖远端；壳级共享项不可被 action 覆盖；schema 为派生字段，create / update 双入口必重算；MCP 壳 id = `mcp.{server_id}`，sync 命名冲突整批不写、带别名重放）+ 凭据编排 + **动态注入模板**（HTTP `header_injections` / Shell `env_injections`，`{{match.<key>}}` / `{{args.<key>}}`，静态 headers 收窄为纯字面量）+ 策略判定（脚本注册表）与六态授权 + 技能包 | 三层调用 / 策略与授权 / 注册与装配 |
| [docs/diagrams/ai-orz-tool-context.html](docs/diagrams/ai-orz-tool-context.html) | 工具调用上下文（身份）数据流转：声明（CredentialKind 的 UserInfo / AgentInfo + field 白名单 + binding）→ 解析（is_identity 二元分派 + 失败语义按来源分叉）→ 注入（check + base_env 九键末位 insert）→ 使用（git 子进程 / commit-msg hook）；另有**对局变量注入** `{{match.<key>}}` / `{{args.<key>}}`（`RequestContext.match_vars`，不进 base_env / 上下文载体） | 四层主链路 / 失败语义分叉 / 注入与优先级 |
| [docs/diagrams/ai-orz-reflex.html](docs/diagrams/ai-orz-reflex.html) | 专注模式：五段主链路（上行刺激 → 来源分流 → 常驻 ReflexProcessor 会话 → 动态脚本 `decide` 每批唯一决策 → 断言式协议查表）→ 四档决策阶梯（act · cerebellum · tactic · brain）→ Reflex 生命周期（与标准唤醒共用同一套规格与上下文；**2026-12-29 起外层图 `reflex_graph` 已删，反射帧走 `OrganismSignal::ReflexFrame` → `Lane::Reflex` → `ReflexProcessor`，旁路大脑走 `Lane::ReflexBrain` → `reflex_brain::run_guidance`**）→ 对局变量 `artifact.match` → `RequestContext.match_vars` → 工具注入（`{{match.<key>}}`），动作项可带 `args`；反射上下文隔离判据收紧（routes_to_reflex：binding 存在 + 显式匹配；未声明留常规通路） | 五段主链路 / 快慢双环 / 会话与监督 / 载体分工 / 主动拉取与帧记忆（2026-12-30 重渲染：17 组件 / 16 连线 / 5 视图 / 15 卡片，evidence revision ae54d4f8） |
| [docs/diagrams/ai-orz-aop.html](docs/diagrams/ai-orz-aop.html) | 异步基建：pkg/aop 六 Trait + Registry + 23 个消费者注册（10 Sync + 11 Async + 2 个走 trait 默认 Sync）+ 3 类 tick 生产者 | 一次事件流转 / 启动顺序 / 生产者与兜底 |
| [docs/diagrams/ai-orz-org-federation.html](docs/diagrams/ai-orz-org-federation.html) | 组织与权限：多级组织 + 角色继承 + 双模式认证 + 联邦组网 | 组织与角色 / 认证与凭证 / 联邦组网 |
| [docs/diagrams/ai-orz-task-project.html](docs/diagrams/ai-orz-task-project.html) | 任务与项目：六态状态机（含 PendingReview）+ 验收闭环 + DAG 唤醒（依赖就绪判定下沉 project domain，创建/门闩/补发共用同一口径；门闩判定外置成策略脚本，脚本缺失即放行并告警）+ 入口承接 Agent 存在性校验（拒绝即零落库）+ 制品聚合 + `projects.kind` 项目类型字段（创建时定、更新接口不改）；看板/工作台落 `pages/workspace/`（三栏 + 固定席位场） | 任务状态机 / DAG 与唤醒 / 项目聚合 |
| [docs/diagrams/ai-orz-messaging.html](docs/diagrams/ai-orz-messaging.html) | 对话与消息：渠道入站归一化 + 路由策略 + 入站过滤（规则门 + 小脑相关性门）+ MessageDomain（builder / 出站媒体分类 + delivery）+ 附件字节流与正文引用 + SSE；读侧两条收窄下推 SQL——默认会话按归属用户（同组织他人的无项目消息不再混入）、1v1 私聊按「收发双方都在参与者集合内」；正文 `@任务`/`@项目` 仅在 project/task 皆空时绑定会话上下文（已有上下文绝不覆盖、空串折叠 None、查不到静默降级）；「无需回复」哨兵词表与判定下沉 `common::constants::reply`，常规路由与 Reflex 旁路共用同一份协议；语音消息一等类型 `Audio`（必须且只能带 1 个音频附件 + 正文 1 条音频引用，不归一为 Mixed；入站不自动 ASR，平台自带转写是免费元数据；仅唯一附件是语音才按 Audio 提交）；消息 SSE 增量更新事件 `message_update`（`sse_kind` 判别位分流，`listen_audio` 转写回写后按 `target_id` 通知前端重拉附件详情，写入即上屏；best-effort，5s 轮询与重挂载兜底）；语音转写 `description` 划区（人工说明 + `[语音转写]` 段，`models/transcript.rs` 单一判据）+ `listen_audio` 缓存复用（默认返回已存转写、`force=true` 才重听）+ 唤醒资源行注入转写全文（不截断；正文已含则只指路）；项目 ↔ 群会话绑定（`message_channel_conversations` 加 `project_id` / `chat_type` / `display_name` + `idx_mcc_project`；入站 upsert 的 DO UPDATE 不含 `project_id`、`display_name` 非空不被覆盖；`chat_type` 存量空值靠入站事件自愈）+ 入站「会话绑定优先、渠道 `scope_project` 兜底」+ 入站身份三级归属（会话绑定行 `user_id` → 专属渠道 sender `(app_id, open_id)` → 渠道归属者 `from_id`；专属渠道拒非绑定发送者）+ 私聊绑用户（`message_channel_conversations.user_id`，p2p-only、与 `project_id` 互斥、会话优先覆盖；出站无群目标无引用回复时按 `user_id` 定向 p2p 会话绑定直发）+ 出站「引用回复 → 来源群（消息自带/沿链继承 `chat_id`，反查会话绑定挑本 Agent 活跃群渠道）→ 跨渠道唯一值派生（读时派生不回写）→ 项目绑群（逐候选 continue，agent 不匹配绝不选中）→ 私聊兜底」（只认 `chat_type=group`；群直发前过渠道 Agent 归属门闩：渠道 `agent_id` 须等于产出方，不一致降级私聊 / 投影跳过，查渠道失败不放行）+ Agent↔Agent 消息统一在 `send_to_agent` 内镜像进群（来源群优先，无群上下文不投影；只投绑定记录的那个渠道 + 群 `chat_id`；`external_key` 去重）+ `PUT /message-channels/{id}/conversations`（归属校验：渠道属组织 + Agent 须是渠道绑定的 agent / 人须是渠道 owner；只群可绑项目；工具 tag 为 messaging,project_management）；投递上下文继承 `resolve_message_context`（未填继承 ctx；缺侧同项目/同任务才补齐；空串折叠 None）；**机器人进群事件 → 群会话记录自动建档**（飞书 WS 新增 `im.chat.member.bot.added_v1` 分流 → 新 AOP topic `lark.bot.added`（`EventTopic::LarkBotAdded`，无 Producer ⇒ consumer 不声明 `notify_producer`）→ 消费者 `lark_bot_added`（Async）→ `LarkDalImpl::bind_bot_added_conversation`：空 chat_id / 已有活绑定 / 无渠道 → `Ok(false)`，否则复用 `bind_conversation(..., "group")` 的 upsert → `Ok(true)`；不走入站过滤链）；消息上下文三期（2026-12-26）：`resolve_chain_and_group_context` 无 `reply_to_id` 时从 `ctx.trigger_message_id()` 继承 `root_id` / `thread_id` / `chat_id`（不设 `reply_to_id`；send_to_agent / send_to_user_with_type / send_tool_call_request 三路共用；send_task_assignment 同补）· `notify_message_source` 两分支 + `notify_agent_failure` reply_to → `message.po.id` · A2A 回投 reply_to → `task.trigger_message_id`（`a2a_reply_anchor`，空串→None 按头消息）· 三发消息工具 description + 《协作沟通》技能「发消息时的上下文兜底」+ 提示词 §2；**出站引用回复链根兜底（2026-12-27）**：`resolve_reply_target` 父消息无 `external_key`（站内消息：Agent↔Agent 派单 / 汇报 / 待验收知会）时沿 `root_id` 上溯一次链根（`parent.root_id` 非空优先，空则回退 `message.root_id`），guard 无 root / `root == message.po.id`（自引用）/ `root == parent_id`（刚查过那条）→ `None` 不查库，链根 `external_key` 非空 → 用链根三元组（`external_key` + `thread_id` + `chat_id`）构造 `ReplyTarget` → 仍走 reply 端点 + `in_thread=true` 落回原话题；链根也无键 / 查不到 → `None` 降级；父有 `external_key` 时行为 bit-for-bit 不变（修复前父无键直接 `None` → 渠道侧 `send_message(chat_id)` 直发 → 飞书话题模式下自成新话题 = 断链）；单测 5 条见 `delivery_test.rs`；**取消思考（2026-12-27）**：`MessageStatus::Cancelled=5` 末尾追加（is_terminal 含 Cancelled、is_unfinished 为 false）；consumer `commit_wake_outcome` 取消↪Cancelled（不再保持 Pending，重开靠用户新消息）；入口幂等守卫 `is_terminal()`；`on_consumed`/`on_failed` 复活守卫 `non_revivable_terminal_status(Recalled/Cancelled)` → Retry 不写回 Pending；取消提示消息 `cancel_notice.rs`（停在哪/最近一次行动/仍在跑的进程按 call_id 精确过滤/之后怎么处理）以 Agent→User 消息进链（`to_role=User` 只投递不唤醒）；渠道会话历史 `status_in` 白名单 + Cancelled；前序消息 `CANCELLED_PRIOR_MARKER`〔用户已取消〕+ 区块头条件引导 `PRIOR_CANCELLED_HINT`；前端 `message_status_badge`「已取消」角标（status==5，badge-neutral）+ `message_counts_as_pending` 不计未读 | 入站与路由 / 编排与投递 / 存储与唤醒 |
| [docs/diagrams/ai-orz-a2a.html](docs/diagrams/ai-orz-a2a.html) | 外部 Agent（**A2A v1.0.1**）：Agent Card（`/.well-known/agent-card.json`，`supportedInterfaces[]`）+ JSON-RPC 四方法（`SendMessage` / `GetTask` / `CancelTask` / `SendStreamingMessage`，PascalCase + `A2A-Version: 1.0` 协商）+ 协议映射与回调（`A2aSendMessageResponse` 包装、`history` / `contextId`、`TASK_STATE_*` / `ROLE_*`）+ 30s 轮询兜底 | 协议入口 / 结果与兜底 / 联邦与长连接 |
| [docs/diagrams/ai-orz-search.html](docs/diagrams/ai-orz-search.html) | 搜索：FTS5 + 向量 + 图谱三路召回 + 属性精确过滤 + 融合排序（fused_score 唯一入口）与种子推荐 | 工具入口 / 三路召回 / 存储面 |
| [docs/diagrams/ai-orz-stats.html](docs/diagrams/ai-orz-stats.html) | 统计与监控：事件采集（采集器落 pkg/stats/runtime，全局单例）→ AOP 消费 → 四类指标落库 → 监控 API | 采集 / 聚合 / 读取与看板 |
| [docs/diagrams/ai-orz-schedule.html](docs/diagrams/ai-orz-schedule.html) | 日程与定时调度：`cron_triggers` 四组顶层参数（When / Who / What / How）+ `common/schedule/` 纯计算展开（cron > interval > run_at）→ `CronDispatchQueue` 事件驱动派发（`schedule.changed` 即时入队 + 1s tick + 60s 兜底）→ Scheduler Consumer 租约领取后三分派（SyncMaintenance / AsyncNotify / AsyncAgentWakeup）→ `TriggerExecEvent` 落 DuckDB 执行留痕 → 管理端列表（筛选与分页下沉数据端）与详情页（按需展开编辑） | 配置写入 / 触发与留痕 / 管理端回读 |
| [docs/diagrams/ai-orz-frontend.html](docs/diagrams/ai-orz-frontend.html) | 前端应用：Dioxus WASM 入口 / 路由（46 条）/ 页面模块（75 个 .rs）/ HUD / API 客户端 + 聊天输入区单一实现（ChatInputArea，页面壳只建信号不读，订阅边界下沉）+ 气泡身份视角四档（视角恒为当前用户：左右只看是否我发的；我=彩色、目标 Agent=暗色、系统=蓝、其余=弱化，1v1 首屏/上拉/轮询/SSE 四条取数链路同口径按「我↔目标 Agent」双向收窄（Global 无上下文＝与接待 Agent 的 1v1，跨所有项目上下文））+ 工作台现场化（workspace/ 十一模块，工作台上下文四元组：项目 / 任务 / Agent / 接待 Agent）+ 缓存管理页 + 专注浮层（一轮思考跟真实轮次走、结果不被过程覆盖、标题行带思考强度、上下文水位改事件驱动（agent.think.round 带出压缩阈值，事件 15s 内有效、过期回落轮询）；专注浮层累计用量改事件账本（四项 usage 逐轮相加、无 TTL，只有从未收到事件才回落 60min 窗口；换 Agent 清账并丢弃错代事件）；文本渲染边界：思考正文/意图走 Markdown，工具详情保原文）+ 反射入口收敛为全局单弹窗（各入口只投递 ReflexLaunchRequest，App 根统一处理：状态说明 / 任务预选 / 「退出→重进」唯一切换路径，绝不静默重绑）+ build.rs + 消息 SSE 两类 payload 按 `sse_kind` 分流（`message_update` → store/message_updates 全局 revision 总线 → 语音气泡重拉附件详情）+ 乐观消息同 ID 命中就地回填（占位 from_id 或 `tmp_` 前缀，不计新增、不打断上翻）；工作台发送闸门（task 锚点三态 Loading/Failed 禁发 + 重试 · 专注首帧同步派生）+ P0-1 退出专注/通话即清 URL 场景后缀（on_call_ended 三出口 + scene_stale_step/was_reflex 守卫）+ DialFlight 拨号在飞离场 | 应用骨架 / 页面与组件 / 数据与产物 |
| [docs/diagrams/ai-orz-infra.html](docs/diagrams/ai-orz-infra.html) | 基础设施：配置 → 连接池与迁移 → 路径与 JSONL → 后台任务 → 发布；Cron 纯计算住在 common/schedule（前后端共用，含失控扫描护栏） | 启动与配置 / 运行期资源 / 构建与发布 |
| [docs/diagrams/ai-orz-data-model.html](docs/diagrams/ai-orz-data-model.html) | 数据模型（ER 图）：三族九表，字段取自现网 SQLite schema；`agents` 增 cerebellum_provider_id / ear_provider_id / mouth_provider_id 三列（器官 provider 绑定，NULL = 跟随全局默认） | 身份与组织 / 任务与消息 / 知识图谱三件套 |
| [docs/diagrams/ai-orz-testing.html](docs/diagrams/ai-orz-testing.html) | 测试与门禁：fmt / clippy / test / docs_lint / inline-lint 五道关 | 门禁组合 / 测试分层 / 文档与索引 |
| [docs/diagrams/ai-orz-voice-call.html](docs/diagrams/ai-orz-voice-call.html) | 语音五官：耳朵听（ASR 字节嗅探 + 段级调上游）/ 嘴巴说（TTS SSE 分块 + 播放队列 + GainNode 静音）/ 口条第一人称播报（internal_intent）/ 通话=专注项目下的新任务（一次点击完成整链：拿麦→拨号→建 WS→连续采集；上行只发二进制、下行只收文本；转写 final 才落消息触发下游）/ 资源生命周期托管（WS / 周期器 / SSE 三类「创建即需配对销毁」统一走 hooks 基建：单例 + 卸载取消 + 幂等 close + Drop 兜底；两类关闭区分握手失败与连上后掉线）/ **语音面板只对 `call:` 场景可见**（专注 `reflex:` 保留文字输入区），场景快捷按钮态按运行时 mode 校正 / **器官即工具**：耳朵 `listen_audio`（转写回写附件 description，来源 asr）· 嘴巴 `speak_text`（落 mp3 附件，朗读文本写 description，来源 tts）· 器官绑定 ear·mouth provider + 标准音色档位 `VoiceStyle`（协议层 `resolve_tts_voice` 翻译）· 语音消息一等类型 `Audio`（60 秒 / 仅一个音频附件）· 转写划区（`description` = 人工说明 + `[语音转写]` 段）+ `listen_audio` 缓存复用（`force=true` 才重听）+ 资源行注入转写全文（正文已含则只指路）；拨号在飞离场 `DialFlight`（Dialing 期 abandon → 落地侧补 /call/end）+ 通话结束三出口 `on_call_ended` → 页面壳 replace 清 URL `call:` 后缀；**2026-12-31 耳·口器官入驻 soma**：VoiceProcessor（Lane::Voice 常驻）+ Utterance 信号 → Lane::Think + VoiceTurn 一次发言提交 + barge-in 取消 Think 通道 + VoiceOutputEffector（ThinkDelta → 句读 → 复用 tts_stream 流式 TTS）；**2027-01-02 视觉帧通道**：一条 WS binary 两个魔数分道（前 4B == ORZV → 视觉帧 0x02 摄像头 / 0x03 屏幕，否则原样走 ear.send_audio 音频片）· 前端 canvas 640×360 toBlob(image/jpeg, 0.5) 3s 节拍抽帧 · 帧槽 latest-wins + Think 直注 ImagePart（不落盘不建 attachment）· 下行 0x01 云端画面预留不实现 | 通话主链路 / 音频数据面 / 资源生命周期 / ④ 视觉帧通道（2027-01-02：19 组件 / 22 连线 / 4 视图 / 10 卡片，revision cae61429） |

---

## 事件总线架构

详见独立设计文档：[docs/modules/10-异步基建(AOP)/A-设计/consumer_architecture.md](./modules/10-异步基建(AOP)/A-设计/consumer_architecture.md)（事件队列泛型 topic 设计详见 [docs/modules/10-异步基建(AOP)/A-设计/event_design.md](./modules/10-异步基建(AOP)/A-设计/event_design.md)）

### 核心设计要点

| 设计点 | 实现方案 |
|--------|----------|
| 持久化 | 所有事件先存入 SQLite `messages` 表，总线只存 `message_id` 元数据 |
| 崩溃恢复 | 服务启动自动从数据库恢复所有 pending 事件 |
| 优先级排序 | 按 `priority DESC, created_at ASC` 排序，高优先级先出队 |
| 顺序保证 | 相同 `order_key` 保证顺序处理，不同 `order_key` 可以并行 |
| 有序队列归属 | Agent 消息整条留在 `gates[agent_id]`，`global` 只放 ungated 事件；worker 只从**空闲 key 的队首**取 |
| 出队门禁 | 忙碌 / Reflex 下上下文不匹配的消息不出队、不 nack，保持 Pending 安静等待，模式回退后自然被取走 |
| 并发模型 | Tokio 任务调度，相同 key 顺序锁保证顺序 |

---

## 最终实体层次关系

```
Agent (po + brain: Option<Brain>)
  └─► Brain 🧠
       ├─► Cortex (model_provider: ModelProvider, cortex: Box<dyn CortexTrait>)
       └─► Memory
            ├─► CoreMemory (soul: String, capabilities: String)
            └─► working: Vec<MemoryTrace>

Project + Task + Artifact 聚合
  └─► Project
       ├─► po: ProjectPo
       └─► tasks: Vec<Task>
            └─► artifacts: Vec<Artifact>
```

---

## 最新架构完成状态（2026-08-13 更新）

### 总体完成度：**~99.5%** 🎯

| 层级 | 完成度 | 状态 | 关键进展 |
|------|--------|------|---------|
| **DAO 层** | 100% ✅ | 完成 | 25 个 DAO 全部实现并被使用，零闲置（18 核心 DAO + 5 渠道 DAO + a2a 回调 + 1 触发器 + 消息推送）；向量存储后端 4 选 1（LanceDB 生产默认 / HNSW / InMemory 测试默认 / SqliteVss） |
| **DAL 层** | 100% ✅ | 完成 | 23 个 DAL 全部接入业务，零闲置（含 lark、agent_a2a、agent_codex、backup、log_query、message_push、mcp_tool、cron_trigger 等专属 DAL）；MemoryDal 支持种子节点推荐与图谱遍历、tags 语义过滤 |
| **Domain 层** | 100% ✅ | 完成 | 7 个领域全部完整实现（organization/hr/finance/message/runtime/project/system）；用户偏好双源沉淀（users.preferences + 图谱 user_preference tag） + 安全守卫 |
| **适配层（Adapter）** | ~99% ✅ | 接近完成 | 8 大业务域 API 全部上线（organization/hr/finance/project/user/health/system/a2a 公开回调），含 AOP Producer（外部 WS 事件接入 + 轮询）；HTTP Handler / 公开回调 Handler / AOP Producer 同属适配层 |
| **Consumer 层** | 100% ✅ | 完成 | 通用消费者框架 + Message Topic 三层分发；23 个消费者注册（调度器、Agent 循环、任务、消息、工具执行/日志/统计、思考轮次、技能/制品事件、本体认证、联邦四条等） |
| **Frontend 层** | ~97% ✅ | 接近完成 | Dioxus Router + 46 条路由 + Tailwind CSS v4 + DaisyUI v5（30+ 主题），知识图谱 Canvas HUD 驾驶舱风格 + SVG 兜底，Workspace 对话机制 + HUD 流光提示，文档中心动态加载 docs/articles 文章 + docs/diagrams 架构图 |

---

### 已完成架构里程碑

#### ✅ 1. Message Domain 全链路完成
- **消息管理 + 8 个渠道管理 + 多渠道投递** 全部实现
- **67/67 测试通过**，覆盖率 100%
- 纯 match 分发架构，无 trait，无循环依赖
- 所有渠道 DAO 完全独立平放在 dao/ 下
- DAL 统一整合配置管理 + 消息分发

#### ✅ 2. Project/Task/Artifact 领域完整实现
- **23 个 DAL 方法** + **Domain 层完整业务编排**
- PO 与业务实体分层：业务实体内部持有 PO，DAL 层转换
- 软删除模式：`status = 0` 视为已删除，常规查询自动过滤
- 聚合模式：Project 聚合 Task，Task 聚合 Artifact

#### ✅ 3. Tool Domain 完整实现
- **27 个 DAL 方法** + **management 业务逻辑**
- 统一工具调用架构：execute_auto / execute_manual 三层分发，Manual 通过特殊 internal 工具转发同步/异步调用
- 工具调用记录复用消息表：工具调用本身是特殊 Message

#### ✅ 5. Runtime Memory 运行时记忆模块完成
- **Runtime Domain 新增 Memory 子模块**，实现记忆读写通用接口
- **最薄封装设计**：100% 复用 DAL 层方法和结构体，核心接口零重复定义
- **三层统一复用**：`MemoryCreateParams` → `MemorySearch` → `MemoryQuery` 全链路复用，PO/DAL 新增字段时 Runtime 层自动兼容
- **对齐 Domain 架构规范**：与 `tool_execution` 实现风格一致，采用 `Arc<dyn Trait>` 单例模式

#### ✅ 6. 分层架构执行质量 100% 合规
- 所有 Handler **严格通过 Domain 调用**，没有直接调用 DAL/DAO
- 依赖方向完全正确：上层依赖下层，无反向依赖
- Domain 通过 `Arc<dyn Trait>` 注入 DAL，完全符合 DIP 原则

---

### 待完善架构项

| 优先级 | 任务 | 说明 |
|--------|------|------|
| ✅ 已完成 | ToolCallResult trace_ref 协议字段 | ToolCallResult 已完成不复制 request args、inline size bound、基于 call_id/tool_id 的 ToolCallEntry 查询，并已强类型携带 `trace_ref = ToolCallTraceRef { tool_id, call_id }`；成功和已开始执行后失败可携带真实引用，执行前/策略失败不伪造；attachment / artifact 仅用于用户下载或 Project Artifact 产物化 |
| ✅ 已完成 | 对话功能 MVP | 左右分栏布局（项目列表 + 对话区）、消息气泡展示、双向分页、SSE 实时消息推送 |
| ✅ 已完成 | 消息实时推送 | SSE（Server-Sent Events）长连接已上线，订阅者模式 + DAO 层连接管理 + broadcast 广播，替代旧版短轮询 |
| ✅ 已完成 | 统计模块驱动的外部唤醒轮次 | ToolCallResult 可触发 Agent 下一次唤醒；基于 task/agent/conversation 运行统计的决策；最终用户答复由 Agent 在 CortexDao think 回合内调用 `send_message` 等工具发出 |
| ✅ 已完成 | Agent 思考记忆链路 | Agent 触发 → Runtime Memory 读写；Short-Term memory 支持 task_id 注意力聚焦与 trace_ids 强制写入；Long-Term 图谱支持 recommend_seed_nodes 与 traverse_knowledge_graph 遍历检索 |
| **P2** | message 消费推送全链路 E2E | consumer → domain_message → dal_message_channel；Manual ToolCallRequest → Runtime → ToolCallResult 最小闭环已完成，后续补更多 E2E |

---

## 分层职责清晰化

| 层级 | 模块 | 职责 |
|------|------|------|
| **models** | 实体定义 | 定义所有持久化对象和业务实体 |
| **service/dao** | 数据访问层 | 数据库访问，文件读写 |
| **service/dal** | 业务逻辑层 | 组合 dao 完成业务逻辑 |
| **service/domain** | 领域层 | 核心业务规则，编排 dal |
| **handlers** | HTTP 接口层 | 接收请求，调用 domain，返回响应 |

---

## 三层设计哲学

经过多轮开发实践，总结出各层的核心设计思想：

| 层级 | 核心 | 设计要点 |
|------|------|---------|
| **dao** | **注重多态** | 定义接口协议，不同存储有不同实现，上层业务面向接口编程。例如：`ToolDao` 定义接口，`ToolDaoSqliteImpl` 提供 SQLite 实现。 |
| **dal** | **注重继承** | 基础 dal 实现通用逻辑，特殊需求通过继承基础 dal 进行扩展。基础 dal 复用通用逻辑，特殊 dal 只需要实现差异部分。 |
| **domain** | **注重组合** | 一个领域组合多个 dal，通过编排完成业务逻辑，保持高内聚低耦合。上层 handler 通过组合不同领域完成具体业务。 |

**图示：**
```
dao:  [ToolDao ◇─── ToolDaoSqliteImpl]  (多态：接口 → 多种实现)
dal:  [ToolDalBase ◇─── ToolDalSpecial] (继承：基础 → 扩展特殊)
domain: [ToolDomain ←---- (ToolDal + AgentDal + MessageDal)] (组合：多个 dal 编排)
```

---

## 设计原则

1. **严格分层不跨级调用** → 遵循 `handlers → domain → dal → dao → models` 层级依赖
2. **域之间只通过参数交互** → 一个域不得引用另一个域。需要两份数据时由上层适配层
   （handler / consumer）编排：先调 A，把结果作为参数传给 B。两侧共用的**值对象
   必须下沉 `models`（实体/值对象）或 `common`（跨 crate 共享）**，共用的**纯算法 /
   常量**下沉 `pkg` / `common::constants`。判断标准是「谁拥有它的语义」，不是「谁在用」。
3. **反向依赖绝对禁止** → `dal → domain`、`models → domain`、`domain → 适配层`
   （`consumer` / `handlers`）、`dao → dal`、`pkg → service`。出现这类引用一律视为
   「类型 / 常量放错了层」：抽出来下沉，而不是用 re-export 或 feature 掩盖。
4. **所有 service 层方法必须传递 RequestContext** → 方便日志追踪和扩展
5. **原始细节不占内存** → 短期长期都在数据库，只在需要时检索
6. **渐进式演进** → 短期积累到一定数量触发归纳，不断更新核心记忆和知识图谱
7. **人类可读 + 程序易解析** → 原始细节按天 JSONL 存储，不需要工具直接查看，统计分析也方便

---

## 分层架构最佳实践

> **重要**：经过工具绑定架构的重构实践，我们总结了完整的分层架构规范和陷阱规避指南。
>
> 📖 **详细实践记录**：请参考 [LAYERED_ARCHITECTURE_PRACTICE.md](./LAYERED_ARCHITECTURE_PRACTICE.md)

### 核心分层原则重申

```
Handler (API)
    │
    ▼
Domain (领域逻辑) ← 组合多个 DAL，编排业务流程
    │
    ▼
DAL (业务数据) ← 组合多个 DAO，组装业务实体
    │
    ▼
DAO (数据访问) ← 单一数据源 CRUD
```

### 绝对禁止的反模式

| 反模式 | 危害 |
|--------|------|
| ❌ DAO 层调用其他 DAO | 分层边界模糊，测试隔离困难 |
| ❌ DAL 层调用其他 DAL | 循环依赖风险，复杂度失控 |
| ❌ 跨层直接访问（如 Handler 直接调 DAO） | 业务逻辑散落，难以维护 |
| ❌ DAO 层做实体组装/装饰 | 业务逻辑泄露到数据层 |

---

### PO 与业务实体分层规范（2026-05-11 新增）

经过 Project/Task/Artifact 三大模块的完整重构，我们确定了 PO 与业务实体的分层边界设计。

#### 核心原则
**PO 仅在 DAO/DAL 层内部使用，绝对不对外暴露到 Domain 层及以上**

| 层级 | 可使用对象 | 数据转换 | 接口签名规范 |
|------|------------|----------|------------|
| **DAO 层** | 仅 PO | PO ↔ 数据库 | `fn create(&self, po: &XxxPo) -> Result<()>` |
| **DAL 层** | 内部：PO，对外：业务实体 | PO ↔ 业务实体 | `fn create(&self, ctx: RequestContext, entity: &Xxx) -> Result<()>` |
| **Domain 层** | 仅业务实体 | 业务实体 ↔ Command | 所有方法无 PO 依赖 |
| **Handler 层** | 业务实体 + DTO | DTO ↔ 业务实体 | HTTP 接口层 |

#### 业务实体标准设计

**模式：业务实体内部持有 PO 字段**
> 该模式的 Project 实体实现见：[src/models/project.rs::Project struct](src/models/project.rs#L65-L73) + [impl Project getter 行为方法](src/models/project.rs#L144-L156)（统一惯例：业务实体 `pub po: XxxPo` 字段 + 通过 getter 方法暴露常用语义如 id()/status()）

**设计优势：**
1. ✅ **零转换成本**：DAL 层直接通过 `&xxx.po` 传递给 DAO，无需字段逐一映射
2. ✅ **易维护**：修改 PO 字段时只需修改一处，业务实体自动兼容
3. ✅ **100% 向后兼容**：现有测试和业务逻辑无需修改
4. ✅ **高性能**：写操作使用引用传递 `&`，避免不必要的 clone

#### DAL 层接口设计范式

> ProjectDal trait 的完整真实定义见：[src/service/dal/project.rs::ProjectDal](src/service/dal/project.rs#L92-L160)（当前实现含 14+ 个方法：create/update/delete、find_by_id、get_project(with_progress_summary/task_graph/artifacts) 三附带信息、query + count 通用分页、task 关联、artifact 关联 CRUD、进度汇总、任务图、update_task_progress 等）

#### RequestContext 跨层传递规范

**统一使用 `ctx.clone()`：** RequestContext 结构体已 derive Clone（内部 Arc 引用，clone 成本极低，仅指针复制），见 [src/pkg/request_context.rs::RequestContext derive(Clone)](src/pkg/request_context.rs#L22-L29)。规范：跨多个 service 层调用时一律 `ctx.clone()`，禁止所有权移动（避免「第一个调用消费 ctx，后续调用不可用」的编译错误）。

**理由：**
- RequestContext 内部是 Arc 引用，clone 成本极低（仅指针复制）
- 避免所有权移动导致的编译错误
- 与 message domain 风格保持一致

#### 软删除设计范式

**`status = 0` 视为软删除，常规查询默认过滤：** TaskDao find_by_id 的实际 WHERE 子句示例见 [src/service/dao/task/sqlite.rs find_by_id](src/service/dao/task/sqlite.rs#L126-L134)。典型状态约定：`TaskStatus::Cancelled = 0`、`OrganizationStatus::Disabled = 0` 等；需查询历史/恢复时使用 `query` 方法绕过该过滤。

**典型场景：**
- `TaskStatus::Cancelled = 0` - 取消的任务视为已删除
- 需要查询历史/恢复时，使用 `query` 方法绕过过滤
- 测试适配：cancel 后 get 返回 None 是预期行为

> 📖 **完整重构记录和决策过程**：请参考 [LAYERED_ARCHITECTURE_PRACTICE.md](./LAYERED_ARCHITECTURE_PRACTICE.md) 和 [project_management_design.md](docs/modules/05-任务与项目/A-设计/project_management_design.md)

---

> ⚠️ **历史记录**：项目已移除 rig-core 依赖，改用原生 CortexDao 实现（`OpenAiCompatibleCortexDao` 直接 HTTP 调用 OpenAI 兼容 API）。以下 rig-core 编译问题作为历史记录保留，不再适用于当前架构。

`rig-core` crate 的内部模块结构在版本升级时可能发生变化，导致编译错误。**解决方案（历史）：**

- 确保 `Cargo.toml` 使用 `edition = "2024"`
- 从正确路径导入：`use rig::tool::{ToolDyn, ToolError};`
- 避免从 `rig::completion::*` 导入工具相关类型
- 必要时锁定精确版本：`rig-core = "=0.34"`

完整问题记录和解决方案详见 [LAYERED_ARCHITECTURE_PRACTICE.md](./LAYERED_ARCHITECTURE_PRACTICE.md)

---

## 支持的模型提供商

| 提供商 | 实现文件 | 支持 |
|--------|----------|------|
| OpenAI 官方 | `service/dao/cortex/native/openai.rs` | ✅ |
| DeepSeek | `service/dao/cortex/native/openai_compatible.rs` | ✅ |
| 阿里云通义千问 | `service/dao/cortex/native/openai_compatible.rs` | ✅ |
| 字节跳动豆包 | `service/dao/cortex/native/openai_compatible.rs` | ✅ |
| Ollama 本地 | `service/dao/cortex/native/ollama.rs` | ✅ |
| 自定义 OpenAI 兼容接口 | `service/dao/cortex/native/openai_compatible.rs` | ✅ |

---

## 类型安全设计

### 枚举类型安全

项目中所有存储为整数的枚举字段，现在都直接使用 Rust 枚举类型存储：

| PO 实体 | 枚举字段 | 枚举类型 | 说明 |
|---------|----------|----------|------|
| `AgentPo` | `status` | `AgentStatus` | 已完成 |
| `ModelProviderPo` | `status` | `ModelProviderStatus` | 已完成 |
| `ModelProviderPo` | `provider_type` | `ProviderType` | 已完成 |
| `OrganizationPo` | `status` | `OrganizationStatus` | 已完成 |
| `UserPo` | `role` | `UserRole` (common) | 已完成 |
| `UserPo` | `status` | `UserStatus` | 已完成 |

**实现方式：**
- `common` 中定义枚举，使用 `#[repr(i32)]` + `#[derive(sqlx::Type)]` 派生宏实现 SQLite 类型映射
- 实现 `From<i64>` 适配 sqlx 0.8 类型推断
- 存储到 SQLite 自动转换为 `i32`，读取自动转换为枚举
- 编译期类型检查，避免 magic number 错误
- serde 序列化保持整数输出，API 契约不变

## 数据库设计

所有建表语句都以 `migration/` 目录下的 SQL 脚本为准（sqlx 0.8 migration 管理 + `.sqlx` 查询缓存）。核心业务表清单：

| 表名 | 对应实体 | 说明 |
|------|----------|------|
| `agents` | `AgentPo` | |
| `model_providers` | `ModelProviderPo` | 支持多模态，新增 EmbeddingProvider 配置 |
| `organizations` | `OrganizationPo` | |
| `users` | `UserPo` | 新增 `preferences` JSON（用户自报偏好）与 `identity_credentials` JSON（AES-256-GCM 加密的外部身份凭证） |
| `messages` | `MessagePo` (事件总线消息) | |
| `tasks` | `TaskPo` | |
| `projects` | `ProjectPo` | |
| `artifacts` | `ArtifactPo` | |
| `attachments` | `AttachmentPo` | |
| `mcp_servers` | `McpServerPo` | |
| `message_channels` | `MessageChannelPo` | |
| `short_term_memory_index` | `ShortTermMemoryIndexPo` | FTS5 索引 + 向量索引 |
| `long_term_knowledge_node` | `LongTermKnowledgeNodePo` | 支持 tags（含 `user_preference` 标签） + 向量索引 |
| `knowledge_reference` | `KnowledgeReferencePo` | |
| `knowledge_node_relation` | `KnowledgeNodeRelationPo` | |
| `cron_triggers` | `CronTriggerPo` | 系统/用户级定时任务，启动幂等注入 2 条系统默认任务 |
| `aop_events` / `aop_queues` 等 | AOP 事件队列持久化表 | 崩溃恢复与顺序保证 |

---

## 向量存储后端（可插拔）

记忆、Agent、工具、任务、技能等所有支持向量检索的实体，均通过 `VectorStore` trait 抽象屏蔽存储差异：

| 后端 | 适用场景 | 说明 |
|------|----------|------|
| **LanceDB**（生产默认） | 生产环境持久化 | 高性能列式存储，基于 fastembed 本地推理，适合 GB 级规模 |
| **HNSW** | 纯内存高性能 | 常驻内存，延迟最低，适合中等规模热数据 |
| **InMemory**（测试默认） | 单元测试、临时环境 | 每次初始化新建实例，完全隔离，零外部依赖 |
| **SQLite VSS** | 嵌入式 SQLite 扩展 | 与主库共存，单文件部署，性能随规模下降较快 |

---

## 单元测试规范

- 每个 DAO/DAL/Domain 模块对应一个单元测试文件
- 每个单元测试独立，使用随机临时 SQLite 文件，互不干扰
- 每个测试在执行前重新初始化 storage，保证干净环境
- 所有建表使用定义好的常量，不重复写 SQL
- 当前项目总测试数：**1101 个**（后端 961 = 875 单元 + 86 集成；前端 82；common 58）→ **全部通过** ✅；CI 覆盖率门槛 PR 38% / main 45%，clippy `-D warnings` 零容忍（后端 + 前端 wasm32）

### 测试设计要点

| 问题 | 解决方案 |
|------|----------|
| OnceLock 只能初始化一次 | 每个测试重新初始化 storage，使用随机数据库文件名 → 完全独立 |
| 一个测试 panic 影响其他 | 每个测试独立运行，互不干扰 → 失败只影响自己 |
| 代码可读性 | 每个测试短小精悍，独立清晰 → 好维护 |
