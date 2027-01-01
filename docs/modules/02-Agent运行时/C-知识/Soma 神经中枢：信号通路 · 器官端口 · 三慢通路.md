# Soma 神经中枢：信号通路 · 器官端口 · 三慢通路

> **⚠️ 现行口径（2026-12-29 架构迁移后）**：旧图引擎 `pkg/think_path` 与旧编排层（`graph_runtime` / `legacy_awaken` / `legacy_settle` / `lifecycle` / `think_round` / `reflex_graph` / `think_loop`）已整批删除（commit `03f57681`）。凡以这些模块为前提描述的旧页面（如《运行时领域》的思考循环段、《think_path 图引擎》与 A-设计里的思考图引擎设计）只作**历史留档**，现行实现以本页为准。本页不重复旧引擎的黑板/仲裁/蓝图设计，只写**现在是什么**。

## 一、两层分工：机制不认识业务

| 层 | 目录 | 规模 | 管什么 |
|---|---|---|---|
| 机制层 `soma` | `src/service/domain/runtime/soma/` | 13 文件 / 约 3.7k 行 | 信号通路、收件箱、按 Run 调度、取消令牌、观察者——**不认识业务 schema**，不依赖 `pkg::neuro` 协议信号，不直接发 AOP 事件 |
| 业务层 `soma_business` | `src/service/domain/runtime/soma_business/`（含 `reflex/` 子目录） | 约 40 文件 / 约 13.7k 行 | 有机体信号与动作、路由、器官实现（消息传感器 / 思考会话 / 神经大脑 / 工具端口 / 效应器）、组合根与宿主 |

业务层不持有跨组件引用：传感器只产出信号，会话只读写收件箱并 `emit`，全部经中枢寻址与调度。

## 二、机制层：一个中枢 + 七个端口

- **中枢**：`Soma<S, A>`（`SomaBuilder` 装配出的不可变机制）/ `SomaSystem<S, A>`（某个 Agent 的常驻实例，持有活跃 Run 表、收件箱、取消令牌与传感器任务）/ `SomaRun`（一条通路的一次 Run 数据）/ `RunContext` + `SignalSink`。
- **端口（trait）**：`Guard`（门控）/ `Router`（路由）/ `Processor`（长活会话的处理器）/ `Session`（会话本体）/ `ToolPort`（工具派发）/ `Sensor`（输入源）/ `Effector`（动作外发）/ `Observer`（旁路只读监听，panic 隔离）。全部面向 trait 编程。
- **信号契约**：`SomaSignal` = 去向 `Destination`（`Auto` 走门控+路由；`Tool` 直投 ToolPort；`Reply` 按 correlation 回投发起 Run）+ 投递策略 `Delivery` + 关联 `correlation`。`Delivery::Latest` 满覆盖最旧（外部消息 / 反射帧批），`Delivery::Lossless` 独立优先队列、满则拒绝并计数（**工具回执强制无损**）。
- **收件箱容量**：`DEFAULT_INBOX_CAPACITY = 64`，`DEFAULT_LOSSLESS_INBOX_CAPACITY = 64`。慢会话只影响自己，不反压中枢。
- **取消**：`CancelToken` 独立于信号队列（即时打断，不排队）。
- **轨迹**：`SomaTraceObserver` 以中枢事件为行写穿 `{base}/agents/{agent_id}/soma_trace/{YYYYMMDD}.jsonl`（单文件超 64 MiB 后按行边界滚到 `{YYYYMMDD}-002.jsonl` / `-003` …，查询侧按 (日期, 分片序号) 顺序读；分片只封顶单文件、不限制当日总量）（事件粒度：`run_started` / `action_emitted` / `tool_dispatched` / `tool_replied` / `run_finished`）。

## 三、业务层：信号、动作、路由

