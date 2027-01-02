# docs/diagrams · 架构图目录

本目录存放**自包含 HTML 架构图**：单个文件内含全部样式、脚本与数据，克隆仓库后本地双击即可交互，也可在 GitHub Pages 落地页 / 前端文档中心在线渲染。

> 更新方式：重新生成后**覆盖同名文件**即可；不要引用外部 CDN、不要把图拆成多文件。

### ⚠️ 图纸母本（candidate.json）不在仓库内 —— 改图形必须同时改母本

本目录只存**产物 HTML**，绘图源（`candidate.json`）历来留在工作区。这带来一个
**不报错的腐坏路径**，已在 2026-12-12 的「反射模式 → 专注模式」改名中实证：

> 当轮为了快，直接手改了 5 张 HTML 里的措辞（`<title>` / `<h1>` / 正文描述句），
> 母本没同步。产物当时是对的，门禁也全绿；但**下一次从母本重编译会静默回滚**
> 这批改名——不报错、不告警、`archify check` 依然 pass。

2026-12-13 复核结论（逐张实测）：

- `ai-orz-reflex.html`：母本已回填标题措辞，重编译产物与入库文件
  **逐字节一致**（871,076 B，sha256 `63c250f2f6ba…`）⇒ 该图已自洽；
  回填后的母本存放在项目的 `workspace/diagram-sources/ai-orz-reflex.candidate.json`。
- `architecture` / `frontend` / `messaging` / `think-path` 四张：盘上现存母本
  **比入库产物更旧**（`meta.repository.revision` 分别停在 `40d57819` / `241dc1a4`，
  而入库产物是 `5613feec`；`think-path` 母本里 `cerebellum_router` 的 sublabel
  仍是已删除的「浅答成本门 · 入口门与池已删」，证据路径也还是协议下沉前的
  `src/service/dao/cerebellum/client.rs`）。⇒ **这四张图目前无法从现存母本复现**，
  再次编译会同时丢掉改名与 2026-12-12 图纸笔的删门说明。

因此改图形时按下面任一条执行，且**必须在提交说明里写明用的是哪条**：

1. **有母本**：先改母本，再从母本重编译，最后用 `cmp` 对入库文件做逐字节比对；
2. **母本缺失或过期**：从入库 HTML 逆向重建母本（先例见「视觉可读性专项」那节的
   `tool-context`），重建后同样做 `cmp` 自证，并把重建出的母本一并留档。

**只改 HTML 不改母本，等于给下一次重编译埋一个静默回滚点。** 这条不靠自觉：
判据是「重编译后的 `cmp` 是否逐字节一致」，不一致就说明母本没跟上。

---

## 一、一张图一个抽象层级

- **总图**只回答「系统里有哪些容器、请求怎么流、细节去哪看」（容器级）。
- **专题图**回答「这个子系统的能力线、链路过哪几层、口径是多少」（组件级 + 时序混合）。
- 不把子系统塞进总图：总图连 8 个业务域都只用一行字概括，单拆某一个会破坏层级一致性。

## 二、清单（20 张）

| 文件 | 层级 | 讲什么 | 视图 | 对应知识库模块 |
|---|---|---|---|---|
| [ai-orz-architecture.html](./ai-orz-architecture.html) | 容器级总图 | 三级 workspace、四层单向调用、存储与外部系统、认知架构分层 | 主请求路径 / 异步与 Agent 运行时 / 持久化 | 00-总览与架构 |
| [ai-orz-think-path.html](./ai-orz-think-path.html) | 组件级 | Soma 神经中枢与轨迹（2026-12-29 图引擎下线后重画）：信号进中枢（wake_with_soma 提交 OrganismSignal::Message）→ 门控 → OrganismRouter 分五路（Lane::Think / Reflex / Settle / ReflexBrain / Voice） → 三条慢通路共用 round_runner 轮次内核（ThinkProcessor / run_settle / run_guidance）→ 快通路 ReflexProcessor 常驻会话（ReflexFrameSensor → ReflexProcessor → ReflexOutputEffector）；语音耳器官 VoiceProcessor（Lane::Voice 常驻会话：Utterance → Lane::Think）→ 动作出效应器（ThinkRound 投影 ThinkOutputEffector · Reply 答复路由 RuntimeReplySender 落库前补引用 · VoiceOutputEffector 口：ThinkDelta → 句读 → 流式 TTS）→ SomaTraceObserver 写穿 soma_trace（事件行）→ trace_query 按 (agent, run) 归并 → query_soma_traces → 前端轨迹时间线 · 机制层 soma 不认识业务（8 端口 trait：Guard/Router/Processor/Session/ToolPort/Sensor/Effector/Observer），业务层 soma_business 提供信号·动作·路由 · 旧七相位 / 十分区 ContextKey / GraphRuntime 共享总线 / ActivationBudget 已随 pkg/think_path 整批删除（commit 03f57681） | 五条 Lane（含 Voice）+ 工具就绪即派 / 有界重试与真实 token 水位 / 动作与效应器 / 轨迹链路（2027-01-01 二轮重渲染：18 组件 / 19 连线 / 4 视图 / 19 卡片，evidence revision 4e877b7c） | 02-Agent运行时 |
| [ai-orz-tools.html](./ai-orz-tools.html) | 组件级 | CoreTool 三协议路由（Builtin / HTTP / MCP）+ **工具壳与子命令**（HTTP / MCP 收敛为「一个壳 + 一组 action」：模型只见 `{action, arguments}`；`help` 是基础指令、本地渲染、不落库、不依赖远端；壳级共享项不可被单个 action 覆盖；schema 为派生字段，写入口必重算；MCP 壳 id = `mcp.{server_id}`，sync 命名冲突整批不写、带别名重放）+ 工具级凭据契约与身份注入 + **动态注入模板**（HTTP `header_injections` / Shell `env_injections`，占位符只认 `{{match.<key>}}` / `{{args.<key>}}`，静态 headers 收窄为纯字面量，同源头冲突配置期全拒）+ 策略判定（脚本注册表：`policy_sets` / `rule_fragments` 双 `kind='script'`，进程级注册表，无静态兜底）与六态授权 + 技能包装配 | 三层调用 / 策略与授权 / 注册与装配 | 06-工具与技能 |
| [ai-orz-tool-context.html](./ai-orz-tool-context.html) | 组件级 | 工具调用中的上下文（身份）数据流转：声明（`CredentialKind` 的 `UserInfo` / `AgentInfo` 两个非凭据变体 + `field` 白名单 + `binding` 四注入点）→ 解析（`is_identity` 二元分派 + 未命中按来源分叉）→ 注入（`check` 注入 + `base_env` 九键末位硬 insert）→ 使用（git 子进程 4 个 `GIT_*` / commit-msg hook）；另有**对局变量注入**：`{{match.<key>}}` 取 `RequestContext.match_vars`、`{{args.<key>}}` 取调用入参，**不进 base_env / 上下文载体**（Debug 脱敏），HTTP 缺变量跳过该头 / Shell 硬失败 | 四层主链路 / 失败语义分叉 / 注入与优先级 / 落点实证 | 06-工具与技能 |
| [ai-orz-aop.html](./ai-orz-aop.html) | 组件级 | pkg/aop 六 Trait + Registry 单例 + 23 处注册（10 Sync + 11 Async + 2 走 trait 默认 Sync）+ 3 类 tick 生产者 + context_carrier 贯穿 | 一次事件流转 / 启动顺序 / 生产者与兜底 | 10-异步基建(AOP) |
| [ai-orz-reflex.html](./ai-orz-reflex.html) | 组件级 | 专注模式：反射走 Soma 神经中枢 Lane::Reflex（ReflexHost 每 Agent 装配一个 SomaSystem：ReflexProcessor 常驻会话 + ReflexFrameSensor 按节拍拉取 → ReflexFrame 信号 + ReflexOutputEffector → agent.reflex.output） → 五段主链路（上行刺激 → route_signal 来源分流 → 批帧进 ReflexProcessor 会话 → 动态脚本 decide 每批唯一决策 → 协议查表 → 轻量档工具执行）→ 四档决策阶梯（act · cerebellum · tactic · brain） · 批量帧协议 · 三型关键帧（判定 > 变化 > 3 秒抽样）· 载体分工（产物为权威源；规则片段 ns::fn()）· 主动拉取 · 动作组与元动作 · 对局变量注入（artifact.match → RequestContext.match_vars → {{match.<key>}}） · 反射上下文隔离判据（routes_to_reflex：binding 存在 + 显式匹配；未声明留常规通路）· 2026-12-29 reflex_graph / 旧会话宿主（pkg/reflex/host.rs、session.rs）与 lifecycle/reflex.rs 已删 | 五段主链路 / 快慢双环 / 会话与监督 / 载体分工 / 主动拉取与帧记忆 | 02-Agent运行时 |
| [ai-orz-memory.html](./ai-orz-memory.html) | 组件级 | 四层记忆（Core / Working / Short / Long）+ 两条 JSONL（writer + 旁车索引）+ 融合分排序 + 短期记忆索引分层 + 睡眠沉淀（图谱 / 技能 / Soul 三层归位） | 四层记忆 / 存储面 / 检索与沉淀 | 03-记忆系统 |
| [ai-orz-ontology.html](./ai-orz-ontology.html) | 组件级 | 受控词表 TBox + 属性定义与门闩 + 骨架三元组 + 漂移与有效性治理（口径与现网 `get_ontology_drift_dashboard` / `get_property_effectiveness` 同源） | 读侧链路 / 写入门闩 / 治理面 | 00-总览与架构 |
| [ai-orz-org-federation.html](./ai-orz-org-federation.html) | 组件级 | 多级组织 + UserRole 并查集继承 + JWT 双模式 + 身份凭证 + 配对码建联与跨组织签名 | 组织与角色 / 认证与凭证 / 联邦组网 | 01-组织与权限 |
| [ai-orz-task-project.html](./ai-orz-task-project.html) | 组件级 | TaskStatus 六态（含 PendingReview=5）+ 验收闭环 + dependencies DAG（`DependencyReadiness` 单一口径：pending/stale 分箱，创建时未就绪不派发、就绪后按任务去重补发）+ execution_plan / result 增量 + Project 五字段注入 + `projects.kind` 项目类型字段（创建时定、更新接口不改，停滞巡检与专注工作区判据一律按 kind，不再靠名字前缀 / tag 猜）；入口先做承接 Agent 存在性校验（拒绝即零落库）；唤醒门闩判定外置成策略脚本（缺失或出错一律放行并告警）；看板/工作台落 `frontend/src/pages/workspace/`（三栏布局 + 固定席位场，`WorkspaceView` 四变体）| 任务状态机 / DAG 与唤醒 / 项目聚合 | 05-任务与项目 |
| [ai-orz-messaging.html](./ai-orz-messaging.html) | 组件级 | 渠道入站归一化 → 路由策略（含回复仲裁与协作压力）→ 入站过滤（规则门 + 小脑相关性门，渠道无关）→ MessageDomain（builder / delivery）→ 出站媒体分类（MIME 单点判定 / 超限跳过）→ 附件字节流与正文引用 → DAL/DAO → SSE 与唤醒；读侧收窄一律下推 SQL（对话页左栏项目列表同口径：类型 + 状态过滤与分页全部下推，前端筛会让分页与总数失真）· 语音消息一等类型 Audio（必须且只能带 1 个音频附件 + 正文 1 条音频引用，不归一为 Mixed；入站不自动 ASR，平台自带转写是免费元数据；仅唯一附件是语音才按 Audio 提交）· **消息 SSE 增量更新**（`message_update` 判别位分流 → 按 `target_id` 递增 revision → 气泡重拉附件详情，写入即上屏；best-effort，轮询兜底）· 语音转写 `description` 划区（人工说明 + `[语音转写]` 段）+ `listen_audio` 缓存复用（`force` 才重听）+ 资源行注入转写全文（正文已含则只指路）· **项目 ↔ 群会话绑定 + 出站群目标优先级（来源群优先）+ 跨渠道唯一值派生**（`message_channel_conversations` 加 `project_id` / `chat_type` / `display_name` + `idx_mcc_project`；入站 upsert 的 DO UPDATE 不含 `project_id`、`display_name` 非空不被覆盖；入站「会话绑定优先、渠道 `scope_project` 兜底」+ 入站身份三级归属（① 会话绑定行 `user_id`（私聊绑用户，p2p 会话 ↔ 用户，会话优先覆盖）→ ② `(app_id, open_id)` 命中专属渠道 → 渠道归属者为 `from_id` → ③ 未命中按同 app 通用渠道兜底；专属渠道拒非绑定发送者）+ 私聊绑用户（`message_channel_conversations.user_id` + `idx_mcc_user`，可空零回填；p2p-only、与 `project_id` 互斥；前端会话表加「绑定用户」列 + p2p 用户下拉；出站无群目标无引用回复时按 `user_id` 定向 p2p 会话绑定直发，门闩 `channel.agent_id == sender`）；出站优先级：引用回复 → 来源群（`chat_id` 反查会话绑定挑本 Agent 活跃群渠道）→ 跨渠道唯一值派生（读时派生不回写）→ 项目绑群（逐候选 continue，agent 不匹配绝不选中）→ 私聊兜底，只认 `chat_type=group`；群直发前过**渠道 Agent 归属门闩**（渠道 `agent_id` 须等于产出方，不一致降级私聊 / 投影跳过，查渠道失败不放行）；Agent↔Agent 消息统一在 `send_to_agent` 内镜像进群（来源群优先，无群上下文不投影）；`PUT /message-channels/{id}/conversations` 归属校验 + 只群可绑项目 + 工具 tag 开放给 Agent） · **投递上下文继承 `resolve_message_context`（2026-12-24）**：未填继承调用 ctx、缺侧仅同项目/同任务才补齐、空串折叠 None、`__default__` 哨兵折叠（4 个调用点） · **机器人进群 `im.chat.member.bot.added_v1` → `lark.bot.added` → 群会话记录自动建档**（消费侧 `lark_bot_added`（Async·无 `notify_producer`）→ `bind_bot_added_conversation` 空 chat_id / 已有活绑定不覆盖 / 无渠道 → `Ok(false)`，否则 `bind_conversation(..., "group")` upsert） · **话题继承（2026-12-25）**：`auto_reply_to_id` 门闩认 `ctx.agent_id`（槽 key=agent_id）+ 双路不串线 → 用户消息唤醒态 `send_message` / `send_message_to_agent` 不传 `reply_to_id` 时自动挂 `ctx.trigger_message_id()` 锚点（有话题进话题、没有话题走引用回复） · **消息上下文三期（2026-12-26）**：链根 trigger 继承（`resolve_chain_and_group_context` 在 `reply_to_id` 为空时从 `ctx.trigger_message_id()` 继承 `root_id` / `thread_id` / `chat_id`，不设 `reply_to_id`；`send_to_agent` / `send_to_user_with_type` / `send_tool_call_request` 三路共用，`send_task_assignment` 同补，`handle_tool_call_request` 显式锚 trigger）+ 知会 / 框架直发补 `reply_to_id` 锚（`notify_message_source` 两分支 + `notify_agent_failure` → `message.po.id`；A2A 回投 → `task.trigger_message_id`，空串→None 按头消息）+ 发消息工具 description / 《协作沟通》技能 / 提示词 §2 补「project_id / task_id 有明确上下文就补齐」 · **引用回复链根兜底（2026-12-27）**：`resolve_reply_target` 在父消息无 `external_key`（站内消息：Agent↔Agent 的派单 / 汇报 / 待验收知会）时沿 `root_id` 上溯一次到链根（`parent.root_id` 非空优先，空则回退 `message.root_id`），guard：无 root / `root == message.id` / `root == parent_id` → `None` 不查库；链根 `external_key` 非空 → 用链根三元组（`external_key` + `thread_id` + `chat_id`）构造 `ReplyTarget` → 仍走 reply 端点 + `in_thread=true` 落回原话题；链根也无键 → `None` 降级；父有键走原路不变（此前父无键直接 `None` → 渠道侧 `send_message(chat_id)` 直发 → 飞书话题模式下自成新话题） · **取消思考（2026-12-27）**：`MessageStatus::Cancelled=5` 终态·照常展示（不复活）· 取消提示消息 cancel_notice 进消息链（to_role=User 只投递不唤醒）· 前序消息〔用户已取消〕标记 + 区块头「已取消消息」引导 · 前端「已取消」角标（不计未读） | 入站与路由 / 编排与投递 / 存储与唤醒 | 04-对话与消息 |
| [ai-orz-a2a.html](./ai-orz-a2a.html) | 组件级 | **A2A v1.0.1**：Agent Card（`/.well-known/agent-card.json`，`supportedInterfaces[]`）+ JSON-RPC 四方法（`SendMessage` / `GetTask` / `CancelTask` / `SendStreamingMessage`）+ 协议映射与回调 + 30s 轮询兜底 + 联邦签名 | 协议入口 / 结果与兜底 / 联邦与长连接 | 07-外部Agent(A2A) |
| [ai-orz-search.html](./ai-orz-search.html) | 组件级 | FTS5 全文 + 向量检索 + 图谱遍历三路召回 + 属性精确过滤 + `ids` 直取与 `include_retired` / `include_history` 受控出口 + 融合排序唯一入口与种子推荐双路径 | 工具入口 / 三路召回 / 存储面 | 08-搜索 |
| [ai-orz-stats.html](./ai-orz-stats.html) | 组件级 | 业务事件 → AOP 同步消费 → 四类指标落库（含按时序桶的耗时统计）→ 采集器落 pkg/stats/runtime（全局单例，handler 直读）→ 监控 API 与看板 | 采集 / 聚合 / 读取与看板 | 09-统计与监控 |
| [ai-orz-schedule.html](./ai-orz-schedule.html) | 组件级 | `cron_triggers` 四组顶层参数（When 时间规则三选一 / Who 三字段分工 / What action 列优先回落 payload / How behavior 三值静态决定消费语义） → `common/schedule/` 纯计算（`cron` > `interval` > `run_at` 优先级 · occurrence 展开 · `MAX_SCAN_STEPS=100_000`） → `CronDispatchQueue` 事件驱动派发（`schedule.changed` 即时入队 · 1s tick · 60s 兜底扫 DB · 版本两道防线）→ Scheduler Consumer 租约领取后三分派（SyncMaintenance / AsyncNotify / AsyncAgentWakeup）→ 时刻型按 `fired_at` / Interval 按 `finished_at` 推进 → `TriggerExecEvent` 按「一次 attempt」落 DuckDB `trigger_exec_events`（success / skipped / failed 都记，与 `cron_triggers.total_runs` 配额游标是两张账） → 管理端列表（状态过滤与分页下沉数据端、筛选变更自动重查）与详情页（编辑区按需展开） | 配置写入 / 触发与留痕 / 管理端回读 | 05-任务与项目 |
| [ai-orz-frontend.html](./ai-orz-frontend.html) | 组件级 | Dioxus WASM 入口 / 路由（46 条）/ 页面模块（75 个 .rs）/ 聊天输入区单一实现（ChatInputArea，页面壳只建信号不读）/ 对话页左栏项目列表真分页（类型 + 状态过滤与 limit/offset 全部下推后端，前端只持当前页下标与后端 total；专注项目按 `projects.kind` 单独成 tab）/ HUD / API 客户端 + 产物预览（HtmlPreview 唯一渲染出口）+ 工作台现场化（workspace/ 十一模块，固定席位场 + 5s 场景投影轮询；工作台上下文四元组；Global 无上下文＝与接待 Agent 的 1v1，跨所有项目上下文）+ 缓存管理页 + 专注浮层（轮次+强度+上下文水位，水位改事件驱动、轮询兜底；累计用量走事件账本、逐轮相加无 TTL）+ build.rs 产物 + **消息 SSE 两类 payload 按 `sse_kind` 分流**（`message_update` → 全局 revision 总线 → 气泡重拉）+ 乐观消息同 ID 命中就地回填（不计新增、不打断上翻） · **工作台发送闸门 + 退出场景清 URL（2026-12-24）**：task 锚点三态（Loading/Failed 禁发 + 重试）· 专注首帧同步派生 · P0-1 退出专注/通话即清 URL 场景后缀（on_call_ended 三出口 + scene_stale_step/was_reflex）· DialFlight 拨号在飞离场 | 应用骨架 / 页面与组件 / 数据与产物 | 11-前端应用 |
| [ai-orz-infra.html](./ai-orz-infra.html) | 组件级 | 配置 → 连接池与迁移 → 路径与 JSONL（pkg/jsonl：writer + sidecar）→ 向量重建三档 → 后台任务 → 打包发布 | 启动与配置 / 运行期资源 / 构建与发布 | 12-基础设施与部署 |
| [ai-orz-data-model.html](./ai-orz-data-model.html) | ER 图（表级） | 三族九表：身份 / 工作 / 知识图谱，字段取自现网 SQLite schema（`projects` 含 `kind` 项目类型列：`normal` / `reflex`；`agents` 增 cerebellum_provider_id / ear_provider_id / mouth_provider_id 三列：器官 provider 绑定，NULL 跟随全局默认）| 身份与组织 / 任务与消息 / 知识图谱三件套 | 13-数据模型 |
| [ai-orz-testing.html](./ai-orz-testing.html) | 组件级 | fmt / clippy / test / docs_lint / inline-test-lint 五道门禁 + 护栏用例 | 门禁组合 / 测试分层 / 文档与索引 | 14-测试 |
| [ai-orz-voice-call.html](./ai-orz-voice-call.html) | 组件级 | 语音五官：耳朵听（ASR 字节嗅探）· 嘴巴说（TTS SSE 分块）· 2026-12-31 耳/口器官入驻 soma（VoiceProcessor 常驻 Lane::Voice · Utterance → Lane::Think · VoiceOutputEffector 吃 ThinkDelta → 句读 → 复用 tts_stream 流式 TTS · barge-in 取消 Think 通道）· 通话=专注项目下的新任务（一次点击整链 / 上行只发二进制 / 声音开关走 GainNode）· 资源生命周期托管（WS + 周期器 + SSE 统一走 hooks 基建）· **语音面板只对 `call:` 场景可见**（专注 `reflex:` 保留文字输入区），场景快捷按钮态按运行时 mode 校正 · **器官即工具**：耳朵 `listen_audio`（转写回写附件 description，来源 asr）· 嘴巴 `speak_text`（落 mp3 附件，朗读文本写 description，来源 tts）· 器官绑定 ear·mouth provider + 标准音色档位 `VoiceStyle`（协议层 `resolve_tts_voice` 翻译）· 语音消息一等类型 `Audio`（60 秒 / 仅一个音频附件）· 转写划区（`description` = 人工说明 + `[语音转写]` 段）+ `listen_audio` 缓存复用（`force=true` 才重听）+ 资源行注入转写全文（正文已含则只指路） · **2027-01-02 视觉帧通道（ORZV）**：一条 WS binary 两个魔数分道（前 4B == ORZV → 视觉帧，否则原样走耳 send_audio）· 前端 640×360 q0.5 3s 节拍抽帧 → [ORZV][kind] → 复用 send_binary 出口 · 后端帧槽 latest-wins + Think 直注 ImagePart（不落盘不建 attachment）· 下行 0x01 云端画面预留不实现 · **拨号在飞离场 `DialFlight`（2026-12-24）**：Dialing 期 abandon → Pending → `land_ok()==true` 落地侧补 `/call/end`；land_err 回 Idle；**通话结束三出口 → `on_call_ended` → 页面壳 replace 回 `agent:<aid>`（清 URL `call:` 后缀）** | 通话主链路 / 音频数据面 / 资源生命周期 / 视觉帧通道（2027-01-02 重渲染：19 组件 / 22 连线 / 4 视图 / 10 卡片，evidence revision cae61429；补「视觉帧通道」卡与④视图） | 11-前端应用 |

## 三、阅读顺序

1. **总图**先建立全局认知（3 分钟）。
2. **运行时六张**：思维轨迹（怎么想）→ 工具与技能（怎么动手）→ 工具调用上下文（身份怎么进 env）→ 异步基建（怎么解耦）→ 记忆（怎么记住）→ 搜索（怎么找得到）。
3. **业务与通道四张**：组织与权限（谁能做什么）→ 任务与项目（活怎么流转）→ 对话与消息（话怎么传）→ 外部 Agent A2A（怎么接外面）。
4. **数据与运行面三张**：本体（图谱的 TBox，写记忆前看）→ 数据模型 ER 图（表与字段）→ 统计与监控（数字从哪来）。
5. **工程面三张**：前端应用（界面怎么搭）→ 基础设施与部署（怎么跑起来、发出去）→ 测试与门禁（怎么保证不坏）。

## 四、选型理由与缺口

**为什么是这 17 张**：优先选「跨层链路长 + 有状态机/多协议 + 看图能明显省读文档」的模块。15 个能力域现已**全部有图**（00-总览与架构 对应总图 + 本体专题图）。

**已补齐的 8 张（2026-11-01 第二批）**：

- 04 对话与消息：渠道入站归一化、路由策略、builder/delivery 分工、SSE 只做增量帧；
- 07 外部 Agent(A2A)：Agent Card + JSON-RPC 四方法、协议映射与回调、30s 轮询兜底、联邦签名；
- 08 搜索：三路召回（FTS5 / 向量 / 图谱）+ 属性精确过滤独立通道 + 读宽写窄；
- 09 统计与监控：事件消费而非业务埋点、四类指标与看板；
- 11 前端应用：Dioxus WASM 骨架、页面与 HUD 组件、API 客户端、build.rs 产物；
- 12 基础设施与部署：启动顺序、路径与 JSONL 约定、单二进制 + dist 打包；
- 13 数据模型：**全套唯一一张 ER 图**，三族九表 + 字段来自现网 SQLite schema（`PRAGMA table_info` 直读，非手写推断）；
- 14 测试：五道门禁 + 测试分层 + 文档机检。

**仍然不做的**：仪表盘 / 实时监控面板（前端已有 HUD 组件，不属于架构图）；单文件静态图（用 Mermaid 更划算）。

**2026-11-09 新增一张（第 17 张）：工具调用上下文（身份）数据流转**

起因：身份注入改造落地后，原 `ai-orz-tools.html` 只画到「凭据需求从 registry 取 → `ToolExecutionRequest{resolved}` 进 domain → DAL」，**没有画「上下文（身份）怎么变成子进程 env」这一段**。新图只补这一段，不重造工具总图；两张图的分工是「调用编排全景」与「上下文数据流单链」。

**这张图不画的（避免误读为已实现）**：

- `pkg` 通用 TTL cache 模块、`DAO` 挂缓存与失效、访问选项 `CacheMode`（Bypass 默认 / Use）——**方向已定、未落码**，图内以卡片显式标注；
- 前端「Git 提交身份」预设一键 4 条与「恢复初始设置」按钮——同属未落码，不在图内；
- 工具输出的三分投影（运行时输出 / 最终结果 / 产物）只在卡片里给口径，不画成链路节点（它属于编排侧，见总图与 06 模块文档）。

**已知局限**：ER 图只覆盖三族九表（核心主链路），`ontology_*` 词表族与日志/统计明细表未画；如需全库 ER 图，建议先固定一份 schema 快照再生成。

**2026-11-13 增量同步（12 张图重渲染，revision 统一刷到 `ef25e17372b66079d7465a6f4e2889924dd14d39`）**

本基线为 **PR #7 分支 `feat/cerebellum-relative-strength-and-chain-thresholds` 的 HEAD，尚未进 main**；PR #7 合并后 `main^{tree}` 应与该 commit 的 tree 等值。docs 同步落在独立分支 `docs/diagrams-sync-20261113`，不进 PR #7（评审面保持干净）。

旧基线 `684ae17b` 那一版（commit `1fd3fcf1`）非废稿：12 张的判定与口径沿用，本次按新基线 `git rebase --onto` 改基后**重测声明值**并补第 8 条。

口径与行数全部当场实测（不是沿用 11-05 快照）：

- **architecture**：小脑行由「800ms / 0.85」改为「entry_gate + entry_pool 两个决策点，缺省超时 3000ms、两阈值各 0.9」；cortex 行 2,500 → 3,797 行；子图索引补第 4 张（tool-context）。
- **think-path**：新增三张卡（第 3 张为 PR #7 基线新增）：「小脑决策契约与场景矩阵」（四形态 / 单点 decide / 串行 batch 共享 timeout / chain_reply 六值含 close_default / 分档门槛 0.0·0.8·0.9 / degraded 与 decision 两列独立 / 熔断只判可用性）与「小脑输入预算：按占比分账 + Score 量纲」（骨架 12.5% / 待发 15% / 正文 72.5% + 片段 4% 块内派生、总和 ≤100% 唯一硬顶、`score_to_unit` 按等级数归一）；行数刷新 cerebellum 563、cortex 3,797、think_loop **866**、think_round **2,298**、think_trace **759**、think_trace_query **321**、inbox 368。
- **think-path · 第 8 条（PR #7 基线新增）**：卡片「思考强度：判相对偏移，先验与兜底分离」。口径以实落为准 = `strength_fallback`（不是早期书面稿的 `strength_anchor`）：`base` = Agent 覆盖 → Provider 基准 → DEFAULT(50)，既是配置权威也是判断与折算锚点；`fallback = base.offset(场景固定 + 意图动态)`，**仅降级（无结论/失败/超时/答案不可用）时下发**；`result = base.offset_with_headroom(delta, MAX_DELTA)`，`delta ∈ [-50,+50]` 按剩余空间折算、恒在 0–100。**偏移完全不进折算公式**，判断有结论时以 delta 为准、`fallback` 不参与也不二次叠加 —— 这就是「**同一偏移不得算两遍**」这条根因（旧链路把偏移在判断前硬并入锚点，基准顶格时 headroom=0，判「更深」兑现不了，8 次实测全落 98–100）。
- **memory**：新增卡片「短期记忆索引分层（预算驱动）」；`search` 副标补「属性精确 + ids 直取」；沉淀卡由「加 published」改为「置 `is_published`（与 `user_tags` 拆列双写）」。
- **ontology**：行数刷新 domain 1,478 / DAL 1,366 / 契约 962 / handler 26；**看板口径按现网接口重取**（域内 1,624 / 域外 18 / 0.9890，未触发 0.95 告警；有效性 94 组中 49 组标黄（`insufficient_sample` 并列标注、不抑制）；关系覆盖 1,230/23/1 = 0.9817，节点漂移 0），旧值 1,103/124/0.8989 与 91 组已在卡内显式标注作废。
- **search**：新增卡片「检索状态与受控出口」（`include_retired` / `retired_excluded_count` / `MemoryResult.status` / `include_history` / `ids` 直取 400 语义）。
- **frontend**：新增卡片「产物预览与 HTML 渲染出口」（HtmlPreview 唯一出口、sandbox 永不带 `allow-same-origin`、4 MiB 上限、小脑轨迹表）；页面/组件数刷新为 62 / 63。
- **data-model**：`long_term_knowledge_node` 补 `user_tags` 列（= 现网 PRAGMA 12 列），sources 增补 `migrations/20261105000001_split_node_tags.sql`。
- **messaging**：`route` 副标补「回复仲裁」，新增卡片「回复仲裁与协作压力」（Final 唯一权威 / 疲劳度回血 / 硬墙改知会收口 / 提示词写实际值）。
- **org-federation**：身份凭证由「5 类型」改为「7 凭据 + 2 身份注入（`UserInfo` / `AgentInfo` 不落库、不可绑定）」。
- **stats**：新增卡片「耗时统计口径（2026-11-10 新增）」（`avg_duration_ms` 只对带样本记录求均值、`duration_sample_count` 加权复算、`None ≠ Some(0.0)`；小脑决策观测走 trace 的另一条面）。
- **tools / infra**：tools 凭据行改为「工具级契约 · 注入四落点」并新增「凭据契约与身份注入」卡；infra `lance` 行补「三档重建 Auto/Missing/Force」并新增「向量重建三档与中间产物 GC」卡。

未做人眼视觉复核，仅通过 archify 四道门禁（validate / deliver / check / browser-check 全 pass、diagnostics 0）。

**2026-11-13 增量同步（第二轮：3 张重渲染，revision 刷到 `8b85679f077fde47650f2e5a81d48ea04b5a0114`）**

本基线为 **PR #8 分支 `feat/aman-local-changes-20261113` 的第 5 笔提交（`8b85679f`）**，尚未进 main；PR #8 合并后该 commit 将成为 `main` 上合并提交的祖先（其改动随 squash / merge 落进 main 的对应提交）。docs 改动单独一笔，推同一分支，不进新 PR。

判定方法：从每张图 HTML 的 `archify-source-evidence-data` 取 `nodes{}` 里的 `path` 清单，与本批 diff 文件集（`8b85679f` 的 67 个路径）求交得 touched 数；`touched=0` 且无新机制判「不需更」。

- **touched>0 且需更（3 张）**：messaging（2：`src/producer/message_channel.rs`、`src/service/dao/message/mod.rs`）、think-path（2：`dao/cerebellum/client.rs`、`dao/cortex/native/http.rs`）、architecture（2：`src/producer/mod.rs`、`dao/cortex/native/http.rs`）。
- **touched=1 但不需更（1 张）**：aop —— 唯一命中 `message_channel.rs` 的是 AOP 的 `MessageChannelProducer 5s` tick 组件；本批改的是该 producer 内部的入站过滤业务，属 messaging 图承载域，AOP 的抽象层（框架零业务 / 六 Trait / Registry / tick 生产者清单与兜底节奏）未变。
- **touched=0（其余 13 张）**：a2a / data-model / frontend / infra / memory / ontology / org-federation / search / stats / task-project / testing / tool-context / tools —— sources 与本批 diff 交集为空。

本次改动摘要：

- **messaging**：新增组件「入站过滤层（渠道无关）」（`src/producer/inbound_filter.rs`），连接改为 `route → inbound_filter → domain`（原 `route → domain` 删除），连线上 +1；`producer` 副标补「归一后进过滤层」、`dao` 副标补「MessageQuery 支持 chat_id」；新增卡片「入站过滤：渠道无关的单点门」（私聊恒放行 / `group_trigger_gate` 四策略含空前缀降级 mention / `relevance_decision` 区分 Unavailable（静默）与 Failed（疑惑） / `AdaptedMessage` 三信号 / `relevance_gate` 只声明口径、`judge_noul` 下沉并返回 Probability / Unavailable / Failed / `MessageQuery` 的 chat_id 下推 SQL）；`meta.subtitle` 同步插入「入站过滤（规则门 + 小脑相关性门）」。组件 17→18、连线 17→18、卡片 6→7。
- **think-path**：`cerebellum` 行数 563 → **519**、`cortex` 3,797 → **3,795**（当场实测）；`cerebellum_router` 副标补「judge_noul 轻量判定」；「小脑输入预算」卡新增第 6 条：入站子分配 36% / 14.4% / 14.4% / 7.2% = 72% ≤ 正文池 72.5%，编译期断言 `assert!(INBOUND_TOTAL_BP <= BODY_BP)` 钉死。组件 / 连线 / 卡片 / 视图数不变（16 / 16 / 10 / 4）。
- **architecture**：「认知架构：大脑不止一层」卡 `dao/cortex` 3,797 → **3,795**，并新增一条「Provider 端点不猜：`base_url` 全量必填（删内置厂商域名表与 `DEFAULT_SYSTEM_ONE_BASE_URL` 兜底，空即 `ConfigInvalid`；FastEmbed 是唯一免填例外）」。组件 / 连线 / 卡片 / 视图数不变（17 / 18 / 6 / 3）。

声明值当场实测（2026-11-13，与上一轮 r13 对照）：`dao/cerebellum` **519**（未变）、`dao/cortex` **3,795**（r13 的 3,797 → 本批减少 2 行，已同步修数）、`think_loop.rs` **866**（未变）、`think_trace.rs` **759**（未变）、`think_trace_query.rs` **321**（未变）、`inbox.rs` **368**（未变）、`think_round/` **2,298**（未变）、`pkg/think_path/` **2,499**（未变）、`cerebellum_router.rs` **519**（未变）、`cerebellum_context.rs` **601**（r13 的 606 → 本批删 `context_soft_target` / `context_hard_ceiling` 后为 601）、前端 pages **62** / components **63**（均未变）、覆盖率门槛 PR **38%** / main **45%**（未变）；新增源文件 `inbound_filter.rs` **185** / `inbound_filter_tests.rs` **154** / `relevance_gate.rs` **33**。预算常量实测：`FRAME_BP=1_250`、`PENDING_REPLY_BP=1_500`、`BODY_BP=7_250`、`SNIPPET_BP=400`、`INBOUND_HISTORY_BP=3_600`、`INBOUND_SEARCHED_MEMORY_BP=1_440`、`INBOUND_RECENT_MEMORY_BP=1_440`、`INBOUND_CURRENT_BP=720`、`INBOUND_TOTAL_BP=7_200`，编译期断言在 `cerebellum_context.rs` L111。

未做人眼视觉复核，仅通过 archify 四道门禁（validate / check / finalize --browser-check 全 pass、diagnostics 0）。

**2026-11-15 增量同步（四张重渲染，revision 刷到 `25cced8ff330f005a39ecb37a178e08732839a85`）**

本基线为 **PR #9 分支 `feat/aman-local-changes-20261114` 的第 4 笔提交（`25cced8f`）**，尚未进 main；PR #9 合并后该 commit 将成为 `main` 上合并提交的祖先。图纸改动单独一笔，推同一分支，不进新 PR。

判定方法：从每张图 HTML 的 `archify-source-evidence-data` 取 `nodes{}` 里的 `path` 清单，与 PR #9 全量文件集（`git diff --name-only origin/main...HEAD` 的 **125** 条路径）求交得 touched 数；`touched=0` 且无新机制判「不需更」。**求交基数必须是 PR 全量 125 路径**——用「本批四笔 103 路径」会漏掉前两笔的重叠路径，实测因此把 messaging 从 7 误算成 5、aop 从 2 误算成 1。

- **touched>0 且需更（4 张）**：task-project（**11**：`frontend/src/pages/workspace.rs`、`src/consumer/scheduler.rs`、`src/consumer/task_event_consumer.rs`、`src/consumer/wake_gate_policy.rs`、`src/models/events/task_status.rs`、`src/models/project.rs`、`src/router.rs`、`src/service/domain/project/{mod,service,task,task_graph}.rs`）、messaging（**7**：`frontend/src/pages/message/chat.rs`、`src/consumer/message_route_policy.rs`、`src/producer/inbound_filter.rs`、`src/producer/message_channel.rs`、`src/service/domain/message/{builder,delivery,mod}.rs`）、aop（**2**：`src/consumer/mod.rs`、`src/producer/message_channel.rs`）、architecture（**2**：`src/consumer/mod.rs`、`src/router.rs`）。
- **touched>0 但机制未变、判不刷新（7 张）**：a2a（2）、frontend（2）、org-federation（2）、stats（1）、think-path（1）、tool-context（1）、tools（1）——命中项分别是「调用签名补 `None` 参数」「页面计数未变」「链上下文不随 carrier 传播」这类机械适配，把偶然引用画进图等于把噪声当机制。
- **touched=0（6 张）**：data-model（只画存储形态，本批迁移只加列不改表形）、infra（进程/端口/容器，零涉）、memory（分层记忆与 JSONL 写入，零涉）、ontology（TBox 零变更）、search（FTS5 + 向量召回未动）、testing（门禁判据未改）。

本次改动摘要：

- **task-project**：`meta.subtitle` 由「TaskStatus 四态」改为**六态（含 PendingReview=5）+ 验收闭环**；组件 14→**22**、连线 17→**28**、卡片 4→**8**。新增 `reviewguard`（`review_guard fail-closed`）、`confirm`（`PUT /tasks/{id}/confirm`）、`reject`（`PUT /tasks/{id}/reject`）、`transfer`（`PUT /projects/{id}/owner`）、`scope`（`effective_root_user_id`）五个组件，以及三个 Sync 消费者 `TaskDispatchConsumer` / `TaskPendingReviewConsumer` / `TaskCompletionConsumer`。四张新卡：六态硬顺序（判别值只追加不插入）、验收闭环（提交 ≠ 完成：`submit_for_review` 不写 `progress=100` 与 `end_at`，100% 只在 `confirm_task` 生效）、验收身份守卫 fail-closed（允许集 = 发起者 ∪ 项目 Owner，空集即拒）、三个 Sync 消费者把「动作」与「通知」切开。
- **messaging**：新增 `identity` 组件（消息三身份：派发者 / 接收者 / 归属用户）与三条边；`db` 组件副标补 `root_user_id` 并加挂迁移 `20261115000002` 作为 source；`route` 副标改「三身份路由 · DeliverToRootUser」。两张新卡：消息三身份（`messages.root_user_id` 与 `from_id` / `to_id` 正交，旧「用户身份中继」已删）、第 6 态带来两条新消息类型（`TaskCompleted(14)` / `TaskPendingReview(15)`，`TaskDispatchNotification(10)` 已无生产发送点仅兜存量）。组件 18→**19**、连线 18→**21**、卡片 7→**9**。
- **aop**：`meta.subtitle` 由「7 类业务消费者」改为**12 类业务消费者（18 处注册 / 8 Sync + 10 Async）**；`consumer` 与 `channel` 副标同步。新增卡片「Sync 与 Async 的现行分布（实测）」：18 处 `register_consumer` 覆盖 12 个消费者文件，Sync 8 / Async 10，本轮新增的 dispatch / review / completion 三名全为 Sync。**组件与连线数不变（14 / 14）**——理由：任务三消费者属 `src/consumer/mod.rs` 的注册细节，AOP 图的抽象层是「框架零业务 + 六 Trait + Registry」，把具体业务消费者展开会把框架图变成业务图；口径数字与 Sync 清单进卡片即可承载。卡片 4→**5**。
- **architecture**：**只刷 revision 与卡片口径，不动组件与连线（17 / 18 / 6 全不变）**。既有「严格单向分层（红线）」卡补一条「验收闭环同层分工：Handler 层 `review_guard` 拦身份，Domain 状态机管流转」；「认知架构：大脑不止一层」卡补一条「任务链路补验收：六态含 `PendingReview=5`，`mark_done` = 提交验收，只有 `confirm_task` 进 Completed」。

声明值当场实测（2026-11-15，对照 r14）：`dao/cortex` **3,795** 行 / 9 文件（未变）、`dao/cerebellum` **519** 行（未变）、前端 pages **62** / components **63**（均未变）、覆盖率门槛 PR **38%** / main **45%**（`.github/workflows/rust.yml` L217，未变）、workspace members **5**（未变）、`src/handlers` **8** 项 / `src/service/domain` **7** 域（未变）、`register_consumer` **18 处**（本轮新增 3，此前 15）、`src/consumer/*.rs` **25** 个文件、其中 12 个含 `ConsumeMode` 声明（Sync 8 / Async 10）。新增源文件行数：`review_guard.rs` 104 / `confirm_task.rs` 83 / `reject_task.rs` 61 / `projects/transfer_owner.rs` 141 / `projects/scope.rs` 96 / `task_dispatched.rs` 82；迁移 `20261114000001` 11 行 / `20261115000001` 4 行 / `20261115000002` 27 行。

**已知差异（只记录，不改文档、不顺手修）**：`docs/modules/05-任务与项目/A-设计/task_acceptance_and_dual_channel_design.md`（AMan 自写，本轮同批入库）已在第 2 节六态、第 5 节 DoD、第 8 节负责人交接口径上覆盖本批设计；本批未发现文档与代码冲突（六态、`confirm_task` 唯一入口、`review_guard` fail-closed 三处口径与代码一致）。差集判定留待 AMan 定。

未做人眼视觉复核，仅通过 archify 四道门禁（validate / deliver / check / browser-check 全 pass、diagnostics 0）。

**2026-11-17 增量同步（四张重渲染，revision 刷到 `1664ec22c728fa8ba003938b92ed7ad7ff475906`）**

本基线 = **PR #11 分支 `feat/jsonl-sidecar-index-20261117` 的 tip 提交 `1664ec22`**（已推送 origin，非本地孤儿锚点），尚未进 main；PR #11 合并后该提交将成为 `main` 上合并提交的祖先。这一轮同时把上一批 PR #10（squash `3ee1bb31`，ID 生成收敛到 `common::id` / 记忆读取改优先级排序 / 工具准入判据更正）的影响一并评估——它当时没做架构图评估。

判定方法：从每张图 HTML 的 `archify-source-evidence-data` 取 **`nodes{}`**（不是 `sources[]`，后者会解析出全 0 的假象）里的 `path` 清单，与「本批全量 diff」＝`git diff --name-only origin/main...HEAD`（PR #11，28 路径）∪ `git diff --name-only 7e5c77b0..3ee1bb31`（PR #10，87 路径）＝**113 路径**求交。

逐图 touched（17 张，touched>0 共 12 张 / touched=0 共 5 张）：

- **真需刷（3 张）**：memory（**4**：`src/handlers/hr/agent/mod.rs`、`src/models/agent.rs`、`src/service/dao/memory/sqlite/knowledge.rs`、`src/service/dao/memory/sqlite/short_term.rs`）、think-path（**4**：`src/handlers/hr/agent/mod.rs`、`src/service/domain/runtime/think_trace.rs`、`src/service/domain/runtime/think_trace_tests.rs`、`src/service/domain/runtime/tool_execution.rs`）、architecture（**2**：`src/service/domain/runtime/think_trace.rs`、`src/router.rs`）。
- **另加 1 张非 touched 命中也要刷：infra**（batch touched **0**）——它的 `jsonl` 组件 source 指向 `src/pkg/daily_jsonl.rs`，而该文件本批被重命名为 `src/pkg/jsonl/writer.rs`（rename-aware 记 R059），组件 label 恰好就叫 `DailyJsonlWriter`。**「图里点名的那个东西现在不存在了」属于最硬的需更信号，与 touched 计数无关**。
- **touched>0 但判不刷（9 张）**：task-project（5）、tools（4）、org-federation（2）、a2a（1）、frontend（1）、messaging（1）、ontology（1）、tool-context（1）、search（3）。命中项集中在三类机械适配：①`uuid::Uuid::now_v7()` → `common::new_id!(X)` / `TimeId::generate()`（**同一实体同一前缀，ID 形态变了但图的组件与链路一条没变**；把 ID 生成点逐处画进图等于把实现细节当机制）；②`src/router.rs` 只改了 `update_agent_model_provider` 路由上方一行**注释**（准入判据措辞，路由与图层未动）；③`src/handlers/hr/agent/mod.rs` 只改了 `kr_{}` 的 ID 生成方式。
- **search 单独的判据**：3 处命中分别是 ID 生成、`dao/memory/mod.rs` 的 `ORDER BY … , rowid` 兜底、`dao/memory/sqlite/knowledge.rs` 的 writer 路径改名，都不改「三路召回 + 属性精确 + 受控出口」这一层；`rowid` 兜底由 memory 图的卡片承载（短期记忆同秒并列按 rowid），搜索图只是消费同一个 DAO。
- **touched=0（5 张）**：aop（`pkg/aop` 一行未动，框架层与消费者清单未变）、data-model（本批零迁移、零 `.sqlx` 变更，表形未变）、stats（`task_event_consumer` 未入本批全量 diff）、testing（门禁判据与 `Makefile` / `check.sh` 未改）、infra（路径命中 0，但按上面「源被删」规则仍刷）。

本次改动摘要：

- **think-path**：`trace` 组件副标 759 行 → **677 行**（当场实测，净缩 82 行：查询与索引逻辑外移到旁车索引）；连线 `trace → jsonl` 标签 `DailyJsonlWriter` → **`pkg/jsonl writer`**；连线 `jsonl → query` 标签 `按天分片读回` → **`索引过滤 + seek 命中行`**；新增第 11 张卡「轨迹查询走旁车索引（不再全量扫描）」6 条；`trace` 视图 note 补索引口径。组件 / 连线 / 视图数不变（16 / 16 / 4），卡片 10→**11**。
- **architecture**：`traces` 组件的 source `src/pkg/daily_jsonl.rs`（**该文件已不存在**）→ `src/pkg/jsonl/writer.rs`（+ 保留 `src/service/domain/runtime/think_trace.rs`）；副标补「两个 JSONL 产物名」。组件 / 连线 / 卡片 / 视图数全不变（17 / 18 / 6 / 3）。
- **infra**：`jsonl` 组件 label `DailyJsonlWriter` → **`pkg/jsonl · writer + sidecar`**，sources 由已删除的 `src/pkg/daily_jsonl.rs` 换成 `src/pkg/jsonl/writer.rs` + `src/pkg/jsonl/sidecar.rs`；「落盘都走同一套约定」卡第 2 条改写并 **+1 条**（索引只是加速层，删 `.jsonl.idx` 会按需重建，原文与物理行号零改动）。组件 / 连线不变（16 / 14），卡片 5 张、items 3→4。
- **memory**：「两条 JSONL 是两棵树」卡把 `共用 DailyJsonlWriter` 改为 `共用 pkg/jsonl（writer 按天 append + sidecar 旁车索引）`；「溯源链」卡 +1 条（加旁车索引后物理行号口径不变，`read_line` 仍按第 N 行回读）；「四层对齐人类认知」卡 +1 条（Short-term 同秒并列按 `rowid` 插入顺序兜底，历史哈希 ID 与 UUIDv7 都成立）。组件 / 连线不变（13 / 16），卡片 5 张、items 3→4 / 4→5。

声明值当场实测（2026-11-17 19:4x，HEAD `1664ec22`）：`src/service/domain/runtime/think_trace.rs` **677**（main 基线 759 → 本批 −82）；`src/pkg/tool_tracing/logger.rs` **185**（main 240）；`src/service/dao/memory/sqlite/trace.rs` **247**（main 359）；`src/pkg/jsonl/` **4 文件 / 891 行**（`writer.rs` 273 / `sidecar.rs` 355 / `mod.rs` 15 / `writer_test.rs` 248）；三个适配层 `think_trace_sidecar.rs` **191** / `tool_tracing/sidecar_index.rs` **161** / `dao/memory/sqlite/trace_sidecar.rs` **197**；`dao/cortex` **3,795 行**（未变）、`dao/cerebellum` **519 行**（未变）、`think_loop.rs` **866**（未变）、`think_round/` **2,298**（未变）、`pkg/think_path/` **2,499**（未变）、`think_trace_query.rs` **321**（未变）、`inbox.rs` **368**（未变）、前端 pages **62** / components **63**（均未变）、覆盖率门槛 PR **38%** / main **45%**（`.github/workflows/rust.yml` 的 `FAIL_UNDER`，未变）。`src/pkg/daily_jsonl.rs` 已重命名为 `src/pkg/jsonl/writer.rs`（rename-aware 记一条 R059），旧路径不再存在。

**只改卡片与源锚点、不改组件与连线**是本轮的总体取舍：这批改动改的是「同一组件内部的 IO 方式」与「ID 生成实现」，不是「有哪些组件、谁调谁」。把 `sidecar` 做成新组件会撞 `layout/component-overlap`，且会让图回答「JSONL 怎么写」这种索引层细节——按「门禁红就降粒度，不放宽门禁」处理。

未做人眼视觉复核，仅通过 archify 四道门禁（validate / deliver / check / browser-check 全 pass、diagnostics 0）。

## 增量同步记录

### 2026-11-19 增量同步（4 张重渲染，revision → `715ee557`）

**判定口径**：`archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **PR 全量 diff 路径**（`git diff --name-only origin/main...HEAD`，158 条）求交得 per-图 touched 数。旧判定非恒真，本表当场重算。

| 图 | touched | 判定 |
|---|---|---|
| think-path | **12** | **真需刷**（命中覆盖唤醒 / think_loop / think_round / trace / query / tool_execution 等本图主干组件）|
| messaging | **5** | **真需刷**（`resource_resolver` 不在 sources 里但 `delivery.rs` + `chat.rs` 命中；本批新增出站媒体分类属本图承载域）|
| architecture | **5** | **真需刷**（`traces` 组件 source 指向的 `src/pkg/think_trace.rs` **已不存在**，文件已迁到 `src/service/domain/runtime/`；「图里点名的东西现在没了」是最硬的需更信号）|
| stats | **4** | **真需刷**（`aop_stats_collector.rs` 与 `system/aop_stats.rs` 两个 source 文件**都已不存在**）|
| aop | 3 | 不刷（命中只有 `consumer/mod.rs` 删一行 mod 声明、`lib.rs` 换一行调用、`aop_stats_hook.rs` 内部字段；AOP 抽象层「六 Trait + Registry」一条没变，属机械适配）|
| tools | 4 | 不刷（命中是 `internal_intent` 附注与 readiness 缓存位置迁移，工具注册面与三层调用链未变）|
| task-project | 5 | 不刷（`transfer_owner` 只是把「目标 Agent 是否存在」从 domain 挪到 handler 校验，项目/任务状态机与 DAG 未变）|
| frontend | 3 | 不刷（命中 `chat.rs` 的产物 chip 预览与 `lib.rs`/`router.rs` 的路由注册，页面结构与组件树未变）|
| tool-context | 2 | 不刷（`tool_registry/mod.rs` 只多一行 `pub mod readiness_cache`、`tool_execution.rs` 改的是工具就绪缓存来源；身份注入四层链路一条没变）|
| infra | 1 | 不刷（只有 `lib.rs` 的 AOP 注入写法变化，配置/路径/存储初始化未变）|
| memory | 2 | 不刷（`models/prompt_builder.rs` 只把 `IntentAnalysis` 的 use 路径改到 models、`think_loop.rs` 是轨迹守卫；四层记忆与两条 JSONL 结构未变）|
| org-federation | 1 | 不刷（只有 `router.rs` 一行路由注册）|
| testing | 1 | 不刷（只有 `builtin_tests.rs` 加了 `internal_intent` 保留前缀护栏）|
| a2a / data-model / ontology / search | 0 | 不需更（sources 与本批 158 条 diff 路径交集为空）|

**四张改动摘要**：

- **think-path**：`trace` 组件 sources 从已不存在的 `src/pkg/think_trace.rs` 换成 `src/service/domain/runtime/think_trace.rs`，副标 `677 行` → **`926 行 · 两段式落盘 + 旁车索引 + 收尾守卫`**；`think_loop` 副标 `866 行` → **`889 行 · 三层预算 + 跨周期收集`**；`think_round` 副标 `2,298 行` → **`2,357 行`**；新增第 12 张卡「收尾守卫与跨周期收集（2026-11-19 新增）」5 条。组件 / 连线 / 视图数不变（16 / 16 / 4），卡片 11 → **12**。
- **messaging**：`attach` 组件 sources 的 `markdown_protocol/mod.rs` 换成 `src/models/outbound_media.rs`（出站媒体分类的落点），label 改「附件与媒体链路」、副标补「出站分类」；`delivery` 副标补「超限跳过 + 正文提示」；`meta.subtitle` 插入「出站媒体分类（MIME 单点判定 / 超限跳过）」；新增第 10 张卡「出站附件：MIME 单点判定 + 超限跳过（2026-11-19 新增）」5 条。组件 / 连线 / 视图数不变（19 / 21 / 4），卡片 9 → **10**。
- **stats**：`aopc` sources 从已不存在的 `src/consumer/aop_stats_collector.rs` 换成 `src/pkg/stats/runtime/aop.rs`；`dom` 组件改名为「AOP 统计聚合」，sources 从已不存在的 `src/service/domain/system/aop_stats.rs` 换成 `src/pkg/stats/runtime/mod.rs`，副标「全局单例」；`api` 副标补「直读单例」；`meta.subtitle` 插入「采集器落 pkg/stats/runtime（handler 直读全局单例）」；新增第 5 张卡「采集器归属（2026-11-19 下沉）」3 条。组件 / 连线 / 视图数不变（14 / 15 / 4），卡片 4 → **5**。
- **architecture**：`traces` 组件 sources 的 `src/pkg/think_trace.rs` 换成 `src/service/domain/runtime/think_trace.rs`；「严格单向分层（红线）」卡补第 5 条（2026-11-19 再归零四处反向依赖）。组件 / 连线 / 卡片 / 视图数全不变（17 / 18 / 6 / 3）。

**声明值当场实测（2026-11-19 18:0x，HEAD `715ee557`）**：

| 声明项 | 实测 | 对照 |
|---|---|---|
| `src/service/domain/runtime/think_trace.rs` | **926** | 上一轮 677（本批 +249）|
| `src/service/domain/runtime/think_trace_tests.rs` | **1,017** | — |
| `src/service/domain/runtime/think_trace_sidecar.rs` | **191** | 未变 |
| `src/service/domain/runtime/think_loop.rs` | **889** | 上一轮 866（+23）|
| `src/service/domain/runtime/think_round/` | **2,357** | 上一轮 2,298（+59）|
| `src/pkg/think_path/` | **2,499** | 未变 |
| `src/service/domain/runtime/think_trace_query.rs` | **321** | 未变 |
| `src/service/domain/runtime/inbox.rs` | **368** | 未变 |
| `src/service/domain/runtime/collected.rs` | **215** | 本批新增 |
| `src/service/domain/runtime/tool_execution.rs` | **560** | — |
| `src/service/domain/message/resource_resolver.rs` | **439** | — |
| `src/service/domain/message/resource_refs.rs` | **141** | 本批新增 |
| `src/models/outbound_media.rs` | **187** | 本批新增 |
| `src/service/dao/lark/http.rs` | **1,276** | — |
| `src/service/dao/wechat/ilink.rs` | **2,211** | — |
| `common/src/llm_schema.rs` | **708** | — |
| `dao/cortex` / `dao/cerebellum` | **3,795** / **519** | 实测未变 |
| 覆盖率门槛（`.github/workflows/rust.yml` 的 `FAIL_UNDER`） | PR **38%** / main **45%** | 实测未变 |

**三个旧路径已确认不存在**（`test -e` 实测 GONE）：`src/pkg/think_trace.rs`、`src/consumer/aop_stats_collector.rs`、`src/service/domain/system/aop_stats.rs`。这是「图里点名的组件已不存在」类漂移，属最硬需更信号，与 touched 计数无关也要刷。

**取舍说明**：本批的核心变化是四处**层迁移**与三处**新增能力**，但没有出现新的架构层或新的组件类别 —— `RoundCollected` / `TraceFinishGuard` / `OutboundMediaKind` 都是既有组件内部的能力，故只改 sources + 副标 + 卡片，**不加新组件、不改连线拓扑**。把 `sidecar` / `collected` 做成独立组件会撞 `layout/component-overlap`，按「门禁红就降粒度，不放宽门禁」处理。

**门禁（串行单进程）**：四张均 `validate` exit 0 → `finalize --browser-check` exit 0（gates 四道全 pass、diagnostics 0）→ `check` exit 0。产物字节数：think-path **874,529 B** / stats **857,263 B** / messaging **878,876 B** / architecture **867,872 B**。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**未做人眼视觉复核**，仅通过 archify 四道门禁。

### 2026-11-20 增量同步（1 张重渲染：think-path，revision → `251c8462`）

**判定口径**：17 张图逐一取 `archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **PR #15 全量 diff 路径**（`git diff --name-status --no-renames origin/main...HEAD`，11 条，含 rename 两侧）求交。

**结果：17 张全部 touched = 0**。PR #15（feishu-md-tag-outbound）只动了 `common/src/markdown_render/`、`src/service/dao/lark/{http,mod,outbound_render}.rs`、`src/service/domain/message/resource_resolver.rs` 与 3 条 docs 索引文件——**没有任何一张图的 evidence 路径指向这些文件**，轨迹图 / 消息图 / 总图描述的结构与链路一条都没变。

**为什么仍然重渲染 think-path 这一张**：touched 计数只回答「路径有没有被改」，回答不了「图里写的那句话还对不对」。本图第 12 张卡（收尾守卫与跨周期收集）第 5 条写的是「工具调用附注 `_intent`」——而 PR #14（`188f0c0c`，已合入 main）已把该 wire 键改名为 `internal_intent`，`common/src/llm_schema.rs` 的 `CALL_INTENT_KEY` 只认新名。**这是内容层腐坏，不是路径层腐坏**：图引用路径全在、门禁全过、图照常渲染，但图上写的键名在现网已不存在。

**本张改动（只改这一处 + 血缘）**：

- `meta.repository.revision`：`715ee557…` → **`251c846200b64e66f0702f274078c3c6ab02683c`**（PR #15 head，父提交 `188f0c0c` = `origin/main`；合并后将成为该 PR 合并提交的祖先）。
- 第 12 张卡第 5 条：`_intent` → **`internal_intent`（2026-11-20 由 `_intent` 改名）**，并补一句改因——模型会把 `_` 前缀泛化成「业务字段也该加下划线」（`query` → `_query`），被 `additionalProperties: false` 拒绝。这条改因不是背景故事：它正是「为什么这个键名会变」的唯一解释，删掉它下次还会有人写回 `_intent`。
- **组件 / 连线 / 卡片 / 视图数全不变（16 / 16 / 12 / 4）**；组件副标里的行数声明当场复测，全部**未变**（`think_trace.rs` 926 / `think_loop.rs` 889 / `think_round/` 2,357 / `pkg/think_path/` 2,499 / `think_trace_query.rs` 321 / `inbox.rs` 368 / `dao/cerebellum` 519 / `dao/cortex` 3,795）——PR #15 没碰这些文件，与「未变」的预期一致。

**入口三处核对结果（本次只有 README 一处需要落记录）**：

- `docs/index.html`：think-path 的 desc 是「一轮思考 · 两阶段唤醒 · 轨迹链路（收尾守卫 + 跨周期收集）· 认知分层」——**不含键名**，无需改。
- `docs/ARCHITECTURE.md`：think-path 的图清单行讲的是「两阶段唤醒 → 快判断 → 输入注入 → 轮次 → 相位 → 两段式落盘 → 查询 → 前端」，**同样不含键名**，无需改。
- `docs/diagrams/README.md`：本节即本次唯一新增内容；「二、清单」里 think-path 那一行也不含键名，未动。

**门禁（串行单进程）**：`validate` exit 0（9 项 artifact 检查，composition showcase 0 error / 0 warning）→ `finalize --browser-check` exit 0（gates 四道全 pass、diagnostics 0、`browserCheck.ran=true`）→ `check` exit 0（diagnostics 0）。产物 **874,718 B**，sha256 前 16 位 `bb6585d34cf0479a`。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**未做人眼视觉复核**，仅通过 archify 四道门禁；`visualReviewRecommendation` 仍为 advisory（resolvedCrossovers 3 / routesOverSuggestedBends 5 / routesOverSuggestedStretch 2），与上一版一致——本次没有动任何坐标。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 1 张重排：think-path，revision 不变 `251c8462`）

**起因**：用户审图时指出「线有点交叉」「有的线离得很近却要打弯」，要求以「整体通畅、消除打结」为目标重排。本次**只动几何与一处标签长度，不动任何语义**：16 组件 / 16 连线 / 12 卡片 / 4 视图全数保留，sources 与 revision 全部未改。

**根因（量化，不是观感）**：旧版 4 行布局里 `y=300` 一行挤了 6 个组件、行内间隙仅 30px（产线口径每行 ≤4、间隙 ≥110px），`think_loop` 一个节点同时挂 5 条出边，多条边只能钻进同一条 30px 窄走廊再折返——archify 自动 advisory 报 **3 处交叉 + 5 条 3 弯道**（`resolvedCrossovers=3 / routesOverSuggestedBends=5 / routesOverSuggestedStretch=2`）。

**改法（分区重排，正是用户提的「拆上下两段、中间连通」）**：改为 **5 列 × 5 行蛇形主干**——上段①`cerebellum` / ②`trigger → awakening → cerebellum_router → cortex`；中段③`inbox → think_loop → think_round → think_path`；下段④`consumer → trace → tools → frontend`；尾段⑤`jsonl → query → handlers`。每条主干边都落在相邻格（同排向右、同列向下），回边与分支走空列/空行，因此不再有交叉。

**可达性代价与取舍（如实披露）**：
- 画布由 1320×812 变 **1480×852**；`composition/desktop-readability` 走 `recognized-declared-wide`（1440 视口下投影 6.28px ≥ 硬底 6px，`hardFloorMet=true`）。**仍未达 requestedTarget 7.5px**，与旧版同属「投影够读但不宽裕」，未靠缩小字号换交叉。
- 一处连线标签由 `索引过滤 + seek 命中行` 缩为 **`索引过滤 + seek`**：该边两端是相邻格、水平间隙 110px，标签需 132px 才不压线。语义未变（`jsonl → query` 仍是「先按索引过滤、再按字节偏移 seek」）。README「二、清单」里那句链路描述讲的是行为而非标签原文，未改。
- 其余标签、卡片文案、视图 note 一字未动。

**门禁（串行单进程，`--out-dir` 逐轮换新）**：`finalize architecture … --repo-root . --quality showcase --json` → **exit 0**，四道全 pass（validate / deliver / check / browser-check，`browserCheck.ran=true`），`diagnostics` 0。composition 指标：**`properCrossings=0` / `resolvedCrossovers=0` / `ambiguousCorridors=0` / `arrowheadCollisions=0` / `maxBends=2`（建议上限 2）/ `routesOverSuggestedBends=0` / `maxStretch=1`（上限 1.35）/ `routesOverSuggestedStretch=0` / `labelRouteClearanceIssues=0`（最小余量 21.1px）**。产物 **872,619 B**，sha256 前 16 位 `367987dceebfa082`。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**前后对比（同一把尺子，均为 archify 自动度量）**：`resolvedCrossovers` **3 → 0**；`routesOverSuggestedBends` **5 → 0**；`routesOverSuggestedStretch` **2 → 0**。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。是否真的「好看」需人眼确认——工具只能保证「不交叉、不过弯、标签不压线、字号过底」。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 第 2 张重排：tools，revision 由孤儿锚点 `ef25e173` 改为已推送 `b5eac4ee`）

**起因**：用户在同专项里继续指图——「工具与技能子系统 · 三层调用与授权」同样线条挤在窄走廊里互相跨绕。本次**只动几何**，语义零变更：16 组件 / 16 连线 / 5 卡片 / 3 视图全数保留，sources 全部未改。

**根因（量化）**：旧版 3 行布局，`y=80` 与 `y=240` 两行各挤 **5 个组件**、行内间隙仅 **30px**（产线口径每行 ≤4、间隙 ≥110px），`domain` / `dal` / `policy` 三个枢纽的多条出边只能挤进同一走廊折返。旧版 advisory：`resolvedCrossovers=14 / routesOverSuggestedBends=11 / maxBends=5 / minLabelRouteClearance=5px`。

**改法**：改为 **4 列 × 4 行网格**（列 x=[20,366,712,1058]、行 y=[90,264,438,612]，卡片 180×64、行内间隙 166px）：授权面 `policy → fusion → gate → authdomain` 独占首行；主调用链 `think → domain → credentials → registry` 占第二行；`event → dal → load → skills` 第三行；三协议执行 `builtin → httptool → mcp → mcpserver` 尾行。每条边都落在相邻格，回边走空走廊。

**一并修正的声明值（如实披露）**：`meta.repository.revision` 原为 `ef25e173…`——实测该 commit **既不在 origin/main 也不在任何远端分支**（`git branch -r --contains` 零命中），属孤儿锚点；本次改为当前分支已推送 HEAD `b5eac4ee07688998ec9eabf198a3e85ec560e9fd`。组件 `sources` 路径逐条 `os.path.exists` 全部存在（`MISSING_PATHS: []`）。

**门禁（串行单进程，`--out-dir` 每轮换新）**：`finalize architecture … --repo-root . --quality showcase --json` → **exit 0**，四道全 pass（validate / deliver / check / browser-check，`browserCheck.ran=true`），`diagnostics` 0。composition 指标：**`properCrossings=0` / `resolvedCrossovers=0` / `ambiguousCorridors=0` / `arrowheadCollisions=0` / `maxBends=2` / `routesOverSuggestedBends=0` / `maxStretch=1` / `routesOverSuggestedStretch=0` / `labelRouteClearanceIssues=0`（最小余量 13.2px）/ `desktopReadabilityIssues=0`（投影字号 7.5px）**。产物 **862,813 B**，sha256 前 16 位 `f13d94d813f529e3`；画布 `1299×744 → 1278×744`。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**前后对比（同一把尺子）**：`resolvedCrossovers` **14 → 0**；`routesOverSuggestedBends` **11 → 0**；`maxBends` **5 → 2**；`minLabelRouteClearance` **5px → 13.2px**。

**入口三处核对**：`docs/index.html` 与 `docs/ARCHITECTURE.md` 里 tools 的 desc 讲的是「三层调用 / 策略与授权 / 注册与装配」，**组件数 / 视图数 / 卡片数均未变**，故两处无需改动；「二、清单」那一行同样不含会漂移的数字，未动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。工具只能保证「不交叉、不过弯、标签不压线、字号过底」，是否真的好看需人眼确认。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 第 3 张重排：aop，revision 由 `25cced8f` 改为已推送 `b5eac4ee`）

**起因**：用户继续指图——「异步基建 · AOP 生产消费事件中心」同样线条交叉、近距离打弯。本次**只动几何**，语义零变更：14 组件 / 14 连线 / 5 卡片 / 3 视图全数保留，sources 全部未改（中文标签集合差集验证：`new_only=[]` / `old_only=[]` / `common=69`）。

**根因（与第 1、2 张不同，值得单独记一笔）**：旧版并**不是**「一行挤太多」——它的行内间隙合规（每行最多 4 个组件、间隙 110~120px）。真因是**摆位与连边不匹配**：`carrier` / `boot` 放在 y=400 最左，却要连到 y=80 的 `registry`（跨 3 行 + 横跨 2 格）；`cron` / `channel` 在 y=400 右侧、`a2a` 在 y=560 最左，却都要绕回 y=80 的 `publish`。这类「跨半张画布的长回边」只能在密集区域找缝隙穿过，于是出现折返与近距离打弯。旧版 advisory：`resolvedCrossovers=13 / routesOverSuggestedBends=7 / maxBends=4 / maxStretch=1.39 / minLabelRouteClearance=4.8px`。

**改法**：保持 4 列 × 4 行网格（列 x=[20,340,660,960]、行 y=[70,230,390,550]），把节点按**连边邻接关系**重排，使**每一条边最多只跨一个格距**（14 条边全部满足：8 条同格距正投影、6 条对角相邻）：
- 主链横排在 y=230 一行：`channel → publish → registry → queue`，`queue` 竖直下到 y=390 的 `scheduler`，再左回 `consumer`，下到 y=550 的 `domain`；
- 生产者在 `publish` 的正上 / 左上：`cron`（正上）、`a2a`（左上对角）、`channel`（正左）——三条 tick 边都只走一格；
- `events` / `boot` / `meta` / `carrier` / `stats` 各自贴住自己的目标：`events` 正上 `registry`、`boot` 对角邻 `registry`、`meta` 对角邻 `consumer`、`carrier` 横邻 `consumer` 且对角邻 `registry`、`stats` 正下 `consumer`。
- 唯一显式端口：`consumer → domain` 指定 `fromSide=bottom / toSide=top`（不加这一条时该边走 3 弯道 1.178 倍伸展；加上后降到 2 弯道、1.0 倍）。其余 13 条全部交自动布线。

**一并修正的声明值（如实披露）**：`meta.repository.revision` 原为 `25cced8f…`——实测它**不在 origin/main、也不在本分支**（只在 `origin/feat/aman-local-changes-20261114` 上，PR #9 的历史分支），属于对读者无意义的锚点；本次改为本分支已推送 HEAD `b5eac4ee07688998ec9eabf198a3e85ec560e9fd`，与「第 2 张」采用同一锚点。

**门禁（`--out-dir` 每轮换新）**：`finalize architecture … --repo-root . --quality showcase --json --browser-check` → **exit 0**，四道全 pass（validate / deliver / check / browser-check，`browserCheck.ran=true`），`diagnostics` 0。composition 指标：**`properCrossings=0` / `resolvedCrossovers=0` / `ambiguousCorridors=0` / `arrowheadCollisions=0` / `maxBends=2` / `routesOverSuggestedBends=0` / `maxStretch=1` / `routesOverSuggestedStretch=0` / `labelRouteClearanceIssues=0`（最小余量 17px）/ `desktopReadabilityIssues=0`（投影字号 7.5px）/ `microSegmentCount=0`**，且 `routeReview.crossings` 与 `routeReview.detours` **双双为空**。产物 **857,603 B**，sha256 `3c72432263b56437b8583e7d1f6e67643a5086805cd5a64d3e7c2487cbfc366e`；画布 `1148×692 → 1190×682`（高度反而少 10px）。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**前后对比（同一把尺子）**：`resolvedCrossovers` **13 → 0**；`routesOverSuggestedBends` **7 → 0**；`maxBends` **4 → 2**；`maxStretch` **1.39 → 1.00**；`minLabelRouteClearance` **4.8px → 17px**。

**入口三处核对**：`docs/index.html` 与 `docs/ARCHITECTURE.md` 里 aop 的描述讲的是「框架零业务 / 六 Trait / Registry」与视图名（一次事件流转 / 启动顺序 / 生产者与兜底），**组件数 / 视图数 / 卡片数均未变**，两处无需改动；「二、清单」那一行也不含会漂移的数字，未动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 第 4 张重排：memory，revision 由 `1664ec22` 改为已推送 `b5eac4ee`）

**起因**：用户继续指图——「记忆子系统 · 四层记忆与溯源」同样线条交叉、近距离打弯。本次**只动几何**，语义零变更：13 组件 / 16 连线 / 5 卡片 / 3 视图全数保留，sources 全部未改、组件尺寸全部未变（中文标签与卡片文案集合差集：`new_only=[]` / `old_only=[]` / `common=103`；连线集合 `(from,to)` 逐一相同；组件 id 集合相同）。

**根因（第三类成因，与前 3 张都不同）**：旧版既不是「一行挤太多」（每行最多 4 个、间隙 220~260px 合规），也不是单点长回边，而是**存在两条互为对角、且共用同一个 2×2 方块的对角边**：`search → prompt`（检索包，从 x=820 一路拉回 x=40，横跨 3 列，被 `agent` 与 `tools` 两张卡挡住主走廊）与 `settle → longterm`、`ontology → longterm`、`ontology → tools` 三条上行边在 x≈780~800 的同一窄带里叠放。旧版 advisory：`resolvedCrossovers=8 / routesOverSuggestedBends=3 / maxBends=4 / maxStretch=1.129 / minLabelRouteClearance=8.5px`，其中 5 处交叉全部由 `search → prompt` 这条长边引发。

**改法（约束搜索，不是手调）**：把问题写成「13 个节点落进 4×4 网格、16 条边每一条都只跨一格」的约束满足问题，先穷举出全部可行摆位（600 个），再按三条视觉偏好排序，最后用 archify 门禁做真值判据：
- **禁止「同一 2×2 方块内出现两条对角边」**——这是对角交叉的充要条件，比事后看交叉坐标更早一步；
- **禁止轴对齐边的中间格被占**（遮挡会强制绕行）；
- **四层（core / working / shortterm / longterm）按阅读顺序**，且 `vector` / `fts` 两个存储叶子落在右下方。

最终布局（列 `x=[20,366,712,1058]`、行 `y=[70,236,402,568]`，卡片沿用母本 180×64 / 200×64）：

| 行 y | 节点（列 0→3） |
|---|---|
| 70 | · · `core`(列1) · `working`(列2) · · |
| 236 | `fts` · `prompt` · `shortterm` · `agent` |
| 402 | `search` · `settle` · `tools` · `jsonl` |
| 568 | `vector` · `longterm` · `ontology` · · |

- 主链 `agent → tools → shortterm → settle → longterm` 近乎一条折线；`prompt` 贴在 `core` / `working` 正下方（两条「我是谁 / 当前会话」边只走一格）；`search → prompt` 这条原凶改由 `search`(列0,行2) 上行到 `prompt`(列1,行1) 的对角一格，不再横穿整张图；
- `tools` 的四条出边（`agent` / `shortterm` / `longterm` / `jsonl`）全部落在相邻格；`ontology` 的两条（`longterm` / `tools`）也都在相邻格；
- 16 条边**全部**满足相邻格约束（无一条跨 2 格），且**未指定任何显式端口**，全部交自动布线。

**一并修正的声明值（如实披露）**：`meta.repository.revision` 原为 `1664ec22c728fa8ba003938b92ed7ad7ff475906`——实测它**不在 origin/main、也不在本分支**（只在 `origin/feat/jsonl-sidecar-index-20261117` 上，PR #11 的历史分支），属对读者无意义的锚点；本次改为本分支已推送 HEAD `b5eac4ee07688998ec9eabf198a3e85ec560e9fd`，与前两张同一锚点。

**门禁（`--out-dir` 每轮换新）**：`finalize architecture … --repo-root . --quality showcase --json --browser-check` → **exit 0**，四道全 pass（validate / deliver / check / browser-check，`browserCheck.ran=true`），`diagnostics` 0。composition 指标：**`properCrossings=0` / `resolvedCrossovers=0` / `ambiguousCorridors=0` / `arrowheadCollisions=0` / `maxBends=2` / `routesOverSuggestedBends=0` / `maxStretch=1` / `routesOverSuggestedStretch=0` / `labelRouteClearanceIssues=0`（最小余量 24px）/ `desktopReadabilityIssues=0`（投影字号 7.5px）/ `minSegmentPx=73` / `microSegmentCount=0`**，且 `visualReviewRecommendation` **整段缺席**（＝ archify 认为连 advisory 都不必给）。产物 **859,485 B**，sha256 `bfc7258f0449794fa402fbd8b0cdd2383f6511b18c595fee97dae8eaa18f826f`；画布 `1320×652 → 1298×700`（宽度反而少 22px）。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**前后对比（同一把尺子）**：`resolvedCrossovers` **8 → 0**；`routesOverSuggestedBends` **3 → 0**；`maxBends` **4 → 2**；`maxStretch` **1.129 → 1.00**；`minLabelRouteClearance` **8.5px → 24px**；`minSegmentPx` **24 → 73**。

**入口三处核对**：`docs/index.html`（卡区 desc「四层记忆 · 存储面 · 检索与沉淀」与模块表「记忆」链接）与 `docs/ARCHITECTURE.md`（第 20 行导航、第 343 行专题子图表）描述的都是**视图名**，而组件数 / 连线数 / 卡片数 / 视图数均未变，两处无需改动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 第 5 张重排：ontology，revision 由 `ef25e173` 改为已推送 `b5eac4ee`）

**起因**：用户继续指图——「本体子系统 · 组件级」同样线条交叉、近距离打弯。本次**只动几何**，语义零变更：13 组件 / 14 连线 / 4 卡片 / 3 视图全数保留，`sources` 全部未改、组件尺寸全部未变（中文标签与卡片文案集合差集：`new_only=[]` / `old_only=[]` / `common=66`；连线 `(from,to,label,variant)` 逐条相同；组件 id / type 集合相同）。

**根因（第四类成因：多点共用窄走廊）**：旧版行内间隙并不违规（每行 3~4 个、间隙 40~80px），也不是单条长回边——真因是**左侧一个短距离内两条边反向折返 + 右侧四条边挤在同一条竖直窄带**：
- `lexicon`(260,490) 的 `load_lexicon` 从右侧进、`词表注入` 又从同一侧上折到 `prompt`(40,110)，两条边在卡片右侧同一短距离内反向并行；
- `drift`(920,490)→`dal` 与 `effect`(920,680)→`dal` 两条「聚合查询」回边、`writegate`→`dao` 与 `dao`→`sqlite` 主链边，全部在 x≈860~1010 的竖直带里上下叠放，标签「聚合查询」出现两次且互相贴近。

旧版实测（`verify-final` 回执）：`resolvedCrossovers=3 / routesOverSuggestedBends=2 / maxBends=4 / maxStretch=1.39 / routesOverSuggestedStretch=1 / minLabelRouteClearance=4px / minSegmentPx=20 / minProjectedNodeTextPx=6.51`。

**改法（约束搜索 + 门禁真值判据）**：把 13 个节点落进 4×4 网格，以「每条边在切比雪夫距离上只跨一格」为硬约束，再以「禁止同一 2×2 方块出现两条对角边（对角交叉的充要条件）」与「最大化正交相邻边数」为目标做退火搜索，最后用 archify 门禁做真值判定：

| 行 y | 列 0 | 列 1 | 列 2 | 列 3 |
|---|---|---|---|---|
| 70 | `panel` | · | · | `tools` |
| 236 | `contract` | `handlers` | `domain` | `writegate` |
| 402 | `prompt` | `lexicon` | `dal` | `dao` |
| 568 | · | `effect` | `drift` | `sqlite` |

- 读侧主链 `panel → handlers → domain → dal → dao → sqlite` 变成一条**蛇形折线**，相邻边只走一格；
- 原「同侧反向折返」的 `lexicon → prompt` 改为上行**对角一格**，`load_lexicon` 从 `dal` 左侧进入；
- 两条「聚合查询」（`drift` / `effect` → `dal`）分别从 `dal` 的**正下**与**左下对角**进入，不再共用同一竖直带；
- `contract` 的两条虚线（→`handlers` / →`panel`）都是正交一格；
- 14 条边**全部**满足相邻格约束（11 条正交 + 3 条对角），且**未指定任何显式端口**，全部交自动布线。

**一并修正的声明值（如实披露）**：`meta.repository.revision` 原为 `ef25e17372b66079d7465a6f4e2889924dd14d39`——实测 `git cat-file -t` 是 commit，但**不在 `origin/main`、不在本分支，`git branch -r --contains` 零命中**，属对读者无意义的孤儿锚点；本次改为本分支已推送 HEAD `b5eac4ee07688998ec9eabf198a3e85ec560e9fd`（已验 `merge-base --is-ancestor … HEAD` = YES），与前四张同一锚点。

**门禁（`--out-dir` 每轮换新）**：`finalize architecture … --repo-root . --quality showcase --json --browser-check` → **exit 0**，四道全 pass（validate / deliver / check / browser-check，`browserCheck.ran=true`），`diagnostics` 0。composition 指标：**`properCrossings=0` / `resolvedCrossovers=0` / `ambiguousCorridors=0` / `arrowheadCollisions=0` / `maxBends=2` / `routesOverSuggestedBends=0` / `maxStretch=1` / `routesOverSuggestedStretch=0` / `labelRouteClearanceIssues=0`（最小余量 20px）/ `desktopReadabilityIssues=0`（投影字号 7.5px）/ `minSegmentPx=83` / `microSegmentCount=0`**，且 `visualReviewRecommendation` **整段缺席**（＝ archify 认为连 advisory 都不必给）。产物 **856,291 B**（原 856,941），sha256 `1ac09489998bed8f8d825ea8e6541d3057ed77e1d60a198047805d9e0809d1d2`；画布 `1143×812 → 1278×700`（宽度 +135px 仍 ≤1280，高度反降 112px）。`docs/diagrams/*.json` 实测 **0**（回执未入仓）。

**前后对比（同一把尺子）**：`resolvedCrossovers` **3 → 0**；`routesOverSuggestedBends` **2 → 0**；`maxBends` **4 → 2**；`maxStretch` **1.39 → 1.00**；`routesOverSuggestedStretch` **1 → 0**；`minLabelRouteClearance` **4px → 20px**；`minSegmentPx` **20 → 83**；投影字号 **6.51 → 7.5px**。

**入口三处核对**：`docs/index.html`（L105 卡区 desc「读侧链路 · 写入门闩 · 治理面」、L248 模块表「本体」链接）与 `docs/ARCHITECTURE.md`（L18 导航行、L255 起专题章节）描述的都是**视图名与口径数字**，而组件数 / 连线数 / 卡片数 / 视图数均未变，两处无需改动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 第 6 张重排：task-project，revision 由孤儿锚点 `25cced8f` 改为已推送 `b5eac4ee`）

**改了什么（只有几何，语义零变更）**：22 个组件的**摆位**重排到 4 列 × 6 行网格（列 `x=[30,330,630,930]`、行 `y=[80,250,420,590,760,930]`，卡片尺寸一个未动）；两条对角落差最大、两个拐角格都被占的边（`taskdomain → patch`、`consumer → agent`）显式指定端口 `right→left` / `left→right`，其余 26 条仍交自动布线。

**终态布局**：

| 行 y | 列 0 | 列 1 | 列 2 | 列 3 |
|---|---|---|---|---|
| 80 | `confirm` | `reject` | `patch` | `gate` |
| 250 | `reviewguard` | `taskdomain` | `dag` | `consumer` |
| 420 | · | · | `agent` | `dispatchc` |
| 590 | `api` | `po` | `artifact` | `notify` |
| 760 | `transfer` | `projectdomain` | `completionc` | `reviewc` |
| 930 | `scope` | `cron` | `stats` | `board` |

**前后对比（同一把尺子）**：`resolvedCrossovers` **43 → 0**；`routesOverSuggestedBends` **19 → 0**；`maxBends` **6 → 2**；`maxStretch` **1.668 → 1.00**；`routesOverSuggestedStretch` **1 → 0**；`minLabelRouteClearance` **4px → 6.8px**；`ambiguousCorridors` / `arrowheadCollisions` / `desktopReadabilityIssues` / `labelRouteClearanceIssues` 全为 **0**；`minSegmentPx` 24 不变；投影字号 `6.28 → 6.41px`。画布 `1184×1086 → 1160×1062`（宽高同时缩小）。

**根因（第五类，与前 5 张都不同）**：这张图的**行内间隙本来就合规**（每行 4 个组件、间隙 110px），真因是**摆位与连边严重不匹配**——两个枢纽 `taskdomain`（出/入边 9 条）与 `projectdomain`（7 条）的邻居散落在 6 行里的 5 行，于是出现 `api → projectdomain` 横跨 5 行、`artifact → po` 跨 5 行 3 列这类超长边；28 条边里有 19 条被迫走 3 弯以上，在中央走廊叠成线束。

**方法（这张图不用手调，用约束搜索）**：`render + check` 单轮仅 **0.89 秒**，足以把**真实门禁指标当适应度**。先用几何代理模型（邻接奖励 + 跨格罚 + 同 2×2 方块双对角冲突重罚 + 语义行带弱罚）做 40 种子退火产出 top30 唯一解，再用真门禁筛前 12 个；从最优候选出发做 **260 步真门禁爬山**（允许移入空位），最终穷举两条残余 3 弯道边的端口组合 **30 组**收尾到 0。整条链路共约 320 次真实渲染，总计约 5 分钟。

**为什么不能靠加高画布绕开**：旧版 `1184×1086` 投影字号已只有 **6.28px**（下限 6.0）。这张图行数一旦增加，按 desktop-readability 的等比缩放投影字号会立刻跌破 6 —— 所以必须在**同样的 6 行内**把摆位调对，而不是扩容。

**入口三处核对**：`docs/index.html`（L121 卡区 desc「任务状态机（六态 · 含待验收）· DAG 与唤醒 · 项目聚合」、L253 模块表「任务 · DAG · 验收」）与 `docs/ARCHITECTURE.md`（L25 导航行、L348 专题表）描述的都是**视图名**，而组件数 / 连线数 / 卡片数 / 视图数（22 / 28 / 8 / 3）均未变，两处无需改动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 2026-11-21 视觉可读性专项（线条交叉梳理 · 第 7 张重排：messaging，revision 由孤儿锚点 `715ee557` 改为已推送 `b5eac4ee`）

**改了什么（几何为主 + 一处文案缩短，已如实披露）**：19 个组件的**摆位**重排到 4 列 × 5 行网格（列 `x=[20,330,640,950]`、行 `y=[70,234,398,562,726]`，卡片 200×64 尺寸一个未动），**21 条连线全部清空 `fromSide`/`toSide`/`route`/`via`**，一律交自动布线（旧版有 0 条显式端口，本版同样 0 条）。唯一的内容改动：`producer` 的 sublabel `MessageChannelProducer 5s · 归一后进过滤层` 缩短为 `MessageChannelProducer · 5s 轮询`——旧文案在旧画布下已被压到 7.6px 源字号仍投影 5.45px，低于 `MIN_PROJECTED_NODE_TEXT_PX = 6` 的硬地板；缩短文案而不是缩字号换宽度。

**终态布局**（读序：入站 → 路由/过滤 → 编排 → 存储 → 外送）：

| 行 y | 列 0 | 列 1 | 列 2 | 列 3 |
|---|---|---|---|---|
| 70 | `producer` | `inbound` | `route` | · |
| 234 | `ext` | `inbound_filter` | `identity` | `db` |
| 398 | `api` | `domain` | `builder` | `dal` |
| 562 | `delivery` | `wake` | `vec` | `dao` |
| 726 | `sse` | `fe` | `attach` | `chan` |

21 条边**全部**落在相邻格（18 条正交相邻 + 3 条对角相邻），**无同一 2×2 方块双对角边**——这是对角交叉的充要条件，因此交叉结构性为 0。

**前后对比（同一把尺子）**：`resolvedCrossovers` **11 → 0**（全专项最差的一张）；`routesOverSuggestedBends` **9 → 0**；`maxBends` **4 → 2**；`maxStretch` **1.215 → 1.00**；`minLabelRouteClearance` **5px → 20px**；`minSegmentPx` **24 → 55**；投影字号 **6.96 → 6.10px**（仍高于 6.0 地板）；`ambiguousCorridors` / `arrowheadCollisions` / `desktopReadabilityIssues` / `labelRouteClearanceIssues` / `microSegmentCount` 全为 **0**；`visualReviewRecommendation` **整段缺席**。画布 `1320×744 → 1170×810`（宽度收窄 150px，高度增加 66px）。

**根因（第六类，与前 6 张都不同）**：这张图的**行内间隙本来也合规**（每行 4~5 个、间隙 30px 除外），真因是**两个枢纽同时被放在画布最右列且彼此不相邻**——`domain`（出/入边 6 条）在 `(1230,80)`、`identity`（3 条）在 `(1230,240)`，而它们的邻居散在 5 行里；同时第 1 行挤了 **5 个组件**（`ext`/`api`/`route`/`inbound_filter`/`domain`）、行内间隙仅 30px，远低于「≤4 个 / ≥110px」的产线口径。21 条边里有 9 条被迫走 3 弯以上，在右列与第 1 行两个窄带里叠成线束。

**方法**：把问题写成「19 节点落 4×5 网格、21 条边每条只跨一格」，用退火搜索（40 种子 × 12 万步）直接以「跨格重罚 + 同 2×2 方块双对角重罚 + 语义行带弱罚」为目标函数，一次得到零交叉解；再用 `render + check`（单轮约 0.45s）做真门禁确认，并用 `check` 报出的 `desktopReadability` 数值反推列距——`x=[20,366,712,1058]`（宽度 1298）投影 5.45px 不合格、`x=[20,340,660,980]`（1220）投影 5.95px 仍差 0.05、`x=[20,330,640,950]`（1170）投影 **6.10px** 通过。**这是一次「用门禁数字反解几何参数」的收敛，不是试错凑数**。

**入口三处核对**：`docs/index.html`（L128 卡区 desc「入站与路由 · 编排与投递（出站媒体分类）· 存储与唤醒」、L252 模块表「对话 · 消息」）与 `docs/ARCHITECTURE.md`（L26 导航行、L349 专题表）描述的都是**视图名**，而组件数 / 连线数 / 卡片数 / 视图数（19 / 21 / 10 / 3）均未变，两处无需改动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 第 8 张重排：infra（2026-11-21）

**起因**：架构图视觉可读性优化专项第 8 张。旧版 advisory：`resolvedCrossovers=4` / `routesOverSuggestedBends=6` / `maxBends=4` / `maxStretch=1.138` / `minLabelRouteClearance=4px`。

**改了什么（纯几何，语义零变更）**：16 个组件的**摆位**重排到 4 列 × 5 行网格（列 `x=[30,390,750,1110]`、行 `y=[70,220,370,520,670]`，列距 360、行距 150），卡片宽度统一 **200 → 190**（高度 64 未动）。**14 条连线全部清空 `fromSide`/`toSide`/`route`/`via`**，一律交自动布线（旧版同样 0 条显式端口）。

**终态布局**（读序：启动装配 → 运行期资源 → 构建发布）：

| 行 y | 列 0 | 列 1 | 列 2 | 列 3 |
|---|---|---|---|---|
| 70 | `lance` | `bg` | `proc` | `distserve` |
| 220 | `mig` | · | `jsonl` | · |
| 370 | `cfg` | `boot` | · | `pool` |
| 520 | `paths` | · | `log` | `cron` |
| 670 | `ci` | `make` | `pkg` | `rel` |

**根因（第七类，与前 7 张都不同）**：这张图是**单枢纽星形**——`boot`（启动装配）一条组件挂 **11 条出入边**，其余 15 个组件度数都 ≤2。旧版把 `boot` 放在 `(330,80)` 的**左上角**，11 个邻居却散落在 4 行里的三行，导致 4 处交叉**全部** `sharedNode = boot`，6 条超限弯道里 5 条也是 boot 的出边。几何上的硬约束是：`boot` 的 3×3 邻域只有 8 格，装不下 11 个邻居，**必然有 3 条边要跨 2 格**——所以不能指望「每条边只跨一格」，只能让跨格边的**中间格为空**并让方向分散。

**方法（三步，全部用真门禁判定）**：
1. **代理退火筛候选**：目标函数 = 跨格罚（跨 2 格按中间格是否被占分档，2 分/6 分；跨 ≥3 格 14 分）+ 同 2×2 方块双对角罚 8 + **boot 出边方向桶拥堵罚**（同一方向 >2 条即罚）。11 个 anchor 位 × 220 次随机重启，取 top10。
2. **真门禁筛前 5**：`render + check` 单轮约 0.5s，直接读 `composition.metrics` 排序。这一步筛掉了代理分并列但真门禁有 2~3 处交叉的方案（代理只能筛候选，不能定胜负）。
3. **参数反解**：对保留下来的零交叉布局，扫「列距 × 行距 × 卡宽」共 24 组，发现**列距 300 必然把标签净空压到 4.4px**（正是「线离得很近」的那种别扭），**列距 360 + 行距 150 + 卡宽 190** 同时满足零交叉、零超限弯道、净空 20px、投影字号 7.5px。

**前后对比（同一把尺子）**：`resolvedCrossovers` **4 → 0**；`routesOverSuggestedBends` **6 → 0**；`maxBends` **4 → 2**；`maxStretch` **1.138 → 1.00**；`minLabelRouteClearance` **4px → 20px**；`minSegmentPx` **24 → 24**；投影字号 **7.5 → 7.5px**；`properCrossings` / `ambiguousCorridors` / `arrowheadCollisions` / `desktopReadabilityIssues` / `labelRouteClearanceIssues` / `microSegmentCount` / `viewportHeightIssues` 全为 **0**；`routeReview.crossings` 与 `routeReview.detours` **双双为空**；`visualReviewRecommendation` **整段缺席**。画布 `1170×695 → 1340×802`（宽 +170、高 +107 —— 用画布换间隙，这是本轮唯一「变大」的一处，投影字号仍在 7.5px 未触地板）。

**一并修正的声明值**：`meta.repository.revision` 原为 `1664ec22c728fa8ba003938b92ed7ad7ff475906`——实测不在 `origin/main`、不在本分支，`git branch -r --contains` 只命中 `origin/feat/jsonl-sidecar-index-20261117`（PR #11 的历史分支）⇒ 属孤儿锚点，改为本分支已推送 HEAD `b5eac4ee07688998ec9eabf198a3e85ec560e9fd`。组件 `sources` 逐条 `os.path.exists` → `MISSING_PATHS: []`。

**入口三处核对**：`docs/index.html`（L163 卡区 desc「启动与配置 · 运行期资源 · 构建与发布」、L260 模块表「基础设施」）与 `docs/ARCHITECTURE.md`（L31 导航行、L354 专题表）描述的都是**视图名**，而组件数 / 连线数 / 卡片数 / 视图数（16 / 14 / 5 / 3）均未变，两处无需改动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 第 9~16 张重排：收尾批 8 张（2026-11-21）

**起因**：视觉可读性专项收尾批。前 8 张（think-path / tools / aop / memory / ontology / task-project / messaging / infra）已逐张重排入库；本批一次性处理剩余 7 张待修图 + data-model ERD 微调，**改完统一一笔提交**（此前是逐张 commit）。旧基线来源 `work/audit-17`（对入库 HTML 的 `archify check` 实测），终态来源 `work/audit-final2`（对本批落盘 HTML 的同口径复测）——两端同尺，可比。

**前后对比（全部由 `archify check` 量出）**

| 图 | 交叉 | 超限弯道 | maxBends | maxStretch | 标签净空 | 最短线段 | 投影字号 | 画布 |
|---|---|---|---|---|---|---|---|---|
| a2a | **4 → 0** | **5 → 0** | 4 → 2 | 1.73 → 1.00 | 15 → 26.8 | 24 → 24 | 7.5 → 7.5 | 1173×692 → 1310×842 |
| testing | **1 → 0** | **4 → 0** | 4 → 2 | 1.805 → 1.00 | 11 → 20 | 24 → 24 | 7.5 → 7.5 | 1170×692 → 1310×682 |
| frontend | 0 → 0 | **1 → 0** | 4 → 2 | 1.14 → 1.00 | 6.6 → 20 | 24 → 75 | 7.5 → 7.5 | 1170×692 → 1310×842 |
| stats | **3 → 0** | **3 → 0** | 4 → 1 | 1.138 → 1.00 | 5 → 68 | 21 → 96 | 7.5 → 7.5 | 1170×692 → 1310×842 |
| search | 0 → 0 | **4 → 0** | 4 → 2 | 1.318 → 1.00 | 6.6 → 4 | 24 → 24 | 7.5 → 7.5 | 1170×692 → 1426×698 |
| org-federation | 0 → 0 | **4 → 0** | 4 → 2 | 1.103 → 1.00 | 5 → 20 | 24 → 78 | 7.5 → 7.5 | 1110×692 → 1210×756 |
| tool-context | 0 → 0 | **1 → 0** | 3 → 2 | 1.194 → 1.00 | 6 → 63 | 24 → 55 | 7.5 → 7.5 | 1230×792 → 1232×790 |
| data-model | 0 → 0 | 1 → 1 | 3 → 3 | 1.00 → 1.00 | 30 → 30 | 24 → 24 | 8.35 → 8.35 | 1002×1578 不变 |

8 张的 `properCrossings` / `ambiguousCorridors` / `arrowheadCollisions` / `desktopReadabilityIssues` / `labelRouteClearanceIssues` / `microSegmentCount` 全部为 **0**。

**逐张（布局与关键变化）**

- **a2a**：5 列 × 4 行（列距 350、行距 160），16 组件 / 15 连线。旧版 `maxStretch=1.73` 是 8 张里最差的一处——指标本身说明存在被迫绕远路的长回边，重排后 1.00。
- **testing**：4 列 × 5 行（350 / 160）。旧 `maxStretch=1.805`（全批最差）→ 1.00。
- **frontend**：4 列 × 5 行（350 / 160）。净空 6.6 → 20，最短线段 24 → 75。
- **stats**：4 列 × 5 行（350 / 160）。交叉 3 → 0，`maxBends` 4 → **1**（本批唯一降到 1 的图），净空 5 → 68。
- **search**：手工解——`dao` 居中、8 个邻居成环、`vec` 带三个子节点，5 列 × 4 行（列距 294、行距 170、`x0=10` `y0=56`）。**这是本批唯一一处指标退让**：标签净空 6.6 → **4px**，换取超限弯道 4 → 0。已扫 60 余组参数（列距 / 行距 / 画布偏移），该图「弯道归零」与「净空 ≥6」不可兼得，取前者；`labelRouteClearanceIssues=0`，未触门禁。
- **org-federation**：4 列 × 5 行（列距 330、行距 142、`y0=56`）。净空 5 → 20，最短线段 24 → 78。
- **tool-context**：母本缺失、从入库 HTML 逆向重建（见下）。
- **data-model**：ER 图，仅刷新 `meta.repository.revision`，实体 / 关系 / 布局零变更。**唯一残留**：1 条 3 弯道（`maxBends=3`），扫 `gapX` / `gapY` / `entityW` 20 余组仍无法消除，属 ER 布线固有形态，如实保留、不硬凑。

**tool-context 的重建（本批唯一非「挪坐标」的一张）**

该图的候选稿母本在工作区里不存在（`archify-r17` 无此图），只能从入库 HTML 逆向：16 个节点的 `kind` / `label` / `sublabel` / `tag` / `context` / `rect`、11 条唯一连线（HTML 内 23 条边记录去重后 11 条）、10 个 frame、4 张卡片。三个逆向陷阱记录备查：①节点 `tag` 三段（「声明」「非凭据」「出厂默认」）首版漏掉，必须补回；②原图**没有视图**，它的「①声明层 … ⑤合并与使用」是 5 个 `boundaries`（region 框），不是 `meta.views`——错当视图会凭空多出 5 个不存在的视图；③region 框在 `x0=10` 时左溢出 12px 报 `layout/boundary-out-of-bounds`，整体右移到 `x0=40` 通过；同时 `py=160` 时投影字号 6.03px 触发 `composition/desktop-readability`，`py=142` 才把投影拉回 7.5px。结构等价性已核：原图 vs 新图 **nodes 16 SAME / edges 11 SAME / frames 10 SAME / cards 4 SAME**。

**语义零变更的证明**：6 张有母本可对比的图（a2a / testing / search / frontend / org-federation / stats）逐项比对组件 `label` / `sublabel` / `type` / `size` / `sources`、连线 `(from, to, label, variant)`、`cards`、`views`、`title`、`subtitle`，结果全部 **ZERO_CHANGE**；`meta` 变化键只有 `['repository']` 一项。tool-context 走结构等价性核对；data-model 仅 revision。**本批没有一处文案改动**（前 8 张里 messaging 那次 sublabel 缩短的情形，本批未出现）。

**一并修正的声明值**：8 张的 `meta.repository.revision` 原为孤儿锚点或历史锚点（`a45dd32d` / `715ee557` / tool-context 的 `5ff082fd`），统一改为本分支已推送 HEAD `b5eac4ee07688998ec9eabf198a3e85ec560e9fd`。

**产物自查**：8 张 HTML 体积全部变小（−449 ~ −1760 B）；无本机绝对路径、无外部协议前缀；`docs/diagrams/` 下无 `.json` 收据残留。

**入口三处核对**：`docs/index.html`（卡区 8 处 desc 与模块表 8 行）与 `docs/ARCHITECTURE.md`（导航 8 行与专题表 8 行）描述的都是**视图名**，而 8 张图的组件数 / 连线数 / 卡片数 / 视图数全部未变（tool-context 视图数 0，与原图一致），两处无需改动。本段是本次唯一新增的文档内容。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 仍为 `not-requested`。0 交叉 0 超限只说明「几何不违规」，是否真的好看需人眼确认。

### 2026-11-23 增量同步（3 张重渲染，revision → `a5c4bc26`）

**判定口径**：`archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **本批全量 diff 路径**（`git diff --name-only origin/main...HEAD`，76 条）求交得 per-图 touched 数。旧判定非恒真，本表当场重算。

| 图 | touched | 判定 |
|---|---|---|
| frontend | **5** | **真需刷**（命中 `frontend/src/api/mod.rs`、`pages/hr/agent_detail.rs`、`pages/message/chat.rs`、`pages/mod.rs`、`src/router.rs`；`pages/mod.rs` 新增 `/system/cache` 路由、`api/mod.rs` 新增缓存与场景投影客户端，页面树与数据来源两层都变了）|
| task-project | **2** | **真需刷（含腐坏）**（`board` 组件 source 指向的 `frontend/src/pages/workspace.rs` **本批已删除**，1766 行拆成 `frontend/src/pages/workspace/` 十模块；「图里点名的东西现在没了」是最硬的需更信号）|
| think-path | **5** | **真需刷**（命中 `handlers/hr/agent/query_think_traces.rs`、`domain/runtime/think_trace.rs`、`think_trace_query.rs`、`think_trace_tests.rs`、`tool_execution.rs`；查询返回契约由 Vec 改为 PagedResult、作用域新增 `without_project`，属本图「轨迹链路」主干组件）|
| architecture | 2 | 不刷（命中 `src/router.rs` 与 `domain/runtime/think_trace.rs`，分层边界与单向依赖一条没变，只是路由表追加三组与查询字段调整，属机械适配）|
| org-federation | 1 | 不刷（只有 `src/router.rs` 一行路由注册，组织与联邦抽象层未变）|
| messaging | 1 | 不刷（命中 `frontend/src/pages/message/chat.rs` 的附件输入下沉 hook 与头像气泡，消息编排 / 出站 / 入站链路未变）|
| tools | 2 | 不刷（命中 `domain/hr/agent.rs` 的 ids 缓存失效调用与 `tool_execution.rs` 的查询返回契约，工具注册面与三层调用链未变）|
| tool-context | 1 | 不刷（只有 `tool_execution.rs` 查询返回形态变化，身份注入四层链路一条没变）|
| a2a / aop / data-model / infra / memory / ontology / search / stats / testing | 0 | 不需更（`nodes{}` 引用路径与本批 76 条 diff 路径交集为空）|

**三张改动摘要**：

- **frontend**：`pages` 副标 `15+ 页面模块` → 实测 **`72 个页面模块 · 45 条路由`**（`find frontend/src/pages -name "*.rs" | wc -l` = 72，`grep -c '#[route(' frontend/src/pages/mod.rs` = 45）；新增两个组件「工作台 / 驾驶舱」（sources `pages/workspace/mod.rs` + `scene/canvas.rs`）与「缓存管理页」（`pages/system/cache.rs`），各接一条 `pages` 一级路由边、工作台再接一条 `→ api` 的「5s 场景投影」边；新增第 5 张卡「工作台现场化 + 缓存管理页（2026-11-23 新增）」5 条。组件 14 → **16**、连线 13 → **16**、卡片 4 → **5**、视图 3（未变）。
- **task-project**：`board` 组件 sources 从**已删除**的 `frontend/src/pages/workspace.rs` 换成 `frontend/src/pages/workspace/mod.rs` + `scene/seats.rs`；副标 `WorkspaceGraph 四视图` → **`workspace/ · 三栏 + 固定席位场`**（按 `workspace/mod.rs` 头注释实测：三栏布局 = 左 Project 浮层 / 中固定席位场 / 右 Agent 浮层；`WorkspaceView` 是四**变体** Global/ProjectDetail/AgentDetail/TaskDetail，且场景层只渲染一种视图即固定席位场——原「四视图」把变体说成了视图）。组件 / 连线 / 卡片 / 视图数全不变（22 / 28 / 8 / 3）。
- **think-path**：`trace` 副标 `926 行` → **`928 行`**（实测 `wc -l`）、`query` 副标 `321 行` → **`344 行 · 按 agent 分页 + 无项目口径`**、`think_round` 副标 `2,357 行` → **`2,401 行`**（实测目录总量）；「轨迹查询走旁车索引」卡补两条：`without_project` 作用域（带 ctx.project_id 时拒绝，防越权放宽，各查询带回归用例）与 `PagedResult{items,total}` 契约（total 取自索引命中数，前端据 total 做页码与越界回退）。组件 / 连线 / 视图数不变（16 / 16 / 4），卡片 12（未变，补充既有卡）。

**声明值当场实测（2026-11-23 10:2x，HEAD `a5c4bc26`）**：

| 声明项 | 实测 | 对照 |
|---|---|---|
| `frontend/src/pages` 下 `.rs` 文件数 | **72** | 旧图声明「15+」，已改 |
| `#[route(` 条数（`pages/mod.rs`） | **45** | 旧图未声明，本轮补 |
| `frontend/src/components` 下 `.rs` 文件数 | **63** | 未变 |
| `frontend/src/pages/workspace/` 行数 | **3,922**（mod 1,008 / dock 913 / scene/canvas 847 / hud 379 / feed 211 / helpers 195 / scene/seats 184 / scene/mod 81 / presentation 52 / source 52） | 原单文件 `workspace.rs` 1,766 行（本批删除） |
| `frontend/src/pages/system/cache.rs` | **275** | 新增 |
| `think_trace.rs` | **928** | 旧图标 926（+2） |
| `think_trace_query.rs` | **344** | 旧图标 321（+23） |
| `think_round/` 目录总量 | **2,401** | 旧图标 2,357（+44） |
| `dao/cerebellum` | **519** | 未变 |
| `dao/cortex` | **3,795** | 未变 |
| `think_loop.rs` | **889** | 未变 |
| `pkg/think_path/` | **2,499** | 未变 |
| `inbox.rs` | **368** | 未变 |
| `tool_execution.rs` | **564** | 未变 |

**取舍说明**：三张都只在既有组件/卡片上改字段与补条目，没有新增视图。frontend 新增两个组件是因为「工作台」与「缓存管理页」各占一条一级路由、各有独立数据来源，属页面树的结构变化而非文案变化；task-project 的 `board` 只换 source 与副标，不新增组件——工作台在本图里是「消费方」，它的内部拆分属 frontend 图承载域。

**门禁（串行单进程，`ARCHIFY_HOME=/Users/aman/Technology/archify/archify`）**：

| 图 | validate | finalize --browser-check | check | 产物字节 |
|---|---|---|---|---|
| frontend | **0** | **0**（四道全 pass） | **0** | **862,740** |
| task-project | **0** | **0**（四道全 pass） | **0** | **885,570** |
| think-path | **0** | **0**（四道全 pass） | **0** | **873,086** |

三张 `meta.repository.revision` 统一 = `a5c4bc26a69f819c72c7a702b6135d25bc6ac312`（本批已推送分支 tip，非孤儿锚点）。`docs/diagrams/*.json` 实测 **0**（生成回执未入仓）。

**入口三处核对**：`docs/index.html` 三处 desc、`docs/ARCHITECTURE.md` 专题表三行、本文件清单三行，逐处 `count == 1` 断言通过后替换，只命中应改那一处。

**未做人眼视觉复核**：以上全部是 archify 的自动几何度量，`visualReview` 为 `not-requested`。四道门禁全 pass 只说明「几何与结构不违规」，是否真的好看需人眼确认。

### 2026-11-24 增量同步（3 张重渲染，revision → `44dc3e33`）

**判定口径**：`archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **本批全量 diff 路径**（`git diff --name-only origin/main...HEAD`，72 条）求交得 per-图 touched 数。命中三档定性：真需刷 / 抽象层不符 / 机械适配。

| 图 | touched | 判定 |
|---|---|---|
| think-path | **4** | **真需刷**（命中 `pkg/think_path/engine.rs`、`think_round/runner.rs`、`think_loop.rs`、`handlers/hr/agent/mod.rs`；引擎新增 `RunObserver` 旁路，是本图「七相位引擎」主干的新出口，图里不画就等于漏掉一条真实链路）|
| aop | **1** | **真需刷**（命中 `src/consumer/mod.rs`；新增 `FocusLiveConsumer` 注册 ⇒ 业务消费者 12 → **13 类**、`register_consumer` 18 → **19 处**、Sync 8 → **9**。这三个数是本图的核心口径，属于「不变就是写错」）|
| frontend | **4** | **真需刷**（命中 `pages/workspace/mod.rs`、`pages/message/chat.rs`、`build.rs`、`frontend/src/router.rs`；新增 `pages/workspace/live_center.rs` 专注浮层实时中心与 `hooks/use_event_source.rs`，是页面树与数据来源两层的新结构）|
| task-project | 6 | 不刷（命中三消费者 + `workspace/mod.rs` + `router.rs` + `think_loop.rs`；本批对任务域只是路由注册与消费者内部实现，六态状态机 / 验收闭环 / DAG 唤醒一条没变）|
| memory / tools | 2 / 3 | 不刷（memory 命中 `hr/agent/mod.rs` 与 `think_loop.rs`，四层记忆结构与两条 JSONL 未变；tools 命中 `tool_exec.rs` / `dao/tool_call/impl.rs` / `think_loop.rs`，本批只是工具开始事件外发，三层调用与授权链未变）|
| a2a / architecture / data-model / infra / ontology / org-federation / search / stats / testing / tool-context | 0~2 | 不需更（architecture 命中 `consumer/mod.rs` + `router.rs` 属机械适配；org-federation 只有 `router.rs` 一行；stats 只有 `task_event_consumer.rs` 话题名改点；其余交集为空）|

**三张改动摘要**：

- **think-path**：`revision` → `44dc3e33`；`subtitle` 尾部补「→ 专注浮层实时 SSE」；新增组件 `live`「专注浮层实时通道」（`type: messagebus`，sources `src/consumer/focus_live_consumer.rs` + `src/pkg/focus_live.rs`）；新增连线 `tp-live`（think_path → live，「骨架事件观察者」）；新增第 13 张卡「专注浮层：实时思考图（2026-11-24 新增）」7 条。组件 16 → **17**、连线 16 → **17**、卡片 12 → **13**、视图 4（未变）。
- **aop**：`revision` → `44dc3e33`；`subtitle` 由「12 类业务消费者（18 处注册 / 8 Sync + 10 Async）」改为 **「13 类业务消费者（19 处注册 / 9 Sync + 10 Async）」**，第 5 张卡 4 条 items 同步。组件 / 连线 / 卡片数不变（14 / 14 / 5）。
- **frontend**：`revision` → `44dc3e33`；`subtitle` 补「SSE 生命周期收进 use_event_source，build.rs 把 docs 与静态资源打进 dist」；新增组件 `livepage`「专注浮层实时中心」（sources `pages/workspace/live_center.rs` + `hooks/use_event_source.rs`）；新增连线 `workbench-live`（workbench → livepage，「专注态右栏」）；`build` 卡补 Tailwind `@source` 扫 Rust 源码一条；新增第 6 张卡「专注浮层实时中心（2026-11-24 新增）」6 条。组件 16 → **17**、连线 16 → **17**、卡片 5 → **6**、视图 3（未变）。

**几何收敛（本轮的真实取舍，必须说明）**：

`live` 与 `livepage` 各有两条真实链路，但**图上只画一条**：

| 图 | 画进画布的边 | 只在卡片叙述的边 | 实测代价 |
|---|---|---|---|
| think-path | `tp-live`（think_path → live） | `round-live`（think_round → live，轮次输出）、`live-fe`（live → frontend，SSE 推送） | 画三条：**5 交叉 / 3 超限弯道**；只画 `tp-live` 且 `live` 落 `[940,240]`：**0 交叉 / 0 超限弯道** |
| frontend | `workbench-live`（workbench → livepage） | `live-api`（livepage → api，EventSource/SSE） | 画两条：**2 交叉 / 3 超限弯道**；只画 `workbench-live` 且 `livepage` 落 `[195,70]`：**1 交叉 / 2 超限弯道**（该 1 交叉 2 弯道全部为**既有** `pages-hr` / `pages-docs` / `workbench_api`，与本次新增无关，即**与基线持平**）|

取舍理由：这三条被略去的边所表达的语义（轮次输出、SSE 推送、前端拉流）**已完整写在各自卡片里**，而画进画布会把 5 条既有链路压成交叉——按「门禁表达的是这个画布容不下这个粒度，回应方式是降粒度不是放宽门禁」，这里选择**降线条粒度、保语义在卡**，而不是把交叉留在图上或调高阈值。think-path 的 0/0 尤其重要：该图在 2026-11-21 视觉专项里刚从 14 交叉做到 0 交叉，本轮不能把它退回去。

**声明值当场实测（2026-11-24 08:2x，HEAD `44dc3e33`）**：

| 声明项 | 实测 |
|---|---|
| `register_consumer` 调用处（`src/consumer/mod.rs`） | **19** |
| 含 `ConsumeMode` 的消费者文件 | **19** |
| Sync / Async 分布 | **9 / 10**（Sync 新增 `focus_live_consumer.rs`）|
| AOP 业务消费者类别数 | **13**（新增专注浮层实时通道）|

**门禁（串行单进程，`ARCHIFY_HOME=/Users/aman/Technology/archify/archify`）**：

| 图 | validate | finalize --browser-check | check | 产物字节 | 视觉度量（交叉 / 超限弯道） |
|---|---|---|---|---|---|
| think-path | **0**（9 checks） | **0**（四道全 pass，diagnostics=0） | **0** | **877,230** | **0 / 0** |
| aop | **0**（9 checks） | **0**（四道全 pass，diagnostics=0） | **0** | **857,741** | **0 / 0** |
| frontend | **0**（9 checks） | **0**（四道全 pass，diagnostics=0） | **0** | **867,001** | 1 / 2（与基线持平） |

三张 `meta.repository.revision` 统一 = `44dc3e3393500526b84b06a20870acfc5c31ade3`（本批已推送分支 tip，非孤儿锚点）；`referenceCount` 分别 22 / 14 / 19，证据路径 MISSING = **0**。`docs/diagrams/*.delivery.json` 实测 **0**（生成回执未入仓）。

**入口三处核对**：`docs/index.html`（aop 卡「7 类」→ 13 类、「18 处注册」→ 19 处、模块表「12 类消费者」→ 13 类；think-path / frontend 两处 desc 各补实时能力）、`docs/ARCHITECTURE.md`（aop 专题行数字）、本文件清单三行，逐处 `count == 1` 断言通过后替换，只命中应改那一处。

**未做人眼视觉复核**：以上交叉/弯道数是 archify 的自动几何度量，`visualReview` 为 `not-requested`。四道门禁全 pass 只说明「几何与结构不违规」，是否真的好看仍需人眼确认。


### 2026-11-26 新增 1 张专题图：schedule（日程与定时调度，revision → `e154dce2`）

**这一节是「新增」不是「重渲染」** —— 本批第一次为日程/定时调度单独立图。

**求交基数**：`git diff --name-only c46cfc0e..HEAD`（本批 6 笔，49 条路径，落盘实测）× 各图 `archify-source-evidence-data` 的 `nodes{}` 展开路径。

| 图 | sources 数 | touched（对 49） | touched（对 PR 全量 195） | 判定 |
|---|---|---|---|---|
| ai-orz-schedule.html | — | — | — | **本次新建**（原 17 张里无任何一张覆盖日程/调度域） |
| ai-orz-stats.html | 14 | 4 | 5 | touched 最高，但**不刷**：命中的是统计框架自身的消费者文件（`aop_stats_hook.rs` / `think_round_stats_consumer.rs` / `tool_exec_stats_consumer.rs` / `collector.rs`），本批对它们只做了 `global_stats` 单例退场后的接线调整，**图所描述的「事件→消费→四类指标落库」抽象层一条未变**；且 `TriggerExecEvent` 尚不在该图四类指标口径内 |
| ai-orz-aop.html | 13 | 1 | 3 | 不刷：唯一命中 `aop_stats_hook.rs` 属统计域接线，AOP 图的「六 Trait / Registry / 消费者清单 / tick 生产者」未变 |
| ai-orz-architecture.html | 17 | 3 | 5 | 不刷：`storage/mod.rs` + `router.rs` + `dao/mod.rs` 命中属**机械适配**（路由注册与模块挂载），总图的容器清单与四层调用关系未变 |
| ai-orz-frontend.html | 19 | 2 | 7 | 不刷：命中 `pages/mod.rs` + `router.rs`（页面注册）属机械适配；新增的两个页面文件（`trigger_detail.rs` / `trigger_form_fields.rs`）**不在该图 sources 里**，因为该图讲的是应用骨架与既有页面模块，日程管理页作为一组已在 schedule 图内展开 |
| ai-orz-infra.html | 17 | 1 | 2 | 不刷：命中 `dao/mod.rs` 属机械适配。**另记一条既有腐坏**：该图组件 `cron` 的 evidence 指向 `src/pkg/cron.rs`，该路径已在本批之前的 rename 中迁到 `common/src/schedule/cron.rs` ⇒ 图内证据路径 MISSING=1。**本轮不在授权范围（用户只问日程相关是否需要补图），未刷，如实登记** |
| ai-orz-org-federation.html | 16 | 1 | 2 | 不刷：命中 `router.rs` 属路由注册 |
| ai-orz-task-project.html | 23 | 2 | 7 | 不刷：命中 `scheduler.rs`（触发器调度，不是任务 DAG 调度）+ `router.rs`；六态状态机 / 验收闭环 / DAG 未变 |
| ai-orz-think-path.html | 22 | 1 | 11 | 不刷：命中 `think_round_stats_consumer.rs` 属统计接线 |
| 其余 8 张（a2a / data-model / memory / messaging / ontology / search / testing / tool-context / tools） | — | 0 | 0~4 | 本批 49 条路径与 sources 交集为空 |

**为什么判定「需要补」而不是「已被覆盖」**：

1. 17 张图里**没有一张**以日程/定时调度为主题；含 `cron`/`schedul`/`trigger` 字样的 evidence 只有 4 张，且都是**旁支**——aop 的 `src/producer/cron_trigger.rs`（生产者侧兜底 tick）、infra 的 `src/pkg/cron.rs`（已迁走的旧路径）、stats 的 `pkg/aop/core/scheduler.rs`（AOP 自己的 worker 调度器，不是业务定时器）、task-project 的 `consumer/scheduler.rs`（作为任务域的一个消费者被画，没展开它的内部结构）。
2. 本批 6 笔里有 4 笔直接改日程域，且带来**现有图覆盖不了的结构**：
   - `cron_triggers` 从「一张带 CHECK 的表」变成「四组顶层参数」（When / Who / What / How）——这是新**数据形状**；
   - `common/schedule/` 是新的**纯计算层**（与 DB 隔离）；
   - 新增 **DuckDB 执行留痕表** `trigger_exec_events` 与它的查询 DAO/API——这是新**存储面 + 新读链路**，且与既有 `cron_triggers.total_runs` 是语义不同的两张账；
   - 管理端新增**详情页 + 按需展开编辑区**，列表侧把筛选与分页**下沉到数据端**——这是新**前端结构 + 新查询口径**。
   
   以上四条任一都不是「给既有图改一行数字」能表达的，四条合起来就是一张新图的边界。

**这张图的边界（写清避免下次误用）**：讲「日程/触发器这条链路」，不讲 AOP 框架本身（归 aop）、不讲 Stats 框架的四类指标（归 stats）、不讲任务状态机与 DAG（归 task-project）。三处交叉点在卡片里一句话带过并指向对应专题图。

**本张规格**：16 组件 / 15 连线 / 6 卡片 / 3 视图（配置写入 · 触发与留痕 · 管理端回读）；
`revision` = `e154dce2`（本批已推送分支 tip，非孤儿锚点），`referenceCount` = 17，证据路径 MISSING = **0**；
产物 **863,994 B**，sha256 前 16 = `1917880782208fcf`。

**图门禁（四道，串行）**：

| 门禁 | exit | 结果 |
|---|---|---|
| `validate architecture` | **0** | 9 artifact checks；composition showcase 0 error / 0 warning |
| `finalize architecture --browser-check` | **0** | gates = validate/deliver/check/browser-check 全 pass，diagnostics = 0 |
| `check` | **0** | composition status = pass，errors 0 / warnings 0 |
| 入口三处 grep | **3 处各 1** | `docs/index.html` 新增专题卡 1 处 / `docs/ARCHITECTURE.md` 顶部清单 + 专题表各 1 处 / 本文件清单 1 行 |

几何度量（`check --json` 的 composition.metrics 实测）：`properCrossings = 0` / `resolvedCrossovers = 0` / `maxBends = 3` / `routesOverSuggestedBends = 1`（唯一一条 `duckdb → stats_dao` 的竖向短距回折，`stretch=1.34` 仍在建议上限 1.35 内）/ `routesOverSuggestedStretch = 0` / `arrowheadCollisions = 0` / `labelRouteClearanceIssues = 0` / `desktopReadabilityIssues = 0`。

**过程中被门禁挡回的两次（如实记）**：① 首版画布宽 1230px，`composition/desktop-readability` 要求 ≤1193px ⇒ **降粒度压列距**（不是放宽阈值）；② `cards[].dot` 用了 `sky`，schema 枚举只允许 `cyan/emerald/violet/amber/rose/orange/slate` ⇒ 改 `cyan`。两次都是「改候选稿」，没有改门禁。

**未做人眼视觉复核**：以上交叉/弯道数是 archify 的自动几何度量。四道门禁全 pass 只说明「几何与结构不违规」，是否真的好看仍需人眼确认。


### 2026-11-27 增量同步（1 张重渲染：task-project，revision → `f5dd6208`）

**起因**：AMan 本地批次（1 笔 commit `f5dd6208`「refactor(task): 依赖就绪判定下沉 project domain，创建时按 DAG 就绪派发」）把 DAG 依赖就绪判定收敛为单一口径，并改了创建派发时机与补发去重粒度。8 个改动文件全在 `src/`，其中 3 条正是本图的 evidence 路径。

**touched 求交（`archify-source-evidence-data` 的 `nodes{}` × 本批 8 条 diff 路径，18 张全量现算）**

| 图 | evidence 数 | touched | 命中路径 | 判定 |
|---|---|---|---|---|
| task-project | 23 | **3** | `src/consumer/task_event_consumer.rs`、`src/service/domain/project/mod.rs`、`src/service/domain/project/task.rs` | **真需刷** |
| messaging | 21 | 2 | `src/service/dal/message.rs`、`src/service/domain/message/mod.rs` | 不刷（见下） |
| stats | 14 | 1 | `src/consumer/task_event_consumer.rs` | 不刷（见下） |
| 其余 15 张（a2a / aop / architecture / data-model / frontend / infra / memory / ontology / org-federation / schedule / search / testing / think-path / tool-context / tools） | — | **0** | — | 不刷（交集为空） |

- **task-project 真需刷**：图上 `consumer`（TaskEventConsumer · 「依赖就绪补发」）、`taskdomain`（任务 Domain）、`projectdomain`（项目 Domain）三个组件都以本批命中路径为 source，且本批改变的正是它们承载的机制——「全部前置 Completed 才算就绪」这条规则从两处各写一份收敛为 `DependencyReadiness` 单一口径（pending/stale 分箱），创建时未就绪**不再落派单消息**改由补发，补发去重粒度从 Agent 收紧到任务。图里「DAG 决定谁先跑」卡片原文写的是旧口径三条，不刷就会让读者按旧规则理解派发时机。
- **messaging 不刷**：两条命中（`dal/message.rs`、`domain/message/mod.rs`）改动仅为 `has_unfinished_message_for_agent` → `has_unfinished_message_for_task` 的**签名与查询条件替换**（`to_id`+`to_role` → `task_id`）。这是消息 DAL 层的一个去重判据改参数，messaging 图承载的是「渠道入站 → 路由 → 编排 → 附件/引用 → 出站」的链路形状与组件划分，**一条组件与连线都没变**；把「某个 DAO 方法查哪个字段」画进消息链路图等于把实现细节当机制。
- **stats 不刷**：唯一命中 `src/consumer/task_event_consumer.rs` 在图里是 `TaskEvent`（任务事件）组件，本批改的是它内部后继补发的就绪判定与去重，**统计事件采集口径（`StatsEvent` 结构、五个 tag 维度）一字未动**。

**候选稿改动**（母本复用 `work/diagrams-sync-r29/task-project/candidate.json`，改字段重编译，未从 HTML 逆向）

1. `meta.repository.revision` → `f5dd6208724a7b917d8e40f0664558bf3bb2aca3`
2. `meta.subtitle`：DAG 段补「依赖就绪判定下沉 project domain，创建/门闩/补发共用同一口径」
3. 卡片「DAG 决定谁先跑」items 3→**4**：新增 `DependencyReadiness` 分箱（pending 含查不到 / stale＝撤销·归档的死锁信号）；原第 2 条「唤醒前先过 wake_gate_policy」保留；把「补发」那条改写为「创建时前置未就绪不落派单消息，由 TaskEventConsumer 在最后一个前置 Completed 时补发」；新增「补发去重粒度是任务而非 Agent，避免同一 Agent 多任务时被误判已派发而饿死」
4. `consumer` 组件副标补「（按任务去重）」；`taskdomain` 副标由「六态状态机 + progress」改为「六态状态机 + 依赖就绪判定」
5. `views[id=dag].note` 同步为新口径

组件 22 / 连线 28 / 卡片 8 均**不变**（本批是判定口径收敛，不是新增结构）。

**四道门禁（逐张现测，exit code 与字节）**

| 门禁 | exit | 证据 |
|---|---|---|
| `archify validate architecture --quality showcase --repo-root .` | **0** | `9 artifact checks; composition showcase: 0 errors, 0 warnings` |
| `archify finalize ... --browser-check --out-dir review-1` | **0** | `gates validate:pass deliver:pass check:pass browser-check:pass` |
| `archify check` | **0** | 9 项全 `ok: true`（single_svg / finite_svg / orthogonal_arrows / label_route_clearance / relationships_crossings / relationship_corridors / container_border_runs / route_rhythm / legend_clearance） |

产物：**886,072 B**，sha256 前 16 位 `4a9e0cb58c32516a`（旧图 885,570 B / `5217d2487ddda961`）。
`*.delivery.json` 未入仓（仓内 `docs/diagrams/*.delivery.json` 计数 **0**）。

**入口三处同步**（每处 `grep -c` 断言 = 1，只命中应改那一处）
- `docs/index.html`：专题子图 desc「DAG 与唤醒」→「DAG 依赖就绪判定与补发」
- `docs/ARCHITECTURE.md` 两处：文件清单行「六态状态机 / 验收闭环 / DAG / 制品」→「… / DAG 依赖就绪判定 / 制品」；导航表「DAG 唤醒」→「DAG 唤醒（依赖就绪判定下沉 project domain，创建/门闩/补发共用同一口径）」
- 本 README 图清单行：DAG 段补 `DependencyReadiness` 单一口径一句话

**声明值当场实测（未变亦写实测未变）**
- `src/service/domain/project/task.rs` `classify_dependencies` 新入口 = **1 处**；`DependencyReadiness` 定义与 `classify`/`all_ready` 在 `src/service/domain/project/mod.rs`
- 代码侧 `has_unfinished_message_for_agent` 全仓残留 = **0**（已全部改名，`grep -rn` 实测 0 命中）
- 本批 `git diff --shortstat origin/main...HEAD` = **8 files changed, 235 insertions(+), 93 deletions(-)**（rename-aware 与 `--no-renames` 同值）
- 18 张图总数、各图 evidence 数与 `referenceCount` 均未变

**如实声明**：本次重渲染未做人眼视觉复核（`finalize` 输出 `perceptual visual review not-requested`；四道门禁的结构化检查全 pass 不等于人眼观感合格）。

### 2026-11-28 增量同步（2 张重渲染：schedule / aop，revision → `97a38b30`）

本轮改动主题＝**日程派发从 60s 轮询改事件驱动 + 通用优先级队列基建下沉**，两张图的抽象层都发生了实质变化，故重渲染；其余 16 张求交为 0 或仅机械适配，判不刷新。

**求交矩阵（本批 25 路径 × 各图 `components[].sources`）**

| 图 | 判定 | 依据 |
|---|---|---|
| ai-orz-schedule | **刷新** | 新增组件 `CronDispatchQueue`（`src/producer/cron_dispatch_queue.rs`）+ 2 条连线 + 第 7 张卡「派发队列与时间基准」 |
| ai-orz-aop | **刷新** | 消费者口径由 13 类 / 19 处 / 9 Sync 变为 **14 类 / 20 处 / 10 Sync**（`src/producer/cron_trigger.rs` 同实例兼作 `schedule.changed` 的 Sync 消费者）+ 第 6 张卡「队列基建下沉（pkg/priority_queue）」 |
| 其余 16 张 | 不刷 | `pkg/priority_queue.rs` 是 pkg 内部基建，不改变任何专题图的抽象层；`common/schedule/occurrence.rs` 的 2/1 改动是纯注释级 |

**两张图的实测指标**

| 图 | 结构 | 字节 | sha256 前 16 | 几何 |
|---|---|---|---|---|
| ai-orz-schedule | 17 组件 / 16 连线 / 7 卡片 / 3 视图 | 867,763 | `7cf9d8ef7fa28e17` | `maxBends=3`，唯一超建议弯道 `duckdb→stats_dao`（stretch 1.34 ≤ 1.35） |
| ai-orz-aop | 14 组件 / 14 连线 / 6 卡片 / 3 视图 | 858,849 | `8f97ccdce7e04717` | 无 `visualReviewRecommendation`（0 交叉 / 0 超限弯道） |

**AOP 消费者口径（本轮实测，含口径说明）**
- `src/consumer/mod.rs` 内 `.register_consumer(` = **19 处**；含 `ConsumeMode` 的消费者文件 = **19 个**（Sync 9 / Async 10）
- `src/producer/mod.rs` 另有 **1 处** `.register_consumer(cron)` —— `CronTriggerProducer` 同实例兼作 `schedule.changed` 的 **Sync** 消费者
- ⇒ 全仓注册点合计 **20 处**，Sync **10** / Async **10**；**「类」按 14 计**（13 类业务消费者 + cron_dispatch）
- 判据：报消费者规模时必须显式说明数的是「类」还是「处」，两个数不可互相替代

**时间基准口径（本轮新增）**
- `mark_executed` 拆 `fired_at` / `finished_at`：**时刻型（Once / Cron）按 `fired_at`** 推进规则点，**Interval 按 `finished_at`** 推进（跑完再等 N，执行耗时不吃掉空档）
- `last_run_at` 恒记 `fired_at`，保持「上次触发」语义

**如实声明**
- 本次两张图均未做人眼视觉复核（`finalize` 输出 `visualReview: not-requested`）；四道门禁的结构化检查全 pass 不等于人眼观感合格
- `schedule` 图有一处 `routesOverSuggestedBends=1`（`duckdb → stats_dao`，3 弯道 / stretch 1.34），在阈值内但非零，如实记录

### 2026-11-29 增量同步（2 张重渲染：search / memory，revision → `14c00991`）

**判定基数**：PR 全量已提交 85 条 ∪ 未提交 31 条 ∪ 未跟踪 0 条 = **115 条**（`git diff --name-only origin/main...HEAD` / `git diff --name-only HEAD` / `git ls-files --others --exclude-standard` 三源并集）。每轮重判全部 18 张图，不继承上一轮结论。

**touched 矩阵（只列 >0）**：

| 图 | touched | 命中 | 判定 |
|---|---|---|---|
| ai-orz-think-path | 9 | `builder/default.rs`、`awakening.rs`、`graph_runtime.rs`、`inbox*.rs`、`legacy_awaken/context.rs`、`think_loop.rs`、`think_round/runner.rs` | 不刷：命中全部落在既有组件的证据面上，本批只改了沉淀提示词文本与测试，未改变「唤醒 → 小脑 → 轮次 → 轨迹」的拓扑与职责；图内无沉淀分层语义，属承载域之外的细节 |
| ai-orz-schedule | 6 | `occurrence.rs`、`consumer/scheduler.rs`、`producer/cron_*`、`dal/cron_trigger.rs`、`dao/cron_trigger/sqlite.rs` | 不刷：这些路径属 PR 前段（已刷过 revision `97a38b30`），本批零改动 |
| ai-orz-messaging | 5 | `chat.rs`、`dal/message.rs`、`dao/message/mod.rs`、`domain/message/mod.rs`、`awakening.rs` | 不刷：`dal/message.rs` 的改动是排序口径收敛（`merge_search_results` 改用统一融合分），属于检索排序的实现细节，不改变「入站归一化 → 路由 → 过滤 → Domain → DAL/DAO → SSE」这条链路；前端 `chat.rs` 属承载域错配 |
| ai-orz-frontend | 4 | `hr/agent_detail.rs`、`message/chat.rs`、`workspace/live_center.rs`、`workspace/mod.rs` | 不刷：本批前端只有 `knowledge_graph.rs` 一处 `topic: None` 补齐字段（机械适配：调用参数字段新增），四个命中路径均属 PR 前段已刷内容 |
| ai-orz-search | 4 | `recommend_seed_nodes.rs`、`dao/memory/mod.rs`、`dao/memory/sqlite/knowledge.rs`、`dao/memory/sqlite/mod.rs` | **真需刷**：命中含本图主语组件 `seed`（种子推荐入口签名 + 响应契约变化）与 `kn` / `rel`（DAO 新增度数聚合与种子边裁剪），且本批新增「融合排序唯一入口」这一跨八个检索面的机制，原图 4 张卡完全未覆盖 |
| ai-orz-memory | 3 | `dal/memory/search.rs`、`dao/memory/sqlite/knowledge.rs`、`think_loop.rs` | **真需刷**：`search` 组件从「三路召回后各自排序」变为「统一融合分排序」，且沉淀语义由两层扩为三层（图谱 / 技能 / Soul），原「睡眠沉淀」卡仍是旧的两层口径 |
| ai-orz-architecture | 3 | `producer/mod.rs`、`dao/cortex/native/mod.rs`、`awakening.rs` | 不刷：容器级总览的组件副标是「Consumer / Producer」，三处命中均在本图抽象层之下（生产/消费注册行、视觉降级守卫、唤醒入口），三者的分类口径由 aop / tools 图承载 |
| ai-orz-task-project | 3 | `workspace/mod.rs`、`consumer/scheduler.rs`、`think_loop.rs` | 不刷：`think_loop.rs` 是本批未触及的 PR 前段路径，另两处分别属承载域错配与 2 行注释 |
| ai-orz-aop | 2 | `producer/cron_dispatch_queue.rs`、`producer/cron_trigger.rs` | 不刷：同 schedule，两处均为 PR 前段已刷（revision `97a38b30`），本批零改动 |
| ai-orz-tools | 1 | `think_loop.rs` | 不刷：机械适配（形参合并级路径），工具的注册与调用语义未变 |
| 其余 8 张 | 0 | — | 领域理由：a2a / data-model / ontology / org-federation / stats / testing / tool-context 本批零命中；infra 命中的 `src/pkg/cron.rs` 在当前 HEAD 已不存在（**既有腐坏**，非本批引入：该文件在 `origin/main` 时点亦不存在，属更早批次的 rename/删除未同步），单独记录、本轮不扩范围修 |

**两张重渲染的改动**：

- `ai-orz-search`：`seed` 组件语义从「按连接度推荐」扩展为「topic 融合检索 + 度数补齐」，新增第 6 张卡「融合排序与种子推荐」。结构不变（15 组件 / 15 连线 / 6 卡 / 3 视图），revision `b5eac4ee → 14c00991`。
- `ai-orz-memory`：「睡眠沉淀」卡改写为三层归位（图谱 / 技能 / Soul，含判据一句话与晋升顺序、`update_agent` 的 soul 字段护栏）；「溯源链」卡补一条「排序只看 `fused_score`」；`search` / `settle` 两个组件副标同步。结构不变（13 组件 / 16 连线 / 5 卡 / 3 视图），revision `b5eac4ee → 14c00991`。

**门禁与产物**：

| 图 | validate | finalize(--browser-check) | check | 产物 | sha256 前 16 |
|---|---|---|---|---|---|
| search | exit 0 | exit 0（四道全 pass，diagnostics 0） | exit 0 | 860,936 B | `615e177655b478f6` |
| memory | exit 0 | exit 0（四道全 pass，diagnostics 0） | exit 0 | 860,243 B | `9f287b023b510ba6` |

几何指标（`check --json` 的 `composition.metrics`）：

- search：`properCrossings=0 / resolvedCrossovers=0 / maxBends=2 / routesOverSuggestedBends=0 / maxStretch=1.0 / minSegmentPx=24 / desktopReadabilityIssues=0 / minProjectedNodeTextPx=7.5` —— 与改造前基线逐项持平。
- memory：同上逐项持平（`minSegmentPx=73`）。

过程中出现并已修正的两处工艺问题（如实记录）：①首版 search 候选稿复用了 r13 母本，其组件副标已被后续批次改写，重新编译后 `maxBends` 从 2 涨到 4、`routesOverSuggestedBends` 4、`maxStretch` 1.318 —— 判定为母本错配而非门禁问题，改用 r28 已重排母本（`FINAL.json`，与仓内 HTML 同源）后几何回到基线；②新卡 `dot` 取值 `rank` 不在枚举内，被 `schema/enum` 拒，改为 `violet`。两条都不是放宽门禁，是按门禁提示修正输入。

`docs/diagrams/*.json` 实测 **0**（`*.delivery.json` 收据未入仓）。入口三处已同步：`docs/index.html`（memory / search 两张 desc）、`docs/ARCHITECTURE.md`（图清单两行）、本文件（清单两行 + 本节）。

**未做人眼视觉复核**（`visualReview=not-requested`），几何指标与门禁结果为唯一依据。

## 五、维护约定

1. 新增图前先判断抽象层级；同层级才允许并列。
2. 图内文字用中文，代码锚点用仓库相对路径（不放行号）。
3. 改动后跑 `./scripts/check.sh docs-lint`（只扫 Markdown，不会校验 HTML，但会拦住绝对路径与旧式行号引用）。
4. 生成回执（`*.delivery.json`）不提交，只保留最终 HTML。

### 2026-11-28 增量同步（2 张重渲染，revision → `6dbf2dca`）

本轮 PR 追加 5 笔代码 + 1 笔文档，剔除提交前 39 条 + 本批 17 条 = **终态 52 条**为判图基数（命令：`git diff --name-only origin/main...HEAD | wc -l` 得 39，`git status --porcelain` 得 17）。逐图取 `archify-source-evidence-data` 的 `nodes{}` 路径集与之求交：

| 图 | 图内路径数 | touched | 判定 |
|---|---:|---:|---|
| ai-orz-schedule.html | 19 | 6 | 不刷：6 条命中全部来自**已在 PR 前序笔次交付**并已重渲染过的日程事件驱动改造（本轮零改动），本轮无新变化 |
| ai-orz-frontend.html | 19 | 3 | **真需刷**：命中 `chat.rs`（+630/−921，抽出 5 个子组件）、`agent_detail.rs`（+34/−114，发送入口整个移除）、`workspace/mod.rs`（+16/−7）。三者都是该图主语组件本人，本批重写了其行为/删除了其能力入口 ⇒ 必刷（此为 2026-11-28 首轮误判「机械适配」的纠正） |
| ai-orz-aop.html | 14 | 2 | 不刷：命中的 `cron_dispatch_queue.rs` / `cron_trigger.rs` 同样来自前序笔次已刷；本轮的队列退避改动落在 `src/pkg/aop/queue/` 与 `src/pkg/priority_queue.rs`，**不在该图 sources 里**（该图讲消费者拓扑，不画重试退避内部机制） |
| ai-orz-think-path.html | 22 | 2 | **真需刷**：`inbox.rs` 与 `poll_node.rs` 是本批核心改动——废除 5 分钟时间窗、接入小脑语义多选判据、新增 `judged_ids` 下推。该图原卡片仍写「5 分钟窗口」，属「覆盖了但说错了」 |
| ai-orz-task-project.html | 23 | 2 | 不刷：`workspace/mod.rs` 与 `scheduler.rs` 的命中的抽象层与本图（任务项目状态机/DAG）不符，属承载域错配 |
| ai-orz-architecture.html | 17 | 1 | 不刷：`src/producer/mod.rs` 只命中容器级总览组件的 sources，本批未改该文件的 producer 注册形态，抽象层未变 |
| ai-orz-messaging.html | 21 | 2 | 不刷：`chat.rs` 是前端页面壳，与后端消息链路（渠道归一化→路由→DAL/DAO→SSE）抽象层不符；`dao/message/mod.rs` 本批新增 `exclude_ids` 字段与 SQL 拼接，属消息查询过滤器扩展，不改变 messaging 图所画的渠道与投递主链路 |
| 其余 11 张 | — | 0 | 不刷：a2a / data-model / infra / memory / ontology / org-federation / search / stats / testing / tool-context / tools，本批零命中 |

**2 张重渲染摘要**

| 图 | 结构 | 字节 | sha256 前 16 | 几何度量 |
|---|---|---:|---|---|
| ai-orz-think-path.html | 17 组件 / 17 连线 / 13 卡片 | 877,963 | `336f9638961af844` | `maxBends=2`、`properCrossings=0`、`ambiguousCorridors=0`、`routesOverSuggestedBends=0`、`minSegmentPx=60` |
| ai-orz-frontend.html | 17 组件 / 17 连线 / **7 卡片**（+1） | 868,433 | `f997a8abe1088028` | `maxBends=3`、`resolvedCrossovers=1`、`routesOverSuggestedBends=2`、`minSegmentPx≥`基线 |

**frontend 第 7 张卡**「聊天输入区统一（2026-11-28 新增）」的内容：三处聊天输入收敛为单一 `ChatInputArea`、页面壳只建信号不读（抽出 `ChatSceneSignals` / `ChatAgentStatusBubble` / `ChatMessageRow` / `ChatMessageList` / `ChatProjectSidebar`）、订阅边界下沉到「谁读谁重渲染」、Agent 详情页下线独立输入框、工作台 `last_chat_ctx` 三元组变化才重载。新增该卡未触发 `composition/desktop-readability`。

**frontend 残留几何**：1 处交叉（`pages-hr` × `pages-docs`）与 2 处超建议弯道（`pages-hr` 3 弯/stretch 1.179、`workbench_api` 3 弯/stretch 1.128）**全部为既有路径**，与基线持平，本轮未引入新交叉。

**门禁**：两张图各自 `validate`（9 checks）→ `finalize --browser-check`（validate / deliver / check / browser-check 四道全 pass，diagnostics=0）→ `check`，全部 exit 0。`*.delivery.json` 与 `*.finalize*.json` 收据未入仓（`ls docs/diagrams/*.json` = 0）。

**已知局限**：本轮**未做人眼视觉复核**（`visualReview=not-requested`），几何指标全绿≠视觉可读；think-path 的 22 条证据路径、frontend 的 19 条均 MISSING=0。

### 2026-11-28 增量同步（第 3 批：think-path 1 张重渲染，revision → `404d746e`）

本批在途 PR #21 追加 2 笔提交（`404d746e` 代码笔 + `5b2aaaf3` 文档笔），判图基数按**合并后终态**取三源并集：`git diff --name-only origin/main...HEAD`（54）+ `git diff --name-only HEAD`（37）+ `git ls-files --others --exclude-standard`（4），去重后 **84 条**。

**touched 矩阵（18 张全量重判，逐张一句话理由）**

| 图 | 图内路径数 | 本批命中 | 判定 |
|---|---:|---:|---|
| ai-orz-think-path.html | 22 | 5 | **真需刷**：`inbox.rs`(+238/−84)、`poll_node.rs`(+205/−148)、`awakening.rs`(+133/−50)、`think_loop.rs`、`think_round/runner.rs` —— 主语组件本人被重写（两层判据 / 循环分批 / 预算总账 / GraphRuntime 注入），且新增图级运行总线组件 |
| ai-orz-architecture.html | 17 | 2 | 不刷：`llm` 组件命中 `dao/cortex/native/mod.rs`（新增 NoVisionGuardDao 包装）与 `runtime` 组件命中 `awakening.rs`。容器级总览的 `llm` sublabel 是「协议 × 厂商」，护栏包装不改变「谁调模型」这一层；`awakening` 的组网关系未变 |
| ai-orz-messaging.html | 21 | 3 | 不刷：`dao` 命中 `dao/message/mod.rs`（新增 `message_type_in` 过滤字段）、`domain` 命中 `domain/message/mod.rs`（文档注释）、`wake` 命中 `awakening.rs`。前两者是查询过滤器扩展，消息图画的渠道归一化→路由→DAL/DAO→SSE 主链路未变；`awakening.rs` 属唤醒侧，与该图承载域不符 |
| ai-orz-memory.html | 13 | 1 | 不刷：唯一命中 `think_loop.rs`，改动是把 `inbox`/`collected` 两个形参合并成 `runtime` 一个参数（机械适配：调用签名变更，不改变记忆链路的检索/写入语义） |
| ai-orz-tools.html | 15 | 1 | 不刷：同上，`think_loop.rs` 的签名合并，工具执行面（Auto/Manual/MCP）未变 |
| ai-orz-task-project.html | 23 | 1 | 不刷：同上，`think_loop.rs` 形参合并，与任务项目状态机/DAG 抽象层无关 |
| ai-orz-schedule.html | 19 | 0 | 不刷：本批零命中（日程事件驱动改造已在 PR 前序笔次交付并重渲染，见上一条记录） |
| ai-orz-aop.html | 14 | 0 | 不刷：本批零命中（队列退避改动落在 `pkg/aop/queue/`，不在该图 sources） |
| ai-orz-frontend.html | 19 | 0 | 不刷：本批零前端路径 |
| 其余 9 张 | — | 0 | 不刷：a2a / data-model / infra / ontology / org-federation / search / stats / testing / tool-context，本批零命中且 TBox 零变更 |

**重渲染摘要**

| 图 | 结构 | 字节 | sha256 前 16 | 几何度量 |
|---|---|---:|---|---|
| ai-orz-think-path.html | **18 组件（+1）/ 17 连线（不变）/ 14 卡片（+1）** | 881,801 | `5161b3390546b6bf` | `properCrossings=0`、`resolvedCrossovers=0`、`ambiguousCorridors=0`、`arrowheadCollisions=0`、`maxBends=2`、`routesOverSuggestedBends=0`、`maxStretch=1.0`、`minSegmentPx=60`、`desktopReadabilityIssues=0`、`minProjectedNodeTextPx=6.28`（**与基线逐项持平，零新增交叉/零超建议弯道**） |

**本张改了什么**

- 新增组件 `GraphRuntime 图级运行总线`（553 行 · 共享状态 + 锁中毒分级），**刻意不画调用/持有连线**：它是图内共享面的所有者、由 think_loop 构造并下发给各节点，画成一条边会被读成「运行时调用一跳」的拓扑边，属把容器关系当调用关系。语义改由第 14 张卡 + 组件 `sources`（`graph_runtime.rs` / `inbox.rs` / `legacy_awaken/context.rs`）承载。
- 组件 `inbox` 行数 422 → **576**、副标改「两层判据」并补 `inbox_intent_shift.rs` 证据路径（组件 sources 上限 3 条，故不再列 `poll_node.rs`，它已在卡片 1 第 1 条显式点明）；`think_loop` 副标 889 → **887 行**。
- 卡片 1 从「语义判据」升级为「两层判据：相关性 + 意图偏移」，并把 AMan 手改的五条语义（Mixed + 附件引用兼容、吸收只受 token 预算、≤10 条循环分批、小脑二选一、补充消息只传附件引用）与本批的口径总账（`remaining_inbox_tokens` / `MAX_COLLECT_BATCHES=8` / `MAX_ABSORPTIONS_PER_WAKE=3` / 5% = 10,000 token @200K）合成 8 条。
- 新增第 14 张卡「图级运行总线 GraphRuntime（2026-11-28 新增）」：站位、消除反向依赖、锁中毒分级、图内共享面 vs 出图即消费的边界。

**门禁（三次迭代的过程如实记录，不写成一次过）**：候选稿首版 `validate` 连挂两次（`schema/maxItems` sources 超 3 条、`schema/enum` 组件 type 非枚举值），第三次 `architecture/component-sublabel-overflow`（inbox 副标 188px > 172px）；改法都是**改候选稿降粒度**，未放宽任何阈值。几何上先试 `think_loop → graph_runtime` 一条 emphasis 边（引入 `maxBends=4` / `routesOverSuggestedBends=2` / `minSegmentPx=21`），再试 `graph_runtime → inbox` 一条（降为 `maxBends=3` / `routesOverSuggestedBends=1` / `stretch=1.207`），最终判「该关系不属拓扑边」**直接不画边**，几何回到与基线逐项持平。三次 `finalize` 分别用 `review-1` / `review-2` / `review-3` 三个新 `--out-dir`（沿用会撞 `viewer/evidence-path-conflict`）。终版 `validate`（9 checks）→ `finalize --browser-check`（validate / deliver / check / browser-check 四道全 pass、diagnostics=0）→ `check`，全部 exit 0。`docs/diagrams/*.json` = **0**（收据未入仓），图内 **25 条证据路径 / 18 个证据节点 / referenceCount=27 全部 MISSING=0**，`meta.repository.revision` = `404d746e`（已推送 commit，非孤儿锚点）。

**已知局限**：本轮**未做人眼视觉复核**（`visualReview=not-requested`），几何指标全绿≠视觉观感合格。

### 2026-11-28 增量同步（2 张重渲染，revision → `1220bd58`）

**判定口径**：`archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **PR 全量 diff 路径**（`{ git diff --name-only origin/main...HEAD; git diff --name-only HEAD; git ls-files --others --exclude-standard; } | sort -u`，**85 条**）求交。本批未提交改动 6 条仅用于切笔分组，**不用于判图**。

| 图 | touched | 本批命中 | 判定 |
|---|---|---|---|
| think-path | **8** | **1**（`graph_runtime.rs`） | **真需刷**（命中图的主语组件 `graph_runtime` 与 `think_loop`；本批把公开面登记做成测试期硬断言、副标声明值 553 行 → 610 行，且 `think_loop` sublabel 的「三层预算」现由 `declared_loops()` 推导）|
| frontend | **4** | **1**（`workspace/live_center.rs`） | **真需刷**（`livepage` 是「专注浮层实时中心」这一卡的主语组件，本批重写了它的文本渲染语义——思考正文/意图改 Markdown、工具详情保原文，属该组件自身行为变化，不是调用签名级机械适配）|
| architecture | 3 | 0 | 不刷（命中 `producer/mod.rs` / `cortex/native/mod.rs` / `awakening.rs` 三个 source，本批均未被本次两笔改动触及；`revision` 落后属历史笔次，逐图重判后语义层未变）|
| messaging | 4 | 0 | 不刷（`message/mod.rs`、`dao/message/mod.rs`、`awakening.rs`、`chat.rs` 四个 source 本批未动；`exclude_ids` 与 `message_type_in` 是上一轮 `d35b06da`/`404d746e` 的账，已在 PR 全量基数内被计入 touched，但该图承载的是「消息三身份 / 出站附件 / 入站过滤」层，查询参数扩列不改变该层结论）|
| task-project | 3 | 0 | 不刷（`workspace/mod.rs` / `scheduler.rs` / `think_loop.rs` 均非本批文件；项目/任务状态机与 DAG 未变）|
| schedule | 6 | 0 | 不刷（六条 source 全为 2026-11-28 凌晨 `97a38b30` 那笔的账，上一轮 `24a5beda` 已重渲染，`revision` 已覆盖）|
| aop | 2 | 0 | 不刷（同上，`97a38b30` 的账已被上一轮图纸笔覆盖）|
| memory / tools | 各 1 | 0 | 不刷（唯一命中 `think_loop.rs`，本批未动该文件；记忆四层与工具注册面未变）|
| a2a / data-model / infra / ontology / org-federation / search / stats / testing / tool-context | 0 | 0 | 不需更（sources 与 85 条全量路径交集为空）|

**既有腐坏（本轮新发现，未修，如实登记）**：`infra` 图的 `cron` 组件 source 指向 `src/pkg/cron.rs`，该文件**已不存在**（其余 17 张图 0 缺失）。它不在 85 条 diff 路径内，故非本批引入；按「不在本批范围不扩面」原则本轮不动，留作下一轮独立修复项。

**两张改动摘要**：

- **think-path**：`graph_runtime` 组件副标 `553 行 · 共享状态 + 锁中毒分级` → **`610 行 · 共享状态 + 锁中毒分级 + 公开面登记`**；「图级运行总线 GraphRuntime（2026-11-28 新增）」卡补第 5 条（30 个 `pub(crate)` 方法被 `graph_runtime_public_surface_is_registered` 逐字钉死）；「三层思考预算」卡补第 4 条（节点激活预算 = 1 + Σ 所在回环上限，由 `declared_loops()` 推导；回边未被声明回环覆盖时测试期失败）。组件 / 连线 / 视图数不变（18 / 20 / 5），卡片 14 不变。
- **frontend**：「专注浮层实时中心（2026-11-24 新增）」卡补第 7 条（文本渲染边界：思考正文与模型自述意图走 `MarkdownRenderer`，工具详情是结构化字段 + JSON 载荷故保原文，由 `LiveDetailText.markdown` 显式区分）。组件 / 连线 / 视图数不变（17 / 20 / 4），卡片 7 不变。几何残留与基线持平：`properCrossings=0`、`resolvedCrossovers=1`、`routesOverSuggestedBends=2`（`pages-hr` 1.179 / `workbench_api` 1.128），三条均属既有路径。

**门禁**（两张各四道，全部 exit 0）：`validate` pass（9 artifact checks, 0 errors 0 warnings）/ `finalize --browser-check` pass（`gates={validate:pass, deliver:pass, check:pass, browser-check:pass}`，`diagnostics=0`）/ `check` ok=true。
think-path 几何：`properCrossings=0 / maxBends=2 / routesOverSuggestedBends=0 / minSegmentPx=60 / minProjectedNodeTextPx=6.28`；产物 **882,517 B**，sha256 `eb4b17a0c1723101…`。
frontend 几何：`properCrossings=0 / resolvedCrossovers=1 / maxBends=3 / routesOverSuggestedBends=2 / minSegmentPx=24 / minProjectedNodeTextPx=7.5`；产物 **868,771 B**，sha256 `31c04e5fc22a955b…`。

**声明值当场实测**（HEAD `1220bd58`）：`graph_runtime.rs` 610 行；`GraphRuntime` 非测试段 `pub(crate)` 方法 **30 个**，与 `REGISTERED` 清单逐字相等（脚本比对 `EQUAL=True`）；`inbox.rs` 576 行。`docs/diagrams/*.json` 收据实测 **0** 个（未入仓）。

**未做人眼视觉复核**：本轮只跑自动化四道门禁 + 读回执几何指标，未在浏览器里逐张目视确认；`frontend` 图的 1 交叉 2 超建议弯道为既有结构，未做重排。

### 2026-11-29 增量同步（3 张重渲染：frontend / think-path / infra，revision → `d5929086`）

**判定口径**：`archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **PR 全量 diff 路径**（`git diff --name-only origin/main...HEAD` 119 ∪ `git diff --name-only HEAD` 8 ∪ `git ls-files --others --exclude-standard` 0，去重 **125 条**）求交；rename-aware 与 `--no-renames` 逐位同值（零 rename）。

| 图 | touched | 本批 | 判定 |
|---|---|---|---|
| frontend | 4 | **1**（`workspace/live_center.rs`） | **真需刷**：`livepage`（专注浮层实时中心）是该卡的主语组件，本批重写了它的展示语义——「一轮思考」快照从 `outputs: Vec` 改为单 `LiveOutput`（跟真实轮次走、`is_result` 防过程覆盖结果、标题行带思考强度）+ 意图识别 JSON 改走围栏代码块。属组件自身行为变化，不是机械适配 |
| think-path | 10 | **1**（`cortex/native/http.rs`） | **真需刷**：`cortex` 是「Cortex 慢思考」主语组件，本批在两条协议各补一条让思考可读的通道（Responses `summary:"auto"`、Chat `reasoning_content` 累积并合成展示项），并让 `ThinkOutputEvent` 带出 `thinking_intensity`；`cortex` 副标行数由旧值更新为实测 `4,045 行` |
| infra | 0 | 0 | **既有腐坏，修**：touched=0 但 `cron` 组件的 source 指向 `src/pkg/cron.rs`，该文件在当前 HEAD 与 `origin/main` 均不存在（`git cat-file -e` 双双失败；实际已迁至 `common/src/schedule/cron.rs`）。全 18 张图 278 条 evidence 路径体检，**唯一缺失就是这一条**。按「图里点名的东西不存在了」= 最硬需更信号处理，与 touched 计数无关 |
| architecture | 4 | **1**（`cortex/native/http.rs`） | 不刷：`llm` 组件是本批唯一命中，但它在本图是容器级总览的抽象层（sublabel「OpenAI 兼容 /chat」），本批改的是协议内部的可读思考通道与 Chat/Responses 双分支细节，不改变「谁调模型」这层结论。归属承载域是 think-path 图，已刷 |
| messaging | 5 | 0 | 不刷（`chat.rs` / `dal/message.rs` / `dao/message/mod.rs` / `domain/message/mod.rs` / `awakening.rs` 五个 source 均非本批文件；承载域是「渠道入站归一化 → 路由 → 入站过滤 → MessageDomain → SSE」，与本次专注浮层展示无关）|
| schedule | 6 | 0 | 不刷（六条 source 全为 `97a38b30` 那笔的账，已由 `24a5beda` 覆盖）|
| aop | 2 | 0 | 不刷（同上）|
| search | 4 | 0 | 不刷（四条 source 是 `14c00991` 那笔的账，已由对应图纸笔覆盖）|
| memory | 3 | 0 | 不刷（`think_loop.rs` 本批未动；记忆四层与检索排序口径未变）|
| task-project | 3 | 0 | 不刷（`workspace/mod.rs` / `scheduler.rs` / `think_loop.rs` 均非本批；项目/任务状态机与 DAG 未变，本批改的是专注浮层的展示层）|
| tools | 1 | 0 | 不刷（唯一命中 `think_loop.rs`，本批未动）|
| a2a / data-model / ontology / org-federation / stats / testing / tool-context | 0 | 0 | 不需更（sources 与 125 条全量路径交集为空）|

**三张改动摘要**：

- **frontend**：`livepage` 副标 → `live_center · SSE · 轮次+强度`；`pages` 副标口径当场实测更新：`72 个页面模块 · 45 条路由` → **`75 个页面模块 · 46 条路由`**（`find frontend/src/pages -name "*.rs" | wc -l` = 75；`pub enum Route` 变体 46 / `#[route(...)]` 标注 46）。「专注浮层实时中心」卡补 2 条（轮次推进 + 结果优先于过程 + 强度入标题行 + 意图 JSON 围栏）。组件 / 连线 / 视图数不变（17 / 17 / 3），卡片 7 不变。
- **think-path**：`cortex` 副标 `chat 回合 · 3,795 行` → **`chat+responses · 4,045 行`**（`find src/service/dao/cortex -name "*.rs" | xargs wc -l`）。「思考强度」卡补第 7 条（`thinking_intensity` 随输出事件下发，`#[serde(default)]` 保持兼容）；「专注浮层实时思考图」卡补第 8 条（思考结果不再空白的两个协议侧成因）。组件 / 连线 / 视图数不变（18 / 17 / 4），卡片 14 不变。
- **infra**：`cron` 组件 source `src/pkg/cron.rs`（**已不存在**）→ `common/src/schedule/cron.rs` + `common/src/schedule/occurrence.rs`；副标 `cron.rs` → `common/schedule · 解析 + 展开`；新增第 6 张卡说明下沉理由、失控扫描护栏与本次腐坏修正。组件 16 / 连线 14 / 视图 3 不变，卡片 5 → 6。

**门禁**（三张各四道，全部 exit 0）：`validate` pass（9 artifact checks，0 errors 0 warnings）/ `finalize --browser-check` pass（`ok=true`、`status=pass`、`diagnostics=0`）/ `check` ok=true。`finalize` 首轮用 `review-1`、改 revision 后重编译换 `review-2`（不复用旧目录）。

几何实测（`stages.check.receipt.composition.metrics`）：

| 图 | cross | proper | bendOver | maxBends | stretch | minSeg | labelClr | projPx |
|---|---|---|---|---|---|---|---|---|
| frontend | 1 | 0 | 2 | 3 | 1.179 | 24 | 20 | 7.5 |
| think-path | 0 | 0 | 0 | 2 | 1.00 | 60 | 21.1 | 6.28 |
| infra | 0 | 0 | 0 | 2 | 1.00 | 24 | 20 | 7.5 |

三张 `visualReviewRecommendation` 均为 **null**（连 advisory 都没有）。frontend 的 1 交叉 + 2 超建议弯道（`pages-hr` 1.179 / `workbench_api` 1.128）与上一轮基线逐项持平，属既有结构路径，本批未做重排。

产物：frontend **869,537 B** sha256 `b84ab11a6d85f1d9…`；think-path **883,644 B** sha256 `e32e92edde9b1102…`；infra **861,094 B** sha256 `5e71aabda1b1f75b…`。三张 revision 均指向**代码终笔** `d5929086`（图纸笔自身不再改代码树）。
**重编译记录（如实）**：本轮 finalize 跑了四轮 —— `review-1`（rev `7e901e42`）→ `review-2`（rev `58a6d287`，我提交后用户又补了 `is_result` 防覆盖与标题行合并小脑决策）→ `review-3`（rev `0c85e855`，用户把「展示不截断 / 落盘限长」分离）→ `review-4`（rev `980b7f0d`，**用户最终把落盘截断也取消**，`TRACE_TEXT_MAX_CHARS` 整条删除，展示与落盘统一保留完整文本，仅工具入参/结果预览仍限 500 字）。每轮换新 `--out-dir`，不复用旧目录；三张最终指标见上表。
第 4 轮之后 pre-push 的 clippy 报 1 处 `iter_overeager_cloned`（`reasoning_summaries` 里 `.cloned().filter()` 顺序），按「门禁红只改代码不放宽门禁」修为 `.filter().cloned()` 并 amend 进代码笔 ⇒ 代码终笔由 `980b7f0d` 变为 **`b8eb5851`**，因此三张图又重编译了一次（`review-5`）。
**代价如实记**：think_trace 每轮 reasoning / assistant_text 不再有 2,000 字符上限，单条轨迹行体积上界变为当轮模型输出长度；轨迹是列表扫描型数据（按 agent 分页 + 旁车索引 seek），单行变长会抬高单页字节数与解析成本——若后续观察到轨迹文件增长过快，应回到「落盘限长」而不是砍展示。
`docs/diagrams/*.json` 收据实测 **0**（未入仓）。

**未做人眼视觉复核**：本轮只跑自动化四道门禁 + 读回执几何指标，未在浏览器逐张目视确认。

### 2026-11-29 增量同步（第 2 批：think-path 1 张重渲染，revision → `e1471db3`）

**判定口径**：`archify-source-evidence-data` 的 `nodes{}` 引用路径清单 × **PR 全量 diff 路径**（`git diff --name-only origin/main...HEAD` 127 ∪ `git diff --name-only HEAD` 24 ∪ `git ls-files --others --exclude-standard` 0，去重 **138 条**）求交；rename-aware 与 `--no-renames` 逐位同值（零 rename）。

| 图 | touched | 本批 | 判定 |
|---|---|---|---|
| think-path | 14 | **7**（`inbox_relevance.rs` / `inbox.rs` / `think_trace.rs` / `think_trace_tests.rs` / `think_loop.rs` / `query_think_traces.rs` / `think_rounds_timeline.rs`） | **真需刷**：本批把「小脑判定全程留痕」落成机制（`ThinkTraceCerebellum.detail` + 统一构造器 + `inbox_relevance` 七个出口全覆盖），且把收件箱预算口径由「按条截断」改为「按批次边界判断」——两者都是本图卡片直接描述的那一层，`inbox` / `trace` / `handlers` 三个组件副标与两张既有卡的文案同时失效 |
| architecture | 5 | **1**（`think_trace.rs`） | 不刷：命中落在 `traces` 组件（`src/pkg/jsonl/writer.rs` + `think_trace.rs`），但本图该组件讲的是「轨迹走 JSONL 落盘」这层容器级结论；`think_trace.rs` 本批新增的是小脑判定留痕的**行内字段与构造器**，承载域是 think-path 的「小脑决策契约」卡，已刷 |
| memory | 3 | **1**（`think_loop.rs`） | 机械适配：`think_loop.rs` 本批只有 `ThinkTraceCerebellum::new(...)` 构造调用替换（字段填法逐字不变，`degraded` 由 `Option<String>` 改 `.as_deref()` 传参）。记忆四层与检索排序口径未变，把构造器替换画进记忆图等于把噪声当机制 |
| task-project | 3 | **1**（`think_loop.rs`） | 机械适配：同上，命中点只有留痕构造调用；项目/任务状态机与 DAG 派发未变 |
| tools | 1 | **1**（`think_loop.rs`） | 机械适配：同上，工具编排链路未变 |
| aop / frontend / infra / messaging / schedule / search | 2 / 4 / 1 / 5 / 6 / 4 | 0 | 不刷（六张的命中项全部是前几批的账：`cron_trigger.rs` / `cron_dispatch_queue.rs` / `chat.rs` / `agent_detail.rs` / `workspace/mod.rs` / `live_center.rs` / `occurrence.rs` / `scheduler.rs` / `message/*` / `awakening.rs` / `recommend_seed_nodes.rs` / `dao/memory/*`；本批零命中） |
| a2a / data-model / ontology / org-federation / stats / testing / tool-context | 0 | 0 | 不需更（sources 与 138 条全量路径交集为空） |

**think-path 改动摘要**：
- `inbox` 组件副标 `576 行 · 三挂点 poll · 两层判据` → **`547 行 · 三挂点 poll · 两层判据`**（`wc -l` 当场实测；`inbox_relevance` 由 319 → 474 行）
- `trace` 组件副标 `928 行` → **`980 行 · 两段式落盘 + 旁车索引 + 收尾守卫`**（`wc -l think_trace.rs` 实测）
- `think_loop` 组件副标 `887 行` → **`892 行 · 三层预算 + 运行总线`**（实测）
- 「思考中接收新输入（inbox）」卡第 5 条重写：预算判断位置由「批内逐条截断」改为「批次边界判断、单批允许突破」，并写明旧口径的失效模式（判为相关却放不下的消息＝白判一场）
- 「小脑决策契约与场景矩阵」卡补 2 条：留痕行统一由 `ThinkTraceCerebellum::new()` 单点构造（`intent_gate` / `chain_reply` / `wake_gate` / `summary_gate` 四份逐字节相同的私有 `trace()` 已删）；平表六字段是聚合维度、`detail` 是排障维度，两者不互相污染
- **新增第 15 张卡**「小脑判定留痕：每个出口都写一条（2026-11-29 新增）」7 条，含七类出口清单、decision/degraded 语义、detail 承载什么、`latency_ms` 口径与 `applied` 语义
- 组件 18 / 连线 17 不变，卡片 14 → **15**

**门禁**（各四道，全部 exit 0）：`validate` pass（9 artifact checks，0 errors 0 warnings）/ `finalize --browser-check` pass（`ok=true`、`status=pass`、`gates={validate:pass, deliver:pass, check:pass, browser-check:pass}`、`diagnostics=0`）/ `check` ok=true。`finalize` 用 `review-1`（新目录，未复用上一轮）。

几何实测（`stages.check.receipt.composition.metrics`）：`properCrossings=0 / resolvedCrossovers=0 / ambiguousCorridors=0 / arrowheadCollisions=0 / maxBends=2 / routesOverSuggestedBends=0 / maxStretch=1 / minSegmentPx=60 / minProjectedNodeTextPx=6.28 / desktopReadabilityIssues=0`——与上一轮基线逐项持平，新增卡片未引入任何新几何债务。

产物：think-path **886,156 B**，sha256 `b2b40ab7743f7f10…`。`revision` 指向本批**代码终笔** `e1471db3`（图纸笔自身不改代码树）。

**声明值当场实测**：`docs/diagrams/*.json` 收据 **0** 个（未入仓）。

**未做人眼视觉复核**：本轮只跑自动化四道门禁 + 读回执几何指标，未在浏览器里目视确认新增第 15 张卡的排版观感。

### 2026-11-29 增量同步（第 3 批：frontend 1 张重渲染，revision → `36851d7d`）

**基数口径**：`git diff --name-only origin/main...HEAD` = **139 条**（第 8 批两笔已落盘后的 PR 全量），本批 4 条路径全部落在该基数内（4 条与 PR 前段 139 条全重叠，union 仍 139 条）。

**逐图判定（18 张全重判，不继承上一轮结论）**：

| 图 | sources | tPR | tBatch | 判定 |
|---|---|---|---|---|
| ai-orz-frontend.html | 19 | 4 | **1** | **真需刷**：命中 `live_center.rs`（本批 +55/−0，新增 `ContextUsageUpdate` 快照与 `context_usage_sink` 通路）—— `livepage` 是该图主语组件本人，行为被重写 ⇒ 必刷 |
| ai-orz-think-path.html | 25 | 14 | 0 | 不刷：本批改的是 `think_round/nodes.rs` 与 `events/think_round.rs`，两路径均不在该图 sources 内（图内 `think_round` 组件的 evidence 只有 `runner.rs`）；新增的 `with_context_threshold` 属事件载荷字段，承载域在 frontend 图的 `livepage` |
| 其余 16 张 | — | — | 0 | 不需更（sources 与本批 4 条交集为空） |

**frontend 改动摘要**：
- `livepage` 组件副标 `live_center · SSE · 轮次+强度` → **`live_center · SSE · 轮次+强度+水位`**
- 「专注浮层实时中心」卡新增第 10 条：上下文水位改事件驱动（2026-11-29）—— `agent.think.round` 事件带出 `context_length_threshold`，收到即刷新；事件 **15s TTL** 过期或尚未到达时回落轮询，轮询降为兜底；事件阈值 0（未配置）时借轮询阈值
- 组件 17 / 连线 17 / 卡片 7 不变

**门禁**（各四道，全部 exit 0）：`validate` pass（9 artifact checks，0 errors 0 warnings）/ `finalize --browser-check` pass（`ok=true`、`status=pass`、`gates={validate:pass, deliver:pass, check:pass, browser-check:pass}`、`diagnostics=0`）/ `check` ok=true。`finalize` 用 `review-1`（新目录，未复用上一轮）。

几何实测：`resolvedCrossovers=1`（`pages-hr` × `pages-docs`，共享 `pages` 节点）、`routesOverSuggestedBends=2`（`pages-hr` 3 弯道/stretch 1.179、`workbench_api` 3 弯道/stretch 1.128）、`visualReviewRecommendation.action=inspect-route-readability` —— **三条均为既有路径，与上一轮基线逐项持平**，本批新增卡片未引入任何新几何债务。

产物：frontend **869,782 B**，sha256 `484cdd27416fc017…`。`revision` 指向本批**代码终笔** `36851d7d`（图纸笔自身不改代码树）。

**声明值当场实测**：`docs/diagrams/*.json` 收据 **0** 个（未入仓）；图清单行「路由 46 条 / 页面模块 75 个 .rs」按 `grep -c '#\[route(' frontend/src/pages/mod.rs`=46、`find frontend/src/pages -name '*.rs'|wc -l`=75 当场核正（原写 45 / 72 为过期值）。

**未做人眼视觉复核**：本轮只跑自动化四道门禁 + 读回执几何信号，未在浏览器里目视确认新增第 10 条卡片的排版观感。

### 2026-11-29 增量同步（第 4 批：frontend 1 张重渲染，revision → `56c88385`；同时启用**增量判定台账**）

**本批新增机制：增量判定替代全量重判（判据来自用户质疑后的实测复核）**

此前每轮判图都以「PR 全量路径」为基数重判 18 张。本轮实测了两者的开销差：

| 口径 | 基数 | touched>0 的图 | 结论 |
|---|---|---|---|
| 本批路径 | **5 条** | **1 张**（frontend） | 只需判 1 张 |
| PR 全量路径 | **139 条** | **12 张** | 需判 12 张 |

全量口径的必要性来源是「**求交需要全量，否则会漏判**」——但它的真正语义是**每条路径在被首次引入的那个批里必须判一次**，而不是每轮把所有历史路径重判一遍。历史路径的档位判定一旦落定且路径内容未变，结论在本 PR 内恒真。

因此本轮起启用**增量判定台账**（本文件各「增量同步」节即为台账本体，共 27 节；口径＝`grep -cE '^#{2,6} .*增量同步' docs/diagrams/README.md`。⚠️ 该自述值历史上反复漂移（先写 22、再改 16、随后又涨到 23），**每次追加前请以命令实测为准，不要凭上一版数字加一**）：

- **判图基数改用「本批路径」**，逐条判定；全量基数只用于**季度体检 / 图 evidence 存活检查**。
- **保留两条不可省的全量检查**：① `MISSING_TOTAL`（图内路径是否仍存在，防 rename 延迟炸弹）——本轮实测 **0**；② 本批命中的图必须给档位理由。
- **每轮仍须重判 18 张的 `MISSING` 与结构一致性**，但不再重跑历史路径的档位判断。
- 台账追溯方式：某张图最近一次被刷在哪个批、为什么没刷，直接查本文件对应小节。实测已有小节覆盖了逐轮的「touched=N 但不刷 + 领域理由」。

**求交矩阵（本批 5 条基数 × 18 张 nodes{}）**

| 图 | srcs | tPR | tBATCH | 档位与理由 |
|---|---|---|---|---|
| **frontend** | 19 | 4 | **1** | **真需刷**：命中 `live_center.rs`，`livepage` 是该图主语组件本人，本批重写其数据来源语义（新增累计用量账本 + 错代事件丢弃） |
| think-path | 25 | 14 | 0 | 不刷（14 条全是历史批次的账，本批零命中） |
| schedule / messaging / architecture / search | 19/21/17/15 | 6/5/5/4 | 0 | 不刷（同上，历史账，本批零命中） |
| task-project / memory / aop | 23/13/14 | 3/3/2 | 0 | 不刷（同上） |
| infra / tools | 18/15 | 1/1 | 0 | 不刷（同上） |
| a2a / data-model / ontology / org-federation / stats / testing / tool-context | 16/1/14/16/14/12/7 | 0 | 0 | 不刷（本批零命中，且全量亦零命中） |

**frontend 图改动**（候选稿 `work/diagrams-sync-r42/frontend/candidate.json`，从 r41 复制改字段）：
- `meta.repository.revision` → `56c88385984cfa2cf069ce3dfc878244d3ba1a13`（本批代码终笔，文档笔在其后）
- `livepage` 副标：`live_center · SSE · 轮次+强度+水位` → `live_center · SSE · 轮次+强度+水位+累计用量`
- 卡片 5「专注浮层实时中心」items 10 → **12**：补「累计用量走事件账本（四项 usage 逐轮相加、无 TTL；只有从未收到事件才回落 60min 窗口，两种口径在悬浮提示写明来源）」+「换 Agent 清账本，事件自带 agent_id 与当前不符直接丢弃（上下文是覆盖可自愈，token 是累加混代不自愈）」
- `meta.subtitle` 追加本轮口径
- 结构不变：**17 组件 / 17 连线 / 7 卡片**

**门禁（全部 exit 0）**

| 门禁 | exit | 关键值 |
|---|---|---|
| validate | **0** | 9 artifact checks；composition showcase 0 errors 0 warnings |
| finalize（`--browser-check`，`--out-dir out1`） | **0** | `gates={validate:pass, deliver:pass, check:pass, browser-check:pass}`、`diagnostics=0` |
| check | **0** | `ok=true` |

**几何（本批 vs 上一轮，逐项持平）**：`properCrossings=0` / `resolvedCrossovers=1`（既有）/ `ambiguousCorridors=0` / `arrowheadCollisions=0` / `maxBends=3` / `routesOverSuggestedBends=2`（既有路径）/ `maxStretch=1.179` / `minSegmentPx=24` / `minProjectedNodeTextPx=7.4` / `desktopReadabilityIssues=0`。

**产物**：frontend **870,445 B**，sha256 `19542b00c3e6624b…`。`revision` 指向代码终笔 `56c88385`（图纸笔自身不改代码树）。

**声明值当场实测**：`docs/diagrams/*.json` 收据 **0** 个（未入仓）；全 18 张图 evidence 路径体检 `MISSING_TOTAL = 0`。

**未做人眼视觉复核**：只跑自动化四道门禁 + 读回执几何信号，未在浏览器目视确认卡片 12 条 items 的排版观感。

### 2026-11-29 卡片说明精简（13 张重渲染，revision 仍为 `46e93b03`）

**起因**：架构图主体是图，下方卡片只承担「这是个什么东西 + 设计要点 / 设计思路」。存量卡片大量写成了节点内部功能清单、使用方式、接口路径（如 `PUT /projects/{project_id}/owner`）与字段级说明，读者在卡片区被淹没，反而偏离了看图的主线。本轮按此口径统一收口。

**改动口径（只改卡片条目文案，不动图本身）**

- 保留：卡片标题、色点、卡片张数、视图、组件、连线、布局坐标、`meta.title`、`meta.repository.revision`（代码树本轮零变更）。
- 重写：卡片 `items` 条目。判据是「这条是在解释设计取舍，还是在罗列实现细节」——罗列实现细节的一律删，或改写成一句话结论。
- 典型删法：接口路径与请求体字段、表名与列名清单、常量数值与行数统计（除非该数字本身是设计结论，如「覆盖率门槛 PR 38% / main 45%」）、函数名与模块内文件清单、操作步骤。
- 典型保留：为什么这么分层、为什么必须同步、降级为什么放行、哪两个概念不可混用、边界与已知取舍。

**逐图判定（18 张全覆盖）**

| 图 | 卡片数 | 条目字数 前 → 后 | 判定 |
|---|---|---|---|
| think-path | 15 | 7,601 → 1,677 | **重写**（最重：多张卡是功能清单，含 `detail` 字段级说明与七类出口枚举展开） |
| frontend | 7 | 2,374 → 777 | **重写**（专注浮层卡 12 条 → 6 条；删端口、字段名、行数拆分） |
| messaging | 10 | 2,268 → 831 | **重写**（删 `GET /finance/attachments/{id}/file` 一类接口与 `root_user_id` 迁移编号） |
| task-project | 8 | 1,898 → 754 | **重写**（删 `PUT /tasks/{id}/confirm` 与六态判别值 0..5 列举） |
| aop | 6 | 1,530 → 611 | **重写**（删 20 个 Consumer 名字枚举与行号级实现） |
| architecture | 6 | 1,456 → 665 | **重写**（删四处反向依赖的文件级清单与行数） |
| schedule | 7 | 1,422 → 688 | **重写**（删字段名与「1s tick / 60s 兜底」之外的实现细节） |
| memory | 5 | 1,231 → 592 | **重写**（删 `paths.rs:68` 行号与 `settle_pending` 函数名） |
| tools | 5 | 1,054 → 445 | **重写**（删 9 个 CredentialKind 枚举与 `params.id == ctx.agent_id` 代码级判据） |
| infra | 6 | 910 → 544 | **重写**（删 `MAX_SCAN_STEPS = 100_000` 之外的文件清单） |
| ontology | 4 | 874 → 353 | **重写**（删 26 handler / 5 DAO / 1,366 行等规模明细，保留「两口径不可互抄」） |
| search | 5 | 843 → 447 | **重写**（删 0.6 / 0.4 权重与 5/30/80 三个裁剪阈值之外的实现细节） |
| stats | 5 | 601 → 394 | **重写**（删三个文件路径的迁移前后对照） |
| a2a / data-model / org-federation / testing / tool-context | 4/4/4/4/4 | 未改 | 已符合口径（卡片本就是设计要点，无实现细节） |

合计条目字数 **24,062 → 8,778（−64%）**。

**语义零变更自证（逐张比对候选稿）**：13 张的 `components` / `connections` / `meta.views` / 卡片标题序列 / 卡片色点序列 / `meta.title` **全部逐字节相等**，`ALL_SEMANTIC_IDENTICAL = True`。差异只在 `cards[].items`，以及 aop / frontend / messaging / think-path 这 4 张过长的 `meta.subtitle` 一并收短。

**门禁（13 张逐张串行，全部 exit 0）**

| 门禁 | exit | 关键值 |
|---|---|---|
| validate | **0** × 13 | 逐张 9 artifact checks，0 errors 0 warnings |
| finalize（`--browser-check`） | **0** × 13 | `status=pass`、`gates={validate:pass, deliver:pass, check:pass, browser-check:pass}`、`diagnostics=0` |
| check | **0** × 13 | `ok=true` |

**产物字节数（18 张中 13 张变动，另 5 张零改动）**：aop 857,504 / architecture 866,667 / frontend 866,785 / infra 860,474 / memory 858,995 / messaging 873,813 / ontology 855,480 / schedule 866,813 / search 860,359 / stats 856,188 / task-project 884,912 / think-path 875,611 / tools 862,050。`docs/diagrams/*.json` 收据 **0**（未入仓）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号，未在浏览器逐张目视确认改后卡片区的排版观感（卡片变短后网格高度会变化，观感需人眼确认）。

### 2026-11-29 增量同步（第 5 批：frontend / messaging 2 张重渲染，revision → `c1d9ec3d`）

**本批主题**：消息读侧两条收窄（默认会话按归属用户；1v1 私聊按双向参与者）+ 气泡身份视角四档。代码笔 3 笔（`db9419da` / `b94c427b` / `c1d9ec3d`），图纸笔紧随其后。

**判图基数**：本批 **21 条路径**（`git status --porcelain` 21 行，全部为 tracked 修改、零 untracked；`origin/main...HEAD` 在本批提交前为 0 条，故并集即本批 21 条）。求交用 18 张图 HTML 内嵌 `archify-source-evidence-data` 的 `nodes{}`（不是 `sources[]`）。

**存活体检（不可省）**：全 18 张图 evidence 路径 **279 条**，`MISSING_TOTAL = 0`。

**求交矩阵（touched>0 的全部列出，其余 15 张 touched=0）**

| 图 | srcs | touched | 档位与理由 |
|---|---|---|---|
| **frontend** | 19 | **3** | **真需刷**：命中 `pages/message/chat.rs`、`pages/hr/agent_detail.rs`、`pages/workspace/mod.rs`——三处都是该图「页面模块」这一层的主语组件本体，本批重写了它们的气泡视角判定与取数收窄口径（新增 `BubbleTone` 四档、新增 `private_chat_participants` 并接到首屏/上拉/轮询三条链路），属「机制没被画进去」而非机械适配 |
| **messaging** | 21 | **2** | **真需刷**：命中 `service/dao/message/mod.rs`（`MessageQuery` 新增两个过滤维度）+ `pages/message/chat.rs`；本图 `dao` 组件的副标与「消息三身份」卡都直接描述读侧查询口径，本批把「读侧只允许查自己的归属」推进到「两条正交收窄且必须下推 SQL」 |
| task-project | 23 | 1 | **机械适配**：唯一命中 `pages/workspace/mod.rs`，在本图是 `board` 组件（工作台席位场），本批只改了该文件的取数参数与过滤函数签名，席位场与六态/DAG 语义一字未动 |
| a2a / aop / architecture / data-model / infra / memory / ontology / org-federation / schedule / search / stats / testing / think-path / tool-context / tools | 16/14/17/1/18/13/14/16/19/15/14/12/25/7/15 | 0 | 不刷：本批零命中（`common/src/api/message.rs` 新增的 `participants` 字段属消息域契约，未触及这 15 张图登记的任何 evidence 路径） |

**两张的改动**（候选稿 `work/diagrams-sync-r43/{frontend,messaging}/candidate.json`，从 `cards-concision/out/` 同图复制后改字段，未从 HTML 逆向）

- `meta.repository.revision` → **`c1d9ec3df1386de8ce60fde204bf64fe1e109ef5`**（本批代码终笔，图纸笔在其后；两图同值）
- frontend：`chat` 副标补「气泡四档配色」；卡片「聊天输入区统一」→「聊天输入区统一 + 消息身份视角」，items 4 → **7**（新增 3 条：视角恒为当前用户、四档配色只有「我」用彩色、三条取数链路同口径双向收窄且下推 SQL）；`meta.subtitle` 追加同一口径。**未新增第 8 张卡**——真需刷但不加卡片，避免撞 `composition/desktop-readability`（按「门禁红时降粒度不放宽」处置）
- messaging：`dao` 副标 `SQLite + 向量 · MessageQuery 支持 chat_id` → `SQLite + 向量 · 读侧按归属收窄`（原拟写全三个过滤维度，validate 报 `component-sublabel-overflow`：需 256px 而盒宽 192px ⇒ **缩短文案，不放宽门禁**）；卡片「消息三身份」items 3 → **5**（新增：两条正交收窄可叠加 / 收窄必须下推 SQL 否则分页与总数失真）；`meta.subtitle` 的「路由与三身份」补「（写侧归属 · 读侧按归属/双向参与者收窄）」
- 结构：frontend **17 组件 / 17 连线 / 7 卡片**（不变）；messaging **19 组件 / 21 连线 / 10 卡片**（不变）

**门禁（2 张逐张串行，全部 exit 0）**

| 图 | validate | finalize `--browser-check` | check | 产物 |
|---|---|---|---|---|
| frontend | **0**（9 artifact checks，0 err 0 warn） | **0**（`gates` 四道全 pass、`diagnostics=0`、`browserCheck.ran=true`） | **0** | 867,511 B / sha256 `1a3de4f0…` |
| messaging | **0**（同上） | **0**（同上） | **0** | 874,124 B / sha256 `8ea93e24…` |

**几何（advisory，未放宽任何阈值）**：frontend `resolvedCrossovers=1` / `routesOverSuggestedBends=2`（均为既有 `pages-hr` × `pages-docs` 一条与两条历史弯道，与上一轮逐项持平）；messaging `visualReviewRecommendation` 为空（无可检项）。

**声明值当场实测**：`docs/diagrams/*.json` 收据 **0** 个（未入仓）；两图 `revision` 同指 `c1d9ec3d`；本批改动面 21 条路径与 18 张图求交后 touched>0 仅 3 张（frontend 3 / messaging 2 / task-project 1）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号，未在浏览器逐张目视确认 frontend 第 7 张卡 items 由 4 条增到 7 条后的网格观感、以及 messaging `dao` 副标收短后的对齐观感。

### 2026-12-04 新增 1 张专题图 + 7 张重渲染（反射模式首次成图，revision → `40d57819`）

**本批主题**：反射模式运行时首期落地 + 策略规则集配置中心（PR #26，10 笔提交，`origin/main=3a308989` → `40d57819`）。这批不是小改：新增一整套 `pkg/reflex` 运行时、三层策略配置中心、生命周期协议抽层，以及沿消息链路的反射直投。

**判图基数（实测口径，命令随值给出）**
- `git diff --name-only origin/main...HEAD | wc -l` → **184**；`--no-renames` 同名 → **184**（逐位同值 ⇒ 零 rename）；两者取并集仍 **184**（`common/src/api/focus.rs` 等无 rename 参与）。
- 求交用 19 张图 HTML 内嵌 `archify-source-evidence-data` 的 `nodes{}`（不是 `sources[]`）。
- **存活体检（不可省）**：19 张图 evidence 路径 **296 条**，`MISSING_TOTAL = 0`。

**求交矩阵（touched>0 全部列出，其余 11 张 touched=0）**

| 图 | refs | touched | 档位与理由 |
|---|---|---|---|
| **think-path** | 25 | **16** | **真需刷**：命中 `awakening.rs`（−209/+45，唤醒主体迁图编排）、`cerebellum_router.rs`（净删 19 行，场景不再自调模型）、`think_loop.rs`、`inbox*.rs`、`legacy_awaken/context.rs`、`graph_runtime.rs`、`think_round/runner.rs`、`think_trace.rs` —— 这些都是该图主语组件的本体，且本批改了它们的判定载体与落盘口径（不是签名级改动） |
| **architecture** | 17 | **10** | **真需刷**：`domain` 新增策略配置中心域出口、`runtime` 新增反射常驻会话；总图「认知架构」卡必须补一条「反射弧升级为常驻会话」——否则读者会把反射理解成第四个脑区 |
| **aop** | 14 | **3** | **真需刷**：`registry.rs` 改出队契约（`dequeue_for` 增谓词 `can_take`），这是框架级语义（消费者可拒收不归自己的事件），不是调用签名补参 |
| **infra** | 18 | **3** | **真需刷**：`pkg/jsonl/writer.rs` 新增分片策略、`pkg/jsonl/sidecar.rs` 改为目录单索引（+240/−87），本图 `jsonl` 组件与「落盘都走同一套约定」卡直接描述这条面 |
| **stats** | 14 | **1** | **真需刷**：唯一命中 `pkg/stats/collector.rs` 的两行注册，但本批新增了第五张统计表 `PolicyDecisionStatTable`（`pkg/stats/policy_decision.rs` 为 A，不在图 evidence 内）——图的「四类指标」口径已过期，属「覆盖了但说少了」 |
| **frontend** | 19 | **2** | **真需刷**：命中 `pages/hr/agent_detail.rs`（+64/−53，消息流收窄为「我↔该 Agent」严格双向私聊）——`hr` 是该图主语页面组件，读侧口径被改写 |
| **messaging** | 21 | **3** | **真需刷**：命中 `service/dal/message.rs`（+106/−30，反射期直投 best-effort、ack 不再代写终态）与 `awakening.rs`——本图 `wake` 组件与「消息三身份」卡正是描述这条写/读语义 |
| memory | 13 | 3 | 不刷（**抽象层不符**）：命中 `hr/agent/mod.rs`（仅新增两个 handler 的 mod 声明与 re-export）、`models/prompt_builder.rs`（新增 Reflex 场景入参值对象）、`think_loop.rs` —— 前两者属反射域承载，第三者在本图只作为记忆注入点存在，记忆四层与沉淀语义未变 |
| task-project | 23 | 3 | 不刷（**机械适配**）：命中 `consumer/wake_gate_policy.rs`（判定函数多返回一条留痕事件，判定面与单测面不变）、`router.rs`（新增两条路由注册）、`think_loop.rs`（同一处的反射改造）——六态 / DAG / 验收闭环一字未动 |
| ontology | 14 | 2 | 不刷（**抽象层不符**）：命中 `hr/agent/mod.rs` + `models/skill.rs`（新增三个技能子文件名常量）。本体词表、属性门闩、骨架三元组、漂移治理四条面零变更；技能子文件名是技能域承载 |
| search | 15 | 1 | 不刷（**机械适配**）：唯一命中 `hr/agent/mod.rs` 的模块声明，检索三路召回与受控出口未变 |
| org-federation | 16 | 1 | 不刷（**机械适配**）：唯一命中 `router.rs` 新增 `/agents/{id}/enter-reflex`、`/exit-reflex` 两条路由；该图主语的 JWT 双模式 / 并查集继承 / 配对码建联零变更 |
| schedule | 19 | 1 | 不刷（**机械适配**）：唯一命中 `pkg/stats/collector.rs` 的两行新表注册；触发器派发、occurrence 展开、租约三分派未变 |
| tools | 15 | 3 | 不刷（**抽象层不符**）：命中 `pkg/policy/mod.rs`（策略包导出新增 rule_set 一族）、`service/domain/hr/agent.rs`（软删 Agent 时显式停反射会话）、`think_loop.rs`；工具三协议路由、凭据契约、六态授权未变 |
| tool-context | 7 | 1 | 不刷（**机械适配**）：唯一命中 `pkg/tool_registry/shell_exec.rs`（把 `ShellPolicyInput` 提成局部变量以便复用发事件），声明→解析→注入→使用四层的语义零变更 |
| a2a / data-model / testing | 16 / 1 / 12 | 0 | 不刷：本批零命中（a2a 协议四方法与联邦签名、ER 三族九表、五道门禁均未动）。**data-model 特别说明**：本批新增 `migrations/20261130203000_create_policy_config_center.sql` 三张表，但该图按既定边界只画「三族九表核心主链路」，新表属策略配置域、不属三族，故不纳入（口径沿用 2026-11-13 记录的「ER 只覆盖核心主链路」） |

**新增第 19 张：`ai-orz-reflex.html`（反射模式）**
- 候选稿 `work/diagrams-sync-r44/reflex/candidate.json`；`meta.repository.revision = 40d57819ff2a6fd1156fbee5140ad8eb3b44819e`（远端已存在的代码终笔，不是未来 sha）
- 结构：**14 组件 / 13 连线 / 6 卡片 / 4 视图**（五段主链路 / 快慢双环 / 会话与监督 / 载体分工）
- 三处门禁红全部按「降粒度、不放宽」处置，如实记录：①`composition/label-gap`（`ensure_started` 需 94px 而间隙 50px）⇒ 删该边标签而非拉宽画布；②`composition/label-route-clearance`（两条标签压到别的路由）⇒ 同样删标签 + 缩短副标；③`layout/route-out-of-bounds`（一条跨三列的返回边跑到 viewBox 外）⇒ 放弃了「signal→aop 入站边」与「bridge→context」两条长边，主边收敛到 13 条
- 卡片只写设计取舍（三条硬前提 / 快慢双环判据 / 决策六步与升级闸 / 生命周期为什么要分层 / 载体分工 / 本批两处行为删除），不写文件名与常量清单

**7 张重渲染的改动（全部只改字段，未从 HTML 逆向）**

| 图 | 改动 |
|---|---|
| think-path | `cerebellum_router` 副标 →「策略形态声明 · 不再自调模型」；`awakening` →「两阶段 · 主体已迁图编排」；`trace` →「两段式落盘 · 目录单索引 · 收尾守卫」；「小脑决策契约」卡 +2（判定载体已换、反射复用同一底座）；「两条 JSONL」卡 +2（目录单 index.idx、分片只在行边界滚动） |
| architecture | `runtime` 副标 →「两阶段唤醒 · 反射常驻会话」；`domain` →「7 域 · 策略配置中心」；「认知架构」卡 +1（反射弧升级为常驻会话 + 规则集快反射，不是第四个脑区）；「专题子图索引」卡 +1（指向 reflex 图） |
| aop | `consumer` 副标改「业务消费者 · 出队按事件门禁」（原「14 类 · 20 处注册 · Sync 10 / Async 10」的静态计数已不准：本批实测算 `register_consumer` 调用点 26 处、`ConsumeMode::Sync`/`Async` 各 21 处，但仍不写进副标——副标讲角色不讲规模）；「Sync 还是 Async」卡 +1（出队可带谓词，被拒事件不消耗也不误标终态） |
| infra | `jsonl` 副标 →「pkg/jsonl · 分片 + 目录单索引」；「落盘都走同一套约定」卡 +2（分片只在行边界切、目录单 index.idx + 分片级 watermark + 目录级重建） |
| stats | `pkgstats` 副标 →「stats 定义 · +PolicyDecision」；`meta.subtitle` 四类 → 五类指标；「指标只从事件长出来」卡 +1（策略决策执行留痕，命中未命中都记） |
| frontend | `hr` 副标 →「agent_detail.rs · 我↔该 Agent 私聊」；「聊天输入区统一 + 消息身份视角」卡 +1（Agent 详情页消息流收窄为严格双向私聊，下推参与者过滤） |
| messaging | `wake` 副标 →「唤醒 Agent · 反射期直投」；「消息三身份」卡 +2（反射期 best-effort 直投、直投消息保持 Pending 直到旁路真正消费） |

**门禁（9 张逐张串行，全部 exit 0）**

| 图 | validate | finalize（`--browser-check`） | 产物字节 | advisory |
|---|---|---|---|---|
| ai-orz-reflex（新） | **0** | **0**（四道全 pass、diagnostics=0、browserCheck.ran=true） | 858,457 B / `9c68a605` | `resolvedCrossovers=5` / `routesOverSuggestedBends=7` |
| think-path | **0** | **0** | 876,099 B / `d5e99661` | 无 |
| architecture | **0** | **0** | 866,954 B / `80cc293d` | 无 |
| aop | **0** | **0** | 857,635 B / `1b122cde` | 无 |
| infra | **0** | **0** | 860,794 B / `c7dee363` | 无 |
| stats | **0** | **0** | 856,408 B / `32809cd4` | 无 |
| frontend | **0** | **0** | 867,692 B / `9731ff5b` | `resolvedCrossovers=1` / `routesOverSuggestedBends=2`（均为既有） |
| messaging | **0** | **0** | 874,482 B / `267ae6fe` | 无 |

**声明值当场实测**：`docs/diagrams/*.json` 收据 **0**（编译后已删，未入仓）；19 张图 evidence 路径 **296 条**、`MISSING_TOTAL = 0`；新图 `revision` 与 7 张重渲染图 `revision` 同指 `40d57819`。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号。新图的 5 处交叉与 7 条弯道为 advisory（`inspect-route-readability`），未在浏览器目视确认；7 张重渲染图的改动全部落在卡片 items 与副标文案，网格高度会变化，观感同样未目视确认。

### 2026-12-04 增量同步（5 张重渲染，revision → `2b0b0522`）

**求交基数**：PR 全量路径 **228 条**（`git diff --name-only origin/main...HEAD | wc -l`，含 rename 两侧同值）；本批（`9e39014e..2b0b0522`，AMan 2 笔 + 本轮 clippy 修复 1 笔）**62 条**。判图求交用 **PR 全量**、从每张图 HTML 内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开（不是 `sources[]`）。

**存活体检（不可省）**：19 张图 evidence 路径 **299 条**（reflex 图本批新增 3 条：`pkg/adapter/game.rs`、`dao/tool_call/impl.rs`、`pkg/request_context.rs`），`MISSING_TOTAL = 0`。

**逐图判定（每轮重判全部图，不继承上轮结论）**

| 图 | 证据 | PR∩ | 本批∩ | 档位与理由 |
|---|---|---|---|---|
| **reflex** | 20 | 20 | **6** | **真需刷**：命中 `pkg/reflex/host.rs` / `session.rs` / `domain/runtime/reflex_decision.rs` 三处主语组件本体。本批把反射从「规则集裁决止于 GameAction IR」推进到**真实动作落地**（协议翻译 + 工具执行），并新增三型关键帧分类、命中聚合。新增 2 组件 + 2 连线 + 2 卡片 |
| **tool-context** | 7 | 2 | **1** | **真需刷**：命中 `pkg/request_context.rs`，而该图的 `base_env` 组件正是「子进程看到什么」的主语。本批新增 `CallProfile` 两档，且**刻意不进 base_env / ContextCarrier**——这条边界必须画出来，否则读者会以为档位也走注入通道。改 1 处副标 + 加 1 卡 |
| **tools** | 15 | 4 | **1** | **真需刷**：命中 `dao/tool_call/impl.rs`，该图 `dal` 组件是 `ToolCallDao` 本体。本批新增「调用事件可降档」三条分支（跳 started / 跳 ToolExecEvent / 跳 trace_ref），属能力面变化而非签名补参。改 1 处副标 + 加 1 卡 |
| **think-path** | 25 | 16 | **7** | **真需刷**：命中 `think_trace.rs`（`+30`，新增 `ReflexHitStats` 字段与覆盖式合并）与 `query_think_traces.rs`（DTO 映射）——本图 `trace` / `handlers` 组件正是轨迹落盘与查询的主语。改法：并入既有「小脑判定留痕」卡（同主题：判定留痕与统计），卡片数保持 15 不变 |
| **frontend** | 19 | 4 | **2** | **真需刷**：命中 `pages/workspace/live_center.rs` 与 `mod.rs`。本批在专注浮层新增反射实时 feed（三型关键帧分流、非关键帧不入 feed）。改 1 处副标 + 加 1 卡 |
| architecture | 17 | 10 | 1 | 不刷（**抽象层不符**）：唯一命中 `think_trace.rs` 的字段扩充。总图只到容器级，且其「认知架构」卡已写明「反射弧升级为常驻会话 + 规则集快反射」；本批是该链路内部实现，不需总图改口径 |
| memory | 13 | 3 | 2 | 不刷（**抽象层不符**）：命中 `models/prompt_builder.rs`（**删除** `render_method_skills_section` / `method_skills` 两个默认空方法）与 `hr/agent/mod.rs`（mod 声明）。memory 图的 `prompt` 组件讲的是「Core 全拼 + 检索包」四层装配，本批删的是思考图 retrieve 节点的方法技能召回通道，属思考域承载；记忆四层与沉淀语义零变更 |
| ontology | 14 | 2 | 1 | 不刷（**抽象层不符**）：唯一命中 `hr/agent/mod.rs` 的模块声明。本体词表、属性门闩、骨架三元组、漂移治理四条面零变更 |
| org-federation | 16 | 2 | 1 | 不刷（**机械适配**）：唯一命中 `request_context.rs` 加字段（`call_profile`）。该图 `user` 组件主题是「身份与凭据怎么来」，档位不进身份链；JWT 双模式 / 并查集继承 / 配对码签名零变更 |
| search | 15 | 1 | 1 | 不刷（**机械适配**）：唯一命中 `hr/agent/mod.rs` 模块声明。三路召回与受控出口未变 |
| task-project | 23 | 4 | 1 | 不刷（**机械适配**）：唯一命中 `pages/workspace/mod.rs`（本批只加 `reflex_feed_kind` 纯函数）。六态 / DAG / 验收闭环一字未动 |
| testing | 12 | 1 | 1 | 不刷（**机械适配**）：唯一命中 `tool_registry/builtin_tests.rs`（新增反射自切两个工具的注册断言）。五道门禁本身未变 |
| aop / infra / messaging / stats / schedule | 14/18/21/14/19 | 3/3/3/1/1 | **0** | 不刷：本批零命中（AOP 双 topic 契约、jsonl 分片策略、消息三身份、四类→五类指标、触发器派发均未动） |
| a2a / data-model | 16/1 | 0/0 | 0 | 不刷：本批零命中（协议四方法与联邦签名、ER 三族九表均未动） |

> 与上轮（r44）的差异如实标注：上轮判「真需刷」的 architecture / aop / infra / stats / messaging 本轮**重算后为 0 命中或抽象层不符**——不是继承结论，是本批没碰它们的主语面。

**5 张重渲染的改动（全部只改字段，未从 HTML 逆向）**

| 图 | 改动 |
|---|---|
| reflex | 新增组件 `protocol`（游戏协议 IDL：`action_key` → 输入步骤，零 Rust 代码）与 `toolexec`（工具执行 · 轻量档）；新增连线 `decision→protocol`（查表翻译）、`protocol→toolexec`（tool: 步骤）；新增卡片「三型关键帧：分类优先级决定推不推」与「动作怎么落地：协议查表 + 轻量工具链路」；「载体分工」卡 +1（命中聚合是会话内载体）；main 视图 note 与 focus 扩到协议/工具执行；`meta.subtitle` 改为「…→ 协议翻译执行；快慢双环 + 三型关键帧 + 载体分工；普通链路已接入工具后端」 |
| tool-context | `base_env` 副标 →「九键末位 insert · 与调用档位正交」；新增卡片「可观测档位：不进 base_env，也不进上下文载体」 |
| tools | `dal` 副标 →「ToolCallDao · 两档可观测」；新增卡片「调用事件可降档：高频链路只跳留痕」 |
| think-path | 「小脑判定留痕」卡标题改「小脑判定留痕 + 反射命中聚合（2026-12-04 扩充）」并 +3 items（精确计数 / 载荷嵌套避撞名 / QPS 派生）。**`trace` 副标加长「· 命中聚合」会撞 `composition/desktop-readability`（1480 > 1413px），按「降粒度不放宽」回退该副标、只留卡片承接** |
| frontend | `livepage` 副标 →「专注浮层实时中心 · 反射三型关键帧」；新增卡片「反射实时 feed：只展示三类关键帧」 |

**门禁（5 张逐张串行，全部四道 pass）**

| 图 | validate | finalize（`--browser-check`） | 产物字节 | advisory |
|---|---|---|---|---|
| reflex | **0** | **0**（diagnostics=0、browserCheck.ran=true） | 866,200 B / `15da95d7` | `resolvedCrossovers=11` / `routesOverSuggestedBends=9` |
| tool-context | **0** | **0** | 858,677 B / `f9d36c5b` | 无 |
| tools | **0** | **0** | 863,683 B / `29b86e65` | 无 |
| think-path | **0** | **0** | 876,629 B / `df5b59a8` | 无 |
| frontend | **0** | **0** | 868,546 B / `db861566` | `resolvedCrossovers=1` / `routesOverSuggestedBends=2`（均为既有） |

**一轮门禁红与处置（如实记录）**：think-path 首版 validate 报 `composition/desktop-readability`（viewBox 1480px > 上限 1413px）。第一次处置（把新增卡并入既有卡，卡片数 15→15）未解——定位到真因是 `trace` 副标加长 12 字符；按「门禁表达画布容不下这个粒度」回退副标，语义改由卡片 item 承接，复跑全绿。**未放宽任何阈值、未拉宽画布**。

**声明值当场实测**：`docs/diagrams/*.json` 收据 **0**（编译后已删，未入仓）；19 张图 evidence 路径 **299 条**、`MISSING_TOTAL = 0`；5 张重渲染图 `revision` 同指 `2b0b0522`（远端已存在的代码笔）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号。reflex 图因新增 2 组件 2 连线，交叉从 5 升到 11、弯道从 7 升到 9（advisory，`inspect-route-readability`），主线仍走 `signal → route → session → decision → protocol → toolexec`，但未在浏览器目视确认；其余 4 张改动只落在副标与卡片 items。

### 2026-12-04 视觉重排（2 张重排，语义零变更，revision 仍 `2b0b0522`）

**起因**：上一轮 5 张重渲染只过了自动化四道门禁，`resolvedCrossovers` 是 advisory（reflex 11 / frontend 1），人眼观感「线打结」。本轮按《架构图视觉可读性重排 SOP》做几何重排，**只改坐标与一处节点高度，其余一字未动**。

**根因定位（不是渲染色带问题，是摆位问题）**：从 `archify check` 的 `composition.routeReview.crossings` 逐条读明细，交叉全部可归到两类——

- **reflex（11 处）**：主因是 `c3 route→brain` 这条跨 2 列的边横穿整个第一行（一处边身兼 5 处交叉：c4 / c9 / c10 / c12 / c1…），以及 `session` 与 `decision` 上下错位造成的斜穿。属「长边横穿 + 行错位」，不是标签或端口问题。
- **frontend（1 处）**：`pages` 一个节点扇出 6 条出边到右侧 4 个目标（comp / chat / hr / onto / docs / workbench / cachepage），出边在节点右边界 64px 高度内挤不下，`pages-hr` 与 `pages-docs` 两条同源边在边界外侧互穿。属**同源扇出超界**，不是排列顺序问题（24 种右侧排列枚举全部 `X=1`，全无效）。

**处置与实测（真门禁当适应度，`render`+`check` 单轮约 1.0s，共 700+ 轮）**

| 图 | 手段 | 改前 | 改后 |
|---|---|---|---|
| **reflex** | 6×3 网格槽位重排 14 个节点（分层种子 + 单点/双点/随机扰动三轮搜索，每步都过真门禁） | `X=11` / `bends=4` / `over=9` / `stretch=1.197` | **`X=0` / `bends=3` / `over=1` / `stretch=1.164`** |
| **frontend** | 只把 `pages` 高度 64→96（**零位置改动**；24 种右侧排列枚举证明排列无效后改高度才归零） | `X=1` / `bends=3` / `over=2` / `stretch=1.179` | **`X=0` / `bends=3` / `over=1` / `stretch=1.128`** |

**为什么 reflex 停在 `bends=3 / over=1` 而不是 2**（穷举证明，非放弃）：`c12 lifecycle→aop` 是唯一超限弯道。已穷举 aop 全部 6×3=18 个落点（其余 7 个可行位全部更差：`X` 回到 1~9）、`aop × lifecycle` 双点全组合、双节点联合移动全组合、`c12` 的 16 种 `fromSide/toSide` 组合（`top→bottom` 能到 `bends=2/over=0` 但 `X` 回到 2）——**`X=0` 与 `bends=2` 在该连通拓扑下不可兼得**，按 SOP 取主目标（交叉归零）并如实披露。另 `schedule`（`stretch=1.34`）与 `data-model`（`bends=3`）为既有基线，不在本轮范围。

**语义零变更六件自证（逐字段比对 r45→r46 源 JSON）**：① 去 `pos`/`size` 后两份 JSON **完全相等**；② 组件/连线/卡片计数 reflex 16/15/8、frontend 17/17/8 不变；③ 16+17 个组件的 `label`/`sublabel`/`sources`/`type` 全同，尺寸只 `frontend.pages` 一处变化；④ 连线集合（id/from/to/label）**逐条全同**；⑤ `cards` 全同；⑥ `meta` 八个字段（title/locale/subtitle/output/quality_profile/repository/views/legend）全同。

**门禁**：两张 `finalize`（validate + deliver + check + browser-check）**四道全 pass、`diagnostics=0`**，`--out-dir` 各用独立 `review-reflex` / `review-frontend` 目录（未复用已绑定 browser 证据的旧目录）。产物：reflex 863,860 B / `038a65e1`、frontend 868,382 B / `203e2464`。

**全量基线（19 张现测，本轮后）**：`resolvedCrossovers` **19/19 全为 0**；`bends≤2` 者 **15** 张，`bends=3` 者 **4** 张（frontend / reflex / data-model / schedule，均 `over=1`；`schedule` 的 `stretch=1.34` 亦为既有基线）。

### 2026-12-05 增量同步（1 张重渲染，revision → `dc1b190d`）

**本批主题**：反射快通道的「自己动起来」——主动拉取状态 + 会话内帧记忆 + 小脑调参 + 交给大脑介入（5 笔提交，`82f42abc` → `dc1b190d`）。这批补的都是运行期载体，不是新页面也不是新接口。

**判图基数（当场实测）**：`git diff --name-only origin/main...HEAD | wc -l` = **248** 条（PR 全量，非本批路径）。19 张图从各自 `archify-source-evidence-data` 的 `nodes{}` 展开路径集与之求交。

全部 19 张逐图判定（`PR touched` / `本批命中` / 档位 / 理由）：

| 图 | PR touched | 本批命中 | 档位 | 理由 |
|---|---|---|---|---|
| **reflex** | 20 | **11** | **真需刷** | 命中 `pkg/reflex/{host,session,signal,stream,bridge,decision}.rs` 与 `domain/runtime/reflex_decision.rs` 等**主语组件本体**；本批在该链路里新增了主动拉取、帧记忆、调参三条机制，不是调用签名变化 |
| architecture | 10 | 1 | 不刷（机械适配） | 唯一命中 `runtime/awakening.rs`：视觉白名单收敛到 `common::mime`，唤醒主流程与分层结构零变更 |
| tools | 5 | 1 | 不刷（机械适配） | 唯一命中 `runtime/tool_execution.rs` 新增 `call_tool_by_name`：只是取实例方式多一条入口，工具注册/凭据/协议路由未变 |
| tool-context | 3 | 1 | 不刷（机械适配） | 同上；`CallProfile::Lightweight` 与上下文隔离语义未变 |
| messaging | 4 | 2 | 不刷（抽象层不符） | 命中 `common/mime.rs`（视觉白名单，属附件/视觉域）与 `awakening.rs` 附件解析；消息路由与投递链零变更 |
| think-path | 17 | 3 | 不刷（机械适配） | 命中 `builder/default.rs`（旁路提示词补 poll 口径）、`awakening.rs`、`tool_execution.rs`；思考轮次与轨迹结构未变 |
| aop | 3 | 0 | 不刷 | 本批零命中 AOP 文件；`pkg/reflex` 的新队列都在会话内，不进 AOP |
| frontend | 4 | 0 | 不刷 | 本批前端改动只落在 `pages/finance/model_provider*.rs`（vision 开关），不在该图 6 张卡的主语上 |
| infra / memory / ontology / org-federation / schedule / search / stats / task-project / testing / a2a / data-model | 0~4 | **0** | 不刷 | 本批无一命中其 evidence 路径；迁移、JSONL、图谱、检索、统计链路均未触碰 |

**reflex 图改了什么（只加语义，不动画布）**：
- **恢复上一轮重排坐标**：r45 母本 JSON 里存的仍是重排**前**的坐标（`bends=4 / over=9`），而仓里已交付的产物是重排**后**的（`bends=3 / over=1`）。本轮从产物 SVG 取回重排坐标写回候选稿——这是本轮必须做的一步，否则一重渲染就把上一轮的几何成果冲掉。
- **既有腐坏顺手修正**：`toolexec` 副标 `call_tool_by_id` → `call_tool_by_name`（本批把工具解析改成按 name）。
- **新增 4 张卡片**：主动拉取（产物声明 / name 解析 / 间隔钳制 / 失败只告警）、会话内帧记忆（两队列两套淘汰口径 / 关键帧带当时决策 / 四档预算 / 普通帧等距抽样）、调参谁改内存谁改文件（文件是权威基线 / 1s 节流 / 30s 升级冷却 / 独立单飞 worker）、交给大脑介入（`brain_intervene` 一等选项 / 3s 冷却 / 协议过滤）。
- **新增 1 个视图**：`⑤ 主动拉取与帧记忆`（focus: artifact / decision / session / signal / route / brain）。
- **`meta.subtitle`** 补两套机制；`components` / `connections` **零变更**（16 / 15，与上一轮同）。

**为什么不再往画布上加组件**：试过加 `poll` 与 `frames` 两个节点，几何从 `X=0 / bends=3 / over=1` 劣化到 `bends=4 / over=8~9`（网格重排 + 新增长边）。按 SOP「门禁表达画布容不下这个粒度就降粒度、不放宽阈值」，改为**不新增画布组件**，语义全部由卡片与视图承接——宁可图上没有名字，也不拿主线可读性换。

**门禁（`finalize` 四道 + `check`）**：`validate` / `deliver` / `check` / `browser-check` **全 pass，`diagnostics=0`**；`--out-dir` 用独立 `out5/delivery`（未复用已绑定 browser 证据的旧目录）。产物 **868,004 B / sha256 `a11ccc4f63335fd4…`**。

**几何（与上一轮基线逐项相同）**：`properCrossings=0` / `maxBends=3` / `routesOverSuggestedBends=1` / `maxStretch=1.164` / `minSegmentPx=24` / `desktopReadabilityIssues=0` / `ambiguousCorridors=0`。**本批语义变更零几何代价**。

**语义变更自证（r45 → r46 逐字段比对）**：组件 `label` / `type` / `sources` **逐条全同**；`sublabel` 只 `toolexec` 一处（腐坏修正）；`connections`（id/from/to/label）**逐条全同**；`cards` 8 → 12（全部为本批新增）；`views` 4 → 5；`pos` 变更 = 恢复上一轮重排坐标（非本轮新决策）。

**入口三处已同步**：`docs/index.html` 卡片 desc、`docs/ARCHITECTURE.md` 导航行、本节。

**存活体检（不可省）**：19 张图 evidence 路径 **299 条**全部命中，`MISSING_TOTAL = 0`。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号。几何与上一轮已人眼确认过的基线逐项相同，但本轮未在浏览器目视确认新增 4 张卡片的排版观感。

### 2026-12-07 增量同步（3 张重渲染，revision → `4e0313eb`）

判图基数取 **PR 全量路径**（`git diff --no-renames --name-status origin/main...HEAD` = **278 条**），不是本批 77 条。求交用各图内嵌 `archify-source-evidence-data` 的 `nodes{}`（`{node_id: [{path}]}` 形态，**不是** `sources[]`）展开后与全量集合做交集。全部 19 张每轮重判，不继承上一轮结论。

全部 19 张逐图判定（`PR touched` / `本批命中` / 档位 / 理由）：

| 图 | PR touched | 本批命中 | 档位 | 理由 |
|---|---|---|---|---|
| **reflex** | 20 | **11** | **真需刷** | 命中 `host` / `session` / `bridge` / `ruleset` / `decision` / `lifecycle` / `brain` / `mode` / `artifact` / `protocol` / `toolexec` 共 11 个**主语组件本体**；本批在这些组件里新增了会话内历史聚合、动作组与元动作、帧记忆容量算法化三条机制，不是调用签名变化 |
| **messaging** | 4 | **1** | **真需刷** | 命中 `route`（`message_route_policy.rs`）——该组件正是「回复仲裁 / 路由策略」的主语；本批把「无需回复」哨兵词表与判定**整体下沉** `common::constants::reply` 并与 Reflex 旁路共用，属口径变更（协议单一事实源），非机械搬运；另 `send_message_to_agent.rs` 新增正文 `@` 绑定会话上下文 |
| **frontend** | 5 | **2** | **真需刷** | 命中 `workbench`（`pages/workspace/mod.rs`）与 `boot`（`frontend/src/main.rs`）——本批把进入反射的入口从「各点各自调 `enter_reflex`」改为**统一投递全局弹窗**，并新增 450 行 `reflex_launch_modal.rs`；这是能力入口变更，不是页面注册级路径 |
| architecture | 11 | 1 | 不刷（机械适配） | 唯一本批命中 `spa`（`frontend/src/main.rs`）：只在 App 根多挂一个 `ReflexLaunchModal` 兄弟节点，分层与路由骨架零变更 |
| infra | 4 | 1 | 不刷（机械适配） | 唯一本批命中 `paths`（`src/pkg/paths.rs`）：拆出 `user_agent_data_dir` 供产物锚点相对根解析，路径层级与 JSONL 拓扑未变 |
| memory | 4 | 2 | 不刷（机械适配） | 命中 `prompt`（`prompt_builder.rs` 只改注释）与 `jsonl`（同 paths）——四层记忆与 JSONL 双流结构零变更 |
| schedule | 2 | 1 | 不刷（机械适配） | 命中 `scheduler`（`src/consumer/scheduler.rs` +14/−1）：反射项目豁免定时催办巡检，属巡检过滤条件，调度四组参数与展开计算未变 |
| task-project | 5 | 2 | 不刷（抽象层不符） | 命中 `board`（`pages/workspace/mod.rs`）与 `cron`（`scheduler.rs`）：项目/任务域自身的六态状态机与 DAG 唤醒零变更，命中项属前端壳与巡检域 |
| testing | 2 | 1 | 不刷（机械适配） | 命中 `fe`（`frontend/src/components/mod.rs`）仅模块注册行 +1 |
| think-path | 18 | 2 | 不刷（抽象层不符） | 命中 `awakening`（`builder/default.rs` 旁路提示词补口径）与 `jsonl`（paths 拆分）：思考轮次与轨迹结构未变 |
| aop | 3 | 0 | 不刷 | 本批零命中 AOP 文件；reflex 新队列都在会话内，不进 AOP |
| ontology / org-federation / search / stats / tool-context / tools / a2a / data-model | 0~5 | **0** | 不刷 | 本批无一命中其 evidence 路径；图谱、检索、统计、工具三层调用、协议入口与表形均未触碰 |

**三张图各改了什么（只加语义，不动画布）**：

- **reflex**：卡片 12 → **14**。① 改 `会话内帧记忆` 卡的口径（容量改「窗口 ÷ 帧率」算出、淘汰只按数量不按时间）；② 新增 `会话内历史聚合：规则集终于能「读历史」`（`repeat_n` / `oscillating` / `revisit_n` / `scene_cerebellum_n` 四个顶层标量 facts、容量算法、淘汰口径、计数清零时机）；③ 新增 `动作组与元动作`（`Acts(Vec<A>)` 批量下发、`RankedHit` 双口径、`reflex.ask_cerebellum` / `reflex.ask_brain` 元动作由决策层拦截）；④ `meta.subtitle` 补三项新机制；⑤ 视图 ⑤ note 跟上。`components` / `connections` **零变更**（16 / 15）。
- **messaging**：卡片 10 → **11**。① `回复仲裁与协作压力` 卡补「哨兵词表与判定已下沉 `common::constants::reply`，常规路由与 Reflex 旁路共用同一份协议，禁止任何一侧私扩词表」；② 新增 `正文 @ 即指定会话上下文` 卡（仅两端皆空生效 / 已有上下文绝不覆盖 / 空串折叠 None / 按正文顺序取第一个 Task/Project / 任务查不到静默降级）。`components` / `connections` **零变更**（19 / 18）。
- **frontend**：卡片 8 → **9**。新增 `反射入口收敛为全局单弹窗`（各入口只投递 `ReflexLaunchRequest`、App 根唯一 `ReflexLaunchModal`、已在反射的状态说明、`preset` 成对契约、切换只有「退出 → 重进」绝不静默重绑、根节点无法 `use_navigator()` 故用 `pushState` + `popstate`）。`meta.subtitle` 补一句。`components` / `connections` **零变更**（17 / 18）。

**为什么都不往画布上加组件**：三张图的语义增量全部落在既有组件的**行为与协议**上（历史聚合是会话内载体、元动作是既有决策层的拦截分支、@ 绑定是既有路由 handler 的入参归一化、入口弹窗是既有 workbench 的入口收敛），没有任何新增跨层依赖或新增组件边界。按 SOP「组件也是粒度、门禁表达画布容不下这个粒度就降粒度」，语义由卡片承接 —— 结果是几何零代价（下表逐项等于基线）。

**几何（与各图上一轮基线逐项完全相同）**：
| 图 | properCrossings | maxBends | routesOverSuggestedBends | maxStretch | minSegmentPx | ambiguousCorridors | desktopReadabilityIssues |
|---|---|---|---|---|---|---|---|
| reflex | 0 | 3 | 1 | 1.164 | 24 | 0 | 0 |
| messaging | 0 | 2 | 0 | 1.0 | 55 | 0 | 0 |
| frontend | 0 | 3 | 1 | 1.128 | 16 | 0 | 0 |

**门禁（`finalize` 四道）**：三张 `validate` / `deliver` / `check` / `browser-check` **全 pass，`diagnostics=0`**；各自独立 `--out-dir`（`finalize-run1` / `finalize-msg` / `finalize-fe`），未复用已绑定 browser 证据的旧目录。

**产物**：`reflex` 870,733 B / sha256 `90e84866ee6d3009…`；`messaging` 875,800 B / sha256 `3546c48be1bb3923…`；`frontend` 869,892 B / sha256 `28317e069e367a82…`。

**母本对齐前置（本轮做过，不可省）**：三张图的母本（`diagrams-sync-r46/reflex`、`r44/messaging`、`r46/frontend`）与仓内已交付产物逐节点比对 SVG `rect` —— **GEOM MISMATCH = 0**，母本未落后于产物，可直接改字段。

**语义变更自证**：三张图的 `components[].sources`、`connections`（id/from/to/label）、`pos` / `size` **逐条全同**；差异只在 `meta.repository.revision`（→ `4e0313eb`）、`meta.subtitle`（三张均有补）、`cards`（12→14 / 10→11 / 8→9）、`views[].note`（仅 reflex 视图 ⑤）。

**入口三处已同步**：`docs/index.html` 三张卡 desc、`docs/ARCHITECTURE.md` 导航行 3 条 + 图清单表 2 行、本节。

**存活体检（不可省）**：19 张图 evidence 路径 **333 条**全部命中，`MISSING_TOTAL = 0`。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号。几何与各图已人眼确认过的基线逐项相同，但本轮未在浏览器目视确认新增/改写共 4 张卡片的排版观感。

---

### 2026-12-09 增量同步（2 张重渲染，revision → `76593ed8`）

**本批主题**：策略全面脚本化（`7df2466c`…`b9058254`…`aad5037a`）+ 反射链路的批量帧协议与游戏状态声明（`986e2351` / `0a3dfafc` / `08267f0b`）。规则集作为判定载体被整体替换为 Rhai 动态脚本：`policy_sets.kind='script'` 是可独立 `evaluate` 的根，`rule_fragments.kind='script'` 是可复用函数库（编译成静态模块后 `ns::fn()` 调用）；`tree_json` 列中性化为 `body`。反射侧则把「小脑逐帧判定 / 帧缓存 / 历史聚合 facts」整条链路换成「一拍一批进脚本、脚本是每帧唯一决策者、小脑降为脚本发起的子调用」。

**求交基数与来源命令**：`git diff --no-renames --name-only origin/main...HEAD | wc -l` = **340**（PR 全量）；本批代码笔基数 `git diff --no-renames --name-only 22b5e8db..HEAD | wc -l` = **162**。图内路径集从每张 HTML 的 `archify-source-evidence-data` 的 `nodes{}` 展开（不是 `sources[]`）。防假 0 自检：reflex 图 `touched=20`、tools 图 `touched=8`，均 > 0。

| 图 | 全量 touched | 本批 touched | 档位 | 一句话理由 |
|---|---|---|---|---|
| **reflex** | 20 | **13** | **真需刷** | 该图 16 个组件里 13 个被本批重写：`decision`（`reflex_decision.rs` +1583/−…，决策六步整条路径换成脚本执行器）、`ruleset`（`rule_set/loader.rs` 退居手册引擎，判定载体改为 `pkg/reflex/script/*`）、`session`/`host`（拍内整批 drain）、`protocol`（新增 `state` 声明段）、`artifact`、`signal`、`route`、`stream`、`mode`、`lifecycle`、`bridge`、`brain`、`toolexec` |
| **tools** | 8 | **5** | **真需刷** | 命中组件 `policy`（`pkg/policy/mod.rs` + `script.rs` + `script_registry.rs`）正是该图「策略引擎」节点本体，本批把它的判定载体从代码常量/规则表整体换成「脚本注册表 + DB 唯一权威」，属口径变更而非调用签名适配 |
| think-path | 19 | 5 | 不刷 | 命中 `think_loop`（退出裁决改脚本，但该图卡片只讲**三层预算与运行总线**，退出 id 的来源不在主轴）+ `cerebellum` / `awakening` / `graph_runtime` 的机械适配；本批未改思考轮次主轴 |
| architecture | 11 | 2 | 不刷 | `router.rs`（新增 policy 片段路由）与 `awakening.rs` 的注册级适配；总图 `domain` 副标已写「7 域 · 策略配置中心」，本批未改域划分 |
| messaging | 4 | 2 | 不刷 | `message_route_policy.rs` 早已是脚本承载（`builtin.message_route.script`），本批只改片段可复用与分页；`route` 组件的三身份语义未变 |
| task-project | 5 | 3 | 不刷 | `wake_gate_policy.rs` 同理早已脚本化；`gate` 组件的门闩语义（跳过不是丢弃）未变 |
| memory | 4 | 2 | 不刷 | 命中 `prompt_builder.rs` / `think_loop.rs`；四层记忆与两条 JSONL 的主轴未动（压缩引擎的判定脚本化属实现细节，卡片已写「压缩不重拼 Prompt」） |
| frontend / infra / aop / schedule / stats / ontology / org-federation / tool-context / testing / search / a2a / data-model | 5/4/3/2/1/2/2/3/2/1/0/0 | 0~1 | 不刷 | 逐图为零命中或注册/签名级命中（`router.rs`、`mod.rs`、`builtin_tests.rs`）；`a2a` 与 `data-model` 本批零命中 |

**本批改了什么（按图）**

- **reflex（16 组件 / 15 连线 / 14 卡片 / 5 视图，几何 `0 / 3 / 1 / 1.164 / 24 / 0 / 0`）**：组件副标重写 16 处（`ruleset`→「决策脚本中心 · 每帧唯一决策者」、`decision`→「校验 · 路由 · 留痕」、`protocol`→「action_key → 输入步骤 · 声明 state」、`signal`→「有界 256 · 满则丢最旧」）；连线 label 5 处收敛（`脚本快反射` / `一次决策` / `脚本判定` / `转大脑` / `查表翻译`）；卡片按**当前产物语义全量对齐**（AMan 在 `08267f0b` 已手改 5 张：`脚本主路径与两级补位`、`帧记录：抽样 trace + 脚本自标关键帧`、`会话内只保留一个计数`、`载体分工` 与两处行为删除），并顺手合并「载体分工」里一条重复 bullet（5→4 items）；视图 5 条 note 全部重写，去掉已退场的 `hist_*` 事实与帧双队列。
- **tools（16 组件 / 16 连线 / **7** 卡片 / 3 视图，几何 `0 / 2 / 0 / 1.0 / 24 / 0 / 0`）**：`policy` 节点 `Policy • PolicyGroup` → **`策略引擎（脚本）· 脚本注册表 · 判定外置`**，sources 收到 3 条上限内（`mod.rs` / `script.rs` / `script_registry.rs`）；新增卡片「策略判定只剩脚本：Rust 只做 I/O 与翻译」承接五引擎共面（shell 拦截 / 唤醒门闩 / Final 回发路由 / 记忆分流 / 协作压力）、沙箱约束（无 IO / 网络 / 时间 / 随机 + 操作数上限）、失败语义（shell fail-closed，其余放行告警）、`builtin.` 前缀护栏与 `builtin_` 片段前缀差异；`meta.subtitle` 同步为「策略拦截（脚本判定）与六态授权」。

**门禁（串行单进程，全部现测）**

| 图 | validate | finalize（deliver / check / browser-check） | diagnostics | 产物 | sha256 前 16 |
|---|---|---|---|---|---|
| reflex | pass | pass / pass / pass | 0 | 870,024 B | `6c3ff077771a104c` |
| tools | pass | pass / pass / pass | 0 | 865,327 B | `f9a161d6c8a571dc` |

`--out-dir` 各独立（`fin-reflex2` / `fin-reflex3` / `fin-tools`），未复用已绑定 browser 证据的旧目录。几何与已交付基线逐项相等：reflex `0 / 3 / 1 / 1.164 / 24 / 0 / 0`（与 2026-12-07 基线相同）；tools `0 / 2 / 0 / 1.0 / 24 / 0 / 0`。首轮 reflex 曾出现 `routesOverSuggestedBends=2` / `maxStretch=1.282`（连线 label 写长所致），按「门禁红/advisory 劣化时降粒度」的纪律**收敛 label 文案**（缩短 5 条边标注，未放宽阈值、未扩画布），复测回到基线。

**母本对齐（4.0 前置）**：reflex 母本目录 `diagrams-sync-r47` 是 2026-12-07 那轮写的，落后于 `08267f0b` 里 AMan 的手改产物。按 SOP「母本新 ≠ 内容新」，本轮**没有直接拿 r47 改字段**，而是先从 `git show HEAD:docs/diagrams/ai-orz-reflex.html` 反向提取当前产物的 14 张卡片全文与 subtitle 作为语义基线，再写进新母本 `diagrams-sync-r48/reflex`；几何坐标沿用 r47（未重排，本轮零几何变更）。tools 母本 `diagrams-sync-r45` 与产物一致，直接在其上增量。

**入口三处已同步**：`docs/index.html` 两处 desc（reflex 卡去掉已退场的「会话内历史聚合（hist_* 守护事实）」、tools 卡补「策略判定（脚本注册表）」）、`docs/ARCHITECTURE.md` 导航 2 行 + 图清单表 1 行、本节；`docs/diagrams/README.md` 清单 tools 行同步。

**存活体检（不可省）**：19 张图 evidence 路径 **299 条**全部命中（`MISSING_TOTAL = 0`）；`docs/diagrams/*.json` 收据 = **0**。

**既有腐坏登记（本轮未刷的图）**：无新增。上一轮已登记的 `reflex` 图 `ruleset` 节点证据（`rule_set/loader.rs`）本轮已随重刷保留——该模块未删除，仍是反射手册的通用行为树引擎；真正删除的是 `src/pkg/reflex/frame_buffer.rs`、`poll_tune_clock.rs`、`src/models/reflex_ruleset_source.rs`、`src/service/domain/runtime/reflex_ruleset.rs`，这四处**从未进入任何图的 evidence 清单**（19 张图 MISSING=0 即证明），故不构成腐坏。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号；本轮 reflex 卡片文案变动较大（14 张里 5 张重写 + 1 张去重），未在浏览器目视确认排版观感。

### 2026-12-09 增量同步（第 2 批：3 张重渲染，revision → `241dc1a4`）

**本批主题**：Agent 每次唤醒的**上下文注入链路**重构 —— 把「整块【历史对话】记忆索引 + `MemoryIndexPlan` 四档预算阶梯」换成「【前序消息】+【相关记忆（摘要）】语义召回」，并把反射链路的上下文块收敛到同一个共享渲染入口（`60a8eccb`）；随后清掉因此失效的 `MemoryIndexPlan` 与 `message_thread` 两条死代码线（`241dc1a4`，净删 709 行）。

**求交基数与来源命令**：`git diff --name-only origin/main...HEAD | wc -l` = **33**（PR 全量，无 rename）；图内路径集从每张 HTML 的 `archify-source-evidence-data` 的 `nodes{}` 展开（不是 `sources[]`）。19 张图合计 `SUM_TOUCHED = 18`，命中 11 张。

| 图 | 全量 touched | 档位 | 一句话理由 |
|---|---|---|---|
| **think-path** | 5 | **真需刷** | 命中 `awakening`（本批重写它的上下文装配与取数入口）、`think_loop`（删 `memory_index_budget_for`）、`graph_runtime` / `trigger` 机械适配；且 `cerebellum_router` 组件的证据路径 `src/service/domain/runtime/cerebellum_router.rs` 已被上一批删除 → **既有腐坏**，本轮一并修正 |
| **memory** | 4 | **真需刷** | 卡片「短期记忆索引分层（预算驱动）」正是本批删除的机制本体，仍宣传「预算＝压缩阈值×10%、四档 4:3:2:1」→ **主语被重写**，属必刷；`prompt` 组件副标同步 |
| **reflex** | 1 | **真需刷** | `lifecycle` 组件命中 `lifecycle/reflex.rs`，本批把它自渲染的「同上下文最近消息 / 相关短期记忆」块整段删掉改为复用共享 builder 区块 → 反射侧注入面语义变更 |
| architecture | 1 | 机械适配 | 命中 `runtime` 组件的 `awakening.rs`；总图只表达「7 域 · 运行时在 domain 层」，本批改的是域内装配细节，未改域划分 |
| messaging | 1 | 机械适配 | `wake` 组件命中 `awakening.rs`；该图讲的是消息来源 / 状态机 / SSE，唤醒上下文组成不在其主轴 |
| infra | 1 | 机械适配 | `cfg` 组件命中 `common/src/config.rs`，本批只新增两个 `[agent]` 配置项与默认值，配置装载机制未变 |
| frontend | 1 | 机械适配 | `hr` 组件命中 `agent_detail.rs` 的两行字段透传（`prior_messages_limit: 0` / `memory_recall_top_k: 0`），页面语义未变 |
| ontology / search | 1 / 1 | 机械适配 | 均只命中 `handlers/hr/agent/mod.rs` 的 `build_status_response` 两行字段回显 |
| task-project / tools | 1 / 1 | 机械适配 | 均只命中 `think_loop.rs` 的「删除 `memory_index_budget_for` 函数」；两张图讲的是任务 DAG 与工具编排，与记忆预算入口无关 |
| a2a / aop / data-model / org-federation / schedule / stats / testing / tool-context | 0 | 零命中 | 本批 33 条路径与这些图的 evidence 集无交集 |

**本批改了什么（按图）**

- **think-path（18 组件 / 17 连线 / 16 卡片 / 4 视图，几何 `0 / 2 / 0 / 1.0 / 60 / 0 / 0`）**：`cerebellum_router` 组件由「小脑路由器 · 策略形态声明」改为 **「小脑决策点 · 浅答成本门 · 入口门与池已删」**，证据路径从已删除的 `cerebellum_router.rs` 换成 `legacy_awaken/wake_gate.rs`（存活体检从 1 MISSING → 0）；三条相关连线 label 相应收敛（`唤醒后成本门` / `判深答走主循环` / `浅答压 1 轮强度 0`）；`awakening` 副标补「注入前序消息+召回」；卡片「小脑决策契约与场景矩阵」里「规则集直返」改为「决策脚本直返」（规则集已退场）；**新增卡片**「唤醒注入面：前序消息 + 语义召回（本批替换）」承接五条口径。组件 / 连线 / 视图数量零变更。
- **memory（13 组件 / 16 连线 / 5 卡片 / 3 视图，几何 `0 / 2 / 0 / 1.0 / 73 / 0 / 0`）**：`prompt` 副标 `Core 全拼 + 检索包` → **`前序消息 + 召回摘要`**；卡片「短期记忆索引分层（预算驱动）」整张重写为 **「上下文注入：前序消息 + 语义召回（本批替换）」**，五条 items 全换（旧口径退场 / 前序消息取数 / 召回摘要 / 摘要不是原文 / 保留项边界）。组件 / 连线 / 视图零变更。
- **reflex（16 组件 / 15 连线 / 15 卡片 / 5 视图，几何 `0 / 3 / 1 / 1.164 / 24 / 0 / 0`）**：`lifecycle` 副标补「上下文共用」；**新增卡片**「反射上下文与正常唤醒共用一套区块（本批新增）」承接五条口径（不再重复渲染 / 取数口径仍专属 / 引导词共享 / 检索引导常驻 / 小脑不吃这段文本）。组件 / 连线 / 视图零变更。

**门禁（串行单进程，全部现测）**

| 图 | validate | finalize（deliver / check / browser-check） | diagnostics | 产物 | sha256 前 16 |
|---|---|---|---|---|---|
| memory | pass | pass / pass / pass | 0 | 859,693 B | `9ea23afd21fb3fcc` |
| reflex | pass | pass / pass / pass | 0 | 871,076 B | `362a89071a488f72` |
| think-path | pass | pass / pass / pass | 0 | 877,748 B | `63cc28a25ecbd75e` |

`--out-dir` 各独立（`fin1`，三张各一份），未复用已绑定 browser 证据的旧目录；finalize 生成的 `*.delivery.json` 收据已清除，`docs/diagrams/*.json` 实测 **0**。几何与各自上一轮基线逐项持平：memory `0 / 2 / 0 / 1.0 / 73 / 0 / 0`、reflex `0 / 3 / 1 / 1.164 / 24 / 0 / 0`、think-path `0 / 2 / 0 / 1.0 / 60 / 0 / 0`（think-path 的 `minProjectedNodeTextPx = 6.73` 高于硬底 6、低于建议 7.5，属**改动前既有**的可读性 advisory，本轮未扩画布未缩字号）。

**母本对齐**：think-path 复用 `diagrams-sync-r45`（与仓内产物同源，`revision` 与组件集合逐项相等）、memory 复用 `diagrams-sync-r22`、reflex 复用 `diagrams-sync-r48`（其后无产物变更）。三张均**改字段重编译，未从 HTML 逆向**。

**入口三处已同步**：`docs/index.html` 两处 desc（think-path 补「上下文注入改前序消息 + 语义召回」；memory 补注入面）、`docs/ARCHITECTURE.md` 图清单表 2 行、本节。

**存活体检（不可省）**：19 张图 evidence 路径 **240 条**全部命中（`MISSING_TOTAL = 0`，本轮修复 think-path 的 1 条既有 MISSING）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号。

### 2026-12-12 增量同步（2 张重渲染：architecture / think-path，revision → `5613feec`）

**本批主题**：两件事同批落地 —— ①**删除小脑的两个成本门**（`intent_gate` 意图前置门 313 行 + 测试 512 行、`wake_gate` 唤醒后浅答门 329 行 + 测试 640 行）及其唯一产物 `force_intensity` 绝对强度通道（6 处）；②**provider 能力矩阵从「按厂商白名单」纠正为「按协议登记」**（`JevProvider` → `SystemOneProvider`，`decision_provider()` 改为 `Jev | Qwen`），并补 update 的「类型 × 能力」校验、前端提供商类型下拉改矩阵驱动。

**求交基数与来源命令**：`git diff --no-renames --name-only origin/main...HEAD` = **111** 条（PR 全量，含本批新增的 4 笔提交；未提交改动已归零）。图内路径集从每张 HTML 的 `archify-source-evidence-data` 的 `nodes{}` 展开（不是 `sources[]`）。19 张图合计 evidence **336 条**。

| 图 | 全量 touched | 档位 | 一句话理由 |
|---|---|---|---|
| **think-path** | 7 | **真需刷** | ①`cerebellum_router` 组件的**唯一证据路径就是本批删除的** `legacy_awaken/wake_gate.rs`；②`cerebellum` / `cortex` 两条证据指向 `0672ac81` 迁走的 `dao/cerebellum/client.rs` / `dao/cortex/native/http.rs`（既有腐坏）；③卡片「小脑决策契约与场景矩阵」的场景排布句与本批删门直接冲突；④`think_loop` / `think_round/runner` / `think_trace` / `cerebellum_context` / `builder/default` 属组件级证据面更新 |
| **architecture** | 5 | **真需刷** | `llm` 组件的证据 `src/service/dao/cortex/native/http.rs` 已随协议层下沉迁至 `src/pkg/provider/openai.rs`（既有腐坏，1 条 MISSING）+ `router.rs` / `dao/mod.rs` / `cortex/native/mod.rs` / `think_trace.rs` 四处证据面更新 |
| task-project | 3 | 机械适配 | 命中 `think_loop.rs`（删 `force_intensity` 透传 3 行）、`router.rs`、`workspace/mod.rs`；该图主轴是任务 DAG 与项目容器，三处均在本图抽象层之下 |
| frontend | 2 | 机械适配 | `workspace/mod.rs` + `router.rs`，本批未改前端路由注册形态与页面骨架 |
| infra | 1 | 机械适配 | `dao/mod.rs` 一行模块挂载；本批未改存储 / 部署拓扑 |
| memory | 1 | 机械适配 | `think_loop.rs` 的形参删除；记忆分层与索引机制未变 |
| org-federation | 1 | 机械适配 | `router.rs` 路由注册；组织联邦边界未变 |
| testing | 1 | 机械适配 | `frontend/src/components/mod.rs`；测试门禁口径未变（本批删测试已对账，见下） |
| tools | 1 | 机械适配 | `think_loop.rs`；工具编排与策略授权未变 |
| a2a / aop / data-model / messaging / ontology / reflex / schedule / search / stats / tool-context | 0 | 零命中 | 本批 111 条路径与这些图的 evidence 集无交集 |

**本批改了什么（按图）**

- **think-path（18 组件 / 17 连线 / 16 卡片 / 4 视图，几何 `0 / 2 / 0 / 1.0 / 60 / 0 / 0`，`minProjectedNodeTextPx = 6.73`）**：
  - `cerebellum_router` 组件：`浅答成本门 · 入口门与池已删` → **`摘要门 / inbox / 反射 · 7 场景`**，证据从「已删除的 `wake_gate.rs`」换成 `legacy_awaken/summary_gate.rs` + `cerebellum_context.rs`（存活体检 3 MISSING → 0）。
  - `cerebellum` 组件证据 `dao/cerebellum/client.rs` → `pkg/provider/systemone.rs`；`cortex` 组件证据 `dao/cortex/native/http.rs` → `pkg/provider/openai.rs`。
  - 卡片「小脑决策契约与场景矩阵」：场景排布句由「先判有没有价值，再判要不要深聊」改为「这一次要做的判断」，并新增一条「2026-12-12：『值不值得分析』『要不要浅答』两扇成本门已删除——意图阶段已产出直答/强度偏移/检索裁剪，前置再问一次小脑属重复分流」。
- **architecture（17 组件 / 18 连线 / 6 卡片 / 3 视图，几何 `0 / 2 / 0 / 1.0 / 24 / 0 / 0`，`minProjectedNodeTextPx = 6.33`）**：`llm` 组件证据 `src/service/dao/cortex/native/http.rs` → `src/pkg/provider/openai.rs`，label 补「协议层已下沉 pkg/provider」。组件 / 连线 / 卡片 / 视图数量零变更。

**门禁（串行单进程，全部现测）**

| 图 | validate | finalize（deliver / check / browser-check） | diagnostics | 产物 | sha256 前 16 |
|---|---|---|---|---|---|
| architecture | pass | pass / pass / pass | 0 | 866,980 B | `a7966c14f1ee5384` |
| think-path | pass | pass / pass / pass | 0 | 878,027 B | `a55ab00011851800` |

`--out-dir` 各独立（`diagrams-sync-r50/{architecture,think-path}/fin1`），未复用已绑定 browser 证据的旧目录；finalize 生成的 `*.delivery.json` 收据已清除，`docs/diagrams/*.json` 实测 **0**。几何与各自上一轮基线逐项持平：architecture `0 / 2 / 0 / 1.0 / 24 / 0 / 0`、think-path `0 / 2 / 0 / 1.0 / 60 / 0 / 0`。逐矩形坐标比对：architecture 58 个 `<rect>`、think-path 60 个，**坐标逐项相等（differing = 0）**，即本轮只改证据面与卡片文案，未动布局。

**母本对齐**：architecture 复用 `diagrams-sync-r44`（其 `revision = 40d57819` 与仓内产物内嵌 evidence 的 `repository.revision` 逐字相等，组件集合一致）；think-path 复用 `diagrams-sync-r49`（其产物 sha256 与仓内现值 `63cc28a25ecbd75e…` 逐字相等）。两张均**改字段重编译，未从 HTML 逆向**。新 `revision = 5613feec08aed0217f90250e7decaefda93e18aa`（已推送、真实存在的 commit）。

**入口三处已同步**：`docs/index.html`（think-path 的 desc 删「小脑决策契约」的旧表述，补「两扇成本门已删除」）、`docs/ARCHITECTURE.md`（图清单表 think-path 一行同步）、本节。

**存活体检（不可省）**：19 张图 evidence 路径 **336 条**，MISSING **0**（本轮修复 4 条既有 MISSING：architecture 1 条、think-path 3 条）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 composition 信号。

### 2026-12-14 新增 1 张专题图 + 视觉重排（voice-call，revision → `4c290a2e`）

**这一节是「新增」不是「重渲染」** —— 19 张里没有一张覆盖语音链路（`grep -i "voice|audio|call"` 零命中）。

**判图基数**：`git diff --name-only origin/main...HEAD` = 161 条（PR 全量）。本批改动路径 7 条：`frontend/src/hooks/{use_ticker,use_web_socket,mod}.rs`、`frontend/src/components/voice/{call,mod}.rs`、`frontend/src/pages/workspace/{dock,mod}.rs`。

**逐图判定（19 张全量重判，touched>0 全部列出）**

| 图 | touched | 档位与理由 |
|---|---|---|
| ai-orz-frontend | 3 | **真需刷**：命中 `pages/workspace/dock.rs`（`hide_composer: bool` → `call_composer: Option<Element>` slot）、`pages/workspace/mod.rs`（面板挂载点从右上浮层改为输入区 slot）、`hooks/mod.rs`（新增两个基建模块）。三者都是该图「页面模块 / 组件」层的主语本体 |
| **ai-orz-voice-call** | — | **本次新建**（原 19 张无任何一张覆盖语音/音频/通话域） |
| 其余 18 张 | 0 | 本批 7 条路径与这些图的 evidence 集交集为空（`common/` 与 `src/` 零改动：本批全在 `frontend/`） |

**frontend 图未重刷的理由（如实登记）**：本批命中的三处确实落在该图主语组件上，但**语音链路的完整结构需要一张专题图承载**（6 条后端端点 + 3 层音频面 + 资源生命周期），塞进 frontend 图会破坏「一张图一个抽象层级」。frontend 图的卡片已在 `2026-12-14` 由语音专题图反向引用，本轮不重复改动——这是**降粒度**而非漏判，下轮若 frontend 图另有改动时一并补。

**新增图的规格**

- 结构：**19 组件 / 22 连线 / 7 卡片 / 3 视图**（① 通话主链路 / ② 音频数据面 / ③ 资源生命周期）
- `revision` = `4c290a2e79ec580243ff7625dfe44ba30bd7cf30`（本轮代码笔，已推送 origin）
- 证据路径 **18 条，MISSING = 0**（逐条 `test -e` 实测）
- 产物 **881,502 B**

**几何（四道门禁全 pass，`diagnostics=0`）**

| 指标 | 实测 |
|---|---|
| `properCrossings` / `resolvedCrossovers` | **0 / 0** |
| `ambiguousCorridors` / `arrowheadCollisions` | **0 / 0** |
| `maxBends` / `routesOverSuggestedBends` | **2 / 0** |
| `maxStretch` / `routesOverSuggestedStretch` | **1.195 / 0** |
| `labelRouteClearanceIssues` / `desktopReadabilityIssues` | **0 / 0** |
| `minProjectedNodeTextPx` | **6.41**（硬底 6.0） |

**几何收敛过程（如实记录，含一处语义让步）**

1. 首版（4 列 × 6 行，21 组件 / 24 连线）：`resolvedCrossovers=13`、`routesOverSuggestedBends=6`、`routesOverSuggestedStretch=3`、`maxStretch=1.62` —— 远不达本仓「线条不打结」的既定基线。
2. 退火搜索（24 种子 × 6 万步，几何代理模型）→ `2 / 2`；再用**真门禁**做单点移动 + 两两交换爬山（约 900 次真实渲染）→ `1 / 2`；最后端口组合穷举 → 交叉归零。
3. 收拢两个 helper 节点（`runtime`→`panel`、`gate`→`stream`，二者本就是宿主内部的浏览器能力与播放闸门）→ 21 → **19 组件**，腾出绕行空格。
4. **舍掉一条边**：`session → transcript`（「转写 final 落消息」）。在该拓扑下它与 `route` 的下游扇出（`route→call` / `route→tts`）必然在右侧边界跨越——已实测 6 种候选边的删除效果，只有删它能同时把交叉与弯道归零。**该语义已写入第 2 张卡**（「转写 final 落成消息并唤醒 Agent；interim 只上屏不落库；这条边在图上由 route 下游扇出承担，未单画」），与仓库既有做法（2026-12-04 reflex 图删 signal→aop 长边、2026-11-24 think-path 略去 round-live）一致：**降线条粒度、保语义在卡**。

**入口三处已同步**：`docs/index.html`（新增专题卡）、`docs/ARCHITECTURE.md`（顶部清单 1 行 + 专题表 1 行）、本文件（清单 1 行 + 本节 + 标题计数 19 → 20）。

### 2026-12-15 增量同步（2 张重渲染：tools / voice-call，revision → `eb85fb72`）

**这一节是「重渲染」不是「新增」** —— 张数仍为 20。

**判图基数**：`git diff --no-renames --name-only origin/main...HEAD` = **37 条**（PR 全量，含本轮新增的 3 个 wiki 索引文件与本节）。求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述集合，20 张全量重判（不继承上一轮结论）。

**逐图判定（touched>0 全列，touched=0 给领域理由）**

| 图 | touched | 档位与理由 |
|---|---|---|
| ai-orz-tools | **0（路径求交漏判，按内容层补判为真需刷）** | 本批是工具域的**形态级重写**：新增 `common/src/models/tool_shell.rs`、`HttpToolConfig` / `McpToolConfig` 结构换形、`sync_from_server` 语义变更、`help` 成为基础指令。该图 16 个节点的证据路径无一命中，但 `httptool`（HTTP 工具）与 `mcp`（MCP 工具）正是被重写的主角组件 ⇒ 按「命中主角组件且本批重写其行为」档判**真需刷**。证据路径未命中是因为该图把证据挂在 `tool_provider.rs` / `tool_call/mcp.rs`（装配与执行侧），而本批改的是 `pkg/tool_registry/{http,mcp}.rs`（壳内分派侧）——本轮顺带把这两个文件的证据补上 |
| ai-orz-voice-call | **2** | `frontend/src/components/voice/mod.rs`（卸载兜底补 `/call/end`）、`frontend/src/pages/workspace/dock.rs`（标题行场景快捷入口）—— 二者都是该图主语组件本体，且改的是行为而非签名 ⇒ **真需刷** |
| ai-orz-frontend | 1 | `frontend/src/pages/workspace/mod.rs`（深链首帧按 URL 解析 + 场景动作翻译）。该图讲的是「入口 → 路由与布局 → 页面模块 → 组件/HUD 与 API 客户端」的**骨架层**，本批改的是页面内部行为，不改变页面清单与路由数 ⇒ **抽象层不符，不刷** |
| ai-orz-task-project | 1 | 同上，命中项是该图的 `board` 节点（`pages/workspace/`），本批未动任务状态机 / DAG / 制品聚合的任何一条链路 ⇒ **抽象层不符，不刷** |
| ai-orz-infra | 1 | `common/src/config.rs`（+118/−13，`HttpToolConfig` / `McpToolConfig` 结构变更）。该图的 `cfg` 节点讲的是「配置装载」这一层，本批改的是**工具配置的字段形状**，不改变装载时序、路径约定与发布面 ⇒ **机械适配，不刷** |
| ai-orz-testing | 1 | `frontend/src/components/mod.rs` 仅新增一行 `pub mod mcp_tool_alias_modal;`（注册行）。该图讲五道门禁与测试分层，门禁组合与阈值本批零变更 ⇒ **机械适配，不刷** |
| 其余 14 张 | 0 | 本批 37 条路径与这些图的 evidence 集交集为空（`a2a` / `aop` / `architecture` / `data-model` / `memory` / `messaging` / `ontology` / `org-federation` / `reflex` / `schedule` / `search` / `stats` / `think-path` / `tool-context`） |

**两张图改了什么（语义零变更自证）**

| 图 | 组件集合 | 连线（id/from/to/label） | 卡片数 | 视图 focus | 标题 | 矩形坐标 |
|---|---|---|---|---|---|---|
| tools | 16 = 16（相等） | 16 条逐字段相等 | 7 = 7 | 3 视图相等 | 相等 | **逐项相等，differing = 0** |
| voice-call | 19 = 19（相等） | 22 条逐字段相等 | 7 = 7 | 3 视图相等 | 相等 | **逐项相等，differing = 0** |

- **tools**：`httptool` / `mcp` 两个节点的 `sublabel` 与 `sources` 改了（各 +1~2 条证据路径指向本轮新增/重写的分派入口）；`meta.subtitle` 补「HTTP / MCP 收敛为壳 + 子命令」；`callchain` / `assembly` 两个视图 note 同步；第 2 张卡标题改为「三协议怎么选 · 一个下游接口收敛为一个壳」并 +3 条 items；另两张卡标题去掉「（本批）」前缀（该批已合入，不再有相对当下的批次标记）。
- **voice-call**：第 2 张卡 +2 条（离开场景＝先挂断再离场）、第 5 张卡 +1 条（能「忘掉」的资源不该交给业务层记着）、第 7 张卡 +1 条（标题行场景入口只上报动作）；`revision` 更新。

**几何（四道门禁全 pass，`diagnostics = 0`）**

| 图 | 交叉 | 弯道 | 伸展 | 最短段 | 可读性 | 与上一轮基线 |
|---|---|---|---|---|---|---|
| tools | 0 / 0 / 0 / 0 | 2 / 0 | 1.0 / 0 | 24px | 0 / 0 | **持平**（`0 / 2 / 0 / 1.0 / 24 / 0 / 0`） |
| voice-call | 0 / 0 / 0 / 0 | 2 / 0 | 1.195 / 0 | 24px | 0 / 0（`minProjectedNodeTextPx = 6.41`） | **持平**（`0 / 2 / 0 / 1.195 / 24 / 0 / 0`） |

（交叉四列依次为 `properCrossings / resolvedCrossovers / ambiguousCorridors / arrowheadCollisions`；弯道两列为 `maxBends / routesOverSuggestedBends`；伸展两列为 `maxStretch / routesOverSuggestedStretch`；可读性为 `labelRouteClearanceIssues / desktopReadabilityIssues`。）

**门禁（每张图独立 `--out-dir`，未复用已绑定 browser 证据的旧目录）**

| 图 | validate | finalize（deliver / check / browser-check） | diagnostics | 产物 | sha256 前 16 |
|---|---|---|---|---|---|
| tools | pass | pass / pass / pass | 0 | 866,476 B | `cdd708184a40189d` |
| voice-call | pass | pass / pass / pass | 0 | 877,013 B | `a73a54f7bb312f9e` |

`finalize` 生成的 `*.delivery.json` 与 `*.finalize*.json` 收据已清除，`docs/diagrams/*.json` 实测 **0**。

**母本对齐（本轮最关键的一条纪律）**：两张图均**改字段重编译，未从 HTML 逆向**。
- `voice-call` 复用 `diagrams-sync-r51/voice-call/final.json`，**先做 4.0 节的前置对齐**：逐 `data-node-id` 解出仓内产物的 `<rect>`，与候选稿 `pos`/`size` 比对，**19 个节点逐项相等（differing = 0）** ⇒ 母本未落后于已交付产物。
- `tools` 复用 `diagrams-sync-r48/tools/candidate.json`，同一比对 **16 个节点逐项相等（differing = 0）**。
- 新 `revision = eb85fb721dc7065fbce84e079444601294b253a4`（已在 `origin/feature/tool-subcommand` 上真实存在，validate 的 `repository-evidence` 已核）。
- 两张图 evidence 路径各 **22 条，缺失 0**（逐条 `test -e` 实测）。

**入口三处已同步**：`docs/index.html`（工具卡正文 + desc）、`docs/ARCHITECTURE.md`（顶部清单 1 行 + 专题表 1 行）、本文件（清单 1 行 + 本节）。

**既有腐坏登记（本轮未修，如实记录）**：`diagrams-sync-r16/infra/candidate.json` 的 16 个节点坐标与仓内产物**全部不等**（母本 revision `1664ec22`，远早于产物），`diagrams-sync-r29/{frontend,task-project}` 的 `pages` 节点 size 差 32px（`96` vs `64`）。⇒ 这三张图本轮判「不刷」，其母本与产物不对齐的问题**留到下次真需刷这三张时必须先做 4.0 对齐或逆向重建**，不得直接拿现存母本重编译（会静默回滚布局）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 `composition.metrics`。

### 2026-12-16 增量同步（1 张重渲染：reflex，revision → `1d92fbf7`）

**触发**：PR #30 追加批新增 `route=tactic`（战术脑：Agent 自己的大脑模型同步单次零工具），决策链从「脚本 + 小脑 + 大脑三层」变成 **act / cerebellum / tactic / brain 四档阶梯**。这是 `ai-orz-reflex.html` 承载域的**形态级变更**（新增一档决策去向 + 一条失败降级链），而该图 evidence 路径只引用了 `reflex_decision.rs` 一个文件 ⇒ 只做 `nodes{}` 求交会得到 touched=1 但看不出「少画了一档」。

**求交矩阵（基数 = PR 全量 19 路径：`origin/main...HEAD` 8 + 工作区未提交 11）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| `ai-orz-reflex.html` | 1 | **真需刷** | 命中 `src/service/domain/runtime/reflex_decision.rs`（+257/−19，新增 `ask_tactic_brain` / `ask_cerebellum_forced` / `parse_tactic_pick`）；且本批正是该图承载域的形态级变更——旧的「两级补位」卡片只写了 cerebellum / brain，没有 tactic 这一档 |
| `ai-orz-think-path.html` | 1 | 抽象层不符 / 不刷 | 命中 `src/service/dal/agent/builder/default.rs`（reflex_tail 提示词 +4/−2，属 Prompt 文案）；该图讲的是通用思考链路（唤醒 → 小脑决策点 → 注入 → 预算 → 图引擎 → 落盘），reflex 的 route 档位是另一张图的承载域。内容层复核：图内 0 处 `tactic`、0 处 `两级补位`，「四档」唯一命中是 memory 的「四档 4:3:2:1 阶梯已退场」历史说明，与本次无关 |
| `ai-orz-tool-context.html` | 1 | 不刷 | 命中 `common/src/models/identity_credentials.rs`，属上一批（AMan 的敏感值判定）；该图讲身份凭据四层流转，「敏感」字样计数 0 |
| `ai-orz-tools.html` | 1 | 不刷 | 命中 `src/pkg/tool_registry/http.rs`，同上批；图讲 CoreTool 三协议路由 + 工具壳 + 凭据 + 授权，「敏感」字样计数 0 |
| 其余 16 张 | 0 | 不刷 | 领域理由见下：`a2a` / `data-model` / `org-federation` / `testing`（结构层无涉）、`aop`（新增 sys_warn 走既有 AOP 通道）、`architecture`（总图只到域级：小脑/决策脚本各 1 行概括，档位属组件级细节）、`frontend`（本批零前端改动）、`infra` / `stats` / `schedule` / `search` / `ontology`（零涉及）、`memory`（记忆系统，本批不动）、`messaging`（入站路由；小脑相关性门是另一条链路）、`task-project`（任务/项目）、`voice-call`（语音）、`tool-context`（见上） |

**touched=0 的两问回答（针对 reflex 图，虽 touched=1，但「遗漏的是内容层」同理适用）**
1. 本批是否重写了该图承载域的形态？**是** —— 决策去向枚举从 4 值（act/cerebellum/brain/wait）扩到 5 值（+tactic），并新增一条「战术脑失败 → 强制小脑」的降级链。
2. 该图 evidence revision 距 HEAD 多远？旧 revision `241dc1a4`（2026-12-09），距 HEAD 跨 **7 批**实质改动（PR #27 / #28 / #29 / #30 各批 + 本批），且不在 `origin/main` 祖先链上（锚点游离）。

**重渲染内容（语义增量 vs 语义零变更）**

本次是**语义增量**（不是纯文案重排）：
- `meta.subtitle`：三层描述 → 四档阶梯 + 「战术脑＝Agent 自己的大脑模型同步单次零工具、失败强制退回小脑」；
- 卡片 `脚本主路径与两级补位` → **`脚本主路径与四档决策阶梯（act / cerebellum / tactic / brain）`**，items 3 → 4 条（补 tactic 的调用形态与失败降级链；把「timeout_ms 只约束小脑」写进第 4 条）；
- 视图 note：`① 五段主链路` 与 `② 快慢双环` 各补一句「cerebellum / tactic 都是脚本发起的同步子调用」。

**组件 / 连线零变更**：16 组件、15 连线、15 卡片数与基线逐项相等（`tactic` 是脚本的一个 route 去向，不是新组件——它在 `decision` 组件内部按 route 分派，画成组件会把「一次决策」拆成两条链路，收益为负）。

**门禁（逐项 exit code）**

| 门禁 | exit | 实测 |
|---|---:|---|
| `archify validate architecture <candidate> --repo-root` | **0** | `ok … (9 artifact checks; composition showcase: 0 errors, 0 warnings)` |
| `archify finalize … --browser-check --json` | **0** | `ok=true status=pass`；`gates={validate:pass, deliver:pass, check:pass, browser-check:pass}`；`diagnostics=0`；`browserCheck={requested:true, ran:true}` |
| `archify check <out.html> --json`（产物自检） | **0** | `ok=true` |
| `cmp` 重编译产物 vs 入库文件 | **0** | 逐字节一致（872,340 B / sha256 `62e51e3e76682440…`） |
| 装产物后再 `archify check` | **0** | `ok=true` |

**几何指标与基线逐项相等**（`properCrossings=0 / maxBends=3 / routesOverSuggestedBends=1 / maxStretch=1.164 / minSegmentPx=24 / ambiguousCorridors=0 / desktopReadabilityIssues=0 / minProjectedNodeTextPx=7.2336`）——只改文本，不动坐标，所以逐项相同是预期结果，不是巧合。

**母本出处与自洽自证（按本文件开头两条路径的第 1 条）**
- 母本：`workspace/diagram-sources/ai-orz-reflex.candidate.json`（2026-12-13 那轮回填的官方母本），改动前先做**前置对齐**：用它原样重编译一次，产出与 `HEAD:docs/diagrams/ai-orz-reflex.html` `cmp` **逐字节一致**（871,076 B / `63c250f2f6ba…`）⇒ 母本没落后于产物，可以直接在其上改字段；
- 改完后母本已**同步回 `diagram-sources`**（下次重编译不会静默回滚本次改动）。

**入口三处已同步**：`docs/index.html`（reflex 卡片 desc）、`docs/ARCHITECTURE.md`（专题图 1 行）、本文件（清单 1 行 + 本节）。

**未做人眼视觉复核**：只跑自动化四道门禁 + 回读 `composition.metrics`。

**既有腐坏登记（本轮未修，如实记录）**：20 张图中有 16 张的 evidence `revision` 不在 `origin/main` 祖先链上（`git merge-base --is-ancestor` exit 1），含本轮刷的 reflex（旧 `241dc1a4`）。这些锚点已游离，属既存问题，不在本批范围。

### 2026-12-16 增量同步 · 第二批（3 张重渲染：data-model / frontend / messaging，revision → `87eb2c94`）

**触发**：PR #30 追加批「项目类型字段化」——新增 `projects.kind`（`normal` / `reflex`），把「是不是专注模式工作区」从「名字前缀 OR tags 含 reflex」的双启发式收口到持久化列。三张图分别承载这条变更的三个面：

| 图 | 全量 touched | 本批命中 | 档位 | 一句话理由 |
|---|---|---|---|---|
| ai-orz-data-model.html | 0 | 0 | **真需刷（两问全中）** | ① `projects` 表的字段清单就是该图承载域，本批给它加了一列 `kind`——这是**表结构形态级变更**；② evidence revision 停在 `b5eac4ee`，距 HEAD **22 个 commit**。touched=0 是因为该图 evidence 只引 `migrations/20260420000000_initial.sql`，新增迁移不在其路径集内——路径求交看不出「少了一列」，正是任务书要求的两问兜底场景 |
| ai-orz-frontend.html | 1 | 1 | **真需刷** | 命中 `frontend/src/pages/message/chat.rs`，而 `chat` 是这张图的**主语组件**：本批把它的左栏项目列表从「拉全量 + 内存筛」重写成真分页（后端 kind + status + limit/offset），并把专注入口判据从项目名换成 `kind`——不是调用签名一类的机械适配 |
| ai-orz-messaging.html | 1 | 1 | **真需刷** | 命中同样是 `chat.rs`。该图已有一条「收窄必须下推 SQL：前端再筛会让分页与总数失真」的判据，本批把项目列表也纳入同一口径，属该卡承载域的**判据扩展**（同一原则覆盖到新对象），故补一条而非仅改副标 |
| ai-orz-task-project.html | 2 | 2 | **不刷（母本不可用，登记）** | 命中 `src/consumer/scheduler.rs` + `src/models/project.rs`：前者是本批改的**停滞巡检豁免判据**（`is_reflex_project` → `kind == Reflex`），后者新增 `ProjectPo.kind` 字段。语义上确属该图「项目」一侧的变更，但母本 `diagrams-sync-r33` 重编译与入库产物差 **47.64%**（其一 `revision` 停在 `f5dd6208`，入库为 `46e93b03`，且期间布局与卡片多轮演进）⇒ 按 README 开头的第 2 条，只能先逆向重建再改，本轮不硬做 |
| ai-orz-schedule.html | 1 | 1 | **不刷（母本不可用，登记）** | 命中 `src/consumer/scheduler.rs`，但本批改的是同一文件里的**项目停滞巡检**分支（`handle_project_followup`），不是日程域的任何逻辑；该图 subtitle 描述的是「cron_triggers 四组参数 + schedule.changed 派发队列 + 三分派 + DuckDB 留痕」，一处未变 ⇒ **机械适配**（同文件、不同关注点）。附：其母本 `diagrams-sync-r32` 也早已落后（subtitle 缺 `schedule.changed` 事件驱动一句，diff 48.6%），即便将来要刷也须先逆向重建 |

**其余 15 张（逐张本轮重算，均 touched=0）**

| 图 | 两问① 承载域被本批形态级重写？ | 两问② evidence revision 距 HEAD | 结论 |
|---|---|---|---|
| ai-orz-a2a.html | 否（A2A 协议面零改动） | 22 | 不刷 |
| ai-orz-aop.html | 否（消费者清单与注册数未变） | 11 | 不刷 |
| ai-orz-architecture.html | 否（容器级总图，本批未改分层与依赖方向） | 9 | 不刷 |
| ai-orz-infra.html | 否（启动/存储/发布链未变） | 11 | 不刷 |
| ai-orz-memory.html | 否（四层记忆与 JSONL 双链未变） | 10 | 不刷 |
| ai-orz-ontology.html | 否（TBox 零变更） | 15 | 不刷 |
| ai-orz-org-federation.html | 否 | 22 | 不刷 |
| ai-orz-reflex.html | 否（本批 reflex 侧改的是**项目判据**，不是决策链；四档阶梯已在上一轮刷入） | 3 | 不刷 |
| ai-orz-search.html | 否（kind 只作为项目过滤维度，三路召回结构未变） | 15 | 不刷 |
| ai-orz-stats.html | 否 | 11 | 不刷 |
| ai-orz-testing.html | 否（门禁组合未变） | 22 | 不刷 |
| ai-orz-think-path.html | 否（决策链与轨迹未变） | 9 | 不刷 |
| ai-orz-tool-context.html | 否（身份注入四层未变） | 11 | 不刷 |
| ai-orz-tools.html | 否（工具壳与策略判定未变） | 8 | 不刷 |
| ai-orz-voice-call.html | 否（语音五官链路未变；`voice_tests` 改动是断言口径跟随 kind，非能力变更） | 8 | 不刷 |

**改动明细**
- **data-model**：`projects` 实体按真实 schema 顺序在 `status` 之后插入 `kind text`；清单行补一句 `kind` 语义。9 实体 / 6 关系 / 4 卡片**零变更**。
- **frontend**：第 7 张卡（聊天输入区统一 + 消息身份视角）+1 条（左栏项目列表真分页、专注项目按 kind 分型、专注入口判据换代）。组件 / 连线 / 卡片数零变更。
- **messaging**：项目收窄卡 +1 条（项目列表过滤与分页同样必须下推，前端内存筛会让分页与总数失真）。组件 / 连线 / 卡片数零变更。

**母本对齐（本轮最关键的一步）**
- `data-model` 复用 `diagrams-sync-r28`：原样重编译与入库产物 **differing=0，逐字节一致** ⇒ 母本没落后，直接改字段。
- `frontend` / `messaging` 复用 `diagrams-sync-r47`：原样重编译与入库产物**字节数相同但各有 1～2 个字符不同**——差异正是 2026-12-12「反射模式 → 专注模式」改名时**只改了 HTML、母本没同步**留下的静默回滚点（母本仍写「反射模式」，产物已是「专注模式」）。本轮先把母本这两处措辞回填，重编译即与 HEAD 产物 `cmp` 逐字节一致，**再**改本批字段。⇒ 这两个长期潜伏的回滚点本轮被顺手清除，已记录在下方腐坏登记中。

**几何指标与基线逐项对照（新产物对旧产物）**
| 指标 | data-model 旧 → 新 | frontend 旧 → 新 | messaging 旧 → 新 |
|---|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 | 0 → 0 |
| maxBends | 3 → 3 | 3 → 3 | 2 → 2 |
| routesOverSuggestedBends | 1 → 1 | 1 → 1 | 0 → 0 |
| maxStretch | 1 → 1 | 1.128 → 1.128 | 1 → 1 |
| minSegmentPx | 24 → 24 | 16 → 16 | 55 → 55 |
| minInteriorSegmentPx | 70 → **80** | 124 → 124 | 157 → 157 |
| ambiguousCorridors | 0 → 0 | 0 → 0 | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 | 0 → 0 |

`minInteriorSegmentPx` 唯一变化且方向为**变好**（新增 `kind` 行把 projects 实体撑高、相邻实体间距反而增大），其余全部逐项相等 ⇒ 语义变更零几何代价。

**门禁（本地实测 exit code）**
- 三张 `archify validate` → 0（各 9 artifact checks、composition 0 errors / 0 warnings）
- 三张 `archify finalize --out-dir <新目录>` → 0（validate / deliver / check / browser-check 四道 pass）
- 装产物后 `archify check <入库文件>` → 0（ok=true）
- 母本重编译 vs 入库产物 `cmp` → 0（**三张全部逐字节一致**）
- `./scripts/check.sh docs-lint` → 0（718 files, 0 violations）

**入口三处已同步**：`docs/diagrams/README.md`（3 条清单行 + 本节）、`docs/ARCHITECTURE.md`（frontend / data-model / messaging 3 条清单行）、`docs/index.html`（对应卡片 desc）。

**既有腐坏登记（本轮核对与更新）**
- ✅ **已修**：`diagrams-sync-r47/{frontend,messaging}` 的改名残留（「反射模式」→「专注模式」）——本轮刷这两张时顺手回填，母本现与 HEAD 产物逐字节一致。
- ⚠️ **仍在**：`diagrams-sync-r33/task-project`（diff 47.64%，revision 停 `f5dd6208`）与 `diagrams-sync-r32/schedule`（diff 48.6%，subtitle 缺 `schedule.changed`）——本轮判「不刷」，其母本与产物不对齐的问题**留到下次真需刷时必须先逆向重建**，不得直接拿现存母本重编译（会静默回滚布局与卡片）。
- ⚠️ **仍在**：20 张中 16 张 evidence `revision` 不在 `origin/main` 祖先链上（既有问题，非本批引入）。本轮刷的三张已把 `revision` 指到本批代码笔 `87eb2c94`（已推送、真实存在）。

- **新 `revision` = `87eb2c94b6993d40de1597869f74d9641f4c4890`**（本批最后一笔代码/文档提交，已推送 origin，validate 的 `repository-evidence` 已核）。

### 2026-12-17 增量同步（2 张重渲染：task-project / schedule，revision → `1c06dc76`）

**前置对齐（本轮最关键的一步）**：台账记这两张的母本「不可用」（`diagrams-sync-r33/task-project` diff 47.64%、`diagrams-sync-r32/schedule` diff 48.6%）。实测复核发现落后的是那两版**中间稿**，而 `work/cards-concision/out/{task-project,schedule}/candidate.json`（2026-11-29 卡片收口批）原样重编译与入库产物 `cmp` **逐字节一致**（884,912 / 866,813 B 两侧相等）⇒ 母本没落后于已交付产物，可在其上改字段重编译，不需要 HTML 逆向重建。

| 图 | 全量 touched | 46e93b03..HEAD 命中 | 档位 | 一句话理由 |
|---|---|---|---|---|
| ai-orz-task-project.html | 2 | 6 | **真需刷** | 命中 `src/models/project.rs`（新增 `ProjectPo.kind`）与 `src/consumer/scheduler.rs`（停滞巡检改按 `kind == Reflex` 判，删掉名字前缀 / tag 双启发式）；另命中 `wake_gate_policy.rs`（门闩判定整体外置成策略脚本，本文件只剩「查库事实 → 脚本输入 → 翻译跳过原因」）、`workspace/mod.rs`（工作台十一模块化）、`think_loop.rs`、`router.rs`。图承载域的**类型判据**换代，不是调用签名级适配 |
| ai-orz-schedule.html | 1 | 4 | **不刷（机械适配），仅前进 revision** | 唯一 PR 内命中 `src/consumer/scheduler.rs` 是同一文件里的**项目停滞巡检**分支，不是日程域逻辑；另三处命中为 `trigger_detail.rs` / `triggers.rs`（`trigger_type_text` 收到 `utils::status` 单点、行为文案改函数调用）与 `pkg/stats/collector.rs`（注册一行 `PolicyDecisionStatTable`）。日程图七张卡讲的四组参数 / occurrence 展开 / 派发队列 / 三分派 / DuckDB 留痕 / 读侧取舍**一条未变**（`common/src/schedule`、`cron_dispatch_queue.rs`、`cron_trigger.rs`、`dal|dao/cron_trigger*` 在 46e93b03..HEAD **零改动**）|

**改动明细**
- **task-project**：`meta.subtitle` 补 `projects.kind` 项目类型字段；`po` 副标 `SQLite 三表 · projects.kind`；`projectdomain` 副标补「kind 类型字段」；`gate` 副标改「脚本判定」并补证据 `src/pkg/policy/builtin_scripts.rs`；`cron` 副标改「project_followup · kind 判据」；`board` 补证据 `live_center.rs`。卡片 8 张不变，三张增条目：第 3 张改题「身份守卫 fail-closed：入口存在性 + 验收身份」并补入口守卫一条、第 7 张补门闩脚本化与「脚本缺失即放行并告警」、第 8 张改题「Project：五字段按需注入 + kind 类型字段」并补三条（kind 创建时定不可经更新接口变更 / 类型判据换代 / 向量载荷复用 `entity_type` 列）。组件 22 / 连线 28 / 视图 3 零变更。
- **schedule**：`meta.repository.revision` 由 `46e93b03` 前进到 `1c06dc76`，**语义零变更**（组件 17 / 连线 16 / 卡片 7 / 视图 3 与文本逐字相同）。

**几何指标与基线逐项对照（新产物对旧产物）**
| 指标 | task-project 旧 → 新 | schedule 旧 → 新 |
|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 |
| maxBends | 2 → 2 | 3 → 3 |
| routesOverSuggestedBends | 0 → 0 | 1 → 1 |
| maxStretch | 1 → 1 | 1.34 → 1.34 |
| minSegmentPx | 24 → 24 | 22.5 → 22.5 |
| minInteriorSegmentPx | 156 → 156 | 54 → 54 |
| ambiguousCorridors | 0 → 0 | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 |

两张全部逐项相等（`schedule` 的 `1 条 3 弯道 / stretch 1.34` 是 2026-11-28 起的既有基线，非本轮引入）。体积：task-project 884,912 → **886,177** B（`0edc5a0e5ec2b7e0…`）；schedule 866,813 → 866,813 B、哈希变（`853e01529c784831…`，仅 revision 位）。

**门禁（本地实测 exit code）**
- 两张 `archify validate --repo-root` → 0（各 9 artifact checks、composition showcase 0 errors / 0 warnings）
- 两张 `archify finalize --browser-check --out-dir <新目录>` → 0（validate / deliver / check / browser-check 四道 pass）
- 装产物后 `archify check <入库文件>` → 0（ok=true）
- 产物 vs 母本重编译 `cmp` → 0（两张逐字节一致）；`docs/diagrams/*.json` 收据 **0**

**入口三处已同步**：`docs/diagrams/README.md`（清单 1 行 + 本节）、`docs/ARCHITECTURE.md`（导航行 + 图清单行）、`docs/index.html`（卡片 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（本轮核对与更新）**
- ✅ **已核销**：`diagrams-sync-r33/task-project`（47.64%）与 `diagrams-sync-r32/schedule`（48.6%）的「母本不可用」欠账——实际可用母本是 `cards-concision/out/{task-project,schedule}`（前置对齐 `cmp` 逐字节一致），本轮据此重渲染，两张已与母本一致。台账里那两版中间稿的落后比例属**历史快照**，不再是当前障碍。
- ⚠️ **仍在**：两张的旧 `revision` 均为 `46e93b03`（在 `origin/main` 祖先链上，距 HEAD 21 笔），本批统一前进到 `1c06dc76`。

- **新 `revision` = `1c06dc764ba929703eb806f86b94aa0136106fe1`**（PR #30 分支已推送 HEAD，validate 的 `repository-evidence` 已核）。

### 2026-12-18 增量同步（4 张重渲染：reflex / tools / tool-context / voice-call，revision → `de83de50`）

**判图基数**：`git diff --no-renames --name-only origin/main...HEAD` = **37 条**（PR #31 全量，base=`b6c4f10b`、head=`de83de50`）。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述 37 条。

**逐图判定（touched>0 全列；touched=0 的 12 张见下表，均给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-reflex.html | 6 | **真需刷** | 命中 `reflex_artifact.rs` / `reflex/context.rs` / `reflex/host.rs` / `request_context.rs` / `runtime/mode.rs` / `runtime/reflex_decision.rs` —— 全是该图主语组件的证据。本批在其承载域**新增一条机制**：`artifact.match` → `RequestContext.match_vars` → HTTP `header_injections` / Shell `env_injections` 的 `{{match.<key>}}` 模板；动作项可带 `args`（与 binding 基础 args 合并、整组退出批量）；入口加载改静默失败；旁路系统 ctx 补 `organization_id`。不是签名级适配 |
| ai-orz-tools.html | 1 | **真需刷** | 命中 `src/pkg/tool_registry/http.rs`（`httptool` 主语组件的证据）。本批给它加了**动态注入字段** `header_injections` + 模板渲染；静态 `headers` 收窄为纯字面量 |
| ai-orz-tool-context.html | 2 | **真需刷** | 命中 `common/src/models/identity_credentials.rs` + `src/pkg/request_context.rs`（`kind` / `field` / `base_env` 三个节点）。本批新增 `RequestContext.match_vars`（**不进 base_env / ContextCarrier、Debug 脱敏**）与 `{{match.<key>}}` / `{{args.<key>}}` 模板注入 —— 正是该图「声明 → 解析 → 注入 → 使用」承载域的**新增数据面** |
| ai-orz-voice-call.html | 1 | **真需刷** | 命中 `frontend/src/pages/workspace/dock.rs`（`dock` 主语组件本体）。本批改了两条**行为**：① 语音面板可见判据收窄为仅 `call:` 场景（`voice_panel_visible`，专注 `reflex:` 保留文字输入区，不再被通话面板替换）；② 场景快捷按钮态按运行时真实 mode 校正（`resolve_scene_for_buttons`） |
| ai-orz-frontend.html | 1 | 抽象层不符 | 命中 `frontend/src/pages/workspace/mod.rs`（`workbench` 节点）—— 该图讲「入口 → 路由与布局 → 页面模块 → 组件/HUD 与 API 客户端」骨架层，本批改的是页面内行为（专注按钮态 / 停止思考入口），页面清单与路由数未变 |
| ai-orz-infra.html | 1 | 机械适配 | 命中 `common/src/config.rs`（`cfg` 节点）—— 本批只改**工具配置的字段形状**（`HttpToolConfig.header_injections` / `ShellToolConfig.env_injections`），装载时序 / 路径约定 / 发布面未变（与 2026-12-15 同一判据） |
| ai-orz-task-project.html | 1 | 抽象层不符 | 命中 `frontend/src/pages/workspace/mod.rs`（`board` 节点）—— 任务状态机 / DAG / 制品聚合本批零变更 |
| ai-orz-org-federation.html | 1 | 抽象层不符 | 命中 `src/pkg/request_context.rs`（`user` 节点）—— 本批只在旁路系统 ctx 上补 `organization_id` 透传，角色继承 / JWT 双模式 / 联邦签名一处未变 |
| 其余 12 张 | 0 | 不刷 | 两问体检（承载域是否被本批形态级重写 / evidence revision 距 HEAD）：① 均**否**——本批改动域只有 reflex（match 注入 / 动作 args / 入口静默 / org 透传）、工具（header_injections / env_injections / 静态 headers 收窄）、前端工作台（按钮态 / 停止思考入口）、消息回填迁移（只刷数据不改表形）；② revision 距 HEAD 12~27 笔（见下），无一是 0 或 1 笔。逐张领域理由：`a2a`（A2A 协议面零改动）/ `aop`（消费者清单与注册数未变）/ `architecture`（容器级总图，分层与依赖方向未变）/ `data-model`（九表字段清单未变，新迁移是回填 DML 非 DDL）/ `memory` / `ontology` / `search` / `stats` / `testing` / `think-path`（思考链路未动）/ `messaging`（消息表加的是**回填**不是结构；`organization_id` 早已在建表 schema 里）/ `schedule`

**改动明细（语义增量，不是纯文案）**
- **reflex**：`meta.subtitle` 补「对局变量 artifact.match 经 RequestContext.match_vars 注入工具（{{match.<key>}}），动作项可带 args（整组退出批量）」；5 张卡增条目：第 3 张卡（四档阶梯）+1 条 `{ action, args }` 形态与「含带参动作整组单发」，第 4 张卡（生命周期）+1 条入口静默失败，第 5 张卡（载体分工）+1 条 `match` 是扁平 map 且不参与 build 计算，第 8 张卡（动作怎么落地）+3 条（args 合并校验 / match_vars 供模板 / 对局变量注入全链），第 15 张卡（上下文共用）+1 条旁路 ctx 必带 `organization_id`；组件 `ruleset` / `artifact` 各 +1 条证据（`script/engine.rs` / `request_context.rs`）。组件 16 / 连线 15 / 卡片 15 / 视图 5 **零变更**
- **tools**：第 2 张卡（三协议）+1 条动态注入字段，第 5 张卡（凭据契约）+2 条（`{{match.<key>}}` / `{{args.<key>}}` 取值来源 + 同名冲突配置期全拒）。组件 16 / 连线 16 / 卡片 7 / 视图 3 零变更
- **tool-context**：第 1 张卡（优先级铁律）+1 条动态注入排在「声明通道注入」同档；**新增第 6 张卡**「对局变量注入：match_vars 不在 base_env / 上下文载体里」4 条（不标 log_field / 不进 ContextCarrier / Debug 脱敏 / HTTP 跳过 vs Shell 硬失败 / `{{args.<key>}}` 仅标量 + body 完整占位符保型）；`base_env` 组件 +1 条证据。组件 16 / 连线 11 / 卡片 5→6 / 视图 5
- **voice-call**：第 7 张卡（语音占输入区）改 1 条（按钮态按运行时 mode 校正）+1 条（语音面板只对 `call:` 可见，专注保留文字输入区）。组件 19 / 连线 22 / 卡片 7 / 视图 3 零变更

**门禁红时降粒度（本轮如实记）**
- `composition/desktop-readability` 对 reflex **新增第 16 张卡**判红：`viewBox 1470 > 1435`（6.4px 源文本 @1346px 桌面预算）。按 4.4 降粒度：**放弃新增组件/卡片**，把要义压成第 8 张卡的一条 —— 复跑 validate **ok**。
- `schema/maxItems` 对 tools 的 `httptool` 判红：`sources` 上限 3，新增两条证据被拒 ⇒ 撤回该两条（证据由 `common/src/config.rs` 自己的节点承接）。
- 另一处探针：把 `artifact` 的 sublabel 改长（加 `/ match`）同样触发 desktop-readability 红 ⇒ 回退 sublabel，改由卡片承接。

**几何指标与基线逐项对照（新产物对旧产物）**
| 指标 | reflex 旧 → 新 | tools 旧 → 新 | tool-context 旧 → 新 | voice-call 旧 → 新 |
|---|---|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 | 0 → 0 | 0 → 0 |
| maxBends | 3 → 3 | 2 → 2 | 2 → 2 | 2 → 2 |
| routesOverSuggestedBends | 1 → 1 | 0 → 0 | 0 → 0 | 0 → 0 |
| maxStretch | 1.164 → 1.164 | 1 → 1 | 1 → 1 | 1.195 → 1.195 |
| minSegmentPx | 24 → 24 | 24 → 24 | 24 → 24 | 24 → 24 |
| ambiguousCorridors | 0 → 0 | 0 → 0 | 0 → 0 | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 | 0 → 0 | 0 → 0 |

四张全部逐项相等 ⇒ 语义变更零几何代价。体积：reflex 872,340 → **874,495** B；tools 866,476 → **867,675** B；tool-context 858,677 → **860,274** B；voice-call 877,013 → **877,426** B。

**母本对齐（4.0 前置，本轮最关键的一步）**：四张母本原样重编译后与 `HEAD:docs/diagrams/ai-orz-*.html` `cmp` **逐字节一致**（`diagrams-sync-r54/reflex`、`diagrams-sync-r53/{tools,voice-call}`、`diagrams-sync-r45/tool-context`）⇒ 母本没落后于已交付产物，可直接在其上改字段重编译；未从 HTML 逆向。新母本存 `diagrams-sync-r56/<图>/candidate.json`。

**门禁（本地实测 exit code）**
- 四张 `archify validate --repo-root` → 0（各 9 artifact checks、composition showcase 0 errors / 0 warnings）
- 四张 `archify finalize --browser-check --out-dir diagrams-sync-r56/<图>/fin1` → 0（validate / deliver / check / browser-check 四道 pass，diagnostics = 0）
- 装产物后 `archify check docs/diagrams/ai-orz-*.html --json` → 0（ok=true，四张）
- `docs/diagrams/*.json` 收据实测 **0**

**入口三处已同步**：`docs/diagrams/README.md`（4 条清单行 + 本节）、`docs/ARCHITECTURE.md`（4 行导航 + 4 行图清单）、`docs/index.html`（4 张卡片 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（本轮核对与更新）**
- ⚠️ **仍在**：20 张中 16 张 evidence `revision` 不在 `origin/main` 祖先链上（既有问题，非本批引入）。本轮刷的四张已把 `revision` 指到本批代码笔 `de83de50`（已推送、真实存在）。
- **新 `revision` = `de83de5001910147e7b889a472679943203767ad`**（PR #31 分支已推送 HEAD，validate 的 `repository-evidence` 已核）。
### 2026-12-20 增量同步（3 张重渲染：voice-call / messaging / data-model，revision → `a4a3e46a`）

**判图基数**：`git diff --no-renames --name-only ecf110bb..HEAD` = **105 条**（本批 = AMan 8 笔代码笔 + 一笔 merge origin/main 解冲突 `a4a3e46a`）；PR 全量 `origin/main...HEAD` = **114 条**。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述 105 条。

**逐图判定（touched>0 全列；touched=0 的 13 张见下表，均给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-voice-call.html | 8 | **真需刷** | 命中 `frontend/src/components/voice/{mod,runtime}.rs`、`frontend/src/pages/workspace/dock.rs`、`src/handlers/voice/{asr,call_session,control,tts_stream}.rs`、`src/router.rs` —— 全是该图主语组件。本批在其承载域**新增两条机制**：① 器官绑定 ear/mouth provider + 标准音色档位（`VoiceStyle` → 协议层 `resolve_tts_voice` 翻译）；② 器官即工具（`listen_audio` / `speak_text`，`neural`，POST `/api/v1/voice/listen` 与 `/speak`）；语音消息一等类型 `Audio` |
| ai-orz-messaging.html | 4 | **真需刷** | 命中 `src/producer/message_channel.rs`（入站语音落附件、不自动转写）、`src/service/domain/message/delivery.rs`（Audio 契约校验）、`frontend/src/pages/message/chat.rs`（语音气泡）、`src/service/domain/runtime/awakening.rs`（附件描述指引改 listen_audio）。本批在消息域**新增一等消息类型 Audio 的完整契约** |
| ai-orz-data-model.html | 0 | **真需刷**（touched=0 两问命中） | 两问：① 本批 `migrations/20261219000000_add_agent_organ_providers.sql` 给 `agents` 加三列（cerebellum/ear/mouth_provider_id）＝该图承载的**表结构形态级变更**；② evidence revision `b5eac4ee` 距 HEAD 30 笔。区域承载域被本批直接改列清单 ⇒ 刷 |
| ai-orz-frontend.html | 4 | 抽象层不符 | 命中 `pages/hr/agent_detail.rs`（新增器官绑定 + 音色 UI）、`pages/message/chat.rs`（语音气泡）、`pages/workspace/mod.rs`（1V1 停靠区角标）、`src/router.rs` —— 该图讲「入口 → 路由与布局 → 页面模块 → 组件/HUD 与 API 客户端」骨架层，页面清单与路由条数未变（仍是 46 条），新增的是页面内的一批交互面 |
| ai-orz-architecture.html | 4 | 抽象层不符 | 命中 `src/router.rs`（+2 条 voice 路由）、`src/service/{dal,domain}/mod.rs`（+senses mod）、`runtime/awakening.rs` —— 容器级总图，分层与依赖方向未变（domain 门面 senses 是既有 domain 层内部新增模块，未新增层） |
| ai-orz-aop.html | 2 | 抽象层不符 | 命中 `message_channel.rs` / `domain/mod.rs` —— 该图讲框架层（六 Trait + Registry + 消费者注册数 + tick 生产者），本批未动框架，消费者注册数未变（22） |
| ai-orz-memory.html | 2 | 抽象层不符 | 命中 `src/handlers/hr/agent/mod.rs`、`src/models/agent.rs` —— `AgentPo` 加三个可空列属表结构（归 data-model 图），记忆分层 / JSONL / 沉淀零变更 |
| ai-orz-task-project.html | 2 | 抽象层不符 | 命中 `frontend/src/pages/workspace/mod.rs`（停靠区角标）、`src/router.rs` —— 任务状态机 / DAG / 制品聚合零变更 |
| ai-orz-ontology.html | 1 | 抽象层不符 | 命中 `src/handlers/hr/agent/mod.rs`（update_agent 校验器官绑定）—— TBox / 词表 / 漂移治理零变更（词表本身本轮未变） |
| ai-orz-search.html | 1 | 抽象层不符 | 同上，`agent/mod.rs` 的器官绑定校验 —— 三路召回 / 属性过滤零变更 |
| ai-orz-org-federation.html | 1 | 抽象层不符 | 命中 `src/router.rs`（voice 路由挂载）—— 组织 / 角色继承 / 双模式认证 / 联邦签名零变更 |
| ai-orz-testing.html | 1 | 抽象层不符 | 命中 `src/pkg/tool_registry/builtin_tests.rs`（新增两个神经工具的内置测试）—— 五道门禁判据与 Makefile 零变更 |
| ai-orz-think-path.html | 2 | 抽象层不符 | 命中 `src/handlers/hr/agent/mod.rs`、`src/service/domain/runtime/awakening.rs`（附件描述指引一句改 listen_audio）—— 一轮思考两阶段唤醒 / 注入 / 落盘链零变更，只改了一段提示词文案 |
| 其余 7 张 | 0 | 不刷 | 两问体检（承载域是否被本批形态级重写 / evidence revision 距 HEAD）：① 均**否**——本批改动域只有语音器官（provider 绑定 / 音色档位 / 感官装配 / 语音消息 / 器官工具）、前端输入区与语音气泡、`agents` 三列；② revision 距 HEAD 14~30 笔（`reflex` 14 / `tools` 14 / `tool-context` 14 / `schedule` 15 / `stats` 19 / `infra` 19 / `a2a` 30），无一是 0 或 1 笔。逐张领域理由：`a2a`（A2A 协议面零改动）/ `infra`（只改 1 个 frontend 构建脚本相关命中，实为 batch=0）/ `reflex`（语音与四档阶梯无关；`reflex_audio_bridge` 改的是状态载体，属 voice-call 域）/ `schedule` / `stats` / `tool-context`（身份注入链未动）/ `tools`（新神经工具是 handler 注册的，工具壳三协议 / 凭据契约 / 动态注入未变） |

**改动明细（语义增量，不是纯文案）**
- **voice-call**：`meta.subtitle` 追加「器官即工具（listen_audio / speak_text）· 器官绑定 ear/mouth provider + 标准音色档位（协议层翻译）· 语音消息一等类型 Audio（60 秒 / 仅一个音频附件）」；**新增第 8 张卡**「耳朵 / 嘴巴是器官，也是工具」5 条（domain::senses 现场装配门面 / VoiceStyle + resolve_tts_voice 协议层翻译 / neural 工具 listen_audio + speak_text + HTTP 路由 / Audio 一等类型 + 投递域契约 + 不自动 ASR / VoiceSessionState 挂 AgentRuntimeStateManager 无进程级静态缓存）；原 7 张卡 + 组件 19 / 连线 22 / 视图 3 零变更
- **messaging**：`meta.subtitle` 追加「→ 语音消息一等类型 Audio（入站落附件不自动转写 / 投递域契约：仅 1 个音频附件 + 正文 1 条音频引用 / 平台自带转写只当免费元数据）」；**新增第 12 张卡**「语音消息一等类型：Audio 不做混排（本批新增）」6 条（Audio 判别值 3 不变 + 恰好 1 个音频附件 + 正文 1 条音频引用 / Mixed 只升级 Text / 入站不自动转写 / 平台自带转写是免费元数据 / 仅唯一附件是语音才按 Audio 提交否则降 Text / voice_message 参数与 `[语音]` 占位归一）；另**回填** 12-16 已交付但母本缺失的两处（第 8 张卡「专注模式…」措辞 + 「对话页左栏项目列表同一口径」li，母本先与已交付 HTML 归一化 revision 后逐字节一致对齐，再改字段）；组件 19 / 连线 21 / 视图 3 零变更
- **data-model**：`meta.subtitle` 追加「；agents 增 cerebellum/ear/mouth_provider_id 三列（器官 provider 绑定，NULL 跟随全局默认）」；`projects.attributes` **回填** `kind: text`（12-16 已交付但母本缺失，位置在 `status` 后），`agents.attributes` 尾部 +3 列；**新增第 5 张卡**「agents 的三列器官 provider 绑定（本批新增）」5 条；实体 9 / 关系 6 / 视图 3 零变更

**几何指标与基线逐项对照（新产物对旧产物）**
| 指标 | voice-call 旧 → 新 | messaging 旧 → 新 | data-model 旧 → 新 |
|---|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 | 0 → 0 |
| maxBends | 2 → 2 | 2 → 2 | 3 → 3 |
| routesOverSuggestedBends | 0 → 0 | 0 → 0 | 1 → 1 |
| maxStretch | 1.195 → 1.195 | 1 → 1 | 1 → 1 |
| minSegmentPx | 24 → 24 | 55 → 55 | 24 → 24 |
| ambiguousCorridors | 0 → 0 | 0 → 0 | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 | 0 → 0 |

三张全部逐项相等 ⇒ 语义变更零几何代价。体积：voice-call 877,426 → **879,348** B（sha256 `18e18208354ec06a`，sha 前 16 位）；messaging 864,005 → **877,716** B（`f31a79519276fdf2`）；data-model 914,216 → **916,708** B（`a151f4329bf92924`）。

**母本对齐（本轮关键，逐张实测）**
- **voice-call**：母本 `diagrams-sync-r56/voice-call/candidate.json` 原样重编译与 `HEAD:docs/diagrams/ai-orz-voice-call.html` `cmp` **逐字节一致** ⇒ 母本没落后，可直接改字段。
- **messaging**：母本落后于已交付产物（缺 12-16 两处：「专注模式…」措辞 + 「对话页左栏项目列表同一口径」li）⇒ 先从已交付 HTML **逆向回填**这两处到 `diagrams-sync-r57/messaging/candidate.json`，重编译后「把 revision 归一化后」与已交付逐字节一致（`equal=True`），证明母本追平；再在其上改字段。
- **data-model**：母本落后（只缺 `projects.kind` 一行）⇒ 回填 `kind`（`status` 后、type text）后重编译，把 revision 归一化后与已交付逐字节一致（`equal=True`）⇒ 母本追平，再在其上加 `agents` 三列与卡片。
- 新母本存 `diagrams-sync-r57/{voice-call,messaging,data-model}/candidate.json`。

**门禁（本地实测 exit code）**
- 三张 `archify validate --repo-root` → 0（各 9 artifact checks、composition showcase 0 errors / 0 warnings）
- 三张 `archify finalize --browser-check --out-dir diagrams-sync-r57/<图>/fin1` → 0（validate / deliver / check / browser-check 四道 pass，diagnostics = 0）
- 装产物后 `archify check docs/diagrams/ai-orz-*.html --json` → 0（ok=true，三张）
- `docs/diagrams/*.json` 收据实测 **0**
- `make docs-lint` → *（见提交说明）*；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（3 条清单行 + 本节）、`docs/ARCHITECTURE.md`（3 行导航 + 3 行图清单）、`docs/index.html`（3 张卡片 desc + articles 十一篇链接）。

**文章同步**：新增 `docs/articles/10-voice-organs.md`（《耳朵和嘴巴：语音不是输入框的附属品》，轴＝怎么交流，5,469 B）；`docs/articles/README.md` 总纲「人如何交流」轴表 +1 行、篇目表 +1 行；`docs/index.html` 文章节 10 → 11 条、两句「十篇」→「十一篇」。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（本轮核对与更新）**
- ⚠️ **仍在**：20 张中 17 张 evidence `revision` 不在 `origin/main` 祖先链上（既有问题，非本批引入；`ontology` / `search` 在 main，本轮刷的 3 张 revision 指到 `a4a3e46a`，也不在 main 但已是 PR 分支已推送 HEAD）。
- **本轮新 `revision` = `a4a3e46aaf9f12f52c44ec65984e0ef3bee98131`**（PR #33 分支已推送 HEAD；`a4a3e46a` 是 merge commit，validate 的 `repository-evidence` 已核）。
### 2026-12-20 增量同步（第 2 批：messaging / frontend 2 张重渲染，revision → `a6a9bd0b`）

**判图基数**：`git diff --no-renames --name-only d42832b5..HEAD` = **20 条**（本批 = AMan 两笔：`dac383d1` 轮询回填乐观消息 + 重拉语音附件详情、`a6a9bd0b` SSE 消息增量更新事件）；PR 全量 `origin/main...HEAD` = **128 条**（`--no-renames`；rename-aware 127）。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述 20 条。

**逐图判定（touched>0 全列；touched=0 的 17 张见下表，均给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-messaging.html | 3 | **真需刷** | 命中 `src/service/domain/message/delivery.rs`（`push_message_update`）、`src/service/domain/message/mod.rs`（trait 加 `push_message_update`）、`frontend/src/pages/message/chat.rs`（SSE 消费点先分流）。本批在消息域**新增一条机制**：SSE 通道承载第二类 payload（`MessageUpdateEvent`，`sse_kind=message_update`），`listen_audio` 转写回写后按 `target_id` 通知前端重拉，写入即上屏 |
| ai-orz-frontend.html | 2 | **真需刷** | 命中 `frontend/src/main.rs`（`use_provide_message_updates` 挂根）、`frontend/src/pages/message/chat.rs`（消费点分流）。本批在**全局状态 / SSE 消费**这条骨架线上新增一个 store（`store/message_updates.rs` 全局 revision 总线）与一条分流约定（两类 payload 靠 `sse_kind` 判别），并改动语音气泡的附件详情依赖（`(audio_id, refresh_key, revision)` 三元） |
| ai-orz-architecture.html | 1 | 抽象层不符 | 命中 `frontend/src/main.rs`（`spa` 节点）—— 容器级总图；本批只在 App 根加一行 `use_provide_message_updates()`，分层与依赖方向零变更 |
| ai-orz-aop.html | 0 | 不刷 | full=2（`message_channel.rs` / `domain/mod.rs`，上一批）本批 0 命中；本批未改 AOP 框架与消费者注册（仍 22） |
| ai-orz-voice-call.html | 0 | 不刷 | 本批两笔**没碰 voice 相关证据路径**（`listen_audio.rs` 不在本图 `nodes{}` 里）；改动是语音链路的**后续通知**（一条 SSE 更新事件），语音通话面板 / 音频数据面 / 资源生命周期零变更。evidence revision `35d825c` 距 HEAD 6 笔 |
| ai-orz-data-model.html | 0 | 不刷 | 本批无 DDL / 表结构改动——`MessageUpdateEvent` 是 DTO 不是表（revision `a4a3e46` 是上一批刷的，距 HEAD 4 笔） |
| ai-orz-memory.html | 0 | 不刷 | 本批未改记忆分层 / JSONL / 沉淀（full=2 的 `agent/mod.rs` / `models/agent.rs` 属上一批） |
| ai-orz-task-project.html | 0 | 不刷 | 任务状态机 / DAG / 制品聚合零变更 |
| ai-orz-ontology.html | 0 | 不刷 | TBox / 词表 / 漂移治理零变更（词表本身本轮未变） |
| ai-orz-search.html | 0 | 不刷 | 三路召回 / 属性过滤零变更 |
| ai-orz-org-federation.html | 0 | 不刷 | 组织 / 角色继承 / 双模式认证 / 联邦签名零变更 |
| ai-orz-testing.html | 0 | 不刷 | 五道门禁判据与 Makefile 零变更（新增的是单测断言本身，不是门禁） |
| ai-orz-think-path.html | 0 | 不刷 | 一轮思考两阶段唤醒 / 注入 / 落盘链零变更 |
| ai-orz-tool-context.html | 0 | 不刷 | 身份注入链零变更 |
| ai-orz-tools.html | 0 | 不刷 | 工具壳三协议 / 凭据契约 / 动态注入零变更 |
| 其余 5 张 | 0 | 不刷 | 两问体检（承载域是否被本批形态级重写 / evidence revision 距 HEAD）：① 均**否**——本批改动域只有消息增量更新事件（SSE 通道 / 前端 revision 总线）与乐观消息回填判据；② revision 距 HEAD 18~34 笔，无一是 0 或 1 笔。逐张：`a2a`（A2A 协议面零改动，dist=34）/ `infra`（配置 / 迁移 / 打包零变更，dist=23）/ `reflex`（四档阶梯 / 对局变量零变更，dist=18）/ `schedule`（cron / 触发 / 留痕零变更，dist=19）/ `stats`（指标采集零变更，dist=23） |

**改动明细（语义增量，不是纯文案）**
- **messaging**：`meta.subtitle` 追加「；消息 SSE 增量更新（message_update：转写回写后按 target_id 通知前端重拉，写入即上屏）」；**新增第 13 张卡**「写入即上屏：消息增量更新事件（本批新增）」6 条（SSE 两类 payload 先分流 / envelope `{sse_kind, target_id, kind, message_id?, patch?}` 与 `kind` 开放枚举 / `listen_audio` 回写成功后 `push_message_update`（`MessageDelivery → MessagePushDal.push_json_to_sse`，best-effort 只 warn）/ 消费侧全局 revision 总线与「store 只当失效信号」/ SSE 尽力而为，5s 轮询与重挂载兜底 / 乐观壳同 ID 命中是回填不是重复）；组件 19 / 连线 21 / 视图 3 零变更
- **frontend**：`meta.subtitle` 追加「；消息 SSE 增两类 payload 靠 sse_kind 分流（message_update → 全局 revision 总线 → 气泡重拉，写入即上屏）；乐观消息同 ID 命中改判回填」；组件 `store` 的 sublabel `auth · toast` → `auth · toast · 消息更新`；卡片「前端只有两种数据来源」+1 条（SSE 两类 payload 靠 sse_kind 分流）；卡片「聊天输入区统一 + 消息身份视角」+2 条（乐观消息同 ID 命中是回填不是重复 / 已上屏附件的后续变更靠 revision 触发重拉——写入即上屏，store 只当失效信号）；组件 17 / 连线 17 / 卡片 9 / 视图 3 零变更

**几何指标与基线逐项对照（新产物对旧产物）**
| 指标 | messaging 旧 → 新 | frontend 旧 → 新 |
|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 |
| maxBends | 2 → 2 | 3 → 3 |
| routesOverSuggestedBends | 0 → 0 | 1 → 1 |
| maxStretch | 1 → 1 | 1.128 → 1.128 |
| minSegmentPx | 55 → 55 | 16 → 16 |
| minInteriorSegmentPx | 157 → 157 | 124 → 124 |
| ambiguousCorridors | 0 → 0 | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 |

两张全部逐项相等 ⇒ 语义变更零几何代价。体积：messaging 877,716 → **879,322** B（sha256 `d13608fd887119e3`，前 16 位）；frontend 870,226 → **871,252** B（`1b4c60b8d17e3fdc`）。

**母本对齐（本轮关键，逐张实测）**
- **messaging**：r57 母本（`diagrams-sync-r57/messaging/candidate.json`）原样重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` `cmp` **逐字节一致** ⇒ 母本没落后，可直接改字段。
- **frontend**：r47 母本落后于已交付产物 **3 处**（「反射模式统一入口弹窗」→ 已交付写「专注模式统一入口弹窗」；revision 4e0313eb → 87eb2c94；cards[6] 缺「对话页左栏项目列表改真分页…」一条 li）⇒ 先按已交付 HTML **回填**这 3 处到 `diagrams-sync-r58/frontend/candidate.json`，重编译后与已交付 `cmp` 逐字节一致，再改本轮字段。
- 新母本存 `diagrams-sync-r58/{messaging,frontend}/candidate.json`。

**门禁（本地实测 exit code）**
- 两张 `archify validate --repo-root` → 0（各 9 artifact checks、composition showcase 0 errors / 0 warnings）
- 两张 `archify finalize --browser-check --out-dir diagrams-sync-r58/<图>/fin1` → 0（validate / deliver / check / browser-check 四道 pass，diagnostics = []）
- 装产物后 `archify check docs/diagrams/ai-orz-*.html --json` → 0（ok=true，两张）
- `docs/diagrams/*.json` 收据实测 **0**
- `make docs-lint` → 731 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（2 条清单行 + 本节）、`docs/ARCHITECTURE.md`（2 行导航 + 2 行图清单）、`docs/index.html`（2 张卡片 desc + articles 十二篇链接）。

**文章同步**：新增 `docs/articles/11-write-is-onscreen.md`（《写入即上屏：转写回来之前，消息已经在屏上了》，轴＝怎么交流）；`docs/articles/README.md` 总纲「人如何交流」轴表 +1 行、篇目表 +1 行；`docs/index.html` 文章节 11 → 12 条、两句「十一篇」→「十二篇」。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（本轮逐张实测更正）**
- ⚠️ **仍在**：20 张中 **18 张** evidence `revision` 不在 `origin/main` 祖先链上（逐张 `git merge-base --is-ancestor` 实测：只有 `ontology` / `search` 两张在 main 上；非本批引入。上一节记的「17 张」按同一判据复核应为 18，此行为更正）。本轮刷的两张 `revision` 指到 `a6a9bd0b`（PR #33 分支已推送 HEAD）。
- **本轮新 `revision` = `a6a9bd0babc2e5c205441054ff58a2696497e3a2`**。

### 2026-12-20 增量同步（第 3 批：voice-call / messaging 2 张重渲染，revision → `94462602`）

**判图基数**：`git diff --no-renames --name-only a7637dba..HEAD` = **17 条**（本批 = AMan 未提交的本地改动，已由我方代提交为 `94462602`：语音转写缓存复用 + description 划区 + 资源行注入全文）；PR 全量 `origin/main...HEAD` = **135 条**（`--no-renames`）。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述 17 条。

**逐图判定（touched>0 全列；touched=0 的 16 张见下表，均给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-messaging.html | 2 | **真需刷** | 命中 `src/producer/message_channel.rs`（平台自带转写改走 `from_voice_transcript_merged` 写 `[语音转写]` 段）、`src/service/domain/runtime/awakening.rs`（资源行注入转写全文 / 正文已含则只指路）。本批在消息域**新增一条完整机制**：description 划区 + listen_audio 缓存复用 + 资源行注入全文，加了第 14 张卡 |
| ai-orz-voice-call.html | 0 | **真需刷**（touched=0 两问命中） | 两问：① 本批重写的正是该图第 8 张卡「耳朵 / 嘴巴是器官，也是工具」所讲的那条线 —— `listen_audio` 的缓存复用与回写口径（`voice_transcript()` / `from_voice_transcript_merged`）、`description` 划区；② evidence revision `35d825c4` 距 HEAD 9 笔。该图 `nodes{}` 里没有 `listen_audio.rs`（它在 `handlers/voice/` 未入该图 nodes），求交必然为 0 ⇒ 靠两问命中。刷：第 8 张卡 +2 条、subtitle +1 句 |
| ai-orz-aop.html | 1 | 抽象层不符 | 命中 `message_channel.rs` 的 `channel` 节点（AOP 的 5s tick 生产者）—— 该图讲框架层（六 Trait + Registry + 消费者注册数 22），本批改的是 producer 内部的转写写入格式，框架与注册数未变 |
| ai-orz-architecture.html | 1 | 抽象层不符 | 命中 `awakening.rs`（`runtime` 节点）—— 容器级总图；本批只在 `resolve_message_resources` 里改资源行文案与注入内容，分层 / 依赖方向 / 容器清单零变更 |
| ai-orz-think-path.html | 1 | 抽象层不符 | 同上，命中 `awakening.rs` —— 两阶段唤醒 / 七相位 / 三层预算 / 落盘链零变更；`think-path` 的卡片从不讲附件资源行（grep 0 命中「附件」「资源行」） |
| ai-orz-frontend.html | 0 | 不刷 | 本批改的前端文件 `components/chat/voice_message.rs`、`components/markdown.rs`、`utils/transcript.rs` 不在该图 `nodes{}` 里（该图 19 个节点是页面级骨架：`chat.rs` / `agent_detail.rs` / `workspace/mod.rs`…）；语音气泡图注只取转写段属组件内部展示细节。revision `a6a9bd0b` 距 HEAD 3 笔 |
| ai-orz-data-model.html | 0 | 不刷 | 本批无 DDL —— `description` 是既有 TEXT 列，划区只是内容约定，不是表结构变更（revision `a4a3e46a` 距 HEAD 7 笔，上一批刷的） |
| ai-orz-memory.html | 0 | 不刷 | 记忆分层 / JSONL / 沉淀零变更 |
| ai-orz-task-project.html | 0 | 不刷 | 任务状态机 / DAG / 制品聚合零变更（产物转写只改 `description` 文本） |
| ai-orz-ontology.html | 0 | 不刷 | TBox / 词表 / 漂移治理零变更（词表本轮未变） |
| ai-orz-search.html | 0 | 不刷 | 三路召回 / 属性过滤零变更 |
| ai-orz-org-federation.html | 0 | 不刷 | 组织 / 角色继承 / 双模式认证 / 联邦签名零变更 |
| ai-orz-testing.html | 0 | 不刷 | 五道门禁判据与 Makefile 零变更（新增的是单测断言本身） |
| ai-orz-tools.html | 0 | 不刷 | 工具壳三协议 / 凭据契约 / 动态注入零变更（`ListenAudioRequest.force` 入参在 `common::api`，不进该图 nodes） |
| ai-orz-tool-context.html | 0 | 不刷 | 身份注入链零变更 |
| ai-orz-a2a.html | 0 | 不刷 | A2A 协议面零改动（dist=37） |
| ai-orz-infra.html | 0 | 不刷 | 配置 / 迁移 / 打包零变更（dist=26） |
| ai-orz-reflex.html | 0 | 不刷 | 四档阶梯 / 对局变量零变更（dist=21） |
| ai-orz-schedule.html | 0 | 不刷 | cron / 触发 / 留痕零变更（dist=22） |
| ai-orz-stats.html | 0 | 不刷 | 指标采集零变更（dist=26） |

**改动明细（语义增量，不是纯文案）**
- **messaging**：`meta.subtitle` 追加「；语音转写：description 划区（人工说明 + `[语音转写]` 段）+ listen_audio 缓存复用（force 才重听）+ 资源行注入转写全文（正文已含则只指路）」；**新增第 14 张卡**「语音转写：description 划区 + 缓存复用 + 资源行注入全文（本批新增）」5 条（`models/transcript.rs` 单一判据 / `force` 默认 false 缓存复用 / 平台转写统一写段 / 资源行注入全文与去重 / 前端 `voice_transcript_text` 只取转写段）；组件 19 / 连线 21 / 视图 3 零变更
- **voice-call**：`meta.subtitle` 追加「；转写划区（description = 人工说明 + `[语音转写]` 段）· listen_audio 缓存复用（force 才重听）· 资源行注入转写全文（正文已含则只指路）」；第 8 张卡「耳朵 / 嘴巴是器官，也是工具」**+2 条**（转写划区 + 缓存复用）；组件 19 / 连线 22 / 卡片 8 / 视图 3 零变更

**几何指标与基线逐项对照（新产物对旧产物）**
| 指标 | voice-call 旧 → 新 | messaging 旧 → 新 |
|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 |
| maxBends | 2 → 2 | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 | 0 → 0 |
| maxStretch | 1.195 → 1.195 | 1 → 1 |
| minSegmentPx | 24 → 24 | 55 → 55 |
| minInteriorSegmentPx | 123 → 123 | 157 → 157 |
| ambiguousCorridors | 0 → 0 | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 |

两张全部逐项相等 ⇒ 语义变更零几何代价。体积：voice-call 879,348 → **880,316** B（sha256 `b140fbc5b16c3e06`，前 16 位）；messaging 879,322 → **881,339** B（`9d5c04a1c81224b2`）。

**母本对齐（本轮关键，逐张实测）**
- **messaging**：`diagrams-sync-r58/messaging/candidate.json` 原样重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` `cmp` **逐字节一致** ⇒ 母本没落后，可直接改字段。
- **voice-call**：`diagrams-sync-r57/voice-call/candidate.json` 原样重编译与 `HEAD:docs/diagrams/ai-orz-voice-call.html` `cmp` **逐字节一致** ⇒ 母本没落后，可直接改字段。
- 新母本存 `diagrams-sync-r59/{voice-call,messaging}/candidate.json`。

**门禁（本地实测 exit code）**
- 两张 `archify validate --repo-root` → 0（各 9 artifact checks、composition showcase 0 errors / 0 warnings）
- 两张 `archify finalize --browser-check --out-dir diagrams-sync-r59/<图>/fin1` → 0（validate / deliver / check / browser-check 四道 pass，diagnostics = 0）
- 装产物后 `archify check docs/diagrams/ai-orz-*.html --json` → 0（ok=true，两张）
- `docs/diagrams/*.json` 收据实测 **0**
- 代码笔门禁：fmt-check ✓ / clippy -D warnings ✓ / clippy-fe (wasm32) ✓ / dx check ✓（pre-push 四项全绿）；`make docs-lint` → 732 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（2 条清单行 + 本节）、`docs/ARCHITECTURE.md`（2 行导航 + 2 行图清单）、`docs/index.html`（2 张卡片 desc + articles 十三篇链接）。

**文章同步**：新增 `docs/articles/12-listen-once.md`（《听过的话不必再听：转写是缓存，description 要划区》，轴＝怎么交流）；`docs/articles/README.md` 总纲「人如何交流」轴表 +1 行、篇目表 +1 行；`docs/index.html` 文章节 12 → 13 条、两句「十二篇」→「十三篇」。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有 `ontology` / `search` 在 main）。本轮刷的两张 `revision` 指到 `94462602`（PR #33 分支已推送 HEAD）。
- **本轮新 `revision` = `9446260263d1b90c538393d79dbd61748047f079`**。

### 2026-12-20 增量同步（第 4 批：messaging 1 张重渲染，revision → `bb9fc85e`）

**判图基数**：本批 `git diff --no-renames --name-only 12065aaf..HEAD` = **25 条**（= AMan 提交的 `bb9fc85e` `feat(message): 项目绑定渠道 + Agent 对话投影到项目群 + 入站上下文补全`）；PR 全量 `origin/main...HEAD` = **153 条**（`--no-renames`，含 1 条 rename 两侧）。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述 25 条。

**逐图判定（touched>0 全列；touched=0 的 19 张逐张给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-messaging.html | 2 | **真需刷** | 命中 `src/service/domain/message/delivery.rs`（`deliver_projection` 新增）与 `src/service/domain/message/mod.rs`（trait 新方法）—— 本批在消息域新增一条完整机制：项目绑定渠道 + 入站补 project_id / task_id + Agent↔Agent Final 项目群投影。加了第 15 张卡（6 条）、subtitle +2 段、`chan`/`domain` 副标、`deliver` 视图 note |
| ai-orz-aop.html | 0 | 不刷 | 本批无 AOP 帧变更（本图 `nodes{}` 里的 `channel` 只锁 `src/producer/message_channel.rs`，本批未改它）；PR 全量交集中在 `channel`（tick 生产者）与 `domain` 两个节点，是既有 PR 内容 |
| ai-orz-architecture.html | 0 | 不刷 | 容器级总图；本批只在消息域内加三个方法（`deliver_to_channels` / `deliver_projection` / `supports_group_projection`），分层 / 容器清单 / 依赖方向零变更 |
| ai-orz-think-path.html | 0 | 不刷 | 两阶段唤醒 / 七相位 / 三层预算 / 落盘链零变更（本批未触碰 runtime 域） |
| ai-orz-frontend.html | 0 | 不刷 | 本批前端改的是 `pages/finance/message_channels.rs` 与 `message_channel_detail.rs`（渠道页加「所属项目」下拉），**不在该图 19 个页级骨架节点里**（该图 nodes 是 chat / agent_detail / workspace / docs / cache / live_center 等）；属渠道配置页内部细节 |
| ai-orz-voice-call.html | 0 | 不刷 | 语音五官链路零变更（前一批刷的，revision `94462602` 距 HEAD 3 笔，本批未触碰 voice 域） |
| ai-orz-data-model.html | 0 | 不刷 | 本批无 DDL —— `scope_project` 列与 `idx_message_channels_scope_project` 在 `20260420000000_initial.sql` 里本来就有，本批只把它从「出站过滤读一列」升为可写可查的一等字段 |
| ai-orz-memory.html | 0 | 不刷 | 记忆分层 / JSONL / 沉淀零变更 |
| ai-orz-task-project.html | 0 | 不刷 | 任务状态机 / DAG / 制品聚合零变更（`task_id` 继承只是入站读父消息字段） |
| ai-orz-ontology.html | 0 | 不刷 | TBox / 词表 / 漂移治理零变更（词表本轮未变） |
| ai-orz-search.html | 0 | 不刷 | 三路召回 / 属性过滤零变更 |
| ai-orz-org-federation.html | 0 | 不刷 | 组织 / 角色继承 / 双模式认证 / 联邦签名零变更 |
| ai-orz-testing.html | 0 | 不刷 | 五道门禁判据与 Makefile 零变更（新增的是 8 条单测断言本身） |
| ai-orz-tools.html | 0 | 不刷 | 工具壳三协议 / 凭据契约 / 动态注入零变更（`query_message_channels` 的工具 description 多了 `scope_project` 一个枚举词，属工具描述文案） |
| ai-orz-tool-context.html | 0 | 不刷 | 身份注入链零变更 |
| ai-orz-a2a.html | 0 | 不刷 | A2A 协议面零改动（`A2aCallback` 被显式排除出投影白名单，不新增链路） |
| ai-orz-infra.html | 0 | 不刷 | 配置 / 迁移 / 打包零变更（无迁移文件） |
| ai-orz-reflex.html | 0 | 不刷 | 四档阶梯 / 对局变量零变更 |
| ai-orz-schedule.html | 0 | 不刷 | cron / 触发 / 留痕零变更 |
| ai-orz-stats.html | 0 | 不刷 | 指标采集零变更 |

**改动明细（语义增量，不是纯文案）**
- **messaging**：`meta.subtitle` 追加「；项目绑定渠道（scope_project：NULL=通用、非空=专属项目，`__clear__` 解绑，MessageChannelQuery 按项目反查）+ 入站注入 project_id（飞书消息链另继承父消息 task_id）+ Agent↔Agent 的 Final 投影到项目群 IM 渠道（scope_project=项目 && agent_id=发送方，supports_group_projection 白名单 Lark/Wechat，external_key 去重防二次唤醒）」；**新增第 15 张卡**「项目绑定渠道 + 项目群投影：Agent↔Agent 对话镜像到 IM 群（本批新增）」6 条（scope_project 一等内容 / 入站补上下文 + task_id 继承 / deliver_projection + 白名单 / 只读镜像 + reply_target / external_key 去重 / 边界与共用 push_channel_pos）；`chan` 副标 `inbound_state` → `inbound_state · scope_project`、`domain` 副标 +「项目群投影」、`deliver` 视图 note +1 句；组件 19 / 连线 21 / 视图 3 零变更（`delivery` 副标曾试加「项目群投影」，validate 判 `composition/desktop-readability` 超宽 1190px > 1069px ⇒ 按 SOP 降粒度回退，不动画布不动阈值）

**几何指标与基线逐项对照（新产物 vs 旧产物）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价。体积：881,339 → **884,574** B（sha256 `4748d9763943fe19`，前 16 位；旧 `9d5c04a1c81224b2`）。

**母本对齐（逐张实测）**
- **messaging**：`diagrams-sync-r60/messaging/candidate.orig.json`（= r59 母本原样）重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` `cmp` **逐字节一致** ⇒ 母本没落后，可直接改字段。
- 新母本存 `diagrams-sync-r60/messaging/candidate.json`。
- **回退记录**：先把 `delivery` 副标改成「delivery.rs · 超限跳过 + 正文提示 · 项目群投影」→ validate 报 `composition/desktop-readability`（viewBox 1190px > 1069px，`sourceFontPx` 6.9）；按 SOP「门禁红时降粒度不放宽」回退该副标，只留 `chan` / `domain` 副标 + 第 15 张卡。

**门禁（本地实测 exit code）**
- `archify validate --repo-root` → 0（9 artifact checks、composition showcase 0 errors / 0 warnings）
- `archify finalize --browser-check --out-dir diagrams-sync-r60/messaging/fin1` → 0（validate / deliver / check / browser-check 四道 pass，diagnostics = 0）
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → 0（ok=true）
- `docs/diagrams/*.json` 收据实测 **0**
- 代码门禁：`git push`（`12065aaf..bb9fc85e`）pre-push 四项全绿（fmt-check ✓ / clippy ✓ / clippy-fe ✓ / dx check ✓）；`make docs-lint` → 732 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc + articles 十四篇链接）。

**文章同步**：新增 `docs/articles/13-project-group.md`（《项目有群：Agent 之间的对话，人也看得见》，轴＝怎么交流）；`docs/articles/README.md` 总纲「人如何交流」轴表 +1 行、篇目表 +1 行；`docs/index.html` 文章节 13 → 14 条、两句「十三篇」→「十四篇」。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；`git merge-base --is-ancestor` 逐张实测，只有在 main 的 `ontology` / `search` 两张在链上）。本轮刷的 messaging `revision` 指到 `bb9fc85e`（PR #33 分支已推送 HEAD）。
- **本轮新 `revision` = `bb9fc85ee604e0ceceb9f22b558585fe7df6a84d`**。

### 2026-12-20 增量同步（第 5 批：messaging 1 张重渲染，revision → `06a53657`）

**判图基数**：本批 `git diff --no-renames --name-only b331882e..HEAD` = **21 条**（= AMan 提交的 `06a53657` `feat(message): 群会话绑定项目 + 出站三层优先级 + 配置接口开放给 Agent`，即上一轮工作区里那 4 个半写文件的完成版）；PR 全量 `origin/main...HEAD` = **165 条**（`--no-renames`）。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 上述 21 条。

**逐图判定（touched>0 全列；touched=0 的 11 张逐张给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-messaging.html | 1 | **真需刷** | 命中 `src/service/domain/message/delivery.rs`（`resolve_outbound_group_target` 三层优先级 + `deliver_projection` 改按项目绑定群定位）。本批在消息域**重写了绑定与出站路由的形态**：项目绑定的载体从渠道级 `scope_project` 迁到会话表 `message_channel_conversations.project_id`；旧第 15 张卡「项目绑定渠道 + 项目群投影」里的口径（按 `scope_project=项目 && agent_id=发送方` 反查渠道、入站取 `channel.po.scope_project`）已被整段推翻 ⇒ 该卡改写 + subtitle 重写 + revision 前进 |
| ai-orz-architecture.html | 1 | 机械适配 | 命中 `src/router.rs`（`/message-channels/{id}/conversations` 加 `.put(...)` 一行注册）—— 容器级总图，分层 / 容器清单 / 依赖方向零变更 |
| ai-orz-frontend.html | 1 | 机械适配 | 命中 `src/router.rs`（`backend` 节点）一行路由注册；本批前端改的 `pages/finance/message_channel_detail.rs`（会话表加类型/群名/所属项目三列 + 行内绑定编辑）与 `api/finance.rs`（+1 个 PUT 客户端）**不在该图 17 个页级骨架节点里**（该图 nodes 是 chat / agent_detail / workspace / docs / cache / live_center 等） |
| ai-orz-task-project.html | 1 | 机械适配 | 命中 `src/router.rs`（`api` 节点）一行路由注册 —— 任务状态机 / DAG / 制品聚合零变更 |
| ai-orz-org-federation.html | 1 | 机械适配 | 命中 `src/router.rs`（`handlers` 节点）一行路由注册 —— 组织 / 角色继承 / 双模式认证 / 联邦签名零变更 |
| ai-orz-testing.html | 1 | 抽象层不符 | 命中 `src/pkg/tool_registry/builtin_tests.rs`（新增 1 条守卫测试 `conversation_binding_tool_is_not_admin_gated`，锁工具 tag 不得回退 admin）—— 五道门禁判据与 Makefile 零变更（新增的是单测断言本身，不是门禁） |
| ai-orz-voice-call.html | 1 | 机械适配 | 命中 `src/router.rs` 一行路由注册 —— 语音五官链路零变更（`listen_audio.rs` 不在其 nodes，本批未触碰 voice 域） |
| ai-orz-aop.html | 0 | 不刷 | 本批无 AOP 帧变更（本图 `nodes{}` 的 `channel`/`domain` 命中来自 PR 前段 `message_channel.rs` / `domain/mod.rs`，本批零改动）；PR 全量交集的 2 条是既有 PR 内容 |
| ai-orz-data-model.html | 0 | 不刷 | 本批**有**新迁移 `20261220000001_add_project_to_channel_conversations.sql`（给 `message_channel_conversations` 加 `project_id` / `chat_type` / `display_name` 三列 + `idx_mcc_project` 索引），但该图 `nodes{}` 是**三族九表**（users / organizations / agents / projects / tasks / messages / 知识三表），会话子表不在其中（grep 该 HTML「message_channel_conversations」「chat_type」= 0 命中）—— 属「九表之外的辅助表」，不画在该图 |
| ai-orz-memory.html | 0 | 不刷 | 记忆分层 / JSONL / 沉淀零变更 |
| ai-orz-ontology.html | 0 | 不刷 | TBox / 词表 / 漂移治理零变更（词表本轮未变） |
| ai-orz-search.html | 0 | 不刷 | 三路召回 / 属性过滤零变更 |
| ai-orz-tools.html | 0 | 不刷 | 工具壳三协议 / 凭据契约 / 动态注入零变更（本批是把一个既有工具的 **tag** 从 admin 换成 messaging,project_management —— 工具注册元数据，不是工具壳协议） |
| ai-orz-tool-context.html | 0 | 不刷 | 身份注入链零变更 |
| ai-orz-think-path.html | 0 | 不刷 | 两阶段唤醒 / 七相位 / 三层预算 / 落盘链零变更（`awakening.rs` 命中来自 PR 前段，本批未触碰） |
| ai-orz-a2a.html | 0 | 不刷 | A2A 协议面零改动（dist=43） |
| ai-orz-infra.html | 0 | 不刷 | 配置 / 迁移 / 打包零变更（`frontend/build.rs` 命中来自 PR 前段，本批零改动） |
| ai-orz-reflex.html | 0 | 不刷 | 四档阶梯 / 对局变量零变更（dist=27） |
| ai-orz-schedule.html | 0 | 不刷 | cron / 触发 / 留痕零变更（dist=28） |
| ai-orz-stats.html | 0 | 不刷 | 指标采集零变更（dist=32） |

**改动明细（语义增量，不是纯文案）**
- **messaging**：
  - `meta.subtitle`：把末段「项目绑定渠道（scope_project：NULL=通用、非空=专属项目…）+ 入站注入 project_id + Agent↔Agent 的 Final 投影到项目群 IM 渠道（scope_project=项目 && agent_id=发送方…）」整段替换为「项目 ↔ 群会话绑定（message_channel_conversations：project_id / chat_type / display_name，入站 upsert 不覆盖用户绑定）+ 入站归项目「会话绑定优先、渠道 scope_project 兜底」+ 出站三层优先级（有来源原样回复 → 无来源+项目绑群直发绑定群 → 无来源+未绑群私聊兜底）+ Agent↔Agent 的 Final 投影到项目绑定群（只投绑定记录的 channel_id，supports_group_projection 白名单 Lark/Wechat，external_key 去重）+ 配置接口 PUT /message-channels/{id}/conversations 对 Agent 开放」
  - **第 15 张卡改写**：标题「项目绑定渠道 + 项目群投影：Agent↔Agent 对话镜像到 IM 群（本批新增）」→「项目 ↔ 群会话绑定 + 出站三层优先级（本批重写）」；6 条 items 全部换成新口径（会话表三列 + 索引；入站绑定优先/渠道兜底 + upsert 不覆盖 + 群名 best-effort + chat_type 自愈；出站三层优先级 + 只投绑定 channel_id + 只认 group；PUT 接口归属校验 + 只群可绑项目；工具 tag 开放 + 守卫测试禁 admin；边界：不再用 scope_project 做出站路由 / 无绑定即不投影 / p2p 不参与投影）
  - 组件 19 / 连线 21 / 卡片 15 / 视图 3 零变更
  - `meta.repository.revision` → `06a536570a82cacf0e6759e06d31d155df1fa0bc`

**几何指标与基线逐项对照（新产物 vs 旧产物）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价。体积：884,574 → **885,199** B（sha256 前 16 位 `39b444f0d400ab4f`；旧 `4748d9763943fe19`）。

**母本对齐（逐张实测）**
- **messaging**：`diagrams-sync-r60/messaging/candidate.orig.json`（= r60 母本原样）重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` `cmp` **逐字节一致** ⇒ 母本没落后，可直接改字段。
- 新母本存 `diagrams-sync-r61/messaging/candidate.json`（另有 `candidate.orig.json` / `fin1.html` / `fin1/`）。
- 改字段后 4 道门禁全 pass（见下），未降粒度。

**门禁（本地实测 exit code）**
- `archify validate --repo-root` → 0（9 artifact checks、composition showcase 0 errors / 0 warnings）
- `archify finalize --browser-check --out-dir diagrams-sync-r61/messaging/fin1` → 0（validate / deliver / check / browser-check 四道 pass，diagnostics = 0）
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → 0（ok=true，几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `make docs-lint` → 734 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc + articles 十五篇链接）。

**文章同步（2026-12-21 修订）**：第 13 篇 `docs/articles/13-project-group.md` 改写为现行口径《项目有群：绑的是群，不是 bot》（并入原第 14 篇《绑群，不是绑渠道》的会话绑定内容，删掉第 14 篇与旧口径正文）；`docs/articles/README.md` 总纲「人如何交流」轴表与篇目表各 1 行、`docs/index.html` 文章节 15 → 14 条、两句「十五篇」→「十四篇」。技术文章只留现行口径，不保留历史版本。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；`git merge-base --is-ancestor` 逐张实测，只有在 main 的 `ontology` / `search` 两张在链上）。本轮刷的 messaging `revision` 指到 `06a53657`（PR #33 分支已推送 HEAD）。
- **本轮新 `revision` = `06a536570a82cacf0e6759e06d31d155df1fa0bc`**。

### 2026-12-21 增量同步（第 7 批：messaging 1 张重渲染，revision → `523b0791`）

**判图基数**：本批 `git diff --no-renames --name-only 20ad24be..HEAD` 含 AMan 本地未提交的 4 个文件（`frontend/src/pages/finance/message_channel_detail.rs`、`src/service/domain/message/delivery.rs`、`src/service/domain/message/delivery_test.rs`、`src/service/domain/message/mod.rs`，代提交为 `523b0791`）；PR 全量 `origin/main...HEAD` = **164 条**（`--no-renames`）。20 张全量重判（**不继承上一轮结论**），求交取每张图内嵌 `archify-source-evidence-data` 的 `nodes{}` 展开路径集 ∩ 本批 4 条。

**逐图判定（touched>0 全列；touched=0 的 19 张逐张给领域理由）**

| 图 | touched | 档位 | 一句话理由 |
|---|---:|---|---|
| ai-orz-messaging.html | 2 | **真需刷** | 命中 `src/service/domain/message/delivery.rs`（`resolve_outbound_group_target` 加 `sender_agent_id` 渠道 Agent 归属门闩 + `deliver_projection` 传 `Some(from_agent_id)`）与 `src/service/domain/message/mod.rs`（`deliver_projection` 契约注释改「群会话 project_id && 渠道 agent_id=from_agent_id」）。本批在出站三层优先级的第 2 层上**加了一道判定**（绑定群渠道绑的 Agent 不是产出方 → 不借这个 bot 发言，主链路降级私聊 / 投影跳过），属该图第 15 张卡（出站三层优先级）的主语机制 ⇒ 加 1 条 items + 副标 / 视图 note 补门闩 + revision 前进 |
| ai-orz-frontend.html | 0 | 不刷 | 本批改的 `frontend/src/pages/finance/message_channel_detail.rs`（行内下拉每个 option 显式 `selected`）**不在**该图 nodes 里（页级骨架节点是 chat / agent_detail / workspace / docs / cache / live_center 等）；改的是表单控件选中态，不是页面结构 |
| ai-orz-architecture.html | 0 | 不刷 | 容器级总图；本批只在消息域内改一个私有 helper 的签名与两条调用点，分层 / 容器清单 / 依赖方向零变更 |
| ai-orz-a2a.html | 0 | 不刷 | A2A 协议面零改动 |
| ai-orz-aop.html | 0 | 不刷 | AOP 帧 / 消费者零改动 |
| ai-orz-data-model.html | 0 | 不刷 | 无 DDL（三列 + 索引在上一批 `20261220000001` 已落） |
| ai-orz-infra.html | 0 | 不刷 | 配置 / 迁移 / 打包零改动 |
| ai-orz-memory.html | 0 | 不刷 | 记忆分层 / 沉淀零改动 |
| ai-orz-ontology.html | 0 | 不刷 | TBox / 词表零改动 |
| ai-orz-org-federation.html | 0 | 不刷 | 组织 / 角色继承 / 联邦零改动 |
| ai-orz-reflex.html | 0 | 不刷 | 四档阶梯 / 对局变量零改动 |
| ai-orz-schedule.html | 0 | 不刷 | cron / 触发零改动 |
| ai-orz-search.html | 0 | 不刷 | 三路召回零改动 |
| ai-orz-stats.html | 0 | 不刷 | 指标采集零改动 |
| ai-orz-task-project.html | 0 | 不刷 | 任务状态机 / DAG / 制品零改动 |
| ai-orz-testing.html | 0 | 不刷 | 新增 4 条单测（投影 / 主链路 的 skip + allow 正向锁），五道门禁判据与 Makefile 零改动 |
| ai-orz-think-path.html | 0 | 不刷 | 两阶段唤醒 / 七相位 / 三层预算零改动 |
| ai-orz-tool-context.html | 0 | 不刷 | 身份注入链零改动 |
| ai-orz-tools.html | 0 | 不刷 | 工具壳三协议 / 凭据契约零改动 |
| ai-orz-voice-call.html | 0 | 不刷 | 语音五官链路零改动（`listen_audio.rs` 不在其 nodes，本批未触碰 voice 域） |

**改动明细（语义增量）**
- **messaging**：
  - `meta.subtitle`：出站三层优先级那段补「群直发前过渠道 Agent 归属门闩：绑定群渠道绑的是 Agent X，只有 X 产出的消息才能借它发，不一致降级私聊 / 投影跳过」
  - **第 15 张卡**标题 →「项目 ↔ 群会话绑定 + 出站三层优先级 + 渠道 Agent 归属门闩」，**7 条 items**（原 6 条 + 新 1 条「渠道 Agent 归属门闩（本批新增）」：`resolve_outbound_group_target` 加 `sender_agent_id`；绑定群渠道若绑了 Agent X，只有 X 产出的消息才能借它群直发；不一致 → 主链路降级私聊（DAO 的 agent 过滤挡掉专属渠道）/ 投影跳过；渠道未绑 Agent 视为通用渠道不变；查渠道失败 / 渠道已删一律降级不放行 fail-closed）
  - `deliver` 视图 note：「Agent↔Agent Final 另投影一份到项目群（项目绑定的 IM 渠道；群直发前过渠道 Agent 归属门闩）」
  - 组件 19 / 连线 21 / 卡片 15 / 视图 3 零变更（未加组件、未动连线、未动坐标）
  - `meta.repository.revision` → `523b07915813034dda845cec20e233291cbfb380`

**几何指标与基线逐项对照（新产物 vs 旧产物）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价。体积：885,129 → **885,960** B（sha256 前 16 位 `fefaeb14d6af3619`；旧 `13cde7c0fa554747`）。

**母本对齐（实测）**
- **messaging**：r62 母本（`diagrams-sync-r62/messaging/candidate.json`）重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` 逐字节一致（sha 前 16 `13cde7c0fa554747`）⇒ 母本没落后，可直接改字段。
- 新母本存 `diagrams-sync-r63/messaging/candidate.json`（另有 `candidate.orig.json` / `fin1.html` / `fin1/`）。

**门禁（本地实测 exit code）**
- `archify validate architecture … --repo-root` → ok=true
- `archify finalize … --browser-check --out-dir diagrams-sync-r63/messaging/fin1` → ok=true / status pass（validate / deliver / check / browser-check 四道全 pass，diagnostics = 0）
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `make docs-lint` → 733 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc + 第 13 篇 li 的 desc）。

**文章同步**：第 13 篇 `docs/articles/13-project-group.md`（《项目有群：绑的是群，不是 bot》）的出站三层优先级段补「渠道 Agent 归属门闩」两条 bullet + 投影段补「绑定群渠道绑的不是产出方也不投影」+ 删掉「`deliver_projection` 的 `_from_agent_id` 已不用」那条已不成立的局限（本批起 `from_agent_id` 重新参与判定）；`docs/articles/README.md` 轴表与篇目表各 1 行补门闩；`docs/modules/04-对话与消息/C-知识/消息渠道管理.md` 出站三段段补门闩。技术文章只留现行口径，不新增篇目。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有在 main 的 `ontology` / `search` 两张在链上）。本轮刷的 messaging `revision` 指到 `523b0791`（PR #33 分支 HEAD）。
- **本轮新 `revision` = `523b07915813034dda845cec20e233291cbfb380`**。

### 2026-12-22 增量同步（PR #34 追加批：3 张重渲染 think-path / reflex / frontend，revision → `38d8ed4a`）

**判图基数**：`git diff --no-renames --name-only origin/main...HEAD` = 入场 `38d8ed4a` 时 **55 条 / 5 笔**；加 2 笔文档提交（`4ff802d6` / `e3783498`）后的 PR 全量 = **65 条 / 7 笔**（`feature/intent-strength-reflex-graph-20261221`）。与每张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交（本批代码路径=31 条，`33f29253..38d8ed4a`）。

| 图 | touched（PR 全量） | 档位 | 理由 |
|---|---|---|---|
| ai-orz-think-path.html | 2 | **真需刷** | `thinking_intensity` 相关卡「思考强度：判相对偏移，先验与兜底分离」是旧口径（未写 4c86b9c1 的「awaken 由意图识别直出 thinking_intensity_offset」，仍像小脑全场景）→ 改卡 |
| ai-orz-reflex.html | 1 | **真需刷** | 「为什么生命周期要分层」卡写「压缩回环保底关闭（反射不该越跑越长）」，与 33f29253 冲突（`context_compaction` false→true，反射外层图 deliberate → compact → archive）；补 1 条 reflex_graph 句 |
| ai-orz-frontend.html | 1 | **真需刷** | 命中 workbench（`workspace/mod.rs`，8724ce5f 改）；卡「聊天输入区统一 + 消息身份视角」写工作台上下文「三元组」重载（实为四元组含 reception_agent_id）、「取数三条链路」同口径（实为四条含 SSE）且未写 Global 无上下文＝与接待 Agent 的 1v1 跨项目上下文 → 改卡 + subtitle 补一句 |
| ai-orz-memory.html | 2 | 不刷（**抽象层不符**） | 命中 `prompt_builder.rs`（set_thinking_intensity_base 在 4c86b9c1 加的 prompt 装配面）+ `think_loop.rs`；该图承载四层记忆/沉淀/召回，本批未改记忆语义 |
| ai-orz-task-project.html | 2 | 不刷（**抽象层不符**） | 命中 `think_loop.rs` + `workspace/mod.rs`；该图讲任务状态机/DAG/项目聚合，`board` 只是「看板落到 frontend/pages/workspace/」的落点引用，8724ce5f 只改工作台聊天消息取数（1v1 收窄），未改看板/席位/任务语义 |
| ai-orz-tools.html | 1 | 不刷（**抽象层不符**） | 命中 `think_loop.rs`（think 轮次驱动）；工具壳/凭据/授权/策略零变更 |
| ai-orz-voice-call.html | 1 | 不刷（**机械适配**） | 命中 `runtime/mod.rs` 仅 1 行 `pub(crate) mod reflex_graph;` 模块声明（33f29253），语音五官/通话链路零变更 |
| ai-orz-messaging.html | 0 | 不刷 | 本批 3 笔未触消息域（渠道/门闩/SQL 收窄均未动；前轮 523b0791 已刷）；两问：承载域无形态级重写、evidence revision `523b0791` 距 HEAD 6 批 |
| ai-orz-a2a.html | 0 | 不刷 | A2A 协议面零改动；revision b5eac4ee 距 HEAD 24 |
| ai-orz-aop.html | 0 | 不刷 | AOP 帧/消费者零改动；revision 40d57819 距 HEAD 13 |
| ai-orz-architecture.html | 0 | 不刷 | 容器级总图：本批未新增/删除容器或主链路；「压缩回环」句在讲两阶段唤醒（非反射层），成立 |
| ai-orz-data-model.html | 0 | 不刷 | 无 DDL（seed 2.0.0 只改快照 JSON 结构，不改表） |
| ai-orz-infra.html | 0 | 不刷 | 配置/迁移/打包零改动 |
| ai-orz-ontology.html | 0 | 不刷 | TBox/词表零改动（图谱 ABox 沉淀不进图） |
| ai-orz-org-federation.html | 0 | 不刷 | 组织/角色/联邦零改动 |
| ai-orz-schedule.html | 0 | 不刷 | cron/触发零改动 |
| ai-orz-search.html | 0 | 不刷 | 三路召回零改动 |
| ai-orz-stats.html | 0 | 不刷 | 指标采集零改动 |
| ai-orz-testing.html | 0 | 不刷 | 新增 seed 护栏与前端回归测试，五道门禁判据与 Makefile 零改动 |
| ai-orz-tool-context.html | 0 | 不刷 | 身份注入链零改动 |

**改动明细（语义增量，仅卡片文案 + revision，组件/连线/卡片数/视图零变更）**
- **think-path**（16 卡 / 18 组件 / 17 连线 / 4 视图不变）：
  - 第 10 张卡（0-based 9）标题 →「思考强度：判相对偏移，先验与兜底分离（2026-12-22 更新）」；items 5 条：基准/折算保留 + 新增「awaken 主链的强度改由意图识别直出：IntentAnalysis.thinking_intensity_offset（-50..+50），IntentAnalyze 已读完输入/前序/召回，不再在意图后再调小脑」+「Reflex / Summary / Compact 仍走小脑场景；Settle 仍走场景偏移兜底；同轮 deliberate / discover / compact / summary 复用同一 Selected」+ 旧句保留（相对量）+「强度随输出事件下发」；删「先验偏移只是建议，不参与二次叠加」旧表述（与「意图直出」冲突）。
  - `meta.repository.revision` → `38d8ed4ae4a7e5d556620c9aa8c8d5dbf0337b10`
- **reflex**（15 卡 / 16 组件 / 15 连线 / 5 视图不变）：
  - 第 4 张卡（0-based 3）「为什么生命周期要分层」第 3 条 → 改写：去「压缩回环保底关闭」，改为「context_compaction=true —— 反射旁路大脑跑与 awaken 同一台 ThinkPathEngine（reflex_graph 外层图：deliberate → compact → archive，溢出压缩回环 MAX_COMPACTIONS=4）」；追加第 5 条「2026-12-22：反射外层图收敛为 reflex_graph（blueprint / state / nodes / runner），生命周期只负责跑图取回 Final 正文」。
  - `meta.repository.revision` → `38d8ed4a…`
- **frontend**（9 卡 / 17 组件 / 17 连线 / 3 视图不变）：
  - 第 7 张卡（0-based 6）「聊天输入区统一 + 消息身份视角」2 条改：工作台上下文「项目 / 任务 / Agent」三元组 → 「项目 / 任务 / Agent / 接待 Agent」四元组（接待 Agent 异步到位也触发一次重载）；「取数三条链路」→「取数四条链路…双向收窄…；Global 无上下文 = 与当前接待 Agent 的 1v1，跨所有项目上下文」。
  - `meta.subtitle`：`1v1 严格双向）` → `1v1 严格双向，Global 无上下文=与接待 Agent 的 1v1）`
  - `meta.repository.revision` → `38d8ed4a…`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | think-path 旧→新 | reflex 旧→新 | frontend 旧→新 |
|---|---|---|---|
| properCrossings | 0→0 | 0→0 | 0→0 |
| maxBends | 2→2 | 3→3 | 3→3 |
| routesOverSuggestedBends | 0→0 | 1→1 | 1→1 |
| maxStretch | 1→1 | 1.164→1.164 | 1.128→1.128 |
| minSegmentPx | 60→60 | 24→24 | 16→16 |
| minInteriorSegmentPx | 153→153 | 146→146 | 124→124 |
| ambiguousCorridors | 0→0 | 0→0 | 0→0 |
| desktopReadabilityIssues | 0→0 | 0→0 | 0→0 |
| minProjectedNodeTextPx | 6.73→6.73 | 7.233605442176871→同 | 7.5→7.5 |

体积：think-path 878,027 → **878,366 B**（sha256 前 16 `6748ea74eda611ad`）；reflex 874,495 → **874,786 B**（`c3e63a131e224cb9`）；frontend 871,252 → **871,489 B**（`0a0d735aea583caf`）。

**母本对齐（实测）**：think-path 用上轮回填的 r50 草稿（与已交付产物逐字节一致，sha `72524a22`，878,027 B）；reflex 用 r56 母本（与产物逐字节一致，sha `02feb3f1`）；frontend 用 r58 母本（与产物逐字节一致，sha `1b4c60b8`）。新母本存 `diagrams-sync-r64/{think-path,reflex,frontend}/candidate.json`。

**门禁（本地实测 exit code）**：三张各 `archify validate --repo-root` ok=true 0 errors/0 warnings → `finalize --browser-check --out-dir diagrams-sync-r64/<图>/fin1` ok=true status pass（validate/deliver/check/browser-check 四道全 pass，diagnostics=0） → 装产物后 `archify check docs/diagrams/ai-orz-<图>.html --json` ok=true（几何如上表）。`docs/diagrams/*.json` 收据实测 **0**。

**入口三处已同步**：`docs/diagrams/README.md`（三张图清单行 + 本节）、`docs/ARCHITECTURE.md`（三张图导航行 + 图清单表行）、`docs/index.html`（三张图卡片 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有 ontology / search 在链上）。本轮刷的三张 revision 指到 `38d8ed4a`（PR #34 分支 HEAD）。

### 2026-12-22 增量同步（PR #34 追加批：群聊上下文出站 + 入站通用渠道兜底，1 张重渲染 messaging，revision → `ea6af310`）

**判图基数**：`git diff --no-renames --name-only origin/main...HEAD` = 入场 **94 条 / 11 笔**（含 AMan 本地未提交变更的代提交 `ea6af310`）；加本轮 2 笔文档提交后的 PR 全量 = **100 条 / 13 笔**（`feature/intent-strength-reflex-graph-20261221`）。与每张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交（本批代码路径 = 20 条，`7610bd26..ea6af310`）。

| 图 | touched（PR 全量） | touched（本批） | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-messaging.html | 4 | 2 | **真需刷** | 命中 `src/service/domain/message/delivery.rs` + `src/service/domain/message/mod.rs`（本批把出站群目标从「三层优先级」重写为「引用回复 → 来源群 → 项目绑群 → 私聊」，并把 `deliver_projection` 收口进 `send_to_agent`、`resolve_outbound_group_target` 加 `source_chat_id` 参数）。第 15 张卡「出站三层优先级 + 项目绑定群定位」的口径被整段推翻 ⇒ 改卡 + subtitle 重写 + deliver 视图 note 改写 + revision 前进 |
| ai-orz-org-federation.html | 1 | 1 | 不刷（**抽象层不符**） | 命中 `src/service/domain/finance/identity_credential.rs` 的 `credential` 节点 —— 该图讲组织 / 角色继承 / 联邦组网，credential 节点只写「身份凭证域 · 5 类型 • 统一 CRUD」；本批改的是 `lark_auth_start` 的「授权 APP 按默认凭证校准 `.lark-cli/config.json`」（飞书渠道授权行为），不是凭证域本身的结构 / 语义，图上无该口径可改 |
| ai-orz-memory.html | 2 | 0 | 不刷（**抽象层不符**） | 命中 `prompt_builder.rs` + `think_loop.rs`；该图承载四层记忆 / 沉淀 / 召回，本批未改记忆语义 |
| ai-orz-task-project.html | 2 | 0 | 不刷（**抽象层不符**） | 命中 `workspace/mod.rs` + `think_loop.rs`；任务状态机 / DAG / 项目聚合零改动 |
| ai-orz-think-path.html | 2 | 0 | 不刷 | 命中 `builder/default.rs` + `think_loop.rs`；两阶段唤醒 / 七相位 / 三层预算零改动（前轮已刷，revision `38d8ed4a`） |
| ai-orz-tools.html | 2 | 0 | 不刷 | 命中 `script_registry.rs`（上一批 `7610bd26` 已判，非本批）+ `think_loop.rs`；工具壳 / 凭据 / 授权零改动 |
| ai-orz-voice-call.html | 2 | 0 | 不刷 | 命中 `dal/message.rs` + `runtime/mod.rs`（前批）；语音五官 / 通话链路零改动 |
| ai-orz-frontend.html | 1 | 0 | 不刷 | 命中 `workspace/mod.rs`（前批）；本批前端只改 `pages/finance/identity.rs`（授权 APP 标签），不在该图 nodes |
| ai-orz-reflex.html | 1 | 0 | 不刷 | 命中 `lifecycle/reflex.rs`（前批）；本批未触反射 |
| ai-orz-a2a.html | 0 | 0 | 不刷 | A2A 协议面零改动；revision `b5eac4ee` 距 HEAD 30 批 |
| ai-orz-aop.html | 0 | 0 | 不刷 | AOP 帧 / 消费者零改动；revision `40d57819` 距 HEAD 19 批 |
| ai-orz-architecture.html | 0 | 0 | 不刷 | 容器级总图：本批未新增 / 删除容器或主链路；「项目群投影」一句仍成立（口径细化在 messaging 图） |
| ai-orz-data-model.html | 0 | 0 | 不刷 | 无 DDL（本批无迁移：`message_channel_conversations` 三列是 12-20 加的，图内九表本就不含会话子表） |
| ai-orz-infra.html | 0 | 0 | 不刷 | 配置 / 迁移 / 打包零改动 |
| ai-orz-ontology.html | 0 | 0 | 不刷 | TBox / 词表零改动（图谱 ABox 沉淀不入图） |
| ai-orz-schedule.html | 0 | 0 | 不刷 | cron / 触发零改动 |
| ai-orz-search.html | 0 | 0 | 不刷 | 三路召回零改动 |
| ai-orz-stats.html | 0 | 0 | 不刷 | 指标采集零改动 |
| ai-orz-testing.html | 0 | 0 | 不刷 | 新增 7 条单测（入站身份 / 群上下文 / 投影），五道门禁判据与 Makefile 零改动 |
| ai-orz-tool-context.html | 0 | 0 | 不刷 | 身份注入链零改动 |

**改动明细（语义增量，仅卡片文案 + revision，组件 / 连线 / 卡片数 / 视图零变更）**
- **messaging**（15 卡 / 19 组件 / 21 连线 / 3 视图不变）：
  - `meta.subtitle` 出站段整段替换：旧「出站三层优先级（有来源原样回复 → 无来源+项目绑群直发绑定群 → 无来源+未绑群私聊兜底…）」→ 新「入站身份两级归属（sender (app_id, open_id) 命中专属渠道 → 该渠道归属者为 from_id；未命中按会话绑定 / 同 app 通用渠道兜底；配了 lark_open_id 的专属渠道拒非绑定发送者）+ 出站优先级（引用回复 → 来源群：消息自带/沿链继承 chat_id 反查会话绑定挑本 Agent 活跃群渠道 → 项目绑群 → 私聊兜底；两路群目标都过渠道 Agent 归属门闩）+ Agent↔Agent 的 Final 投影统一收口在 send_to_agent（来源群优先，无群上下文且未绑群不投影）」
  - **第 15 张卡改写**：标题「项目 ↔ 群会话绑定 + 出站三层优先级 + 渠道 Agent 归属门闩」→「项目 ↔ 群会话绑定 + 出站群目标优先级（来源群优先）+ 渠道 Agent 归属门闩」；items 7 条 → 8 条（新增「入站身份两级归属」「群上下文补全」「投影统一收口在 send_to_agent」；「出站三层优先级」改「出站优先级（引用回复 → 来源群 → 项目绑群 → 私聊兜底）」；「渠道 Agent 归属门闩」保留并补 Active 过滤）
  - `deliver` 视图 note：「…Agent↔Agent Final 另投影一份到项目群（项目绑定的 IM 渠道；群直发前过渠道 Agent 归属门闩）」→「…Agent↔Agent 的 Final 统一在 send_to_agent 内投影到群（来源群优先 → 项目绑定群兜底；群直发前过渠道 Agent 归属门闩）」
  - `meta.repository.revision` → `ea6af3104a965c50fbc3fb29abc6969ab3d6a38c`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价。体积：885,960 → **887,387** B（sha256 前 16 位 `d55d1685ff438a5b`；旧 `fefaeb14d6af3619`）。

**母本对齐（实测）**
- **messaging**：r63 母本（`diagrams-sync-r63/messaging/candidate.json`）重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` 逐字节一致（`cmp` 无差异，sha `fefaeb14…`）⇒ 母本没落后，可直接改字段。
- 新母本存 `diagrams-sync-r65/messaging/{candidate.json, candidate.orig.json, fin1.html, fin1/}`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r65/messaging/fin1 --repo-root` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass / diagnostics = 0
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `make docs-lint` → 733 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇，15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc + 第 13 篇 li 的 desc）。

**文章同步**：第 13 篇（《项目有群：绑的是群，不是 bot》）出站章节改写为「引用回复 → 来源群 → 项目绑群 → 私聊兜底」、投影章节改写为「统一在 send_to_agent 内收口」、新增「入站身份：谁能发、以谁的名义」一节、删「未绑定发送者整条丢弃」旧句；`docs/articles/README.md` 轴表 / 篇目表各 1 行 + `docs/index.html` 第 13 篇 desc + `docs/modules/04-对话与消息/C-知识/消息渠道管理.md` 出站段 / 投影段 / 新增入站身份段同步。技术文章只留现行口径，不新增篇目。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有 ontology / search 在链上）。本轮刷的 messaging `revision` 指到 `ea6af310`（PR #34 分支 HEAD）。

### 2026-12-24 增量同步（PR #35 收口轮：4 张重渲染 reflex / voice-call / messaging / frontend，revision → `395b32cb`）

**判图基数**：`git diff --name-only origin/main...HEAD` = **33 条路径**（入场实测，`origin/main` = `fc5cb9a1` 已含 PR #36 / #37；PR #35 分支在收口前已 merge main 得 `395b32cb`）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。本轮为收口轮：代码笔（`73402bcd` → `d3572031` → `d2d6e412` → `f820095c` → `395b32cb`）已落，本轮只做文档笔 + 图纸笔。

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-voice-call.html | 7 | dock←`workspace/dock.rs`；panel←`components/voice/mod.rs`；topology←`components/voice/call.rs`；uplink←`call.rs`；stream←`voice/mod.rs`；asr←`handlers/voice/asr.rs`；transcript←`dal/message.rs` | **真需刷** | 命中 panel / topology（主语组件本人）：P0-5 `DialFlight` 五态 + `DIAL_ABANDONED` 推翻第 2 张卡「离开场景=挂断、兜底判据用 `begin_hang_up()`」的旧口径（Dialing 期 `begin_hang_up()` 返回 false，须单列 `DialFlight::abandon`）；P0-1 `on_call_ended` 三出口（挂断成功 / WS 断线 / stop_all）落入第 7 张卡「退出用 replace、按钮态按 `resolve_scene_for_buttons` 校正」同段 |
| ai-orz-reflex.html | 2 | host←`pkg/reflex/host.rs`；context←`pkg/reflex/context.rs` | **真需刷** | 命中 context 节点（主语组件本人）：`ReflexContext::accepts` 空绑定→false、`accepts_values` actual 必须 Some==expected；`routes_to_reflex` 收紧为 `binding.is_some_and(accepts)`。「只挡显式他域」的 sublabel 已过期 → 改「须显式匹配绑定」；第 15 张卡补路由收紧一条 |
| ai-orz-messaging.html | 2 | delivery←`domain/message/delivery.rs`；dal←`dal/message.rs` | **真需刷** | 命中 delivery（主语组件本人）：新增 `resolve_message_context`（4 调用点）本批 0 张卡提及 → 新增第 16 张卡（未填继承 ctx / 缺侧仅同项目·同任务才补齐 / 空串折叠 / `__default__` 哨兵折叠） |
| ai-orz-frontend.html | 1 | workbench←`pages/workspace/mod.rs` | **真需刷** | 命中 workbench（主语组件本人）：P0-3 专注首帧同步派生 + P0-6 `TaskAnchorState` 三态闸门 + P0-1 退出场景清 URL 后缀 + P0-5 DialFlight 均为工作台发送链行为重写 → 新增第 10 张卡 |
| ai-orz-task-project.html | 1 | board←`frontend/src/pages/workspace/mod.rs` | 不刷（**抽象层不符**） | 命中 `board` 节点的同一路径 `workspace/mod.rs`，但该图承载任务六态 / DAG / 验收 / 项目聚合 —— 本批零改动；`board` 节点只是顺带把工作台页当作看板挂载点 |
| ai-orz-a2a.html | 0 | — | 不刷 | A2A 协议面零改动；revision `b5eac4ee` 距 HEAD 28 批；承载域无形态级重写 |
| ai-orz-aop.html | 0 | — | 不刷 | AOP 帧 / 消费者零改动；revision `40d57819` 距 HEAD 17 批 |
| ai-orz-architecture.html | 0 | — | 不刷 | 容器级总图：本批未新增/删除容器或主链路；revision `5613feec` 距 HEAD 15 批 |
| ai-orz-data-model.html | 0 | — | 不刷 | 无 DDL / 无迁移；revision `a4a3e46a` 距 HEAD 10 批 |
| ai-orz-infra.html | 0 | — | 不刷 | 配置 / 迁移 / 打包零改动；revision `40d57819` 距 HEAD 17 批 |
| ai-orz-memory.html | 0 | — | 不刷 | 四层记忆 / JSONL 零改动；revision `241dc1a4` 距 HEAD 16 批 |
| ai-orz-ontology.html | 0 | — | 不刷 | TBox / 词表零改动（图谱 ABox 沉淀不进图）；revision `46e93b03` 在 origin/main 祖先链上，距 HEAD 21 批 |
| ai-orz-org-federation.html | 0 | — | 不刷 | 组织 / 角色 / 联邦零改动；revision `b5eac4ee` 距 HEAD 28 批 |
| ai-orz-schedule.html | 0 | — | 不刷 | cron / 触发零改动；revision `1c06dc76` 距 HEAD 13 批 |
| ai-orz-search.html | 0 | — | 不刷 | 三路召回零改动；revision `46e93b03` 在 origin/main 祖先链上，距 HEAD 21 批 |
| ai-orz-stats.html | 0 | — | 不刷 | 指标采集零改动；revision `40d57819` 距 HEAD 17 批 |
| ai-orz-testing.html | 0 | — | 不刷 | 新增 30 条测试（routing_tests 153 行 + mode_tests 比契约 + 前端 15 条），五道门禁判据与 Makefile / check.sh 零改动；revision `b5eac4ee` 距 HEAD 28 批 |
| ai-orz-think-path.html | 0 | — | 不刷 | 两阶段唤醒 / 七相位 / 三层预算零改动（前轮已刷，revision `38d8ed4a` 距 HEAD 9 批） |
| ai-orz-tool-context.html | 0 | — | 不刷 | 工具调用上下文身份注入链零改动；revision `de83de50` 距 HEAD 12 批 |
| ai-orz-tools.html | 0 | — | 不刷 | 工具壳 / 凭据 / 授权零改动；revision `de83de50` 距 HEAD 12 批 |

**改动明细（语义增量：4 张均只改卡片文案 / sublabel / subtitle / revision，组件、连线、视图零变更）**
- **voice-call**（8 卡 / 组件与连线同前）：第 2 张卡 2 条改写 —— 第 6 条 `**离开场景 = 挂断**` 追加「拨号在飞时离场（P0-5）：`DialFlight` 五态 …… `land_err` 一律回 Idle」；第 7 条 `兜底判据用拨号器自己的 begin_hang_up()` 追加「拨号期离场走 `DialFlight::abandon()` 单独判据 …… 三处离场（use_drop / stop_all / hang_up）都调 abandon()」；第 7 张卡（0-based 6）第 4 条（`resolve_scene_for_buttons` 那条）追加「退出场景即清 URL 后缀（P0-1 / F1）：on_call_ended 三出口 → `navigator.replace` 回 `agent:<aid>` …… `scene_stale_step` + `was_reflex` 守卫」；`meta.subtitle` 追加「通话结束即清 URL 场景后缀 · 拨号在飞离场 DialFlight」；`meta.repository.revision` → `395b32cb`。
- **reflex**（15 卡不变）：`context` 组件 sublabel「只挡显式他域」→「须显式匹配绑定」；第 15 张卡追加 1 条「路由收紧（2026-12-24）：`routes_to_reflex` = 非 Resting + focus==Reflex + 存在 binding 且 `binding.accepts(project, task)` …… `accepts_values` actual 必须 Some == expected」；`meta.repository.revision` → `395b32cb`。
- **messaging**（15 → **16 卡**，+1）：新增第 16 张卡「投递上下文继承 resolve_message_context（2026-12-24 新增）」5 条（未填继承 ctx · 缺侧仅同项目/同任务补齐 · 空串/纯空白视同未填 · `__default__` 折叠 · 4 个调用点含派单仅 project 继承 · @ 优先级）；`meta.subtitle` 追加一段；`meta.repository.revision` → `395b32cb`。
- **frontend**（9 → **10 卡**，+1）：新增第 10 张卡「工作台专注发送三态闸门 + 退出场景清 URL（2026-12-24 新增）」5 条（P0-3 `in_focus_scene_for_send` 同步派生 · P0-6 `TaskAnchorState` 三态 · Ready 但 tid 不匹配按 Loading 拦 · P0-1 清 URL 后缀三出口 · P0-5 DialFlight）；`meta.subtitle` 追加；`meta.repository.revision` → `395b32cb`。

**几何指标与基线逐项对照（新产物 vs 旧产物）**
| 指标 | reflex 旧→新 | voice-call 旧→新 | messaging 旧→新 | frontend 旧→新 |
|---|---|---|---|---|
| properCrossings | 0→0 | 0→0 | 0→0 | 0→0 |
| maxBends | 3→3 | 2→2 | 2→2 | 3→3 |
| routesOverSuggestedBends | 1→1 | 0→0 | 0→0 | 1→1 |
| maxStretch | 1.164→1.164 | 1.195→1.195 | 1→1 | 1.128→1.128 |
| minSegmentPx | 24→24 | 24→24 | 55→55 | 16→16 |
| minInteriorSegmentPx | 146→146 | 123→123 | 157→157 | 124→124 |
| ambiguousCorridors | 0→0 | 0→0 | 0→0 | 0→0 |
| desktopReadabilityIssues | 0→0 | 0→0 | 0→0 | 0→0 |
| minProjectedNodeTextPx | 7.233605442176871→同 | 6.413793103448276→同 | 6.2521008403361344→同 | 7.5→7.5 |

逐项相等 ⇒ 本轮零几何代价（只改卡片文案、没动组件坐标）。体积：reflex 874,786 → **875,215 B**（sha256 前 16 `aae356a9498597d4`）；voice-call 880,316 → **881,697 B**（`608b94d2227e79cb`）；messaging 887,387 → **889,026 B**（`59dd66ae4c62d010`）；frontend 871,489 → **873,459 B**（`72284fd19b089765`）。

**母本对齐（实测）**：四张母本（r64 reflex / frontend，r59 voice-call，r65 messaging）编译产物与入库 `HEAD:docs/diagrams/ai-orz-<图>.html` 全部 `cmp` 逐字节一致（reflex `c3e63a13…`·874,786 B；frontend `0a0d735a…`·871,489 B；voice-call `b140fbc5…`·880,316 B；messaging `d55d1685…`·887,387 B）⇒ 母本没落后，可直接在其上改字段。新母本存 `diagrams-sync-r66/{reflex,voice-call,messaging,frontend}/candidate.json`。

**门禁（本地实测 exit code）**：四张各 `archify validate --repo-root` ok=true（9 artifact checks；composition showcase 0 errors / 0 warnings）→ `archify finalize --browser-check --out-dir diagrams-sync-r66/<图>/fin1 --repo-root` ok=true / status pass（validate · deliver · check · browser-check 四道全 pass，diagnostics=0）→ 装产物后 `archify check docs/diagrams/ai-orz-<图>.html --json` ok=true（几何如上表）。`docs/diagrams/*.json` 收据实测 **0**。

**入口三处已同步**：`docs/diagrams/README.md`（四张图清单行 + 本节）、`docs/ARCHITECTURE.md`（四张图导航行 + 图清单表行）、`docs/index.html`（四张图卡片 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有 ontology / search 在链上，`46e93b03`）。本轮刷的四张 `revision` 指到 `395b32cb`（PR #35 分支的 merge-main 提交，已存在本地；尚未 push —— push 后即成为 PR 分支祖先）。未刷的 16 张 `dist_to_head`（`git rev-list --count <rev>..HEAD`）：a2a/org-federation/testing 28、aop/infra/stats 17、memory 16、architecture 15、schedule/task-project 13、tool-context/tools 12、data-model 10、think-path 9、ontology/search 21。

### 2026-12-24 增量同步（PR #38 收口轮：2 张重渲染 aop / messaging，revision → `02f038a0`）

**判图基数**：`git diff --name-only origin/main...HEAD` = **10 条路径**（入场实测，`origin/main` = `0e6f90c9`；分支 `feat/lark-bot-added-conversation` 只 1 笔 `02f038a0`）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。本轮为收口轮：代码笔 `02f038a0` 已落并 push，本批只做文档笔 + 图纸笔。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-aop.html | 1 | consumer←`src/consumer/mod.rs` | **真需刷** | 命中 consumer 节点（主语组件本人）：新 consumer `lark_bot_added` 注册使 register_consumer 22→23 处、Async 10→11（图第 5 张卡「20 处注册，Sync 与 Async 各 10 个」的口径数字过期，且该卡是「Sync 与 Async 现行分布（实测）」的实测口径卡）；并补一条「topic 无 Producer ⇒ 不声明 notify_producer」的例外判据 |
| ai-orz-messaging.html | 0 | — | **真需刷** | touched=0 但答两问均命中：①本批重写消息域承载形态——飞书 WS 新增 `im.chat.member.bot.added_v1` 分流 + 新 AOP topic `lark.bot.added` + 新 consumer `lark_bot_added` + `LarkDalImpl::bind_bot_added_conversation` 建群会话记录（该图第 15 张卡「项目 ↔ 群会话绑定」讲 `message_channel_conversations` 的产生与绑定，本批新增一条建档路径）；②图内 evidence `revision` = `395b32cb` 距 HEAD 2 批。→ 新增第 17 张卡 |
| ai-orz-architecture.html | 1 | channels/async←`src/consumer/mod.rs` | 不刷（**机械适配·注册行**） | 命中只是 `src/consumer/mod.rs` 多一行 `register_consumer`（+5 行注册注释），总图 `channels` 节点讲「入站消费者注册」、`async` 节点讲「消费者注册」的装配位置，容器级抽象不变（无新增容器 / 无主链路变化）；总图不含消费者数量口径 |
| ai-orz-data-model.html | 0 | — | 不刷 | 无 DDL / 无迁移（零新增 SQL，复用 `message_channel_conversations` 既有 upsert）；revision `a4a3e46a` 距 HEAD 6 批 |
| ai-orz-frontend.html | 0 | — | 不刷 | 前端零改动；revision `395b32cb` 距 HEAD 2 批，承载域无形态级重写 |
| ai-orz-infra.html | 0 | — | 不刷 | 配置 / 迁移 / 打包零改动；revision `40d57819` 距 HEAD 13 批 |
| ai-orz-memory.html | 0 | — | 不刷 | 四层记忆 / JSONL 零改动；revision `241dc1a4` 距 HEAD 12 批 |
| ai-orz-ontology.html | 0 | — | 不刷 | TBox / 词表零改动（图谱 ABox 沉淀不进图）；revision `46e93b03` 距 HEAD 17 批 |
| ai-orz-org-federation.html | 0 | — | 不刷 | 组织 / 角色 / 联邦零改动；revision `b5eac4ee` 距 HEAD 24 批 |
| ai-orz-schedule.html | 0 | — | 不刷 | cron / 触发零改动；revision `1c06dc76` 距 HEAD 9 批 |
| ai-orz-search.html | 0 | — | 不刷 | 三路召回零改动；revision `46e93b03` 距 HEAD 17 批 |
| ai-orz-stats.html | 0 | — | 不刷 | 指标采集零改动；revision `40d57819` 距 HEAD 13 批 |
| ai-orz-testing.html | 0 | — | 不刷 | 新增 8 条测试（DAL 3 / ws 3 / 事件信封 1 / consumer 契约 1），五道门禁判据与 Makefile / check.sh 零改动；revision `b5eac4ee` 距 HEAD 24 批 |
| ai-orz-think-path.html | 0 | — | 不刷 | 两阶段唤醒 / 七相位 / 预算零改动；revision `38d8ed4a` 距 HEAD 5 批 |
| ai-orz-tool-context.html | 0 | — | 不刷 | 工具调用上下文身份注入链零改动；revision `de83de50` 距 HEAD 8 批 |
| ai-orz-tools.html | 0 | — | 不刷 | 工具壳 / 凭据 / 授权零改动；revision `de83de50` 距 HEAD 8 批 |
| ai-orz-voice-call.html | 0 | — | 不刷 | 语音五官零改动；revision `395b32cb` 距 HEAD 2 批 |
| ai-orz-a2a.html | 0 | — | 不刷 | A2A 协议面零改动；revision `b5eac4ee` 距 HEAD 24 批 |
| ai-orz-reflex.html | 0 | — | 不刷 | 专注模式零改动；revision `395b32cb` 距 HEAD 2 批 |
| ai-orz-task-project.html | 0 | — | 不刷 | 任务六态 / DAG / 验收 / 项目聚合零改动；revision `1c06dc76` 距 HEAD 9 批 |

**改动明细（语义增量：2 张均只改卡片文案 / subtitle / revision，组件、连线、视图零变更）**
- **aop**（6 卡不变 / 组件与连线同前 14/14）：第 5 张卡（0-based 4）第 1 条「20 处注册，Sync 与 Async 各 10 个……」→「23 处注册（10 Sync + 11 Async + 2 走 trait 默认 Sync）……」；同卡追加第 4 条「新增 lark_bot_added（Async，订阅 lark.bot.added）：该 topic 无 Producer ⇒ 不声明 notify_producer（声明了 start_all 的 ensure_producers_for_notifying_consumers 会启动失败）」；`meta.repository.revision` → `02f038a0`。
- **messaging**（16 → **17 卡**，+1）：新增第 17 张卡「机器人进群 → 群会话记录自动建档（2026-12-24 新增）」4 条（WS 分流 + 新 topic + 新 consumer（Async·无 notify_producer）· `bind_bot_added_conversation` 四段判定 · 不走 `adapt_inbound`/入站过滤、群名 best-effort、不做存量回填与退群 · 同 app 多渠道归属 = `find_channel_by_app_id` 既有口径）；`meta.subtitle` 追加一段；`meta.repository.revision` → `02f038a0`。

**几何指标与基线逐项对照（新产物 vs 旧产物）**
| 指标 | aop 旧→新 | messaging 旧→新 |
|---|---|---|
| properCrossings | 0→0 | 0→0 |
| maxBends | 2→2 | 2→2 |
| routesOverSuggestedBends | 0→0 | 0→0 |
| maxStretch | 1→1 | 1→1 |
| minSegmentPx | 24→24 | 55→55 |
| minInteriorSegmentPx | 153→153 | 157→157 |
| ambiguousCorridors | 0→0 | 0→0 |
| desktopReadabilityIssues | 0→0 | 0→0 |
| minProjectedNodeTextPx | 7.5→7.5 | 6.2521008403361344→同 |

逐项相等 ⇒ 本轮零几何代价（只改卡片文案、没动组件坐标）。体积：aop 857,635 → **857,874 B**（sha256 前 16 旧 `1b122cdef98c00e8` → 新 `a19908950a0b4815`）；messaging 889,026 → **890,550 B**（旧 `59dd66ae4c62d010` → 新 `dd5f9954b2716bf0`）。

**母本对齐（实测）**
- **aop**：母本取 `diagrams-sync-r44/aop/candidate.json`，按 SOP 4.0 逐 `data-node-id` 比对 14 个节点矩形 `(x,y,w,h)` 与 `HEAD:docs/diagrams/ai-orz-aop.html` → **differing=0**；原样重编译与 `HEAD` 产物 **逐字节一致**（sha256 `1b122cdef98c00e8`，857,635 B）⇒ 母本没落后 → 改字段重编译。新母本存 `diagrams-sync-r67/aop/{candidate.json, candidate.orig.json, fin1.html, fin1/}`。
- **messaging**：r66 母本（`diagrams-sync-r66/messaging/candidate.json`）重编译产物与 `HEAD:docs/diagrams/ai-orz-messaging.html` **逐字节一致**（sha256 `59dd66ae4c62d010`）⇒ 母本没落后，可直接改字段。新母本存 `diagrams-sync-r67/messaging/{candidate.json, candidate.orig.json, fin1.html, fin1/}`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）——两张各一次
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r67/<图>/fin1 --repo-root` → ok=true / status pass（validate · deliver · check · browser-check 四道全 pass，diagnostics=0）——两张各一次
- 装产物后 `archify check docs/diagrams/ai-orz-<图>.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**

**入口三处已同步**：`docs/diagrams/README.md`（两张图清单行 + 本节）、`docs/ARCHITECTURE.md`（两张图导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc + aop 登记数）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入）。本轮刷的两张 `revision` 指到 `02f038a0`（PR #38 的代码笔，已 push）。未刷的 18 张 `dist_to_head`（`git rev-list --count <rev>..HEAD`）：a2a/org-federation/testing 24、ontology/search 17、aop 已刷、infra/stats 13、memory 12、schedule/task-project 9、tool-context/tools 8、data-model 6、think-path 5、architecture 11（旧 rev 5613feec）、frontend/messaging/reflex/voice-call 2（已刷 2 张）。

### 2026-12-25 增量同步（收口轮：跨渠道「群↔项目」读时派生兜底 + 话题继承修复，1 张重渲染 messaging，revision → `405f85d2`）

**判图基数**：`git diff --name-only origin/main...HEAD` = **10 条路径**（3 笔：`05cb3674` 话题继承 + `8fb0b07c` 跨渠道读时派生 + `405f85d2` merge；`origin/main` = `b592754b`）；本轮文档笔后 PR 全量 = **19 条**（+9 篇 docs / 图产物，文档路径不命中任何图节点）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-messaging.html | 2 | api←`src/handlers/finance/message/mod.rs`；delivery←`src/service/domain/message/delivery.rs` | **真需刷** | 命中 api（话题继承：`auto_reply_to_id` 门闩改认 run 执行者 `ctx.agent_id` → 用户消息唤醒态自动挂 trigger 锚点）与 delivery（主语组件本人：出站群目标改五层——加跨渠道唯一值派生 L3，项目绑群 first-match 改 for 循环 continue）。第 14 张卡「出站群目标优先级」口径被扩写 ⇒ 改卡 + 补跨渠道 L3 / for 循环两条 + 新增第 18 张卡（话题继承）+ subtitle / deliver 视图 note 重写 + revision 前进 |
| ai-orz-a2a.html | 0 | — | 不刷 | A2A 协议面零改动；revision `b5eac4ee` 距 HEAD 27 批 |
| ai-orz-aop.html | 0 | — | 不刷 | AOP 帧 / 消费者零改动；revision `02f038a0` 距 HEAD 4 批 |
| ai-orz-architecture.html | 0 | — | 不刷 | 容器级总图：本批未新增 / 删除容器或主链路（「项目群投影」一句仍成立，口径细化在 messaging 图）；revision `5613feec` 距 HEAD 14 批 |
| ai-orz-data-model.html | 0 | — | 不刷 | 无 DDL / 无迁移（`query_by_chat_id` 只改查询，无 schema 变更）；revision `a4a3e46a` 距 HEAD 9 批 |
| ai-orz-frontend.html | 0 | — | 不刷 | 前端零改动；revision `395b32cb` 距 HEAD 5 批 |
| ai-orz-infra.html | 0 | — | 不刷 | 配置 / 迁移 / 打包零改动；revision `40d57819` 距 HEAD 16 批 |
| ai-orz-memory.html | 0 | — | 不刷 | 四层记忆 / JSONL 零改动；revision `241dc1a4` 距 HEAD 15 批 |
| ai-orz-ontology.html | 0 | — | 不刷 | TBox / 词表零改动（图谱 ABox 沉淀不进图）；revision `46e93b03` 在 origin/main 祖先链上，距 HEAD 20 批 |
| ai-orz-org-federation.html | 0 | — | 不刷 | 组织 / 角色 / 联邦零改动；revision `b5eac4ee` 距 HEAD 27 批 |
| ai-orz-reflex.html | 0 | — | 不刷 | 专注模式零改动；revision `395b32cb` 距 HEAD 5 批 |
| ai-orz-schedule.html | 0 | — | 不刷 | cron / 触发零改动；revision `1c06dc76` 距 HEAD 12 批 |
| ai-orz-search.html | 0 | — | 不刷 | 三路召回零改动；revision `46e93b03` 在 origin/main 祖先链上，距 HEAD 20 批 |
| ai-orz-stats.html | 0 | — | 不刷 | 指标采集零改动；revision `40d57819` 距 HEAD 16 批 |
| ai-orz-task-project.html | 0 | — | 不刷 | 任务六态 / DAG / 验收 / 项目聚合零改动；revision `1c06dc76` 距 HEAD 12 批 |
| ai-orz-testing.html | 0 | — | 不刷 | 新增 13 条测试（lark_test 5 / delivery_test 4 / sqlite_test 1 / message_channel tests 3），五道门禁判据与 Makefile / check.sh 零改动；revision `b5eac4ee` 距 HEAD 27 批 |
| ai-orz-think-path.html | 0 | — | 不刷 | 两阶段唤醒 / 七相位 / 三层预算零改动；revision `38d8ed4a` 距 HEAD 8 批 |
| ai-orz-tool-context.html | 0 | — | 不刷 | 工具调用上下文身份注入链零改动；revision `de83de50` 距 HEAD 11 批 |
| ai-orz-tools.html | 0 | — | 不刷 | 工具壳 / 凭据 / 授权零改动；revision `de83de50` 距 HEAD 11 批 |
| ai-orz-voice-call.html | 0 | — | 不刷 | 语音五官零改动；revision `395b32cb` 距 HEAD 5 批 |

**改动明细（语义增量：第 14 卡扩写 + 新增 1 卡 + subtitle / 视图 note，组件、连线、视图数零变更）**
- **messaging**（17 → **18 卡**，+1；第 14 张卡 items 8 → 10）：
  - `meta.subtitle`：入站句「会话绑定优先、渠道 scope_project 兜底」后补「→ 跨渠道唯一值兜底（恰好 1 个才采信、≥2 个放弃、只读不回写）」；出站句补「→ 跨渠道唯一值派生 → 项目绑群（逐候选 for 循环，不匹配 continue）」；追加话题继承一段（`auto_reply_to_id` 门闩改认 `ctx.agent_id` + 双路不串线 → 用户消息唤醒态自动挂 trigger 锚点）
  - **第 14 张卡**（项目 ↔ 群会话绑定）：「入站」条补跨渠道 L3 一句；「出站优先级」条重写为五层（引用回复 → 来源群 → 跨渠道唯一值派生 → 项目绑群（for 循环逐候选，门闩 Active + agent 归属，不匹配 / 停用 / Err 一律 continue）→ 私聊兜底）；新增 2 条「跨渠道唯一值派生（入站 L3 与出站 L3 共用 `pick_cross_channel_project`；DAO `query_by_chat_id` 五参 + JOIN `message_channels` 恒滤 `c.status = 1`；派生值仍走项目绑群 + 门闩）」「项目绑群 first-match → for 循环 continue（agent 不匹配的候选绝不 return Some）」
  - **新增第 18 张卡**「话题继承：auto_reply_to_id 门闩改认 run 执行者 ctx.agent_id（2026-12-25 新增）」5 条（根因 / 门闩改法 + 槽 key=agent_id + 双路不串线 / 「有话题进话题，没有话题走引用回复」/ 零改动边界 / 落点）
  - `deliver` 视图 note 改为「builder 构造消息、delivery 负责推送；附件引用随正文走，不再建旁路消息；出站群目标五层（引用回复 → 来源群 → 跨渠道唯一值 → 项目绑群 → 私聊兜底）；Agent↔Agent Final 在 send_to_agent 内投影到群」（126 字符，≤140 上限）
  - `meta.repository.revision` → `405f85d275fb5e909911174325f413535cf007e4`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价（只改卡片文案 / 加 1 张卡，未动既有组件坐标）。体积：890,550 → **894,826** B（sha256 前 16 位 `11cfb099fa9226b1`；旧 `dd5f9954b2716bf0`）。

**母本对齐（实测）**
- **messaging**：r67 母本（`diagrams-sync-r67/messaging/candidate.json`）原样重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` 逐字节一致（sha256 前 16 `dd5f9954…`，890,550 B）⇒ 母本没落后，直接改字段。新母本存 `diagrams-sync-r68/messaging/{candidate.json, candidate.orig.json, fin1.html, fin1/}`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r68/messaging/fin1 --repo-root` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass / diagnostics = 0
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `./scripts/check.sh docs-lint` → 731 files, 0 violations；`python3 tools/wiki_index.py --check` → OK

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc + 第 13 篇 li 的 desc）。

**文章 / 知识文档同步**：第 13 篇《项目有群：绑的是群，不是 bot》入站节补「跨渠道唯一值 L3」、出站表加 1 行 + 新增「跨渠道项目派生 / 项目绑群逐候选找 / 话题继承」三条 bullet、已知局限改「逐候选找（不匹配 continue）」、一句话补「跨渠道唯一值派生」；`docs/modules/04-对话与消息/C-知识/消息渠道管理.md` 入站 bullet 补 L3、出站群目标优先级重写为五层、投影 bullet 补「跨渠道唯一值派生」、新增「`query_by_chat_id` 五维签名 + `pick_cross_channel_project` 共享去重 helper」一条；`docs/modules/04-对话与消息/A-设计/lark_channel_integration_design.md` 第 10 条补跨渠道派生与 for 循环；`docs/articles/README.md` 第 13 篇篇目行；`docs/modules/05-任务与项目/C-知识/AgentRuntimeInfo 三态状态机…` 回复锚点归属节补「门闩改认 run 执行者 ctx.agent_id（2026-12-25）」+ 表行。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 18 张 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有 ontology / search 在链上 `46e93b03`）。本轮刷的 messaging `revision` 指到 `405f85d2`（本 PR 的 merge 提交，已 push）。未刷的 18 张 `dist_to_head`（`git rev-list --count <rev>..HEAD`，文档笔提交前实测）：a2a/org-federation/testing 27、infra/stats 16、memory 15、architecture 14、schedule/task-project 12、tool-context/tools 11、data-model 9、think-path 8、frontend/reflex/voice-call 5、aop 4、ontology/search 20。

### 2026-12-26 增量同步（收口轮：消息上下文三期——链根 trigger 继承 + 知会/框架直发 reply_to 锚 + 发消息工具上下文兜底，1 张重渲染 messaging，revision → `8fc546a6`）

**判图基数**：`git diff --name-only e279e056..HEAD`（S1 `994d9ba7` + S2 `8eb9ab8a` + S3 `8fc546a6` 三笔 cherry-pick）= **14 条路径**。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-messaging.html | 1 | delivery←`src/service/domain/message/delivery.rs` | **真需刷** | 命中 delivery（主语组件本人：`resolve_chain_and_group_context` 无 `reply_to_id` 时从 `ctx.trigger_message_id()` 继承 root/thread/chat；`send_tool_call_request` 改走同一 helper；`send_task_assignment` 补 trigger 兜底）⇒ 新增第 19 张卡 + subtitle 补三期 + deliver 视图 note 补「无 reply_to 时链根从 trigger 继承」+ revision 前进。`consumer/message.rs` 的知会 / 框架直发 reply_to 锚（notify_message_source / notify_agent_failure）与三发消息工具 description + 《协作沟通》技能 + 提示词 §2 的上下文兜底同卡承载（这些路径不在任何图的 evidence nodes 内）。 |
| ai-orz-a2a.html | 2 | callback←`src/handlers/a2a/callback.rs`；consumer←`src/consumer/a2a_poll.rs` | 不刷 | 两处改动只是把回投消息的 `reply_to_id` 从 None 改成 `a2a_reply_anchor(task.trigger_message_id)`（一行上下文锚）；该图 4 张卡是协议面（四方法 / 推送优先轮询兜底 / 验签 / 别把外部 Agent 当工具），不描述回投消息的消息链上下文 ⇒ 无卡片口径变化。revision `b5eac4ee` 距 HEAD 28 批 |
| ai-orz-think-path.html | 1（弱） | awakening←`src/service/dal/agent/builder/default.rs` | 不刷 | 命中只是 builder 提示词 §2 追加一段「上下文兜底补齐」文案（项目规则注入面），该图「唤醒注入面」卡讲的是前序消息 + 语义召回取数，不描述 §2 条目 ⇒ 无卡片口径变化。revision `38d8ed4a` 距 HEAD 9 批 |
| ai-orz-aop.html | 0 | — | 不刷 | AOP 帧 / 消费者零改动；revision `02f038a0` 距 HEAD 5 批 |
| ai-orz-architecture.html | 0 | — | 不刷 | 容器级总图：本批未新增 / 删除容器或主链路；revision `5613feec` 距 HEAD 15 批 |
| ai-orz-data-model.html | 0 | — | 不刷 | 无 DDL / 无迁移（schema 未改）；revision `a4a3e46a` 距 HEAD 10 批 |
| ai-orz-frontend.html | 0 | — | 不刷 | 前端零改动；revision `395b32cb` 距 HEAD 6 批 |
| ai-orz-infra.html | 0 | — | 不刷 | 配置 / 迁移 / 打包零改动；revision `40d57819` 距 HEAD 17 批 |
| ai-orz-memory.html | 0 | — | 不刷 | 四层记忆 / JSONL 零改动；revision `241dc1a4` 距 HEAD 16 批 |
| ai-orz-ontology.html | 0 | — | 不刷 | TBox / 词表零改动（图谱 ABox 沉淀不进图）；revision `46e93b03` 距 HEAD 21 批 |
| ai-orz-org-federation.html | 0 | — | 不刷 | 组织 / 角色 / 联邦零改动；revision `b5eac4ee` 距 HEAD 28 批 |
| ai-orz-reflex.html | 0 | — | 不刷 | 专注模式零改动；revision `395b32cb` 距 HEAD 6 批 |
| ai-orz-schedule.html | 0 | — | 不刷 | cron / 触发零改动（scheduler 三条入口按头消息，只封在 S3 清单里，未改 scheduler.rs）；revision `1c06dc76` 距 HEAD 13 批 |
| ai-orz-search.html | 0 | — | 不刷 | 三路召回零改动；revision `46e93b03` 距 HEAD 21 批 |
| ai-orz-stats.html | 0 | — | 不刷 | 指标采集零改动；revision `40d57819` 距 HEAD 17 批 |
| ai-orz-task-project.html | 0 | — | 不刷 | 任务六态 / DAG / 验收 / 项目聚合零改动；revision `1c06dc76` 距 HEAD 13 批 |
| ai-orz-testing.html | 0 | — | 不刷 | 新增 11 条测试（message_notify_source_tests 3 + a2a_reply_anchor 2 + message_tool_call_ctx_tests 2 + delivery_test 若干），五道门禁判据与 Makefile / check.sh 零改动；revision `b5eac4ee` 距 HEAD 28 批 |
| ai-orz-tool-context.html | 0 | — | 不刷 | 工具调用上下文身份注入链零改动；revision `de83de50` 距 HEAD 12 批 |
| ai-orz-tools.html | 0 | — | 不刷 | 工具壳 / 凭据 / 授权零改动（三发消息工具的 description 文案变更属提示词层，不进工具壳图）；revision `de83de50` 距 HEAD 12 批 |
| ai-orz-voice-call.html | 0 | — | 不刷 | 语音五官零改动；revision `395b32cb` 距 HEAD 6 批 |

**改动明细（语义增量：新增 1 卡 + subtitle / 视图 note，组件、连线、视图数零变更）**
- **messaging**（18 → **19 卡**，+1）：
  - `meta.subtitle` 末尾追加：`· 消息上下文三期（2026-12-26）：链根 trigger 继承（resolve_chain_and_group_context 在 reply_to 为空时从 ctx.trigger_message_id 继承 root_id / thread_id / chat_id，不设 reply_to；send_to_agent / send_to_user_with_type / send_tool_call_request 三路共用，send_task_assignment 同补，handle_tool_call_request 显式锚 trigger）+ 知会 / 框架直发补 reply_to 锚（notify_message_source 两分支 + notify_agent_failure → message.po.id；A2A 回投 → task.trigger_message_id，空串→None 按头消息）+ 发消息工具 description / 《协作沟通》技能 / 提示词 §2 补「project_id / task_id 有明确上下文就补齐」`
  - **新增第 19 张卡**「消息上下文三期：链根 trigger 继承 + 知会/框架直发 reply_to 锚（2026-12-26 新增）」6 条（链根 trigger 继承 / 知会·框架直发补 reply_to 锚 / 按头消息清单 / 副作用 / 发消息工具上下文兜底 / 落点）
  - `deliver` 视图 note：`builder 造消息、delivery 推送；附件引用随正文；出站群目标五层（引用回复→来源群→跨渠道→项目绑群→私聊）；无 reply_to 时链根从 trigger 继承；知会/直发补 reply_to 锚；Agent↔Agent 在 send_to_agent 投影`（137 字符，≤140 上限）
  - `meta.repository.revision` → `8fc546a64b1c2e005893e0751bdae2103d739561`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价（只加 1 张卡 + 改 subtitle / note，未动既有组件坐标）。体积：894,826 → **898,776** B（sha256 前 16 位 `76f86c2e3304240b`；旧 `11cfb099fa9226b1`）。

**母本对齐（实测）**
- **messaging**：r68 母本（`diagrams-sync-r68/messaging/candidate.json`）原样重编译与 `HEAD:docs/diagrams/ai-orz-messaging.html` 逐字节一致（sha256 前 16 `11cfb099…`，894,826 B）⇒ 母本没落后，直接改字段。新母本存 `diagrams-sync-r69/messaging/{candidate.json, candidate.orig.json, fin1.html, fin1/}`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir fin1 --repo-root` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → ok=true（几何如上表）
- `./scripts/check.sh docs-lint`；`python3 tools/wiki_index.py --check` → OK
- `docs/diagrams/*.json` 收据实测 **0**

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc）。

**文章 / 知识文档同步**：第 13 篇《项目有群：绑的是群，不是 bot》话题继承 bullet 之后新增「链根 trigger 继承 / 知会·框架直发入口补 `reply_to_id` 锚 / 发消息工具的上下文兜底」三条；`docs/modules/04-对话与消息/C-知识/消息渠道管理.md` 同三条（去重条之前）；`docs/articles/README.md` 第 13 篇篇目行补三期关键词；`docs/modules/INDEX.{md,json}`：`python3 tools/wiki_index.py --write` 重生成。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：本轮刷的 messaging `revision` 指到 `8fc546a6`（closure 分支 S3 笔）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD`，文档笔提交前实测）：a2a/org-federation/testing 28、ontology/search 21、infra/stats 17、memory 16、architecture 15、schedule/task-project 13、tool-context/tools 12、data-model 10、think-path 9、frontend/reflex/voice-call 6、aop 5。

### 2026-12-26 增量同步（收口轮：私聊绑用户 + 出站 p2p 定向，1 张重渲染 messaging，revision → `9e512f59`）

**判图基数**：`git diff --name-only e279e056..HEAD`（`origin/main` = `e279e056`）= **28 条路径**（8 笔：a60f2eff S1 数据面 → 8e2ef485 S2 入站 → c2ae7bc1 S3 入口 → a078e871 S5 出站定向 → b69f672e S4 前端 → 592a97fd 收口适配 mock → ce510f9e 文档笔 → 9e512f59 注释对齐）；本轮图纸笔后 PR 全量 = **30 条**（+ `docs/diagrams/README.md` + `docs/diagrams/ai-orz-messaging.html`，文档路径不命中文中他图节点）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-messaging.html | 1 | delivery←`src/service/domain/message/delivery.rs` | **真需刷** | 命中主语组件本人：delivery 加「出站 p2p 定向」一整层（`resolve_outbound_p2p_target` + 门闩 + group_target/reply_target 都空才尝试），且第 14 张卡「入站身份两级归属」口径被改为三级（新增会话绑定行 `user_id` 首级）——「私聊绑用户」是新机制（会话表 `user_id` 列 + p2p-only 绑 + 出站定身）⇒ 改卡 + 追加 1 条 + subtitle / deliver 视图 note 重写 + revision 前进 |
| ai-orz-data-model.html | 0 | — | 不刷 | 本批有迁移但只给 `message_channel_conversations` 加一列（`user_id TEXT` 可空 + `idx_mcc_user`），该图 9 张表（图内固定九表）本就不含会话子表；与 12-20 加 `project_id` / `chat_type` / `display_name` 时不刷同判；revision `a4a3e46a` 距 HEAD 15 批 |
| ai-orz-frontend.html | 0 | — | 不刷 | 本批前端只改 `pages/finance/message_channel_detail.rs`（会话表加「绑定用户」列 + p2p 用户下拉），不在该图 17 个 nodes 的路径集内；revision `395b32cb` 距 HEAD 11 批 |
| ai-orz-a2a.html | 0 | — | 不刷 | A2A 协议面零改动；revision `b5eac4ee` 距 HEAD 33 批 |
| ai-orz-aop.html | 0 | — | 不刷 | AOP 帧 / 消费者零改动；revision `02f038a0` 距 HEAD 10 批 |
| ai-orz-architecture.html | 0 | — | 不刷 | 容器级总图：未新增 / 删除容器或主链路（「项目群投影」一句仍成立，p2p 定向口径细化在 messaging 图）；revision `5613feec` 距 HEAD 20 批 |
| ai-orz-infra.html | 0 | — | 不刷 | 配置 / 打包零改动（迁移不是该图节点）；revision `40d57819` 距 HEAD 22 批 |
| ai-orz-memory.html | 0 | — | 不刷 | 四层记忆 / JSONL 零改动；revision `241dc1a4` 距 HEAD 21 批 |
| ai-orz-ontology.html | 0 | — | 不刷 | TBox / 词表零改动（图谱 ABox 沉淀不进图）；revision `46e93b03` 距 HEAD 26 批 |
| ai-orz-org-federation.html | 0 | — | 不刷 | 组织 / 角色 / 联邦零改动；revision `b5eac4ee` 距 HEAD 33 批 |
| ai-orz-reflex.html | 0 | — | 不刷 | 专注模式零改动；revision `395b32cb` 距 HEAD 11 批 |
| ai-orz-schedule.html | 0 | — | 不刷 | cron / 触发零改动；revision `1c06dc76` 距 HEAD 18 批 |
| ai-orz-search.html | 0 | — | 不刷 | 三路召回零改动；revision `46e93b03` 距 HEAD 26 批 |
| ai-orz-stats.html | 0 | — | 不刷 | 指标采集零改动；revision `40d57819` 距 HEAD 22 批 |
| ai-orz-task-project.html | 0 | — | 不刷 | 任务六态 / DAG / 验收 / 项目聚合零改动；revision `1c06dc76` 距 HEAD 18 批 |
| ai-orz-testing.html | 0 | — | 不刷 | 新增测试（S1 3 / S2 5 / S3 7 / S5 8 / S4 4 等），五道门禁判据与 Makefile / check.sh 零改动；revision `b5eac4ee` 距 HEAD 33 批 |
| ai-orz-think-path.html | 0 | — | 不刷 | 两阶段唤醒 / 七相位 / 三层预算零改动；revision `38d8ed4a` 距 HEAD 14 批 |
| ai-orz-tool-context.html | 0 | — | 不刷 | 工具调用上下文身份注入链零改动；revision `de83de50` 距 HEAD 17 批 |
| ai-orz-tools.html | 0 | — | 不刷 | 工具壳 / 凭据 / 授权零改动（S3 只改 `update_message_channel_conversation` 的 description 一句，非工具壳结构）；revision `de83de50` 距 HEAD 17 批 |
| ai-orz-voice-call.html | 0 | — | 不刷 | 语音五官零改动；revision `395b32cb` 距 HEAD 11 批 |

**改动明细（语义增量：第 14 卡 items 10 → 11 + subtitle / 视图 note，组件、连线、卡片数、视图数零变更）**
- **messaging**（18 卡 / 19 组件 / 21 连线 / 3 视图不变）：
  - `meta.subtitle`：入站段「入站身份两级归属（…专属渠道 / 通用渠道）」→「入站身份三级归属（① 会话绑定行 user_id（私聊绑用户，p2p 会话 ↔ 用户，会话优先覆盖）→ ② sender (app_id, open_id) 命中专属渠道 → ③ 未命中按同 app 通用渠道兜底；…）」+ 追加「私聊绑用户（message_channel_conversations.user_id + idx_mcc_user，可空零回填；p2p-only、与 project_id 互斥）+ 出站 p2p 定向（无群目标无引用回复时按 user_id 查 p2p 会话绑定直发，门闩 channel.agent_id == sender）」
  - **第 14 张卡**（项目 ↔ 群会话绑定）：第 2 条「入站身份两级归属」重写为「入站身份三级归属（2026-12-26）…」；**新增 1 条**「私聊绑用户（2026-12-26，对称于群绑项目）：user_id 列 + idx_mcc_user / upsert DO UPDATE 不含 user_id / 入口 三态 + p2p-only + 互斥 + 同 org / 前端「绑定用户」列 + p2p 用户下拉 / 出站定向 resolve_outbound_p2p_target 与门闩 / sender 非 Agent 不进定向层」
  - `deliver` 视图 note 改为「builder 构造消息、delivery 负责推送；附件引用随正文走，不再建旁路消息；出站群目标五层 + 无群目标时 p2p 定向（user_id 会话绑定直发）；Agent↔Agent Final 在 send_to_agent 内投影到群」（122 字符，≤140 上限）
  - `meta.repository.revision` → `9e512f59ebabd065d23bbbbc920f01cb8a598808`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 语义变更零几何代价。体积：894,826 → **896,613** B（sha256 前 16 位 `58cc4836de8a78ed`；旧 `11cfb099fa9226b1`）。

**母本对齐（实测）**
- r68 母本（`diagrams-sync-r68/messaging/candidate.json`）与 `HEAD:docs/diagrams/ai-orz-messaging.html` 逐字节一致（sha256 前 16 `11cfb099…`，894,826 B）⇒ 直接复制到 r70 改字段（r69 是 PR#40 的另一条线，未并入本分支）。新母本存 `diagrams-sync-r70/messaging/{candidate.json, candidate.orig.json, fin1.html, fin1/}`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r70/messaging/fin1 --repo-root` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass / diagnostics = 0
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `./scripts/check.sh docs-lint` → 731 files, 0 violations；`python3 tools/wiki_index.py --check` → OK

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（messaging 导航行 + 图清单表行 → 三级归属）、`docs/index.html`（messaging 卡片 desc + 第 13 篇 li 的 desc）。

**文章 / 知识文档同步**：第 13 篇《项目有群：绑的是群，不是 bot》入站身份节改三级 + 新增「私聊绑用户：群对项目，私聊对人」整节 + 出站表加 p2p 定向行；`docs/modules/04-对话与消息/C-知识/消息渠道管理.md` 入站身份改三级归属 + 新增「私聊绑用户」bullet + 前端 bullet 改写四列；`docs/ARCHITECTURE.md` / `docs/articles/README.md` / `docs/index.html` 两级→三级；`docs/modules/INDEX.{md,json}` 重生成。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 19 张未刷的 evidence `revision` 都不在本分支（距 HEAD 15~33 批，属既有，非本批引入），只有 ontology / search 在 origin/main 祖先链上（`46e93b03`）。本轮刷的 messaging `revision` 指到 `9e512f59`（本分支 HEAD 的注释对齐笔，push 后在远端）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a/org-federation/testing 33、ontology/search 26、infra/stats 22、memory 21、architecture 20、schedule/task-project 18、tool-context/tools 17、data-model 15、think-path 14、frontend/reflex/voice-call 11、aop 10。

### 2026-12-26 解冲突轮（merge origin/main 并集：messaging 重渲染为并集 19 卡，revision → `e02e2dab`）

**判图基数**：`git diff --name-only origin/main...HEAD` = **30 条路径**（与并集前同口径，30 条 = PR #42 全量）；本轮 git 笔 = merge commit `e02e2dab`（把 `origin/main` = `acd55066`「消息上下文三期 (#40)」并入 `dev/backend-p2puser-closure`，8 个冲突文件按**并集**解：`docs/ARCHITECTURE.md`×2 块、`docs/articles/README.md`、`docs/diagrams/README.md`×3 块、`docs/diagrams/ai-orz-messaging.html`×2 块、`docs/index.html`、`docs/modules/04-对话与消息/C-知识/消息渠道管理.md`、`docs/modules/INDEX.{json,md}`（wiki-index 重生成，不手工消解））。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-messaging.html | 1 | delivery←`src/service/domain/message/delivery.rs` | **真需刷** | 两线并集：把 PR #40 的「消息上下文三期」卡（第 19 张）+ 三期 subtitle 段并入本分支已交付的「三级归属 + 私聊绑用户 + 出站 p2p 定向」版（18 卡）⇒ 并集 19 卡；`deliver` 视图 note 合并两线（139 字符 ≤140）；revision 归一到 merge commit `e02e2dab`。 |
| 其余 19 张 | 0 | — | 不刷 | 本批 merge 的语义增量只在消息域（#40 = 链根 trigger 继承 / 知会·框架直发 reply_to 锚 / 发消息工具上下文兜底；#42 = 私聊绑用户 + 三级归属 + 出站 p2p 定向），不触及其承载域：a2a（协议面零改）/ aop（帧 & 消费者注册零改）/ architecture（容器与主链路零改）/ data-model（#42 是加列迁移，非表形级重写，且 12-20 起该图九表本就不含会话子表）/ frontend（#42 前端只改渠道详情页会话表，不在该图 nodes 集内）/ infra（打包配置零改）/ memory / ontology / org-federation / reflex / schedule / search / stats / task-project / testing（五道门禁判据零改）/ think-path / tool-context / tools / voice-call（零改）。revision 距 HEAD 14~37 批（见腐坏登记） |

**改动明细（语义增量 = 两线并集；组件 / 连线 / 视图数零变更）**
- **messaging**（18 → **19 卡**，+1；组件 19 / 连线 21 / 视图 3 不变）：
  - 基线 = r70（18 卡：三级归属 + 第 14 卡 items 10→11 私聊绑用户 + deliver note 122 字）
  - `meta.subtitle` = r70 subtitle + r69 的「· 消息上下文三期（2026-12-26）：…」段（两线段都保留）
  - **新增第 19 张卡**（取自 r69）：「消息上下文三期：链根 trigger 继承 + 知会/框架直发 reply_to 锚（2026-12-26 新增）」6 条
  - `deliver` 视图 note 合并两线（139 字符，≤140）：「builder 构造消息、delivery 推送；出站群目标五层 + 无群目标时 p2p 定向（user_id 会话绑定直发）；无 reply_to 时链根从 trigger 继承；知会/直发补 reply_to 锚；Agent↔Agent 在 send_to_agent 投影」
  - `meta.repository.revision` → `e02e2dab18d50f71a7ba2e73ef2d618eb3a14ae0`（本轮 merge commit，已存在）

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |

逐项相等 ⇒ 并集零几何代价（组件坐标 / 连线逐项沿用 r70 基）。体积：894,826 → **900,563** B（sha256 前 16 位 `d78148d7dacd10a3`；旧 `11cfb099fa9226b1`）。

**母本对齐（实测）**
- r71 母本 = r70 为基 + r69 第 19 卡 + r69 三期 subtitle 段 + note 合并（两线差集逐字段核对：components / connections 逐项相等）。新母本存 `diagrams-sync-r71/messaging/{candidate.json, candidate.orig.json, fin1.html, fin1/, fin2.html, fin2/}`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r71/messaging/fin1 --repo-root --json` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass / diagnostics = 0（fin1 与 fin2 同 sha）
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `./scripts/check.sh docs-lint` → 731 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇 / 15 模块）

**入口三处已同步**（随 merge 解冲突一并落）：`docs/diagrams/README.md`（messaging 清单行并集 + 本节）、`docs/ARCHITECTURE.md`（导航行 + 图清单表行）、`docs/index.html`（messaging 卡片 desc）。另：`docs/modules/04-对话与消息/C-知识/消息渠道管理.md` 两条线 5 条 bullet 并集（HEAD 私聊绑用户 + 三级归属；main 链根 trigger 继承 / 知会·框架直发 / 发消息工具上下文兜底）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 19 张未刷的 evidence `revision` 不在 `origin/main` 祖先链上（既有，非本批引入；只有 ontology / search 在链上 `46e93b03`）。本轮刷的 messaging `revision` 指到 `e02e2dab`（本轮 merge commit，push 后在远端）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a/org-federation/testing 37、ontology/search 30、infra/stats 26、memory 25、architecture 24、schedule/task-project 22、tool-context/tools 21、data-model 19、think-path 18、frontend/reflex/voice-call 15、aop 14。

### 2026-12-26 增量同步（收口轮：inbox 同上下文判据 v2 + 无上下文按 root 链拉取，1 张重渲染 think-path，revision → `b30469e3`）

**判图基数**：`git diff --name-only main...HEAD` = **9 条路径**（全部为代码 + 测试），加本轮未提交 docs 改动 10 条 ⇒ PR 全量基数 = **19 条**（`main...HEAD` ∪ 未提交，去重 0 重叠）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-think-path.html | 1 | inbox ← `src/service/domain/runtime/inbox.rs` | **真需刷** | 命中主语组件 `inbox`（两层判据）且本批重写了它的第一层判据（`context_matches` 三档取代 `Option` 严格相等；`InboxAnchor` 加 `root_id`；`chain_root`/`same_chain`）；卡片「思考中接收新输入（inbox）」item 1「同源同任务同项目才候选」已不成立 ⇒ 改为 v2 三档；子标行数 547 → 650（`inbox.rs` 实测 650 行）；revision → `b30469e3`。 |
| ai-orz-messaging.html | 1 | dao ← `src/service/dao/message/mod.rs` | 机械适配 | `MessageQuery` 新增 `chain_root` 槽（`AND (root_id = ? OR id = ?)`），是查询字段级扩展；该图 `dao` 节点只画「消息 DAO 落库」，未描述 inbox 判据，且本批未改消息入站 / 投递 / 出站主链路 ⇒ 不刷。 |
| 其余 18 张 | 0 | — | 不刷 | 本批语义增量只在 inbox 上下文判据与 `MessageQuery` 槽，不触及其承载域：a2a（协议面零改）/ aop（帧 & 消费者零改）/ architecture（容器与主链路零改）/ data-model（只加查询槽、无表形变更）/ frontend（前端零改）/ infra / memory / ontology / org-federation / reflex（未动 `reflex_inbox`）/ schedule / search / stats / task-project / testing（门禁判据零改）/ tool-context / tools / voice-call。 |

**改动明细（语义增量；组件 / 连线 / 视图数零变更）**
- **think-path**（16 卡不变 / 组件 17 / 连线 21 / 视图 4 不变）：
  - 卡片「思考中接收新输入（inbox）· 两层判据：相关性 + 意图偏移」item 1：`同源同任务同项目才候选…` → `同源 + 三档上下文（有 task 严格 / 同链同 project / 只看同链）才候选，是否相关交小脑多选判定`
  - 组件 `inbox` sublabel：`547 行 · 三挂点 poll · 两层判据` → `650 行 · 三挂点 poll · 两层判据`
  - `meta.repository.revision` → `b30469e300e391c7d9f845e7e29263324e686385`（后端代码笔，已推 origin/dev/backend-msgctx4-inbox）

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | think-path 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 60 → 60 |
| minInteriorSegmentPx | 153 → 153 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.73 → 6.73 |

逐项相等 ⇒ 文案/行数笔零几何代价。体积：878,366 → **878,422** B（sha256 前 16 位 `9a2b58ffbbca6f87`；旧 `6748ea74eda611ad`）。

**母本对齐（实测）**
- r64 母本 `fin1.html` 与入库产物逐字节 `cmp` 一致（IDENTICAL）⇒ 母本未落后；新母本 = r64 母本 + 3 字段改（卡片 item 1 / sublabel 行数 / revision），存 `diagrams-sync-r72/think-path/`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r72/think-path/fin1 --repo-root --json` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass / diagnostics = 0
- 装产物后 `archify check docs/diagrams/ai-orz-think-path.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `./scripts/check.sh docs-lint` → 731 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇 / 15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（think-path 清单行 + 本节）、`docs/ARCHITECTURE.md`（think-path 图清单表行 → 判据 v2 三档）、`docs/index.html`（think-path 卡片 desc → 判据 v2 三档）。

**文章 / 知识文档同步**：`docs/articles/07-inbox.md` 结构判据段改 v2（`context_matches` 三档 + `chain_root` + 同 project 异链=两个上下文）；`docs/modules/02-Agent运行时/A-设计/inbox_poll_and_intent_revision_design.md`（§2.1 条件表 + 「空值语义」表 → 「上下文判据 v2」表 + 红线 4 + 验收口径两行 + 单测清单 + 扩展模式 1 首句 + scope 加 `inbox.rs`）；`docs/modules/02-Agent运行时/C-知识/运行时领域.md` 合并判据句；`docs/modules/02-Agent运行时/C-知识/Intent 感知两阶段唤醒…` 两行（inbox.rs 行 + 第 17 条红线）；`docs/modules/INDEX.{md,json}` 重生成。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 19 张未刷的 evidence `revision` 距 HEAD 8~31 批（既有，非本批引入）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a/org-federation/testing 31、ontology/search 24、infra/stats 20、memory 19、architecture 18、schedule/task-project 16、tool-context/tools 15、data-model 13、frontend/reflex/voice-call 9、aop 8、messaging 4（本轮 touched=1 判机械适配）。本轮刷的 think-path `revision` 指到 `b30469e3`（已在远端 origin/dev/backend-msgctx4-inbox）。

### 2026-12-26 增量同步（v3 复核笔：inbox 判据 A-3 档收紧为「同链 && 候选无 project_id」，1 张重渲染 think-path，revision → `5e3c94c7`）

**判图基数**：`git diff --name-only origin/main...HEAD` = **19 条路径**（v2 收口后 433a800a → 文档笔 824ec041 → 本轮图纸笔；与 v2 同一集合：代码 + 测试 9 条 + docs 10 条）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 求交得 per-图 touched（下表）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-think-path.html | 1 | inbox ← `src/service/domain/runtime/inbox.rs` | **真需刷** | 命中主语组件 `inbox`（两层判据）且本批重写了它的第一层判据：v3 把 A-3 档由「只看同链、不做 project 过滤」收紧为 `same_chain && candidate.project_id.is_none()`（project 是群隔离维度），卡片 item 1「只看同链」已不成立 ⇒ 改文案；`inbox.rs` 650 → 655 行（v3 两次改码后实测）；revision → `5e3c94c7`。 |
| ai-orz-messaging.html | 1 | dao ← `src/service/dao/message/mod.rs` | 机械适配 | `MessageQuery` 的 `chain_root` 槽（`AND (root_id = ? OR id = ?)`）是查询字段级扩展（v2 起打底）；v3 只改 inbox 判据与 `collect_with_dal` 取值，未动 `dao/message/mod.rs`、未改消息入站 / 投递 / 出站主链路 ⇒ 不刷（同 v2 判）。 |
| 其余 18 张 | 0 | — | 不刷 | 本批语义增量只在 inbox 上下文判据 A-3 档（+ 哨兵回补），不触及其承载域：a2a（协议面零改）/ aop（帧 & 消费者零改）/ architecture（容器与主链路零改）/ data-model（无表形变更）/ frontend（前端零改）/ infra / memory / ontology / org-federation / reflex（未动 `reflex_inbox`）/ schedule / search / stats / task-project / testing（门禁判据零改）/ tool-context / tools / voice-call。 |

**改动明细（语义增量；组件 / 连线 / 视图数零变更）**
- **think-path**（16 卡不变 / 组件 17 / 连线 21 / 视图 4 不变）：
  - 卡片「思考中接收新输入（inbox）· 两层判据：相关性 + 意图偏移」item 1：`同源 + 三档上下文（有 task 严格 / 同链同 project / 只看同链）才候选，是否相关交小脑多选判定` → `同源 + 三档上下文（有 task 严格 / 同链同 project / 同链且候选无 project）才候选，是否相关交小脑多选判定`
  - 组件 `inbox` sublabel：`650 行 · 三挂点 poll · 两层判据` → `655 行 · 三挂点 poll · 两层判据`
  - `meta.repository.revision` → `5e3c94c78e8775074db7e4a708cb16da23689ce2`（v3 代码笔 head，已在分支上）

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | think-path 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| minSegmentPx | 60 → 60 |
| minInteriorSegmentPx | 153 → 153 |
| ambiguousCorridors | 0 → 0 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.73 → 6.73 |

逐项相等 ⇒ 文案 / 行数笔零几何代价。体积：878,422 → **878,436** B（sha256 前 16 位 `e8a2c84a74912776`；旧 `9a2b58ffbbca6f87`）。

**母本对齐（实测）**
- r72 母本 `fin1.html` 与入库产物 `HEAD:docs/diagrams/ai-orz-think-path.html` 逐字节 `cmp` 一致（IDENTICAL，sha256 前 16 `9a2b58ffbbca6f87`）⇒ 母本未落后；新母本 = r72 母本 + 3 字段改（卡片 item 1 / sublabel 行数 / revision），存 `diagrams-sync-r73/think-path/`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks；composition showcase: 0 errors, 0 warnings）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r73/think-path/fin1 --repo-root --json` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass
- 装产物后 `archify check docs/diagrams/ai-orz-think-path.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `./scripts/check.sh docs-lint` → 731 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（688 篇 / 15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（think-path 清单行 + 本节）、`docs/ARCHITECTURE.md`（think-path 图清单表行 → 判据 v3 三档）、`docs/index.html`（think-path 卡片 desc → 判据 v3 三档）。

**文章 / 知识文档同步（本轮文档笔 824ec041）**：`docs/modules/02-Agent运行时/A-设计/inbox_poll_and_intent_revision_design.md`（§2.1 条件表 + 「上下文判据 v2」表 → v3 + chain_root 段 SQL 粗筛改「三档统一发 project 等值，None → DEFAULT_CONVERSATION_PROJECT_ID 哨兵翻 IS NULL」+ 红线 4 + 正式走查 + 单测清单）；`docs/modules/02-Agent运行时/C-知识/运行时领域.md` 合并判据句；`docs/modules/02-Agent运行时/C-知识/Intent 感知两阶段唤醒…` 两行（inbox.rs 行 + 第 17 条红线）；`docs/articles/07-inbox.md`（代码行注释 + 三档段）；`docs/modules/INDEX.{md,json}` 重生成。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测）**：20 张中 19 张未刷的 evidence `revision` 距 HEAD 9~36 批（既有，非本批引入）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a/org-federation/testing 36、ontology/search 29、infra/stats 25、memory 24、architecture 23、schedule/task-project 21、tool-context/tools 20、data-model 18、frontend/reflex/voice-call 14、aop 13、messaging 9（本轮 touched=1 判机械适配）。本轮刷的 think-path `revision` 指到 `5e3c94c7`（v3 代码笔 head，已在分支上）。

### 2026-12-26 增量同步（A2A v1.0.1 升级：1 张重渲染 a2a，revision → `16805c01`）

**判图基数**：`git diff --name-only origin/main...HEAD` = **52 条路径**（读审基数额，即 16805c01 相对 origin/main；代码 25 条 + 文档 27 条 = 07-外部Agent(A2A) 模块 25 篇 + `docs/modules/INDEX.{md,json}` 2 篇；此后图纸笔 + 入口笔再追加 3 条 doc 路径 + 图文件本身，PR 全量 56 条）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 证据路径求交得 per-图 touched（下表，**按路径精确匹配**，非全文子串匹配）。**逐图重判全部 20 张、不继承上轮结论。**

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-a2a.html | 9 | jsonrpc ← `src/handlers/a2a/jsonrpc.rs`；card ← `src/handlers/a2a/agent_card.rs`；mapper ← `src/handlers/a2a/mapper.rs`；send ← `src/handlers/a2a/send_task.rs`；sub ← `src/handlers/a2a/send_subscribe.rs`；cancel ← `src/handlers/a2a/cancel_task.rs`；callback ← `src/handlers/a2a/callback.rs`；consumer ← `src/consumer/a2a_poll.rs`；fedtask ← `src/consumer/federation_inbound_task.rs` | **真需刷** | 9/16 个组件全部被本批重写：方法名改 PascalCase（SendMessage / GetTask / CancelTask / SendStreamingMessage）、Agent Card 换 `supportedInterfaces[]` 与 `/.well-known/agent-card.json`、`A2aTask` → `history` + `contextId`、`A2aPart` 合并成单一结构、枚举全部 SCREAMING_SNAKE_CASE、SendMessage 响应变成 `A2aSendMessageResponse` 包装 ⇒ 旧卡「send / get / cancel / subscribe 四类」已不成立。 |
| ai-orz-architecture.html | 1 | a2a / api / users ← `src/router.rs` | 机械适配 | `router.rs` 只新增一条 `AGENT_CARD_PATH` 路由（`/.well-known/agent-card.json`）+ 两行注释；A2A 公开路由的「四方法 / 三端点」结构未变，旧别名 `/.well-known/agent.json` 保留 ⇒ 抽象层描述仍成立，不刷。 |
| ai-orz-frontend.html | 1 | backend ← `src/router.rs` | 机械适配 | 同上，后端路由多一条 alias，前端零改。 |
| ai-orz-infra.html | 1 | cfg ← `common/src/config.rs` | 机械适配 | 改的只是两个默认值（`a2a_protocol_version` → `"1.0"`、`a2a_card_path` → `"/.well-known/agent-card.json"`），配置项形状不变 ⇒ 不刷。 |
| ai-orz-org-federation.html | 1 | handlers ← `src/router.rs` | 机械适配 | 联邦侧走 `/a2a` 的签名鉴权中间件未动（`a2a_auth_middleware` 原样），新增的只是 Agent Card 路由 ⇒ 不刷。 |
| ai-orz-task-project.html | 1 | api ← `src/router.rs` | 机械适配 | 同上，与任务/项目域语义无关。 |
| ai-orz-testing.html | 1 | e2e ← `src/handlers/a2a/integration_test.rs` | 机械适配 | 测试文件的断言文案（`supportedInterfaces` / `protocolVersion`）与 DTO 构造同步，门禁判据与覆盖面未变 ⇒ 不刷。 |
| ai-orz-voice-call.html | 1 | route ← `src/router.rs` | 机械适配 | 同上（路由表多一条 alias），语音域零改。 |
| 其余 12 张 | 0 | — | 不刷 | 本批只改 A2A 协议面与 07 模块文档，不触及其承载域：aop / data-model（无表形变更）/ memory / messaging / ontology / reflex / schedule / search / stats / think-path（inbox 判据未动）/ tool-context / tools。 |

**改动明细（语义增量；组件 16 / 连线 15 / 视图数不变，卡片 ×4 → ×5）**
- **a2a**：
  - `meta.subtitle` → `A2A v1.0.1：Agent Card 发现（/.well-known/agent-card.json）→ JSON-RPC 任务协议（SendMessage / GetTask / CancelTask / SendStreamingMessage）→ 协议映射与回调 → 出站轮询兜底 → 联邦签名`
  - `meta.repository.revision` → `16805c012768cef86d5ffe5d0bd305179f7676ae`（A2A 升级笔 head）
  - 组件 sublabel / label 改：`jsonrpc` sublabel `tasks/send · get · cancel` → `SendMessage · GetTask · CancelTask`；`card` sublabel `能力声明` → `能力声明 · supportedInterfaces`；`send` label `tasks/send` → `SendMessage`、sublabel `同步 / 订阅` → `异步提交`；`sub` label `sendSubscribe` → `SendStreamingMessage`；`cancel` label `tasks/cancel` → `CancelTask`
  - 连线 label 改：jsonrpc→send `tasks/send` → `SendMessage`；jsonrpc→get `tasks/get` → `GetTask`；jsonrpc→cancel `tasks/cancel` → `CancelTask`
  - 卡片 0 · item 0：`方法面只有 send / get / cancel / subscribe 四类` → `方法面是 PascalCase 的 SendMessage / GetTask / CancelTask / SendStreamingMessage`
  - **新增第 5 张卡**（dot=rose）「v1.0 是一次破坏性换皮：字段、枚举、响应包装全改」5 条 items（Part 单一结构无 kind / 枚举 SCREAMING_SNAKE_CASE + Task.messages → history + contextId / SendMessage result 是 `A2aSendMessageResponse` / `A2A-Version: 1.0` 协商 + `-32001~-32009` 错误码 / Agent Card 改 `supportedInterfaces[]`，旧 `agent.json` 留别名）
  - `meta.views[0].note` → `一个 JSON-RPC 端点承载 SendMessage / GetTask / CancelTask / GetExtendedAgentCard，Agent Card 负责能力声明`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | a2a 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| resolvedCrossovers | 0 → 0 |
| ambiguousCorridors | 0 → 0 |
| arrowheadCollisions | 0 → 0 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| routesOverSuggestedStretch | 0 → 0 |
| minSegmentPx | 24 → 24 |
| minInteriorSegmentPx | 153 → 153 |
| desktopReadabilityIssues | 0 → 0 |
| minProjectedNodeTextPx | 7.5 → 7.5 |
| minLabelRouteClearance | 26.8 → 26.8 |

逐项相等 ⇒ 换皮文案 + 拉长卡片零几何代价。体积：859,275 → **860,384** B（sha256 前 16 位 `596a8ccc49b00b10`；旧 `3d04a81f20a161b3`）。

**母本对齐（实测）**
- 母本源 = `diagrams-sync-r28/a2a/candidate.json`，与入库产物逐节点 HTML 矩形比对 differing=0 ⇒ 母本未落后；新母本（16 组件 / 15 连线 / 5 卡）存 `diagrams-sync-r74/a2a/`（`candidate.orig.json` 原样留底 + `candidate.json`）。产物证据 `nodes{}` 16 个、rev=`16805c01`、`tasks/send` 计数 0、`SendMessage` 16 / `SendStreamingMessage` 7 / `agent-card.json` 2。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → ok=true（9 artifact checks）
- `archify finalize architecture <candidate.json> <fin1.html> --browser-check --out-dir diagrams-sync-r74/a2a/fin1 --repo-root --json` → ok=true / gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/ai-orz-a2a.html --json` → ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- `./scripts/check.sh docs-lint` → 732 files, 0 violations；`python3 tools/wiki_index.py --check` → OK（689 篇 / 15 模块）

**入口三处已同步**：`docs/diagrams/README.md`（a2a 清单行 + 本节）、`docs/ARCHITECTURE.md`（两行：导航行 + 图清单表行 → A2A v1.0.1 四方法）、`docs/index.html`（A2A 卡片 desc → v1.0.1 + `agent-card.json`；另把「688 篇」改「689 篇」以对齐本分支 wiki_index）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测，HEAD `790db756` 口径）**：20 张中 18 张的 evidence `revision` 不在 origin/main 祖先链（既有，非本批引入；仅 ontology / search 在 main）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a 2（本批已刷）、aop 9、architecture 19、data-model 14、frontend 10、infra 21、memory 20、messaging 5、ontology 25、org-federation 32、reflex 10、schedule 17、search 25、stats 21、task-project 17、testing 32、think-path 3、tool-context 16、tools 16、voice-call 10。

**本批未扫的文档腐坏面（如实登记）**：07 模块之外仍有 23 篇 docs 文档残着 v0.3.0 旧词（`tasks/send` / `tasks/get` / `tasks/cancel` / `sendSubscribe` / `.well-known/agent.json` / `0.3.0`），多集中在 13-数据模型 API 参考、01-组织与权限 联邦鉴权、04-对话与消息 实时推送；本批只同步 07 模块 25 篇 + INDEX，未越界改其它模块文档。

### 2026-12-27 增量同步（收口轮：出站引用回复链根兜底，1 张重渲染 messaging，revision → `7fba66ec`）

**判图基数**：`git diff --name-only origin/main...HEAD`（代码面）= **2 条路径**（`src/service/domain/message/delivery.rs`、`src/service/domain/message/delivery_test.rs`）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 证据路径求交（按路径精确匹配，非全文子串）得 per-图 touched。**逐图重判全部 20 张、不继承上轮结论**（基数 = 2，轮内 docs 改动不进基数——文档不是图的证据源）。

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-messaging.html | 1 | delivery ← `src/service/domain/message/delivery.rs` | **真需刷** | 本轮改的正是本图承载的出站投递环节（`resolve_reply_target` 补一层链根兜底：父消息无 `external_key` 时沿 `root_id` 上溯链根构造 `ReplyTarget`）；旧图卡「站内父消息 resolve_reply_target 为 None 路径不变」与本轮口径冲突，必须改。 |
| 其余 19 张（a2a / aop / architecture / data-model / frontend / infra / memory / ontology / org-federation / reflex / schedule / search / stats / task-project / testing / think-path / tool-context / tools / voice-call） | 0 | — | 不刷 | 本批只改消息域一个函数 + 同文件单测：aop / architecture / frontend 等的证据面（`router.rs` / `message_channel.rs` 渠道编排 / `outbound_media.rs` 等）零改；data-model 无表形变更（无迁移）；ontology / memory / search / think-path / tool-context / tools 承载域未触。 |

**改动明细（语义增量；组件 19 / 连线 21 / 视图数不变，卡片 19 → 20）**
- **messaging**：
  - 新增第 20 张卡（dot=cyan）「引用回复链根兜底：父消息无 external_key 时沿 root_id 上溯链根（2026-12-27 新增）」6 条 items（问题 / 改法+guard 三条件 / 为什么一跳够 + 不做什么 / 影响面两调用点 / 5 条单测名 + Spy 扩 reply_target 快照 / 落点 `delivery.rs::resolve_reply_target` + commit 7fba66ec）
  - 第 19 张卡（消息上下文三期）item「站内父消息 resolve_reply_target 为 None 路径不变」改为「站内父消息当时 resolve_reply_target 为 None 路径不变（2026-12-27 起改为链根兜底，见第 20 张卡）」
  - `meta.subtitle` 追加「引用回复链根兜底（2026-12-27）」段；`meta.views[deliver].note` 换 138 字符版（≤140 校验过）
  - `meta.repository.revision` → `7fba66ece81d76cd1d12afc4975231e6dd94f0d7`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | messaging 旧 → 新 |
|---|---|
| properCrossings | 0 → 0 |
| resolvedCrossovers | 0 → 0 |
| ambiguousCorridors | 0 → 0 |
| arrowheadCollisions | 0 → 0 |
| containerBorderRuns | 0 → 0 |
| labelRouteClearanceIssues | 0 → 0 |
| minLabelRouteClearance | 20 → 20 |
| desktopReadabilityIssues | 0 → 0 |
| viewportHeightIssues | 0 → 0 |
| minProjectedNodeTextPx | 6.2521008403361344 → 6.2521008403361344 |
| maxBends | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 |
| maxStretch | 1 → 1 |
| routesOverSuggestedStretch | 0 → 0 |
| minSegmentPx | 55 → 55 |
| minInteriorSegmentPx | 157 → 157 |

`archify check` 逐项 diff 全文件仅 3 个叶子键不同（`artifact.bytes` 900563 → 903606、`artifact.sha256` `d78148d7…` → `2818a316…`、`file` 路径本身）⇒ 换文案 + 加卡片零几何代价。体积：900,563 → **903,606** B（sha256 前 16 位 `2818a316f6b605a5`）。

**母本对齐（实测）**
- 母本源 = `diagrams-sync-r71/messaging/candidate.json`（与入库 HTML sha 一致），本轮新母本（19 卡 → 20 卡）存 `work/diagrams-sync-r75/messaging/candidate.json`。产物证据 `nodes{}` 19 个、rev=`7fba66e`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → exit 0（9 artifact checks）
- `archify finalize architecture <candidate.json> <out.html> --browser-check --out-dir .../fin1 --repo-root` → exit 0，ok=true / gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/ai-orz-messaging.html --json` → exit 0，ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**
- 代码门禁（同 worktree，串行）：`cargo fmt --all -- --check` exit 0 ｜ `cargo clippy --all-targets -- -D warnings` exit 0 ｜ `cargo test --lib` exit 0（**4047 passed / 0 failed / 1 ignored**，基线 4042 + 新 5 条）｜ `./scripts/check.sh inline-test-lint` exit 0（225 处 / 215 文件，0 violations）
- `./scripts/check.sh docs-lint` → 本笔后跑（见提交前实测）；`python3 tools/wiki_index.py --check` → OK

**入口三处已同步**：`docs/diagrams/README.md`（messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（两行：导航行 + 图清单表行 → 链根兜底）、`docs/index.html`（messaging 卡片 desc 追加链根兜底句）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测，HEAD `7fba66ec` 口径）**：20 张中 **19 张**的 evidence `revision` 不在 origin/main 祖先链（既有，非本批引入；仅 `46e93b0` = ontology / search 在 main；本轮刷过的 messaging 的 `7fba66e` 亦未入 main——分支未合并，属正常）。未刷的 19 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a 4、aop 10、architecture 20、data-model 15、frontend 11、infra 22、memory 21、messaging 0（本轮已刷）、ontology 26、org-federation 33、reflex 11、schedule 18、search 26、stats 22、task-project 18、testing 33、think-path 4、tool-context 17、tools 17、voice-call 11。

### 2026-12-27 增量同步（收口轮②：取消思考改造，2 张重渲染 think-path + messaging，revision → `16f8487b`）

**判图基数**：`git diff --name-only origin/main...HEAD`（本 PR 全量，61 条路径，含文档与测试）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}` 证据路径求交（按路径精确匹配，非全文子串）得 per-图 touched。**逐图重判全部 20 张、不继承上轮结论**（上轮只刷 messaging，本轮基数涨到 61 条 → 12 张图有交集）。

| 图 | touched | 命中节点 → 路径 | 档位 | 理由 |
|---|---|---|---|---|
| ai-orz-think-path.html | 3 | awakening ← `dal/agent/builder/default.rs`、`domain/runtime/awakening.rs`；think_loop ← `domain/runtime/think_loop.rs` | **真需刷** | 本图的主语（think_loop 轮次驱动 / awakening 注入面）被形态级改写：新增取消原语（watch 广播 + race_cancel）、取消出口 EXIT_CANCELLED、压缩/总结豁免取消、取消提示消息 cancel_notice；16 张卡无一张讲取消。驳回「机械适配」。 |
| ai-orz-messaging.html | 4 | producer / inbound_filter ← `producer/message_channel.rs`；dal ← `dal/message.rs`；wake ← `domain/runtime/awakening.rs`；fe ← `frontend/src/pages/message/chat.rs` | **真需刷** | 本图承载的「消息状态」域新增第 6 态 `MessageStatus::Cancelled=5`（终态·照常展示、不复活）+ consumer 收尾 `commit_wake_outcome` + 取消提示消息 cancel_notice 进消息链 + 前序消息〔用户已取消〕标记；20 张卡无一张讲取消/消息终态。 |
| ai-orz-aop.html | 1 | channel ← `producer/message_channel.rs` | 机械适配 | 改动= `status_in` 白名单加 `Cancelled` 一个值（+3 行注释）；图承载 aop 事件框架本身，不承载消息状态枚举。 |
| ai-orz-architecture.html | 1 | runtime ← `domain/runtime/awakening.rs` | 机械适配 | 总图是容器级；改动是 `prior_item_prompt` 给被取消消息打行首标记（前序消息渲染细节，不属总图层级）。 |
| ai-orz-frontend.html | 1 | chat ← `frontend/src/pages/message/chat.rs` | 机械适配 | 改动= 未读角标分支条件加 `message_counts_as_pending(msg.status)`（3 行）；本图 7 张卡（数据源 / HUD / build.rs / WASM / 工作台现场化 / 专注浮层 / 聊天输入区）都不讲消息状态角标，无行为重写、无入口删除。 |
| ai-orz-infra.html | 1 | proc ← `pkg/process/mod.rs` | 机械适配 | 新增 `ProcessRegistry::list_by_call_id`（+17 行查询方法）；本图承载配置/连接池/JSONL/向量重建/打包发布，进程 registry 加一个查询键不算形态变化。 |
| ai-orz-memory.html | 2 | prompt ← `models/prompt_builder.rs`；agent ← `domain/runtime/think_loop.rs` | 抽象层不符 | prompt_builder 的改动只是 `CANCELLED_PRIOR_MARKER` 常量（Prompt 渲染）；think_loop 的改动是取消竞争（运行时域），都不属记忆层四层/JSONL/沉淀的承载域。 |
| ai-orz-org-federation.html | 1 | user ← `pkg/request_context.rs` | 机械适配 | 改动= `RequestContext` 新增 `tool_call_id_preallocated` 字段（与组织/角色/JWT/凭证无关）。 |
| ai-orz-reflex.html | 2 | artifact / toolexec ← `pkg/request_context.rs`、`dao/tool_call/impl.rs` | 机械适配 | 改动= 同一 preallocated 字段 + `business_specified` 判据加 `&& !preallocated`（预分配 call_id 跳过幂等查重）；本图承载 reflex 决策阶梯/协议查表，无形态变化。 |
| ai-orz-schedule.html | 1 | scheduler ← `consumer/scheduler.rs` | 机械适配 | 纯注释（`is_terminal()` 终态守卫的一句说明，+1/−1 行，零代码）。 |
| ai-orz-task-project.html | 2 | agent ← `domain/runtime/think_loop.rs`；cron ← `consumer/scheduler.rs` | 机械适配 | 同上两处（think_loop 取消 + scheduler 注释）；本图承载 Task 六态（消息域的消息状态不在本图）与 DAG/唤醒/项目聚合。 |
| ai-orz-tool-context.html | 1 | base_env ← `pkg/request_context.rs` | 机械适配 | 同名 `tool_call_id_preallocated` 字段——不是 base_env 九键之一（该字段单次调用级、不随 ContextCarrier 传播）。 |
| ai-orz-tools.html | 2 | think ← `domain/runtime/think_loop.rs`；builtin ← `dao/tool_call/impl.rs` | 机械适配 | 改动=取消竞争 + `business_specified` 判据（预分配 call_id 不查历史 sidecar 索引，纯开销绕过）；本图承载 CoreTool 三协议路由 / 工具壳 / 凭据契约 / 策略判定，属性未变。 |
| ai-orz-voice-call.html | 2 | transcript ← `dal/message.rs`；reflex ← `domain/runtime/mod.rs` | 机械适配 | `dal/message.rs` = Cancelled 进 status_in 白名单 + `non_revivable_terminal_status` 守卫改名；`runtime/mod.rs` = 注释 + 新增 `cancel_notice` 模块声明。语音五官承载域未触。 |
| 其余 6 张（a2a / data-model / ontology / search / stats / testing） | 0 | — | 不刷 | 本批无迁移（data-model 表形未变）、无协议/本体/检索/统计/门禁面变更：a2a 无 A2A 改动、ontology 无词表变更、search 无召回变更、stats 无指标采集变更、testing 无门禁脚本变更。 |

**改动明细（语义增量；结构数不变：think-path 组件 18 / 连线 17 / 视图 4 不变，卡片 16 → 17；messaging 组件 19 / 连线 21 / 视图 3 不变，卡片 20 → 21）**
- **think-path**：
  - 新增第 17 张卡（dot=rose）「取消思考：只抢占等待 + 压缩/总结豁免（2026-12-27 新增）」7 条 items（取消原语 watch 广播 / race_cancel biased 语义 / 覆盖的 await 点 / 取消出口 EXIT_CANCELLED 与三条 SIGNAL_CANCELLED 边 / 压缩总结豁免 / 取消提示消息 cancel_notice 与 in-flight 行动槽 / 取消不 kill 进程）
  - 第 16 张卡（唤醒注入面）追加 item：被取消消息照常进前序消息、行首〔用户已取消〕标记（CANCELLED_PRIOR_MARKER）、区块头条件拼「已取消消息」引导（无取消消息时逐字节不变）
  - `meta.subtitle` 追加「→ 取消只抢占等待（watch + race_cancel；压缩/总结豁免）」；`meta.views[round].note` 补取消句
  - `meta.repository.revision` → `16f8487bb025a7093288a30f85d2fb236aa346d3`
- **messaging**：
  - 新增第 21 张卡（dot=cyan）「取消思考：MessageStatus::Cancelled=5 终态·照常展示 + 取消提示消息（2026-12-27 新增）」6 条 items（第 6 态 / commit_wake_outcome 与守卫 / 取消提示消息 / 渠道会话历史 + 前端角标 / 前序消息标记 + 引导 / 不产 nack 重投）
  - `meta.subtitle` 追加取消段；`meta.views[persist].note` 补取消句（63 字符 ≤ 140）
  - `meta.repository.revision` → `16f8487b…`

**几何指标与基线逐项对照（新产物 vs 旧产物，逐项相等）**
| 指标 | think-path 旧 → 新 | messaging 旧 → 新 |
|---|---|---|
| properCrossings | 0 → 0 | 0 → 0 |
| resolvedCrossovers | 0 → 0 | 0 → 0 |
| ambiguousCorridors | 0 → 0 | 0 → 0 |
| arrowheadCollisions | 0 → 0 | 0 → 0 |
| containerBorderRuns | 0 → 0 | 0 → 0 |
| labelRouteClearanceIssues | 0 → 0 | 0 → 0 |
| minLabelRouteClearance | 21.1 → 21.1 | 20 → 20 |
| desktopReadabilityIssues | 0 → 0 | 0 → 0 |
| viewportHeightIssues | 0 → 0 | 0 → 0 |
| minProjectedNodeTextPx | 6.73 → 6.73 | 6.2521008403361344 → 6.2521008403361344 |
| maxBends | 2 → 2 | 2 → 2 |
| routesOverSuggestedBends | 0 → 0 | 0 → 0 |
| maxStretch | 1 → 1 | 1 → 1 |
| routesOverSuggestedStretch | 0 → 0 | 0 → 0 |
| minSegmentPx | 60 → 60 | 55 → 55 |
| minInteriorSegmentPx | 153 → 153 | 157 → 157 |

逐项相等 ⇒ 换文案 + 加卡片零几何代价。体积：think-path 878,436 → **881,211** B（sha256 前 16 位 `4074552ed154844a`；旧 `e8a2c84a74912776`）；messaging 903,606 → **906,206** B（sha256 前 16 位 `3978b632a562bfcb`；旧 `2818a316f6b605a5`）。

**母本对齐（实测）**
- 两份母本（`diagrams-sync-r76/<图>/candidate.json`）与入库 HTML 逐节点矩形比对 differing=0（think-path 18 组件 / messaging 19 组件）⇒ 母本未落后于已交付产物；本轮改后的新稿覆盖原 candidate.json（`candidate.orig.json` 原样留底）。产物证据 `nodes{}`：think-path 18 / messaging 19，rev=`16f8487b`。

**门禁（本地实测 exit code）**
- `archify validate architecture <candidate.json> --repo-root` → exit 0（两份均 9 artifact checks，composition showcase 0 errors / 0 warnings）
- `archify finalize architecture <candidate.json> <out.html> --browser-check --out-dir .../fin1 --repo-root --json` → exit 0，ok=true / gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/<图>.html --json` → exit 0，ok=true（几何如上表）
- `docs/diagrams/*.json` 收据实测 **0**（delivery.json 留在 work 目录，不入仓）

**入口三处已同步**：`docs/diagrams/README.md`（think-path / messaging 清单行 + 本节）、`docs/ARCHITECTURE.md`（导航 2 行 + 图清单表 2 行）、`docs/index.html`（think-path / messaging 卡片 desc 追加）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测，HEAD `16f8487b` 口径）**：20 张中 **18 张**的 evidence `revision` 不在 origin/main 祖先链（既有，非本批引入；仅 `46e93b03` = ontology / search 在 main；本轮刷过的 think-path / messaging 的 `16f8487b` 亦未入 main——分支未合并，属正常）。未刷的 18 张 `dist_to_head`（`git rev-list --count <rev>..HEAD` 实测）：a2a 17、aop 23、architecture 33、data-model 28、frontend 24、infra 35、memory 34、ontology 39、org-federation 46、reflex 24、schedule 31、search 39、stats 35、task-project 31、testing 46、tool-context 30、tools 30、voice-call 24。

### 2026-12-30 增量同步（收口轮：图引擎→soma 神经中枢形态级重写，8 张重渲染，revision → `ae54d4f8` / think-path → `41ab667c`）

**判图基数**：`git diff --name-only origin/main...HEAD`（本 PR 全量，300 条路径）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}`（结构为 `{node_id: [{path}]}`）证据路径求交，得 per-图 touched。**逐图重判全部 20 张、不继承上轮结论**。本轮 300 条路径的 touched 矩阵：think-path 21、reflex 12、architecture 11、memory 6、voice-call 5、frontend 4、messaging 3、task-project 3、aop 2、infra 2、org-federation 2、tools 2、ontology 1、search 1、tool-context 1；**0**：a2a / data-model / schedule / stats / testing。

| 图 | touched | 档位 | 理由 |
|---|---|---|---|
| ai-orz-think-path.html | 21 | **真需刷** | 本图主语被形态级重写：图引擎（think_loop / 七相位 / GraphRuntime / 十分区）整批删除（commit 03f57681），改为 Soma 神经中枢（信号 → 四 Lane → round_runner → 效应器 → soma_trace）；18 组件 / 19 连线 / 4 视图 / 17 卡整图重画。另 2026-12-30 T4 合入（`41ab667c`）：`ThinkSession::finish_exhausted` 轮次耗尽收尾加「已达最大思考轮次上限（N 轮）」标注 → 第 6 张卡补 1 条 item，revision → `41ab667c`。 |
| ai-orz-reflex.html | 12 | **真需刷** | 反射外层图 `reflex_graph` / 旧会话宿主（pkg/reflex/host.rs、session.rs）已删（`lifecycle/reflex.rs` 同删）：改走 Soma 中枢 `Lane::Reflex`（ReflexHost 每 Agent 装配 SomaSystem：ReflexProcessor 常驻会话 + ReflexFrameSensor → ReflexOutputEffector）。组件 16 → 17（新增 `sensor`，`lifecycle` → `effector`）。 |
| ai-orz-architecture.html | 11 | **真需刷** | 容器级总图：`pkg/think_path` 整包删除、`soma` / `soma_business` / `external_agent` 新包；traces 组件指向 `soma/trace.rs`；aop / runtime / llm / async 等节点 sources 全变。 |
| ai-orz-memory.html | 6 | **真需刷** | agent 节点证据从旧 think_loop → `soma_business/think_session.rs`；记忆注入面随 soma 链改变（唤醒注入面走 ThinkContext）。 |
| ai-orz-frontend.html | 4 | **真需刷** | graph 节点证据从旧 `think_loop_timeline` → `frontend/src/components/chat/think_rounds_timeline.rs`（轨迹切换为 Soma 运行轨迹）。 |
| ai-orz-messaging.html | 3 | **真需刷** | `wake` 节点口径改写：`awakening.rs` 现在只服务外部 Agent（内部返回 Internal），内部 Agent 走 `consumer/message.rs::wake_with_soma`（+305/−22）；wake 的 sources 由 1 条变 2 条（consumer/message.rs + awakening.rs），label →「Agent 唤醒路由」。 |
| ai-orz-task-project.html | 3 | **真需刷** | agent 节点证据 → `soma_business/round_runner.rs`（DAG 唤醒链的轮次内核改为三条慢通路共用）。 |
| ai-orz-tools.html | 2 | **真需刷** | think 节点证据 → `soma_business/think_session.rs`（工具端口 ToolPort 由 ThinkSession 持有）。 |
| ai-orz-aop.html | 2 | 机械适配 | consumer/mod.rs +1 行 `pub mod message_recovery;`；lib.rs +14 行启动恢复 `recover_pending_agent_messages()`；aop 事件框架本身未变。 |
| ai-orz-infra.html | 2 | 机械适配 | lib.rs 同上 14 行；pkg/paths.rs 新增 `external_agent_task_dir`（+53 行，外包任务交付目录）。 |
| ai-orz-org-federation.html | 2 | 机械适配 | request_context.rs +22 行 `reset_run_scope`；router.rs 2 行；组织/角色/JWT/凭证未触。 |
| ai-orz-voice-call.html | 5 | 机械适配 | call.rs 2 行 import 换 `soma_business::ReflexHost`；dal/message.rs 同；cortex/native/mod.rs +think_channel 默认方法；domain/runtime/mod.rs 模块声明增删（删 graph_runtime/lifecycle/think_loop 等，加 external_dispatch/soma 等）+ `query_think_traces` → `query_soma_traces`；语音五官承载域未触。 |
| ai-orz-ontology.html / ai-orz-search.html | 各 1 | 机械适配 | handlers/hr/agent/mod.rs `query_think_traces` → `query_soma_traces` 改名 + ExternalCliOptions 透传（7+/2−）。 |
| ai-orz-tool-context.html | 1 | 机械适配 | request_context.rs `reset_run_scope`（+22 行）；base_env 九键与注入模板未变。 |
| 其余 5 张（a2a / data-model / schedule / stats / testing） | 0 | 不刷 | a2a 图讲对外服务端接入（handlers/a2a + a2a_callback），本批改的是客户端出站 `pkg/external_agent/{a2a,a2a_parse}.rs`；无迁移（data-model）；scheduler 零改（schedule）；think_round_stats 零改（stats）；scripts/ 零改（testing）。 |

**改动明细（8 张重渲染）**
- **think-path**：整图重画为 soma 口径（18 组件 / 19 连线 / 4 视图 / 17 卡）。2026-12-30 T4 追加：第 6 张卡（ThinkSession 循环语义）补「轮次耗尽收尾」item（`finish_exhausted` → `forced_reply_compaction` → 前缀「已达最大思考轮次上限（N 轮），这是当前执行的阶段性总结。」→ `OrganismAction::Reply`，终态 Completed，不 Err/不重投；reply_target 空时 log_warn），`meta.repository.revision` → `41ab667c`。
- **reflex**：16 → 17 组件（新增 `sensor` = ReflexFrameSensor；`lifecycle` → `effector` = ReflexOutputEffector）；反射走 Lane::Reflex 口径。
- **architecture / frontend / memory / messaging / task-project / tools**：同图改 evidence sources / 节点 label / subtitle；结构数不变（architecture 17/18/3/6、frontend 17/17/3/10、memory 13/16/3/5、messaging 19/21/3/20、task-project 22/28/3/8、tools 16/16/3/7）。

**几何指标与基线逐项对照（新产物 vs 旧产物）**

| 图 | 变化 |
|---|---|
| think-path | 逐项相等（crossings 0 / maxBends 2 / over 0 / stretch 1 / labelClearance 12 / minSegment 24 / interior 263 / nodeText 6.815），仅体积变 — r81 vs r77：21/21 键相等 |
| reflex | **改善**：maxBends 3→2、over 1→0、stretch 1.164→1；labelClearance 20→17、interior 146→474、nodeText 7.234→6.867 |
| architecture / memory / messaging / tools | 逐项相等 |
| frontend | 逐项相等（maxBends 3 / over 1 / stretch 1.128 / minSegment 16 为旧基线固有） |
| task-project | 逐项相等，nodeText 6.173→6.414（更好） |

**体积与 sha256 前 16**

| 图 | 字节 | sha16 |
|---|---|---|
| think-path | 882,042 | `6cf778bf444d68fb` |
| reflex | 878,476 | `2bae763046dedcd3` |
| architecture | 867,015 | `4ec58f6ccd1a6d6e` |
| frontend | 873,588 | `95a22d07ad5f9107` |
| memory | 859,782 | `cfe49dcc3ccea941` |
| messaging | 903,763 | `c05e3fc27a497d61` |
| task-project | 885,638 | `0c07099597f6541c` |
| tools | 867,708 | `017619a8fb96932f` |

**门禁（本地实测 exit code）**
- 8 张候选稿 `archify validate` → exit 0（errors 0 / warnings 0）
- `archify finalize ... --browser-check --out-dir <新目录> --repo-root` → exit 0，gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/<图>.html --json` → exit 0，ok=true
- `docs/diagrams/*.json` 收据实测 **0**
- 20 张图 evidence 路径存活体检：**MISSING = 0**

**入口三处已同步**：`docs/diagrams/README.md`（think-path / reflex 清单行 + 本节）、`docs/ARCHITECTURE.md`（导航 2 行 + 图清单表 2 行）、`docs/index.html`（think-path 卡片 desc + reflex 卡片 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测，HEAD `41ab667c` 口径）**：20 张中 **12 张**的 evidence `revision` 不在 origin/main 祖先链（既有，非本批引入），dist_to_head（`git rev-list --count <rev>..HEAD` 实测）：a2a 28（16805c01）、aop 34（02f038a0）、data-model 39（a4a3e46a）、infra 46（40d57819）、ontology 50（46e93b03）、org-federation 57（b5eac4ee）、schedule 42（1c06dc76）、search 50（46e93b03）、stats 46（40d57819）、testing 57（b5eac4ee）、tool-context 41（de83de50）、voice-call 35（395b32cb）。本轮刷过的 8 张：think-path `41ab667c` dist 0，其余 7 张 `ae54d4f8` dist 1。

### 2026-12-31 增量同步（收口轮：语音耳/口器官入驻 soma，2 张重渲染 think-path + voice-call，revision → `62de85d3`）

**判图基数**：`git diff --name-only origin/main...HEAD`（本 PR 全量，328 条路径，含 rename 两侧）；本批 = `git diff --name-only b9b12548..HEAD`（67 条，其中与 PR 全量交集 **53 条**——另 14 条来自 merge origin/main 带入的 #52/#54，已剔出 touched）。与 20 张图 HTML `archify-source-evidence-data` 的 `nodes{}`（`{node_id: [{path}]}`）求交，得 per-图 touched。**逐图重判全部 20 张、不继承上轮结论**。

本轮 touched（本批∩PR / PR 全量）：think-path 8 / 21、voice-call 3 / 8、reflex 2 / 11、infra 2 / 4、frontend 1 / 4、memory 1 / 6、tools 1 / 2、testing 1 / 1；**0**：architecture(8) / messaging(3) / task-project(3) / aop(2) / org-federation(2) / ontology(1) / search(1) / tool-context(1) / a2a / data-model / schedule / stats。

| 图 | touched | 档位 | 理由 |
|---|---|---|---|
| ai-orz-think-path.html | 8 | **真需刷** | 本图主语被 T9（`bc48fedc`）+ T10（`62de85d3`）改变：新增 Lane::Voice（VoiceStream / VoiceTurnCommitted → 常驻 VoiceProcessor 耳器官）、Utterance → Lane::Think、VoiceTurn 一次发言提交、barge-in 取消 Think 通道、VoiceOutputEffector 口器官（ThinkDelta → 句读 → 复用 tts_stream 流式 TTS）、VoiceSpeechEnd 冲尾句。改：subtitle 四路→五路 + 语音口效应器；router sublabel「四 Lane 分流」→「五 Lane 分流」；views.lanes label「四条 Lane」→「五条 Lane」+ note；卡 0 分四 Lane→五 Lane；卡 3「四条 Lane：三慢一快」→「五条 Lane：三慢一快 + 一常驻耳器官」（4→5 items）；卡 8 补 VoiceOutputEffector 一条；views.main / acts note 补语音。结构数不变 18 组件 / 19 连线 / 4 视图 / 17 卡。 |
| ai-orz-voice-call.html | 3 | **真需刷** | 命中本图主角组件「通话会话」：`handlers/voice/call_session.rs` 由 1105 行切句状态机退化为 CallWsPipe（T9，删改 1012 行）；新增 `soma_business/voice/ear.rs`（耳）与 `voice/output.rs`（口，T10）。改：session 节点 label「通话会话 · 耳/口器官」、sublabel「call_session.rs → CallWsPipe」、sources 增 ear.rs / output.rs；subtitle 补耳/口器官入驻 soma 一段；views.audio note 补口器官；卡 7 补一条（VoiceProcessor / Utterance / VoiceTurn / barge-in / VoiceOutputEffector）。结构数不变 19 组件 / 22 连线 / 3 视图 / 8 卡。 |
| ai-orz-reflex.html | 2 | 机械适配 | 两处命中均为注释文字 `60s → 120s`（`pkg/reflex/script/engine.rs`、`reflex_decision.rs` 的文档注释），无行为语义；Lane::Reflex 快通路未变。 |
| ai-orz-infra.html | 2 | 机械适配 | `.github/workflows/rust.yml` +7 行（workflow_dispatch + coverage job if 条件）；`common/src/config.rs` +42 行（新增 `[voice]` VoiceConfig 配置段）。「配置装载」讲装载机制、新增一个配置段不改机制。 |
| ai-orz-frontend.html | 1 | 机械适配 | `think_rounds_timeline.rs` +42/−2 加「工具意图行」文本（T7 `e9ba1a5d` 的读侧适配）；「轮次时间线渲染」节点仅路径证据，图上未写该文案。 |
| ai-orz-memory.html | 1 | 机械适配 | 命中 `think_session.rs`（T9 语音 turn 的 voice_turn / voice_pending）；memory 图 agent 节点仅引该路径作「Agent 思考会话」证据，四层记忆 / 召回机制未动。 |
| ai-orz-tools.html | 1 | 机械适配 | 同上 `think_session.rs`；tools 图 think 节点仅引该路径（ThinkProcessor → ToolCall），ToolPort 机制未变。 |
| ai-orz-testing.html | 1 | 机械适配 | 命中 `.github/workflows/rust.yml`（coverage job 摘出自动触发）；图讲「五道门禁 fmt/clippy/test/docs_lint/inline-lint」，coverage 不在五道之内、图上未写。 |
| 其余 12 张（architecture / messaging / task-project / aop / org-federation / ontology / search / tool-context / a2a / data-model / schedule / stats） | 0 | 不刷 | 本批未触其承载域：总览图讲包/容器层（本批只在 soma_business 下加 voice 模块，无新包）；messaging 讲语音消息 Audio 类型（非语音通话通路）；task-project / aop / org-federation / ontology / search / tool-context 零改；a2a / data-model / schedule / stats 四张上轮即为 0。evidence revision 距 HEAD：ae54d4f8 组 11 批、其余 38~67 批（同前，本轮复核仍不命中形态级重写）。 |

**改动明细（2 张重渲染）**
- **think-path**：subtitle「路由分四路（Think / Reflex / Settle / ReflexBrain）」→「分五路（… / Voice）」+「语音口」+「2026-12-31 语音耳/口器官补入」；router sublabel →「五 Lane 分流 · 不做门控」；views.main/lanes/acts 三条 note 改写（≤140 字）；卡 0「分四 Lane」→「分五 Lane（含 Voice）」；卡 3 标题与 items 改为五条 Lane（新增 Lane::Voice 一条）；卡 8 增 VoiceOutputEffector 一条；`meta.repository.revision` → `62de85d3`。
- **voice-call**：session 节点 label / sublabel / sources（3 条）更新；subtitle 追加耳/口器官入驻段；views.audio note 补口器官；卡 7 补第 8 条 item；`meta.repository.revision` → `62de85d3`。

**几何指标与基线逐项对照（新产物 vs 旧产物）**

| 图 | 变化 |
|---|---|
| think-path | 逐项相等（crossings 0 / maxBends 2 / over 0 / stretch 1 / labelClearance 12 / minSegment 24 / interior 263 / nodeText 6.815），仅体积与 sha 变 |
| voice-call | 逐项相等（crossings 0 / maxBends 2 / over 0 / stretch 1.195 / labelClearance 6.8 / minSegment 24 / interior 123 / nodeText 6.414） |

**体积与 sha256 前 16**

| 图 | 旧字节 → 新字节 | 旧 sha16 → 新 sha16 |
|---|---|---|
| think-path | 882,042 → 882,703 | `6cf778bf444d68fb` → `43f2df9bc436b61e` |
| voice-call | 881,697 → 883,090 | `608b94d2227e79cb` → `7b503feaf8706f83` |

**门禁（本地实测 exit code）**
- 2 张候选稿 `archify validate` → exit 0（errors 0 / warnings 0）
- `archify finalize ... --browser-check --out-dir <新目录> --repo-root` → exit 0，gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/<图>.html --json` → exit 0，ok=true
- `docs/diagrams/*.json` 收据实测 **0**

**入口三处已同步**：`docs/diagrams/README.md`（think-path / voice-call 清单行 + 本节）、`docs/ARCHITECTURE.md`（导航 2 行 + 图清单表 2 行）、`docs/index.html`（think-path 卡 desc + voice-call 卡 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测，HEAD `f2cc977a` 口径）**：20 张中 **18 张**的 evidence `revision` 不在 origin/main 祖先链（既有，非本批引入）；本轮刷的 2 张 revision = `62de85d3` dist 3（尚未合入 main，故不在 main 祖先链属预期）。其余（`git rev-list --count <rev>..HEAD` 实测）：ae54d4f8 组 7 张 dist 14（architecture / frontend / memory / messaging / reflex / task-project / tools）；a2a 41（16805c01）、aop 47（02f038a0）、data-model 52（a4a3e46a）、infra 59（40d57819）、schedule 55（1c06dc76）、org-federation 70（b5eac4ee）、testing 70（b5eac4ee）、ontology 63（46e93b03）、search 63（46e93b03）、stats 59（40d57819）、tool-context 54（de83de50）。

### 2027-01-01 增量同步（收口轮：工具就绪即派，1 张重渲染 think-path，revision → `aad51630`）

**判图基数**：`git diff --name-only origin/main...HEAD`（本 PR 全量，19 条路径，无 rename）；本批 = 同 19 条（T1 `f47af68b` 14 文件 + T2 `aad51630` 5 文件）。逐张与 20 张图 HTML 的 `archify-source-evidence-data` `nodes{}`（`{node_id: [{path}]}`）求交，**逐图重判全部 20 张、不继承上轮结论**。

本轮 touched：think-path **6**（`openai.rs` / `neural_brain.rs` / `reflex_brain.rs` / `round_runner.rs` / `settle.rs` / `think_session.rs`）；memory 1（`think_session.rs`）；task-project 1（`round_runner.rs`）；tools 1（`think_session.rs`）；其余 16 张 **0**。

| 图 | touched | 档位 | 理由 |
|---|---|---|---|
| ai-orz-think-path.html | 6 | **真需刷** | 命中本图主语组件：`round_runner`（`run_round(early_dispatch)` + 就绪事件即 `emit_signal(ToolCall)` 按 id 去重）、`think_session`（终态按 id 对账 / 已派不重派 / 未派补派 / warn）、`cortex`（`neural.rs` 闭合判据抽到 `openai::tool_call_ready`，且 responses 口味同口径）、`reflex_brain` / `settle`（传 `false` 不开早派，其「轮末自行派发」是被本批显式开关钉住的语义）。改：subtitle 加「2027-01-01 工具就绪即派补入」；卡 4（round_runner）加第 5 条（早派 + 开关）；卡 5（ThinkSession 循环语义）第 1 条改写为「就绪即派 + 终态按 id 对账」；views.acts note 改「ToolCall 经 ToolPort（就绪即早派）」；**新增第 18 张卡「工具就绪即派：流式早派」5 条**。结构数 **18 组件 / 19 连线 / 4 视图 / 18 卡**（卡 17→18）。 |
| ai-orz-memory.html | 1 | 机械适配 | 命中 `think_session.rs`（`ThinkStreamEvent` 回调签名波及）；本图 agent 节点仅引该路径作「Agent 思考会话」证据，四层记忆 / 召回机制未动。 |
| ai-orz-task-project.html | 1 | 机械适配 | 命中 `round_runner.rs`（`run_round` 多一参 `early_dispatch`）；本图 agent 节点仅引该路径作「Agent 执行」证据，任务六态 / 验收闭环 / DAG 机制未动。 |
| ai-orz-tools.html | 1 | 机械适配 | 命中 `think_session.rs`；本图 think 节点引该路径作「ThinkProcessor → ToolCall」证据，工具协议路由 / 工具壳 / 凭据契约 / 授权机制未动（早派只改「何时派发」，不改「派什么、怎么执行」）。 |
| ai-orz-voice-call.html | 0 | 不刷 | 承载域=语音信令 / 音频数据面 / 资源生命周期；本批不碰 voice/，`ThinkDelta` 口器官链路未变（早派发的是 `OrganismSignal::ToolCall` 而非 `ThinkDelta`）。evidence revision `62de85d3` dist 4 批，中间 4 批（T1/T2 2 笔 + 其它）未命中其承载域。 |
| ai-orz-reflex.html | 0 | 不刷 | `reflex_brain.rs` **不在**本图 `nodes{}` 内（该图引 `reflex/processor.rs` 等）；本批对 `reflex_brain` 只加 `/` 传 `early_dispatch=false`（语义等价，行为不变）。 |
| 其余 15 张（architecture / messaging / aop / infra / frontend / testing / ontology / search / stats / data-model / schedule / org-federation / a2a / tool-context / …） | 0 | 不刷 | 本批 19 条路径只在 `src/pkg/provider/` 与 `soma_business/` 内，无新包 / 无新表 / 无新配置段 / 无新端点；evidence revision 距 HEAD：ae54d4f8 组 6 批、其他 12~41 批，复核仍未命中「承载域形态级重写」。 |

**改动明细（think-path）**：`meta.repository.revision` → `aad516303783ee06147ec1155ceeb0ecab3154c9`；subtitle 尾加「2027-01-01 工具就绪即派补入」；卡 4 第 5 条 = `run_round(early_dispatch)` 开关 + 就绪即派 + 去重 + 取消门 + 只 Think 传 true；卡 5 第 1 条 = 流式就绪即派 → 终态按 id 对账；views.acts note 补「就绪即早派」；新增第 18 卡「工具就绪即派：流式早派（T1 `f47af68b` + T2 `aad51630`）」5 条（唯一判据 `openai::tool_call_ready`、通路、槽位 index vs item.id、终态事实源与对账、开关只 Think 传 true）。

**几何指标（新产物 vs 旧产物，archify check 实测）**：逐项相等 —— properCrossings 0 / maxBends 2 / routesOverSuggestedBends 0 / maxStretch 1 / minLabelRouteClearance 12 / minSegmentPx 24 / minInteriorSegmentPx 263 / minProjectedNodeTextPx 6.815 / desktopReadabilityIssues 0 / ambiguousCorridors 0。

**体积与 sha256 前 16**：think-path `882,703 → 884,472` B；sha16 `43f2df9bc436b61e → f245f8e1c8d55c45`。

**门禁（本地实测 exit code）**
- `archify validate architecture candidate.json --repo-root` → exit 0（0 errors / 0 warnings）
- `archify finalize architecture candidate.json <out.html> --browser-check --out-dir diagrams-sync-r84/res-out-1 --repo-root --json` → exit 0，gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/ai-orz-think-path.html --json` → exit 0，ok=true
- `docs/diagrams/*.json` 收据实测 **0**

**入口三处已同步**：`docs/diagrams/README.md`（think-path 清单行尾注 + 本段）、`docs/ARCHITECTURE.md`（导航行 + 图清单行「17 卡片 → 18 卡片，revision aad51630」）、`docs/index.html`（think-path 卡片 desc 补工具就绪即派一句）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记（复测，HEAD `aad51630` 口径）**：20 张中 **19 张**的 evidence `revision` 不在 origin/main 祖先链（既有，非本批引入；本轮刷的 think-path `aad51630` dist 0 在 feature 分支上、尚未合入 main，属预期）。`git rev-list --count <rev>..HEAD` 实测：`ae54d4f8` 组 7 张（architecture / frontend / memory / messaging / reflex / task-project / tools）dist 6；voice-call `62de85d3` dist 4；a2a `16805c01` 12；aop `02f038a0` 18；data-model `a4a3e46a` 23；tool-context `de83de50` 25；schedule `1c06dc76` 26；infra / stats `40d57819` 30；org-federation / testing `b5eac4ee` 41。在 main 祖先链的 2 张：ontology / search `46e93b03` dist 34。

### 2027-01-01 增量同步②（收口轮：事故修复 + 思考有界重试/字符水位，2 张重渲染 think-path + voice-call，revision → `4e877b7c`）

**判图基数**：`git diff --no-renames --name-only origin/main...HEAD` = **37 条路径**（无 rename；本 PR 全量，`git status --porcelain` = 0 条游离改动）。逐张与 20 张图 HTML 的 `archify-source-evidence-data` `nodes{}`（`{node_id: [{path}]}`）求交，**逐图重判全部 20 张、不继承上轮结论**。

本轮 touched（求交实测）：think-path **7**（`provider/openai.rs` / `soma/system.rs` / `soma/trace.rs` / `neural_brain.rs` / `round_runner.rs` / `think_session.rs` / `trace_query.rs`）；architecture 3（`jsonl/writer.rs` / `dao/cortex/native/openai.rs` / `soma/trace.rs`）；voice-call 3（`voice/mod.rs` / `voice/runtime.rs` / `voice/ear.rs`）；infra 1（`jsonl/writer.rs`）；memory 1（`think_session.rs`）；task-project 1（`round_runner.rs`）；tools 1（`think_session.rs`）；其余 13 张 **0**（a2a / aop / data-model / frontend / messaging / ontology / org-federation / reflex / schedule / search / stats / testing / tool-context）。

| 图 | touched | 档位 | 理由 |
|---|---|---|---|
| ai-orz-think-path.html | 7 | **真需刷** | 命中本图主语组件且本批重写了它们的行为：`round_runner`（`streamed` 判据两维 + 重试门槛）、`think_session`（重试循环 + 字符水位先于 token 水位）、`neural_brain`（`classify_failure` 出 `Transient`）、`cortex`（`provider` 两口味 `mark_transient` + 两处断流打标）、`soma`（零消费 re-submit 有界止损）；另新增 `think_budget.rs`（压缩上界）。改：revision → `4e877b7c`；subtitle 加「2027-01-01 瞬时失败有界重试 + 输入字符水位补入」；think_session / cortex 组件 sources 补 `think_budget.rs` / `text_budget.rs`；「上下文压缩」卡加第 5 条（字符水位两维 + 单一真相源 + 压缩请求自身同受上界）；**新增第 19 张卡「思考瞬时失败有界重试」6 条**。结构数 **18 组件 / 19 连线 / 4 视图 / 19 卡片**（18→19 卡，组件与连线不变）。 |
| ai-orz-voice-call.html | 3 | **真需刷** | 承载域=语音信令 / 音频数据面 / 资源生命周期，本批 F1 + B1 直接重写其行为：`voice/ear.rs`（`IdleSession::run` 先排空 inbox = 自循环切断点）、`voice/mod.rs` + `voice/runtime.rs`（挂断释放麦克风轨道：`MicCapture` Drop / `release_tracks` / 三条收尾路径收口）。改：revision → `4e877b7c`；subtitle 补事故修复三句；**新增第 9 张卡「空 Run 自循环与资源释放」5 条**（含诚实边界「分片只封顶单文件、不控当日总量」）。结构数 **19 组件 / 22 连线 / 3 视图 / 9 卡片**（8→9 卡）。 |
| ai-orz-architecture.html | 3 | 不刷（抽象层不符） | 命中的 `traces` / `llm` 是容器级总图的一行字概括（「记忆 + soma 轨迹 JSONL」「LLM Providers」）；本批改的是其**内部行为**（分片/查询保序、重试分类、代理口径），总图不承载到该粒度（改它=把子系统细节塞进总图，破坏层级一致性）。 |
| ai-orz-infra.html | 1 | 机械适配（复核） | 命中 `jsonl/writer.rs`（`append_no_position` 走 `resolve_shard` + 返回分片键）。本图该卡已有的原文「JSONL 超阈值滚动分片，只在行边界切分…换「一轮记录不跨文件」」在 `JsonlShardPolicy::MaxBytes` 下仍是 writer.rs 注释口径（分片只在行边界滚；同一「一轮 trace」不因分片被打断）；语义未变（本批只是让 `append_no_position` 真正生效 + 分片键返回），且本图 evidence revision 40d57819 与本 PR 无关的既有陈旧，本轮未刷，如实登记。 |
| ai-orz-memory.html | 1 | 机械适配 | 命中 `think_session.rs`（本图 `agent` 节点仅引该路径作「Agent 思考会话」证据）；四层记忆 / 召回 / 沉淀机制未动（字符水位只改 Think 请求输入侧的裁剪判据，不改记忆层）。 |
| ai-orz-task-project.html | 1 | 机械适配 | 命中 `round_runner.rs`（本图 `agent` 节点仅引该路径作「Agent 执行」证据）；任务六态 / 验收闭环 / DAG 未动。 |
| ai-orz-tools.html | 1 | 机械适配 | 命中 `think_session.rs`（本图 `think` 节点引该路径作「ThinkProcessor → ToolCall」证据）；工具协议路由 / 工具壳 / 凭据契约 / 授权机制未动（重试不重派已早派的 tool_call id，工具侧语义不变）。 |
| 其余 13 张 | 0 | 不刷 | 本批 37 条路径只在 `src/pkg/provider|http|jsonl`、`src/service/domain/runtime/soma*`、`frontend/src/components/voice` 与 3 篇 docs 内；无新包 / 无新表 / 无新配置段 / 无新端点。evidence revision 距 HEAD 复核（`git rev-list --count <rev>..HEAD`）：ae54d4f8 组 7 张 dist 19、voice-call(c5fdabdc) 此前 dist 9、其余 9~47 批，均无「承载域形态级重写」二次命中。 |

**改动明细**：
- think-path：`meta.repository.revision` → `4e877b7cd55ac2430453f015e832f80c29e84cb6`；subtitle 尾加「2027-01-01 瞬时失败有界重试 + 真实 token 水位补入」；`think_session` 组件 sources 补 `think_budget.rs`、`cortex` 组件 sources 补 `text_budget.rs`；「上下文压缩」卡第 5 条改为真实 token 口径（压缩只认模型回报 `usage.input_tokens`，达标后下一轮主动压缩，与运行态百分比同源；阈值 `share::THINK_INPUT_BP=10_000` + `THINK_INPUT_TOKEN_HARD_CAP=262_144`、`think_input_token_threshold`、容量未配 ⇒ None ⇒ 不启用；本地 `estimate_tokens` 改为真实响应校准的 `chars_per_token` 比例（进程内 EMA 更新，不落盘），压缩整体输入与总结输出直读 `usage.input_tokens` / `usage.output_tokens`，发前裁剪只兜上游 1 MiB 字符硬顶（先扣工具底座再丢最旧非 System））；新增第 19 卡「思考瞬时失败有界重试（2027-01-01 R1）」6 条。
- voice-call：`meta.repository.revision` → `4e877b7c`；subtitle 补「2027-01-01 事故修复」三句；新增第 9 卡「空 Run 自循环与资源释放（2027-01-01 事故修复）」5 条。

**几何指标（新产物 vs 旧产物，archify check 逐项实测）**
| 图 | 变化 |
|---|---|
| think-path | **逐项相等**：properCrossings 0 / maxBends 2 / routesOverSuggestedBends 0 / maxStretch 1 / minLabelRouteClearance 12 / minSegmentPx 24 / minInteriorSegmentPx 263 / minProjectedNodeTextPx 6.815 / desktopReadabilityIssues 0 / ambiguousCorridors 0 |
| voice-call | **逐项相等**：properCrossings 0 / maxBends 2 / maxStretch 1.195 / minLabelRouteClearance 6.8 / minSegmentPx 24 / minInteriorSegmentPx 123 / minProjectedNodeTextPx 6.414 / desktopReadabilityIssues 0 |

**体积与 sha256 前 16**
| 图 | 旧 → 新（字节） | 旧 → 新 sha16 |
|---|---|---|
| think-path | 884,472 → 886,752 | `f245f8e1c8d55c45` → `70200f5307f40ffd` |
| voice-call | 883,221 → 885,376 | `d82b3c1038d598d2` → `c41fc91ba0b51ce9` |

**门禁（本地实测 exit code）**：2 张候选稿 `archify validate ... --repo-root` exit 0（0 errors / 0 warnings）；`archify finalize ... --browser-check --out-dir <新目录>` exit 0，gates validate/deliver/check/browser-check 全 pass、diagnostics 0；装产物后 `archify check docs/diagrams/<图>.html --json` exit 0 ok=true；`docs/diagrams/*.json` 收据实测 **0**。

**入口三处已同步**：`docs/diagrams/README.md`（think-path / voice-call 清单行 + 本节）、`docs/ARCHITECTURE.md`（导航 2 行 + 图清单 2 行）、`docs/index.html`（think-path 卡 desc + voice-call 卡 desc）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记**：20 张中多张 evidence `revision` 仍停在早前批（既有，非本批引入）；本轮刷的 2 张 revision = `4e877b7c` 在 feature 分支上（尚未合入 main，属预期）。

### 2027-01-02 增量同步（1 张重渲染：voice-call，revision → `cae61429`）

**判图基数**：`git diff --no-renames --name-only origin/main...HEAD` = **17 条路径**（无 rename；本 PR 全量），`git status --porcelain` 仅文档未提交（图纸笔将单独提交）。逐张与 20 张图 HTML 的 `archify-source-evidence-data` `nodes{}`（`{node_id: [{path}]}`）求交，**逐图重判全部 20 张、不继承上轮结论**。

本轮 touched（求交实测）：voice-call **6**（`frontend/src/components/voice/{call,mod,runtime}.rs`、`frontend/src/hooks/use_web_socket.rs`、`src/handlers/voice/call_session.rs`、`src/service/domain/runtime/soma_business/voice/ear.rs`）；architecture 1（`awakening.rs`，+1/−1）；messaging 1（`awakening.rs`，+1/−1）；其余 17 张 **0**。

| 图 | touched | 档位 | 理由 |
|---|---|---|---|
| ai-orz-voice-call.html | 6 | **真需刷** | 承载域=语音五官 / 通话 WS 双向流 / 资源生命周期，本批在承载域新增一条**视觉帧通道**：一侧 WS binary 通道两个魔数分道（ORZV 视觉帧 vs EBML 音频片）、帧槽 latest-wins、Think 直注 ImagePart、前端 640×360 q0.5 3s 节拍抽帧与释放收口。改：revision → `cae61429`；subtitle 补视觉帧通道段；**新增第 10 张卡「视觉帧通道」6 条**；**新增第 4 个视图「④ 视觉帧通道」**（focus panel/uplink/session/stream/hooks）。**结构数 19 组件 / 22 连线 / 4 视图 / 10 卡片**（组件与连线不变）。 |
| ai-orz-architecture.html | 1 | 不刷（机械适配） | 命中 `awakening.rs`，diff 仅 `image_part_admission` 由私有提为 `pub(crate)`（+1/−1，函数体零改动）。总图该组件语义未变。 |
| ai-orz-messaging.html | 1 | 不刷（机械适配） | 同上：`awakening.rs` 仅一行可见性变更，消息链路未动。 |
| 其余 17 张 | 0 | 不刷 | 本批 17 条路径全在 voice 通话相关（前端 voice/ 组件 + 后端 voice / vision_wire / vision_frame）；无新表 / 无新端点 / 无新配置段；`evidence revision` 距 HEAD 复核均早于本批且无「承载域形态级重写」二次命中。 |

**改动明细（voice-call）**：`meta.repository.revision` → `cae6142999d564c933743b95be024c53b322d5d6`；subtitle 尾追加「2027-01-02 视觉帧通道（ORZV）…」段；views 加第 4 个 `vision` 视图；新增第 10 卡（dot=violet，6 条：魔数分道 / 摄取只协议级校验 / 帧槽 latest-wins 不 await / Think 直注共享 4 张预算 / 下行 0x01 预留不实现 / toBlob 第三参数字 + release_vision 早于 release_mic_after_tail）。

**几何指标（新产物 vs 旧产物，archify check 实测）**：**逐项相等** —— properCrossings 0 / maxBends 2 / routesOverSuggestedBends 0 / maxStretch 1.195 / minSegmentPx 24 / minInteriorSegmentPx 123 / desktopReadabilityIssues 0 / ambiguousCorridors 0。

**体积与 sha256 前 16**：voice-call `885,376 → 888,417` B；sha16 `c41fc91ba0b51ce9 → c76f91616667ed6d`。

**门禁（本地实测 exit code）**
- `archify validate architecture candidate.json --repo-root` → exit 0（0 errors / 0 warnings）
- `archify finalize architecture candidate.json <out.html> --browser-check --out-dir diagrams-sync-r88/out --repo-root --json` → gates: validate pass · deliver pass · check pass · browser-check pass，diagnostics 0
- 装产物后 `archify check docs/diagrams/ai-orz-voice-call.html --json` → ok=true；`docs/diagrams/*.json` 收据实测 **0**

**入口三处已同步**：`docs/diagrams/README.md`（voice-call 清单行 + 本节）、`docs/ARCHITECTURE.md`（导航行 + 图清单行）、`docs/index.html`（voice-call 卡片 desc + 一句视觉帧）。

**未做人眼视觉复核**：以上结论全部来自自动几何度量与门禁 exit code。

**既有腐坏登记**：20 张中多张 evidence `revision` 仍停在早前批（既有，非本批引入）；本轮刷的 voice-call revision = `cae61429` 在 feature 分支上（尚未合入 main，属预期）。

**降粒度说明**：先试过「新增组件 + 2 条边」的 r87 版本（20 组件 / 24 连线），门禁全绿但 advisory 明显劣化（resolvedCrossovers 0→5、maxBends 2→4、routesOverSuggestedBends 0→2）⇒ 按 SOP 4.4 降粒度：放弃新增组件与边，语义由卡片 + 视图承接（r88 版本几何逐项与基线相等）。
