# 项目有群：绑的是群，不是 bot

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html)

项目里几个 Agent 分工协作，人想在群里看它们说话，不是一条条翻站内消息。做法是给项目认领一个外部 IM 群：**项目绑定的是群会话，不是某个 bot 渠道**。

绑定落在 `message_channel_conversations.project_id` 上。入站「会话绑定优先、渠道 `scope_project` 兜底」定项目归属，出站先看有没有来源群、再看项目绑定群，Agent↔Agent 的 Final 回发在 `send_to_agent` 里统一镜像一份到群里。站内消息始终是事实源。

## 为什么绑的是群，不是 bot

一条渠道就是一个飞书机器人应用：一个 app、一个 bot。这个 Agent 在 A 项目、B 项目干的活，回答都从它发出去。把 `scope_project` 绑在渠道上，等于让一个 bot 只服务一个项目：绑死 A，B 项目的群就收不到这个 Agent 的消息；不绑，A 项目的群又不知道往哪发。

渠道是「身份」（这个 bot 是谁），群是「场所」（在哪儿说）。项目要的是场所。

会话表 `message_channel_conversations` 本来就是群的档案（应用 + 租户 + 会话 → 命中哪个渠道），只缺一列「这个群属于哪个项目」。

## 会话表加三列，不建新表

```sql
ALTER TABLE message_channel_conversations ADD COLUMN project_id TEXT;
ALTER TABLE message_channel_conversations ADD COLUMN chat_type TEXT NOT NULL DEFAULT '';
ALTER TABLE message_channel_conversations ADD COLUMN display_name TEXT;
CREATE INDEX IF NOT EXISTS idx_mcc_project ON message_channel_conversations (project_id);
```

- `project_id`：项目 ↔ 群会话的绑定，`NULL` = 未绑定。
- `chat_type`：`p2p` / `group`，**项目只认群**。存量会话是空串，靠下一次入站事件的真实类型自愈（`set_chat_type_if_empty`，只在空值时写）。不从 `chat_id` 前缀猜：飞书的私聊 `chat_id` 也是 `oc_` 开头。
- `display_name`：群名 / 用户备注。首次绑群时 best-effort 拉一次平台群名（`GET /im/v1/chats/{chat_id}`，需要 `im:chat:readonly`），拉不到就留空，不阻断入站。

不另起一张绑定表：会话记录是在「有消息真的从这个群进来」时才写一条，所以每条会话记录本身就证明这个群是活会话（有人在用、能路由到某个渠道）。约束天然成立。

## 入站：会话绑定优先，渠道兜底

```rust
let binding = conversation_dao.find_binding(ctx, Lark, app_id, tenant_key, chat_id).await;
let project_id = resolve_project_id(
    binding.and_then(|b| b.project_id),
    channel.po.scope_project.clone(),
);
```

- 会话绑了项目就用它，同群后续所有入站消息都归这个项目。
- 没绑就回退渠道的 `scope_project`（渠道级范围），两边都空则为 `None`。
- 查绑定失败只 `log_warn`、回退兜底，不阻断消息处理。
- **两边都空时再看同群其它渠道的绑定**（跨渠道唯一值，L3）：按 `chat_id` 查同租户、同组织的其它渠道绑定（`query_by_chat_id(ctx, chat_id, Lark, tenant_key, channel.po.org_id)`，JOIN 渠道表恒滤 `status = Active`），非空 `project_id` 去重后**恰好 1 个才采信**，≥2 个不同就 `log_warn` 放弃、0 个不填、查询失败也不填（不阻断入站）。本渠道（L1 会话绑定 / L2 `scope_project`）命中时根本不查 L3。**只读派生、不回写 `project_id`**。

微信 / 邮件入站没有会话绑定这一步，仍按渠道的 `scope_project` 归项目。

## 入站身份：谁能发、以谁的名义

入站要回答两件事：这条消息该由哪个渠道接（路由），以及**以谁的身份**进站（`from_id`，它决定消息的 `root_user_id`，也就是 Agent 后面调工具时用谁的凭据）。

