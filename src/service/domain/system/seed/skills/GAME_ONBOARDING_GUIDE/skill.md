# 游戏接入指南

> **元技能**：把一款外部游戏翻译成本系统可运行的 Reflex 能力（具体游戏技能 + 输入协议 + 动态决策脚本 + 产物索引）。「把游戏接进来 / 建 Reflex 技能 / 写 game.protocol.json / 写 script.rhai」时读全文；具体某款游戏怎么玩不在这里。
>
> 读法：先过第 0 节检查表，再按第 4 节流程执行；字段以第 3 节为准，出问题查第 7 节诊断矩阵。
>
> **平台无关**：本指南不假定任何具体游戏平台（CLI / HTTP / 桌面脚本等），也不假定任何游戏的输出结构。平台特有的命令、参数、目录、环境变量与凭据，由该平台自身的操作手册或用户提供；本指南只规定两件事——**通过什么方式取数**（工具 + poll / 外部信号）与**取到后怎么交给决策脚本**（`script.rhai` / `game.protocol.json` / `artifact.json`）。游戏状态怎么解析、哪些字段重要、语义是什么，由**决策脚本自己**处理；协议只声明动作绑定，不再替脚本解析状态。

## 0. 接入前检查表（缺一不可）

| # | 前置 | 硬约束 | 不满足的后果 |
|---|------|--------|--------------|
| 1 | 技能类别 | `category = reflex_manual`；从零建走「普通 category 建 → 改 `reflex_manual` → 写 `reflex.script.rhai`」三步（见 §4 第 6 步） | 直接以 `reflex_manual` 建会报缺 `reflex.script` 声明 / 脚本源 |
| 2 | 技能名 | **等于 `game_id`**（大小写不敏感），且已安装给该 Agent 可见 | 协议被跳过，`protocol.json` 为空 |
| 3 | 外部工具 | 先在常规模式 `create_tool` 并挂 `reflex` tag | Reflex 拿不到工具；场景内禁止造工具，缺失时必须停下来引导用户 |
| 4 | 协议 | `game.protocol.json.game_id` == 技能 name；`bindings` 只写 6 个 action_key | 动作无法翻译；多余 binding 是死配置 |
| 5 | 决策脚本 | 技能侧 `reflex.script.rhai`（长期源，自动落脚本资产 `<game_id>.script` + 回写 `reflex.script` 声明）+ 运行态 `work/reflex/script.rhai`；必须提供 `fn decide(input)`，输出遵守 §3.2 | 编译失败拒绝落库 / 拒绝发布；运行期非法输出降级到大脑 |
| 6 | 发布 | 写 `work/reflex/` 下的 `manual.md`、`game_manual.md`、`script.rhai`、`artifact.json`，再注册 `artifact.json`（name=`reflex-artifact`，带 project/task） | 只注册正文不会发布；缺 `script.rhai` 或内容为空会拒绝发布 |
| 7 | 单局 | 一个 Agent 同时只服务一款游戏 | 后一次产物覆盖前一次；换游戏先退出 Reflex |
| 8 | 开局能力 | 非对局操作（开局、匹配、结算确认）由脚本 `route: "brain"` 交给大脑调工具完成 | 脚本只会输出协议动作；没人开局就永远空转，别把 `start` 写进 binding |
| 9 | CLI 取数一致 | 调研期用 `shell_exec` 跑命令会改写 HOME；注册成标准 Shell 工具后不再覆盖，调研必须显式对齐沙箱外父进程的真实 HOME（HTTP 工具无此问题） | 按另一套配置/数据调研，产物基于错误事实生成 |
| 10 | 共享库先查 | 写脚本前 `list_policy_fragments` 查现成片段；可复用的通用函数**提取成片段**，不要复制进每个脚本（见 §2 末、§3.3） | 每个游戏各自维护同一份解析/缓存，改一处漏一片 |

> `game` tag 只影响检索；加载只看 `category` + 名称 + 可见性。

## 1. 边界：谁拥有什么

| 对象 | 归属 | 我们做什么 |
|---|---|---|
| 玩法、状态字段、动作键、对局管理 | 外部游戏 / 其所属平台 | 不抄进本系统；由平台手册或用户提供具体取数参数与动作参数 |
| 游戏概念（规则 / 状态 / 动作 / 目标） | 本体 `game_*` | 只引用 term_key，不造词 |
| 跨游戏动作意图 | `GameAction` IR | 协议只绑定 6 个动作键 |
| **决策逻辑** | **动态脚本 `script.rhai`** | 脚本自己解析游戏输出、返回结构化决策；**所有判断都显式写在脚本里**，框架不提供隐式兜底 |
| 动作 → 输入 | `game.protocol.json` | 产出 IDL |
| 状态拉取 | `artifact.json.poll` | 声明工具 / 初始间隔 / 信号形状 |
| 对局变量 | `artifact.json.match` | 扁平字符串 map（对局标识 / 校验 token 等），随产物刷新；脚本用 `input.context["match"]` 读（Rhai 里 `match` 是保留字），工具按 `header_injections` / `env_injections` 注入 |
| 外部工具 | 平台工具 `tool:<name>` | 只按全局唯一 name 引用 |

一句话：**「怎么玩」在外部，「怎么解析、怎么想、怎么翻译」在脚本；框架只定输入输出协议。**

## 2. 两套文件：长期源 vs 当前运行态

| 长期源（技能库） | 当前运行态（`{agent}/work/reflex/`） | 谁生成 | 何时生效 |
|---|---|---|---|
| `skill.md`（战术理念） | `manual.md`（战术手册） | Agent 写 | 重新注册索引后 |
| —— | `game_manual.md`（操作全集） | Agent 写 | 同上 |
| `reflex.script.rhai`（**脚本长期源**） | `script.rhai`（**决策主路径**） | Agent 写 | 写技能时联动落库；写运行态后重注册索引生效 |
| `reflex.script`（声明：**一行**脚本资产 id） | —— | 写 `reflex.script.rhai` 时框架同步 | 建技能时必带 |
| `game.protocol.json`（IDL） | `protocol.json`（只读快照） | **框架自动编译** | 协议变更事件 / 重新发布 |
| `artifact.json`（索引 + 当前对局变量） | 任务产物 `reflex-artifact` | Agent 写 + 注册 | 注册即触发编译发布 / 快照刷新 |

> 旧版 `reflex.ruleset` / `reflex.ruleset.json` / `ruleset.json` **已完全移除**，运行时不再读取；存量技能必须把逻辑迁移进 `reflex.script.rhai` 并删除旧声明。

⚠️ **只有 `protocol.json` 是自动编译的**；`manual.md` / `game_manual.md` / `script.rhai` 必须手写进 `work/reflex/`。缺 `script.rhai` 或内容为空会**拒绝发布**（不再以空正文落库）；没有脚本 = 主路径没有决策逻辑，无法运行。

⚠️ **技能源 ≠ 当前对局**：运行时执行的是产物 `script.rhai`，不是技能目录里的源文件。改脚本 / 战术要同时同步运行态并重新注册索引。

⚠️ **脚本存哪里（两级）**：
- **长期源**：`update_skill_file_content("reflex.script.rhai", <源码>)`。框架会先编译，再 upsert 一份 `kind='script'` 的策略资产（id 默认 `<game_id>.script`，已有 `reflex.script` 声明时沿用声明），并自动回写 `reflex.script` 声明；编译失败直接拒绝，不落库。
- **当前运行态**：`work/reflex/script.rhai`（随任务产物 `reflex-script` 落库，可会话内随时改、立即生效，**调试期不写 DB**）。只有在「退出 Reflex / 用户要求总结」时才把定稿脚本用 `update_skill_file_content` 写回技能长期源。
- 下一局复用：先读技能 `reflex.script.rhai`，再 `fs_write` 到 `work/reflex/script.rhai`，重新注册索引即可。

