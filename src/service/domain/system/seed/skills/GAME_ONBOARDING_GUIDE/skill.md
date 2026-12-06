# 游戏接入指南

> **元技能**：把一款外部游戏翻译成本系统可运行的 Reflex 能力（具体游戏技能 + 输入协议 + 规则集 + 产物索引）。「把游戏接进来 / 建 Reflex 技能 / 写 game.protocol.json」时读全文；具体某款游戏怎么玩不在这里。
>
> 读法：先过第 0 节检查表，再按第 4 节流程执行；字段以第 3 节为准，出问题查第 7 节诊断矩阵。
>
> **平台无关**：本指南不假定任何具体游戏平台（CLI / HTTP / 桌面脚本等）。平台特有的命令、参数、目录、环境变量与凭据，由该平台自身的操作手册或用户提供；本指南只规定两件事——**通过什么方式取数**（工具 + poll / 外部信号、`stdout` 解析规则）与**取到后转成什么内部格式**（`game.protocol.json` / 规则集 / `artifact.json` / 运行态产物）。凡是样例里的尖括号占位，都不是可直接照抄的平台值。

## 0. 接入前检查表（缺一不可）

| # | 前置 | 硬约束 | 不满足的后果 |
|---|------|--------|--------------|
| 1 | 技能类别 | `category = reflex_manual`；从零建必须走「普通 category 建 → 写 `reflex.ruleset.json` → 改 `reflex_manual` → 重写 `reflex.ruleset.json`」两段式（见 §4 第 6 步） | 直接以 `reflex_manual` 建会报缺 `reflex.ruleset` 声明 / 规则集不存在 |
| 2 | 技能名 | **等于 `game_id`**（大小写不敏感），且已安装给该 Agent 可见 | 协议被跳过，`protocol.json` 为空 |
| 3 | 外部工具 | 先在常规模式 `create_tool` 并挂 `reflex` tag | Reflex 拿不到工具；场景内禁止造工具，缺失时必须停下来引导用户 |
| 4 | 协议 | `game.protocol.json.game_id` == 技能 name；`bindings` 只写 6 个 action_key | 动作无法翻译；多余 binding 是死配置 |
| 5 | 发布 | 写 `work/reflex/` 四份文件，再注册 `artifact.json`（name=`reflex-artifact`，带 project/task） | 只注册正文不会发布；缺文件会以空正文发布 |
| 6 | 单局 | 一个 Agent 同时只服务一款游戏 | 后一次产物覆盖前一次；换游戏先退出 Reflex |
| 7 | 开局能力 | 非对局操作（开局、匹配、结算确认）不在 `GameAction` 封闭 IR 内，须由用户或大脑通过外部工具 / 平台操作完成 | Reflex 只会输出 6 个游戏内动作；没人开局就永远空转，别把 `start` 写进 binding |
| 8 | CLI 取数一致 | 调研期用 `shell_exec` 跑命令会改写 HOME；注册成标准 Shell 工具后不再覆盖，调研必须显式对齐沙箱外父进程的真实 HOME（HTTP 工具无此问题） | 按另一套配置/数据调研，产物基于错误事实生成 |

> `game` tag 只影响检索；加载只看 `category` + 名称 + 可见性。

## 1. 边界：谁拥有什么

| 对象 | 归属 | 我们做什么 |
|---|---|---|
| 玩法、状态字段、动作键、对局管理 | 外部游戏 / 其所属平台 | 不抄进本系统；由平台手册或用户提供具体取数参数与动作参数 |
| 游戏概念（规则 / 状态 / 动作 / 目标） | 本体 `game_*` | 只引用 term_key，不造词 |
| 跨游戏动作意图 | `GameAction` IR | 规则集只产出 3 种 |
| 决策逻辑 | 规则集 | 产出源码 + 运行时树 |
| 动作 → 输入 | `game.protocol.json` | 产出 IDL |
| 状态拉取 | `artifact.json.poll` | 声明工具 / 间隔 / 信号形状 |
| 外部工具 | 平台工具 `tool:<name>` | 只按全局唯一 name 引用 |

一句话：**「怎么玩」在外部，「怎么想、怎么翻译、怎么接」在我们。**

## 2. 两套文件：长期源 vs 当前运行态

