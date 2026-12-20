# 验收不是形式：「做完了」和「完成了」之间站着一个验收人

> 署名：技术负责人 · 2026-12-19
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人怎么处理项目**
> 配图：[docs/diagrams/ai-orz-task-project.html](../diagrams/ai-orz-task-project.html)

交出去的东西要有人验收。这句在人类组织里谁都会说，落到 Agent 身上就成了一个状态机问题：「任务做完」和「任务完成」是两件事，中间得站一个人。

AI Orz 在 2026-11-15 把这条补上了：任务状态机从五态扩到六态，多了 `PendingReview`、多了两个工具、多了一个字段、多了一类消息。这篇讲这条验收层怎么工作，以及它带来的那条「无法绕过」的边界。

## 六态：`PendingReview = 5` 是追加的

| 状态 | 值 | 语义 | 终态 |
|---|---|---|---|
| `Cancelled` | 0 | 取消（相当于软删除） | 是 |
| `Pending` | 1 | 待处理 | 否 |
| `InProgress` | 2 | 进行中 | 否 |
| `Completed` | 3 | 已完成 | 是 |
| `Archived` | 4 | 已归档 | 是 |
| `PendingReview` | 5 | **待验收**：已提交，等 Owner 核对 | **否** |

「追加为 5」这个细节不能改：存量 DB 值、serde 变体名、前端 `3 => 已完成` 那类硬编码都依赖 `0..=4` 稳定。

`PendingReview` 刻意**不是终态**：只有 `Completed` 才触发完成交付消息（`MessageType = 14`）与 DAG 后继补发。

## 三条边：提交、通过、驳回

| 从 | 到 | 触发 | 副作用 |
|---|---|---|---|
| `InProgress` | `PendingReview` | `mark_done` | 写 `execution_result`；**不**设 `progress=100`、**不**写 `end_at`、不解锁后继 |
| `PendingReview` | `Completed` | `confirm_task` | **唯一**触发完成交付消息（14）+ DAG 后继补发；写 `end_at` / `progress=100` |
| `PendingReview` | `InProgress` | `reject_task` | `reason` 必填，追加到 `execution_result`；不交付、不解锁 |

`mark_done` 的语义变了，**从「标记完成」变成「提交验收」**。两个不动的东西是关键：不把 `progress` 设成 100、不写 `end_at`。看板不能把「还没人看过的」算成完成。同时**不触发完成交付、不解锁后继**。

所以「调用完 `mark_done` 这个任务就结束了」在今天不成立。提交后它停在 `PendingReview`，后继任务仍然锁着，等人来验收。

## 三个身份守卫：谁能提交、谁能验收

这些守卫不是靠「工具包授权」，`project_management` 标签只说明这个 Agent 会用项目工具，不说明它是那个任务的谁。

**提交只认承接人**（`mark_done`，在 handler 里直接比 `task.po.assignee_id`）：

```rust
if let Some(caller) = ctx.agent_id()
    && caller != &task.po.assignee_id
{
    return Err(InvalidRequest, "只有任务承接人 {} 可以提交验收");
}
```

**验收只认两类人**（`confirm_task` / `reject_task` 共用 `ensure_reviewer`）：**任务发起者 ∪ 项目 Owner**。而且这个集合**为空就拒绝**（fail-closed）：一张工单如果既没有发起者也没有 Owner，任何 Agent 确认都是在「自己给自己盖章」。

这里有一条很硬的工程约定：项目查询**报错**（DB 故障 / 超时）必须拒绝，不能退化成「没有 Owner 所以放行」。`Ok(None)`（项目不存在，数据不一致）和 `Err`（故障）必须分开处理，把故障吃成「没有 Owner」会让允许集合只剩发起者；如果发起者也空，就变成任意 Agent 能验收任意任务。

**没有验收责任人时自动确认**：这类任务（用户直建、项目行缺失）由 `TaskPendingReviewConsumer` 自动确认收敛，不用永远卡在待验收。