⚠️ **跨游戏复用：脚本片段 = 平台内置的共享基础库**：多个脚本常共用同一段帧解析 / 缓存去重 / 网格判定，这部分存策略配置中心的**可复用片段**，不要抄进每个脚本。片段是长期积累的公共库——每次写新脚本先来这儿找，找不到再把通用函数提出来。

- **先查**（写新脚本第一步）：`list_policy_fragments(keyword="<你要干的事>")` → 命中就 `get_policy_fragment(name)` 看清函数签名再用。列表的 `keyword` 同时匹配 **name 和 description**，description 写得好不好直接决定它能不能被搜到。
- **再复用**：脚本里写 `frame_lib::parse(input.signal.payload)`（`命名空间::函数`）。编译期**不校验命名空间**，拼错/片段不存在只会在运行期报 `Module not found` 并降级。
- **后沉淀**（确实没有现成的才做）：`save_policy_fragment(name="frame_lib", body=<纯函数库>, description=<见下>)`，按 name 幂等 upsert，保存后立即可用。旧游戏脚本里的通用函数也是候选——提取成片段，再让新脚本引用它，而不是跨技能复制。
- **`description` 当代码注释写**（它是唯一的检索面）：一行用途 + 导出函数签名（含返回）+ 关键假设 + 检索关键词（中英文别名都要有）。例：`"帧信封解析与去重缓存：parse_envelope(payload)->Map 把 <平台信封> 拆成状态；seen_before(key)->bool 基于 mem_* 的 N 帧去重。关键词：frame, envelope, payload, cache, dedupe, 帧解析, 去重"`
- **只收平台无关的纯函数**：帧解析、缓存/去重、网格与坐标、动作组拼装、振荡检测等；具体玩法规则留在该游戏脚本里。片段自包含——**不引用其他片段命名空间**（注册顺序会变成隐式依赖），除 `mem_*` 外不依赖宿主状态。
- **演进是共享契约**：优先**只加函数**，不改已有签名（rhai 编译期不查，改签名只有运行期才炸）；确需改就换新 name，改完调用方再 `disable_policy_fragment` 旧片段。停用后引用它的脚本下次运行才失败，顺序不能反。
- **命名约束**：合法标识符（字母 / 下划线开头，只含字母数字下划线），`builtin.` / `builtin_` 都是系统保留前缀、工具写不进；列表 / 详情里的 `builtin: true` 表示系统资产，只读可直接用。
- **Reflex 内即可用**：这 4 个工具带 `policy` tag，反射场景放通；复盘时直接沉淀，不用退出反射去建。

**内置基础库（`builtin_*`，随 seed 下发、只读）**：写脚本先看这些，别重复造。签名以 `list_policy_fragments` / `get_policy_fragment` 返回的 description 为准（它就是文档）。

| 命名空间 | 用途 | 常用函数 |
|---|---|---|
| `builtin_value` | 取值 / 类型兜底 | `get_or(map,key,fallback)`、`dig(root,"a.b.0",fallback)`（按路径安全下钻）、`pick(map,keys)`（投影子集）、`num_or(v,fallback)`、`list_or(v,fallback)` |
| `builtin_text` | 文本处理 | `tokens(s,sep)`（切分 + trim + 去空项）、`contains_any(s,needles)`、`int_or(s,fallback)` |
| `builtin_grid` | 网格几何（平台无关） | `dirs4()/dirs8()`、`step(x,y,dir)`、`neighbors4(x,y)`、`manhattan/chebyshev(x1,y1,x2,y2)`、`in_bounds(x,y,w,h)`、`clamp(v,lo,hi)` |
| `builtin_cache` | 会话缓存（`mem_*` 包装） | `first_time(key)`、`bump(key)`、`load/store`、`log(key,item,max)`、`clear(key)` |

> 这些是系统资产：**不能改、不能覆盖**。缺功能就新建自己的片段名（如 `frame_lib`），不要复制一份 `builtin_*` 的实现来改。

> 路径口径：`fs_write` 用 `reflex/script.rhai` 这类**相对工作目录**（`users/{uid}/agents/{agent_id}/work/`）的路径；`register_artifact_from_path` 的 `source_path` 相对其上一级私有根 `users/{uid}/agents/{agent_id}/`，因此要带 `work/` 前缀：`work/reflex/artifact.json` 正是 `fs_write` 写下的 `reflex/artifact.json`。两者必须同属该 Agent 私有目录，越界会被拒。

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
- `args` 的键和值**由外部平台定义**；本系统只把它原样渲染进工具调用，不解释其语义。
- `bindings` 实际只用 6 个 key：`game_action_move.up/.down/.left/.right`、`game_action_interact`、`game_action_wait`。
- ⚠️ 内部动作是**封闭 IR**：key 不能超出这 6 个；要新增内部动作必须先改代码（`GameAction` / `action_key` / serde）。
- 值是一串 `GameInput`；**空数组 = 有意不输入**，与未声明不同。
- `GameInput` 只有 `target` / `hold_ms` / `args`；只有 `target: "tool:<name>"` 才是工具调用。
- **动作组怎么下发由协议 `batch` 决定**：声明了就走该工具一次提交；没声明就按 bindings 逐条单发。
- `state` 段声明游戏输出的重点字段与语义（`root_pointer` / `fields[].path`、`volatile`）。框架只把它作为 `context.protocol.state` 交给脚本参考，**不替脚本解析 `payload`**；不写也不影响脚本读原始载荷。

### 3.2 决策脚本 `script.rhai`（主路径）

脚本是「胶水层」：**一面朝我们的固定协议，一面朝游戏**。

```text
fn decide(input) -> Map
```

输入（框架固定，**批量**：一拍攒到的帧整批交给脚本，只调用一次 `decide`；不解析、不截断 `payload`）：

```rhai
input = #{
  signals: [                // 一拍积压的全部帧，按到达顺序旧→新
    #{ source: "game", kind: "state", at_ms: 1730000000000, payload: #{ ... } },
    #{ source: "game", kind: "state", at_ms: 1730000000100, payload: #{ ... } }
  ],
  signal: #{ ... },         // 最新一帧（signals[-1]）的便捷别名，不代表逐帧调用
  context: #{
    game_id: "bomberman",
    game_name: "炸弹人",
    build: "b...",            // 产物内容摘要
    round: 42,                // 会话内第几批判定（一批 = 一个 round）
    session_id: "...",
    protocol_actions: ["game_action_move.up", "..."],
    poll_interval_ms: 150,    // 当前基线（可空）
    batch_size: 2,            // 本批帧数
    protocol: #{              // game.protocol.json 的声明；无协议时为 null
      version: 1,
      state: #{ root_pointer: "/stdout", fields: [ /* name/path/label/semantic/volatile */ ] },
      batch: #{ tool: "...", op_template: "act:batch:{actions}", separator: ",", max_actions: 8 }
    },
    match: #{                 // artifact.json 的 match 扁平字符串 map；未填为 #{}
      match_id: "m-42",
      token: "per-match-token"
    }
  },
  actions: [ "..." ],         // 协议允许的动作键，等价于 context.protocol_actions
  brain: null                 // 首轮恒为 null；小脑/战术脑答完后**带同一批帧**重放时为 #{ pick, confidence }
}
```