- **`OrganismSignal`**（`soma_business/signal.rs`）：`Message`（外部消息，`Delivery::Latest`，正文以 messages 表为事实源）/ `ReflexFrame`（反射帧批）/ `ToolCall` / `ToolResult`（带 `produced` 产出资源）/ `Settle`（沉睡沉淀）/ `ReflexGuidance`（反射旁路大脑）/ **`Utterance`（语音一次发言的全文，走 `Lane::Think`）/ `VoiceStream`、`VoiceTurnCommitted`（语音控制面，走 `Lane::Voice`）**。
- **`OrganismAction`**（`soma_business/action.rs`）：`ThinkDelta`（流式增量）/ `ThinkRound`（一轮完成：轮次、推理、正文、强度、工具数、用量、耗时）/ `ReflexOutput` / `Reply`（带 `produced`）/ `ToolCall` / **`VoiceTurn`（一次发言提交）/ `VoiceSpeechEnd{voice_id}`（think 结束冲口尾句，无正文）** 等。动作只表达「要对外发什么」，怎么投影由效应器决定。
- **`OrganismRouter`**（`soma_business/router.rs`）：`Message → Lane::Think`、`ReflexFrame → Lane::Reflex`、`Settle → Lane::Settle`、`ReflexGuidance → Lane::ReflexBrain`、**`Utterance → Lane::Think`（一次发言 = 一条消息的输入单位）、`VoiceStream | VoiceTurnCommitted → Lane::Voice`（耳器官常驻会话）**；`ToolCall` / `ToolResult` 误入路由时 `Ignore`（不走业务路由）。

## 四、三条慢通路共用同一个轮次内核

`round_runner::run_round`（`soma_business/round_runner.rs`）一次流式模型调用 = 一个 `RoundTurn`（`Final` / `ToolCalls` / `Cancelled` / `Failed`）。三条慢通路的会话各自持状态，共享这个内核：

| 通路 | 入口文件 | 怎么被唤醒 | 结果 |
|---|---|---|---|
| 常规思考（Awaken → Think） | `soma_business/think_session.rs`（`ThinkProcessor`） | `Lane::Think`，由消费层 `wake_with_soma` 提交 `OrganismSignal::Message` | `OrganismAction::Reply` 交效应器；`RunReport` 回传 |
| 沉睡沉淀（Settle） | `soma_business/settle.rs`（`run_settle` / `SettleRequest`） | `awakening.rs` 调 `soma_business::settle::run_settle` → `Lane::Settle` | 终态 Final 才写 Trace 并标 Settled；溢出/超轮次/取消的批次保持 Active 交给下一次 |
| 反射旁路大脑（ReflexGuidance） | `soma_business/reflex_brain.rs`（`run_guidance`） | `reflex_guidance.rs` 调 `soma_business::reflex_brain::run_guidance` → `Lane::ReflexBrain` | Final 正文经完成句柄回传；溢出压缩上限沿用旧蓝图 4 次 |

**工具就绪即派（2027-01-01，T1 `f47af68b` + T2 `aad51630`）**：工具调用的派发时机从「轮末拿到完整 `tool_calls` 才派」提前到「流式参数一闭合就派」。

- **端口**：`ThinkBrain::stream` 的第 3 参从 `on_delta` 换成 `on_event: &dyn Fn(ThinkStreamEvent)`；`ThinkStreamEvent::{Delta(ThinkDelta), ToolCallReady(ToolCallRequest)}`（`think.rs`）。`neural_brain.rs` 删掉吞信号的 `Some(_) => {}` 改穷举匹配。
- **唯一闭合判据**：`openai::tool_call_ready(id, name, arguments)` = id/name 非空 + `arguments` 可 `serde_json::from_str::<Value>`；chat_completions（`neural.rs`）与 responses（`responses.rs`）两个口味共用，不另立第二套。
- **两个口味的槽位**：chat 按 `index`；responses 按 `item.id`（缺则 `output_index`）归并（Responses 无 chat 的 `index` 语义），每槽 ready 闸门只发一次。双方都发同一个 `NeuralSignal::ToolCallReady`。
- **内核**：`run_round(..., early_dispatch: bool)` 收到 `ToolCallReady` 就在 `on_event` 里 `emit_signal(OrganismSignal::tool_call(...))`（按 id 去重、`cancel.is_cancelled()` 后不派新调用、`call.id` 空跳过），并把已派 id 放进 `RoundStep.early_dispatched`。
- **开关只 Think 传 true**：`settle.rs` / `reflex_brain.rs` 传 `false` —— 它们自己轮末 `awaiting.clear()+insert`，开了会二次派发同一 `call_id`（工具重复执行 + 回执落「未在等待中」）。关闭时行为与未引入该能力前一致。
- **终态才是事实源**：`think_session` 在 `RoundTurn::ToolCalls` 按 id 对账（已派不重派 / 未派补派 / `name` 或 `arguments` 不一致以终态为准并 warn / 早派但终态无的 id warn）；`response.completed` envelope 与 `parse_response_object` 装配零改动。
- 已知边界：`responses.rs` 的槽位若「added 无 `item.id` 而后到 delta 带 `item_id`」会另起槽（极端上游形态，靠终态兜底）；早派工具批 > `DEFAULT_LOSSLESS_INBOX_CAPACITY`(64) 并发时回执进 inbox 会 Rejected（既有容量语义）。