| 长期源（技能库） | 当前运行态（`{agent}/work/reflex/`） | 谁生成 | 何时生效 |
|---|---|---|---|
| `skill.md`（战术理念） | `manual.md`（战术手册） | Agent 写 | 重新注册索引后 |
| —— | `game_manual.md`（操作全集） | Agent 写 | 同上 |
| `reflex.ruleset`（声明：**一行**规则集 name） | —— | 写 `reflex.ruleset.json` 时框架同步 | 建技能时必带 |
| `reflex.ruleset.json`（规则集源：`{name,tree}` 信封） | `ruleset.json`（执行树） | Agent 写同一棵树 | 同上 |
| `game.protocol.json`（IDL） | `protocol.json`（只读快照） | **框架自动编译** | 协议变更事件 / 重新发布 |
| `artifact.json`（索引） | 任务产物 `reflex-artifact` | Agent 写 + 注册 | 注册即触发编译发布 |

⚠️ **只有 `protocol.json` 是自动编译的**；其余三份正文必须手写进 `work/reflex/`，缺文件会以空正文发布（不报错，表现为无规则命中、只能走小脑 / 兜底）。

⚠️ **技能源 ≠ 当前对局**：`reflex.ruleset.json` 只联动配置中心三表，运行时执行的是产物 `ruleset.json`（`expand_inline`，不查三表）。改战术 / 规则要同时同步运行态并重新注册索引。

⚠️ **`reflex.ruleset` 与 `reflex.ruleset.json` 是两个文件**：前者内容是一行纯文本 name（引用哪套规则集），后者是 `{name, tree}` 信封（规则集内容）。`create_skill(category=reflex_manual)` 的 imports **必须带 `reflex.ruleset` 声明**，且该 name 对应的规则集须已存在于策略配置中心；只传 `reflex.ruleset.json` 会报「反射技能必须提供 reflex.ruleset 子文件声明规则集名」。写 `reflex.ruleset.json` 才会联动落三表并自动补写声明文件。

> 路径口径：`fs_write` 用 `reflex/manual.md` 这类**相对工作目录**（`users/{uid}/agents/{agent_id}/work/`）的路径；`register_artifact_from_path` 的 `source_path` 相对其上一级私有根 `users/{uid}/agents/{agent_id}/`，因此要带 `work/` 前缀：`work/reflex/artifact.json` 正是 `fs_write` 写下的 `reflex/artifact.json`。两者必须同属该 Agent 私有目录，越界会被拒。

## 3. 字段契约

### 3.1 `game.protocol.json`

```json
{
  "game_id": "<game_id>",
  "version": 1,
  "bindings": {
    "game_action_move.up": [
      { "target": "tool:<工具全局名>", "hold_ms": 0, "args": { "<平台参数名>": "<平台定义的值>" } }
    ]
  },
  "batch": {
    "tool": "<支持批量提交的工具全局名>",
    "op_template": "<平台批量 op，如 act:batch:{actions}>",
    "separator": ",",
    "max_actions": 8,
    "hint": "动作组优先一次提交；工具不支持批量则按 bindings 逐条单发。"
  }
}
```

- `game_id` 必须等于技能 name；`version` 随协议升级递增。
- `args` 的键和值**由外部平台定义**（不同平台可能是命令参数、请求体字段或其他形式）；本系统只把它原样渲染进工具调用，不解释其语义。不要从别的项目照抄 `args`。
- `bindings` 实际只用 6 个 key：`game_action_move.up/.down/.left/.right`、`game_action_interact`、`game_action_wait`。
- ⚠️ 内部动作是**封闭 IR**：绑定可以随外部游戏增删（`version` 递增），但 key 不能超出这 6 个；要新增内部动作必须先改代码（`GameAction` / `action_key` / serde），只改协议 JSON 不会让规则集产出它。
- 值是一串 `GameInput`；**空数组 = 有意不输入**，与未声明不同。
- `GameInput` 只有 `target` / `hold_ms` / `args`；只有 `target: "tool:<name>"` 才是工具调用，其余留给未来直连后端，本系统不解释。
- **动作组怎么下发由协议 `batch` 决定**：声明了就走该工具一次提交（动作名从单动作 binding 的 `args.op` 推导，`{actions}` 用 `separator` 拼接）；没声明就按 bindings 逐条单发。协议必须写清楚用哪个工具批量提交，别让执行层猜。

### 3.2 规则集（源与运行时树同一格式）

