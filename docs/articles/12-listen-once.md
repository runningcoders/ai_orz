# 听过的话不必再听：转写是缓存，description 要划区

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-voice-call.html](../diagrams/ai-orz-voice-call.html) · [docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html)

前两批把语音做成一等消息类型 `Audio`，把耳朵做成神经工具：入站不自动转写，需要内容时 Agent 自己调 `listen_audio` 去听，转写写回附件的 `description`（`description_source=asr`）。上一批又让转写写回能立刻上屏。

链路跑通之后，露出三个「同一句话被听好几遍」的洞。表面上是三个 bug，根子只有一个：**转写已经是落库的事实，却没被当成缓存用；写回的方式还把别的东西一起冲掉了**。

这一批修的就是这三个洞：`description` 划区、`listen_audio` 缓存复用、唤醒资源行注入转写全文。

## 三个洞，一个根子

### 洞一：同一段音频被听两遍

一段语音进来，链路里有两个阶段都会问「它说了什么」：意图识别一次，正式唤醒再一次。两处都调 `listen_audio`，两次都是真实的 ASR —— 上游按次计费，转写却一字不差。

「已经听过了」这件事库里其实有：`description` 里就写着上一次的转写。问题在于工具每次进来都直接往下听，从不先看一眼。

### 洞二：回写把人工说明冲掉

`description` 是附件唯一的摘要字段，图片摘要、文字说明、语音转写全在里面。`listen_audio` 的旧写法是整字段覆盖（`description = transcript.trim()`）。

于是：Agent 先用 `save_attachment_description` 写下「这段语音是用户报的 bug，涉及登录页」，耳朵回写一次，这句说明没了。产物那一侧是「非空追加一段 `[语音转写]`」，`force` 重听一次就叠出两段 —— 下一次读缓存，读到的是新旧两段拼起来的脏文本。

### 洞三：模型只看见 64 字，以为内容不全

唤醒时每个附件拼一行资源行，摘要截到 64 字给模型看。语音转写往往不止 64 字：模型看到一句带省略号的「……」，合理判断「内容不全」，转头再调一次 `listen_audio`。每个阶段都这样，一段长语音能被听三遍。

## description 划区：一个标记，两个区

三个洞的解法收在同一个判据上：**`description` 划成「人工说明 + `[语音转写]` 段」两块**。

- 人工说明在前（人写的、Agent 写的都算）；
- 转写段以标记 `[语音转写]` 起、一直到结尾。

```text
人工说明：用户报的登录页 bug，附了这段语音
（可能为空）
[语音转写] 你好，那个页面上一点登录就一直转圈……
```

判据只写一处（`src/models/transcript.rs`），附件和产物共用：

| 函数 | 做什么 |
|---|---|
| `split_description` | 拆成「人工说明」与「转写段」；没有标记 → 整段人工说明、转写 `None` |
| `transcript_from_description` | 只取转写段（不截断） |
| `merge_transcript` | 保留人工说明、**替换**转写段；同一段转写 → `None`（不重写） |

标记常量走 `common::constants::message::VOICE_TRANSCRIPT_MARKER` —— 后端拆分、前端展示、渠道转写入站三处认的是同一个字面量，任一侧改了字，气泡就会显示错内容。

**历史数据怎么办**：旧格式没有标记、整段就是转写（`description_source='asr'`）。规则是：

- `AttachmentPo::voice_transcript()`：有标记 → 取段；无标记且 `description_source='asr'` → 整段当旧转写（老数据不丢缓存能力）；否则 `None`（那是人工说明，不是转写）。
- `from_voice_transcript_merged(existing, existing_source, transcript)`：`existing_source != asr` 且无标记 → 整段都是人工说明，合并时保留它；`asr` 且无标记 → 旧整段是可替换的转写段。

写回从此只换转写段：`force=true` 重听时，人工说明与 `usage` / `model` / `message_id` 一并从旧记录继承，不会被冲掉。产物侧 `models::artifact` 保留同名 re-export（`ARTIFACT_TRANSCRIPT_MARKER` / `merge_artifact_transcript` / `transcript_from_description`），旧调用方不用改。

## 缓存复用：默认不重听，`force` 才听

`ListenAudioRequest` 多了一个字段 `force`（默认 `false`）：

- **默认**：目标已有转写 → 直接返回已存的转写文本，不调 ASR；
- **`force=true`**：才重新听（转写不准 / 想换模型重听）。

```rust
// 附件
if !force && let Some(cached) = attachment.po.voice_transcript() {
    return Ok(cached_listen_response(cached));
}
// 产物
if !force && let Some(cached) = transcript_from_description(&artifact.po.description) {
    return Ok(cached_listen_response(cached));
}
```

