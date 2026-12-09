---
kind: 落地方案
module: 02-Agent运行时
name: Reflex 测试游戏包设计：CLI 网格游戏经 MCP 端到端验证
title: Reflex 测试游戏包设计：CLI 网格游戏经 MCP 端到端验证
status: 进行中
scope: []
related: []
---

# Reflex 测试游戏包设计：CLI 网格游戏经 MCP 端到端验证

> 状态：设计稿；游戏本体已落地为独立包
> 实现落位：`/Users/aman/Technology/rust/game-console/`（**统一 Rust CLI**：`agent` 子命令给 Agent 结构化 JSON，`console`/`sessions`/`watch` 给人侧交互与旁观；DuckDB 管身份/索引，状态落盘 JSON）。协议与接入步骤见该包 `README.md`，内建指南可用 `op='skills get core'` 从工具读取。旧 Python 包已归档到 `cli-games/_legacy/`，不再运行。本文保留端到端验证设计；MCP stdio 作为未来可选包装，当前接入推荐直接用主程序原生 Shell 工具。
> 目标：补上项目一直缺失的 **Reflex 端到端真实对局测试** —— 从「进入 Reflex → 旁路大脑编译产物 → 刺激进 `script.rhai` 快判 → 小脑决策 → 工具执行 → SSE / trace 落盘」整条链路真跑一次。
> 背景：当前只有单元 / 护栏测试（reflex 141 测等），没有一份可加载的 Reflex 技能实体，也没跑过完整链路。

## 一、技术选型与调研结论

### 1.1 工具接入：MCP stdio 为主，CLI / HTTP 为备选

项目里 `ToolProtocol` 四种形态都可用（`common/src/enums/tool.rs`）：

| 协议 | 落地能力 | 适用场景 | 本测试是否采用 |
|---|---|---|---|
| **Mcp** | `McpTransport::Stdio`（command + args，不走 shell 拼接）与 `StreamableHttp`（url）均实现（`src/pkg/tool_registry/mcp.rs`）；有 `/mcp-servers/{id}/tools/sync` 自动发现工具并 upsert 为本地 Tool 记录；调用走 `ToolDal::get_by_name`，与 Reflex 的 `call_tool_by_name` 天然对齐 | 游戏提供 MCP（本地 stdio 或远程 HTTP） | **采用 stdio** |
| **Shell** | `ShellToolConfig { program, args_template, working_dir, timeout_ms }`，`{{args.x}}` 占位符逐项传参、不经 `sh -c`（`common/src/config.rs`） | 游戏只有 CLI 命令 | 备选 |
| **Http** | `HttpToolConfig` + 凭据编排 | 游戏提供远程 HTTP 服务 | 备选 |
| Builtin | 代码内实现 | 平台内置 | 不用 |

**结论**：本地测试游戏用 **MCP stdio** 最贴合——游戏进程本身作为 MCP server，工具由 `sync` 自动发现，无需手写工具注册。未来接真实游戏时：有 MCP 走 MCP，无 MCP 走 HTTP，只有 CLI 走 Shell，链路一致，Reflex 侧零改动。

### 1.2 游戏库：Python + FastMCP（官方 `mcp` 库）

调研候选：

| 候选 | 说明 | 取舍 |
|---|---|---|
| **FastMCP（`mcp.server.fastmcp.FastMCP`）** | 官方 Python SDK 自带，装饰器 `@mcp.tool()` 定义工具，`mcp.run(transport="stdio")` 一行启动 | **采用**：代码量最小、与项目 MCP stdio transport 直接对接 |
| gym-mcp（第三方） | 现成 tic-tac-toe，十余个工具 | 不用：依赖多、状态管理与我们的 poll 模型不匹配，仅作参考 |
| 纯 CLI 脚本 + Shell 协议 | 无 MCP 依赖 | 备选：若 FastMCP 环境不可用时退路 |

**极简网格游戏**（用户选定）：`8×8` 网格，玩家从起点走到目标，障碍固定。
- 工具：`grid_start`、`grid_get_state`、`grid_move`（方向 + 步数）
- 状态 JSON：`{"grid":[[...]],"player":{"x":..,"y":..},"goal":{"x":..,"y":..},"status":"playing|won|lost","step":N}`
- 规则简单、产物好写、便于断言小脑是否走对方向。

## 二、游戏包目录结构（新建，测试专用）

```
tests/reflex_games/grid/
├── server.py               # FastMCP server，stdio，三个工具
├── pyproject.toml          # 依赖：mcp>=1.0
├── README.md               # 启动方式、工具清单、状态形状
└─ mcp_server_config.json   # 可直接贴进「创建 MCP server」的配置样例
```

`mcp_server_config.json` 样例（对应 `McpServerPo`：transport=Stdio，command+args）：

```json
{
  "name": "reflex-grid-test",
  "transport": "stdio",
  "config": {
    "command": "python3",
    "args": ["<abs>/tests/reflex_games/grid/server.py"]
  },
  "tool_tags": ["game"]
}
```

`server.py` 轮廓（约 60 行）：

```python
from mcp.server.fastmcp import FastMCP
mcp = FastMCP("reflex-grid-test")

@mcp.tool()
def grid_start() -> str: ...        # 重置到初始局面，返回状态

@mcp.tool()
def grid_get_state() -> str: ...    # 返回当前状态 JSON

@mcp.tool()
def grid_move(direction: str, steps: int = 1) -> str: ...

if __name__ == "__main__":
    mcp.run(transport="stdio")
```

> ⚠️ 这三个工具是**平台侧工具**（游戏输入），与 Reflex 内置工具（`enter_reflex` / `fs_*`）不同层；游戏包只负责「感知 + 执行」，不碰 Reflex 语义。

