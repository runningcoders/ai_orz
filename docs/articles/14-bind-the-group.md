# 绑群，不是绑渠道：项目认得哪个群

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html)

上一批给项目找了「群」：把渠道绑到项目（`scope_project`），入站拿 `project_id`，Agent 之间的 Final 投影过去。做完之后发现绑错了对象——**渠道是给 Agent 配的 bot，它服务的是这个 Agent 的所有项目，不是一个项目**。一个 bot 同时管三个项目，`scope_project` 填谁？填了就把它锁死成一个项目的专属通道，填了空就等于项目没有群。

这一批把绑定的载体换成了**会话**（`message_channel_conversations`，群聊那条记录）。项目绑的是一个群，不是一个 bot。出站也从「按渠道筛」换成了三层优先级。

## 洞一：绑渠道＝给 bot 判了终身监禁

`scope_project` 挂在 `message_channels` 上，语义是「这条渠道只收/只属于这个项目」。但一条渠道就是一个飞书机器人应用（app + 一个 bot），这个 Agent 在 A 项目、B 项目干活的回答都要从它发出去。绑死到 A 项目，B 项目的群就再也收不到这个 Agent 的消息；不绑，A 项目的群又不知道往哪发。

根子是：**绑定对象选错了一层**。渠道是「身份」（这个 bot 是谁），群是「场所」（在哪儿说）。项目要的是场所，给它一个身份。

## 洞二：群里得来的消息，项目归属取不到

上一批把 `channel.po.scope_project` 抄进 `AdaptedMessage.project_id`。同一个群里来的消息全归那个渠道绑的项目——而渠道没绑时，消息就丢了项目归属。群本身没有身份可查：会话表（`message_channel_conversations`）里只有 `external_chat_id` / `channel_id`，没有「这个群是哪个项目的」。

会话表一直是「入站路由主键」的副产物（应用 + 租户 + 会话 → 命中哪个渠道），它本来就是**群**的档案，只缺一列 `project_id`。

## 洞三：出站不知道该发给谁

`deliver_message` 原来是「查用户全部活跃渠道 → 逐个推」。有 `scope_project` 时按它滤一下，但那是「渠道级」的过滤：一个用户有两个 bot，一个绑了 A 项目一个没绑，发 A 项目的消息时两条都可能被选中，更糟的是同一条消息带的飞书 `chat_id` 会被微信渠道拿去用（串渠道）。

出站真正要回答的是三个先后的问：
1. 这条消息**有来源**吗（飞书里那句提问回的）？有，就原样引用回复回原来的会话——别被项目绑定改写。
2. 没来源，但消息所属的**项目绑了群**？那就有确定的目标：绑定记录里的那个群。
3. 没来源、项目也没绑群？退回私聊（`open_id`），这是原有行为。

## 这一批怎么改：把绑定落到会话上

### 一、会话表加三列，不建新表

```sql
ALTER TABLE message_channel_conversations ADD COLUMN project_id TEXT;
ALTER TABLE message_channel_conversations ADD COLUMN chat_type TEXT NOT NULL DEFAULT '';
ALTER TABLE message_channel_conversations ADD COLUMN display_name TEXT;
CREATE INDEX IF NOT EXISTS idx_mcc_project ON message_channel_conversations (project_id);
```

- `project_id`：项目 ↔ 群会话的绑定，`NULL` = 未绑定。
- `chat_type`：`p2p` / `group`，**项目只认群**。存量会话引入这列时是空串，靠下一次入站事件的真实类型**自愈**（`set_chat_type_if_empty`，只在空值时写）——不从 `chat_id` 前缀猜：飞书的私聊 chat_id 也是 `oc_` 开头。
- `display_name`：群名 / 用户备注。第一次绑群时 `best-effort` 拉一次平台群名（`GET /im/v1/chats/{chat_id}`，需要 `im:chat:readonly`，拉不到就留空，不阻断入站）。

**为什么能复用这张表**：会话子表只在「入站发送者命中已配置渠道」时才写（未命中整条消息丢弃），所以每一条会话记录本身就证明「这个群里至少有一个注册过、配过渠道、在群里说过话的人」。约束天然成立，不需要另起一张绑定表。

### 二、入站：会话绑定优先，渠道兜底

```rust
let binding = conversation_dao.find_binding(ctx, Lark, app_id, tenant_key, chat_id).await;
let project_id = resolve_project_id(binding.and_then(|b| b.project_id), channel.po.scope_project);
```

- **会话绑了项目 → 用它**。同群后续所有入站消息都归这个项目。
- **没绑 → 回退渠道的 `scope_project`**（上一批的行为），通用渠道仍是 `None`，与改造前一致。
- 查绑定失败只 `log_warn`、回退兜底，不阻断消息处理。

### 三、upsert 不许抹掉人的绑定

会话表在每条入站消息都会 upsert 一次（刷新 `updated_at`）。旧写法是整个 `INSERT ... ON CONFLICT DO UPDATE SET`：那入站一来，用户刚绑的 `project_id` 就被覆盖成 `NULL` 了。

于是 upsert 改成运行时 SQL（顺手摆脱 sqlx 离线缓存的宏），冲突时只刷新 `channel_id / chat_type / updated_at`：

```sql
chat_type = CASE WHEN excluded.chat_type != '' THEN excluded.chat_type
                 ELSE message_channel_conversations.chat_type END,
display_name = CASE WHEN message_channel_conversations.display_name IS NOT NULL
                     AND message_channel_conversations.display_name != ''
                    THEN message_channel_conversations.display_name
                    ELSE excluded.display_name END
```

