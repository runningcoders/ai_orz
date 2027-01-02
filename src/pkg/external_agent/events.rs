//! 外置 CLI 流式输出的事件模型：统一事件 + 各家族 JSON/JSONL 解析（本期不接 SSE）
//!
//! # 支持范围（AMan 2027-01-02 拍板：一期只接两家）
//!
//! | 家族 | 命令行 | 输出形态 |
//! |---|---|---|
//! | [`CliEventFamily::CodeBuddy`] | `codebuddy -p --output-format stream-json` | JSONL，Claude Code `stream-json` 同构 |
//! | [`CliEventFamily::Trae`] | `traecli exec --json` | JSONL，`thread.*` / `turn.*` / `item.*` 事件 |
//!
//! # 字段来源（拿不准的不猜）
//!
//! - **Trae**：取自本机安装的 `traex` 二进制里的 serde schema 字样（已实测 `--json`
//!   为 JSONL）：顶层 `type ∈ {thread.started, turn.started, turn.completed,
//!   turn.failed, item.started, item.updated, item.completed}`；`item` 侧
//!   `type ∈ {agent_message, reasoning, command_execution, file_change,
//!   mcp_tool_call, web_search, todo_list, error, model_reroute}`（末项来自
//!   2027-01-02 真机样本，Auto 模型被平台改道时出现）；`turn.completed` 带
//!   `last_agent_message` 与 `usage{input_tokens, output_tokens, total_tokens}`；
//!   `command_execution` 带 `command` / `aggregated_output` / `exit_code`。
//!   2027-01-02 已拿到真机**失败**样本（`traecli exec --json`，账号无 CLI 会员权益，
//!   退出码 1，含 `thread.started / turn.started / item.completed(model_reroute) /
//!   error / turn.failed`）；**成功整轮的真机实测仍未做**（撞会员权益墙）。
//! - **CodeBuddy**：2027-01-02 真机实测（codebuddy 2.193.0，`--output-format stream-json`）
//!   与 Claude Code `stream-json` 同构，实测事件形状：`system`（**3 个 subtype**：
//!   `init` / `status` / `usage_update`，一次调用 4~5 条）/ `assistant(message.content[])`
//!   （实测 block：`thinking` / `text` / `tool_use`）/ `user(message.content[].tool_result)`
//!   （`content` 是**块数组**、`is_error` 挂在块上）/ `result{is_error, result, session_id,
//!   usage}`。只有 `subtype=="init"` 的 `system` 出 `Lifecycle{SessionInit}`；
//!   `status` / `usage_update` 归已知跳过（不计 `Unknown`）。
//!
//! # 容错契约
//!
//! **未知行不报错**：非 JSON 行、不认识的 `type`、不认识的 content/item 块一律归
//! [`CliEvent::Unknown`]，由 [`UnknownEventTally`] 计数（前几条留样本供事后核对），
//! 绝不中断整段解析——CLI 的契约还没实测过，宁可少解析也不猜字段。

use serde_json::Value;

/// 支持流式事件解析的 CLI 家族
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliEventFamily {
    /// CodeBuddy（协议 `WorkBuddyCodeCli`）：`--output-format stream-json`
    CodeBuddy,
    /// Trae CLI：`traecli exec --json`
    Trae,
}

impl CliEventFamily {
    /// 由协议变体映射到事件家族（**只覆盖一期两家**；其余协议返回 `None`）
    ///
    /// `GenericCli` / `CodexCli` / `ClaudeCodeCli` / `A2a` 本期不做流式事件解析。
    pub fn from_protocol(protocol: common::enums::ExternalAgentProtocol) -> Option<Self> {
        match protocol {
            common::enums::ExternalAgentProtocol::WorkBuddyCodeCli => Some(Self::CodeBuddy),
            common::enums::ExternalAgentProtocol::TraeCli => Some(Self::Trae),
            _ => None,
        }
    }
}

/// 事件的生命周期相位
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecyclePhase {
    /// 会话初始化（CodeBuddy `system` / subtype init）
    SessionInit,
    /// 线程已启动（Trae `thread.started`）
    ThreadStarted,
    /// 一轮开始（Trae `turn.started`）
    TurnStarted,
    /// 一轮结束（Trae `turn.completed`）
    TurnCompleted,
}

