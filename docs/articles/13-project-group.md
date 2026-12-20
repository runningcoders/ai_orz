# 项目有群：Agent 之间的对话，人也看得见

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html)

> **口径更新（2026-12-20 第 2 批）**：本文写的「渠道绑项目（`scope_project`）」已被下一批取代——绑定载体迁到会话表 `message_channel_conversations.project_id`（项目绑群，不绑 bot），入站改为「会话绑定优先、渠道 `scope_project` 兜底」，出站改为三层优先级。新口径见 [14-bind-the-group.md](./14-bind-the-group.md)；本文保留为过程记录。

到上一批为止，消息渠道是「你和 Agent 的私聊」：你在飞书里跟一个 Agent 说话，它回你。Agent 和 Agent 之间协作的那一段，只在站内消息里——想看，得回到工作台。

一个项目里有好几个 Agent 在分工，人会想在群里看它们说话：不是一条条查询，而是「它们在一个地方说话，我在旁边看着」。这一批补的就是这件事：**渠道可以绑定到项目（`scope_project`），入站消息把项目与任务带进来，Agent 之间的 Final 回发展示一份到项目群。**

## 三个洞，一句「在哪个项目」

### 洞一：渠道绑定不了项目

`message_channels.scope_project` 这一列早就有了（出站过滤一直在用：非空 = 只收该项目的消息），但 `CreateMessageChannelRequest` / `UpdateMessageChannelRequest` / `MessageChannelQueryRequest` 里没有它，前端渠道页也没有这个输入框，DAO 的查询也不能按它查。

结果是一个渠道无法被「指派」给某个项目——项目群里说话，消息不知道属于哪个项目。

### 洞二：进了群，消息也不知道自己属于哪个项目

飞书 / 微信 / 邮件三个入站适配器，把 `AdaptedMessage.project_id` 一律填 `None`。就算你硬把渠道绑上了项目，入站那一刻的项目归属也丢了：Agent 在群里收到一句「这个任务怎么样了」，它只知道有人在问，不知道在问哪个项目、哪个任务。

### 洞三：Agent 之间的回复出不了工作台

Agent A 回给 Agent B 的 message，走 `send_to_agent` 落在站内（`to_role=Agent`）——它不会进任何人的 IM。群里的人只看到自己的追问和那一条回复，看不到两个 Agent 之间那几轮来回。

## 第一件：`scope_project` 成为一等字段

渠道三件（Create / Update / Query）的 DTO 都加 `scope_project`，前端渠道创建页与详情页的编辑弹窗各加一个「所属项目」下拉。

- **解绑用哨兵**：`UpdateMessageChannelRequest.scope_project` 是 `Option<String>`——`None` 表示「不改」，`Some("__clear__")` 表示解绑，`Some(id)` 表示绑定。这和 `agent_id` 用的是同一个哨兵协议（`merge_clearable_string`），前端留空就提交 `__clear__`。创建路径上用 `fold_clear_sentinel` 把哨兵折成 `None`，哨兵永不落库。
- **按项目反查**：`MessageChannelQuery` 加一个 `scope_project` 维度，`push_query_filters` 里多一列 `AND scope_project = ?`——COUNT 与 LIST 共用同一套谓词，不会出现「总数和列表对不上」的老毛病。
- **数据库零改动**：这一列在初始迁移里就有（`idx_message_channels_scope_project` 也有），本批只把它从「出站过滤读一列」变成「可以写、可以查」的一等字段。

**口径**：项目的「群」就是这个绑到项目上的外部 IM 渠道；项目本身不创建群。一个项目可以有多个渠道（每个 Agent 一个 bot、绑同一个项目），靠 `agent_id` 再区分：`scope_project=项目 && agent_id=某个 Agent` 是这个 Agent 的项目群渠道。

## 第二件：入站把项目和任务带进来

三个渠道适配器都变了同一行：

```rust
project_id: channel.po.scope_project.clone(),
```

群里来的消息，从「命中的渠道」拿到 `scope_project`，落进 `AdaptedMessage.project_id` → `MessagePo.project_id`。通用渠道（`scope_project = NULL`）仍然是 `None`——行为与改造前一致。

再看一层：群里消息带 `project` 有了，**任务**还没有。飞书消息链里有一层现成的信息：回复的父消息。于是飞书额外继承直接父消息的 `task_id`（`resolve_inherited_task_id` 纯函数）：

| 输入 | 结果 |
|---|---|
| 命中消息链 + 父消息有 task_id | 继承 |
| 无消息链 | `None`（不猜） |
| 有链但父消息无 task_id / 空串 | `None` |
| 父消息查询失败 | `None`（降级，不阻断入站） |

只取直接父消息，不递归向上：父消息若有 task_id，它自己也是从它的父消息继承来的——一层就够。