⚠️ **framework ↔ script 是批量接口**：`signals` 是完整输入，`signal` 只是最新帧别名；小脑介入时回滚 `mem_*` 后重放的是**同一批帧**，不是只重放最新一帧。输出 `actions` 是**列表**，由协议 `batch` 决定一次提交还是按 `bindings` 逐条单发。`context.protocol.state` 里的字段路径相对 `payload`（或 `root_pointer` 指向的位置），脚本按声明取字段，不靠猜信封结构；`volatile` 字段仍可进 `mem_*`，但不要拿来做场景键。

⚠️ **对局变量（`context["match"]`）**：来自 `artifact.json.match`（扁平字符串 map，随产物快照刷新）。新一局 / 新一轮由大脑更新 artifact.json 后，脚本自己按 `context["match"]` 里的对局标识（如 `match_id`）判断是否清理 `mem_*` 记忆——框架不代清（上下局可能有关联）。工具调用时的 header / env 注入也取同一份 `match`，按工具配置的 `{{match.<key>}}` 模板渲染；脚本与工具调用看到的永远同一份 `match`。**业务参数**由脚本从 `context["match"]` / 信号里构造后放进动作 `args`（工具配置保持静态，不再往 url/query/body 里写 `{{match.*}}`）；鉴权 token 等传输层凭据仍走 header/env 注入，不要塞进 `args`。⚠️ Rhai 里 `match` 是保留字，不能用点号访问，脚本必须写 `input.context["match"]["match_id"]`（或先 `let m = input.context["match"]; m["match_id"]`）。

输出（字段均可选，除 `route` 与 `act` 的 `actions`）：

| 字段 | 含义 |
|---|---|
| `route` | `act`（缺省）/ `cerebellum` / `tactic` / `brain` / `wait` |
| `actions` / `action` | 动作组（协议 action_key）。`actions` 项可以是字符串，也可以是 `#{ action: "key", args: #{ ... } }`；`action` 是单值简写（不带 args）。`route=act` 必填；`cerebellum` / `tactic` / `brain` 时是**兜底动作**（超时 / 不可用 / 超上限就执行它） |
| `reason` | 本次判据，写入 trace |
| `ask` | 你要问模型的问题 + 回答它所需的**关键上下文**。`cerebellum` / `tactic` / `brain` 时使用，长度由你自己控（框架只拼玩法手册和 game_id） |
| `timeout_ms` | **只约束小脑**（`route=cerebellum`）：等它多久（毫秒），缺省 3000，钳在 800~5000。实时游戏调低；战术脑 / 大脑是大模型，不受此值限制 |
| `options` | `cerebellum` / `tactic` 的候选动作键；空 = 协议动作全集 |
| `confidence` | 小脑/大脑介入的置信度（0~1） |
| `brain_reason` | `flow`（流程操作）或 `strategy`（策略失效） |
| `scene` | 同一场景的小脑调用计数键 + 大脑去重键；空 = `source:kind` |
| `poll_interval_ms` | 直接改会话拉取节奏；`0` = 暂停 |
| `needs_reflection` | 标记本帧是关键帧（值得复盘）；框架只按它做统计 |

**输入输出必须对齐的字段（写脚本前逐项核对）**：

| 脚本侧 | 对齐到 | 硬约束 |
|---|---|---|
| `input.signals[]` / `input.signal` | 一拍积压的全部帧（旧→新）/ 最新帧别名 | 一次 `decide` 看完整批；小脑重放也是同一批；不要假设逐帧调用 |
| `context.game_id` | 技能 name / `game.protocol.json.game_id` | 大小写不敏感相等；不一致协议会被跳过 |
| `context.protocol.state` / `batch` | `game.protocol.json` 的 `state` / `batch` 段 | 字段路径与批量提交约定由协议声明，框架不替脚本解析 payload |
| `context["match"]` | `artifact.json.match` | 扁平字符串 map；脚本按其中的对局标识自行决定是否清 `mem_*`，框架不自动重置记忆 |
| `context.protocol_actions` / 顶层 `actions` | `game.protocol.json.bindings` 的 key | 动作白名单的唯一来源，脚本不要自己造 key |
| `output.actions` / `output.action` | 同上动作键 | 每批校验；协议外 key、元动作哨兵一律拒绝并上报大脑 |
| 动作项的 `args` | 协议 binding 对应工具步骤的入参 | 必须是 map；与 binding 基础 args 合并（脚本同名键优先），要求该动作 binding **恰好一个工具步骤**（多步骤无法确定合并目标，会被拒绝并降级大脑）；含带参动作时整组逐条单发、不走 `batch`；类型原样传 JSON（数字不转字符串） |
| `output.ask` / `options` / `confidence` | 小脑 / 战术脑（`route=cerebellum` / `tactic`） | `ask` 写清要判什么 + 你已解析出的关键上下文，不要再让框架猜 payload 字段 |
| `output.scene` / `brain_reason` | 大脑去重（`route=brain`） | `flow`=开局/匹配/结算，`strategy`=策略失效 |
| `output.poll_interval_ms` | `artifact.json.poll.interval_ms`（初始基线） | 运行期覆盖基线；`0`=暂停；下限 100ms |
| `output.reason` / `note()` | trace | 只留痕，不参与路由 |
| `output.needs_reflection` | 复盘标记 | 写入 trace，不影响本帧执行 |

路由语义：

- `act`：直接下发动作组。框架校验每个 key 都在当前协议 `bindings` 内；不在则降级。
- `cerebellum`：**问小脑一个判断，答案回到脚本继续处理**。它是脚本的一个函数调用，
  不是把决策权交出去：
  - 首轮返回 `route: "cerebellum"` + `ask`（问题与关键上下文）+ `actions`（兜底动作）；
  - 框架拼上玩法手册后问小脑，拿到 `#{ pick, confidence }` 回填进 `input.brain`，
    **带同一帧的原始输入重跑 `decide`**；第二次执行看到 `input.brain` 有值就走另一条分支。
  - 超时 / 模型不可用 / 同场景问够 2 次：**直接用你给的 `actions` 继续跑**，
    不阻塞、不升级大脑。所以 `actions` 必须给，而且应当是可接受的保守动作。
  - 重放前框架会回滚 `mem_*`，脚本副作用（`mem_incr` 等）不会被记两次。
- `tactic`：**问战术大脑本回合怎么走，答案回到脚本继续处理**（回合制专用档）。
  和小脑同形——`#{ pick, confidence }` 回填 `input.brain`、带同一批帧重跑 `decide`，
  用法与 `cerebellum` 完全一致，只是换了个更懂玩法的裁判：
  - 战术大脑是**你自己的大脑模型**同步单次调用（零工具、不写产物、不做战略反思），
    它看得到玩法手册和协议投影状态，专解「当前这一步选哪个动作」；
  - 用它当小脑的升级：小脑只能从候选里凭轻量信息挑，战术大脑能结合玩法做战术判断；
  - **失败不会卡住也不会异步升级**：战术大脑调用失败 / 没给出候选内的动作，框架会
    强制退回小脑「必须选一个」，`actions` 兜底仍需给；
  - 它不占异步战略脑的 worker，等待期没有工具副作用——回合制等答案时游戏侧零多余操作。
  - ⚠️ 它是**同步等待、不设调用级短超时**：大脑推理本就耗时几十秒，不受 `timeout_ms`
    钳制；只靠底层 LLM 超时兜底（防下游挂死），本回合内返回即可。回合窗口节奏由
    `poll_interval_ms` / 上层回合时钟控制，两者不要混用。
