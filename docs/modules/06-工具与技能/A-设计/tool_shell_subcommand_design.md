---
kind: 设计决策
module: 06-工具与技能
name: tool_shell_subcommand_design
title: 工具壳与子命令设计（HTTP / MCP 一壳多 action）
status: 现行
scope:
- common/src/config.rs
- common/src/models/tool_shell.rs
- src/pkg/tool_registry/http.rs
- src/pkg/tool_registry/mcp.rs
- src/service/dal/mcp_tool.rs
- src/handlers/finance/tool/create_tool.rs
- src/handlers/finance/tool/update_tool.rs
- frontend/src/components/create_tool_http.rs
- frontend/src/components/mcp_tool_alias_modal.rs
related:
- 06-工具与技能/A-设计/tool_design.md
- 06-工具与技能/A-设计/mcp_tool_design.md
---
# 工具壳与子命令设计（HTTP / MCP 一壳多 action）

> 🎯 **定位**：① Design 决策快照——把「一个 URL 一个工具、一个 MCP remote tool 一个工具」收敛为「一个工具壳 + 壳内一组子命令」，壳内分派并校验参数，避免同类下游能力在 LLM tools 数组里膨胀成 N 个 function。
> 状态：落地中（2026-12-14 决策定稿，P1 = MCP 壳 + HTTP 壳并行落地）
> 触发场景：新增任何「一组同源接口」的工具形态时；改 `HttpToolConfig` / `McpToolConfig` / MCP 同步逻辑时；改工具装配与分派链路前必读。
>
> 关联文档：
> - [tool_design.md](./tool_design.md) — 工具系统总纲（本文只改「暴露形态」，不改 `CoreTool` 协议路由）
> - [mcp_tool_design.md](./mcp_tool_design.md) — MCP 工具绑定与同步（本文调整其「一 remote tool 一行」的落库粒度）

---

## 一、设计目标

### 1.1 现状问题

工具数量由**下游接口粒度**决定，而不是由**Agent 能力粒度**决定：

| 现象 | 证据 |
|------|------|
| awaken 场景「绑定即权限」全量注入，不在 Prompt 层裁剪 | `common/src/enums/thinking_scene.rs#L12-L22` |
| 数量已经顶到需要在装配层人工裁剪 | `src/service/domain/runtime/legacy_awaken/context.rs#L461-L465`（97 个描述符） |
| 一个 HTTP 工具 = 一个 `{method, url}` | `common/src/config.rs#L939-L975` |
| 一个 MCP 工具 = 一个 `{server_id, tool_name}`，id 为 `mcp.{server}.{tool}` | `src/service/dal/mcp_tool.rs#L323-L347` |

后果：下游给一份接口文档（10 个 endpoint）或接一个 MCP server（30 个 tool），Agent 侧就多 10 / 30 个 function descriptor；既吃 token，也拉低模型的选择准确率。而工具数量治理目前的杠杆只有「上游精细化 tag + 按角色绑定」，对**外部注入**（MCP server 决定自己吐多少 tool）完全无效——你没法把远端 40 个 tool 变成 3 个，只能整组绑或整组不绑。

### 1.2 关键决策表