- 信封 `{"name":"<规则集名>","tree":<根树>}`；名字非空、不得以 `builtin.` 开头。
- 叶子：`{"Check":...}` / `{"Act":...}` / `{"Acts":[...]}`（动作组）；`{"Policy":"<id>"}` 需要引擎注册 judgement——**产物树运行时是 NoopJudgement、恒 false，接入时不要用**。
- 组合：`Select`（声明顺序即优先级）/ `Sequence` / `While`（`[条件, 循环体]`）/ `Timeout`（`[秒数, 子树]`）。
- 产物树**禁用 `Ref`**（运行时索引为空，直接报 MissingRef）、**禁用 `{"Action":...}`**（那是引擎 serde 格式）。
- `Check`：字符串 `"dx"` 是 bool 事实简写；对象 `{"fact":"dx","op":{"Gte":1}}` 是完整比较。算子只有 `Bool / Eq / Gte / Lt / In / GteField / LtField`。
- `Act` 取 `GameAction` serde 名：`"Wait"` / `"Interact"` / `{"Move":"Left"}`（方向 `Up/Down/Left/Right`），**不是** `game_action_*` 协议键。`Acts` 是同形态数组，一轮命中产出多个动作，按声明顺序整体下发。
- ⚠️ **历史按动作组记录，不是单动作**：`hist_repeat_n` / `hist_oscillating` 比较的「动作」是整组 `action_keys` 拼成的字符串。`Acts` 下 `["left","right"]` 与 `["left","up"]` 是两条不同的历史条目；「连续 4 帧同动作」指连续 4 帧发**完全相同的组**，不是某一成员相同。单 `Act` 才等价于单动作比较。
- `*Field` 的阈值从 init facts 取；用它前先 `{"Check":{"fact":"cfg.x","op":{"Gte":1}}}` 守卫，否则阈值为 0 会恒命中。

#### 3.2.1 三层策略语言（规则直出 → 问小脑 → 问大脑改策略）

规则集不只是「命中即出招」的查表器，它是**可由大脑编写、能自我调整的策略语言**。同一棵规则树里能表达三层判断：

| 层 | 动作 | 谁决策 | 典型场景 |
|---|---|---|---|
| ① 实打实命中 | `Act` / `Acts`（游戏动作） | 规则集直返，零 LLM | 下意识反应：有敌人在左就往右 |
| ② 见招拆招 | `"AskCerebellum"`（元动作） | 规则集写守护条件，命中后强制升级小脑 | 历史显示卡住/振荡/撞墙，规则本身拿不准 |
| ③ 调整策略 | `"AskBrain"`（元动作） | 同场景反复升级小脑仍无改善 → 大脑重写规则 | 策略本身有问题，需要改规则树 |

**元动作**（serde 形态为字符串，不是 `game_action_*` 协议键）：
- `{"Act":"AskCerebellum"}` — 本帧强制走小脑裁决，**压过「规则意见明确」直返**；不翻译协议、不下发工具。
- `{"Act":"AskBrain"}` — 产出 `needs_brain`（理由 `StrategyStuck`），宿主转大脑重写策略；当前场景的小脑计数清零重计。

**历史 facts**（`Check` 可直接读的顶层标量，由运行时从会话内历史决策窗口注入）：

| fact | 含义 |
|---|---|
| `hist_repeat_n` | 末尾连续相同**动作组**的帧数（含本帧；4 = 连续 4 帧发完全相同的组） |
| `hist_oscillating` | 最近 4 帧呈 `A→B→A→B` 来回重试时为 1 |
| `hist_revisit_n` | 当前场景在选帧范围（时间窗口优先、不足则补更早帧）内的出现次数（含本帧） |
| `hist_scene_cerebellum_n` | **当前场景**累计的小脑判定次数（每次升级小脑 +1，`AskBrain` 后清零） |

⚠️ 场景键 = `signal.kind`（一次 Reflex 会话内 game_id 固定）。所以「同场景」= 同一类刺激。历史 facts 在决策前注入；payload 平铺在前、这里覆盖，避免与游戏字段撞名用 `hist_` 前缀。

⚠️ **历史窗口 = 时间 + 数量双重策略，大脑可调**：窗口时长是 `artifact.json` 的 `history_window_ms`（毫秒，缺省 30000 = 前 30 秒，钳在 [1000, 300000]），`fs_write` 改这个字段即热更新、下一帧生效——觉得当前场景需要更长上下文（如棋盘类慢决策）就调大，高频快反就调小。选帧时**优先取窗口内的帧**；若窗口内不足 16 帧（决策后停顿、poll 被调稀），就**往前补足到 16 帧**，保证「走一步停一会儿」这类稀疏历史仍能识别 `hist_oscillating` / `hist_repeat_n`。⚠️ 与 `poll.interval_ms` 解耦：按时间戳选帧而非固定帧数，小脑调 poll 间隔不会让「前 30 秒」漂移；**没有拍脑袋的帧数上限**：新帧进来只按时间淘汰（超时踢掉），保留多少帧 = `窗口时长 ÷ 实际帧间隔` 自然算出（10ms 一帧的 30 秒窗口自然留 3000 帧，1 秒一帧只留 30 帧）；唯一保底是至少留 16 帧供停顿时补帧。