- `brain`：交大脑改策略（异步）。`flow` = 开局/匹配/结算等流程操作，`strategy` = 策略反复失效。
  `ask` 写清**具体问题和场景诉求**（大脑据此改脚本 / 补片段）。`actions` 同样作为兜底动作
  在它思考期间照常执行——大脑一次要几十秒，这期间不能站着不动。
  ⚠️ `tactic` 与 `brain` 虽用同一个大脑模型，但 `tactic` 是同步单次解本回合、`brain` 是异步
  多轮改产物；解本回合用 `tactic`，不要为了一个动作去写 `brain`（那会拖几十秒且改坏产物）。
- 脚本抛错 / 输出违反协议：说明脚本本身有问题，**直接上报大脑**，不再用任何规则集接盘。
- `wait`：原地等待。

宿主函数（脚本内直接调用）：

| 函数 | 用途 |
|---|---|
| `mem_get(key)` / `mem_set(key, value)` / `mem_exists(key)` / `mem_clear(key)` | 会话级工作记忆 |
| `mem_incr(key, delta)` / `mem_push_bounded(key, value, max)` | 计数 / 有界日志 |
| `note(text)` | 写一条复盘备注（进 trace，不参与决策） |

⚠️ **记忆按会话隔离、按 build 自动重置**：新策略不会继承旧策略的计数。要跨会话沉淀就写回产物 / 技能，不要依赖记忆。

⚠️ **沙箱**：没有 IO / 网络 / 时间 / 随机 / `eval` / `import`；单次执行有操作数与容器大小上限。脚本死循环会被截断并降级，不会挂死快通道。

示例：

```rhai
fn decide(input) {
    let s = input.signal.payload;
    // 脚本自己认字段：这里假设游戏输出 #{ player: #{x, y}, goal: #{x, y}, phase, zone }
    let phase = s.phase;
    if phase == "menu" {
        // 流程操作交大脑。兜底动作让它在思考的几十秒里不至于站着不动。
        return #{ route: "brain", brain_reason: "flow",
                  ask: "停在主菜单，需要点击开始按钮",
                  actions: ["game_action_wait"] };
    }

    // 小脑答完后框架会带答案重跑本帧：这一支就是「拿到结论之后」。
    if input.brain != () {
        if input.brain.pick == "game_action_interact" && s.door_unlocked {
            return #{ route: "act", actions: ["game_action_move.up", "game_action_interact"],
                      reason: "小脑确认门已解锁" };
        }
    }

    let dx = s.goal.x - s.player.x;
    let dy = s.goal.y - s.player.y;
    let actions = [];
    if dx > 0 { actions.push("game_action_move.right"); }
    if dx < 0 { actions.push("game_action_move.left"); }
    if dy > 0 { actions.push("game_action_move.down"); }
    if dy < 0 { actions.push("game_action_move.up"); }
    if actions.is_empty() { actions.push("game_action_interact"); }

    // 重复 8 帧：这是脚本自己能判断的事，自己换招，不要问模型。
    let repeats = mem_incr("repeat", 1);
    if repeats > 8 {
        mem_set("repeat", 0);
        return #{ route: "act", actions: ["game_action_move.left"], reason: "原地卡住，换方向探路" };
    }

    // 只有「脚本逻辑里没有的新模式」才问小脑：问题 + 关键上下文 + 兜底动作，缺一不可。
    if s.zone != mem_get("known_zone") && !mem_exists("asked_new_zone") {
        mem_set("asked_new_zone", true);
        return #{ route: "cerebellum",
                  ask: "首次进入 " + s.zone.to_string() + "，目标是 " + s.goal.name.to_string(),
                  actions: actions,             // 小脑超时 / 不可用就用它
                  scene: "new_zone:" + s.zone.to_string(),  // 同场景最多问 2 次
                  timeout_ms: 1200 };           // 实时游戏别等太久
    }

    #{ route: "act", actions: actions, reason: "朝目标移动", poll_interval_ms: 150 }
}
```

### 3.2.1 Rhai 语法参考（官方文档，写脚本前可随时查阅）

本系统脚本是 **Rhai**（不是 JavaScript / Lua / Python）。版本以仓库 `Cargo.lock` 为准：当前 **1.27.0**，与官方 Book 版本一致。语法不确定时直接查官方文档，不要凭别的语言习惯猜：

| 主题 | 链接 |
|---|---|
| Rhai Book 总目录 | https://rhai.rs/book/ |
| 值与类型 | https://rhai.rs/book/language/values-and-types.html |
| 变量与作用域 | https://rhai.rs/book/language/variables.html |
| 语句与表达式 | https://rhai.rs/book/language/statements.html |
| 函数（`fn`） | https://rhai.rs/book/language/functions.html |
| 数组 | https://rhai.rs/book/language/arrays.html |
| 对象 Map（`#{ ... }`） | https://rhai.rs/book/language/object-maps.html |
| 字符串 | https://rhai.rs/book/language/strings-chars.html |
| `in` 判断键是否存在 | https://rhai.rs/book/language/in.html |
| 条件分支（`if` / `switch`） | https://rhai.rs/book/language/if.html · https://rhai.rs/book/language/switch.html |
| 循环（`for` / `while`） | https://rhai.rs/book/language/for.html · https://rhai.rs/book/language/while.html |
| 逻辑 / 赋值运算符 | https://rhai.rs/book/language/logic.html · https://rhai.rs/book/language/assignment-op.html |
| JSON 互转 | https://rhai.rs/book/language/json.html |
| 错误处理（`try/catch`） | https://rhai.rs/book/language/try-catch.html |
| Rust API 文档 | https://docs.rs/rhai/1.27.0/rhai/ |

⚠️ **本沙箱与标准 Rhai 的差异**（以本节为准，文档里能用的不代表这里能用）：

- 关闭：`eval` / `import` / `export` / `print` / `debug` / `sleep`；没有 IO、网络、随机数、正则。
- 只额外提供 §3.2 列出的宿主函数：`mem_get` / `mem_set` / `mem_exists` / `mem_incr` / `mem_push_bounded` / `mem_clear` / `note`。
- 有操作数、递归深度、字符串 / 数组 / Map 大小上限；死循环会被截断并降级。
- `payload` 是普通 Map / Array / 标量，按 Rhai 的值语义读写；不存在「JS 对象方法」那套 API。
- 时间只有 `timestamp()`（单调时钟，可相减测耗时）；**决策不要依赖绝对时间**，需要节奏就用 `mem_*` 记帧数或 `poll_interval_ms`。

⚠️ **三个和各语言都不一样、实测必踩的坑**：

| 写法 | 结果 | 正确写法 |
|---|---|---|
| `raw.trim().len` | 报「Unknown property 'len'」 | `trim()` / `to_upper()` / `to_lower()` 等字符串方法是**原地修改、返回 unit**：`let s = raw; s.trim(); s.len` |
| `map.len` | 返回 unit（Map 没有 `len`） | `map.keys().len` |
| `try { a } catch (e) { b }` 当函数最后一句 | 函数返回 unit（catch 分支的值不透传） | 两侧都显式 `return`：`try { return a; } catch (e) { return b; }` |

最小语法速查（都是本系统脚本里实际会用的形态）：