- **路由**：会话绑定优先（应用 + 租户 + 会话 → 已绑的渠道）；没绑时候选是「发送者专属渠道」→「同 app 的通用渠道」。都找不到就丢弃。
- **身份（三级，2026-12-26 起）**：① 该 `(app, 租户, chat_id)` 的**会话绑定行** `user_id` 非空 → 就用它（「私聊绑用户」：p2p 会话 ↔ 用户，会话优先覆盖）；② 否则 `(app_id, sender open_id)` 能命中专属渠道 → `from_id` 是这个渠道的归属者（就是这位飞书用户）；③ 否则 `from_id` 回退到路由渠道的归属者（渠道创建者那个用户）。
- **专属渠道门禁**：路由落到的渠道配了 `lark_open_id` 且不等于 `sender_open_id` → 直接丢弃。配了 `lark_open_id` 的是**个人专属渠道**，只服务那一个飞书用户；没配的是**通用渠道**，任何发送者都能触发，以渠道归属者的身份入站。
- 通用渠道的查找（`find_channel_by_app_id`）只取没配 `lark_open_id` 的渠道、跳过 `lark_listen_inbound = false` 的、按 `app_id` 隔离，默认凭证的渠道优先。只有专属渠道的 app 不为未绑定发送者兜底。

这么分是为了让「群」能用起来：群里的成员没一个个绑过飞书 open_id，以前他们在群里说一句话整条消息就被丢弃，群对 Agent 而言等于静音。现在群落到通用渠道就以渠道归属者身份入站；而配了 open_id 的个人渠道仍然只认本人，不会被群里其他人借用身份。

**任务归属沿消息链继承（仅飞书）**：回复的消息命中飞书消息链时，取直接父消息的 `task_id`（`resolve_inherited_task_id` 纯函数），让群里同一任务的追问延续 task 归属。

| 输入 | 结果 |
|---|---|
| 命中消息链 + 父消息有 task_id | 继承 |
| 无消息链 | `None`（不猜） |
| 有链但父消息无 task_id / 空串 | `None` |
| 父消息查询失败 | `None`（降级，不阻断入站） |

只取直接父消息，不递归向上：父消息自己若有 task_id，也是从它的父消息继承来的。

## 私聊绑用户：群对项目，私聊对人（2026-12-26）

群绑项目解决的是「这个群属于哪个项目」；私聊绑用户解决的是「这个私聊到底是谁」——两者互为镜像，落在同一张会话表 `message_channel_conversations` 上，由 `chat_type` 分流：

| chat_type | 可绑 | 列 | 校验 |
|---|---|---|---|
| `group` | 项目（`project_id`） | 原有 | 只 group 可绑项目（`project_id` 三态：`None` 不改 / 空串或 `__clear__` 解绑 / 值=绑定） |
| `p2p` | 用户（`user_id`，2026-12-25 加的列 + `idx_mcc_user`） | 新增 | 只 p2p 可绑用户；user 须存在且同组织；与 `project_id` 互斥（二选一） |
| 空串（历史未记录） | 不可绑 | — | 入站事件自愈成真实类型后才可绑 |