⚠️ **三个易踩的语义边界**：
- **历史按动作组记录，不是单动作**：见 §3.2；`hist_repeat_n` 比较的是整组动作键序列。
- **元动作本身也进历史窗口**：`AskCerebellum` / `AskBrain` / 小脑的 `brain_intervene` 都会作为一条历史条目记下（键是 `reflex.ask_*` / `brain_intervene`）。它们会打断「连续同动作」计数——所以写 `hist_repeat_n Gte 4` 时，中间只要升过一次小脑就归零重数。这是阈值下限的来源：卡住判据不要用「连续 N 帧同动作」去等一个已被元动作打断的序列，要用 `hist_oscillating` / `hist_scene_cerebellum_n`。
- **单一 `signal.kind` 时 `hist_revisit_n` 是常量**：绝大多数游戏只有一个 kind（如 `state`/`frame`），此时窗口内每帧都是同场景，`hist_revisit_n` 恒等于「窗口内已记帧数」，**它不携带任何卡住信息**。别把它写进绕圈判据；只有在游戏会产出多种 kind（如 `frame` 与 `enemy_near` 交替）时它才有区分度。

**守护写法示例**（顺序放进 `Select`，声明顺序即优先级）：

```json
{"Select": [
  {"Sequence": [
    {"Check": {"fact": "hist_scene_cerebellum_n", "op": {"Gte": 3}}},
    {"Act": "AskBrain"}
  ]},
  {"Sequence": [
    {"Check": {"fact": "hist_oscillating", "op": {"Gte": 1}}},
    {"Act": "AskCerebellum"}
  ]},
  {"Sequence": [
    {"Check": {"fact": "can_right", "op": {"Gte": 1}}},
    {"Act": {"Move": "Right"}}
  ]},
  {"Act": "Wait"}
]}
```

这段的意思：同场景问小脑已 ≥3 次 → 请大脑重写策略；否则出现 A→B→A→B 振荡 → 交给小脑见招拆招；否则走正常游戏动作。阈值（3 次、4 帧振荡）**由大脑写进规则里**，不在代码里写死——大脑发现策略失效时自己 `fs_write` 改 `ruleset.json` 调阈值或加分支，下一帧生效。

⚠️ 元动作不参与协议绑定，`bindings` 里**不要**给 `reflex.ask_*` 写映射；它们由决策层拦截，不会变成工具调用。元动作命中时不再被当作「协议未声明的非法动作」剔除。

### 3.3 `artifact.json`

```json
{
  "schema_version": 3,
  "game_id": "<game_id>",
  "game_name": "<游戏显示名>",
  "skills": ["<game_id>-reflex"],
  "history_window_ms": 30000,
  "poll": {
    "tool_name": "<取数工具全局名>",
    "args": { "<平台参数名>": "<平台定义的值>" },
    "interval_ms": 1000,
    "signal": { "source": "game", "kind": "state" },
    "enabled": true
  }
}
```

- `skills` 是技能 **name** 列表；为空时回退用 `game_id` 当技能名。`game_id` 与 `skills` 至少一个非空。
- `poll.args` 是**直接传给外部取数工具的参数**，内容由平台决定；本系统只要求它能让该工具返回可读的状态快照，不规定参数名。
- ⚠️ `payload_pointer` 不要照抄成 `/stdout`：Shell / MCP 工具返回 `{"stdout":"<JSON 文本>"}`，pointer 抠出的是**字符串**，facts 平铺只认对象，结果整段状态读不到。这类工具**省略 pointer**，由 runtime 自己解析 `stdout` 里的 JSON 对象后平铺。
- `reflection` / `manual_draft` / `ruleset_suggestions` 只供复盘参考，**不参与快判**。
- `build` 与三份正文是宿主内存字段，不写进 JSON。
- `poll` 可选：低频场景（私信 / 游戏内消息）不填，靠消息投递驱动。
- `history_window_ms` 可选：历史决策窗口时长（默认 30000 = 前 30 秒，钳在 `[1000, 300000]`）。需要更长上下文时 `fs_write` 调大即热更新，下一帧生效；它是时间跨度、不随 `poll.interval_ms` 变化。窗口内不足 16 帧时会往前补足到 16 帧，所以停顿时也不会退化成「只有一帧」。

