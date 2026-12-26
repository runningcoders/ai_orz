# A2A v1.0 协议现状（C-知识）

<cite>
**本文引用的文件**
- [A2A 协议 DTO](common/src/api/a2a.rs)
- [JSON-RPC 入口](src/handlers/a2a/jsonrpc.rs)
- [Agent Card 端点](src/handlers/a2a/agent_card.rs)
- [SendMessage 核心](src/handlers/a2a/send_task.rs)
- [GetTask 核心](src/handlers/a2a/get_task.rs)
- [实体映射](src/handlers/a2a/mapper.rs)
- [A2A Runtime DAO](src/service/dao/agent_runtime/a2a.rs)
- [回调处理](src/handlers/a2a/callback.rs)
- [轮询消费者](src/consumer/a2a_poll.rs)
- [路由注册](src/router.rs)
</cite>

> **本文是本模块现行协议的单一事实入口**。A-设计 3 篇均标 `已废弃`，B-落地方案 2 篇执行蓝图记录 v0.3.0 时期实现，C-知识其余长文含历史术语；冲突时以本文 + 上述源码为准。

## 1. 协议版本与规范源

- 现行实现：**A2A v1.0.1（协议版本 `1.0`）**，2026-05-28 发布；规范源 `https://github.com/a2aproject/A2A/blob/main/specification/a2a.proto`。
- 协议版本只用 `Major.Minor`（`1.0`），补丁版本不参与协商。请求头 `A2A-Version: 1.0`，缺省按 1.0 宽松兼容，显式声明非 1.0 返回 `VERSION_NOT_SUPPORTED (-32009)`。
- 配置：`common/src/config.rs::default_a2a_protocol_version()` = `"1.0"`，`default_a2a_card_path()` = `"/.well-known/agent-card.json"`。

## 2. v0.3.0 → v1.0.1 破坏性变更对照

| 维度 | v0.3.0（旧） | v1.0.1（现行） |
|---|---|---|
| JSON-RPC 方法 | `tasks/send`、`tasks/get`、`tasks/cancel`、`tasks/sendSubscribe` | `SendMessage`、`GetTask`、`CancelTask`、`SendStreamingMessage`、`GetExtendedAgentCard` |
| `SendMessage` result | 裸 `Task` | `A2aSendMessageResponse`：`{"task": {...}}` 或 `{"message": {...}}`；`GetTask` / `CancelTask` 仍直接返回 `Task` |
| Agent Card | `GET /.well-known/agent.json`，根级 `url` + `protocolVersion` | `GET /.well-known/agent-card.json`（保留旧别名），`supportedInterfaces[]` 每项带 `protocolBinding` / `protocolVersion`；`description` 必填 |
| 状态枚举 | `"working"` / `"completed"` / `"input-required"` | `TASK_STATE_WORKING` / `TASK_STATE_COMPLETED` / `TASK_STATE_INPUT_REQUIRED` 等 |
| 角色枚举 | `"user"` / `"agent"` | `ROLE_USER` / `ROLE_AGENT` |
| Part | `TextPart` / `FilePart` / `DataPart`，按 `kind` 判别 | 统一 `A2aPart`，按 `text\|raw\|url\|data` 成员存在性判别，无 `kind` |
| Task 结构 | `messages`、`sessionId` | `history`、`contextId`、`artifacts`；结果以 Artifact 交付 |
| 时间戳 | RFC3339 秒精度 | ISO 8601 UTC 毫秒精度 |
| 推送通知 | `notification_url` | `configuration.taskPushNotificationConfig.url`；载荷 `StreamResponse` |
| 错误码 | 仅 JSON-RPC 标准码 | 新增 A2A 专码 `-32001` ~ `-32009` |
| SSE 事件 | 完整 Task | 每行 `data:` 为完整 JSON-RPC 响应，`result` 为 `StreamResponse` |

### 错误码速查（`common/src/api/a2a.rs::error_codes`）