- **入站身份三级**（见上一节）：会话绑了 user 就「会话优先（覆盖）」，优先于专属渠道与渠道归属者。所以 p2p 会话绑了谁，这条会话里来的消息就以谁的身份入站（`from_id` → `root_user_id` → Agent 的工具凭据身份）。
- **只会影响 `from_id`**：不改 `to_agent_id`、去重键、路由、`is_group` 任何其它字段；未绑 user 的会话行为与改造前逐字段一致。专属渠道门禁（`lark_open_id` 不匹配即丢弃）在 `from_id` 之前判，绑 user 绕不过它。
- **零回填**：`user_id` 列可空、历史行全 `NULL`（存量不做回填）。p2p 会话行只在首次入站 upsert 时才出现（没有群那种 bot 进群建档事件），要绑就先让对方向 bot 发一句。
- **出站定向（无群目标时）**：`deliver_message` 在既无群目标（`group_target`）也无引用回复（`reply_target`）时，拿消息的 `user_id` 去查 `chat_type='p2p'` 的会话绑定（`query_p2p_by_user`，JOIN 渠道表恒滤 Active，按 `updated_at DESC` 取第一门通过者）；命中的 `(channel_id, chat_id)` 与群目标同形态直发（回写 outbound 副本的 `chat_id`，`deliver_to_channels` 只投那一个渠道）。**门闩**：`sender` 须是 Agent（`from_role == Agent`）、渠道 Active、`channel.agent_id == sender`、`scope_project` 与消息项目一致、`chat_id` 非空——任一不满足就跳过该候选；全部不满足 → 回落原来的私聊兜底（按 `user_id` 找全部活跃渠道）。
- **UI**：渠道详情页会话表加「绑定用户」列（`user_id` → `list_users` 的 display_name，回退 username，未绑 / 查不到显示「—」）；p2p 行点「绑定」出用户下拉 + 一行提示（渠道配了专属飞书渠道时提示「绑定后此私聊会话将以绑定的用户身份入站（优先于专属渠道）」）；group 行仍是原来的「绑项目 / 改备注」。

## upsert 不许抹掉人绑的项目

会话表每条入站消息都会 upsert 一次（刷新 `updated_at`）。整个 `INSERT ... ON CONFLICT DO UPDATE SET` 会把用户刚绑的 `project_id` 覆盖成 `NULL`。

所以 upsert 改运行时 SQL，冲突时只刷新这几个字段：

```sql
ON CONFLICT(channel_type, external_app_id, external_tenant_key, external_chat_id)
DO UPDATE SET
    channel_id = excluded.channel_id,
    chat_type = CASE WHEN excluded.chat_type != '' THEN excluded.chat_type
                     ELSE message_channel_conversations.chat_type END,
    display_name = CASE
        WHEN message_channel_conversations.display_name IS NOT NULL
             AND message_channel_conversations.display_name != ''
        THEN message_channel_conversations.display_name
        ELSE excluded.display_name END,
    updated_at = excluded.updated_at
```

- `project_id` 不在 `DO UPDATE` 的 SET 里，完全由用户配置控制，入站永不覆盖。
- `display_name` 一旦有非空值（用户备注或已同步群名），入站不再覆盖它。
- `chat_type` 入站给的为空时保留旧值，否则存量自愈会被空值冲回去。

## 出站：来源群优先，项目绑群兜底

`resolve_outbound_group_target(ctx, source_chat_id, project_id, has_reply_source, sender_agent_id) -> Option<(channel_id, chat_id)>`，`deliver_message` 与 `deliver_projection` 共用。

| 情形 | 结果 | 投递 |
|---|---|---|
| 有引用回复（父消息带外部键） | `None`，不另选群 | 原样引用回复，落回原会话 / 话题 |
| 无引用回复 + 消息有来源群 `chat_id` | `Some(来源群里本 Agent 的活跃群渠道, chat_id)` | `deliver_to_channels` 只投那一个渠道 + 群 `chat_id` 直发，回原群 |
| 无引用回复 + 无来源群 + 没带 `project_id`，但同群在别的渠道绑过一个项目 | 同「项目绑了群」那一行（派生出的 `project_id` 只是候选，仍走项目绑群 + 门闩） | 同上，直发绑定群 |
| 无引用回复 + 无来源群 + 项目绑了群 | `Some(绑定记录的 channel_id, chat_id)` | 同上，直发绑定群 |
| 都没有（且无引用回复、send to user 类消息）| 先试「私聊定向」：`user_id` 绑了 `chat_type='p2p'` 的会话、且 sender 名下的渠道过门闩 | 命中 → 该 p2p 会话的 `chat_id` + 该渠道直发；未命中 → 下一行 |
| 都没有 | `None` | 原有全部活跃渠道（私聊兜底） |

