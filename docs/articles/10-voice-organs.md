# 耳朵和嘴巴：语音不是输入框的附属品

> 署名：技术负责人 · 2026-12-20
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人与人怎么交流**
> 配图：[docs/diagrams/ai-orz-voice-call.html](../diagrams/ai-orz-voice-call.html) · [docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html)

人不是只靠打字交流的。当面说话的时候，人是先听见、再听懂，想到什么就开口说；说完对方听到了，这件事才算传到。中间没有「先转成文字、存进收件箱、再读出来」这几道手续。

Agent 的语音这件事，之前一直停在「有个语音面板、能听能说」的阶段。这一批升级把它从「一个面板的能力」挪到了「Agent 这个个体的器官」：耳朵和嘴巴和大脑、小脑一样，是**可以被绑定的器官**，也是**可以被 Agent 自己调用的工具**；收到的语音是**一等消息类型**，不是文本消息的附件变体。

这篇讲这四件事各自怎么落地、为什么这么切，以及哪些边界是明知而不做的。

## 器官就是 provider 绑定：`ModelCapability` 说了算

Agent 的「哪一官」不是比喻，是 `ModelCapability` 枚举里的值：`Agent`（大脑）/ `Embedding` / `Decision`（小脑）/ `Asr`（耳朵）/ `Tts`（嘴巴）。一个 provider 记一条模型配置、带一个能力位；Agent 要用的某个器官，就是去绑这个能力位上的一条记录。

`agents` 表这一批加了三列，全部可选：

```sql
ALTER TABLE agents ADD COLUMN cerebellum_provider_id TEXT;
ALTER TABLE agents ADD COLUMN ear_provider_id TEXT;
ALTER TABLE agents ADD COLUMN mouth_provider_id TEXT;
```

- `NULL` 就是**跟随全局默认**：按能力找第一条可用记录（`status == Normal`、能力位匹配、`api_key` 非空、厂商协议支持该能力）。所以存量 Agent 一行不动，行为也不变。
- 「可用」只有一个口径：`pkg::provider::provider_record_usable`。默认选路、绑定解析、写入侧校验三处共用它 —— 以前是「三处各写一遍条件」，口径漂了没人知道。
- 写入侧是硬的：`update_agent` 拿到非法的器官绑定（记录不存在、能力位不符、不可用）直接 400，不落库。不留「先存下来，跑的时候再失败」的半成品配置。

这里有一条刻意的克制：**三列都在 `agents`，不在别处**。器官是 Agent 的身份绑定，不是一次调用的参数 —— 一次调用里换耳朵，和「这个人的耳朵是哪个」是两回事。

## 业务只说档位，协议层才说厂商参数

TTS 有个很具体的麻烦：音色参数是厂商的，而且跟模型版本系绑定。直接把它存进业务层会连着踩三个坑：

- 换模型要用户重新填音色，旧音色在新模型上可能非法；
- 兜底到全局默认模型时，绑定的音色套到默认模型上语义错误；
- 厂商参数泄漏进 DTO 和前端表单，换厂商要改上层。

所以这一批把音色做成了**标准语义档位 + 协议层翻译**，和既有的「思考强度 → `reasoning_effort`」是同一个套路：

```text
业务层（runtime_config.voice.style / API DTO / 前端）
  └─ VoiceStyle::GentleFemale | LivelyFemale | SweetFemale | WarmMale
       │  随 Agent 持久化，模型无关
       ▼
协议层 pkg::adapter::audio::resolve_tts_voice(provider, voice_style)
  └─ 按厂商翻译成下游 input.voice；没有映射就回落 provider.config().voice
```

优先级写死三条：有档位且当前厂商有映射 → 用映射音色；否则回落模型配置里的默认音色 `config.voice`（它是模型版本系必填的协议参数，不能被业务偏好盖掉职责）；两者都空 → `missing_voice` / `ConfigInvalid`，在打 transport 之前就报错。

扩展方式也是把费劲的地方关在协议层：新增标准档位 = `VoiceStyle` 追加变体 + 映射表补一行；新增 TTS 厂商 = `resolve_tts_voice` 按 `ProviderType` 加一个分支（有单测逐个核对支持 TTS 的厂商，防漏配）。上层 DTO、存储、前端选项随枚举自动列出来。`runtime_config.voice` 缺字段的老数据天然兼容 —— `Option::None` 就是跟随模型默认。

## 感官按请求现场装配，不挂 Agent 字段

`Senses` 这个结构只放**配置对象**（`ear` / `mouth` 两个 provider 配置 + `voice_style`），不持 DAO，也不进 `Agent` 结构体。装配是每次请求经 domain 门面现场做的：

- `domain::senses::ear_for(ctx, agent_id)` / `mouth_for` —— 按 Agent 的绑定解析 provider，失效回落能力默认，造出 DAO 用一次；
- `transcribe_for` / `synthesize_for` —— 业务层直接调的能力形状；
- `SensesDal::wake_senses` / `wake_default_senses` —— 解析绑定与默认的那一跳；`agent_id` 为空的无上下文调用走默认，**不伪造一个占位 `AgentPo`**。

为什么不把装配好的 `Senses` 存到 Agent 上？存了就有两条装配路径（缓存里那份和临时装的），配置一改就得想着失效它。现场装配的代价只是一两次查表，换来的是**配置变更下一次请求即生效**，不用管缓存。

## 语音消息是一等类型 `Audio`

`MessageType::Audio` 这个判别值一直有（值 3，没挪位），但以前它只是「一个枚举里的位置」。这一批给它补齐了契约，让它真的能承载一种独立的消息：

