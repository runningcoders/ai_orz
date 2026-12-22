---
kind: RAG 原子知识卡
name: 消息交互与SSE推送：MessageDomain delivery+management 双能力 + AgentLoopConsumer 循环驱动 +
  多渠道出站（飞书/Slack/Email/Webhook/微信）
category: 业务模块 / 消息系统
scope:
- src/service/domain/message/**
- src/service/domain/runtime/awakening.rs
- src/service/dal/message*.rs
- src/service/dal/lark/**
- src/service/dao/message_push.rs
- src/service/dao/lark/http.rs
- src/service/dao/lark/ws.rs
- src/service/dao/slack/http.rs
- src/service/dao/email/smtp.rs
- src/service/dao/webhook/http.rs
- src/service/dao/wechat/http.rs
- src/models/message.rs
- src/consumer/message.rs
- src/consumer/message_route_policy.rs
- src/pkg/collaboration_pressure/**
- src/consumer/agent_loop.rs
- src/middleware/sse.rs
- common/src/api/message*.rs
- common/src/enums/message.rs
- src/consumer/message_route_policy.rs
- src/pkg/policy/**
- migrations/*external_key*
source_files:
- 'src/service/domain/message/mod.rs#L1-L60 '
- src/service/domain/message/delivery.rs（2026-09-23 增量：delivery.rs 重构为完整发送子系统——9 个 send_* 变体覆盖 to_user/to_agent/to_both 三种接收方 + Agent/System 两种 from_role；SSE broadcast 自动选择接收方所在 project 的广播 channel；AOP publish 追加 call_site（handlers/consumer/domain self 三来源）；收件人角色⟷ID 一致性门闩——from_role=Agent 必须传 from_agent_id / from_role=User 必须传 from_user_id，交叉或缺失即 BadRequest）
- src/service/domain/message/management.rs#L1-L100 (MessageManagement：query_messages（分页）/
  list_threads（会话）/ mark_read（标记已读，HUD 未读橙光减 1） / delete_message（软删）)
- 'src/service/dao/message_push.rs '
- 'src/service/dao/lark/http.rs#L50-L120 '
- 'src/service/dao/slack/http.rs '
- 'src/dao/email/smtp.rs '
- 'src/service/dao/webhook/http.rs '
- 'src/consumer/message.rs#L1-L80 '
- src/consumer/message.rs#L337-L492
- 'src/consumer/agent_loop.rs#L1-L100 '
- 'src/middleware/sse.rs '
- docs/modules/04-对话与消息/A-设计/message_interaction_design.md
- docs/modules/02-Agent运行时/A-设计/agent_loop_engine_design.md
- docs/modules/04-对话与消息/A-设计/message_channel_design.md
- docs/modules/02-Agent运行时/B-落地方案/Agent 循环驱动引擎实施计划.md
- docs/modules/04-对话与消息/B-落地方案/聊天MVP.md
- docs/modules/04-对话与消息/B-落地方案/飞书P2P消息集成.md
- docs/modules/04-对话与消息/C-知识/消息系统.md
- docs/modules/04-对话与消息/C-知识/消息管理.md
- docs/modules/04-对话与消息/C-知识/实时推送.md
- docs/modules/04-对话与消息/C-知识/消息领域.md
- docs/modules/04-对话与消息/C-知识/多渠道消息系统.md
- 【平行卡 1】docs/modules/09-统计与监控/C-知识/Lark P2P WS 私信入站：身份凭证引用解析 + app_id 聚合 WS + open_id 自动映射 + LarkWsMetrics 健康指标/Lark P2P WS 私信入站：身份凭证引用解析 + app_id 聚合 WS + open_id 自动映射 + LarkWsMetrics 健康指标.md：身份凭证引用解析 + app_id 聚合 WS + open_id
  自动映射 + LarkWsMetrics 健康指标/Lark P2P WS 私信入站：身份凭证引用解析 + app_id 聚合 WS + open_id 自动映射
  + LarkWsMetrics 健康指标.md
- 【平行卡 2】docs/modules/10-异步基建(AOP)/C-知识/AOP 生产消费事件中心：纯框架零业务 + pkg/AOP 生产消费事件中心：纯框架零业务 + pkg.md：纯框架零业务 + pkg/aop/core 6 Trait + Registry
  全局单例 + 8 类业务消费者注册/AOP 生产消费事件中心：纯框架零业务 + pkg/aop/core 6 Trait + Registry 全局单例 + 8
  类业务消费者注册.md
- migrations/20260909000004_add_external_key_to_messages.sql (reply_to + external_key 字段 migration)
- src/models/message.rs (MessagePo reply_to + external_key + federation_contract)
- src/service/domain/runtime/awakening.rs (唤醒后注入 reply_to 上下文)
- src/service/dal/lark/impl.rs + src/service/dao/lark/http.rs (飞书 thread_id ↔ external_key 双向映射)
- 【平行卡 3】docs/modules/10-异步基建(AOP)/C-知识/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发.md：wake_gate_policy 策略化前置校验 +
  TaskEventConsumer 依赖就绪自动重发/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 +
  TaskEventConsumer 依赖就绪自动重发.md
- docs/modules/04-对话与消息/C-知识/消息系统.md
- docs/modules/04-对话与消息/C-知识/消息管理.md
- common/src/mention.rs（2026-09-13 修复：放开 @ 前缀判定 + 光标 UTF-16/字节单位错配修复）
- frontend/src/components/mention_picker.rs（2026-09-13 修复：@ mention picker 触发逻辑对齐后端协议）
- frontend/src/components/chat/message_bubble.rs（2026-09-13 增量：气泡接收方 chip + 旁听消息弱化样式）
- frontend/src/pages/message/chat.rs（2026-09-13 增量：默认会话哨兵 project_id — 区分「不过滤」与「只要默认会话」）
- src/consumer/message.rs（2026-09-15 重构：routes_to_system_fallback + resolve_profile_user_id + handle_agent_message 三路分发重构）
- src/consumer/scheduler.rs（2026-09-15 增量：CronTrigger 身份分层中继）
- src/consumer/task_event_consumer.rs（2026-09-15 增量：TaskEvent 身份分层中继 + enrich_org_from_project_user）
- src/consumer/mod.rs（2026-09-15 新增：enrich_org_from_project_user helper）
- src/pkg/request_context.rs（2026-09-15 新增：message_sender_id / message_sender_role）
- src/consumer/message_route_policy.rs#L40-L60（2026-09-18 新增；2026-11-05 硬墙改收口：NO_REPLY_SENTINEL + AutoReplyRoute 三态枚举 Peer/Discard/CloseChainAsNotify）
- src/consumer/message_route_policy.rs（2026-10-16 修复：NO_REPLY 哨兵提至 Or 组最前——保留字任何来源全等即 Discard；修复前用户身份中继的任务派发（from_role=User）会被 user_origin 短路成 Peer，把 "NO_REPLY" 原文发给用户，全库实证泄漏 29 条、25+ 条直达用户）
- src/consumer/message_route_policy.rs#L269-L360（`builtin.message_route.script` 的来源/任务类型规则，声明顺序即判定优先级；NO_REPLY 哨兵仍是 Rust 硬护栏，在脚本前判定）
- src/consumer/message_route_policy.rs#L260-L291（judge_static_reply_route 静态判定段零查库 + judge_chain_reply_route 协作压力脚本裁决段）
- src/pkg/policy/builtin.rs#L36-L67（2026-09-18 抽象化：impl_policy_delegate! 委托宏 + ThresholdPolicy 通用阈值策略 + FieldEqualsPolicy 字段全等策略）
- src/consumer/message.rs（2026-09-18 增量：handle_agent_message 接入两段式路由判定 + agent_reply_chain_depth 查库计链深度）
- common/src/enums/message.rs（2026-09-18 新增：MessageType::AgentNotify 知会类型，发送方声明无需回复）
- src/pkg/collaboration_pressure/mod.rs（2026-11-04 新增：协作压力组件——ChainPressure 累加器 / Novelty 回血枚举 / PressureConfig / PressureDecision / PressureSnapshot）
- src/pkg/collaboration_pressure/policy.rs（`builtin.collaboration_pressure.script` 四档规则：判据 + 动作 + 配套提示词 + 回血话术同处声明；阈值从 `collab.*` 事实读取）
- src/consumer/message_route_policy.rs（2026-11-04 变更：移除 MAX_AGENT_REPLY_CHAIN=5 与 OnceLock<ThresholdPolicy>，judge_chain_reply_route 改按 PressureAction 映射）
- src/consumer/message.rs（2026-11-04 变更：collect_chain_pressure 唤醒前观测 + 配套提示词注入 ThinkingOptions + 升级文案改为可续接）
- src/service/domain/runtime/types.rs / awakening.rs / legacy_awaken/nodes.rs（2026-11-04 新增，2026-11-05 改名：turn_guidance_lines 统一提示词注入口）
- src/models/prompt_builder.rs / src/service/dal/agent/builder/default.rs / flat.rs（2026-11-04 新增，2026-11-05 改名：set_turn_guidance_lines + 本轮指引（回复仲裁 + 协作压力）append-only 尾部独立区块，前缀缓存友好；FlatPromptBuilder 必须显式转发，否则 A2A/Codex 静默丢信号）
- common/src/config.rs / common/config/ai_orz.toml（2026-11-04 新增：[agent].collab_* 三个可配阈值）
- src/service/domain/message/delivery.rs#L1-L585（2026-09-23 重构：9 个 send_* 变体 + 收件人角色⟷ID 一致性门闩 + SSE channel 自动选择 + AOP call_site 三来源）
- src/consumer/message.rs（2026-09-23 增量：handle_agent_message 统一走新 delivery 变体 + 角色一致性门闩应用）
- src/handlers/finance/message/send_message.rs / send_message_to_agent.rs / search_messages.rs（2026-09-23 适配新 delivery API）
- 【子卡】docs/modules/04-对话与消息/C-知识/消息出站引用回复：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级/消息出站引用回复：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级.md：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级/消息出站引用回复：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级.md（2026-10 新增：出站引用回复 Level 2 子卡——飞书 reply 端点 / 话题内 reply_in_thread / 静默降级）

---

## §1 概述

**本卡角色**：用户↔Agent 消息交互、SSE 实时推送、多渠道出站的总知识卡。覆盖 MessageDomain 的 delivery（发送）/ management（查询管理）双能力、AgentLoopConsumer 完成投递后驱动 Agent 唤醒、MessagePushDao 作为出站统一入口分发到 5 类渠道（飞书卡片/Slack Block/Email SMTP/Webhook HMAC/微信客服）以及 SSE 中间件的广播机制。**定位：新增出站渠道、排查消息发了用户没收到、Agent 收到消息但没自动唤醒时读。**

> 📌 视角声明（AGENTS §2.1.3 Level 3 互补视角平行卡）：本卡与 [AOP 生产消费事件中心](docs/modules/10-异步基建(AOP)/C-知识/AOP 生产消费事件中心：纯框架零业务 + pkg/aop/core 6 Trait + Registry 全局单例 + 8 类业务消费者注册/AOP 生产消费事件中心：纯框架零业务 + pkg/aop/core 6 Trait + Registry 全局单例 + 8 类业务消费者注册.md) + [Lark P2P WS 私信入站](docs/modules/09-统计与监控/C-知识/Lark P2P WS 私信入站：身份凭证引用解析 + app_id 聚合 WS + open_id 自动映射 + LarkWsMetrics 健康指标/Lark P2P WS 私信入站：身份凭证引用解析 + app_id 聚合 WS + open_id 自动映射 + LarkWsMetrics 健康指标.md) + [唤醒前置门闩与依赖补发闭环](docs/modules/10-异步基建(AOP)/C-知识/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发/唤醒前置门闩与依赖补发闭环：wake_gate_policy 策略化前置校验 + TaskEventConsumer 依赖就绪自动重发.md) 构成「消息链路端到端」体系的框架层 / 渠道层 / 消费门控层互补视角；按 AGENTS §2.1.3 Level 3 保留平行卡。本卡讲「消息本身与投递」，**「为什么这条消息没唤醒 Agent」的前置门闩判据见唤醒门闩兄弟卡**。

- **发送 4 段原子链路**（MessageDelivery::send_message_to_user/agent，内部按序，出错整体回滚）：① 先写 `messages` 表（带 status=Pending）→ ② SSE push 当前在线的目标 user_id 浏览器（通过 middleware/sse.rs 的 BroadcastChannel：Arc<RwLock<HashMap<user_id, Vec<mpsc::Sender>>>>）→ ③ AOP publish message.created 事件 → ④ 返回 Message ID。失败回滚：写 DB 后 SSE/AOP 任一步失败都不回滚 DB（消息已经落了就不能丢），但是会 return 500 给调用方附带"投递警告"标记让前端显示「发送成功但渠道推送部分失败，对方稍后能在站内收到」。
- **SSE 中间件 + HUD 未读计数橙光**（middleware/sse.rs）：EventSource `GET /api/v1/sse/subscribe?token=JWT`；JWT 解析 user_id 后加入广播映射。事件格式 3 类：`event: message.created data: {message_id, from_id, content, thread_id, unread_count}`（unread_count 让前端所有页面右上角角标同步更新，不用再单独拉未读接口）；`event: message.read`（对方已读后自己的消息自动勾选）；`event: heartbeat data: pong` 15s 一帧防 Nginx 超时。断线重连时前端自动带 `Last-Event-ID` 头，服务端从 `message_seen_logs` 表拿用户上次最后看到的 ID → SELECT id > last-id 的 200 条补推。
- **多渠道出站分发中心**（dao/message_push.rs + consumer/message.rs）：AOP message.created → MessageConsumer 读取目标 `channel_subscriptions` 表（用户配置：lark、slack、email、webhook、wechat 订阅勾选）→ 对每个订阅渠道调 `MessagePushDao.push(ctx, kind, channel_target, payload)`；匹配 kind 路由：lark_p2p 调 LarkDao.push_interactive_card（Markdown→飞书卡片，附回复按钮，回 A2A 回调地址）、slack 调 SlackDao.push_message（Block Kit）、email 调 EmailDao.send（tera 模板渲染 lettre SMTP）、webhook 调 WebhookDao.push（HMAC-SHA256 签名 X-Signature + 3 次指数退避 5s/20s/60s）、wechat 调 WeChatDao.push（客服消息 access_token 2h 缓存）。每次 push 结果写 `message_delivery_attempts` 表（含 status、http_status、err_msg、latency_ms），方便前端「消息投递详情」面板查看。

**95a0b1bf 修复：统一回复通道 + from_role 三路分发**：`MessageConsumer.handle_agent_message` 在 awaken() 返回 raw_output 非空时，按入口消息的 `from_role` 自动生成回复——User 入口 → `delivery.send_to_user(reply_to=原消息.id, to_user_id=原消息.from_id)`；Agent 入口 → `delivery.send_to_agent(from_role=Agent, to_agent_id=原消息.from_id)`；System 入口 → 跳过（系统消息无对话对象）。从此 Agent 不需要自己调用 send_message 工具回复当前对话用户，Framework 层兜底，彻底解决"必须猜 to_user_id 才能结束任务"的心理陷阱。

**消息链与话题讨论区（external_key + reply_to）**：messages 表新增 reply_to（回复链）与 external_key（话题讨论区关联键）字段（migration `20260909000004_add_external_key_to_messages.sql`）。出站推送时 dao/lark/http.rs 把 external_key 自动翻译为飞书 thread_id（双向映射：入站 thread_id → external_key 存入表，出站 external_key → thread_id 发给飞书）。src/service/domain/runtime/awakening.rs 在唤醒（Awaken 单阶段执行；IntentAnalyze 为可选入口节点）完成后注入 reply_to 上下文到 Agent prompt，使 Agent 生成的回复自动挂在原消息下形成回复链。scheduler/consumer 三个生产端各加 1 行携带 reply_to 字段。

**默认会话哨兵 project_id + @ 修复 + 气泡 chip（2026-09-13 增量）**：
- **默认会话哨兵 project_id**：前端聊天页 `frontend/src/pages/message/chat.rs` 引入哨兵值区分两种查询语义——`project_id = None` 表示「不过滤，返回用户所有会话」；`project_id = Some(DEFAULT_SESSION_SENTINEL)` 表示「只返回默认会话的消息」。消除了旧代码中 `if project_id.is_none()` 二义性。
- **mention picker 修复**（`common/src/mention.rs` + `frontend/src/components/mention_picker.rs`）：① 放开 @ 触发的前缀判定——旧代码要求光标前紧接一个 `@` 才触发 picker，现改为允许 `@` 前有空格或行首；② 修正光标 UTF-16 vs 字节单位错配——Dioxus 前端 DOM selection range 用 UTF-16 code unit，Rust 字符串索引用字节，修复后 mention picker 光标定位不再偏移。
- **消息气泡 UI 增强**（`frontend/src/components/chat/message_bubble.rs`）：气泡头部新增接收方 chip（显示对话对象头像+名称）；旁听消息（非直接发给当前用户/Agent 的消息）应用弱化样式（opacity 0.6 + 灰色边框），视觉上区分"我是参与者"vs"我是旁听者"。

**默认会话按归属用户收窄（2026-11-29 增量）**：`list_messages` 检测到 `__default__` 哨兵时强制注入 `root_user_id = ctx.uid()`，DAO 层新增 `MessageQuery::root_user_id` 并下推 SQL（`push_query_filters`），`query` / `count` 同口径。于是「默认对话」由「无项目的全部消息」重新定义为**「与我相关的无项目消息」**（我发的 / 发给我的 / Agent 间但归属我的，见 `MessagePo::root_user_id`），同组织其他人的无项目消息不再混入；项目会话由 `project_id` 隔离、Agent 私聊按双向参与者收窄，均不受影响。

**气泡视角与四档配色（2026-11-29 增量）**：`frontend/src/utils/message.rs::BubbleTone` 把气泡视觉分四档 —— 我发的=亮橙红 primary（`Mine`，唯一彩色强调）/ 会话目标 Agent 发的=暗色近黑（`TargetAgent`，靠边框亮度突出；**不用 `primary`**——primary 专属于「我」，两条都用橙红会撞色）/ 系统提示=蓝（`System`）/ 其余 Agent 往来=暗灰+淡化+悬停回亮（`Other`）。视角**恒为当前用户**：我发的在右、其余在左，不再按「Role=User 恒在右」（那会让同组织别人发给同一 Agent 的消息伪装成我发的）。`target_agent_id`（默认对话=前台 Agent、项目=owner）只决定配色档位，不参与左右判定。左右与旁听、置顶 Agent、3s 状态轮询共用同一个 `target_agent_id` 来源，防止身份/状态错位。

**工作台 1v1 双向收窄（2026-11-29 增量）**：`ListMessagesRequest::participants`（逗号分隔 ID 列表）下推为 `from_id IN (...) AND to_id IN (...)`，工作台 AgentDetail 请求传「我,目标 Agent」，在 SQL 层就把「别人→Agent」「Agent→别人」「Agent 间横向派发」挡在响应之外（`test_query_participants_bidirectional_filter`）。SSE 推送仍走前端 `message_in_context` 严格双向过滤，与后端同口径。

**工作台 Global 纳入 1v1 私聊（2026-12-22 增量）**：Global（无上下文 = 与当前前台接待 Agent 的 1v1）一并纳入 1v1 私聊口径——`context_agent_filter(view, to_agent_id, reception_agent_id)` 在 Global 返回接待 Agent id、`request_project_scope(agent_only, project_id)` 在 1v1 时返回 `None`（跨所有项目上下文拉取，退出上下文后历史消息不再消失）、`private_chat_participants` 扩到 `Global | AgentDetail`；首屏 / 上拉 / 轮询 / SSE 四条链路统一走同一口径；`last_chat_ctx` 由三元组变四元组（加 `reception_agent_id`）。项目 / 任务会话仍按 `project_id` 收敛、不按人收窄。

**2026-09-15 增量（commits 5ac0a99b + 440624b2）**：消息消费者重构 **三路分发规则**——原来的 User/Agent/System 三路 match 收敛为两个判定函数：`routes_to_system_fallback` 判定「是否无对等回复对象」（System 来源 + Agent 自触发 from==to 都走兜底）+ `resolve_profile_user_id` 推导用户画像（User 消息用发送者本人，后台唤醒回退到任务/项目的 root_user_id）。**Cron 触发器身份分层中继**——`CronTriggerConsumer` 和 `TaskEventConsumer` 原来统一 from_role=System，现在改为「按被触达事项的归属选身份」：项目归属用户非空时以 User 身份中继 Agent Final 自然回到用户，也不会自唤醒。新增 `consumer::enrich_org_from_project_user` 补齐组织上下文（系统触发 ctx 无组织绑定时从 root_user_id 查 UserPo.organization_id）。RequestContext 新增 `message_sender_id()` / `message_sender_role()` 专供消息发送使用（后台唤醒场景 caller_type=System 但执行者是被唤醒 Agent，必须把 agent_id 写进 from_id）。

**440624b2 修复：System 兜底 Final 按类型白名单投递 + 正文与投递对齐**：原来 `consumer/message.rs` System 分支无脑丢弃 Agent Final（后台唤醒没有来源方，里程碑/阻塞/项目收口会静默消失）。新增 `should_deliver_system_final` 白名单：TaskAssignment / TaskDispatchNotification 投递，排除 ProjectFollowupNotification（每小时巡检噪音）。同时 `domain/message/builder.rs` 补「正文与投递一致」断言——dispatch 消息说"系统自动送达"、followup 消息说"必须 send_message 主动上报"，两者语义不能反。

**防乒乓路由 + 策略引擎抽象化（2026-09-18 增量，commit bba278d6）**：A↔B Agent 互发自动回复可能形成无限乒乓——每条回复的 reply_to_id 都指向触发它的消息，链随往返单调递增。收敛到 `src/consumer/message_route_policy.rs` 的 **两段式回发路由判定**：② `judge_static_reply_route` 静态段（零查库）按 `builtin.message_route.script` 的声明序判定来源/任务类型规则——`user_origin` → Peer（用户身份中继后 Final 自然回到该用户）、`system_origin` → Discard（系统消息无对等回复对象）、`self_trigger` → Discard（from==to 自触发防自唤醒循环）、`agent_notify` → Discard（MessageType::AgentNotify 知会消息，发送方声明无需回复）；2026-12-08 起规则全部在脚本里，新增场景改脚本即可。NO_REPLY 哨兵是 **Rust 硬护栏、恒先于脚本判定**（2026-10-16 修复）：Agent 判断「后续工作与来源方无关」时让 Final 恰好输出 `NO_REPLY`，Framework trim 后全等匹配即 Discard；保留字任何来源均不投递——任务派发经用户身份中继后 from_role=User，修复前会被 user_origin 短路成 Peer，把 "NO_REPLY" 原文发给用户（全库实证泄漏 29 条、25+ 条直达用户）。静态段返回 `None` 表示「跨 Agent 对等回复候选」。② `judge_chain_reply_route` 机械段——consumer 沿 `reply_to_id` 回溯收集 `ChainHop`，由 `builtin.collaboration_pressure.script` 按四档裁决；`Escalate` 映射为 `CloseChainAsNotify`（Final 作为知会送达来源方后终止链条），其余 → Peer。路由三态 `AutoReplyRoute { Peer, Discard{reason}, CloseChainAsNotify{reason} }`。通用 `ThresholdPolicy` / `FieldEqualsPolicy` 仍保留供 Rust 侧策略组合，但消息路由与压力档位不再用它们承载。

**协作压力组件化（2026-11-04 增量）**：把「链深度 ≥5 一刀切」换成**慢性红线 + 新信息回血**。新增 `pkg/collaboration_pressure/`（零 I/O、不认识 Message，调用方只把领域对象翻译成 `ChainHop { from_agent, novelty }`）：每跳累积 `fatigue`，`Novelty::ToolResult` / `NewParticipant` / `ExternalInput` 回血并**重置连续窗口 `window_depth`**，绝对 `depth` 单调递增仅用于展示——只降疲劳度不重置窗口的话，深度仍会单调触顶，「有新鲜感就允许继续聊」就落空。`builtin.collaboration_pressure.script` 按优先级声明四档（fatigue 触顶 / 窗口触顶 / 施压 / 回血），**判据、行为动作、配套提示词、回血话术同处脚本**，脚本按声明序返回首个命中即档位；阈值从 `collab.*` 事实读取，改脚本 / 改配置立即生效（旧 `OnceLock<ThresholdPolicy>` 固化已移除）。consumer 在 awaken **之前** 观测链（预筛与静态规则同源，用户对话零额外 DB 读；`MAX_CHAIN_TRAVERSAL=32` 防异常长链），把 `decision.prompt_lines()` 经 `ThinkingOptions.turn_guidance_lines` → `PromptBuilder.set_turn_guidance_lines` 渲染为 User 消息末尾的**本轮指引 append-only 独立区块**（回复仲裁行在前、压力行在后；当前消息/尾插输入/技能提醒之后、收尾指令之前），让本轮 Agent 看到链深/疲劳度/档位并主动收敛；**不并入【资源上下文】列表项、不进 System、不进消息正文**，压力值每轮变化但插入点之前的前缀逐字节不变，System + tools 作为跨唤醒唯一可复用前缀完全静态，两阶段共用 `fill_prompt_base` 保证 I1/I2；`resolve_auto_reply_route` 退化为纯函数，仅 Exhausted → CloseChainAsNotify，其余 Peer。升级文案改为「已暂停 + 回复补充新信息可重置窗口续接」。系统阈值 `[agent].collab_soft_fatigue=36` / `collab_hard_fatigue=100` / `collab_hard_window_depth=8` 可配。设计依据：docs/modules/04-对话与消息/A-设计/collaboration_pressure_design.md。

---

## §2 关键文件与职责表

| 文件 | 角色 | 内容摘要 | 源码锚点 |
|------|------|---------|---------|
| domain/message/mod.rs MessageDomain trait | Message 域总 trait | pub use 两个子 trait：MessageDelivery（出站写+SSE+AOP）+ MessageManagement（分页查询/thread聚合/标记已读/软删） | `:L1-L60` |
| domain/message/delivery.rs MessageDelivery impl | 发送核心（9 变体重构） | 2026-09-23 重构为完整发送子系统：`send_to_user` / `send_to_agent` / `send_both` + Agent/System 双 from_role 参数 × 3 接收方 = 9 个变体；统一走落库→SSE broadcast→AOP publish 链路；SSE 自动选接收方 project 的 channel；AOP 追加 call_site（handlers/consumer/domain self）；收件人角色⟷ID 一致性门闩（Agent from 必带 agent_id / User from 必带 user_id，交叉或缺失即 BadRequest） | `:L1-L585` |
| domain/message/management.rs MessageManagement impl | 消息管理 | query_messages（Query 结构体：thread_id/sender_id/time_range/pagination）；list_threads（每个 thread 最新 1 条 + 未读计数）；mark_read；delete_message(status=0 软删) | `:L1-L100` |
| dao/message_push.rs MessagePushDao 出站分发 | 5 渠道统一入口 | match kind 字符串→对应外部 DAO 方法；统一返回 DeliveryAttempt；错误捕获转换，不 panic 影响 consumer | 见 trait 定义 |
| dao/lark/http.rs 飞书卡片出站 | LarkDao | push_interactive_card：user_id↔open_id 映射表查 → Markdown→飞书卡片 header+elements 转换 + 回复按钮 (open url 跳回本系统 /message/:id) | `:L50-L120` |
| dao/webhook/http.rs Webhook 出站 HMAC | WebhookDao | 签名 sign=HMAC_SHA256(timestamp + body, secret_hex).to_hex()；Header 带 X-Timestamp（毫秒）+ X-Signature；超时 10s；失败 3 次退避 5/20/60s | 见 webhook.rs |
| models/message.rs MessagePo | 消息实体 | reply_to（回复链，可空，指向同 messages 表） + external_key（话题讨论区关联键，用于跨渠道映射线程） + federation_contract 字段 | 见 src/models/message.rs |
| awakening.rs Runtime 唤醒（Awaken 单阶段；IntentAnalyze 可选） | 注入 reply_to 上下文 | Awaken 完成后，把入口消息的 reply_to 注入 Agent prompt，使 Agent 回复自动挂链 | 见 src/service/domain/runtime/awakening.rs |
| dal/lark/impl.rs + dao/lark/http.rs 飞书双向映射 | external_key ↔ thread_id | 入站：飞书 thread_id → 存 messages.external_key；出站：external_key → 翻译为飞书 thread_id 发送（缺失映射降级为单条消息） | 见 src/service/dao/lark/http.rs |
| domain/message/mod.rs MessageDomain 扩展 | 回复链能力 | MessageDelivery send_* 新增 reply_to + external_key 参数；落库时带链；SSE 事件 payload 追加 reply_to | 见 src/service/domain/message/mod.rs |
| consumer/message.rs MessageConsumer | AOP 消费消息 + Agent 回复三路分发 | Sync ConsumeMode；message.created → 拉 channel_subscriptions → 循环 push；**handle_agent_message 三路分发**（2026-09-23 增量：统一走 delivery.send_to_user/send_to_agent + 收件人角色⟷ID 一致性门闩——from_role=Agent 必传 from_agent_id / 落 to_role=Agent 投递 / from_role=User 必传 from_user_id / 落 to_role=User 投递；杜绝"Agent from_role 传 User to_id"导致 All delivery channels failed 死信；Agent neural 工具可达性：确保 Agent 自动回复链路能触达 send_message 工具） + 既有 2026-09-15 重构 `routes_to_system_fallback` / `resolve_profile_user_id` | `:L1-L80` |
| consumer/agent_loop.rs AgentLoopConsumer | AOP 消费消息 | MessageConsumer 之后的同级消费者（注册顺序在后）；message.to_id 是 agent_id → BusyGuard 查 state；Idle=AOP publish agent.wake 事件触发唤醒（Awaken 单阶段）；Busy/Resting=把事件挂 agent.pending_message Vec，下次唤醒一次性消费 | `:L1-L100` |
| middleware/sse.rs SSE 广播中间件 | Axum 订阅 | BroadcastChannel: Arc<RwLock HashMap<user_id, Vec<mpsc::Sender<Event>>>>；new_user 注册 handler；heartbeat 15s tokio spawn 独立 loop；last_event_id 补发查询 | 见 sse.rs |
| consumer/scheduler.rs CronTriggerConsumer | Cron 定时触发器 | 身份分层中继（2026-09-15 增量）：原来统一 from_role=System，现在按被触达事项归属选身份——项目有 root_user_id 时 from_role=User / from_id=root_user_id（Agent Final 自然回到用户），A2A 项目无归属时才落 System | 见 src/consumer/scheduler.rs |
| consumer/task_event_consumer.rs TaskEventConsumer | 任务事件触发器 | 与 CronTrigger 同样的身份分层中继逻辑 + `consumer::enrich_org_from_project_user` 补齐系统触发 ctx 的组织上下文 | 见 src/consumer/task_event_consumer.rs |
| consumer/mod.rs | Consumer 公共 helper | `enrich_org_from_project_user(ctx, root_user_id)` 从项目归属用户补齐 ctx 组织上下文（系统触发链路 ctx 无组织绑定时，从 root_user_id 查 UserPo.organization_id 注入） | 见 src/consumer/mod.rs |
| pkg/request_context.rs RequestContext | 请求上下文扩展 | 新增 `message_sender_id()` / `message_sender_role()`（2026-09-15）专供消息发送——后台唤醒场景 caller_type=System 但执行者是被唤醒 Agent，必须把 agent_id 写进 from_id；原 `caller_id_or_system()` 改仅用于审计字段 | 见 src/pkg/request_context.rs |
| consumer/message_route_policy.rs 回发路由策略 | 防乒乓两段判定（2026-09-18；2026-10-16 修复哨兵优先级；2026-11-04 压力组件化；2026-12-08 脚本化） | `judge_static_reply_route`（Rust 先判 NO_REPLY 哨兵：任何来源归一化全等即 Discard；其余来源/任务类型规则在 `builtin.message_route.script`，零查库，返回 None = 跨 Agent 对等候选）+ `judge_chain_reply_route(&ChainPressure)`（委托 `builtin.collaboration_pressure.script` 四档裁决，仅 `PressureAction::Escalate` → `CloseChainAsNotify`，其余 Peer）；`AutoReplyRoute { Peer, Discard{reason}, CloseChainAsNotify{reason} }` | `:L269-L360` |
| pkg/collaboration_pressure/ 协作压力组件 | 可复用的链深度 + 疲劳度观测与裁决（2026-11-04；2026-12-08 脚本化） | `ChainPressure` 累加器（depth / window_depth / fatigue + Novelty 回血）、`builtin.collaboration_pressure.script` 四档规则（判据 / 动作 / 提示词 / 回血话术同处）、`PressureDecision.prompt_lines()` 配套提示词、`PressureSnapshot` 可序列化可打印；阈值 `[agent].collab_*` 可配 | 见 src/pkg/collaboration_pressure/mod.rs 与 policy.rs |
| pkg/policy/builtin_scripts.rs + script_registry.rs 策略脚本 | 内部策略判定的唯一代码副本 + 进程注册表（2026-12-08） | 6 份脚本统一 `builtin.` 前缀；`policy_sets`（`kind='script'`）为唯一权威，启动补缺失 / 升级未手改的系统脚本，save / disable 后全量重载；引擎按名取用，无静态规则表兜底 | 见 src/pkg/policy/builtin_scripts.rs / script_registry.rs |
| pkg/policy/builtin.rs 策略引擎通用抽象 | ThresholdPolicy / FieldEqualsPolicy（2026-09-18） | 通用阈值策略（metric ≥ threshold 即触发）+ 字段全等策略；8 内置策略中 5 个收敛为薄包装（Timeout/ContextOverflow/TokenBudget/ConsecutiveLlmErrors/FinalAnswer），`impl_policy_delegate!` 宏转发保留原类型名与 new 签名，调用点零改动；保留专用：MaxRounds（双键）/ UserCancel（AtomicBool 状态源）/ NoProgress（多键聚合） | `:L36-L67` |
| 【Level 2 子卡】消息出站引用回复 | `docs/modules/04-对话与消息/C-知识/消息出站引用回复：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级/消息出站引用回复：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级.md：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级/消息出站引用回复：thread_id 继承 + ReplyTarget 反查父消息 + 飞书 reply 端点 + 静默降级.md` | 出站引用回复细视角（飞书 reply 端点 / 话题内 `reply_in_thread` / 静默降级）；总卡负责多渠道出站全貌，子卡聚焦引用回复语义——修 `delivery.rs` / `message_channel.rs` / `dao/lark` 出站语义时同读 | 见子卡 |

**章节来源**
- [message/delivery.rs:L1-L150](src/service/domain/message/delivery.rs#L1-L150)
- [consumer/message.rs:L1-L80](src/consumer/message.rs#L1-L80)
- [middleware/sse.rs](src/middleware/sse_headers.rs)

---

## §3 用户消息到 Agent 执行完整链路

```
用户在聊天页输入消息 → POST /api/v1/messages
  ↓ Handler: 校验权限(项目成员/直接好友) → 构造 SendMessageCommand
  ↓ MessageDomain.send_message_to_user / to_agent:
    [1] MessageDal.create(ctx, message) → 落 messages 表 status=Pending
    [2] SseBroadcast.send(user_id, Event::message_created(unread_count))
          → 当前浏览器开 EventSource 的所有标签页收到实时消息
          → 页面顶部 HUD 角标 +1（橙光光晕）
    [3] aop::publish(MessageCreatedEvent { message_id, from_id, to_kind })
  ↓ 返回 201 Created { message_id, sse_warn: bool }

AOP 事件被两个消费者按注册顺序依次消费：
[Consumer 1: MessageConsumer (Sync)]
  → channel_subscriptions 表查接收方用户勾选的渠道
  → 订阅 lark → LarkDao.push_interactive_card → 打开飞书就能看到卡片
  → 订阅 email → EmailDao.send → 收邮件通知
  → 订阅 webhook → WebhookDao.push → 第三方系统收到回调
  → 每条写 message_delivery_attempts (status + latency)
[Consumer 2: AgentLoopConsumer (Sync)]
  → 如果 message.to 是 Agent（agent_id）：
     → BusyGuard.try_acquire(state)
        Idle → AOP publish(AgentWakeEvent) → Runtime 唤醒（Awaken 单阶段）
                → 唤醒时读取 agent.pending_messages（Busy 期间缓存的消息）
        Busy → 把此消息 push 进 agent.pending_messages Vec（下次唤醒处理）
        Resting → 不唤醒（resting 期间让 agent_rest 沉淀记忆完成再响应）

Runtime 唤醒 Agent → Phase1 IntentAnalyze 解析用户意图 → Phase2 Awaken 执行 → 工具调用 → 生成回复消息
  → 回复消息走同一条 MessageDelivery 链路（落库+SSE）→ 浏览器实时看到回复
```

---

## §4 硬约束与回归红线（20 条）

1. **MessageDelivery.send_message_* 永不 panic**：内部 DAO/SSE/AOP 任何一步出错都用 `?` 捕获并转换为 DomainError；对调用方返回 500 时 message_id 仍然是 Some（因为已经落库），前端不会出现"找不到消息"的 404。
2. **SSE 广播失败不回滚消息**：消息落库=用户最终会看到（刷新页面能查到），SSE 只是加速实时性；SSE 失败时返回 sse_warn=true 让前端弹 toast「实时推送失败，刷新查看」，绝不回滚 status=Pending 的消息行。
3. **AgentLoopConsumer Busy 时消息不丢（Vec 缓存）**：Agent 在 Busy 状态时新消息绝不丢，append 到 pending_messages；下次被唤醒时先 `std::mem::take(&mut agent.pending_messages)` 一次性全注入 Prompt，保证上下文完整；panic 时 Vec 在 Arc Mutex 中不丢数据。
4. **Webhook 签名校验 X-Timestamp 窗口 5 分钟**：Webhook 接收方验证 X-Timestamp 与本地时钟差 < 5min 才验签名；防止重放攻击；服务端 push 前生成时间戳 ms 精度。
5. **飞书 open_id 映射查不到直接跳过 + warn**：message_push 时若用户没绑定 Lark open_id，Lark 推送返回 SKIPPED 状态（不影响其他渠道推送）；message_delivery_attempts.status=Skipped 原因列 "no lark binding"。
6. **邮件正文不塞原始消息**：邮件只塞「预览摘要 200 字 + 查看完整消息 URL」，防止 Markdown 里有敏感信息被邮件服务商扫描；消息正文必须登录系统查看。
7. **消息软删 = status=0 且前端过滤**：delete 接口只改 status=0；所有 query/list 接口默认 WHERE status != 0（common pagination 规范 §软删除约定）；前端不展示已删消息，只有管理员专用 query_all（带 include_deleted）才可以看到。
8. **出站 external_key 存在则飞书/微信/Slack 自动映射线程 ID**：dao/lark/http.rs 等出站 DAO 必须先把 external_key 翻译为渠道线程 ID；缺失映射时降级为单条消息发送（不下沉到 thread 讨论区），同时打 log_warn 记录。
9. **唤醒注入 reply_to 必须同 project**：awakening.rs 注入 reply_to 上下文前，必须校验 reply_to 指向的消息与当前入口消息属于同一 project；跨 project 引用必须返回 400 拒绝，防止 Agent 在 A 项目回复中挂 B 项目的消息链。
10. **System 兜底分支判定必须收敛在 routes_to_system_fallback 单一扩展点**：新增"消息来源无对等回复对象"的场景（如 Agent 自触发 from==to、新的触发器类型），只改这个函数，不动 handle_agent_message 里的分发逻辑结构。禁止绕过 routes_to_system_fallback 直接在 handle_agent_message 里加新的 match 分支。
11. **触发器身份必须按归属中继，禁止统一 from_role=System**：CronTriggerConsumer 和 TaskEventConsumer 构造入口消息时，项目有 root_user_id 必须设 from_role=User / from_id=root_user_id（Agent Final 自然回到用户，也不会触发 Agent 自唤醒循环）；只有 A2A 项目无归属用户时才万不得已落 System（Final 自然丢弃）。违反此条会导致用户侧看到"来自 system 的消息"且渠道通知无人可投递。
12. **System 分支 Final 投递必须走 `should_deliver_system_final` 白名单**：后台唤醒（dispatch / followup / 巡检）没有来源方，Agent Final 曾被 System 分支整体丢弃——里程碑/阻塞/项目收口会静默消失。白名单：TaskAssignment / TaskDispatchNotification 投递到任务/项目归属用户；**禁止自动投递 ProjectFollowupNotification**（每小时定时，"无异常"收尾变周期性噪音，确有结论时由 Agent 按技能要求 send_message 主动上报）。新增投递类型必须在此函数加条件，**禁止绕开它直接在 match System 分支写投递**。
13. **MessageBuilder 正文与投递语义必须对齐**：系统 dispatch 消息正文声明"系统已自动送达"→ Agent 不能再调用 send_message（会重复）；followup 消息正文声明"需要 Agent send_message 主动上报"→ Agent 必须调用。`domain/message/builder.rs` 补断言钉住这条约束——若两者反了，投递行为与正文描述矛盾，用户体验炸。
14. **Agent Final 自动回发必须过 message_route_policy 两段判定，禁止绕过**（2026-09-18 新增；2026-11-04 更新；2026-12-08 脚本化）：`handle_agent_message` 回发 Final 前必须先 `judge_static_reply_route`（Rust 哨兵硬护栏 + `builtin.message_route.script` 静态零查库），返回 None（跨 Agent 对等候选）再走 `judge_chain_reply_route(&ChainPressure)`（`builtin.collaboration_pressure.script` 裁决，取代原链深 ≥5 机械兜底）。禁止在 consumer 里凭 from_role 手写回发分支，也禁止另写一套压力判断——静态脚本与压力脚本是各自的单一扩展点。
15. **新增「无对等回复对象」场景只准在 `builtin.message_route.script` 加一条分支**（2026-09-18 新增；2026-12-08 脚本化）：声明顺序即判定优先级（user_origin 声明在前拦下用户来源，agent_notify 才不会误伤用户对话主干）；新增分支必须写明命中产出（peer / discard / deliver_root 是路由语义，与引擎的 Deny/Confirm/Audit 是两套语义，脚本直接携带 route），并同步补 `static_route_*` 测试。**禁止**新增 Rust 常量规则表或另起一套路由判断。
16. **Rust 侧仍需组合的阈值/等值类策略必须复用 ThresholdPolicy / FieldEqualsPolicy 通用抽象**（2026-09-18 新增；2026-12-08 限定范围）：禁止为每个阈值场景复制一份 Policy impl——内置策略已收敛为薄包装（`impl_policy_delegate!` 转发，保留原类型名与 new 签名）；只有判定形态确实不同（MaxRoundsPolicy 双键 / UserCancelPolicy AtomicBool 状态源 / NoProgressPolicy 多键聚合）才允许独立实现。⚠️ 消息路由与协作压力已改由脚本承载，不在本条约束范围。NO_REPLY 哨兵仅 trim 后全等匹配，禁止改成 includes 子串匹配（会误伤恰好包含该词的正常正文）；哨兵由 Rust 恒先于脚本判定（2026-10-16）：保留字优先级高于一切来源角色规则——任务派发经用户身份中继后 from_role=User，来源规则先命中会把 "NO_REPLY" 原文发给用户。
17. **协作压力档位只准在 `builtin.collaboration_pressure.script` 改一个分支，动作与配套提示词必须同处声明**（2026-11-04 新增；2026-11-05 补充；2026-12-08 脚本化）：回血机制存在，改动作不改 `prompt_hint` / `recovery_hint` 会让模型看到与真实行为矛盾的话术；护栏 `every_hit_binds_action_and_prompt_to_the_same_rule` 钉住这条。**回血必须重置 `window_depth`**，只降 `fatigue` 不重置窗口等于没有新鲜感（`fresh_input_lets_chain_outlive_hard_window` + `chain_route_escalates_at_pressure_wall_but_recovery_keeps_peer` 双护栏）。阈值必须从 `collab.*` 事实注入，禁止写死在 Rust 分支或静态规则对象里。**回溯序列（新→旧）禁止直接 `observe`**：回血清零窗口是有方向的运算，倒序会把回血点之前的老跳算成当前窗口，回血点在链头时硬墙会被整段绕过；必须走组件 `observe_backward_chain` 归一化为时间正序，链断点不入链（2026-11-05 审核实证；护栏 `backward_chain_observation_is_normalized_to_chronological_order` / `normalization_keeps_the_hard_wall_after_an_early_recovery`）。`PressureConfig::sanitized()` 必须让 `max_fatigue` 跟随 `hard_fatigue`，否则放宽硬阈值会被静默整份回退。**能力边界**：`Novelty::DistinctContent` 是组件预留枚举、消息链路未产出，当前疲劳度是「每跳 +12 + 结构化新信息回血」的代理量，不是正文信息量打分。
18. **压力观测必须在 awaken 之前完成，提示词只准 append-only 收尾，且不得污染消息正文**（2026-11-04 新增；同日修订）：`decision.prompt_lines()` 只能经 `ThinkingOptions.turn_guidance_lines` → `PromptBuilder.set_turn_guidance_lines` 渲染为 User 消息末尾的 append-only 独立区块（与回复仲裁行同区块，仲裁在前、压力在后；Phase 2 执行段同源再挂一次）。**禁止前移到【消息链上下文】/【资源上下文】等稳定区块之前、禁止并入资源列表项、禁止进 System**——prefix cache 从请求首字节逐字节匹配，压力值每轮变化，前移会作废其后全部内容；System + tools 是跨唤醒唯一可复用前缀，必须完全静态。两阶段共用 `fill_prompt_base`（`analyze_opts = options.clone()` 携带同一份压力行）保证 I1/I2；护栏 `guidance_block_is_append_only_and_preserves_stable_prefix` / `guidance_lines_keep_intent_prefix_identical` / `forwards_turn_guidance_lines_into_flat_prompt`（FlatPromptBuilder 不转发会吞信号）。禁止把信号拼进 `content`（会污染 FTS / trace / 用户可见内容），也禁止改成 SSE / 前端字段（一期不做）。查库失败 / 断链一律放行 Peer，禁止改成 Err / nack 触发重投雪崩；收口仍走 `Ok(())` ack 终结但必须给归属用户可见的通知，禁止静默结束。
19. **是否回复由 Agent 自决，Final 是唯一权威，禁止用「本轮是否发过消息」反推**（2026-11-05 新增）：`ReplyObligation`（Expected / NotifyOnly）只按入口消息语义分类，经 `turn_guidance_lines` 注入提示词并在有指引时把收尾语改为 `请输出本轮结果（无需回复时只输出 NO_REPLY）：`；`classify_reply_decision` 是 Final 形态的唯一解析入口（复用哨兵封闭词表，归一化全等）。**禁止**新增 `replied_to_sender` 这类副作用推断规则：发过消息 ≠ 已答复（进度同步 + 欠完整答复），且查不到「发给别人 / 投递失败 / 任务派发」，还会让 Agent 的显式选择失效、把小脑将来的证据口径分裂成两套。提示词承诺与路由行为必须成对修改（护栏 `reply_protocol_prompt_states_both_forms` / `notify_obligation_prompt_points_to_explicit_send` / `reply_decision_only_fails_closed_on_sentinel`）。无指引的用户对话收尾语必须逐字节保持 `请回复：`（`reply_tail_stays_unchanged_without_guidance`），Phase 2 执行段必须看到同一份指引（`execution_segment_carries_turn_guidance_and_reply_tail`）。
20. **硬墙不丢信息：Exhausted 必须收口为知会，禁止「直接停」也禁止「照常回发」**（2026-11-05 新增）：`PressureAction::Escalate` 在路由侧只准映射为 `AutoReplyRoute::CloseChainAsNotify`——consumer 用 `MessageType::AgentNotify` 把 Final 投给来源方（最后一轮信息完整送达），再给归属用户一条「已收口」通知。**禁止**改回「Discard + 只通知用户」（结论凭空消失，对端永远等不到）或「Peer」（把乒乓反向推高一跳）。接收侧必须能看到收口事实：知会消息也做一次链观测（**只观测、不施压**），命中 Exhausted 时追加 `chain_closed_prompt_lines()`（疲劳度事实 + 「默认 NO_REPLY / 要推进就自己开新链」）。⚠️ **知会必须同时是回溯边界**（`MessageConsumer::is_chain_boundary`）：否则对端主动开新链的第一跳会顺着 `reply_to_id` 穿过那条知会、继承旧链疲劳度，立刻再撞墙，「换个新链继续」变成一句空话（护栏 `notify_is_a_chain_boundary_so_reopened_chain_starts_fresh`）。硬墙文案必须写明「Final 仍会作为知会送达」，不得残留「暂停 / 不回发」旧口径（护栏 `exhausted_stage_prompt_matches_chain_close_behavior` / `chain_closed_prompt_carries_fatigue_and_reopen_guidance`）。收口提示词的数值只准「实际值 + 硬阈值」并列表述，**禁止 `当前/阈值` 比例**——知会本身也是一跳，接收方必然多一跳（窗口 9 对阈值 8、疲劳度 108 对阈值 100），比例写法会渲染成「9/8」这种超过上限的数字（护栏 `chain_closed_prompt_renders_overflow_as_value_plus_threshold`）。