| # | 问题 | 方案 | 原因 |
|---|------|------|------|
| 1 | 聚合单元是什么？ | **一个 `ToolPo` = 一个壳**，`config.actions[]` = 子命令集；不新增表、不新增列 | 绑定、授权、统计、trace、场景过滤全部沿用 tool 粒度，改动只落在 config 结构、写入校验、壳内分派三处 |
| 2 | 子命令参数怎么表达？ | `{action: enum[...], arguments: object}` + 每个 action 的参数摘要进壳 description | `llm_schema` 会把 `oneOf` / 可折叠 `anyOf` 压平，实测该形状 25 次调用 25 次把枚举值写成裸标识符（`common/src/llm_schema.rs#L1-L38`）；一个大 `oneOf` schema 必然踩中 |
| 3 | 派生 schema 存哪里？ | 写入口派生后落 `parameters_schema` 列 | 出站路径 `src/models/cortex_types.rs#L156-L177` 零改动；models 层无需解析协议 config |
| 4 | HTTP 旧单 endpoint 配置怎么办？ | 直接替换为 `actions[]`，不保留兼容空值 | 项目处于测试阶段，直接替换；旧配置在工具详情页重存即可 |
| 5 | MCP 存量工具行怎么办？ | 保留、不合并、从 Agent 解绑；新壳 id = `mcp.{server_id}` | 避免 id 迁移折算 `agent_tools` / policy / 统计；解绑即可让模型不再看见旧工具 |
| 6 | 凭据注入粒度？ | 本轮只支持工具维度（现状 Header/Query binding），action 维度仅预留 | 用户决策：先保持现状，action 级注入留扩展位 |
| 7 | 子命令级治理怎么做？ | `config.disabled_actions` 黑名单，默认全开 | 复用 browser / desktop 的 `disabled_commands` 范式（`src/pkg/tool_registry/browser.rs#L460-L470`），与「绑定即权限」口径一致 |
| 8 | 未知 action / 参数非法怎么返回？ | 结构化错误 + 当前有效 action 列表 | 自建 `--help` 等价物：CLI 靠自身报错纠错，壳必须自己提供这条自纠路径 |
| 9 | 壳的提示信息放哪里？ | 存 `config.hints`，出站时由 `ToolDescriptor` 追加到描述末尾 | 不写 `description` 列：MCP sync 每次重算描述，写进列里会被冲掉；读路径注入是唯一「用户提示不被同步覆盖」的落点 |
| 10 | 远端 action 消失怎么处理？ | 从 `actions[]` 移除并重建 schema/description，壳本身不置 `Stale` | `Stale` 语义收窄为「壳失效（server 不可达 / 无任何 action）」；单个子命令消失不应让整个工具下线 |

### 1.3 非目标

- 不改 `CoreTool` trait、`ToolRegistry::create_tool` 的协议路由（`src/pkg/tool_registry/mod.rs#L103-L126`）。
- 不改 Agent 绑定模型（仍是 `agent_tools` + `installed_tags`）。
- 不引入组行、不引入 `group_key` / `action` 顶层列、不做 id 迁移。
- 不做跨 server / 跨下游的「超级工具」；壳的边界 = 一个下游 = 一份接口来源。

---

## 二、架构与调用链

### 2.1 位置

壳只改变「LLM 看见什么」，不改变「执行谁」：

```text
LLM function_call(tool="mcp.<server>", args={action, arguments})
        │
        ▼
think_loop 按 wire name 反查 ToolPo（进出对称，to_wire_tool_name）
        │
        ▼
ToolRegistry::create_tool(po)  ← 协议路由不变
        ├── Http : HttpCoreTool   ── 取 action → 该 endpoint 配置 → 校验 arguments → execute_http_call
        └── Mcp  : McpCoreTool    ── 取 action(= remote tool_name) → 校验 arguments → tools/call
```

关键结论：**装配层与分派层都不需要「分组」概念**——一个壳就是一行，天然一个 descriptor。这也是本方案比「成员行 + group_key」便宜的原因。

### 2.2 数据结构契约

HTTP 壳：共享项留在壳层（安全边界不可被 action 覆盖），子命令各自持请求模板与参数 schema。

```rust
pub struct HttpToolConfig {
    pub actions: Vec<HttpAction>,
    pub hints: Option<String>,
    // 壳级共享且保持不变：allowed_domains / blocked_domains /
    // allow_local_network / timeout_ms / response_max_bytes /
    // allowed_status_codes / credential_requirements
}

pub struct HttpAction {
    pub action: String,
    pub description: String,
    pub method: String,
    pub url: String,
    pub headers: Option<serde_json::Value>,
    pub query: Option<serde_json::Value>,
    pub body: Option<serde_json::Value>,
    pub parameters_schema: Option<serde_json::Value>,
    pub response_json_pointer: Option<String>,
}
```

> 当前实现（单 endpoint 形态）：`common/src/config.rs#L939-L975`

MCP 壳：一个 server 一行，`actions` 是远端 `tools/list` 的快照，由 sync 独占写。

