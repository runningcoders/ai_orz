---
kind: 设计决策
module: 02-Agent运行时
name: organ_standard_config_design
title: 器官标准配置与协议层翻译设计
status: 现行
scope:
- common/src/enums/voice_style.rs
- common/src/api/agent.rs
- common/src/api/voice.rs
- common/src/constants/message.rs
- src/models/agent.rs
- src/models/artifact.rs
- src/models/transcript.rs
- src/models/senses.rs
- src/service/domain/senses.rs
- src/service/dal/senses.rs
- src/service/dal/brain.rs
- src/service/dal/model_provider.rs
- src/service/dao/model_provider/
- src/service/dao/audio/tts.rs
- src/pkg/adapter/audio.rs
- src/pkg/provider/audio.rs
- src/pkg/provider/mod.rs
- src/pkg/voice_session.rs
- src/pkg/agent_runtime_state.rs
- src/service/domain/runtime/awakening.rs
- src/handlers/voice/
- src/handlers/hr/agent/update_agent.rs
- src/producer/message_channel.rs
- src/handlers/finance/message/send_message_to_agent.rs
- src/models/attachment.rs
- src/models/message.rs
- common/src/enums/message.rs
- frontend/src/api/voice.rs
- frontend/src/components/voice/
- frontend/src/components/chat/voice_message.rs
- frontend/src/components/chat/input_area.rs
- frontend/src/hooks/use_voice_message.rs
- frontend/src/components/chat/rich_message.rs
- frontend/src/components/chat/message_bubble.rs
- frontend/src/utils/message.rs
- frontend/src/utils/sse_events.rs
- frontend/src/utils/transcript.rs
- frontend/src/components/markdown.rs
- frontend/src/store/message_updates.rs
- frontend/src/pages/message/chat.rs
- frontend/src/pages/workspace/feed.rs
- frontend/src/utils/mention.rs
- frontend/src/pages/hr/agent_detail.rs
- common/src/api/message.rs
- src/service/dal/message_push.rs
- src/service/domain/message/delivery.rs
related:
- 02-Agent运行时/B-落地方案/Provider协议层与能力DAO解耦重构.md
---

# 器官标准配置与协议层翻译设计

## 背景

Agent 的器官（大脑/小脑/耳朵/嘴巴）通过 provider 绑定选模型，未绑定或绑定失效时回落全局默认。
若器官的特殊配置直接存下游参数（例如 TTS 音色标识 `input.voice = "Cherry"`）：

- 切换模型需要用户重新配置，旧值在新模型上可能非法；
- 回落全局默认模型时，绑定模型的参数套到默认模型上语义错误；
- 厂商参数泄漏进业务层 DTO 与前端表单，换厂商要改上层。

## 设计：业务标准档位 + 协议层翻译

对齐「协议层按厂商把语义翻译成具体 wire 参数」的既有做法（参考 `ThinkingIntensity` → `reasoning_effort`）：

```text
业务层（Agent runtime_config / API DTO / 前端）
  └─ 标准语义档位：VoiceStyle::GentleFemale / …（模型无关，随 Agent 持久化）
       │  Senses.voice_style（装配时带出，不改写 provider 配置）
       ▼
业务 DAO（TtsDaoImpl）
  └─ 透传标准档位，不解析厂商参数
       ▼
协议层（pkg::adapter::audio::resolve_tts_voice）
  └─ 按 provider 厂商翻译为下游 input.voice；无映射回落模型默认 config.voice
```

### 契约

1. **业务层只存标准档位**：`VoiceRuntimeConfigInfo.style: Option<VoiceStyle>` /
   `VoiceRuntimeConfig.style: Option<VoiceStyle>`；不出现厂商音色标识。
   `None` = 跟随模型默认音色。
2. **DAO 只透传**：`TtsDaoImpl` 携带 `Option<VoiceStyle>`（`SensesDal::mouth_dao` 从
   `Senses.voice_style` 注入），不修改 `ModelProviderPo.config`。
