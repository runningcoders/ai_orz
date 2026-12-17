---
kind: 设计决策
module: 02-Agent运行时
name: reflex_four_tier_decision_design
title: Reflex 四档决策阶梯设计（策略 → 小脑 → 战术脑 → 战略脑）
status: 现行
scope:
- src/pkg/reflex/script/engine.rs
- src/pkg/reflex/script/mod.rs
- src/pkg/reflex/decision.rs
- src/service/domain/runtime/reflex_decision.rs
- src/models/brain.rs
- src/service/dal/brain.rs
related:
- 02-Agent运行时/A-设计/cerebellum_decision_strategy_design.md
- 02-Agent运行时/A-设计/runtime_design.md
- 02-Agent运行时/C-知识/小脑快判断（System One）.md
---

# Reflex 四档决策阶梯设计（策略 → 小脑 → 战术脑 → 战略脑）

> 🎯 **本文档定位**：设计意图权威。回答「回合制 / 帧制游戏共用一条决策链时，
> 同步战术决策与异步战略反思怎么分工、怎么保证等待期零副作用」。
> 现状以 `C-知识` 与代码为准；本文与代码冲突时以代码为准并回头修正本文。
> 状态：新增（2026-12-16），四档决策阶梯落地。

## 一、问题与边界

### 1.1 要解决的矛盾

同一套 Reflex 链路要同时服务两类游戏：

- **帧制 / 实时**：时间是稀缺资源，等模型思考时不能站着不动，照常下发兜底动作；
- **回合制**：等待本回合答案时游戏侧**不该收到任何多余操作**，但时间充裕，
  可以同步等一个几秒级的决策。

早期设想「按游戏类型写 if-else」被否决——差异应归一化到**一条链路**，
由脚本按场景声明去向，框架代码里不出现 `if 回合制`。

### 1.2 核心洞察

所谓「同步大脑 / 异步大脑」不是两套大脑，而是**同一个大脑模型的两种调用形态**，
区别在三点：

1. **框架等不等结果**：同步档在 tick 内 await，异步档 spawn 后台 worker；
2. **用哪套上下文**：战术档用「小脑同款 + 玩法手册 + 协议投影状态」，
   战略档用「记忆 + 技能 + 产物」；
3. **结果往哪送**：战术档回灌脚本 replay 出动作，战略档改产物。

由此得到四档阶梯，差异全在 `route`，框架不按游戏类型分叉。

## 二、四档决策阶梯

| 档 | `route` | 模型 | 调用形态 | 工具 / 产物 | 同步性 | 失败去向 |
|----|---------|------|----------|-------------|--------|----------|
| ① 策略 | `act` | 无 | 同步纯函数（rhai `decide`） | 无 | 同步 | 拿不准→② |
| ② 小脑 | `cerebellum` | `brain.cerebellum`（系统一模型） | `decide()` 单次 Pick | 无 | 同步 await | 判不了→脚本可升级③；超时/不可用→兜底动作 |
| ③ 战术脑 | `tactic` | `brain.model_provider`（Agent 自己的大脑） | `think` 单次、**零工具** | 无 | 同步 await | 失败→强制②（再退兜底动作） |
| ④ 战略脑 | `brain` | `brain.model_provider` | think loop 多轮 | 有（写四份产物） | 异步 spawn | 判重 / 指数退避 |

### 2.1 硬约束

- ⚠️ **③ 与 ④ 物理隔离**：③ 是 tick 内同步 `think(&[], ...)`，不进
  `GuidanceStream` 单飞队列、不占 worker、不写产物；④ 走 GuidanceStream
  单飞 + 每轮 drain 注入。二者互不阻塞——这是「大脑不能同时想两件事」的解法：
  不是分时复用同一个 worker，而是**同模型、不同调用形态**。
- ⚠️ **③ 失败必须落回真实动作**：战术脑调用失败 / 解析不出候选 → 强制小脑
  （`ask_cerebellum_forced`），后者绕过同场景问够次数上限、改用强制提示词、
  剔除 `brain_intervene` / `update_strategy` 两个升级选项，逼它选一个游戏动作。
  **不再异步升级战略脑**——战略脑只由 ④ 的显式信号触发。
- ⚠️ **脚本仍是唯一决策者**：③/② 的答案统一回灌成 `input.brain.pick`，由脚本
  在重放时消费；框架不替脚本决定走哪档、不解析 payload、不猜动作语义。