- 有引用回复绝不另选群，否则回复会被项目绑定拐去另一个群。
- **来源群优先**：群里聊起来的事就回那个群，不再依赖「先手动把群绑到项目」。消息的 `chat_id` 自带（入站群消息带进来）或沿消息链继承；群聊触发的 A→B / B→A / B→用户 消息在 `reply_to_id` 为空时用 `ctx.trigger_message_id()` 补上 `chat_id` / `thread_id`——只补群上下文，不动 `reply_to_id` / `root_id` 的消息链语义。
- **话题继承**（2026-12-25 修）：用户消息唤起的 run 里，Agent 调 `send_message` / `send_message_to_agent` 不传 `reply_to_id` 时也会自动挂 `ctx.trigger_message_id()` 锚点——`auto_reply_to_id` 的门闩改认 run 执行者 `ctx.agent_id`（状态槽 key 也用 agent_id），不再是只有 `caller_role() == Agent` 才扫通路槽。有了 `reply_to_id`，出站按它反查父消息的 `external_key`，就落回原群 / 原话题（有话题进话题）；没有话题时走引用回复。以前用户消息唤醒态不挂锚点 → `reply_to_id` 为空 → 出站只能按 `chat_id` 直发 → 起了新话题。
- **引用回复的链根兜底**（2026-12-27 修）：`resolve_reply_target` 只认父消息的 `external_key`，而站内消息（Agent↔Agent 的派单 / 汇报 / 待验收知会）从没上过飞书、没有 `external_key` → 出站退化为按 `chat_id` 直发 → 飞书话题模式下就是群里多出一条新顶层消息（新话题）。现在父消息无 `external_key` 时沿 `root_id` 上溯一次到链根：链根带 `external_key` → 用链根的三元组（`external_key` + `thread_id` + `chat_id`）构造 `ReplyTarget`，照旧走 reply 端点 + `in_thread=true` 落回原话题；`root_id` 为空 / 指向自己 / 指向刚查过的父 → `None` 不查库；链根也没有 `external_key` → `None` 降级普通发送。父有 `external_key` 时原路不变。
- **链根 trigger 继承**（2026-12-26 三期）：没有 `reply_to_id` 时链根不再各自另起新链——`resolve_chain_and_group_context` 在 reply 为空时用 `ctx.trigger_message_id()` 继承 `root_id`（**只继承链根与群上下文，不因此设 `reply_to_id`**，不制造回复关系）；有 reply 锚点时只用 trigger 补缺失的 `thread_id` / `chat_id`（`reply_to_id != trigger` 防重复）。同一 helper 三路共用：`send_to_agent` / `send_to_user_with_type` / `send_tool_call_request`（此前 `root_id` 恒为自身 ⇒ 工具调用与回执脱链）；`send_task_assignment` 同样补 trigger 兜底；`handle_tool_call_request` 显式把 trigger 锚到本条 `ToolCallRequest`（该路径无 `rebuild_context`，基底 ctx 无 trigger）。
- **知会 / 框架直发入口补 `reply_to_id` 锚**（2026-12-26 三期）：有明确来源就补齐——`notify_message_source`（User 分支与 AgentNotify 分支）与 `notify_agent_failure` 的 `reply_to_id` 锚到被处理消息 `message.po.id`（project / task 仍取消息快照）；A2A 回投（`a2a_poll` 轮询回投、`handlers/a2a/callback`）取本地任务行的 `trigger_message_id`（`a2a_reply_anchor`：空串 → `None` 按头消息）。按头消息（无来源不硬造）：scheduler 日程提醒 / 反代唤醒（`cron_triggers` 无 project/task 列、payload 是无协议自由 JSON）、scheduler 项目跟进巡检的 task / reply、A2A `send_task` / `send_subscribe`（外部请求起点）、`reflex_audio_bridge`（转写本身是新话头）。
- **发消息工具的上下文兜底**（2026-12-26 三期）：`send_message` / `send_message_to_agent` / `send_task_assignment_message` 三个工具 description、seed《协作沟通》技能「发消息时的上下文兜底」小节、系统提示词 §2 都写明：`project_id` / `task_id` 能明确判定就主动补（显式出现、同 ctx 的同一任务指示 / 答复 / 追问、或唯一无歧义候选），模糊指代 / 顺带提及 / 猜测不传。错补 `task_id` 会被 inbox 的 task_id 相等硬门槛卷进任务轮 → 宁可不补。
- 来源群按 `chat_id` 反查会话绑定（`list_conversations_by_chat_id`）：同一个群可能有多条绑定（多 app / 多 bot 各一条），按「渠道绑定的 Agent 等于产出方、渠道 Active」挑出本 Agent 自己的那一个。
- 绑了群的直发只投那一个 `channel_id`（当初入站命中的 bot），不经过「用户全部渠道」：同一条消息带的飞书 `chat_id` 不会被微信等渠道拿去用。
- 只认 `chat_type == "group"` 且 `chat_id` 非空的绑定（出站副本的 `po.chat_id` 指向群，DAO 据此走 `receive_id_type=chat_id`）。
- **跨渠道项目派生**（读时派生，不回写）：消息没带 `project_id`、但有 `source_chat_id` 时，按 `chat_id` 反查同组织的绑定（出站没有 `tenant_key`，靠 JOIN 渠道表的 `org_id` + `status = Active` 收窄），`project_id` 去重后恰好 1 个才采信、≥2 个 `log_warn` 放弃。派生出的项目只是候选，照样走下一层「项目绑群 + 门闩」，不因为它是派生的就放宽校验。
- **项目绑群逐候选找**：一个项目可以绑多个群。逐条候选过 `get_channel`：`status == Active` 且（渠道没绑 Agent 或绑的就是产出方）才选中，停用 / Agent 不匹配 / 查不到 / 查询失败一律跳过继续看下一条——不是第一条不匹配就放弃整层。
- 查询失败只告警、继续尝试下一级目标，出站主流程不因绑定查询挂掉。
- **渠道 Agent 归属门闩**：绑定群所属的渠道若绑了 Agent X，只有 X 产出的消息才能借这个渠道发出（`sender_agent_id` 与渠道 `agent_id` 必须一致）。典型反例：项目群绑的是前台接待 bot，项目负责人却是项目经理 Agent——用户在项目里 @ 项目经理得到的回复，不能顶着前台接待 bot 的身份发进群。不一致即返回 `None`：主链路降级私聊兜底（DAO 侧的 agent 过滤会挡掉不匹配的专属渠道），投影直接跳过。渠道没绑 Agent 视为通用渠道，维持原行为。
- 查渠道失败 / 渠道已不存在一律降级，**不放行**：群直发走 `deliver_to_channels` 是按 `channel_id` 定向、不做 agent 过滤，查询异常绝不能成为借别人 bot 发言的越权口子。