快通路（反射帧）在 `soma_business/reflex/`：`ReflexFrameSensor` → `ReflexProcessor` → `ReflexOutputEffector`，状态机与宿主在 `reflex/state.rs`、`reflex/host.rs`。

**语音耳/口器官（2026-12-31，T9 `bc48fedc` + T10 `62de85d3`）**：`soma_business/voice/`。

- **耳（`VoiceProcessor`，`Lane::Voice` 常驻会话）**：收 `VoiceStream` / `VoiceTurnCommitted` 控制面 + 段级音频 → 段级 `Utterance`（seq 递增、uncommitted 缓冲）→ 拼全文 `emit` `Utterance` 到 `Lane::Think` → `cx.cancel_lane(Lane::Think)` 做 **barge-in** → 一次发言提交点 `VoiceTurn`（`VoiceTurnEffector` → `RuntimeVoiceTurnCommitter` 落消息 `id = "voice:{voice_id}:{seq}"`）。`VoiceEarState` 槽位在 `OrganismHost` 与组装器间共享同一份；`call_session.rs` 已退化为 `CallWsPipe`。
- **口（`VoiceOutputEffector`，效应器）**：**只吃 `ThinkDelta`（token 流）** → `SentenceCutter` 句读（终止符优先 → 超 `max_chars` 软停顿优先 → 无标点硬切）→ 整句走**既有 TTS 流**（`dao/audio/tts.rs::synthesize_stream` 逐块吐，**不聚合、不新增第二份 TTS 实现**）→ WS 帧 `{"kind":"speech","sentence":n,"audio":b64,"seq":k,"last":bool}`。**大脑 schema 不加 `speech` 字段**（嘴和耳都是编解码，不污染大脑）。阈值可配：`common::config::VoiceConfig`（`sentence_terminators` 默认 `。！？；.!?;\n` / `speech_max_chars` 默认 120）——「预算不是魔法数」。
- **三个机制细节**：① 中枢 `enqueue_action` 按「**第一个 supports 独占**」派发 → 口效应器注册顺序必须在 `ThinkOutputEffector` 之前（有回归测试锁住）；② 「think 结束冲尾句」用无正文动作 `OrganismAction::VoiceSpeechEnd{voice_id}`（`think_session` 三连发 `VoiceTurn → VoiceTurnCommitted → VoiceSpeechEnd`）；③ 口只在 `run.voice_id` 为 `Some` 时工作（非语音 run 不误触发）。

**视觉帧通道（2027-01-02，视频通话 v1：后端 `dev/vision-think-inject` + 前端两单）**：`pkg/adapter/vision_wire.rs` + `soma_business/vision_frame.rs`。