- ⚠️ **③ 只认候选内的 key**：`parse_tactic_pick` 只匹配 `options` / 协议动作全集，
  整段精确匹配优先，退而求其次要求回复里只出现唯一候选；编造 bindings 外的键
  或有歧义一律 `None` → 退回小脑，绝不静默执行模型发明的动作。

### 2.2 模型归属

`Brain` 已有两个模型槽（`src/models/brain.rs`）：`model_provider`（大脑）与
`cerebellum`（小脑）。未来给 Agent 配嘴 / 耳 / 眼等模型时沿用同一套「按能力填槽」，
本设计不引入新配置字段：

- ③ 直接用 `brain.model_provider` —— 战术脑就是「Agent 自己的大脑模型的同步用法」，
  不是新增一个模型；
- ② 用 `brain.cerebellum`（当前为默认小脑，未来可按 Agent 配）。

## 三、执行时序（以 `route=tactic` 为例）

```text
脚本 decide(input) → route=tactic, ask=..., options=[...], actions=[兜底]
  ↓ framework
ask_tactic_brain：
  唤醒 Agent 大脑 → think(messages, tools=[], ModelCallOptions::default())
  上下文 = 脚本 ask + game_id + signal + round + 倾向动作
           + 战术手册 + 玩法手册 + 协议投影状态 + 候选清单
  解析 Final content → 候选内的 action key
  ↓ Some(pick)
回滚 mem 快照 → build_input(brain={pick, confidence}) → program.run(同批帧)
  ↓ 脚本消费 input.brain → route=act
validate_script_actions → ReflexDecision::from_script → execute_action → trace
```

失败分支：`ask_tactic_brain` 返回 `None` → `ask_cerebellum_forced` → 仍 `None`
→ `fallback_route(actions)`（脚本兜底动作 / Wait）。全程零工具副作用、零异步升级。

## 四、与等待 / 超时的关系

- ⚠️ **大脑调用不设调用级短超时**（② 小脑除外）：③ 战术脑、④ 战略脑都走 Agent 的
  大脑模型，推理本就耗时几十秒（长上下文 / 工具循环）。`timeout_ms`（脚本声明，
  钳到 `[800ms, 5s]`）**只约束 ② 实时小脑**——用为小脑设计的 5 秒硬顶去砍大脑推理
  会腰斩回合制决策。大脑的等待上限交给**底层 LLM 超时兜底**
  （`LLM_STREAM_IDLE_TIMEOUT`=60s 空闲、`LLM_STREAM_TOTAL_TIMEOUT`=MAX_TIMEOUT 总时长，
  见 `pkg/http/presets.rs`），只在下游真挂死时中断。
- 「等到什么时候」由**回合窗口 / 会话节奏**决定，而非模型调用级：脚本的
  `poll_interval_ms`（0=暂停拉取）与上层回合时钟负责推进节奏；大脑只要在回合内返回
  即可。同步决策与会话节奏正交，禁止混成一件事。
- ⚠️ 不为战术脑引入「异步处理消息 + 分段轮询答案槽」：那会重新引入工具副作用
  不可回滚、等待期卡死等已被否决的复杂度。同步单次调用 + 强制兜底即闭合。

## 五、可观测与留痕

- 战术脑失败强制退小脑时写 `sys_warn!("reflex_tactic_brain_failed")`，便于定位
  「模型没产出动作」与「小脑兜底」两类事件。
- 每条决策帧的 `route` 仍写入 trace（`write_script_round`），③/④ 的区分按
  `tactic` / `brain` 落盘，复盘可判定本回合走了哪一档。
- 决策来源（`ReflexDecisionSource`）不新增变体：③ 的答案最终仍由脚本产出动作，
  source = `Script`，符合「脚本是唯一决策者」。

## 六、反模式

- ❌ 给战术脑挂工具 / 写产物 → 那会变成战略脑，且工具副作用不可回滚。
- ❌ 战术脑失败直接空帧 / 升级战略脑 → 回合制会卡住或等待期发出多余操作；
  必须强制退回小脑拿真实动作。
- ❌ 按 `game_id` / 游戏类型在框架里写 `if 回合制` → 差异归脚本 `route` 声明。
- ❌ ③ 复用 GuidanceStream / 单飞 worker → 与 ④ 争抢同一个大脑 worker，
  破坏「不占异步链路」的隔离保证。
- ❌ 让战术脑输出 bindings 外的动作 key → `parse_tactic_pick` 必须拦下。