```rhai
// Map / 数组
let s = #{ player: #{ x: 1, y: 2 }, phase: "play" };
if "player" in s { let x = s.player.x; }   // 键不存在时先用 in 判
let actions = [];
actions.push("game_action_move.up");
if actions.len > 0 { /* ... */ }
if actions.is_empty() { /* ... */ }

// 分支 / 循环
if s.phase == "menu" {
    return #{ route: "brain", brain_reason: "flow", ask: "主菜单没有已知按钮，需要更新脚本", actions: ["game_action_wait"] };
} else if s.phase == "play" {
    for a in actions { note(a); }
}

// 访问带点号的键（协议字段名含 `.` 时用下标）
let value = s["some.key"];

// 显式返回：所有异常/未知分支都 return 明确 route
return #{ route: "wait", reason: "状态未知" };
```

### 3.3 脚本复用（替代旧规则集）

可复用的判断不再写成规则树，统一沉淀为**脚本资产**（从公共到专有、从长期到临时）：

1. **跨游戏公共库（片段）**：先 `list_policy_fragments(keyword=...)` 找现成的帧解析 / 缓存去重 / 网格判定；命中就 `get_policy_fragment` 看签名后 `ns::fn()` 直接调。没有现成的，才把通用函数提取成片段（§2）——**先查共享库，再写新代码**。
2. **技能长期源**：`reflex.script.rhai` → 框架编译落库为 `<game_id>.script`（`kind='script'`），技能 `reflex.script` 只记 id。
3. **当前运行态**：`work/reflex/script.rhai`，随任务产物生效，调试期直接改、不写 DB。
4. **跨对局复用**：读技能 `reflex.script.rhai` → `fs_write` 到 `work/reflex/script.rhai` → 重新注册索引；按游戏派生新脚本时沿用同一份函数与 `mem_*` 约定。
5. **脚本内组织**：把可复用的解析 / 判定抽成 Rhai `fn`（如 `parse_state`、`choose_action`），`decide` 只做编排；**平台无关的**顺手沉到片段，脚本里只留本游戏的规则与编排，跨游戏差异用参数或分支隔离，不要把平台细节写死进公共函数。
6. **状态自持**：历史、重复、振荡一律用 `mem_*` 自己维护；框架不注入 `hist_*`，也不提供任何隐式规则集兜底。
7. **显式降级**：所有异常分支都要 `return` 明确的 `route`（`cerebellum` / `tactic` / `brain` / `wait`），不要指望框架拿别的策略接盘。

片段形态（注册名 `frame_lib`，脚本侧 `frame_lib::` 调用）：

```rhai
// 只放平台无关的纯函数：不碰具体玩法规则，不引用其他片段
fn parse_envelope(payload) {
    if "result" in payload { payload.result } else { payload }
}
fn seen_before(key) {              // 基于 mem_* 的帧去重；mem_* 按会话隔离
    let hit = mem_exists(key);
    mem_set(key, 1);
    hit
}
```

```rhai
// 游戏脚本里：先取信封，再做去重判断
let s = frame_lib::parse_envelope(input.signal.payload);
if frame_lib::seen_before("last_frame") {
    return #{ route: "wait", reason: "重复帧" };
}
```

> 规则集已完全移除：存量技能若还带 `reflex.ruleset` / `reflex.ruleset.json`，必须先把逻辑迁移进 `reflex.script.rhai` 并删除旧声明；新建技能只能写脚本。

### 3.4 `artifact.json`

```json
{
  "schema_version": 3,
  "game_id": "<game_id>",
  "game_name": "<游戏显示名>",
  "skills": ["<game_id>-reflex"],
  "poll": {
    "tool_name": "<取数工具全局名>",
    "args": { "<平台参数名>": "<平台定义的值>" },
    "interval_ms": 1000,
    "signal": { "source": "game", "kind": "state", "payload_pointer": "/body/state" },
    "enabled": true
  },
  "match": {
    "match_id": "<本局/本轮对局标识>",
    "token": "<对局校验 token>"
  }
}
```

- `skills` 是技能 **name** 列表；为空时回退用 `game_id` 当技能名。`game_id` 与 `skills` 至少一个非空。
- `poll.args` 是**直接传给外部取数工具的参数**，内容由平台决定；`poll.signal.payload_pointer` 用 JSON Pointer 从工具结果抠 `payload`（缺省取整个结果）。
- **poll 属于任务产物**：由专注模式绑定的 `reflex-artifact` 驱动会话节拍；完整控制流（写产物 → 绑定任务重新注册 → 热更新 / 暂停 / 恢复）见 §3.4.2。
- `match` 是**本轮对局变量**（扁平字符串 map）：开局 / 每轮由旁路大脑写入 `artifact.json` 并重新注册；不参与 `build` 计算（变更不会重置脚本 `mem_*` 记忆），脚本通过 `input.context["match"]` 自主判断是否切局清状态；工具侧通过 `header_injections` / `env_injections` 的 `{{match.<key>}}` 模板取值注入。含 token 等敏感值时不要写进 `manual.md` / 脚本日志。
- ⚠️ `payload_pointer` 只做**粗取数**：挑出状态根那一坨；字段级解析交给脚本。
- `reflection` / `manual_draft` 只供复盘参考，**不参与快判**。
- `build` 与三份正文是宿主内存字段，不写进 JSON。
- **不再需要 `poll_tune`**：拉取节奏由脚本 `poll_interval_ms` 直接控制会话内存节拍；`poll.interval_ms` 只是初始基线（不持久化脚本覆盖，见 §3.4.2）。
- `poll` 可选：低频场景（私信 / 游戏内消息）不填或 `enabled: false`，靠消息 / 外部信号驱动。

### 3.4.1 工具侧动态注入（对局变量 / 调用入参）

HTTP / Shell 自建工具在配置里声明动态注入（目标名 → 模板，同一工具级别生效）：

```json
// HTTP 工具：注入请求头（敏感头只能走这里或 credential_requirements）
"header_injections": {
  "X-Match-Token": "{{match.token}}",
  "Authorization": "Bearer {{match.token}}",
  "X-Call-Token": "{{args.token}}"
}

// Shell 工具：注入子进程环境变量
"env_injections": {
  "GAME_MATCH_TOKEN": "{{match.token}}",
  "GAME_MATCH_ID": "{{match.match_id}}",
  "CALL_TOKEN": "{{args.token}}"
}
```

- 模板支持两种命名空间（可混用、可带字面量 scheme / 前缀）：
  - `{{match.<key>}}`：运行时从对局变量 `artifact.match`（`RequestContext::match_vars`）取值，脚本动作与大脑调用都生效；
  - `{{args.<key>}}`：运行时从本次工具调用入参取值（仅标量），**大脑直接调用工具时**用它传动态值（如刚拿到的临时 token / 房间号），无需先写回 `artifact.match`。
- `headers` 静态模板已**不支持** `{{args.x}}` 占位符，`url` / `query` / `body` / `args_template` 仍用 `{{args.x}}`。
- HTTP `body` 模板里字符串值若**正好是单个 `{{args.<key>}}`**，会原样保留该参数的 JSON 类型（数字 / 布尔 / 对象 / 数组 / null）；混排文本（如 `"room-{{args.id}}"`）、`url`、`query`、Shell `args_template` 始终渲染为字符串。
- HTTP `header_injections`：同一工具的不同子命令不一定都需要完整的头集合，变量缺失 / 为空时**忽略该注入头**继续请求，让下游真实报错暴露出来（如 401 / 参数错误）；Shell `env_injections` 仍缺失即调用失败。若请求因缺少该头被下游拒绝，再检查 `artifact.json.match` 是否已写入该键或本次调用入参是否带该字段。
- 敏感目标名（authorization / cookie / token / secret / password）的值必须全部由 `{{match.*}}` / `{{args.*}}` 占位符组成，不得混入字面量密钥；长期密钥仍走 `credential_requirements`。