- **一条 WS binary 通道，两个魔数分道**：上行 `[4B "ORZV"][1B kind][JPEG payload]`（kind `0x02` 摄像头 / `0x03` 屏幕；`0x01` 下行云端画面**预留不实现**、`0x80+` 扩展位）。为什么用正向魔数判别：同一 binary 通道上行的还有 EBML 音频片（`1A 45 DF A3`，`voice/segmenter.rs` 靠它切段），**首字节不能被 kind 占用**，所以 `call_session.rs::on_binary` 先 `classify_uplink`——帧长 ≥ 5 且前 4B == ORZV 才算视觉帧，否则原样走 `ear.send_audio(bytes, now_ms)`（一行未改，含背压语义）。
- **摄取层 / 消费层分层：摄取只做协议级校验**（魔数 / 长度 / kind / 槽内存上限，payload > `common::mime::MAX_VISION_IMAGE_BYTES` → dropped 计数丢弃）；**mime 白名单与张数上限属于消费层**（今天＝Think 直注，走 `awakening::image_part_admission`；将来眼器官 `Lane::Vision` 接入判据不同，**摄取层一行不改**）。
- **帧槽 latest-wins，视频路径绝不 await**：每通话会话 × 每源（摄像头 / 屏幕）一槽 `VisionFrame{source, mime_hint, bytes, captured_at}`，挂在 `VoiceEarSlot` 上；新帧覆盖旧帧、不排队不背压——视觉是**状态流**不是事件流（与音频「丢一片少一个字」相反）。写入是同步方法，**不许 await**（否则帧积压会反压 WS 读循环、阻塞音频）。
- **消费：Think 装配前快照 → 直注 ImagePart，不落盘、不建 attachment**：`soma_business/context.rs::open()` 先 `snapshot()` 一次（clone 后不持锁跨 await）→ `frames_to_image_parts` 逐帧复用**同一道** `awakening::image_part_admission`（base64 STANDARD → `ImagePart`）→ `render()` 与既有附件图**合并共享同一份预算**（`common::mime::MAX_VISION_IMAGES` = 4 张 / 单帧 `MAX_VISION_IMAGE_BYTES` = 10MB，附件图先、视觉帧后；有图 `user_multimodal` / 无图 `user`）。槽空 ⇒ 零注入零 token，行为与现状一致；trace 只记张数 + 来源 + 字节数（`describe_frames`），**base64 不进 trace**。
- **收尾与计数**：`on_closed` 在 `ear.close()` 前清槽；`CallStats` 加 `vision_frames_in` / `vision_dropped` / `vision_injected`；前端 `release_vision` 在 `release_mic_after_tail` **之前**同帧停抽帧（摄像头灯 / 屏幕共享条立刻灭，不等麦克风 tail）。
- **前端侧**：`frontend/src/components/voice/vision.rs`（纯逻辑：帧头打包 / 下行解析 / `VisionPolicy` 3s 节拍 / `FrameScheduler`）、`runtime.rs`（`VisionFramePump`：640×360 canvas + `toBlob('image/jpeg', 0.5)`，**第三参必须是数字 quality**——传 `{quality}` 对象会被 WebIDL 静默忽略、回落 0.92，帧体积约 2.9 倍）、`call.rs`（`push_vision_frame` 复用 `send_binary` 出口 + 超限/空帧丢弃计数）、`hooks/use_web_socket.rs`（下行 binary 分流）。MAD 变化门控只留 `ChangeGate` 接口位（默认 `None` 全通），v1 不开。
- **眼器官接缝（未建）**：`soma/signal.rs::Lane` 可扩 `Lane::Vision`、`senses.rs` 加 `eye_for`；`UtteranceContent` 已有「内容块」先例。**本轮不做**。

## 五、装配与宿主

- **组合根**：`assemble_organism` / `assemble_organism_with`（`soma_business/assembly.rs`）把 `RuntimeThinkContext`、`NeuralBrain`（`BrainDalChannel`）、`RuntimeToolPort`、`ThinkOutputEffector`、`ReplyEffector`（`RuntimeReplySender`）等端口绑定成 `Organism`；不含业务策略。
- **宿主**：`OrganismHost`（`soma_business/host.rs`）按 Agent 维护常驻 `SomaSystem` 实例；Agent 配置变化时重建；每次唤醒注册按 `trigger_message_id` 定位的等待者，Run 结束由观察者回传 `RunReport`（结束原因 + 失败原因），消费层据此提交消息终态与释放忙碌；并提供取消桥接。
- **消费层入口**：`src/consumer/message.rs::wake_with_soma` → `OrganismHost::global()` → 提交信号 → 等 `RunReport` → 写 `record_soma_run_telemetry`。

## 六、观测面：轨迹、运行态、投影、答复路由