/// 统一事件（两家 CLI 的 JSON/JSONL 行解析后归一到这里）
#[derive(Debug, Clone, PartialEq)]
pub enum CliEvent {
    /// 生命周期相位
    Lifecycle {
        /// 相位
        phase: LifecyclePhase,
    },
    /// 思考 / 推理片段
    Thinking {
        /// 文本
        text: String,
    },
    /// 正文文本片段
    Text {
        /// 文本
        text: String,
    },
    /// 工具调用请求
    ToolCall {
        /// 调用 id（若有）
        id: Option<String>,
        /// 工具名
        name: String,
        /// 入参（原样 Value）
        input: Option<Value>,
    },
    /// 工具调用结果
    ToolResult {
        /// 对应的调用 id（若有）
        tool_use_id: Option<String>,
        /// 结果文本（已展平）
        content: String,
        /// 工具自身是否报错
        is_error: bool,
    },
    /// 文件改动（只记路径清单；改动内容不在此层展开）
    FileChange {
        /// 被改动的文件路径
        paths: Vec<String>,
    },
    /// token 用量
    Usage {
        /// 输入 token
        input_tokens: Option<u64>,
        /// 输出 token
        output_tokens: Option<u64>,
        /// 总 token
        total_tokens: Option<u64>,
    },
    /// 最终交付结果（CLI 自称的终态）
    Final {
        /// 交付文本
        text: String,
        /// CLI 自报失败（顶层 `is_error`）——**按失败处理，不当成功**
        is_error: bool,
        /// 会话 id（若有，供后续续跑用）
        session_id: Option<String>,
    },
    /// 失败事件（如 Trae `turn.failed`）
    Failed {
        /// 可读诊断
        message: String,
    },
    /// 未识别（不报错，只计数）
    Unknown {
        /// 原始 `type` 字样（或 `<invalid-json>` / `item:<type>`）
        raw_type: String,
    },
}

/// 未知事件计数（「记指标」的载体：数量 + 前几条样本，供事后核对契约）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnknownEventTally {
    /// 未知行 / 未知事件总数
    pub count: usize,
    /// 留样（最多 [`UNKNOWN_SAMPLE_CAP`] 条，去重）
    pub samples: Vec<String>,
}

/// 未知事件留样上限
pub const UNKNOWN_SAMPLE_CAP: usize = 8;

impl UnknownEventTally {
    /// 有未知事件时打一条聚合 warn 留痕（**整段只打一条**，不逐行刷屏）
    ///
    /// 这是「未知事件记指标」的运行时出口：内容不进错误、不中断解析，
    /// 只在日志里留「多少次 + 前几条样本」供事后核对 CLI 契约。
    pub fn warn_if_any(&self, family: CliEventFamily) {
        if self.count == 0 {
            return;
        }
        let family_name = match family {
            CliEventFamily::CodeBuddy => "codebuddy",
            CliEventFamily::Trae => "trae",
        };
        let samples = self.samples.join(" | ");
        sys_warn!(
            "external_agent events[{}]: 未识别到 {} 条事件（样本：{}）",
            family_name,
            self.count,
            samples
        );
    }

    /// 记一条未知事件（样本去重 + 封顶）
    fn record(&mut self, raw_type: &str) {
        self.count += 1;
        if self.samples.len() < UNKNOWN_SAMPLE_CAP && !self.samples.iter().any(|s| s == raw_type) {
            self.samples.push(raw_type.to_string());
        }
    }
}

/// 解析单行 JSON/JSONL 事件（空白行返回空；非 JSON 行归 `Unknown`，不报错）
pub fn parse_event_line(family: CliEventFamily, line: &str) -> Vec<CliEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return vec![CliEvent::Unknown {
            raw_type: "<invalid-json>".to_string(),
        }];
    };
    match family {
        CliEventFamily::CodeBuddy => parse_codebuddy_value(&value),
        CliEventFamily::Trae => parse_trae_value(&value),
    }
}

/// 解析整段 stdout（JSONL），同时返回未知事件计数
pub fn parse_event_stream(
    family: CliEventFamily,
    stdout: &str,
) -> (Vec<CliEvent>, UnknownEventTally) {
    let mut events = Vec::new();
    let mut tally = UnknownEventTally::default();
    for event in stdout
        .lines()
        .flat_map(|line| parse_event_line(family, line))
    {
        if let CliEvent::Unknown { raw_type } = &event {
            tally.record(raw_type);
        }
        events.push(event);
    }
    tally.warn_if_any(family);
    (events, tally)
}

// ==================== CodeBuddy（Claude stream-json 同构） ====================

