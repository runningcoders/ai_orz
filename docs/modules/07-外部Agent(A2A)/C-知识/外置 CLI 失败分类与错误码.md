# 外置 CLI 失败分类与错误码

> 外置 CLI 派单失败时「有信息、有分类」：调用方按 `ErrorCode` 判别类别，
> 不必解析 `msg` 文本；`msg` 与 `ErrorField` 只负责把线索带出来。

<cite>
**本文引用的文件**
- [失败分类与构造](src/pkg/external_agent/failure.rs)
- [CLI 执行原语（超时/非零退出）](src/pkg/external_agent/cli.rs)
- [输出解析（is_error/无输出）](src/pkg/external_agent/presets.rs)
- [错误码表](common/src/error/code.rs)
- [失败分类单测](src/pkg/external_agent/failure_tests.rs)
</cite>

## 一、分类载体：ErrorCode，不是文本

失败分类的唯一载体是 `common::error::ErrorCode` 的 `external_cli_*` 族
（`common/src/error/code.rs`，`type: Third`、`http: 502`）：

| 分类 | ErrorCode | 错误码字符串 | 产出条件 |
| --- | --- | --- | --- |
| 超时 | `ExternalCliTimeout` | `external_cli_timeout` | `ExecOutput.timed_out`（进程被终止） |
| 鉴权或限额 | `ExternalCliAuthOrQuota` | `external_cli_auth_or_quota` | 非零退出 / 结构化自报失败，且诊断文本命中鉴权或限额信号 |
| 无输出 | `ExternalCliNoOutput` | `external_cli_no_output` | CLI 正常退出但没有任何可交付文本 |
| 非零退出 | `ExternalCliNonZeroExit` | `external_cli_non_zero_exit` | 非零退出码且未命中更具体分类 |
| 结构化自报失败 | `ExternalCliReportedError` | `external_cli_reported_error` | 结构化输出顶层 `is_error: true` 且未命中更具体分类 |

为什么 HTTP 状态是 502 而不是 401：外置 CLI 的鉴权失败是**下游第三方**的
鉴权失败，若用 401 会被前端当成「本平台会话失效」而触发登出。

为什么不在 `code.rs` 写 `message:`：`user_message()` 有定义就覆盖 `msg`，
而这里要求失败可见——回退到 `msg` 才能把 `exit_code` / `stderr` 摘要带给用户。

## 二、`is_error: true` 不再当成功交付

Claude Code 的 `--output-format json` 在失败时退出码仍可能是 0，返回：

```json
{"type":"result","is_error":true,"result":"Invalid API key · Please run /login"}
```

`presets.rs::parse_structured_output` 先判顶层 `is_error`：

- 单对象与 JSONL 事件流两种形态都判；
- 出现 `is_error: true` 就按失败返回（`reported_error`），无论同一份输出里
  有没有可用文本——**错误文本不会被当成交付结果回给调用方**；
- 只认**顶层** `is_error`：`stream-json` 里 `message.content[].is_error`
  是工具执行失败（正常对话的一部分），不误判为 CLI 自身失败。

## 三、非零退出带 exit_code 与 stderr 摘要

`cli.rs::run_cli` 非零退出走 `failure::non_zero_exit_error`，字段（`ErrorField`）：

| 字段 | 含义 |
| --- | --- |
| `exit_code` | 退出码（被信号杀死时为 JSON null） |
| `stderr_snippet` | stderr 摘要（≤500 字符，超长截断加 `…`） |
| `stdout_snippet` | stdout 摘要（同上限） |
| `category` | 分类码字符串（与 `ErrorCode.code_str()` 同值） |

其它分类的字段：超时 `agent_id` / `timeout_secs`；结构化自报失败
`error_snippet` / `category`；无输出 `detail`（哪一环没拿到文本）。

## 四、鉴权或限额是「二次细分」

`failure::is_auth_or_quota_signal` 用关键词（`invalid api key` / `unauthorized` /
`please log in` / `rate limit` / `quota` / `usage limit` / `too many requests` /
`http 429` / `hit your limit` / `quota exceeded` / 额度不足 等）把**已经是失败**的调用归到更具体的码上：

- 它**不承担成败判定**（成败由退出码与 `is_error` 决定），
  嗅探失灵时最坏退化成「非零退出」或「结构化自报失败」，不会把失败误判成成功；
- 细分后 `exit_code` / `stderr_snippet` 仍保留（「有信息」不因细分而丢）。

## 五、非目标

- 不改 `pkg/process/exec.rs`：超时分支与「超时保已产出输出」归流式原语那一单；
  `ExecOutput` 超时返回的 stdout/stderr 仍为空。
- 不解析 JSONL 流式事件为统一事件模型（属流式原语单）。
- 不做重试决策：本层只给分类，是否重试由调用方按 `ErrorCode` 决定。