3. **协议层唯一翻译点**：`resolve_tts_voice(provider, voice_style)` 优先级：
   - 有标准档位且当前厂商有映射 → 映射音色（切换模型/兜底默认模型时配置仍可翻译）；
   - 否则回落 provider 配置 `config.voice`（模型版本系必填的协议参数）；
   - 两者皆空 → `missing_voice` / `ConfigInvalid`（判据 O7）。
4. **扩展方式**：新档位 = `VoiceStyle` 追加变体 + 协议层映射表补一行；新厂商 =
   `resolve_tts_voice` 按 `ProviderType` 扩表。上层 DTO/存储/前端选项随枚举自动列出
   （前端用 `VoiceStyle::ALL` / `code()` / `label()`）。

### 当前映射（DashScope / Qwen TTS）

| 标准档位 | `VoiceStyle` | 下游 `input.voice` |
|---|---|---|
| 温柔女声 | `gentle_female` | `Serena` |
| 活泼女声 | `lively_female` | `Cherry` |
| 甜美女声 | `sweet_female` | `Chelsie` |
| 温暖男声 | `warm_male` | `Ethan` |

未列出的厂商/模型由 `resolve_tts_voice` 回落模型默认 `config.voice`。

## 器官装配与运行时边界

- **可用性统一口径**：一条 provider 记录能否作为某能力（小脑 `Decision` / 耳朵 `Asr` /
  嘴巴 `Tts`）的目标，统一走 `pkg::provider::provider_record_usable` —
  `status == Normal`、`capability` 匹配、`api_key` 非空、`supports_capability` 协议已实现。
  默认选路（`ModelProviderDao::get_default_provider_by_capability`）、绑定解析
  （`dal::model_provider::resolve_bound_or_default_provider`，小脑与耳朵/嘴巴共用）与写入侧
  （`update_agent` 校验器官绑定，非法绑定直接 400 不落库）共用同一函数，避免三处口径漂移。
- **不挂 Agent 字段**：`Agent` 不保存装配好的 `Senses`；感官按请求经 domain 门面
  （`domain::senses::{ear_for,mouth_for,transcribe_for}`）现场装配，配置变更下一次请求即生效。
  `agent_id` 为空的无上下文调用走 `wake_default_senses`（全局默认），不伪造占位 `AgentPo`。
- **语音会话运行态载体**：每 Agent 的启停 / 在飞合成句柄 / 控制计数放在
  `pkg::voice_session::VoiceSessionState`，由既有 `AgentRuntimeStateManager` 的
  `AgentRuntimeInfo.voice` 持有（`voice_state(agent_id)` 获取，`remove(agent_id)` 时中止在飞
  合成并回收）。`handlers::voice::bridge` 每次请求现场装配网关 DAO + 取该 Agent 的会话状态
  构造 `ReflexAudioBridge`，**不新增进程级 `HashMap<agent_id, _>` 注册表**，也不缓存 DAO。
  前端 TTS 流与控制帧以 query 携带 `agent_id`（控制帧 body 仍严格等于 `{kind}`），
  保证打断与计数按 Agent 隔离。
- **入站语音消息形态**：producer 以 `MessageType::Audio` 提交（**不归一为 `Mixed`**）——
  语音是一等消息类型，播放交互与普通混排正文不同。音频上传为附件，`content` 仅为
  音频附件引用 `[音频名](attachment:id)`（**第一个 attachment 引用即语音音频**）与可选附言；
  producer **不自动调用 ASR**。仅当渠道自带转写（`platform_transcript`）非空时才把转写
  以 `[语音转写]` 段写入附件 `description`（与图片摘要同字段，`description_source=DESCRIPTION_SOURCE_ASR`）
  并以 `[语音转写] …` 前置进正文；没有平台转写时 `description` 留空，由 Agent 需要时调用
  `listen_audio` 工具按需听取并回写（见下文「器官即工具」）。投递域只把 `Text` 按资源引用
  升级为 `Mixed`，`Audio` 原样落库。前端按 `Audio` 走专用语音气泡（共享组件
  `VoiceMessageBody`：原生音频播放器 + 拉取附件 `description` 作图注；划区后经
  `utils::transcript::voice_transcript_text` 只取 `[语音转写]` 段，不把人工说明和标记显示
  给用户，历史无标记整段兼容；尚无摘要时仅展示播放器；`voice_message_view` 统一拆解并
  兼容历史存量 `content=附件 id` + `file_meta` 形态）。
  Markdown 资源层对任意 `attachment:` 引用按 MIME 分派：位图出
  `<figure><img><figcaption>`、音频出 `<figure><audio><figcaption>`（音频附件图注同样只取
  转写段；其余摘要与图片同字段同图注口径）、其余文件出下载 chip。`Mixed` 只留给真正的
  图文/多资源混排（如文本里夹一段 mp3 附件 + 提示词）。