| 面 | 实现 | 说明 |
|---|---|---|
| 轮次投影 | `ThinkOutputEffector`（`soma_business/projection.rs`） | 订阅 `ThinkDelta` / `ThinkRound` 动作，出轨迹、运行态、AOP 监控（全链同口径，不各自取样） |
| 运行态上报 | `ThinkRuntimeObserver`（`soma_business/runtime_observer.rs`） | `AgentRuntimeStateManager` 每轮快照与退出原因 |
| 轨迹查询 | `soma_business/trace_query.rs` + `src/handlers/hr/agent/query_soma_traces.rs` | 把 `soma_trace` 事件行按 `(agent_id, run_id)` 归并成「一次 Run 一条」：轮次（推理/正文/用量/强度/耗时）+ 每轮工具调用 + 收尾状态；`GET /api/v1/hr/agents/soma-traces`，也注册为工具 `query_soma_traces` |
| 答复路由 | `RuntimeReplySender`（`soma_business/reply_sender.rs`） | 路由判定之后、落库之前做 `append_missing_resource_refs`（把模型 final 正文漏写的 `attachment:` / `artifact:` 产出引用补到末尾） |
| 兜底存档 | `soma_business/abort.rs` | 轮次耗尽 / 取消的 abort 摘要存档（`ABORT_TAG`、`build_abort_summary`、`abort_brief`） |
| 上下文压缩 | `soma_business/compaction.rs` | `CompactMode` / `TurnMemory` / `run_compact_loop`（溢出压缩、外溢次数上限、TurnArchive） |

## 七、与旧图引擎的逐条对照（T2 对齐结果，75 条）

| 判定 | 条数 | 含义 |
|---|---:|---|
| 等价 | 18 | soma 上有等价实现 |
| 简化 | 22 | 语义保留、实现更省（不再用图节点/共享总线） |
| 缺口（已补） | 1 | `abort_summary` → `soma_business/abort.rs` |
| 有意删除 | 34 | 见下 |

**有意不做（已确认）**：`intent_analyze`（意图分析不再作为独立节点）、`inbox_relevance`、`inbox_intent_shift`（收件箱两层判据随旧图节点退场）、`summary_gate`（由 `compaction::build_compaction_policy` 的 `should_archive` 承接）、`focus_graph`、`cerebellum_log`。

**两条验收时补回的能力**（不要删）：① 工具产出引用回填链（`collected.rs::PRODUCER_TOOLS` / `collect_produced` → `ToolResult.produced` → `Reply.produced` → `append_missing_resource_refs`）；② 会话中途带图补充消息的视觉输入（`RuntimeThinkContext::render` 为 async，`resolve_injected_images` → `ChatMessage::user_multimodal`）。

## 八、和旧口径最容易混的三点

1. **不再有「七相位」「十分区 ContextKey」「GraphRuntime 共享总线」「ActivationBudget」**——那些都是 `pkg/think_path` 的词。现行是「信号 → 路由 → 通路会话 → 动作」。
2. **轮次不是图节点**：`round_runner` 是一个函数调用里的一轮，不是 `think_round` 节点的 occurrence。
3. **轨迹 schema 换了**：是 `soma_trace`（事件粒度 + 查询侧归并），不是旧 `think_trace` 的「轮级部分行 + 收尾行」；查询入口是 `query_soma_traces` 而不是 `query_think_traces`。

## 九、代码索引

- 机制层入口：`src/service/domain/runtime/soma/mod.rs`
- 业务层入口：`src/service/domain/runtime/soma_business/mod.rs`
- 装配与宿主：`soma_business/assembly.rs`、`soma_business/host.rs`
- 轮次内核：`soma_business/round_runner.rs`
- 三条慢通路：`soma_business/think_session.rs`、`soma_business/settle.rs`、`soma_business/reflex_brain.rs`
- 快通路：`soma_business/reflex/processor.rs`、`reflex/host.rs`
- 语音耳/口器官：`soma_business/voice/ear.rs`（VoiceProcessor）、`voice/output.rs`（VoiceOutputEffector）、`voice/commit.rs`、`voice/host.rs`、`voice/state.rs`
- 视觉帧通道：`pkg/adapter/vision_wire.rs`（ORZV 帧头 / 上下行 kind 常量）、`soma_business/vision_frame.rs`（帧槽 latest-wins + `describe_frames` + `frames_to_image_parts`）、`soma_business/context.rs`（装配前快照 + 直注）、`handlers/voice/call_session.rs::on_binary`（分流）、前端 `frontend/src/components/voice/vision.rs`、`voice/runtime.rs`（抽帧泵）、`hooks/use_web_socket.rs`（下行分流）
- 轨迹：`soma/trace.rs`、`soma_business/trace_query.rs`、`src/handlers/hr/agent/query_soma_traces.rs`
