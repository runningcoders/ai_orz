# 项目有群：绑的是群，不是 bot

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html)

项目里几个 Agent 分工协作，人想在群里看它们说话，不是一条条翻站内消息。做法是给项目认领一个外部 IM 群：**项目绑定的是群会话，不是某个 bot 渠道**。

绑定落在 `message_channel_conversations.project_id` 上。入站「会话绑定优先、渠道 `scope_project` 兜底」定项目归属，出站按三层优先级定目标，Agent↔Agent 的 Final 回发再镜像一份到项目群。站内消息始终是事实源。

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

不另起一张绑定表：会话子表只在「入站发送者命中已配置渠道」时才写（未命中整条消息丢弃），所以每条会话记录本身就证明这个群里有人注册过、配过渠道、发过言。约束天然成立。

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

微信 / 邮件入站没有会话绑定这一步，仍按渠道的 `scope_project` 归项目。

**任务归属沿消息链继承（仅飞书）**：回复的消息命中飞书消息链时，取直接父消息的 `task_id`（`resolve_inherited_task_id` 纯函数），让群里同一任务的追问延续 task 归属。

| 输入 | 结果 |
|---|---|
| 命中消息链 + 父消息有 task_id | 继承 |
| 无消息链 | `None`（不猜） |
| 有链但父消息无 task_id / 空串 | `None` |
| 父消息查询失败 | `None`（降级，不阻断入站） |

只取直接父消息，不递归向上：父消息自己若有 task_id，也是从它的父消息继承来的。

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

## 出站三层优先级

`resolve_outbound_group_target(ctx, project_id, has_reply_source, sender_agent_id) -> Option<(channel_id, chat_id)>`，`deliver_message` 与 `deliver_projection` 共用。

| 情形 | 结果 | 投递 |
|---|---|---|
| 有来源（父消息带外部键） | `None`，不查绑定群 | 原样引用回复，落回原会话 / 话题 |
| 无来源 + 项目绑了群 | `Some(绑定记录的 channel_id, chat_id)` | `deliver_to_channels` 只投那一个渠道 + 群 `chat_id` 直发 |
| 无来源 + 项目未绑群 | `None` | 原有全部活跃渠道（私聊兜底） |

- 有来源绝不查绑定群，否则回复会被项目绑定拐去另一个群。
- 绑了群的直发只投绑定记录里那个 `channel_id`（当初入站命中的 bot），不经过「用户全部渠道」：同一条消息带的飞书 `chat_id` 不会被微信等渠道拿去用。
- 只认 `chat_type == "group"` 且 `chat_id` 非空的绑定（出站副本的 `po.chat_id` 指向群，DAO 据此走 `receive_id_type=chat_id`）。
- 查询失败只告警、降级私聊，出站主流程不因绑定查询挂掉。
- **渠道 Agent 归属门闩**：绑定群所属的渠道若绑了 Agent X，只有 X 产出的消息才能借这个渠道发出（`sender_agent_id` 与渠道 `agent_id` 必须一致）。典型反例：项目群绑的是前台接待 bot，项目负责人却是项目经理 Agent——用户在项目里 @ 项目经理得到的回复，不能顶着前台接待 bot 的身份发进群。不一致即返回 `None`：主链路降级私聊兜底（DAO 侧的 agent 过滤会挡掉不匹配的专属渠道），投影直接跳过。渠道没绑 Agent 视为通用渠道，维持原行为。
- 查渠道失败 / 渠道已不存在一律降级，**不放行**：群直发走 `deliver_to_channels` 是按 `channel_id` 定向、不做 agent 过滤，查询异常绝不能成为借别人 bot 发言的越权口子。

`deliver_message` 私有路径上原有的两维过滤不变：渠道 `scope_project` 匹配（`None` 恒放行）与渠道 `agent_id` 绑定（发送方必须是那个 Agent）。

## 投影：Agent 之间的 Final 镜像一份到项目群

`consumer/message.rs` 的 `Peer` 路由、`from_role == Agent` 分支里，站内 `send_to_agent` 之后多做一件事：`deliver_projection(ctx, &sent, agent_id, project_id)`。

- 目标由项目绑定的群决定：`resolve_outbound_group_target(project, has_reply_source=false, Some(from_agent_id))` 拿到那一个 `channel_id` + 群 `chat_id`。**没绑群就不投影**；绑定群所属渠道绑的不是产出方这个 Agent 也不投影（同一道归属门闩）。
- 回复落点与 `deliver_message` 同口径：按 `reply_to_id` 反查父消息的 `external_key`，精确落回原群 / 原话题。
- 正文降级（协议引用 → 纯文本占位）与出站附件提取同口径；出站副本的 `chat_id` 指向绑定群。
- 投影是只读镜像：站内那条消息一个字段都不改；投影失败只 `log_warn`，不阻塞已完成的站内投递。知会类（`AgentNotify` / `CloseChainAsNotify`）与思考中调的工具 `send_to_agent` 不投影，避免刷屏。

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
  - 一个项目可以绑**多个**群（`query_by_project` 返回列表，按 `updated_at` 降序），出站 helper 取第一条 `chat_type=group` 的。多群时谁是主目标没有规则，目前属未定义行为。
  - 微信 iLink 仍是单聊，`chat_type` 不会出现 `group`；「群」这个形态目前只在飞书成立。
  - 渠道类型白名单 `supports_group_projection()` 留在 common 枚举里但没有调用点：投影只投绑定记录里的那一个渠道，绑了哪个群就发给哪个群。
  - 会话归属校验按 ID 直查后没有复核「会话属于当前组织」，靠渠道归属校验挡住跨组织（会话必属该渠道）。

## 一句话

项目不绑 bot，项目绑群。绑定在会话表的 `project_id` 上，入站「会话绑定优先、渠道兜底」，出站「有来源原样回复 → 无来源 + 绑群直发那个群 → 都没就私聊」，Agent 之间的 Final 再镜像一份进群、靠 `external_key` 认得出「这条我回过」。同一个 bot 终于可以同时给几个项目的群干活，每条绑定也不会被下一次入站消息抹掉。