`deliver_message` 私有路径上原有的两维过滤不变：渠道 `scope_project` 匹配（`None` 恒放行）与渠道 `agent_id` 绑定（发送方必须是那个 Agent）。

## 投影：Agent 之间的消息统一在 send_to_agent 里镜像进群

投影收口在站内 `send_to_agent` 的末尾（`from_role == Agent` 的消息）——自动回发、收口知会、`Send Message to Agent` 工具主动发的消息都走这一条路，`consumer/message.rs` 里那处重复的 `deliver_projection` 调用已删。飞书上两个 bot 没法私聊，所以 Agent↔Agent 的消息只能投到群里。

- 群目标同样先来源群、再项目绑定群：`resolve_outbound_group_target(chat_id, project_id, has_reply_source=false, Some(from_agent_id))` 拿到那一个 `channel_id` + 群 `chat_id`。**两样都没有就不投影**，也不退回私聊（避免死信）；渠道绑的不是产出方这个 Agent 也不投影（同一道归属门闩）。
- 回复落点与 `deliver_message` 同口径：按 `reply_to_id` 反查父消息的 `external_key`，精确落回原群 / 原话题。
- 正文降级（协议引用 → 纯文本占位）与出站附件提取同口径——两条路共用 `deliver_external_channels` 这一个执行口，不再各写一遍；出站副本的 `chat_id` 指向群。
- 投影是只读镜像：站内那条消息一个字段都不改；投影失败只 `log_warn`，不阻塞已落库的站内消息。

## 去重：不新增隐形标记，复用 external_key

投影把 A 的话发进飞书群，群里 B 的 bot 也会收到一条消息事件。按普通入站走，B 会被同一句话再唤醒一次。