- **输入框语音消息录制**：共享输入区（`ChatInputArea`）麦克风按钮经
  `components/voice/runtime.rs::ClipRecorder`（`web_sys` 音频 API 唯一落点）整段录制，
  停止后由 `hooks/use_voice_message.rs` 以普通附件上传（`purpose=message`）；Blob type 显式
  `ASR_CONTAINER_MIME`（`audio/webm;codecs=opus`），**不能按 `.webm` 后缀推断**（后缀表映射
  `video/webm`，会被归成视频附件）。上传结果进 `pending_attachments`，复用回形针/拖放
  附件的发送链路等用户点「发送」；录音/上传期间发送入口（按钮与快捷键）统一禁用。
  **语音消息特化（参考微信）**：一条语音消息只能有一个语音附件——待发送列表里语音附件
  独占（录音前拒有普通附件 / 附件上传中；录音与语音待发送期间拦截回形针/粘贴/拖放），
  发送请求带 `SendMessageToAgentParams.voice_message=true`，handler 映射
  `MessageType::Audio`（与 `notify_only` 互斥），投递域 `send_to_agent` 校验「恰好一个
  音频附件（`FileType::Audio`）+ 正文恰好一个音频引用」不满足直接 `InvalidRequest`；前端
  乐观消息走 `build_optimistic_voice_msg`（`MSG_AUDIO` 专用语音气泡，零 `Mixed` 写入）。
  **长度上限 60 秒**（对齐微信）：`use_voice_message_composer` 计时任务每 250ms 刷新已录秒数，
  到达 `MAX_VOICE_RECORDING_MS` 自动停止并上传。
  **站内语音不预先转写**：发送 handler `send_message_to_agent` 与入站 producer 都不自动
  做 ASR；音频原件作为附件落库、正文仅引用 +（可选）用户附言。Agent 需要听到内容时自行
  调用 `listen_audio` 工具按需转写（转写写回附件 `description`），发送链路不等 ASR、失败
  也不阻断。模型本身支持音频输入时可直接消费音频，无需耳朵。

## 器官即工具（耳朵 / 嘴巴）

除大脑（思考）与小脑外，其余器官都是信息输入/输出转换层，统一封装为
`#[register_handler_tool(..., neural)]` 的神经工具（tags 含 `neural`，随 `BASE_AGENT_PACKS`
默认对 Agent 可用），由 Agent 在需要时自行决定调用；器官能力方法仍保留在 domain 门面
（`domain::senses`）与 handler 层，前端/外部也可直接调用 HTTP 路由（非工具场景可显式传
`agent_id` 指定器官，空则回落全局默认）。工具调用默认取调用上下文里的 `ctx.agent_id()`。