```rust
pub struct McpToolConfig {
    pub server_id: String,
    pub actions: Vec<McpAction>,
    pub aliases: BTreeMap<String, String>,     // 远端工具名 → 本地子命令名（冲突时由管理员在同步弹窗指定）
    pub hints: Option<String>,
}

pub struct McpAction {
    pub name: String,                          // = 本地子命令名（默认等于远端 tool_name，冲突时取别名）
    pub description: String,
    pub parameters_schema: serde_json::Value,
}
```

> 当前实现（单 tool 形态）：`common/src/config.rs#L1000-L1011`

### 2.3 派生 schema

壳的 `parameters_schema` 由 `actions` 派生，禁止手填：

```json
{
  "type": "object",
  "properties": {
    "action": { "type": "string", "enum": ["create_order", "cancel_order"] },
    "arguments": { "type": "object", "description": "按 action 对应参数，逐项见工具描述中的 action 说明" }
  },
  "required": ["action"]
}
```

壳的 `parameters_schema` 由 `actions` 派生，禁止手填。`action` 字段的 `description` 承载
逐子命令摘要（`- <name> — <说明>；参数：<name(type,必填)>...`），参数摘要由各 action 的
`parameters_schema` 自动生成，单条上限 200 字符，超出截断。

`hints` 不入 `description` 列，而是在出站装配时追加（`src/models/cortex_types.rs` 的
`compose_tool_description`）：DB 描述保持用户原文，MCP sync 重算描述也不会冲掉提示。

### 2.4 调用参数契约

| 约束 | 规则 |
|------|------|
| `action` | 必填；必须命中当前 `actions[]`；命中失败返回「有效 action 列表」 |
| `arguments` | 可选（无参 action 可省略）；存在时必须是 JSON object |
| 多余顶层键 | 除 `action` / `arguments` / 出站注入的 `internal_intent` 外出现其它键 → 直接报错「参数必须放在 arguments 内」，不做静默忽略 |
| 系统 `help` | `{action:"help"}` 返回子命令目录；`{action:"help", arguments:{action:"<名>"}}` 返回该子命令完整参数 schema；业务子命令不得命名为 help |

`help` 是协议填入的基础指令，不落库在 `actions[]` 里：壳在分派前拦截并本地渲染，因此不计入子命令数量、不触发业务审批、不需要凭据注入，也不依赖远端可达（MCP server 掉线时仍能查参数）。目录单次最多返回 50 条，超出提示按名称查询。它承担的是渐进式加载的「第二层」——摘要保证不问也能调对大多数调用，`help` 只兜复杂参数（嵌套对象、枚举约束）。

工具级 description 同样承担引导，拼装顺序为「DB 描述 → 壳使用引导 → 用户 hints」：壳使用引导给出一句「通过 action 选择子命令（共 N 个）；参数简单时直接传 action + arguments，参数不确定或字段有嵌套时先调用 help 查看完整参数」。逐子命令的一行摘要只出现在 `action` 参数的 description 里，工具级描述不再重复罗列，避免同一份摘要占两遍 token。单命令工具（Builtin / Shell）没有子命令集，不注入这段引导。
| 参数校验 | 按该 action 自己的 `parameters_schema` 校验 `arguments`，复用 `src/pkg/tool_registry/http.rs#L258-L296` 的 `validate_args_schema` |
| 模板渲染 | `{{args.x}}` 语义不变，指向 `arguments.x` |
| action 命名 | `^[a-zA-Z0-9_-]{1,64}$`，壳内唯一 |

### 2.5 命名冲突与别名（同步预校验）

远端 MCP server 自带一个 `help` 工具、或工具名不在 `^[a-zA-Z0-9_-]{1,64}$` 内时，壳无法直接
落库：`help` 是系统保留子命令（协议填入、本地渲染），非法名会让整份 config 校验失败。处理
方式不是静默跳过，而是**同步接口内先预校验 → 有冲突整批不写 → 带别名重放**：