### 3.4 poll 与 facts

- `tool_name` 写工具**全局唯一 name**（不是运行时 id）；`args` 缺省 `{}`。
- `interval_ms` 钳在 `[100, 60000]`；`enabled:false` 暂停。实时帧游戏按游戏给出的 `recommended_poll_ms` 取（可低于 500ms），回合制 1000ms 足够。
- `signal.source` / `signal.kind` 会成为规则集事实键；`payload_pointer` 是 **JSON Pointer**（如 `/body/state`），缺省取整个结果。
- ⚠️ **Shell、MCP 这类返回 `{"stdout":"<JSON>"}` 的工具必须省略 pointer**，由 runtime 解析 `stdout` 后平铺。写 `/stdout` 抠出字符串，`Check` 只能读到 `source` / `kind`，等于整段状态被跳过——这是样例误导，不是「pointer 未命中」。
- **pointer 未命中 → 跳过本拍、不产信号**；工具失败只告警、不产信号。外部信号入口仍可推状态，poll 不是唯一状态源。
- facts = `source` / `kind` / `game_id` + payload **顶层标量**（整值拷贝、不递归）+ 若 `stdout` 是 JSON 对象再平铺一层（内层优先）。**只有顶层标量能进 `Check`；对象字段一律读不到**，需先在工具侧扁平化，或用 pointer 抠到标量。这条直接决定「能不能自动寻路」——对象里的位置 / 目标读不进规则集，就不要按可自动寻路设计。
- **邻接 / 可达性也必须扁平成标量**：若策略要判断「当前位置上下左右能不能走」「前方是不是墙 / 边界 / 障碍」，必须在取数时确认这类信息已经是顶层标量（如四个方向各一个 0/1）。棋盘 / 地图数组、坐标对象、嵌套的可见格列表都进不了 `Check`；取数没给就要求工具侧或游戏侧派生，否则只能按「不能自动寻路 / 只能走固定路线」设计，别写依赖它的规则。
- **先分清节拍：回合制 vs 实时帧驱动**。回合制游戏只有 `act:*` 推进，读状态是纯读；实时游戏按自己的时钟自动推进，读状态拿到的就是当前时刻，动作与推进解耦——不操作会落后甚至失败。接入前先确认是哪一类：实时游戏必须把**提前量**做成顶层标量（例如「目标会落到哪一列 / 还有几帧到达」「哪些方向当前可行 / 还有多紧迫」），只追当前坐标几乎必然反应不过来；棋盘数组依旧只给大脑看。不需要推流，用 poll 读状态即可。让游戏在状态里给出**当前帧数 / 每帧时长 / 推荐 poll 间隔**（顶层标量，如 `frame` / `tick_ms` / `recommended_poll_ms`），Agent 依此定 `interval_ms`，并以相邻两拍的帧数增量自检跳帧；不要写死 500ms。

### 3.5 视觉输入

- payload 里可带画面：`data:image/...;base64,` 字符串、`{mime_type,data_base64}`、`image_url` 对象；`image` / `screenshot` / `frame` 等键下的裸 base64 也认。
- 单帧最多 4 张，白名单 png/jpeg/gif/webp，单图约 10MB；按内容去重。
- 小脑动作裁决、poll 调参、大脑介入 / 指导都可带图；大脑指导还会带上用户消息附件。
- 决策模型要在 provider 配置里打开 `supports_vision`；否则框架剥掉图片、在文本里留占位说明，不会把图硬发给端点。

## 4. 接入流程