- **耳朵 `listen_audio`**（`src/handlers/voice/listen_audio.rs`，POST `/api/v1/voice/listen`）：
  接收 `ListenAudioRequest{attachment_id?, artifact_id?, agent_id?, force?}`，`attachment_id` /
  `artifact_id` **二选一**（多余或缺失直接 `InvalidRequest`）；`force` 默认 false。
  - **缓存复用（默认）**：目标已有转写且 `force != true` 时直接返回已存转写段、跳过 ASR——
    附件走 `AttachmentPo::voice_transcript()`（优先取 `[语音转写]` 段；历史无标记且
    `description_source='asr'` 的整段也算转写），产物走 `models::transcript::transcript_from_description`
    （`models::artifact` 保留同名 re-export 兼容旧调用）。这样意图识别阶段与正式唤醒阶段
    对同一段音频的两次调用，只有第一次产生真实 ASR。仅当转写不准或需换模型重听时才传
    `force=true` 强制重听并替换。命中缓存的响应 `sentences` 为整段唯一句、
    `description_updated=false`（不再推 SSE）。
  - 附件形态（未命中缓存）：`get_attachment(include_file_content=true)`（按
    `root_user_id == ctx.uid()` 校归属），要求 `FileType::Audio` 且字节非空；经
    `senses::transcribe_for(ctx, agent_id, bytes)` 调该 Agent 的耳朵（未绑定/失效回落全局
    默认）做 ASR；成功后 `describe_attachment(AttachmentDescriptionUpdate::from_voice_transcript_merged(...))`
    把转写写回附件 `description` 的 `[语音转写]` 段（`description_source=asr`）：**人工说明保留、
    只替换转写段**，并继承原有 `usage` / `description_model` / `description_message_id`，
    `force=true` 重听不会冲掉先前 `save_attachment_description` 写下的内容；回写失败只 warn 不报错。
  - 产物形态（未命中缓存）：`artifact_manage().get(ctx, id)`（内部校验项目访问），要求音频
    产物；按 `artifact.resolve_file_abs_path(base_data_path)` 定位（`GeneratedContent` 在
    artifacts 目录、`Attachment` 来源在附件目录）读盘后 ASR；成功后 `update_artifact(description)`
    把转写并入已有说明（`models::transcript::merge_transcript`：一律带 `[语音转写]` 标记——
    空描述直接写、非空保留说明并替换转写段、已含同一段不重写；ArtifactPo 无
    `description_source` 字段，靠标记判定是否已转写）。读盘/类型不符均 `InvalidRequest`。
  - 响应 `ListenAudioResponse{text, sentences, description_updated}`；`description_updated=false`
    在首次转写时表示摘要回写未成功，在缓存命中时表示无需回写。
- **description 划区（单一判据）**：附件与产物共用 `src/models/transcript.rs`——
  `TRANSCRIPT_MARKER="[语音转写]"`、`split_description()` 拆「人工说明 + 转写段」、
  `transcript_from_description()` 提取、`merge_transcript()` 合并（保留人工说明、替换旧段）。
  平台自带转写入站时也走 `from_voice_transcript_merged("", "", transcript)` 写同一格式。
- **资源行完整注入**：唤醒的资源行（`runtime::awakening::resolve_message_resources`）对
  音频附件经 `AttachmentPo::voice_transcript()` 取转写段、对含转写段的音频产物经
  `transcript_from_description()` 取转写段，注入「语音转写全文：{完整转写}」，**不截断**、
  **不带人工说明**——转写段本身就是完整事实源，截到 64 字只会让模型误判内容不全而重复听写。
  其余附件/产物摘要仍按 64 字截断（图片/文档描述冗长）。
  **去重**：平台自带转写在入站时既写正文 `[语音转写] …`、又写附件 description 转写段，正文已含全文；
  资源行用「正文是否包含转写段全文」判定，命中则只给「转写见消息正文（无需再听）」轻
  提示、不重复注入——避免同一段转写正文一遍、资源行一遍白占 token。听写补的转写正文里没有，
  仍注入全文（去重不误伤这条路径；补充输入附件无 message 上下文，按未命中处理）。
  引导词明确：资源行已带「语音转写全文」或正文已带 `[语音转写]` 都直接用、无需重复
  `listen_audio`；仅转写不准才 `force=true` 重听；普通摘要需全文用 `get_attachment`
  （返回完整 description）。勿依赖截断预览拼全文——它是导航提示，不是内容载体。
- **嘴巴 `speak_text`**（`src/handlers/voice/speak_text.rs`，POST `/api/v1/voice/speak`）：
  接收 `SpeakTextRequest{text, agent_id?}`；`text` trim 非空、需 `ctx.uid()`；经
  `senses::mouth_for(ctx, agent_id)` 装配 TtsDao 并 `synthesize` 拼接全流；产物音频落为
  附件（`purpose=message`、MIME `TTS_AUDIO_MIME=audio/mpeg`、文件名 `voice-<ms>.mp3`），
  以朗读文本写附件 `description`（`AttachmentDescriptionUpdate::from_speech_text`，
  `description_source=tts`，失败只 warn）；响应
  `SpeakTextResponse{attachment_id, name, mime_type, size, reference}`，其中
  `reference = [name](attachment:id)` 可直接并入消息正文。