| 阶段 | 行为 |
|------|------|
| 定名 | 本地名优先级：本次请求 `aliases`（远端名 → 本地名）> 存量 `config.aliases` > 远端原名 |
| 预校验 | 冲突三类：与 `help` 同名（大小写不敏感）、名称非法（字符集/长度/空）、壳内重名；每条带 `reason` 与 `suggested_alias`（`suggest_action_alias`：非法字符 → `_`、`help` → `help_tool`、纯符号 → `action`、超长截断 64） |
| 有冲突 | **整批不写库**，返回 `{synced: 0, conflicts[], aliases}`；壳保持上一次成功同步的快照（不落半份壳） |
| 重放 | 前端弹窗让管理员逐条确认/修改别名，带 `aliases` 重放同一接口；成功时 `actions[].name` 取别名，`config.aliases` 持久化映射 |
| 后续同步 | 不带 `aliases` 也从 `config.aliases` 继承，不再弹窗；别名子命令的 description 追加「（远端工具：<原名>）」留痕 |

`aliases` 与 `actions` 同属 sync 独占写，请求里的 `aliases` 只是本次覆盖；`config.aliases` 只保留
「本地名 ≠ 远端名」的条目。`actions[].name` 是唯一对 LLM 暴露的取值，远端原名只出现在
description 留痕里，因此不违反红线 5（不做双名别名）。

---

## 三、文件清单与分层职责

| 层 | 文件 | 改动 |
|----|------|------|
| common | `common/src/config.rs` | `HttpToolConfig` → `actions[]` + `hints` + 新增 `HttpAction`；`McpToolConfig` → `server_id` + `actions[]` + `hints` + 新增 `McpAction`；两者提供 `action_specs` / `derived_parameters_schema` |
| common | `common/src/models/tool_shell.rs`（新增） | `compose_shell_schema` / `parse_shell_args` / `validate_action_name(s)` / `action_digest` / `unknown_action_message` / `render_shell_help`（系统 help 的目录与参数详情渲染） |
| common | `common/src/models/mod.rs` | 挂载并导出 `tool_shell` |
| models | `src/models/tool.rs` | `ToolPo::apply_shell_derived_schema`：壳协议写入口派生 `parameters_schema` |
| models | `src/models/cortex_types.rs` | `compose_tool_description`：出站把 `config.hints` 追加到描述 |
| pkg | `src/pkg/tool_registry/http.rs` | 壳内分派（`{action, arguments}`）+ 逐子命令校验；`execute_http_call(config, action, args, ..)` |
| pkg | `src/pkg/tool_registry/mcp.rs` | 壳内分派：`action` 即远端 `tool_name`，`arguments` 直传 |
| dal | `src/service/dal/mcp_tool.rs` | `sync_from_server` 改为「每 server 一行壳」；壳 id `mcp.{server_id}`，只写壳这一行（旧单 tool 行不再由 sync 触碰）；子命令名冲突预校验（整批不写 + 冲突清单）与别名改写 |
| handler | `src/handlers/finance/tool/create_tool.rs` | 写库前派生 schema；工具描述补 HTTP 壳示例 |
| handler | `src/handlers/finance/tool/update_tool.rs` | config 变更后重算派生 schema |
| handler | `src/handlers/finance/mcp_tool/sync_mcp_tools.rs` | 同步语义文案改为「子命令」；透传 `aliases` 并原样返回冲突清单 |
| frontend | `frontend/src/components/create_tool_http.rs` | 子命令列表编辑器（增删 / 排序 / 复制 / 逐 action 参数 Schema）+ 壳级共享项分区 + 派生 schema 只读预览；HTTP 的 schema 由 actions 派生 |
| frontend | `frontend/src/components/create_tool.rs` | HTTP 协议隐藏手填 schema 输入，改为派生说明 |
| frontend | `frontend/src/pages/finance/tool_detail.rs` | 无需改字段：复用同一子表单，保存只回传 config（schema 由后端派生） |
| frontend | `frontend/src/components/mcp_tool_alias_modal.rs`（新增） | 同步命名冲突弹窗：逐条展示远端名 + 原因 + 预填建议别名，确认后回传映射供重放同步（列表页 / 详情页共用） |

### 3.1 存量 MCP 记录（壳上线前）

壳上线前的 `mcp.{server}.{tool}` 行**不由同步流程处理**：sync 只写 `mcp.{server_id}` 壳，
既不删旧行、也不改旧行状态（不做「自动置 `Stale`」的过渡兜底，避免长期留一段只为历史数据
服务的代码）。治理靠一次手工操作：