去重用的是现有的 `external_key`：推送成功时 DAL 把 `external_key = lark:{om_id}` 回写在那条**站内消息**上（失败只告警），回灌入站时 `adapt_lark` 的幂等查重（按 `(external_key, 渠道绑定 agent)` 即 `find_id_by_external_key_for_recipient` 命中；站内消息 `to_id` 正是目标 Agent）即丢弃。没有新增隐形标记，也没改正文。

## 配置接口：PUT /message-channels/{id}/conversations

`UpdateMessageChannelConversationRequest`：`id`（路径）、`conversation_id`（body）、`project_id`、`display_name`。

- `project_id`：`None` = 不改；`Some("")` 或 `Some("__clear__")` = 解绑；`Some(id)` = 绑定。
- `display_name`：`None` = 不改；`Some("")` = 清空（回到自动同步）；`Some("备注")` = 写。
- 只有 `chat_type == "group"` 的会话能绑项目；解绑与只改备注不受此限制，存量数据也能清理。

归属校验逐条判：

1. 渠道属于当前组织。
2. 调用方对该渠道有管理权。Agent 上下文必须是这个渠道绑定的 agent；人上下文（前端）必须是渠道的 `user_id`。
3. 会话属于路径上的那个渠道（按 ID 直查，不受分页上限影响）。

工具面的 tag 是 `messaging,project_management`（不含 `admin`），Agent 可以调；资源级安全靠上面的归属校验。一条守卫测试（`conversation_binding_tool_is_not_admin_gated`）锁住它不让回退成 `admin`。

前端渠道详情页的「绑定的会话」表有 类型（群 / 私聊 / 未知，HUD pill 三态）、群名或备注、所属项目 三列，行内展开绑定编辑（项目下拉 + 备注输入 + 保存 / 取消），保存后 `conversation_refresh` 计数 +1 触发重拉。

## 为什么这么做，和明知不做的

- **不建新表**：会话表天然带唯一键（应用 + 租户 + 会话）和「有人在群里发过言」这条约束，加三列 + 一个索引就够。
- **渠道级 `scope_project` 只做入站兜底，不做路由**：一个 bot 要服务多个项目，渠道级范围过滤会让这件事做不成。两套机制并存但分工明确。
- **不从 `chat_id` 前缀猜会话类型**：飞书 p2p 与群聊的 `chat_id` 都是 `oc_` 开头，猜错了比留空更糟。存量空值靠真实入站事件自愈。
- **`display_name` 非空即不再自动同步**：用户改过的备注不能被下一次入站拉到的群名冲掉；代价是群改名后要人手动改。
- **`project_id` 不做外键级联**：项目删除后绑定记录还在，`query_by_project` 查不到它，清理留给后续。
- 已知局限：
  - 一个项目可以绑**多个**群（`query_by_project` 返回列表，按 `updated_at` 降序），出站 helper 逐候选找第一个「活跃且 Agent 归属匹配」的（不匹配 continue）。多群时谁是主目标仍没有业务规则——按 `updated_at` 最新且能过门闩的那一条。
  - 微信 iLink 仍是单聊，`chat_type` 不会出现 `group`；「群」这个形态目前只在飞书成立。
  - 渠道类型白名单 `supports_group_projection()` 留在 common 枚举里但没有调用点：投影只投绑定记录里的那一个渠道，绑了哪个群就发给哪个群。
  - 会话归属校验按 ID 直查后没有复核「会话属于当前组织」，靠渠道归属校验挡住跨组织（会话必属该渠道）。

## 一句话

项目不绑 bot，项目绑群。绑定在会话表的 `project_id` 上，入站「会话绑定优先、渠道兜底」，出站「引用回复 → 来源群 → 跨渠道唯一值派生 → 项目绑群 → 私聊兜底」，Agent 之间的消息统一在 `send_to_agent` 里镜像进群、靠 `external_key` 认得出「这条我回过」。同一个 bot 终于可以同时给几个项目的群干活，每条绑定也不会被下一次入站消息抹掉。
