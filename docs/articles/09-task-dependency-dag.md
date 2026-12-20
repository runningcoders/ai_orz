# 任务是一张图：依赖没到就不派发，依赖失效要吵出来

> 署名：技术负责人 · 2026-12-19
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人怎么处理项目**
> 配图：[docs/diagrams/ai-orz-task-project.html](../diagrams/ai-orz-task-project.html)

一个项目里的任务不是一列待办，是有前后次序的。写接口之前要先定字段，测完才谈发布。AI Orz 把任务之间的「前置」做成了 DAG（有向无环图），并且把它贯彻到了三个地方：**创建时派不派、唤醒时放不放、完成后要不要补发**。

三处必须走同一个判据，否则三套规则迟早打架。这篇讲这个判据是什么、为什么它要把「没轮到」和「永远不会轮到了」分成两箱，以及那条「门闩负责省资源、补发负责不丢活」的成对设计。

## 一个判据，三处共用

判据只有一个纯函数，`DependencyReadiness::classify`：

```rust
pub struct DependencyReadiness {
    pub pending: Vec<String>,  // 还没跑到 Completed：Pending / InProgress / PendingReview，以及查不到
    pub stale: Vec<String>,    // Cancelled / Archived，永远不会 Completed
}

pub fn all_ready(&self) -> bool { self.pending.is_empty() && self.stale.is_empty() }
```

`classify` 把依赖 id 按状态分箱。三个细节：

- **`PendingReview` 算 pending**（不是完成）。验收没过就不算完成，这是验收层和 DAG 的交界：没验收通过，后继不解锁。
- **解析不到 / 未知状态一律进 `pending`**。宁可多等一轮，也不要因为一次查询异常把 DAG 误判为就绪。
- **`stale` 单独一箱，不并进 `pending`**。这是这套设计里最关键的一个区分：`Cancelled` / `Archived` 的前置永远不会变 `Completed`，把它混进「还没轮到」里就会被无限等待、静默死掉。所以它必须被拎出来喊人。

三处调用点：`create_task`（创建派发）、`MessageConsumer::build_wake_gate_input`（唤醒门闩）、`TaskEventConsumer::dispatch_ready_successors`（完成后补发）。三处都调 `classify_dependencies`，不各自实现「全部 Completed 才算就绪」。

## 创建时：不派，等

创建任务时如果 `assignee_type == Agent` 且属于某个项目，会先判依赖就绪度：

```rust
Ok(readiness) if readiness.all_ready() => true,   // 立即派发
Ok(readiness) => { /* 记日志，不派 */ false }
Err(e) => true,                                    // 查询失败 → 直接派，交唤醒门闩二次判定
```

就绪时立刻就派（含「创建时就已完成」）；没就绪就**不落派单消息**，省掉一次「发了又被门闩拦下」的空转。真正等到前置全完成时，由 `TaskEventConsumer` 补发。

两个例外写得很明白：

- **只在项目内才走这道门**。补发依赖 `TaskStatusChanged` 事件里的 `project_id`，游离任务没有项目、无法可靠补发，只能「直接派发、交给唤醒门闩判定」。
- **查询失败时 fail-open 直接派**。漏派会造出一个没人再来唤醒的静默死任务，比多派一次贵得多。

## 唤醒时：门闩只管「要不要开始干活」

`build_wake_gate_input` 把任务状态、pending、stale、唤醒次数装成一个输入，由策略脚本决定这次唤醒放不放。

但有一条边界必须写清楚：**依赖判据只对 `TaskAssignment`（派给它的活）生效**。

普通文本消息（用户针对某任务的追问、Agent 之间的协作汇报）即使在 DAG 未就绪时也必须送达。门闩管的是「要不要因为这条派发开始干活」，不是「能不能说话」。