1. 从 `agent_tools` 解绑存量 MCP 工具行，然后删除（或禁用）这些旧行；
2. 每个 MCP server 触发一次 sync，生成 `mcp.{server_id}` 壳行后再按需绑定。

新壳上线后 MCP 工具只能由 sync 产生（`create_tool` 不接受 MCP 协议），因此「同 server 多行
Enabled 的 MCP 工具」这个中间态只可能来自旧数据，迁移完成后不会再出现。

---

## 四、边界与行为红线

| # | 红线 | 理由 |
|---|------|------|
| 1 | 壳的 `parameters_schema` 是派生字段：任何 config 写入必须同步重算，禁止手工填写 | 否则 enum 与 `actions[]` 漂移，模型会按不存在的 action 调用 |
| 2 | 不得把子命令参数展开成 `oneOf` / 可折叠 `anyOf` 的大 schema | `llm_schema` 会压平该形状，实测导致模型输出非法 arguments |
| 3 | 工具级 SSRF 配置（`allowed_domains` / `blocked_domains` / `allow_local_network`）不可被 action 覆盖 | 安全边界不能由下游接口配置绕过 |
| 4 | 未知 action / `arguments` 非法必须返回结构化错误（含有效 action 列表），不得 500、不得静默放行 | 壳没有 CLI 的 `--help` 兜底，自纠路径必须由壳自己提供 |
| 5 | action 改名即视为新子命令，不保留旧名别名 | 别名会让模型在两个名字间二次猜测，抵消合并收益 |
| 6 | 壳内 action 数变化必须重建 schema 与 description；action 全部消失时壳置 `Stale`（管理员显式 `Disabled` 的壳保持 `Disabled`，不被远端空窗期改写） | 单个 action 消失只影响该子命令，不应让整个工具下线；`Disabled` 归管理员，不能被自动恢复覆盖 |
| 7 | MCP 壳的 `actions` 归 sync 独占写，`hints` / 超时 / 凭据声明归用户，sync 永不覆写 | 与 builtin「键在即权威、sync 恒不覆盖 config」约定同源 |
| 8 | 存量 MCP 工具行在解绑期间不得与新壳同时绑定到同一 Agent（手工解绑 + 删除旧行；同步不再自动兜底） | 避免同一能力出现两个入口，审批与统计双重计数 |
| 9 | MCP 壳的写入侧（管理接口创建）必须拒绝空 `actions`；读取侧的宽松只为存量行可解析 | 否则会产出「启用但零子命令」的壳，绑定后调用必失败 |
| 11 | 业务子命令不得占用 `help`（大小写不敏感）；`help` 必须本地渲染，不依赖远端、不注入凭据 | 保留名冲突会让 help 失效或顶掉真实能力；help 若依赖远端，MCP 掉线时就失去自纠路径 |
| 12 | 远端工具名冲突必须「预校验 → 整批不写 → 带别名重放」，不得静默跳过 | 静默跳过是无声故障：模型只会说「没有这个能力」，管理员无从得知远端其实提供过它 |

---

## 五、扩展路径

1. **action 级凭据注入**：`CredentialBinding` 增加 action 作用域，壳内按 action 选择注入点；工具级声明保持默认，未标注 action 的声明对所有子命令生效。
2. **OpenAPI 导入**：`spec → actions[]`，工具壳成为导入产物；此时 `HttpAction` 的 `method/url/parameters_schema` 可全部由 spec 生成，壳 description 由 operation 摘要拼装。
3. **CLI 壳统一**：`lark_cli` 现在是自由文本 `command`（`src/pkg/tool_registry/lark_cli.rs#L100-L114`）。可后续把已知子命令收敛为 `action` enum 并保留 free-form 兜底，使 CLI 与 HTTP/MCP 共用同一套壳契约。
4. **action 级观测下钻**：模型传入的 `args.action` 已随调用参数落 trace，统计与审批按「壳 id + action」聚合即可，无需新增字段。
5. **不建议的方向**：跨 server 组合成「超级工具」。壳的边界必须是「一个下游 / 一份接口来源」，否则 description 会变成全域目录，模型选择成本从「选工具」变成「读长文」。