## 第三件：把 Final 投影回群

在 `consumer/message.rs` 的 `Peer` 路由、`from_role == Agent` 分支里，站内 `send_to_agent` 之后多做一件事：调 `deliver_projection(ctx, &sent, agent_id, project_id)`。

顺序与归属都很明确：

1. **查渠道**：`scope_project = project_id && agent_id = 发送方`，只要 `only_enabled` 的。发送方 Agent 没配项目渠道 → 空结果直接返回（不知道用什么身份发，跳过）。
2. **过白名单**：`ChannelType::supports_group_projection()`。这个判定只在 `common/src/enums/message_channel.rs` 一处（Lark / Wechat 为真）。准入条件是「这个渠道已接入站 `external_key` 去重」——没有去重配套的渠道投影出去会回灌，把对方再唤醒一次。
3. **走直投**：DAL 新增 `deliver_to_channels(ctx, message, channel_ids, reply_target, attachments)`——按渠道 ID 列表逐个推（只推 `Active`），不经过「按 user_id 查全量渠道 + 双维过滤」那条老路（投影收件人是 Agent，不是用户）。它和 `deliver_message` 共用 `push_channel_pos`（逐个 push + 回写推送状态）。
4. **落点**：`reply_target` 与 `deliver_message` 同口径——按 `reply_to_id` 反查父消息的外部键，精确落回原群 / 原话题。降级正文与出站附件提取也与 `deliver_message` 同口径（协议引用降级成纯文本占位、超限跳过并提示）。

投影是**只读镜像**：站内那条消息一个字段都不改；投影失败只 `log_warn`，不阻塞已经完成的站内投递——站内消息是事实源。知会类（`AgentNotify` / `CloseChainAsNotify`）与思考中调的工具 `send_to_agent` 不投影，避免刷屏。

## 去重：不新增隐形标记，复用 external_key

投影把 A 的话发进了飞书群，群里的 B 的 bot 也会收到一条消息事件。如果按普通入站走，B 就会被**同一句话**再唤醒一次——这不是新消息，是它刚刚在站内已经收过的那条。

去重没有引入新机制，用的是现有的 `external_key`：投影推送成功时 DAL 把 `external_key = lark:{om_id}` 回写在那条**站内消息**上；回灌入站时 `adapt_lark` 的幂等查重（`find_id_by_external_key`）命中即丢弃。

没有新增隐形标记、没改正文（避免污染展示内容）。代价是留了一个极小的时序窗（推送成功到回写 external_key 落库之间）；按 YAGNI 接受。

## 为什么这么做，和明知不做的

- **「项目的群」是绑到项目的渠道，不是项目自己建的群**。项目不碰 IM 的群管理接口——群是人建的，项目只是认领它。
- **`__clear__` 哨兵沿用，不自创协议**。同一个 `merge_clearable_string` 处理 `agent_id` 与 `scope_project`：`None` = 不改、`__clear__` = 解绑。
- **白名单判定单点收敛**：`supports_group_projection()` 在 common 枚举里，业务代码不写死类型列表；新增 IM 渠道要在这里显式登记（准入条件是「接入站 external_key 去重」）。
- **投影不改变站内消息**。Fact 源是站内那条；群里的那条是镜像。要做「回群即回站内」的闭环，那是入站自己的事，不在投影里做。
- **入站 task_id 继承只做飞书**。微信 / 邮件没有消息链（`reply_to_id = None`），不涉及。
- **已知边界，如实写**：
  - 微信 iLink 是单聊（适配器里 `is_group: false`、`resolve_peer` 只有一个对端，协议没有群聊概念）——白名单里虽然含 Wechat，但「群」这个形态目前只在飞书成立；微信渠道的投影实际是「项目绑定的那个对端会话」。白名单注释里「Lark / Wechat：群聊 + 入站去重已接入」对微信的那半句不准确。
  - `deliver_projection` 与 `deliver_message` 的「正文降级 + 出站附件提取」两段是同一份逻辑，本批是复制过来的（各约 50 行）——后面值得抽一个共用 helper。
  - 投影失败后的重试：本批没做，失败只 warn。丢的是一条群里的镜像，站内消息不受影响。
  - 入站的 `project_id` 来自渠道，不是每条消息单独指定——同一个群里的所有消息都属于绑定它的那个项目，不能一句归属 A 项目、一句归属 B。

## 一句话

项目不创建群：绑到项目上的那个 IM 渠道就是它的群。入站从渠道拿到 `project_id`（飞书再从父消息拿 `task_id`），出站把 Agent 之间的 Final 镜像一份过去、靠 `external_key` 认得出「这条我回过」——人终于能在群里看它们说话，而站内的那条消息一直是事实源。
