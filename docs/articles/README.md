# AI Orz 总纲：把 Agent 当人来做

> 署名：技术负责人 · 2026-12-19
> 本文件是整个 `docs/articles/` 系列的总纲。每一篇专项文章都从这里的某一条轴出发。

AI Orz 是一个 Agent 组织。多数 Agent 框架默认一件事：Agent 是一次函数调用。我们不这么看，我们照着「人」来设计 Agent：人怎么思考、怎么工作、怎么和人交流、怎么处理一个项目，我们就照这四件事给 Agent 添砖。最终想做成的事只有一句：**让 Agent 像人一样，拥有「个体」这个概念。**

这篇写的是整套系统的出发点。它不讲某个模块怎么用，不写版本变化，也不和同类产品比高低；那些归文档和 changelog。读完它，你应当能判断：项目里那些看起来不寻常的设计，是不是都能从这个出发点推出来。

先看几张总图（均为自包含 HTML，浏览器直接打开）：

- [系统总图 ai-orz-architecture.html](../diagrams/ai-orz-architecture.html)：容器级，系统里有哪些容器、请求怎么流、细节去哪看
- [数据模型 ai-orz-data-model.html](../diagrams/ai-orz-data-model.html)：表级 ER 图（身份 / 工作 / 知识图谱三族）
- [思维轨迹 ai-orz-think-path.html](../diagrams/ai-orz-think-path.html)：一轮思考怎么走完（两阶段唤醒 → 小脑决策点 → 注入新输入 → 落盘）

细节在各能力域的专题图（共 20 张，[目录](../diagrams/README.md)）和知识库里。

**写作口径**：这个系列的每一篇都对着代码核过。`docs/modules/` 是索引和提点，不是依据，文档可能落后于业务代码。两者冲突时以代码为准，并在文中标明哪处文档已过时。每篇只写现行口径：口径变了就直接改写该篇、并删掉被取代的那篇，不留旧口径、不留过程记录，历史交给 git。

## 理念：参照物是「人」这个个体

给组织加每一个功能、给 Agent 添每一块砖的时候，我们先问同一件事：人是怎么做这件事的。答案落在四个地方。

- **人怎么想**：会记住想过的事，想过就不必再想；白天经历，夜里才把事理清；脑子里先有词，再往上长知识。
- **人怎么工作**：被招进一个岗位，手上有正在做的事；干活时需要一段不受打扰的时间；会被打断，也会进修；能力随经历长。
- **人与人怎么交流**：可以发消息，可以走过去看一眼，可以当面说；忙时免打扰，真急事才打断。
- **人怎么处理项目**：有边界、有分工、有交付、有验收、有留痕。

四句话背后是同一个判断：**人是持续存在的个体，不是喊一声才启动的一次调用。**

由此推出第一条设计结论：Agent 不能是一次函数调用。函数没有身份、没有经历、用完即弃；个体有名字、有岗位、有做过的事、有同事、有账本。所以这是一个**组织**，有成员、有岗位、有入职离职。

这套设计里反复用一把尺子：**这让人更像个体，还是更像系统？**

## 为这个理念做的事：四条参照轴，逐轴落成机制

下面每一行都是代码里已有的机制，括号里给出可回查的位置。

### 参照「人如何思考」

| 参照人的哪一点 | 落成的机制 |
|---|---|
| 人不会每次见面都失忆 | 四层记忆：核心记忆（人格与能力，随每次请求携带）、工作记忆（原始思考与对话，自动记录）、短期记忆（Agent 主动总结）、长期知识图谱（休息时沉淀）· [docs/MEMORY_DESIGN.md](../MEMORY_DESIGN.md) |
| 白天经历，夜里整理 | 休息沉淀：Agent 休息时把近期短期记忆消化成长期知识；原始细节按天存成 JSONL trace，任何一条知识都能回指原文 · [docs/diagrams/ai-orz-memory.html](../diagrams/ai-orz-memory.html) |
| 先有词，才长得出知识 | 本体词表（实体类、关系词、属性定义、骨架三元组）与知识图谱分开：词表管怎么想，图谱存想了什么；同一个词的多种说法自动归并 · [docs/diagrams/ai-orz-ontology.html](../diagrams/ai-orz-ontology.html) |
| 想过的事不必再想 | 专注模式一拍之内的四档决策阶梯：act（脚本直返，不问模型）、cerebellum（小脑一次快判）、tactic（自己的模型单次零工具裁决）、brain（多轮带工具的深思）· [src/service/domain/runtime/reflex_decision.rs](../../src/service/domain/runtime/reflex_decision.rs) |
| 想多深和想几轮是两件事 | 思考强度（单轮想多深）与最大思考轮数（想几轮）是两个独立旋钮；上下文按容量分份额配额 · [src/pkg/text_budget.rs](../../src/pkg/text_budget.rs) |

### 参照「人如何工作」