这条区分救过一类事故：`TaskDispatchNotification` 绑定的 `task_id` 正是刚变成 `Completed` 的那个任务。如果拿 `task_terminal` 去判它，等于 100% 自我否决，消息落库后被 ack 成 Processed，Owner 永远不唤醒，只有一条 INFO 日志。所以「通知类消息」和「执行类消息」走不同的门。

## 完成时：补发是机械推进的责任方

凡是「刚完成的那个任务」的直接后继、状态还是 `Pending`、执行人是 Agent，就检查它是否全部前置就绪（用同一套 `classify` 判），全部就绪就补发 TaskAssignment。

`dispatch_ready_successors` 放在所有门禁**之前**、无条件执行。原因写在文件头：项目管理里 Owner 会把整张 DAG 一次性全部分派出去，后继的 TaskAssignment 往往先于它的前置完成而到达；`wake_gate_policy` 的 `dependency_unmet` 门闩会跳过这类唤醒，而 AOP 没有延迟重投能力（只有 Retry / Discard），**跳过即 ack 终结**。没有补发，后继任务会永久停在 Pending 且没有任何报错：DAG 的推进责任就从一个确定的消息，转嫁给了「Owner 记得重新派发」这个概率性行为。

**门闩负责省资源，补发负责不丢活，两者必须成对存在。** 这句话是这一整个设计的原则。

## 两道被删掉的旧门禁，是反面教材

历史实现还有两道门禁：

- ② 项目内已有除本次 assignee 以外的 Busy Agent → 跳过通知
- ③ Owner 运行态不可用（Busy / Resting）→ 跳过通知

两者的共同假设是「有人在跑 ⇒ 项目已在推进 ⇒ 通知冗余」。设计文档把这两个假设的反例写得很清楚：

- ② **把「别人忙」当成「别人会推进」**。忙碌来源可能是与本项目无关的对话、临时追问、自己调工具。忙完之后若没有新的任务状态事件，就没有下一轮触发，Owner 再也等不到通知，静默饿死。
- ③ **把运行态当成「消息不会被处理」**。队列里同一 `order_key`（= agent_id）的事件本就串行排队，真正的缺口只是「Agent 忙但不是本队列造成的」（沉淀 Resting / A2A / 直接唤醒）。为这个缺口丢掉整条通知，代价远大于收益。

结论是：**Owner 通知是机械性兜底，不该被任何「可能有人处理过」的猜测抑制。** 重复唤起的代价只是 Owner 多跑一轮编排（正文已明确告知「可能已处理过，请先核对」），而漏掉一次的代价是项目永久停在原地。

留下的只有一道**确定性去重**（同项目已有未处理通知，确实不需要第二条），其余一律放行。

## 取消与归档的语义：软删但不消失

`TaskStatus::Cancelled` 是「可以视为删除」的状态，`Archived` 是归档。对 DAG 来说它们是同一类：**永远不会 `Completed`**。

所以一个任务被取消，它的后继不会「自动继续」，也不会「静默等待」，会被分进 `stale`，日志里打一条 warn：「前置已失效，无法自动派发，需人工处理」。这是「吵出来」，不是「自动化解」。要不要解绑、要不要换前置，是人的判断。

## 已知的边界

- **DAG 只能看一层的就绪度**：`dispatch_ready_successors` 只看「刚完成任务的直接后继」。如果一个任务有多个前置，它会等最后一个完成时的那次补发（`all_ready` 判它同时满足）。没有跨层的级联重算，也不需要。
- **`stale` 只记日志，不产生任何状态变化**。后继会永远停在 `Pending` 直到有人处理；系统不会自动把它标成「阻塞」。
- **创建时查询失败 fail-open**，也就是那一刻可能派了一个还没就绪的任务；靠唤醒门闩做第二道判。多派一次是成本，不是错误。
- **游离任务不走创建门**（没有项目就没有可补发的锚点）。它的就绪只靠唤醒门闩 ， 如果在门闩那里被拦，也没有补发机制，只能依赖重试。