## 三、接入步骤（可手动执行，也可脚本化）

1. **注册 MCP server**：管理面 `POST /mcp-servers`，transport=Stdio，command=`python3`，args=上表路径。
2. **同步工具**：`POST /mcp-servers/{id}/tools/sync` → 自动发现 `grid_start` / `grid_get_state` / `grid_move`，落为本地 Tool 记录。
3. **打 tag**：给这三个工具挂 `game` tag（工具面授权 = `neural ∪ (tool.tags ∩ installed_tags)`）。
4. **装包**：给测试 Agent 的 `installed_tags` 加 `game`（用管理面 install_tool_pack，或测试 seed 里临时加）。
5. **装 Reflex 技能**：导入 `reflex_manual` 类别技能，含 `skill.md` / `game.protocol.json` / `game_manual.md` / `reflex.script.rhai`。
6. **进入 Reflex**：`enter_reflex` → 旁路大脑写产物（手工铺一份做骨架测试，或让大脑真编译）。
7. **触发**：发一条指导消息（如「玩网格游戏，走到目标」）；宿主按 `artifact.json` 的 poll 配置定时调 `grid_get_state` 产 `SensorSignal`，进 `script.rhai` 快判 → 小脑裁决 → `call_tool_by_name("grid_move")` 执行。
8. **观测**：SSE 帧（sample / change / decision）+ `ThinkTrace` JSONL + reflex 命中统计；检查小脑是否朝目标移动、poll 间隔是否被调参、胜负时是否触发 `brain_intervene`。

## 四、Reflex 技能文件（核心三件）

### 4.1 `game.protocol.json`（IDL，`GameProtocol` 形态）

```json
{
  "game_id": "grid",
  "version": 1,
  "bindings": {
    "game_action_move.up":    [{"target": "tool:grid_move", "args": {"direction": "up", "steps": 1}}],
    "game_action_move.down":  [{"target": "tool:grid_move", "args": {"direction": "down", "steps": 1}}],
    "game_action_move.left":  [{"target": "tool:grid_move", "args": {"direction": "left", "steps": 1}}],
    "game_action_move.right": [{"target": "tool:grid_move", "args": {"direction": "right", "steps": 1}}],
    "game_action_wait":       []
  }
}
```

`tool:` 前缀由 `GameInput::tool()` / `tool_name()` 解析，执行器按全局唯一 name 取工具（`src/pkg/adapter/game.rs`）。`game_action_wait` 有意空序列，与未声明动作可区分。

### 4.2 `reflex.script.rhai`（动态决策脚本，唯一决策入口）

产物内联 `script.rhai`，契约是 `fn decide(input)`：脚本自己解析游戏输出、返回结构化决策（如 `#{ route: "act", actions: [...] }`）。简单可验证的写法：看 `signal.kind=state`，按 `distance_to_goal` 方向选 move；脚本只产出 `game_action_*` 语义键，不碰工具。

⚠️ 旧规则树 JSON / 规则集信封 / `Check` 分支 / `hist_*` 守护事实**已完全移除、不再兼容**：产物缺 `script.rhai` 会被拦截并要求重新发布。

### 4.3 `artifact.json` 的 poll 配置（读状态心跳）

```json
{
  "schema_version": 3,
  "game_id": "grid",
  "game_name": "网格寻路",
  "skills": ["grid-reflex"],
  "poll": {
    "tool_name": "grid_get_state",
    "args": {},
    "interval_ms": 1000,
    "signal": {"source": "game", "kind": "state", "payload_pointer": null},
    "enabled": true
  }
}
```

## 五、验证清单（测试通过判据）

| # | 断言 | 观测点 |
|---|---|---|
| 1 | MCP sync 发现 3 个工具，且 `call_tool_by_name("grid_get_state")` 返回状态 JSON | 工具调用日志 |
| 2 | poll 按 1s 间隔产出 `SensorSignal{source=game, kind=state}` | trace 的 `kind` / SSE |
| 3 | 决策脚本命中协议键，`grid_move` 真实被调用，玩家位置朝目标变化 | 状态 JSON + SSE decision 帧 |
| 4 | 状态突变（如胜负）触发 change 帧，不触发多余 poll 调参 | SSE change/decision 计数 |
| 5 | 胜负结算时小脑选 `brain_intervene`，宿主入队大脑指导、不下发游戏动作 | `needs_brain` 标记 + 事件 payload |
| 6 | 脚本用 `needs_reflection` 标的关键帧与脚本自写的 `ask` 出现在小脑/大脑上下文；框架不再自动拼历史帧 | trace 区块 / 提示词快照 |

## 六、边界与待办

- `needs_reflection` / `brain_intervene` 触发的大脑指导是异步思考，不是毫秒级响应；对开局 / 结算这类低频操作合适。
- poll 调用上下文无 `user_id`；若游戏工具需要用户级凭据，需在 `ReflexPollHook` 注入身份（本次测试游戏无凭据，不阻塞）。
- 游戏包放 `tests/reflex_games/grid/`，不进 seed；仅作测试资产，避免污染生产数据。
- 骨架测试可先手工铺产物；要验证「大脑真能编译产物」需跑第二阶段（真模型）。

## 七、实施顺序（拍板后）

1. 写 `tests/reflex_games/grid/`（server.py + 配置 + README）
2. 装 `mcp` Python 包，本地 `python3 server.py` 手动验证三个工具
3. 注册 MCP server + sync 工具 + 打 game tag + 测试 Agent 装包
4. 导入 Reflex 技能（协议 + 决策脚本 + 游戏说明书）
5. 进入 Reflex + 手工铺 artifact.json
6. 发指导消息触发，按验证清单逐条核对
7. 骨架通过后，第二阶段接真大模型验证编译 / 决策质量