### 3.4.2 节拍器 poll：通过专注模式绑定的任务产物控制

专注模式（Reflex）进入时已经绑定一个任务（`project_id` + `task_id`），**本会话的产物作用域就是这个任务**；大脑提示词里的【当前任务上下文】给的就是这两个 id。poll 不是独立配置，它和脚本 / 手册 / `match` 一样，都是**任务产物 `reflex-artifact` 的一部分**。

#### 控制流（写产物 → 绑定任务重新注册 → 宿主刷新 → poll 生效）

1. `fs_write` 写 `reflex/artifact.json`（顶层 `game_id` / `skills` / `poll` / `match`）以及 `manual.md` / `game_manual.md` / `script.rhai`。工作区 `reflex/` 只是暂存，**不会自己驱动会话**。
2. 调 `register_artifact_from_path(source_path="work/reflex/artifact.json", name="reflex-artifact", project_id=<绑定任务 project_id>, task_id=<绑定任务 task_id>)`——两个 id 直接抄【当前任务上下文】，不要另查、换成别的项目/任务，也不要省略 `task_id`。
3. 框架把工作区正文 + 编译出的 `protocol.json` 发布为该任务下的任务产物（`reflex-manual` / `reflex-game-manual` / `reflex-script` / `reflex-protocol`，索引为 `reflex-artifact`），再从任务产物重载、编译脚本、刷新宿主的 `poll` 配置与策略就绪状态。
4. 会话 poll 循环只有在**策略脚本编译就绪且 `poll` 可执行**时才拉取：
   - `script.rhai` 非空且编译通过（`strategy_ready=true`）；新任务产物为空或脚本编译失败时 `strategy_ready=false`，poll 不启动——先修产物再重新注册。
   - `poll.enabled == true`、`poll.tool_name` 非空、`poll.interval_ms > 0`；有效间隔钳在 100~60000ms。
5. 之后**任何 poll 变化**（换 `tool_name`、改 `args`、改 `signal.source/kind/payload_pointer`、开关 `enabled`、基线 `interval_ms`、同批写 `match`）都走同一条路：改 `reflex/artifact.json` → 用同一绑定任务重新注册 `reflex-artifact`。发布成功**立即热更新**会话节拍（无需重启会话）；发布失败 / 脚本编译失败会保留上一版可用快照与旧节拍。
   - 暂停：`enabled: false` 或 `interval_ms: 0` 后重新注册；恢复：改回 `enabled: true` 且 `interval_ms > 0` 再重新注册。
   - 低频场景（私信 / 游戏内消息）不需要 poll：不写 `poll` 或 `enabled: false`，靠消息 / 外部信号驱动。
   - `poll.tool_name` 写工具**全局唯一 name**（不是运行时 id），工具须提前在常规模式建好、挂 `reflex` tag 并绑定给本 Agent；`poll.args` 原样传给该工具。
   - `poll.signal.source` / `kind` 是脚本侧事实键；`poll.signal.payload_pointer` 是 JSON Pointer（如 `/body/state`），从工具结果里抠出 `payload`，缺省取整个工具结果。工具失败 / pointer 未命中 → 本拍跳过、不产信号（不影响会话，外部信号仍可入队）。

#### 运行期脚本调速（不持久化）

- 脚本 `decide` 每拍可返回 `poll_interval_ms`（`0` = 暂停，下限 100ms）：它只**直接改当前会话内存里的节拍**，保留工具 / 入参 / 开关 / pointer 不变，**不回写 `artifact.json`、不持久化**，也不需要旧的 `poll_tune`。
- 阶段节奏（登录 → 匹配 → 加载 → 对局 → 结算）由脚本用 `mem_*` 记住阶段并返回不同 `poll_interval_ms`；需要把某个节奏作为长期基线 / 新会话初始值时，写进 `artifact.json.poll.interval_ms` 并重新注册（重新发布会用新基线覆盖会话内存节奏）。
- 退出 / 重进专注模式后，会话按**任务产物里的 `poll`** 重新初始化基线；`match` 也随同一次注册刷新，供脚本 `input.context["match"]` 与工具 `{{match.*}}` 注入使用。

#### 误用自检

- 只 `fs_write` 了 `artifact.json` 没重新注册 → 会话仍按旧任务产物跑，poll 不会变。
- 注册到了别的 project / task，或省略了 `task_id` → 产物事件找不到绑定任务，刷新不会命中所属会话。
- `script.rhai` 为空 / 编译失败 → 发布被拒或策略未就绪，poll 不会启动（先看返回原因与诊断矩阵）。
- 把 `poll_interval_ms` 当成持久化配置 → 重启 / 重新发布后回到 `artifact.json.poll.interval_ms`。

### 3.5 视觉输入

- payload 里可带画面：`data:image/...;base64,` 字符串、`{mime_type,data_base64}`、`image_url` 对象；`image` / `screenshot` / `frame` 等键下的裸 base64 也认。
- 单帧最多 4 张，白名单 png/jpeg/gif/webp，单图约 10MB；按内容去重。
- 脚本主路径不直接处理图片；脚本判断需要视觉时用 `route: "cerebellum"`，框架会把原图一并交给小脑。
- 决策模型要在 provider 配置里打开 `supports_vision`；否则框架剥掉图片、在文本里留占位说明。

## 4. 接入流程

1. **读介绍，用本体归类**：规则（`game_rule`）、可观测量（`game_state`）、目标（`game_goal`）、动作（`game_action_*`）。先查本体词表与知识图谱，别凭字面造 term_key。
2. **抽动作表**：把游戏操作映射到 `GameAction` IR；复杂操作（放炸弹 / 开门 / 对话）收敛到 `Interact`，方向走 `Move`。
3. **读外部协议，定取数方式**：先读游戏自带 skill / 官方文档，搞清它实际输出什么（裸 JSON / Shell 信封 / 别的格式）、哪些字段是策略重点；把重点字段与语义按需写进协议 `state`（`root_pointer` / `fields[].path`），脚本从 `context.protocol.state` 读声明、从 `input.signals[].payload` 取原始值。
4. **写协议 IDL**：为 6 个 action_key 写工具调用序列（`bindings`），并按需写 `batch`；`game_id` 用技能 name。
5. **写决策脚本**：先 `list_policy_fragments` 查共享库（帧解析 / 缓存去重 / 网格判定有没有现成的），命中的 `get_policy_fragment` 看签名直接 `ns::fn()` 用；然后在 `work/reflex/script.rhai` 写 `fn decide(input)`，先读 `manual.md` / `game_manual.md`，脚本里的动作只用协议 key。可复用的解析 / 判定抽成脚本内函数，跨游戏通用的提取成片段（§2），跨对局复用的按 §3.3 从技能 `reflex.script.rhai` 取用；所有分支都显式返回 `route`。
6. **建技能（三步）**：脚本是唯一决策入口；不能一步建完。可复制顺序：
   1. `create_skill(category=manual, name=<game_id>)`。
   2. `update_skill(category=reflex_manual)`（纯类目切换，允许暂不带脚本声明）。
   3. `update_skill_file_content("reflex.script.rhai", <源码>)` —— 框架编译后落脚本资产 `<game_id>.script`，并自动回写 `reflex.script` 声明；编译失败会拒绝落库。
   4. `update_skill_file_content("game.protocol.json", ...)`；最后 `install_skill_to_agent` 装给目标 Agent。