**交接负责人走独立接口**：`transfer_project_owner`（`PUT /api/v1/projects/{project_id}/owner`）。为什么不塞进 `update_project`？因为 `owner_agent_id` 同时是「验收责任人」和「完成知会收件人」，能改项目描述的人就能把验收权转给自己，那整个验收层就是个摆设。交接即时生效（`ensure_reviewer` 每次按当前 Owner 判定），原负责人立刻失去验收权。

**Agent 不能绕过验收**：`update_task_status` 对 Agent 调用方拦三条，置 `Completed`、进入 `PendingReview`（提交只认 `mark_done`，且校验承接人）、`PendingReview → InProgress`（打回只认 `reject_task`，校验验收责任人 + 必填原因）。`PendingReview → Archived` 放行。管理面（没有 Agent 身份的 HTTP 调用）保留直改状态的能力。

还有一句写在设计文档里的话值得照抄：曾经并列存在一个 `TaskManage::complete()`，能从任意状态直推 `Completed` 并发放完成交付，等于绕开整个验收层，**已删除，不要以任何名义加回来**。

## `acceptance_criteria`：验收要对着一条基准

任务有一个独立字段 `acceptance_criteria`（DoD），随派单经 `Task::to_prompt_summary` 注入执行人的任务上下文：

```text
- 验收标准: ...（提交前请逐条自检，并在执行结果中说明达成情况）
```

这三段话把三个角色钉在一起：

- **Owner 写法**：一条一个可验证、可判定的产出或条件（「接口返回 200 且字段 X 非空」「报告已 `create_text_artifact` 并关联 project_id + task_id」）。不写「尽量」「完善一下」这种没法判定的措辞。
- **执行人自检**（`mark_done` 前）：逐条对照，在 `execution_result` 里写明每条达成 / 未达成 + 证据；未达成的先补做或明确列为遗留。
- **Owner 验收**（`confirm_task` 前）：用 `get_task(with_artifacts=true)` 读 `acceptance_criteria` / `execution_result` / 产物清单逐条核对。不达标就用 `reject_task` 写明差在哪、要改什么。

**没有这两项就没法验收**：一个「验收标准」是空的，验收人只能凭感觉点头；一个「执行结果」是空的，验收人不知道对方声称做到了什么。

## 两条消息通道：14 和 15 严格分工

| 值 | 类型 | 含义 | 时机 |
|---|---|---|---|
| 14 | `TaskCompleted` | 完成后交付回执 | `PendingReview → Completed`（验收通过） |
| 15 | `TaskPendingReview` | **待验收知会** | `→ PendingReview`（执行人提交） |

15 是一张「请你来验收」的工作单，正文带验收标准、提交说明、产物清单，发给**项目 Owner → 发起者 fallback**，由 Sync 消费者投递。Owner 收到它之后的产出是两个工具调用之一（`confirm_task` / `reject_task`），框架再按结果发交付或驳回消息。14 是「已验收通过」的交付回执。

这一层顺带做了一次边界修正：Final 的抑制逻辑从「本轮做了什么动作」拉回到「入口消息是什么」。删掉了 `task_completed_this_round` 这种静态规则与整条粘滞信号链，**Final 按对话通道自己的规则走**（`NO_REPLY` 哨兵、`AgentNotify`、`ReplyObligation`、小脑 `chain_reply`）。任务状态通道与对话通道各管各的。

## 已知的边界

- **并发确认没有 CAS**：两个验收人同时点确认，仍可能各读到 `PendingReview`、各写一次状态事件（交付消息与 DAG 补发各来一份）。串行重复调用已经被幂等挡住。真正的原子占坑要在 `TaskDalImpl::update` 引入 `WHERE status = ?`，牵动「状态事件唯一发布点」，属于独立的基础设施改造，按 YAGNI 延后。
- **`reject_task` 只追加 `execution_result`，不保存驳回历史**。回退后再提交，前一次的驳回原因还在正文里，但没有单独记录，也没有驳回次数统计。
- **管理面可以绕过验收**：HTTP 管理面（无 Agent 身份）直改状态的能力保留。它被限制在「人」这一侧，但仍然是绕过。