| 参照人的哪一点 | 落成的机制 |
|---|---|
| 人是被招进一个岗位的 | 招聘四件套：名字、角色、能力、灵魂；生命周期状态机 Incubating → Interviewing → PendingOnboard → Onboarded → PendingOffboard → Offboarded · [common/src/enums/agent.rs](../../common/src/enums/agent.rs) |
| 能力是到岗之后长出来的 | 能力在状态流转的边上获得：初创只带出生自带的神经能力，完成职业选择按角色装包，入职时组织再给一套；另有在职进修 `train_agent` · [src/service/domain/hr/agent.rs](../../src/service/domain/hr/agent.rs) |
| 干活要有一整段时间 | 专注模式：一拍一拍地看、一拍一拍地决定，按批量帧同步处理，不受外部消息搅扰 · [docs/diagrams/ai-orz-reflex.html](../diagrams/ai-orz-reflex.html) |
| 人有作息，有事约在某个时间 | 日程与定时调度：cron、间隔、一次性三种时间规则，到点唤醒 Agent 或通知人 · [docs/diagrams/ai-orz-schedule.html](../diagrams/ai-orz-schedule.html) |

### 参照「人与人如何交流」

| 参照人的哪一点 | 落成的机制 |
|---|---|
| 交流走人已经在用的地方 | 消息渠道：飞书、微信等渠道入站，进同一条消息层，按渠道与会话路由 · [docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html) |
| 回消息会引用，说话会 @ 人 | 消息链（thread）、引用回复、@ 提及绑定上下文 · 同一张 messaging 图 |
| 边干活边听人说话 | inbox 统一收集器：思考中收到的新输入会先进来，同一发送者的合并，小脑判断相不相关，不相关的不打扰当前这一轮 · [docs/diagrams/ai-orz-think-path.html](../diagrams/ai-orz-think-path.html) |
| 找别的组织的 Agent 办事 | A2A 外部 Agent 接入：JSON-RPC 与轮询兜底 · [docs/diagrams/ai-orz-a2a.html](../diagrams/ai-orz-a2a.html) |
| 有耳朵有嘴巴：能听见、能开口 | 语音器官：耳朵（ASR）与嘴巴（TTS）绑定在 Agent 上（`ear_provider_id` / `mouth_provider_id`，未绑跟随全局默认）；音色只存标准档位（`VoiceStyle`），厂商参数由协议层翻译；听和说是 Agent 自己的神经工具（`listen_audio` / `speak_text`）；语音是一等消息类型 `Audio`（仅一个音频附件、入站不自动转写）· [docs/diagrams/ai-orz-voice-call.html](../diagrams/ai-orz-voice-call.html) |
| 说过的话不用刷新才看得见 | 写入即上屏：消息 SSE 增量更新事件（`message_update`，`sse_kind` 判别位分流），转写回写附件 description 后按 `target_id` 递增全局 revision 总线里的计数、气泡重拉 `get_attachment`；store 只当失效信号不缓存内容；乐观消息同 ID 命中是回填不是重复 · [docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html) |
| 听过的话不必再听 | 转写是缓存：`description` 划成「人工说明 + `[语音转写]` 段」，`listen_audio` 默认返回已存转写、`force=true` 才重听；唤醒资源行注入转写全文（不截断），正文已含则只指路 · [docs/diagrams/ai-orz-voice-call.html](../diagrams/ai-orz-voice-call.html) |
| 群才是项目的场所，bot 只是身份 | 项目 ↔ 群会话绑定：`message_channel_conversations` 加 `project_id` / `chat_type` / `display_name`（入站 upsert 不覆盖用户绑定）；入站「会话绑定优先、渠道 `scope_project` 兜底」+ 入站身份三级归属（会话绑定行 `user_id` → 专属渠道按 `(app_id, open_id)` 认人 → 同 app 通用渠道以渠道归属者为 `from_id`；专属渠道拒非绑定发送者）+ 私聊绑用户（会话表加 `user_id` + `idx_mcc_user`，p2p-only、与 `project_id` 互斥；出站无群目标无引用回复时按 `user_id` 定向 p2p 会话绑定直发）；出站「引用回复 → 来源群（`chat_id` 反查本 Agent 的活跃群渠道）→ 项目绑群 → 私聊兜底」（群直发前过渠道 Agent 归属门闩）；Agent↔Agent 的 Final 投影统一收口在 `send_to_agent`（来源群优先、无群上下文不投影；`external_key` 去重防二次唤醒）；`PUT /message-channels/{id}/conversations` 对 Agent 开放 · [docs/diagrams/ai-orz-messaging.html](../diagrams/ai-orz-messaging.html) |

### 参照「人如何处理项目」

| 参照人的哪一点 | 落成的机制 |
|---|---|
| 事情有边界 | 项目（Project）是容器，任务是单元；任务的前置依赖构成 DAG，依赖没完成不会被派发 · [docs/diagrams/ai-orz-task-project.html](../diagrams/ai-orz-task-project.html) |
| 交出去的东西要验收 | 任务带验收标准（DoD）；执行人提交后进入待验收，项目 Owner 确认才算完成，不合格驳回返工，返工意见写回执行结果 |
| 交付要留痕 | 产物（Artifact）挂在项目或任务上；执行结果单独记，不和「做到哪了」混在一起 |
| 分工要有人署名 | 每个任务有负责人；任务链与消息链能追到是谁在做 |