1. **读介绍，用本体归类**：规则（`game_rule`）、可观测量（`game_state`）、目标（`game_goal`）、动作（`game_action_*`）。先查本体词表与知识图谱，别凭字面造 term_key。
2. **抽动作表**：把游戏操作映射到 `GameAction` 三种 IR；复杂操作（放炸弹 / 开门 / 对话）收敛到 `Interact`，方向走 `Move`。
3. **定事实表**：poll 能拿到哪些事实？逐个定 `source` / `kind` 与 `payload_pointer`。⚠️ 只认 payload **顶层标量**：整值拷贝、不递归、对象字段读不到；Shell / MCP 的 `stdout` JSON 由 runtime 额外解一层，其余嵌套必须先扁平化或用 pointer 抠到标量。先确认「位置 / 目标」这类字段真能进 `Check`，再决定能不能自动寻路；同样确认「上下左右能不能走」有顶层标量（见 §3.4），否则规则集只能盲走或原地撞墙。若是实时游戏，再确认提前量 / 紧迫度标量是否存在（见 §3.4），并把 poll 间隔定得足够快；只给当前画面的话，规则集来不及反应。
4. **写协议 IDL**：为 6 个 action_key 写工具调用序列；`game_id` 用技能 name。
5. **写规则集**：确定信封名与根树（`Check` / `Act` / `Select` / `Sequence` / `While` / `Timeout`）。
6. **建规则集与技能（两段式，四步）**：`create_skill(category=reflex_manual)` 的硬前置是「imports 带 `reflex.ruleset` 声明 + 规则集已存在于策略配置中心」，所以**不能一步建完**。可复制顺序：
   1. `create_skill(category=manual, name=<game_id>)` → `update_skill_file_content("reflex.ruleset.json", {"name":"<game>-reflex","tree":...})`（普通 category 只落文本，不联动三表）。
   2. `update_skill(category=reflex_manual)`（这步不校验声明文件）。
   3. **再重写一次** `reflex.ruleset.json` —— 这次才联动落策略三表，并自动写出 `reflex.ruleset` 声明文件。
   4. `update_skill_file_content("game.protocol.json", ...)`（校验 `game_id` == 技能 name）→ `install_skill_to_agent` 装给目标 Agent。

   ⚠️ 直接以 `category=reflex_manual` + 只有 `reflex.ruleset.json` 建技能会报「反射技能必须提供 reflex.ruleset 子文件声明规则集名」——源文件不能代替声明文件；反过来只带声明文件但规则集没落三表，会报「规则集不存在，请先在策略配置中心创建」。
7. **写运行态产物**：`manual.md`、`game_manual.md`、`ruleset.json`、`artifact.json` 写到 `work/reflex/`；`artifact.skills` 指向具体游戏技能 name。
8. **注册发布**：`register_artifact_from_path(source_path="work/reflex/artifact.json", name="reflex-artifact", project_id, task_id)`。这一步才会编译 `protocol.json`、发布其余任务产物并重载快照。
9. **验证闭环**：`protocol_actions` 非空 → poll 有信号 → 规则集命中 → 动作执行 → 状态变化；再看 trace / 关键帧 / SSE。规则树结算结果在 trace 里，不必读整棵树。

> ⚠️ **CLI 类工具调研期必守**：用 `shell_exec` 试探平台命令时，子进程 HOME 默认被改写到用户隔离目录；而把同一命令注册成标准 Shell 工具（`args_template`）后执行时**继承父进程 HOME、没有这层覆盖**。两边看到的配置文件、登录态、数据目录可能完全不同。**调研阶段就把 HOME 显式设为沙箱外原父进程真正的 HOME**（调用时传 `env.HOME`，或先对齐执行环境再试命令），确认读到的是目标平台的真实数据；之后按调研结论直接创建工具即可，不要再在开发/运行期补 HOME。HTTP 工具走同一继承环境，没有这个偏差。

## 5. 需要用户配合时（工具是硬前置）

Reflex 场景不暴露 `tool_management`：**工具必须在进入 Reflex 前由用户建好并绑定**。缺工具时不要在旁路里硬接，立即停下来交还用户。

### 5.1 触发条件（命中任一就停）

| 情况 | 判定 |
|---|---|
| 所需工具不存在 | `poll` / 动作 `target` 指向的 `tool:<name>` 查不到 |
| 工具未绑定给本 Agent | 用户建了，但没绑到当前 Agent |
| 工具没挂 `reflex` tag | Reflex 场景看不到 |
| 需要新 MCP server | 要先建 server、同步、再绑工具 |
| 需要凭据 / 管理员授权 / 受限工具包 | 当前 Agent 无权完成 |
| 需要登录态 / session 凭据 | 调工具返回未登录 / 401 / session 失效，或平台要求先认证 |
| 需要人工登录 / 验证码 / 桌面授权 | 只能用户操作 |

### 5.2 必须做的三件事