fn parse_codebuddy_value(value: &Value) -> Vec<CliEvent> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return vec![unknown_type(value)];
    };
    match kind {
        "system" => codebuddy_system_event(value),
        "assistant" => content_blocks(value, true),
        "user" => content_blocks(value, false),
        "result" => {
            let mut out = Vec::new();
            let text = ["result", "content", "output", "text"]
                .iter()
                .find_map(|k| value.get(*k).and_then(Value::as_str))
                .unwrap_or_default()
                .trim()
                .to_string();
            out.push(CliEvent::Final {
                text,
                is_error: value.get("is_error").and_then(Value::as_bool) == Some(true),
                session_id: value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
            if let Some(usage) = parse_usage(value.get("usage")) {
                out.push(usage);
            }
            out
        }
        other => vec![CliEvent::Unknown {
            raw_type: other.to_string(),
        }],
    }
}

/// CodeBuddy `system` 事件：2027-01-02 真机实测（codebuddy 2.193.0）有 3 个 subtype
///
/// - `init` → `Lifecycle{SessionInit}`（会话初始化的唯一来源）
/// - `status` / `usage_update` → 已知的辅助事件（本模型不承载载荷）→ 跳过、不计未知
/// - 其它 subtype → `Unknown{raw_type: "system:<subtype>"}`（新 subtype 仍要能被看见）
///
/// 为什么必须分：真机一次调用吐 4~5 条 `system`（init 1 + status 1 + usage_update 2~3），
/// 旧实现「一条 system 就出一个 SessionInit」会把会话初始化语义放大成 4~5 次。
fn codebuddy_system_event(value: &Value) -> Vec<CliEvent> {
    match value.get("subtype").and_then(Value::as_str) {
        Some("init") => vec![CliEvent::Lifecycle {
            phase: LifecyclePhase::SessionInit,
        }],
        Some("status" | "usage_update") => Vec::new(),
        Some(other) => vec![CliEvent::Unknown {
            raw_type: format!("system:{other}"),
        }],
        None => vec![unknown_type(value)],
    }
}

/// 解析 `message.content[]` 内容块（`is_assistant=true` → assistant 侧；false → user 侧）
fn content_blocks(value: &Value, is_assistant: bool) -> Vec<CliEvent> {
    let Some(blocks) = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return vec![unknown_type(value)];
    };
    let mut out = Vec::new();
    for block in blocks {
        let Some(block_type) = block.get("type").and_then(Value::as_str) else {
            out.push(unknown_type(block));
            continue;
        };
        match block_type {
            "text" => {
                if let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push(CliEvent::Text {
                        text: text.to_string(),
                    });
                }
            }
            "thinking" if is_assistant => {
                // 字段名两家文档写法不一：thinking / text 二选一，不猜定一个
                if let Some(text) = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .or_else(|| block.get("text").and_then(Value::as_str))
                {
                    out.push(CliEvent::Thinking {
                        text: text.to_string(),
                    });
                }
            }
            "tool_use" if is_assistant => {
                if let Some(name) = block.get("name").and_then(Value::as_str) {
                    out.push(CliEvent::ToolCall {
                        id: block.get("id").and_then(Value::as_str).map(str::to_string),
                        name: name.to_string(),
                        input: block.get("input").cloned(),
                    });
                } else {
                    out.push(unknown_type(block));
                }
            }
            "tool_result" if !is_assistant => {
                out.push(CliEvent::ToolResult {
                    tool_use_id: block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    content: flatten_content(block.get("content")),
                    is_error: block.get("is_error").and_then(Value::as_bool) == Some(true),
                });
            }
            other => out.push(CliEvent::Unknown {
                raw_type: format!("content:{other}"),
            }),
        }
    }
    out
}

// ==================== Trae（traecli exec --json，JSONL） ====================