- 发送/入站链路不再自动预转写：`SendMessageToAgentParams.voice_message=true` 仍由 handler
  映射 `MessageType::Audio`，投递域契约不变（恰好一个音频附件 + 正文恰好一个音频引用）。

### 写入即上屏：消息增量更新事件

器官工具在消息落库**之后**继续改写关联资源（耳朵把转写写进附件 `description`），
前端若只在消息到达时拉一次详情就成了「只读到空摘要」。为此在消息 SSE 通道上增加一类
通用增量更新事件（`common::api::MessageUpdateEvent`），承载「已上屏资源的后续变更」：

- envelope：`{sse_kind:"message_update", target_id, kind, message_id?, patch?}`。普通新消息
  payload 无 `sse_kind`，前端据此把两类事件分流（两个消费点：对话页 `pages/message/chat.rs`
  / 工作台信息流 `pages/workspace/feed.rs`，均在按 `MessageListItem` 解析前先过
  `utils::sse_events::try_handle_message_update`）。
- `kind` 开放枚举（前端按字符串 match）：当前 `attachment_description`（附件描述更新，
  `target_id=attachment_id`），预留 `content_patch` 支撑未来的卡片式增量更新
  （先发框架、持续推内容，如飞书卡片）。
- 写入侧：`listen_audio` 附件形态在 `describe_attachment` 成功后，经
  `message::domain().delivery().push_message_update(ctx, uid, event)` 推一条事件给归属用户
  的所有 SSE 连接（best-effort，失败只 warn 不影响工具返回）。
- 消费侧：全局 `store/message_updates.rs` 按 `target_id` 维护 revision 计数（`bump` 递增），
  `VoiceMessageBody` 把 `audio_id` 对应的 revision 纳入附件详情拉取的 `use_reactive` 依赖，
  收到更新即重拉 `get_attachment` 并刷新图注——附件详情仍是展示事实源，store 只当失效信号，
  不缓存内容，避免两处事实源漂移。
- 兜底关系：SSE 是尽力而为通道，5s 增量轮询与组件重挂载仍是兜底；本机制消灭的是
  「写入晚于消息到达」这段窗口内的空摘要，不替代轮询。

## 边界

- Provider 级 `ModelProviderConfig.voice` 保留：它是模型版本系必填的协议参数（模型默认音色）；
  Agent 级 `VoiceStyle` 是业务偏好，二者职责分离。
- `Senses` 不持有 DAO，DAO 构造点仍在 `SensesDal::mouth_dao`；语音会话运行态复用既有
  `AgentRuntimeStateManager` 载体，不新建进程级静态注册表。
- 语音转写口径：附件 `description` 是事实源（图注展示 / 检索复用），不新增独立语音字段
  或附件专用表；description 统一划区为「人工说明 + `[语音转写]` 段」，只有该段可被
  `force=true` 重听替换，其他信息（含 usage / model / message_id）不覆盖。转写不再发生
  在发送/入站链路：正文 `[语音转写]` 只来自渠道自带转写；`listen_audio` 工具按需 ASR 并
  回写附件转写段（`from_voice_transcript_merged`，来源 `asr`），`speak_text` 产出的音频
  附件写朗读文本（`from_speech_text`，来源 `tts`）。
- 发送/入站链路不等待 ASR，无额外同步耗时；器官工具是否被调用由 Agent 自主决定。
  工具调用 ctx 未带 `agent_id` 时回落全局默认器官（不会报错）。
- 新增 TTS 厂商须同步扩展 `resolve_tts_voice` 分发与厂商音色翻译表
  （单测 `every_tts_provider_maps_standard_voice_style` 逐个核对支持 TTS 的厂商防漏配）。
- 未来其他器官的专属配置（耳朵/小脑）沿用同一契约：标准语义档位 + 协议层翻译表。