- `project_id` **不在 DO UPDATE 的 SET 里**——它完全由用户配置控制，入站永不覆盖。
- `display_name` 一旦有非空值（用户备注 或 已同步的群名），入站的同步不覆盖它。
- `chat_type` 入站给的为空时保留旧值（否则存量自愈会被空值冲回去）。

### 四、出站三层优先级（一个 helper，主链路与投影共用）

`resolve_outbound_group_target(ctx, project_id, has_reply_source) -> Option<(channel_id, chat_id)>`

| 情形 | 结果 | 投递 |
|---|---|---|
| 有来源（父消息带外部键，`reply_target` 非空） | `None`，不查绑定群 | 原样引用回复，落回原会话 / 话题 |
| 无来源 + 项目绑了群 | `Some(绑定记录的 channel_id, chat_id)` | `deliver_to_channels` **只投那一个渠道** + 群 chat_id 直发 |
| 无来源 + 项目未绑群 | `None` | 原有全部活跃渠道投放（私聊兜底） |

几个判据：

- **有来源绝不查绑定群**，否则回复会被项目绑定拐去另一个群。
- 绑了群的直发只投**绑定记录里那个 `channel_id`**（当初入站命中的 bot），不经过「用户全部渠道」——防止同一条消息带的飞书 `chat_id` 被微信等渠道误用。
- 只认 `chat_type == "group"` 的绑定。项目绑到一个私聊会话上没有意义（不参与投影、也不做直发目标）。
- 查询失败只告警、降级私聊——出站主流程不因绑定查询挂掉。

`deliver_projection`（Agent↔Agent 的 Final 镜像）同步改成同一来源：不再按 `scope_project = 项目 && agent_id = 发送方` 反查渠道，而是「项目绑定的群会话 → 那一个渠道 + 那个群」。**没绑群 ⇒ 不投影**（不再跳过：上一批的「没配项目渠道」在语义上变成「项目没有群」）。`supports_group_projection()` 白名单与 `external_key` 去重不变。

### 五、配置接口：PUT /message-channels/{id}/conversations

一个新的绑定入口（`UpdateMessageChannelConversationRequest`）：

- `conversation_id`（body）：哪条会话
- `project_id`：`None` = 不改；`Some("")` / `Some("__clear__")` = 解绑；`Some(id)` = 绑定
- `display_name`：`None` = 不改；`Some("")` = 清空（回到自动同步）；`Some("备注")` = 写

**归属校验（资源级安全）**：

1. 渠道必须属于当前组织。
2. 调用方对该渠道有管理权，分上下文判：
   - **Agent 上下文**：必须是这个渠道绑定的那个 agent；
   - **人上下文**（前端）：必须是渠道的 `user_id`。
3. 会话必须属于路径上的那个渠道（按 ID 直查，不受分页上限影响）。
4. **只有 `chat_type == "group"` 的会话才能绑项目**（解绑 / 只改备注不受此限制——存量数据也要能清理）。

**工具面开放给 Agent**：这个工具的 tag 从受限的 `admin` 改成 `messaging,project_management`。`admin` 是受限包：Agent 装不了，也就永远调不到。资源级安全既然已经在 handler 里逐条判了，不需要靠 tag 收紧。一条守卫测试（`conversation_binding_tool_is_not_admin_gated`）锁住它，禁止回退 admin。

前端渠道详情页的「绑定的会话」表加了三列：类型（群 / 私聊 / 未知，统一 HUD pill 三态）、群名或备注、所属项目；行内「绑定」按钮展开一行内联编辑（项目下拉 + 备注输入 + 保存 / 取消），保存后 `conversation_refresh` 计数 +1 触发重拉。

## 为什么这么做，和明知不做的

- **不建新表**：会话表天然带唯一键（应用 + 租户 + 会话）和「有人在群里发过言」这条隐含约束。加三列 + 一个索引就够。
- **不用 `scope_project` 做出站路由**：它保留为入站兜底语义，渠道级的范围过滤让 bot 一次服务多个项目这件事做不了。两套机制并存但**分工明确**：渠道级 `scope_project` 只兜底入站归属，项目级绑定走会话。
- **不从 `chat_id` 前缀猜类型**：飞书 p2p 与群聊的 chat_id 都是 `oc_` 开头，猜错了比留空更糟。存量空值靠真实入站事件自愈。
- **`display_name` 非空即不再自动同步**：用户改过的备注不能被下一次入站拉到的群名冲掉；代价是群改名后需要人手动改（接受）。
- **`project_id` 不做外键级联**：项目删除后绑定记录还在，读 `query_by_project` 查不到它了；清理留给后续（YAGNI）。
- **已知局限，如实写**：
  - 一个项目可以绑**多个**群（`query_by_project` 返回 Vec），出站 helper 取第一个 `chat_type=group` 的——多群时哪个是主目标没有明确规则。目前是「绑一个就算」，绑多个属未定义行为。
  - `deliver_projection` 的 `_from_agent_id` 已不用（目标完全由项目绑定决定），签名保留只为兼容既有调用点。
  - 微信 iLink 仍是单聊，`chat_type` 不会出现 `group`；绑定「群」这个形态目前只在飞书成立（未变）。
  - 会话归属校验按 ID 直查后没有复核「会话属于当前组织」——不过 `find_conversation_by_id` 的 id 是全局唯一，且渠道归属校验已挡住了跨组织（会话必属该渠道）。

## 一句话

项目不绑 bot，项目绑群。绑定从渠道级的 `scope_project` 落到会话表的 `project_id` 上，入站「会话绑定优先、渠道兜底」，出站「有来源原样回复 → 无来源 + 绑群直发那个群 → 都没就私聊」——同一个 bot 终于可以同时给几个项目的群干活，而每条绑定不会被下一次入站消息抹掉。
