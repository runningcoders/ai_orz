# 外置 CLI 流式执行原语与事件模型

> 外置 CLI 的「边跑边收」能力：`pkg/process/stream.rs` 逐行流式执行原语（超时 / 取消
> 保留已产出输出 + 进程组整组终止）＋ `pkg/external_agent/events.rs` 统一事件模型
> （一期只覆盖 CodeBuddy 与 Trae 两家）。本期**不接 SSE**，只做原语与解析。

<cite>
**本文引用的文件**
- [流式执行原语](src/pkg/process/stream.rs)
- [流式原语单测](src/pkg/process/stream_tests.rs)
- [统一事件模型](src/pkg/external_agent/events.rs)
- [事件模型单测](src/pkg/external_agent/events_tests.rs)
- [CLI 派单封装](src/pkg/external_agent/cli.rs)
- [既有短命执行原语](src/pkg/process/exec.rs)
</cite>

## 一、为什么另起一套原语

`pkg/process/exec.rs` 是**短命调用**原语：`tokio::time::timeout(timeout, child.wait_with_output())`
—— `wait_with_output` 要把 stdout 读干到 EOF 才返回，超时那刻 future 连同输出缓冲一起被丢弃，
返回的 `ExecOutput` 是 `stdout: Vec::new(), stderr: Vec::new()`。流式在这套原语上无处落脚，
「超时保输出」也不能靠改错误类型修完。

所以 `stream.rs` 是**新增**的一层，`exec.rs` 与 `run_cli` 的「超时必终止」语义一行未改。

## 二、流式原语 `exec_streaming`

```rust
pub async fn exec_streaming<F>(
    options: &ExecOptions,
    cancel: Option<CancelSignal>,
    on_line: F,
) -> Result<StreamOutcome>
where F: FnMut(&StreamLine)
```

| 输出结构 | 字段 |
| --- | --- |
| `StreamLine` | `source: StreamSource`（Stdout / Stderr）+ `text: String`（去行尾 `\n`/`\r\n`） |
| `StreamOutcome` | `pid` / `success` / `exit_code` / `timed_out` / `cancelled` / `lines: Vec<StreamLine>` |

**契约**

- `on_line` 对每条非空行回调一次（stdout / stderr 合并按到达顺序）；同一批行也进
  `StreamOutcome::lines`（两者完全一致）。
- **超时**（`ExecOptions::effective_timeout()`）或 **取消**（`cancel_channel()` 发 `true`）：
  终止整个进程组 → 进 `DRAIN_GRACE`（1s）收尾把管道余量捞完 → 返回 `timed_out` / `cancelled`
  与**已收到的全部行**；这两种终止**不返回 `Err`**（语义由调用方决定）。
- 仅 spawn 失败返回 `Err`（分类同 `exec`：NotFound / Forbidden / Internal）。
- 空行不入结果；末尾无换行的残行照常交付；单行超过 `MAX_STREAM_LINE_BYTES`（4 MiB）强制切行
  防无换行巨量输出撑爆内存。

**并发模型**：stdout / stderr 各起一个读任务（`tokio::spawn`），经**有界** mpsc（容量 256）
汇总到主循环，主循环 `select!` 三路：`rx.recv()` / `child.wait()` / 超时 or 取消。
有界通道提供背压 —— 不丢行，也不会因没人读管道而双向阻塞（`exec` 的「并发读管道」保证在
这里以另一种形态继承）。

**进程组终止**：unix 下 spawn 时 `Command::process_group(0)`（子进程自成组，pgid == pid），
终止时 `libc::kill(-(pid as i32), SIGKILL)` —— 整组一起杀，子进程下的 shell 管道、后台
孙进程一并清掉（单杀父进程会留下孤儿，测试用「起一个 `sleep 30 &` 并断言孙进程 pid 消失」钉住）。
非 unix 退化为单 pid `terminate`。`kill_on_drop(true)` 兜底。

## 三、统一事件模型 `pkg/external_agent/events.rs`