7. **写运行态产物**：`manual.md`、`game_manual.md`、`script.rhai`、`artifact.json` 写到 `work/reflex/`；`artifact.skills` 指向具体游戏技能 name；开局 / 每轮把对局标识、校验 token 等写进 `artifact.match`，并在工具配置里用 `header_injections` / `env_injections` 声明注入。脚本可直接从技能 `reflex.script.rhai` 复制一份改。
8. **注册发布**：`register_artifact_from_path(source_path="work/reflex/artifact.json", name="reflex-artifact", project_id=<绑定任务 project_id>, task_id=<绑定任务 task_id>)`（id 抄【当前任务上下文】）。这一步才会编译 `protocol.json`、发布其余任务产物、重载快照并**热更新会话 poll 配置**（见 §3.4.2）；脚本编译失败会拒绝替换并返回原因。
9. **验证闭环**：`protocol_actions` 非空 → poll 有信号 → 脚本 `route=act` 出动作 → 动作执行 → 状态变化；再看 trace 里的 route / reason / memory。需要换策略或改 poll（工具 / 间隔 / 参数 / 开关）就改对应文件后再注册到**同一绑定任务**。
10. **退出 Reflex / 用户要求总结时收口（三件事，一件不能少）**：
    1. **回写脚本**：把验证过的定稿脚本用 `update_skill_file_content("reflex.script.rhai", <源码>)` 写回技能长期源；调试期只改运行态、不写 DB。
    2. **更新游戏技能**：把这一局摸出来的打法写进技能 `skill.md`（战术理念），`manual.md` / `game_manual.md` 同步定稿；协议有变就重写 `game.protocol.json` 并重新注册发布。**别只回写脚本、让打法留在对话里。**
    3. **沉淀公共库**：把这次写出、**其他游戏也会用**的通用函数（帧解析、缓存/去重、网格/坐标、动作组拼装）用 `save_policy_fragment` 注册到策略中心，`description` 按 §2 写成注释式（用途 + 签名 + 关键词）；游戏专有的规则函数留在该游戏脚本里，不要污染共享库。旧脚本里的通用函数一并迁过去、改成 `ns::fn()`，避免两份实现漂移。

> ⚠️ **CLI 类工具调研期必守**：用 `shell_exec` 试探平台命令时，子进程 HOME 默认被改写到用户隔离目录；而把同一命令注册成标准 Shell 工具（`args_template`）后执行时**继承父进程 HOME、没有这层覆盖**。两边看到的配置文件、登录态、数据目录可能完全不同。**调研阶段就把 HOME 显式设为沙箱外原父进程真正的 HOME**，确认读到的是目标平台的真实数据；之后按调研结论直接创建工具即可，不要再在开发/运行期补 HOME。HTTP 工具走同一继承环境，没有这个偏差。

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
| 需要登录态 / session 凭据 | 调工具返回未登录 / 401 / session 失效 |
| 需要人工登录 / 验证码 / 桌面授权 | 只能用户操作 |

### 5.2 必须做的三件事

1. **立即停**：不继续写协议/产物，不用 `shell` / `browser` 绕过，不循环重试，不伪造 binding。
2. **一次性发清**：用 `send_message` 发给发起本次接入的人类用户；拿不到 user_id 就把同一段作为本轮最终答复。
3. **等确认再继续**：用户回复「已创建并绑定」后，下一轮先试调一次工具；成功再继续发布，失败把错误原文发回。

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
  <JSON>；状态字段怎么解析由决策脚本负责，本指南不假定输出结构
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

- 节拍器来源：专注会话绑定的任务产物 `reflex-artifact` 的 `poll` 段决定工具 / 入参 / 初始间隔 / 开关 / 信号形状；变更必须改 `artifact.json` 后重新注册到绑定任务，运行期脚本 `poll_interval_ms` 只改会话内存（完整控制流见 §3.4.2）。
- 每拍：积压的游戏帧整批进 `input.signals[]` → 脚本 `decide(input)` 调一次 → 动作列表。
- `route=act`：校验动作 binding 后按协议 `batch` 一次提交或逐条单发；脚本可同时返回 `poll_interval_ms` 调节奏。
- `route=cerebellum`：脚本问小脑一个问题（`ask` + `options` + 兜底 `actions`），答案回填
  `input.brain` 后**带同一批帧重跑** `decide`，由脚本自己消费结论；超时 / 不可用 / 同场景已问够 2 次，
  就直接执行兜底动作，**不升级大脑**。
- `route=tactic`：脚本问战术大脑（Agent 自己的大脑模型，同步单次零工具）本回合怎么走，
  `ask` + `options` + 兜底 `actions` 同小脑；答案回填 `input.brain` 后带同一批帧重跑 `decide`。
  失败强制退回小脑「必须选一个」，仍失败才走兜底动作，**不异步升级战略脑**；
  等待期无工具副作用。回合制解本回合用 `tactic`，解本回合别用 `brain`。
- `route=brain`：转大脑，`actions` 作为兜底动作在大脑思考期间照常下发。`flow` = 开局/匹配/结算等
  流程操作；`strategy` = 策略反复失效。`ask` 写具体问题与诉求（大脑据此改脚本）。
  去重键 = (产物 build, `scene` 或 `source:kind`, 上次真实动作)；同一版本同一情况只通知一次。
- 脚本抛错 / 输出非法：说明脚本本身有问题，**直接上报大脑**，并在 trace 记录错误与记忆快照。
- 关键值：小脑置信度 <0.6 标 `needs_reflection`；`timeout_ms` 只钳小脑（800~5000ms），大脑调用不设短超时；动作未绑定协议直接拒绝。
- 留痕：每轮 trace 记录 route / 动作 / 脚本 reason / 记忆快照；`needs_reflection` 标记的帧推 SSE。
- 大脑指导 / 复盘走同一 `GuidanceStream`；改脚本后**必须重新注册索引**才进入下一帧。

## 7. 诊断矩阵