fn parse_trae_value(value: &Value) -> Vec<CliEvent> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return vec![unknown_type(value)];
    };
    match kind {
        "thread.started" => vec![CliEvent::Lifecycle {
            phase: LifecyclePhase::ThreadStarted,
        }],
        "turn.started" => vec![CliEvent::Lifecycle {
            phase: LifecyclePhase::TurnStarted,
        }],
        "turn.completed" => {
            let mut out = vec![CliEvent::Lifecycle {
                phase: LifecyclePhase::TurnCompleted,
            }];
            if let Some(text) = value
                .get("last_agent_message")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
            {
                out.push(CliEvent::Final {
                    text: text.trim().to_string(),
                    is_error: false,
                    session_id: value
                        .get("thread_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
            if let Some(usage) = parse_usage(value.get("usage")) {
                out.push(usage);
            }
            out
        }
        "turn.failed" => vec![CliEvent::Failed {
            message: error_message(value.get("error")).unwrap_or_else(|| "turn.failed".into()),
        }],
        "error" => vec![CliEvent::Failed {
            message: error_message(value.get("error"))
                .or_else(|| {
                    value
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "error".into()),
        }],
        // 已知但无内容载荷：跳过（不计未知）
        "item.started" | "item.updated" => Vec::new(),
        "item.completed" => parse_trae_item(value),
        other => vec![CliEvent::Unknown {
            raw_type: other.to_string(),
        }],
    }
}

fn parse_trae_item(value: &Value) -> Vec<CliEvent> {
    let Some(item) = value.get("item") else {
        return vec![unknown_type(value)];
    };
    let Some(item_type) = item.get("type").and_then(Value::as_str) else {
        return vec![unknown_type(item)];
    };
    let id = item.get("id").and_then(Value::as_str).map(str::to_string);
    match item_type {
        "agent_message" => match item.get("text").and_then(Value::as_str) {
            Some(text) => vec![CliEvent::Text {
                text: text.to_string(),
            }],
            None => vec![unknown_type(item)],
        },
        "reasoning" => {
            let text = ["text", "summary_text", "raw_content"]
                .iter()
                .find_map(|k| item.get(*k).and_then(Value::as_str))
                .unwrap_or_default();
            vec![CliEvent::Thinking {
                text: text.to_string(),
            }]
        }
        "command_execution" => {
            let mut out = vec![CliEvent::ToolCall {
                id: id.clone(),
                name: "command_execution".to_string(),
                input: item.get("command").cloned(),
            }];
            if let Some(exit_code) = item.get("exit_code").and_then(Value::as_i64) {
                out.push(CliEvent::ToolResult {
                    tool_use_id: id,
                    content: item
                        .get("aggregated_output")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    is_error: exit_code != 0,
                });
            }
            out
        }
        "file_change" => {
            let paths = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|changes| {
                    changes
                        .iter()
                        .filter_map(|c| c.get("path").and_then(Value::as_str).map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            vec![CliEvent::FileChange { paths }]
        }
        "mcp_tool_call" => vec![CliEvent::ToolCall {
            id,
            name: item
                .get("tool_name")
                .and_then(Value::as_str)
                .or_else(|| item.get("name").and_then(Value::as_str))
                .unwrap_or("mcp_tool_call")
                .to_string(),
            input: item.get("arguments").cloned(),
        }],
        "web_search" => vec![CliEvent::ToolCall {
            id,
            name: "web_search".to_string(),
            input: item.get("action").cloned(),
        }],
        // 已知但本模型不承载载荷的 item 类型：跳过，不计未知
        // - todo_list：traex schema 已知
        // - model_reroute：2027-01-02 真机样本新增（`{"from_model":"Auto",
        //   "to_model":"Doubao-Seed-2.1-Turbo__dev"}`，Auto 模型被平台改道）
        "todo_list" | "model_reroute" => Vec::new(),
        "error" => vec![CliEvent::Failed {
            message: error_message(item.get("message"))
                .or_else(|| {
                    item.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "item error".into()),
        }],
        other => vec![CliEvent::Unknown {
            raw_type: format!("item:{other}"),
        }],
    }
}

// ==================== 公共小工具 ====================

/// 逐块类型解析 usage 对象（字段缺失即 None，不猜）
fn parse_usage(value: Option<&Value>) -> Option<CliEvent> {
    let usage = value?;
    Some(CliEvent::Usage {
        input_tokens: usage.get("input_tokens").and_then(Value::as_u64),
        output_tokens: usage.get("output_tokens").and_then(Value::as_u64),
        total_tokens: usage.get("total_tokens").and_then(Value::as_u64),
    })
}

/// 从错误对象 / 字符串里取可读诊断
fn error_message(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// 展平 `tool_result.content`（可能是字符串，也可能是内容块数组）
fn flatten_content(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    if let Some(blocks) = value.as_array() {
        return blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
    }
    value.to_string()
}

/// 无 `type` / 无可解析块时的兜底未知事件
fn unknown_type(value: &Value) -> CliEvent {
    CliEvent::Unknown {
        raw_type: value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("<no-type>")
            .to_string(),
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