1. **立即停**：不继续写协议/产物，不用 `shell` / `browser` 绕过，不循环重试，不伪造 binding。
2. **一次性发清**：用 `send_message` 发给发起本次接入的人类用户；拿不到 user_id 就把同一段作为本轮最终答复。不要挤牙膏，一条消息给全。
3. **等确认再继续**：用户回复「已创建并绑定」后，下一轮先试调一次工具；成功再继续发布，失败把错误原文发回。

需要登录态的 session 类游戏：先引导用户创建基础工具并完成凭据绑定，再写 `artifact.poll` 与动作参数里的 session 信息。身份归属按平台实际设置决定——用用户身份还是 Agent 身份，不要凭猜测写死。执行类 Shell 工具已默认注入当前 Agent / 用户的内部身份（`AI_ORZ_AGENT_ID`、`AI_ORZ_USER_ID`、`AI_ORZ_USERNAME`、`AI_ORZ_CALLER_TYPE` 等环境变量），脚本与工具模板可直接按需取用；凭据值走 Env 注入，不进参数与 trace。

### 5.3 给用户的固定模板

```text
需要你配合创建并绑定一个游戏工具，我才能继续接入。

工具名：<game>_<purpose>（全局唯一）
协议：HTTP / Shell / MCP
配置：
  - HTTP：<method> <url>，鉴权：<header / credential>
  - Shell：<command>，工作目录：<cwd>
  - MCP：server <name>，同步后勾选工具
参数 schema：
  <JSON Schema>
返回示例：
  <JSON>；若是 Shell/MCP 的 {"stdout":"<JSON>"} 则不要写 pointer，由 runtime 自动解一层
要求：
  1. 标签必须包含 reflex
  2. 绑定给 Agent：<agent 名称 / id>
  3. 不要用 neural / internal / admin 等保留 tag
  4. 若需登录态：先完成凭据绑定；脚本可读取 `AI_ORZ_*` 身份变量决定用用户还是 Agent 身份
完成后回复：「已创建并绑定：<工具名>」
```

### 5.4 恢复流程

1. 用户回复后，下一轮用 `poll.tool_name` 试调一次；成功 → 回到第 4 节第 8 步继续发布。
2. 仍失败 → 把接口返回的原始错误贴回用户，说明是「未绑定 / tag 不对 / 参数不符」哪一类。
3. 工具可用后再写协议 binding 与 `artifact.poll`，避免发布一个指向不存在工具的产物。

## 6. 运行期主循环

- 决策顺序（见 §3.2.1）：元动作 `AskBrain` → 规则集直返 → `AskCerebellum` 或「差距小 / 零命中」升级小脑 → 小脑失败 / 低置信度回退第一候选或 `Wait`。元动作命中时**压过直返**，因此每帧决策前都先扫最高优先级命中是否为元动作。
- 开局 / 匹配 / 结算等非游戏内操作不进 `GameAction`：小脑返回 `needs_brain`（理由 `FlowOperation`），由大脑理解画面后调工具（3s 冷却）；规则命中 `AskBrain` 则是 `StrategyStuck`，提示大脑 `fs_write` 改规则树（同样 3s 冷却）。
- 关键值：优先级差距 ≥2 直返、0/1 升级小脑；置信度 <0.6 标 `needs_reflection`；决策超时 1500ms 降级；`needs_brain` 转大脑介入（3s 冷却）。
- **动作一旦确定立即下发返回**；poll 调参作为特殊内部消息异步跑（1s 节流，`keep / pause / slow(5000) / normal(1500) / fast(500)`），不挡下一拍。
- 大脑指导 / 复盘走同一 `GuidanceStream`；改产物后**必须重新注册索引**才进入下一帧。
- 留痕：每轮 trace、关键帧（升级小脑 / 降级 / 变化，上限 64）、普通帧 5s 流水、SSE 帧事件。

## 7. 诊断矩阵

