# 写入即上屏：转写回来之前，消息已经在屏上了

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html) · [docs/diagrams/ai-orz-frontend.html](../diagrams/ai-orz-frontend.html)

上一批把语音做成了一等消息类型 `Audio`：入站不自动转写，需要内容的时候，由 Agent 自己调 `listen_audio` 去听，转写写进附件的 `description`（`description_source=asr`）——那是图注展示和检索复用的事实源，和图片摘要是同一个字段。

这里有一个天然的时间差：**写入晚于到达**。语音消息落库、上屏、气泡挂上播放器的时候，那句转写还不存在；等 Agent 去听、去写回，屏幕上的气泡早就挂完了——它只在挂载那一刻拉过一次 `get_attachment`。于是屏幕停在空图注上，除非切走再回来。

这一批补的就是这段窗口里的两笔账：一条 SSE 增量更新事件（写入即上屏），和一个同批次揭出来的洞（乐观消息的壳被「同 ID 去重」永久跳过）。

## 两个洞，都是「时机不对」

### 洞一：写回比到达晚

语音气泡的图注不是消息正文里的字段，是附件 `description`。按既有口径，**附件详情是唯一展示事实源**：气泡挂载时调 `get_attachment`，把 `description` 和 `size` 存进本地一份 `meta`。

`listen_audio` 的转写是在消息落库**之后**才写进去的：`describe_attachment` 成功，`description_updated = true`，此刻库里有了那句转写，可屏幕上那条气泡的 `meta` 还是挂载时拉到的空摘要。没有机制会告诉它「你那份已经过期了」。

- 5 秒的增量轮询只补**新消息**——它拉回同一条 `message_id` 时，按「已有」跳过，不会重拉附件详情；
- 能救它的只有组件重挂载（切会话再回来）或刷新页面，也就是「**刷新才看得到**」；
- 而且「写入晚于到达」是常规情形，不是异常：入站不自动转写是上一批**刻意**的选择。

### 洞二：乐观壳等不到回填

用户发一条消息，前端立刻放一个**乐观气泡**上屏：`message_id` 形如 `tmp_<毫秒>_<随机>`，`from_id` 是占位符 `OPTIMISTIC_USER_ID = "user"`。

发送成功后，有一个小动作容易漏看：**乐观气泡的 `message_id` 会被改写成服务端返回的真实 ID**（为了让 Agent 回复的引用块能按 ID 找到它）。从此这条本地壳只剩两个印记还认得出来：`message_id` 以 `tmp_` 开头，或者 `from_id == "user"`。

可是用户发给 Agent 的消息，后端**不回推 SSE**（SSE 推的是收件人），`replace_tmp_with_real` 那条路永远等不到它。回填唯一通道是 5 秒轮询拉回来的真实消息——它带着同一个 `message_id` 走到 `append_new_messages` 的去重门口：

```rust
if current.iter().any(|m| m.message_id == msg.message_id) {
    continue; // 「重复」？不——那是本地壳
}
```

顺手一「跳过」，乐观壳就**永久滞留**：缺 `file_meta`、缺真实发送者、缺落库状态，语音气泡的附件摘要也迟迟不刷新。

修法是把「同 ID」分两种情况看：**同 ID 命中本地壳不是重复，是回填**——就地替换（`current[pos] = msg`），**不计入 `added`**（不触发滚到底 / 新消息提示，不打断上翻阅读）。

```rust
if let Some(pos) = current.iter().position(|m| {
    m.message_id == msg.message_id
        && (m.from_id == OPTIMISTIC_USER_ID || m.message_id.starts_with("tmp_"))
}) {
    current[pos] = msg;
    continue;
}
```

## 机制：一条 SSE 通道上的两类 payload

`/api/v1/finance/messages/sse` 这条通道现在同时承载两类 payload（共用默认 `message` 事件）：

| | 新消息 | 增量更新 |
|---|---|---|
| 结构 | `MessageListItem` | `MessageUpdateEvent` |
| 判别 | **无** `sse_kind` 字段 | `sse_kind = "message_update"` |
| 处置 | 照常上屏 | 按 `target_id` 递增 revision，**不当成消息** |

envelope 是 `{ sse_kind, target_id, kind, message_id?, patch? }`：

- `target_id`：更新目标。附件描述更新时 = 附件 ID。前端拿它去找该重拉什么。
- `kind`：**开放枚举**（`serde(snake_case)`，前端按字符串 match）。当前只有 `attachment_description`；`content_patch` 在枚举里留了位——将来卡片式增量（先发框架、持续往里推内容）不用改通道。
- `message_id?` / `patch?`：`skip_serializing_if = "Option::is_none"`，附件更新场景不用，序列化后这两键不出现，payload 保持轻量（有单测断言）。

**判别位为什么是「缺」出来的**：普通 `MessageListItem` 的 JSON 里没有 `sse_kind`，于是把它反序列化成 `MessageUpdateEvent` 会失败（必填字段缺失，有单测反过来钉住这条）。判别值必须**恰好**等于 `message_update`：缺字段、错判别值、非 JSON，全都返回「不是更新事件」走新消息链——不 panic，也不误伤。