| 现象 | 先查 | 常见原因 |
|---|---|---|
| 脚本不生效 / 仍是旧策略 | 是否重新注册索引；产物 `reflex-script` 是否更新 | 只 `fs_write` 未发布；脚本编译失败被拒绝替换（看日志） |
| 发布报脚本错误 | `script.rhai` 语法；是否有 `fn decide(input)` | Rhai 语法错误；函数名不是 `decide`；返回不是 map |
| 动作不执行 | trace 的 `route` / `actions`；`protocol_actions`；binding | 脚本返回了协议外 key / 元动作；binding 缺失；工具未挂 `reflex` |
| 脚本拿不到状态 | `input.signal.payload` 的形状；poll 是否在跑 | 取数 pointer 错；工具失败；脚本解析路径与真实输出不一致 |
| `protocol.json` bindings 空 | 技能 category / name / 可见性；artifact.game_id；快照 version | category 不是 `reflex_manual`；name≠game_id；技能未安装；**协议文件已改但快照仍 `version:0`——在有对局上下文处重写一次 `game.protocol.json` 补触发** |
| poll 无信号 | 是否已用绑定任务注册 `reflex-artifact` 且 `script.rhai` 编译通过（`strategy_ready`）；`poll.enabled` / interval / tool_name / payload_pointer | 新任务产物未发布或脚本编译失败；任务产物里 poll 不可执行（disabled / interval 0 / tool_name 空）；工具失败；pointer 未命中（跳过本拍） |
| 改了 poll 不生效 / 新任务 poll 不启动 | 是否改 `artifact.json.poll` 后重新注册到绑定任务的 `reflex-artifact`；任务产物 `reflex-artifact` 是否已更新 | 只 `fs_write` 没注册；`project_id`/`task_id` 不是【当前任务上下文】的绑定任务或漏了 `task_id`；发布失败保留旧快照；脚本为空未编译 |
| HTTP 头缺失导致下游 401 / 校验失败（或 Shell 报「缺少对局变量 match.xxx」/「缺少调用参数 args.xxx」） | `artifact.json.match` 是否含该键 / 本次调用入参是否带该字段；工具 `header_injections` / `env_injections` 键名 | 大脑还没写入 / 调用没传参 / 拼写不一致 / 改了工具配置未保存（HTTP 空头被自动忽略） |
| 脚本没感知到新对局 | `input.context["match"]` 的取值 | `artifact.json.match` 未更新或未重新注册索引 |
| 脚本记忆没保留 | 会话是否重建；`build` 是否变化 | 新会话 / 新 build 会清空记忆；要跨会话沉淀写回产物 / 技能 |
| 工具缺失 / 不可见 | 工具是否存在、绑定、`reflex` tag | **立即停并发引导消息**；不要重试或用 shell/browser 绕过 |
| 工具结果与在外层直接调用不一致 | 环境变量 / 工作目录 / HOME、凭据、实例或配置选择 | 本系统侧先确认工具是否在隔离 HOME 下执行；CLI 类还要区分调研期 `shell_exec` 与注册后标准 Shell 工具的 HOME 策略差异（§4） |
| `create_skill` 报缺 `reflex.script` / 脚本不存在 | imports 是否带脚本声明或脚本源；脚本资产是否已落库 | 只传了 `reflex.script.rhai` 却没让框架落库；声明的 id 不存在或 `kind != script`；未走第 4 节第 6 步的三步流程 |
| 写 `reflex.script.rhai` 被拒 | 脚本能否编译；是否 `fn decide(input)` | Rhai 语法错误；函数名不是 `decide`；内容为空 |
| 大脑没有介入 | trace 的 `route` / `brain_reason` / 去重键 | 脚本没返回 `route=brain`；同 build 同场景已反馈过；`scene` 写成了常量 |
| 发布没发生 | `artifact.json` 可读 / JSON 合法 / project+task | 索引缺失或非法；任务查询失败；只注册了正文 |
| 运行期报 `Module not found` / 片段调用失败 | 片段是否已停用；`ns::fn` 拼写；`get_policy_fragment(name)` 能否读到 | 片段被停用或改名；命名空间拼错（编译期不校验）；片段编译失败未装载（看启动 / 重载日志） |

## 8. 常见坑

- ❌ 只写运行态 `work/reflex/script.rhai`、不写回技能 `reflex.script.rhai` → 下一局无法复用，沉淀丢失。
- ❌ 只改技能 `reflex.script.rhai`、不同步运行态并重新注册索引 → 当前对局仍执行旧脚本。
- ❌ 把外部动作键写进 `Act` → 脚本 `actions` 才用协议 key。
- ❌ 把可复用判断写成规则树 → 规则集已移除，所有逻辑只能写进 `script.rhai`。
- ❌ 脚本里返回协议外动作 / 元动作 → 会被拒绝并降级；元动作交给 `route` 表达。
- ❌ 技能只挂 `game` tag、不设 `reflex_manual` → 协议与脚本都不生效。
- ❌ 技能 name 与 game_id 不一致 → 协议被静默跳过。
- ❌ 改完 `work/reflex/` 不重新注册索引 → 下一帧仍用旧产物；改 `artifact.json.poll` 后同样不会更新会话节拍。
- ❌ 注册 `reflex-artifact` 时换成别的 project / task 或省略 `task_id` → 产物事件命中不了专注绑定任务，poll 与快照都不刷新。
- ❌ 把脚本 `poll_interval_ms` 当持久化配置 → 它只改当前会话内存节拍；长期基线要写进 `artifact.json.poll.interval_ms` 再重新注册。
- ❌ 依赖 `hist_*` 写脚本 → 脚本主路径不再注入；用 `mem_*` 自己维护。
- ❌ 把帧解析 / 缓存去重 / 网格判定抄进每个游戏脚本 → 先查共享库，通用函数提取成片段，再 `ns::fn()` 引用。
- ❌ 片段 `description` 只写「工具函数」这类空话 → 它是唯一的检索面（`keyword` 只匹配 name / description），要写清用途、导出签名与中英文关键词。
- ❌ 在片段里引用另一个片段的命名空间 → 注册顺序变成隐式依赖；片段必须自包含。
- ❌ 直接改已有片段的函数签名 → rhai 编译期不查命名空间，改签名只有运行期才炸；换新 name 再迁调用方。
- ❌ 用 `raw.trim().len` / `map.len` / 把 `try/catch` 当表达式 → Rhai 里 `trim` 原地改、Map 无 `len`、catch 不透传，见 §3.2.1 的坑表。
- ❌ 重写 `builtin_*` 里已有的取值 / 文本 / 网格 / 缓存工具 → 先 `list_policy_fragments` 看基础库，重复实现只会多一份要同步维护的代码。
- ❌ 把大数组 / 全量日志塞进 `ask` → 小脑/大脑上下文会被撑爆；只给决策真正需要的字段。
- ❌ 工具缺失还继续写产物 / 用 `shell` 绕过 → 应立即停，按第 5 节一次性发清引导。
- ❌ 把某平台的命令 / 环境变量 / 目录写进本指南或跨游戏产物 → 平台细节只进该平台自己的操作手册。
- ❌ 在 HTTP `headers` 里写 `{{args.x}}` 或硬编码对局 token → `headers` 只收静态字面量；动态头用 `header_injections` + `{{match.<key>}}` / `{{args.<key>}}`（大脑直接调用传动态值用后者），长期密钥用 `credential_requirements`。
- ❌ 期望框架在换局时自动清脚本 `mem_*` → 不会清；脚本自己根据 `input.context["match"]` 的对局标识决定是否重置缓存。

## 9. 契约锚点（改代码时同步本指南）

- 技能常量与类别：`src/models/skill.rs`
- 反射技能声明 / 脚本前置校验：`src/service/domain/hr/skill.rs`
- 协议加载与 name 校验：`src/service/domain/runtime/reflex_brain.rs`
- 编译发布：`src/service/domain/runtime/reflex_publish.rs`
- 产物结构与字段：`src/models/reflex_artifact.rs`
- 决策脚本契约 / 沙箱 / 宿主函数：`src/pkg/reflex/script/`
- 可复用片段（工具 / DTO / 装载）：`src/handlers/system/policy/{save,list,get,disable}_policy_fragment*.rs` · `common/src/api/policy.rs` · `src/pkg/policy/script_registry.rs`
- 内置基础库（`builtin_*` 源码 / seed）：`src/pkg/policy/builtin_fragments.rs` · `src/service/dao/policy/seed.rs`
- 运行时决策 / 执行 / 降级：`src/service/domain/runtime/reflex_decision.rs`
- 旁路提示词（发布步骤）：`src/service/dal/agent/builder/default.rs`