`CliEventFamily` 本期只两个值：

| 家族 | 命令 | 输出形态 |
| --- | --- | --- |
| `CodeBuddy` | `codebuddy -p --output-format stream-json` | JSONL，Claude Code `stream-json` 同构 |
| `Trae` | `traecli exec --json` | JSONL（`thread.*` / `turn.*` / `item.*`） |

`CliEvent` 变体：`Lifecycle{phase: SessionInit|ThreadStarted|TurnStarted|TurnCompleted}`、
`Thinking{text}`、`Text{text}`、`ToolCall{id,name,input}`、`ToolResult{tool_use_id,content,is_error}`、
`FileChange{paths}`、`Usage{input_tokens,output_tokens,total_tokens}`、
`Final{text,is_error,session_id}`、`Failed{message}`、`Unknown{raw_type}`。

入口三个：

- `parse_event_line(family, line) -> Vec<CliEvent>`（空行返回空；非 JSON 行归 `Unknown{raw_type:"<invalid-json>"}`）
- `parse_event_stream(family, stdout) -> (Vec<CliEvent>, UnknownEventTally)`（未知计数 + 去重留样，样本封顶 8 条；有未知时打一条聚合 warn）
- `CliEventFamily::from_protocol(protocol) -> Option<CliEventFamily>`（只映射 `WorkBuddyCodeCli` → `CodeBuddy`、
  `TraeCli` → `Trae`，其余协议返回 `None` —— 一期只接两家）

**未知行不报错**：不认识的 `type` / content 块 / item 类型一律归 `CliEvent::Unknown` 并进
`UnknownEventTally{count, samples}`（「记指标」的载体），绝不中断整段解析；
`UnknownEventTally::warn_if_any` 在整段解析结束时聚合成**一条** warn 留痕（不逐行刷屏）。

**字段来源（拿不准的不猜）**

- **Trae**：取自本机安装的 `traex` 二进制内嵌的 serde schema 字样（已实测 `traecli exec --help`
  写明 `--json` = `Print events to stdout as JSONL`）：顶层 `type ∈ {thread.started, turn.started,
  turn.completed, turn.failed, item.started, item.updated, item.completed, error}`；
  item 侧 `type ∈ {agent_message, reasoning, command_execution, file_change, mcp_tool_call,
  web_search, todo_list, error}`；`turn.completed` 带 `last_agent_message` 与
  `usage{input_tokens, output_tokens, total_tokens}`；`command_execution` 带 `command` /
  `aggregated_output` / `exit_code`。
- **CodeBuddy**：2027-01-02 真机实测（codebuddy 2.193.0，`--output-format stream-json`），
  与 Claude Code `stream-json` **同构**。实测：`system` 有 **3 个 subtype**（`init` / `status` /
  `usage_update`，一次调用 4~5 条，只有 `init` 出 `Lifecycle{SessionInit}`，其余归已知跳过）／
  `assistant(message.content[])`（block 实测 `thinking` / `text` / `tool_use`）／
  `user(message.content[].tool_result)`（`content` 是块数组、`is_error` 挂在块上）／
  `result{is_error, result, session_id, usage}`。

**真机实测现状**：CodeBuddy 已实测整轮（2.193.0，`-p --output-format stream-json` 跑出 PONG）；
Trae 仅拿到真机**失败**样本（账号无 CLI 会员权益），成功整轮待权益恢复。**CodeBuddy 的
`--output-format json` 是另一条路**：pretty-printed 多行 JSON 数组（不是 JSONL，不走本事件解析，
由 `presets.rs::parse_structured_output` 处理）。

## 四、CLI 层薄封装 `run_cli_streaming`

`cli.rs::run_cli_streaming(agent_id, invocation, cancel, on_line) -> Result<StreamOutcome>`：
把 `CliInvocation` 翻成 `ExecOptions` 调 `exec_streaming`，并保证临时任务书
（`prompt_file`）无论成败都清理。事件解析留在调用方。**`run_cli` 原样保留、未被替换**。