## 愿景

**让 Agent 像人一样，拥有「个体」这个概念。**

具体的样子：有名字、有岗位、有手上正在做的事；换一次会话还是它，经历留在它名下；在组织里有一席之地，别人找得到它，它也找得见别人；能力随经历长，不随上下文清空归零；这样的多个个体可以像人一样分工、交付、验收。

## 路径：已经做到的，和还差的

上面四条轴的表里，都是已经在代码里落地的机制，不是设想。

还差两块，如实写在这里：

1. 今天的 Agent 仍然是**被唤醒**的：没有消息就不想事，没有持续的念头。人是有自发思绪的。
2. 认知大部分长在**共享层**：所有 Agent 看同一张知识图谱。个体性眼下靠归属、权重和私有的短期记忆来体现。

我的判断（不是定论）：个体性不来自独占记忆，而来自同一份共享知识在各自经历里的折射。如果这句成立，共享图谱与个体性就不矛盾。

往后四步：让经历更厚（每次思考可完整回溯，沉淀有依据）→ 让决策继续下沉（想过的不必再想，只在例外处回到深思）→ 让「在场」更真（专注、适时被打断，而不是只能等人发消息）→ 让个体之间互相找得见（A2A 已经开了头）。

## 系列篇目：每个模块回到这条主线上

每篇只回答三问：我们当初为什么需要它（对应「人」这条轴上的哪一点）、怎么做的（机制、取舍、踩过的坑）、为什么这么做而不是别的做法（代价是什么）。

| 篇 | 一句话论点 | 挂在哪条轴 |
|---|---|---|
| [四层记忆：分层不是存得多](./01-memory-four-layers.md) | 每一层都知道自己该丢什么，并且每条知识都能追回原文 | 怎么想 |
| [休息时才整理：睡眠沉淀](./02-sleep-settle.md) | 沉淀是睡觉时的事，不是对话中间的事 | 怎么想 |
| [想过的事，第二次不该再想：四档决策阶梯](./03-reflex-decision-ladder.md) | 最贵的机制不应当可能被每一次请求触发 | 怎么想 |
| [先有词，再有知识：本体词表与漂移治理](./04-ontology-lexicon.md) | 词表管怎么想，图谱存想了什么；本体一改，历史漂移自动愈合 | 怎么想 |
| [入职是一个状态机](./05-agent-onboarding-state-machine.md) | 从 Incubating 到 Onboarded，能力长在状态流转的边上 | 怎么工作 |
| [专注模式的那一拍](./06-focus-mode-tick.md) | 一拍里发生了什么：看、判断、动、留痕 | 怎么工作 |
| [边干活边听人说话：收件箱](./07-inbox.md) | 思考中收到消息怎么办：先看是不是同一件事，再看是不是换了主意 | 怎么交流 |
| [验收不是形式：任务验收层](./08-task-acceptance.md) | 「做完了」和「完成了」之间，站着一个验收人 | 怎么处理项目 |
| [任务是一张图：依赖 DAG 与就绪判定](./09-task-dependency-dag.md) | 前置没完成就不派发，前置失效要吵出来 | 怎么处理项目 |
| [耳朵和嘴巴：语音不是输入框的附属品](./10-voice-organs.md) | 器官是绑定、音色是档位、听说是工具、语音是消息一等类型 | 怎么交流 |
| [写入即上屏：转写回来之前，消息已经在屏上了](./11-write-is-onscreen.md) | 一条 SSE 通道两类 payload 靠判别位分流；revision 只当失效信号，事实源仍是附件详情 | 怎么交流 |
| [听过的话不必再听：转写是缓存，description 要划区](./12-listen-once.md) | 转写是已经落库的事实：有缓存就不再听，重听只换转写段，资源行把全文摆到模型眼前 | 怎么交流 |
| [项目有群：绑的是群，不是 bot](./13-project-group.md) | 项目绑的是群会话不是 bot：会话表加 `project_id` / `chat_type` / `display_name`，入站会话绑定优先、渠道兜底、身份三级归属（会话绑 user → 专属渠道 → 渠道归属者）＋ 私聊绑用户（p2p 会话 ↔ 用户，会话优先覆盖）；出站引用回复 → 来源群 → 跨渠道唯一值派生 → 项目绑群 → 私聊（群直发前过渠道 Agent 归属门闩）；Agent↔Agent 消息统一在 `send_to_agent` 里镜像进群、`external_key` 去重；三期补链根 trigger 继承 + 知会/框架直发补 `reply_to_id` 锚 + 发消息工具上下文兜底 | 怎么交流 |

想读图的话，`docs/diagrams/` 下有 20 张自包含的交互式专题图（[目录](../diagrams/README.md)）；每篇文章会指向它对应的那张。