| 错误 | 码 | 错误 | 码 |
|---|---|---|---|
| `TASK_NOT_FOUND` | -32001 | `CONTENT_TYPE_NOT_SUPPORTED` | -32005 |
| `TASK_NOT_CANCELABLE` | -32002 | `INVALID_AGENT_RESPONSE` | -32006 |
| `PUSH_NOTIFICATION_NOT_SUPPORTED` | -32003 | `EXTENDED_AGENT_CARD_NOT_CONFIGURED` | -32007 |
| `UNSUPPORTED_OPERATION` | -32004 | `EXTENSION_SUPPORT_REQUIRED` / `VERSION_NOT_SUPPORTED` | -32008 / -32009 |

## 3. 本仓库实现锚点

| 链路 | 实现 | 说明 |
|---|---|---|
| Server 分发 | `src/handlers/a2a/jsonrpc.rs` | PascalCase 方法路由、`A2A-Version` 协商、`SendMessage` 包装为 `A2aSendMessageResponse` |
| Agent Card | `src/handlers/a2a/agent_card.rs`、`src/router.rs` | 规范路径 + `agent.json` 别名；`supportedInterfaces[]`；`capabilities.extendedAgentCard = true` |
| 任务创建 / 查询 | `src/handlers/a2a/send_task.rs`、`get_task.rs`、`mapper.rs` | 服务端分配 `contextId` 并持久化到 project tags `a2a_context_id:<id>`；`history` 含触发消息；`contextId` 写入每条服务端消息 |
| 流式 | `src/handlers/a2a/send_subscribe.rs` | SSE `data:` 为 JSON-RPC 响应 + `StreamResponse`，默认 `message` 事件 |
| Client 出站 | `src/service/dao/agent_runtime/a2a.rs` | 发 `A2A-Version: 1.0`；`parse_send_message_result` 解析 `A2aSendMessageResponse` 并兼容裸 Task/Message；结果优先取 `artifacts`，回退 `ROLE_AGENT` 历史 |
| 回调 / 轮询 | `src/handlers/a2a/callback.rs`、`src/service/dao/a2a_callback/http.rs`、`src/consumer/a2a_poll.rs` | 出站 `StreamResponse` 包装；入站兼容 `StreamResponse` 与裸 Task；按 `ROLE_AGENT` 与 `history` 同步消息 |
| 联邦委派 | `src/service/dal/organization/impl.rs`、`src/consumer/federation_inbound_task.rs` | WS 命令帧复用 `A2aSendMessageParams` |

### 命名冲突规避

`common/src/api/mod.rs` 同时导出 `a2a::*` 与 `neural_tools::*`，因此 A2A 的参数/响应类型带前缀：`A2aSendMessageParams`、`A2aSendMessageResponse`，避免与业务消息 DTO `SendMessageParams` / `SendMessageResponse` 歧义。

## 4. 已知边界与遗留风险

- **入站鉴权**：`/a2a` 仅支持本地 JWT 与联邦 Ed25519 签名（fail-closed），不接受企业网关 Bearer；`a2a_server.enabled` 默认 `false`。
- **联邦异步回调令牌**：`execute_federated_agent_call` 中 `TaskTokenClaims.task_id` 为空串，而 `verify_callback_task_token` 按回调路径的本地 `task_id` 严格比对。v1.0 下客户端不再生成 task id，令牌绑定需改为客户端生成的 `messageId`，属独立安全设计变更，尚未完成。
- **能力边界**：外部 Agent 仅收到 `FlatPromptBuilder` 合成的单轮文本 prompt，不代理内部 CoreTool（L1），`TokenUsage::default()`；未接 ACP 数据面与 HTTP+JSON / gRPC 绑定。
- **文档分层**：`A-设计/` 3 篇为 `已废弃` 快照，`B-落地方案/` 2 篇为 v0.3.0 执行蓝图（历史记录）；其余 C-知识长文已做方法名/端点术语同步，含 v0.3.0 版本对照语境。
