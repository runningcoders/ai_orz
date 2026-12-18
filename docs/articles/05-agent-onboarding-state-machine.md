# 入职是一个状态机：能力长在状态流转的边上

> 署名：技术负责人 · 2026-12-19
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人怎么工作**
> 配图：[docs/diagrams/ai-orz-org-federation.html](../diagrams/ai-orz-org-federation.html)

招一个人进来，不是一个 `INSERT`。先定岗定责，再入职培训，然后才上岗。AI Orz 把 Agent 的生命周期做成了一台状态机，七条边对应一个人从出生到进入职场的几步。核心的设计只有一句：**状态只是结果，能力长在流转的边上**。

这篇讲这台状态机有几条边、每条边上装了什么、以及为什么「入职校验」明明写好了却从没被调用，这个发现才是这篇文章最值钱的部分。

## 七个状态，五条合法边

```rust
pub enum AgentStatus {
    Deleted = 0,
    Interviewing = 1,
    PendingOnboard = 2,
    Onboarded = 3,
    Offboarded = 4,
    PendingOffboard = 5,
    Incubating = 6,
}
```

`Deleted` 是一个状态值，但**不走状态机**，它是软删门禁的另一条路。剩下六个构成一条链：

```text
Incubating ──▶ Interviewing ──▶ PendingOnboard ──▶ Onboarded ──▶ PendingOffboard ──▶ Offboarded
```

另外同状态跳转允许（幂等短路），其余转换一律 `InvalidRequest`。新建 Agent 的初始状态是 `Incubating`（不是 `Interviewing`）。

状态值有一段刻意的设计：`PendingOffboard = 5`、`Incubating = 6` 是**追加**的，不在中间插。存量数据库值、serde 变体名、前端硬编码都依赖 `0..=4` 稳定。

## 每条边上发生了什么

流转在 `transition_status` 里按 (当前, 目标) 分发：

| 边 | 边上的动作 |
|---|---|
| `Incubating → Interviewing` | **职业选择**：按 `roles ∪ capabilities` 匹配，安装个人匹配的工具包 / 技能包（`apply_career_bindings`） |
| `Interviewing → PendingOnboard` | 无副作用（预留：背调 / 资质校验） |
| `PendingOnboard → Onboarded` | **入职**：安装组织要求的工具包 / 技能包（`apply_company_bindings`），包从 `OrganizationConfig.agent_onboard` 读 |
| `PendingOffboard → Offboarded` | 业务交接（`handover_business`，目前是占位） |

台词的顺序很讲究：「学完了，去面试」，所以职业选择在 `Incubating → Interviewing` 这条边上，而不是入职后补。入职时组织给的包也不硬编码：包名属于组织决策，移到组织级配置 `organizations.config` 的 `agent_onboard` 里，由管理员维护。状态机因此不耦合任何具体业务包名。

出生自带的东西另算：`BASE_AGENT_PACKS` 是四个与岗位无关的包，`neural`、`skill_management`、`tool_management`、`attachment`。它们跟组织无关，属于「一个 Agent 生下来就该会的事」。这四个包在卸载时受保护，不允许卸。

能力获得是三个阶段：**出生自带 → 职业匹配 → 组织指定**。另有 `train_agent`（`POST /agents/{id}/train`）做在职进修，它不是「叫人重新上一天课」，而是跑三件事：

1. **补修基础课**：四个 `BASE_AGENT_PACKS` 里缺的工具包 / 技能包补装。
2. **增量补全已装的技能包**：某个已安装 tag 下新发布了技能，或源技能比副本新（`updated_at` 更晚），重装刷新那份副本。
3. **绑定自愈**：按 Agent 已走过的边把漏掉的包补上。两条边各自独立判：没过职业选择（还在 `Incubating`）不补岗位能力，没入职不补组织包。**自愈不能替代状态机的准入语义**，只是把「包是那条边之后才发布的」这种情况补上。

## 归还是「增强」，不是「前提」

`transition_status` 里最反直觉的一段：边上的安装动作失败时是 `log_warn` 然后**继续**，状态照样流转。

```rust
Err(e) => log_warn!(
    ctx, "select_agent_career",
    "职业选择失败（忽略，状态已流转）: {e}"
),
```

为什么这么写：装包是「增强」步骤，失败已在内部容忍（单个包失败不连累其它包），最外层再兜一次，保证**任何异常都不会让已经落库的状态流转回滚**。让人「入职成功但少了一个工具包」，比让人「入职失败」好收拾。

还有一条很细的坑写在代码注释里：状态流转**不能直接写调用方手里那个 `agent` 结构**。它可能是旧快照，上一条边的 `install_*` 是「重读 → 改 runtime_config → 整行写回」，如果拿旧快照整行覆盖，上一条边刚装好的包会被静默抹掉（注释里说当初真发生过：前台 Agent 三连转时 reception 包被 PendingOnboard 这条边的过期快照冲掉）。现在的做法是：先重读最新行、只改 status 再写回，然后同步更新调用方视图的 status。

## 说破一件事：入职校验写好了，但没接线

`validate_onboard_readiness` 这份实现是完整的：校验状态必须是 `PendingOnboard`、至少绑定了 1 个工具（没工具不能入职）、没装技能只告警不阻断。

但整个仓库里搜它的调用点，只有 trait 声明和实现，`onboard_agent` handler 里并没有调它。它检查的那个「至少 1 个工具」的前置条件，在今天的入职路径上**没有生效**。

这不是我说它不该做，是如实写下来：**别在文档里把「有校验」说成「校验生效了」**。要么把它接上（比如 `onboard_agent` 里先调一次），要么删掉；现在的状态是写好了挂在那里，这是技术债。

## 离职是另一半问题

`PendingOffboard → Offboarded` 的 `handover_business` 目前是占位。一个人走了，他手上的任务、项目负责权、记忆归谁，这是组织层的问题，还没答案。如果现在说「离职流程完备」那就是夸大了。

## 为什么做成状态机而不是一个字段

因为「他是哪一状态的」不重要，「他是在哪一步拿到什么」才重要。同样一个 `Onboarded` 的 Agent，可能是走完职业选择拿了一整套工具、入职时组织又补了两套；也可能是从别处导入、只有一个空壳。**状态本身不说明能力，边才说明**。

这也是这套设计最像人的地方：一个人说自己「已经入职了」，你得问他入职时学了什么、谁带的、上手做过什么。状态机把这个「学什么、谁给的」钉在了边上，别处补不回来。

## 已知的局限

- 入职校验未接线（见上），「至少 1 个工具」的入职门槛目前不生效。
- 离职交接是占位实现。
- 边上的装包失败只记 warn，所以「状态是 Onboarded 但包没装上」是可能出现的，且没有自动检测。
- 组织级入职包配置在 `organizations.config` 的 JSON 列里，改它没有走 schema 校验；写错了不会有编译期或迁移期的错，只会在下次入职时表现为「包没装上」的 warn。