前端的分流放在两个消费点 **按 `MessageListItem` 解析之前**：

```rust
// 对话页 pages/message/chat.rs / 工作台信息流 pages/workspace/feed.rs
if try_handle_message_update(&data, message_updates) {
    return; // 已消费：递增 revision，不当新消息上屏
}
```

放在「之前」是必须的：不然一条更新事件会被当成一条 `content` 为空的新消息上屏。判别逻辑抽成了纯函数 `parse_message_update_target`（`bump` 依赖 Dioxus runtime，纯函数不用组件作用域就能单测）；两个消费点各只加一行。

## 写入侧：转写真的写进去了才推

`listen_audio` 的附件形态：`describe_attachment` 成功之后才调 `push_description_update`——

```
listen_audio.rs  persist_attachment_transcript → true
  → MessageDelivery::push_message_update(ctx, uid, event)
      → MessagePushDal::push_json_to_sse(ctx, uid, payload)
          → sse_push_dao.push(...)
```

- `push_to_sse`（推 `MessageListItem`）现在**委托** `push_json_to_sse`：同一条 per-user 广播通道，只是不做 payload 结构绑定，序列化由调用方负责。
- **best-effort**：序列化或推送失败只 `log_warn` 返回 `Ok`——「展示增强，推送失败不影响业务主流程」。工具照常返回 `text` 与 `description_updated`。
- 只有 **`description_updated == true`** 才推；转写为空或回写失败，不推。
- 后端测试自证闭环：先 `subscribe_sse`，再 `push_json_to_sse` 一条 `MessageUpdateEvent::attachment_description`，从接收端读出原始 JSON、断言 `sse_kind` 与 `target_id` 对，`message_id` 为 `None`。

## 消费侧：revision 是失效信号，不是内容

前端挂了一条全局的**修订号总线**（`frontend/src/store/message_updates.rs`）：

```rust
/// target_id -> 累计更新次数
pub type MessageUpdates = Signal<HashMap<String, u64>>;
```

- `use_provide_message_updates` 在根组件挂一次（`main.rs` 的 `App`）；两个 SSE 消费点与气泡都从上下文取。
- 收到事件 → `bump_message_update(updates, target_id)`：计数 `saturating_add(1)`。
- 气泡读 `message_update_revision(updates, audio_id)`（0 = 从未更新），把它塞进附件详情拉取的 `use_reactive` 依赖。
- 依赖是三元的：**`(audio_id, refresh_key, revision)`** —— 各管各的时机：
  - `audio_id`：换了一段语音（正文引用变了）；
  - `refresh_key`：**乐观壳被回填**（传的是 `msg.from_id`——回填前是 `"user"`，回填后是真 uid。`audio_id` 回填前后一样，单靠它感知不到换了个人）；
  - `revision`：同一附件的 `description` 被改写了（转写回写）。

**为什么总线上存一个数字、不存文本**：

- 附件详情仍是展示事实源（与图片摘要同口径），`store` 只当**失效信号**；存了文本就有两处事实源，迟早漂移；
- 同一资源多次更新只递增计数，不缓存内容；
- 任何 `target_id` 都能挂 revision——`content_patch` 那类未来更新不用改总线。

每条事件递增一次，多次更新就多次重拉——没有做去抖 / 合批。这很便宜，且一条语音通常只有一次转写回写。

## 兜底与边界

- **SSE 是尽力而为通道**：断线（休眠 / 换网）与内存 broadcast 缓冲（100）溢出都会静默丢事件且不补发。所以 5 秒增量轮询与组件重挂载都还在——它们兜的是**新消息**不掉队；本机制消灭的是「写入晚于消息到达」这段窗口里的空摘要，不替代轮询。
- **丢事件后的详情**：转写事件若丢了，已上屏气泡只能靠重挂载（切会话再回来）或刷新页面重拉 `get_attachment`——轮询跳过同 `message_id`，不会重拉详情。
- **乐观壳的辨认是启发式**：`from_id == "user"` 或 `tmp_` 前缀这两个印记。发送成功后 `message_id` 已被改写成真 ID，只剩它们认得出「这是本地壳」。
- **`content_patch` 只是预留**：枚举里留了位、`target_id` 的通道是通用的，但没有实现。
- **更新事件不带 `message_id`**（附件场景由 `target_id` 反查）：前端用 revision 触发重拉，不直接定位气泡。
- **入口不动**：不换事件名、不开第二条 SSE 通道；两个消费点各加一行 `if … return;`。

## 一句话

「写入即上屏」没有加新通道，也没有把内容塞进推送里：写入成功就推一条带判别位的轻量事件，前端按 `target_id` 递增 revision、重拉那个唯一的事实源；轮询拉回同 ID 命中本地壳时是回填不是重复。事实源还是那一个，屏幕只是早了一拍。