| 现象 | 先查 | 常见原因 |
|---|---|---|
| `protocol.json` bindings 空 | 技能 category / name / 可见性；artifact.game_id；快照 version | category 不是 `reflex_manual`；name≠game_id；技能未安装；game_id 大小写不匹配；**协议文件已改但快照仍 `version:0, bindings:{}`——重编译事件缺 agent/project/task scope 被跳过，在有对局上下文的 Agent 侧重写一次 `game.protocol.json` 补触发** |
| 动作不执行 | `protocol_actions`；binding；工具 | binding 缺失 / 空数组；target 非 `tool:`；工具未挂 `reflex` 或 name 不对；执行失败只告警 |
| poll 无信号 | `poll.enabled` / interval / tool_name / pointer | disabled；interval 0；工具失败；pointer 未命中（跳过本拍）；**Shell/MCP 的 `stdout` 写了 pointer → 抠出字符串、facts 整段平铺被跳过（省略 pointer）** |
| 工具缺失 / 不可见 | 工具是否存在、绑定、`reflex` tag | **立即停并发引导消息**；不要重试或用 shell/browser 绕过 |
| 工具结果与在外层直接调用不一致 | 环境变量 / 工作目录 / HOME、凭据、实例或配置选择 | 本系统侧先确认工具是否在隔离 HOME 下执行（`shell_exec` 默认 `Isolated`，可改 `home_mode=inherit` 或显式传 `env.HOME`）；CLI 类还要区分调研期 `shell_exec` 与注册后标准 Shell 工具的 HOME 策略差异（§4）；其余平台专属差异查该平台操作手册 |
| `create_skill` 报缺 `reflex.ruleset` / 规则集不存在 | imports 是否带声明文件；规则集是否已落三表 | 只传了 `reflex.ruleset.json` 当声明；从零建时未走第 4 节第 6 步的四步两段式流程 |
| 规则集不生效 | 运行态 `ruleset.json` 是否更新并重注册 | 只改了技能源；产物未重注册；树用了 `Ref` / `Action` / `Policy`；树非法保留上一版 |
| 发布没发生 | `artifact.json` 可读 / JSON 合法 / project+task | 索引缺失或非法；任务查询失败；只注册了三份正文 |
| 大脑指导没效果 | 是否重新注册索引 | 只 `fs_write` 未发布 |

## 8. 常见坑

- ❌ 把外部动作键当 `Act` → 只认 `Wait / Interact / Move`。
- ❌ 技能只挂 `game` tag、不设 `reflex_manual` → 协议与规则集都不生效。
- ❌ 把 `reflex.ruleset.json` 当 `reflex.ruleset` 传给 `create_skill` → 声明是一行 name、源文件是信封 JSON，两者缺一不可。
- ❌ 技能 name 与 game_id 不一致 → 协议被静默跳过。
- ❌ 改完 `work/reflex/` 不重新注册索引 → 下一帧仍用旧产物。
- ❌ 只改技能 `reflex.ruleset.json` → 当前对局不变（运行时读产物树）。
- ❌ 手改 `protocol.json` → 改技能 `game.protocol.json`，框架经技能变更事件自动重编译；**前提是事件带 agent/project/task scope**，否则重编译被跳过，快照停在 `version:0`，需在 Agent 对局上下文里重写一次协议文件补触发。
- ❌ `Ref` / `Action` / `Policy` 写进产物树 → 装载失败或恒不命中。
- ❌ `*Field` 无前置守卫 → 阈值为 0 恒命中。
- ❌ 工具缺失还继续写产物 / 用 `shell` 绕过 → 应立即停，按第 5 节一次性发清引导。
- ❌ Shell / MCP 的 `stdout` 写 `payload_pointer` → 抠出字符串、facts 整段平铺被跳过；省略 pointer 让 runtime 自己解一层。
- ❌ pointer 指向嵌套对象 / interval < 100ms → 读不到事实 / 被钳制；实时游戏也别写死 500ms，按 `recommended_poll_ms` 来。
- ❌ 把某平台的命令 / 环境变量 / 目录写进本指南或跨游戏产物 → 平台细节只进该平台自己的操作手册，由用户或平台文档提供；本指南只规定取数方式与内部格式。
- ❌ 调研期用隔离 HOME 的 shell 执行就下结论 → 注册成标准 Shell 工具后 HOME 不再被覆盖，两边数据可能不同；调研时先对齐父进程真实 HOME（§4）。

## 9. 契约锚点（改代码时同步本指南）

- 技能常量与类别：`src/models/skill.rs`
- 反射技能声明 / 规则集前置校验：`src/service/domain/hr/skill.rs`
- 协议加载与 name 校验：`src/service/domain/runtime/reflex_brain.rs`
- 编译发布：`src/service/domain/runtime/reflex_publish.rs`
- 产物结构与字段：`src/models/reflex_artifact.rs`
- 规则集装载：`src/pkg/policy/rule_set/loader.rs`、`src/pkg/policy/rule_set/game.rs`
- 运行时决策 / facts / 执行：`src/service/domain/runtime/reflex_decision.rs`
- 旁路提示词（发布步骤）：`src/service/dal/agent/builder/default.rs`