命中缓存的响应是：`text` = 整段转写、`sentences` = `[整段]`（唯一一句）、`description_updated = false` —— 文本早就在库里，不用再写，也不再推 SSE 上屏。

工具给模型看的那段 `description` 也改了顺序：先说「已有转写会直接返回、不必再调」，再说「`force=true` 只在转写不准或想重听时传」。

## 资源行：把转写全文放到模型眼前

洞三的修法是：有转写的音频，资源行不再给 64 字预览，而是给**全文**。

```text
附件「voice-xxx.webm」 (id: att_xxx) · audio/webm · 165000 字节 · 语音转写全文：你好，那个页面上一点登录……
```

- 音频附件：`po.voice_transcript()` 拿到转写段 → 「语音转写全文：」，不截断、不带人工说明；
- 音频产物：`transcript_from_description(&po.description)` 拿到段 → 直接注入全文；
- 其余附件 / 产物摘要仍走 64 字截断（图片、文档描述通常很长，全文会挤占上下文）。

**去重**：平台自带转写（微信 / 飞书的语音）在入站时既写正文 `[语音转写] …`、又写附件 `description` 的转写段，两处文本一样。资源行再注入一遍全文，同一段话就在 prompt 里出现两次。判据取「**正文是否已含这段转写全文**」：

- 包含 → 资源行只写「转写见消息正文（无需再听）」，不重复占 token；
- 不包含（听写补的）→ 照常注入全文。

用「正文是否包含」而不是「认来源 / 认前缀」：听写补的转写正文里没有，不会被误伤；平台转写正文里已有，就只指路。

引导词也同步改了：转写若已在正文 `[语音转写]` 或资源行「语音转写全文」里给出，那就是完整转写 —— 直接用它、不要重复调 `listen_audio`；只有判断转写不准才 `force=true` 重听。另补一句：资源行里的普通摘要可能被截断到 64 字，需要全文一律用 `get_attachment`。

## 前端：图注也只显示转写那一段

`description` 划区之后，`[语音转写]` 标记和人工说明不该出现在气泡的图注里。`frontend/src/utils/transcript.rs` 的 `voice_transcript_text(description)` 只取转写段：

- 有标记 → 取 `[语音转写]` 后面的部分；段内为空 → 回退整段；
- 无标记 → 整段返回（历史数据仍能显示）。

两处调用点：语音气泡 `voice_message.rs` 拉回附件详情后用它取 description；`markdown.rs` 音频附件出 `<figure><audio><figcaption>` 时，`mime_type` 是 `audio/` 才走它，其他类型保持原样（图片摘要照旧）。

渠道平台转写也统一成同一格式：入站写 `description` 改走 `from_voice_transcript_merged("", "", transcript)` —— 新附件没有人工说明，结果就是 `[语音转写] …` 一段，后面 `force` 重听只换这一段。

## 为什么这么做，和明知不做的

- **一条判据写一处。**「人工说明 + 转写段」的拆分与合并只在 `models/transcript.rs` 一处；前端只读标记常量。两侧各写一套拆法，迟早一边认标记一边不认。
- **转写段放到结尾。** 机器写的段在末尾、人写的人工说明在前 —— `split_once` 一次就够，不需要两段都带标记。
- **缓存判据只看「有没有」。** 不判断转写内容对不对（那由 `force` 交给人 / 模型决定）。有就返回，这是缓存最便宜、也最不容易错的样子。
- **无标记的历史 asr 整段当旧转写。** 不丢老数据的缓存能力，也允许 `force` 重听把它替换掉。
- **不新增字段、不新增表。** 转写还写在 `description` 里 —— 「附件的 description 是事实源」是前两批定的口径，这一批只把它切成两块。
- **已知边界**：
  - `force=true` 重听时，若旧数据是没有标记的纯 asr `description`，重听结果写成 `[语音转写] 新文本`，旧文本不保留（它被视为旧转写）；
  - `description_updated=false` 现在有两种含义：首次转写时回写失败，或缓存命中无需回写；
  - 「正文已含全文」判据是 `body.contains(转写段)`：正文里有这段文字就不重复注入；
  - 产物没有 `description_source` 字段 —— 只靠标记判断：有 `[语音转写]` 段才当转写，否则当人工说明；
  - 资源行的 `body` 参数：锚点附件与补充消息附件传当前消息正文；`resolve_injected_images` 没有消息上下文，传 `None`，按未命中处理（照常注入全文）。

## 一句话

一个字面量把 `description` 切成两段，重听只换转写段；有缓存就不再听见；有转写就把全文摆到 prompt 里、正文已有则只指路。转写不是每次重听一次的由头，它是已经付过钱的一次事实。