- **投递域的硬契约**：一条 `Audio` 消息必须**恰好带一个音频附件**（`FileType::Audio`），正文里**恰好一条音频引用**。少、多、非音频，一律 `InvalidRequest`。校验放在投递域（`delivery.rs`），是因为工具调用、老客户端、伪造请求都能绕过前端 —— 前端的约束只是体验，不是防线。
- **`Mixed` 归一只升级 `Text`**。正文带资源引用的 `Text` 归一为 `Mixed`，但 `Audio` 原样落库：它是带转写文字与音频引用的独立类型，播放交互和混排正文不是一回事，`Mixed` 只留给真正图文混排。
- **入站不自动调耳朵转写**。音频原件照图片的口径落成附件，需要内容时由 Agent 自己调 `listen_audio` 去听。渠道自己带的转写（比如微信语音条目里那行文本）属于免费元数据，照样写进附件 `description`，并以 `[语音转写] …` 前缀留在正文 —— 有就用，没有不补。
- **只有「唯一附件就是这段语音」才按 `Audio` 提交**。音频上传失败，或者这条入站还夹带别的附件，就降级成 `Text` —— 不能让整条消息因为契约不符被拒收。
- 正文只放语音时，`[语音]` 占位归一为空串，正文只剩 `[音频名](attachment:id)`；展示统一走 `AUDIO_ONLY_PLACEHOLDER`。

站内发语音也走同一条链：发送接口的 `voice_message: true` 映射成 `Audio`（与 `notify_only` 互斥），前端麦克风录制 60 秒上限（对齐微信），录完按普通附件上传、复用回形针/拖放的发送链路。**整段录、整段发、不预转写**：发送链路不等 ASR，也不因 ASR 失败而阻断。

## 听和说是工具：`listen_audio` / `speak_text`

器官不只是「后台能力」，还是 Agent 天生自带的神经工具（`neural`，随出生自带的包下发，tag 是 `voice`）：

| 工具 | 做什么 | 副作用 |
|---|---|---|
| `listen_audio` | 听一个音频附件或音频产物（`attachment_id` / `artifact_id` 二选一，都填或都不填直接拒） | 转写文本写回目标 `description`（附件 `description_source=asr`） |
| `speak_text` | 把一段文本朗读出来 | 音频落成 mp3 附件（`voice-<ms>.mp3`），朗读文本写该附件 `description`（`description_source=tts`），响应里给出可直接放进正文的 `[name](attachment:id)` 引用 |

两个工具的 `agent_id` 都可以省略 —— 省略就用调用方上下文里的 `ctx.agent_id()`，也就是「用你自己的耳朵 / 嘴巴」。同一套能力另外还有 HTTP 路由（`/api/v1/voice/listen` 与 `/api/v1/voice/speak`），非工具场景可以显式传 `agent_id` 指定器官。

这里的设计选择是「**按需**」：入站语音不自动转写（上面说过），因为转写不是免费的，而且很多时候并不需要 —— 模型本身支持音频输入时可以直接消费音频，不需要耳朵。需要内容的时候，Agent 自己调 `listen_audio`。转写不是独立的语音字段，**附件 `description` 就是事实源**：图注展示、检索复用，和图片摘要是同一个字段。

## 语音会话的运行态跟着 Agent 走

语音会话有些必须跨请求记住的东西：开关、正在飞的那次合成句柄、打断次数、VAD 起止计数。它们放在 `pkg::voice_session::VoiceSessionState`，挂在既有的 `AgentRuntimeStateManager` 的 `AgentRuntimeInfo.voice` 上，按 `agent_id` 取。

之前这里用的是进程级静态缓存 —— 也就是说「某个 Agent 的会话状态」存在一张全局表里。改成挂 Agent 运行态之后，Agent 被回收（删掉、测试清理）时 `Drop` 会把在飞的合成中止，不留 detached 任务继续打下游；bridge 也变成每次请求现场装配、共享同一份会话状态，而不是自己持一堆 `Atomic` / `Mutex`。

## 为什么这么做，和明知不做的

- **不自动 ASR**：发送与入站链路都不等转写结果，就没有额外的同步耗时；转写失败也不影响消息本身到达。代价是「消息里有段语音，但正文没写它说了什么」——这是有意的，需要内容的人自己调 `listen_audio`。
- **一条语音只能一个附件**：和微信同口径。规则简单，前端录制/上传/发送全程都能拦住（录音前拒普通附件、附件上传中不让录、待发送期间拦回形针/粘贴/拖放），后端契约再兜一层。
- **60 秒上限**：对齐微信的语音时长；到点自动停止并上传。再长就该走文件，不该是一条语音。
- **音色是偏好，不是协议参数**：`config.voice` 仍是模型版本系必填的协议参数（模型默认音色），`VoiceStyle` 是 Agent 的业务偏好，两者职责分开，谁也不覆盖谁。
- **已知边界**：`speak_text` 产出的附件是 mp3（`TTS_AUDIO_MIME=audio/mpeg`），TTS 的流式下行仍走语音通话那条 SSE 链路；`listen_audio` 听产物时，产物没有 `description_source` 字段，转写只能并入已有说明（空则直写、非空追加、已含转写不重写）。

## 一句话

耳朵和嘴巴这一批没加新花样，只是把已有的零件放进它们该在的位置：绑在 Agent 身上（`agents` 三列 + 共享可用性口径），说人话（标准音色档位，厂商参数留在协议层），听和说是 Agent 自己的工具（`neural`），语音是消息的一种（`Audio` 一等类型，投递域守契约）。
