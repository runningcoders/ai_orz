//! 外部 Agent API 类型
//!
//! 用于创建外部 Agent（Cli/Remote）的 HTTP 请求/响应 DTO。

use crate::enums::PermissionTier;
use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 外部 CLI 的归一化运行选项
///
/// 前端按所选下游协议展示不同子集；`pkg::external_agent::presets` 按协议
/// 翻译成各家真实 argv / env。全部字段可选，留空表示沿用下游默认行为。
///
/// # 权限（双轨读、单轨写）
///
/// 新写入一律用 `permission_tier`（平台标准档位，业务层只认它）；旧四字段
/// `permission_mode` / `sandbox` / `approval_policy` / `dangerously_skip_permissions`
/// 保留只为反序列化兼容（老配置与未改造的前端仍在发），**不再原样透传**，
/// 由 `pkg::external_agent::presets::effective_tier` 按文档化规则推断档位。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct ExternalCliOptions {
    /// 模型 ID / 别名（`codex -m` / `claude --model` / `codebuddy --model` / `traecli -m`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 推理强度（Codex/Trae `-c model_reasoning_effort`、Claude `--effort`、
    /// WorkBuddy `CODEBUDDY_CODE_EFFORT_LEVEL`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 权限档位（平台标准档位；协议层按 CLI 家族翻译成各家参数）
    ///
    /// 未指定时按旧四字段推断（见 `presets::effective_tier`），默认「工作区可写」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_tier: Option<PermissionTier>,
    /// 权限模式（Claude / WorkBuddy / Trae `--permission-mode`）
    ///
    /// 旧字段（仅反序列化兼容）：有 `permission_tier` 时不参与翻译；
    /// 无 `permission_tier` 时用于推断档位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// 沙箱策略（Codex / Trae `-s`；WorkBuddy `--sandbox` 开关）
    ///
    /// 旧字段（仅反序列化兼容），用途同 `permission_mode`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    /// 审批策略（Codex / Trae `-a/--ask-for-approval`）
    ///
    /// 旧字段（仅反序列化兼容）：审批策略不改变可写范围，不参与档位推断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<String>,
    /// 输出格式：`text` / `json` / `stream-json`（Claude/WorkBuddy）；
    /// Codex/Trae 仅支持 `text`、`json`（json 为 JSONL 事件流）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// 最大工具轮次（Claude / WorkBuddy `--max-turns`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// 单次预算上限 USD（Claude / WorkBuddy `--max-budget-usd`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// 额外可访问目录（各家 `--add-dir`，可多次）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_dirs: Option<Vec<String>>,
    /// 允许在非 Git 仓库运行（Codex / Trae `--skip-git-repo-check`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_git_repo_check: Option<bool>,
    /// 跳过权限确认（高危；旧字段，仅反序列化兼容）
    ///
    /// 为 `true` 时推断为「完全放行」档；有 `permission_tier` 时以档位为准。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangerously_skip_permissions: Option<bool>,
}

/// 创建外部 Agent 请求
///
/// 通过 kind 字段区分 Cli / Remote 两种外部 Agent 类型，
/// 各 kind 对应的配置字段在 handler 内做必填校验。
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Params)]
pub struct CreateExternalAgentRequest {
    /// Agent 名称
    pub name: String,
    /// Agent 角色标签列表
    #[serde(default)]
    pub roles: Option<Vec<String>>,
    /// Agent 描述
    #[serde(default)]
    pub description: Option<String>,
    /// 能力列表
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
    /// Agent 灵魂提示词
    #[serde(default)]
    pub soul: Option<String>,
    /// Agent 类型：cli / remote
    pub kind: String,
    /// 下游协议（可选，缺省按 command / kind 推断）：
    /// `generic_cli` / `codex_cli` / `claude_code_cli` / `workbuddy_code_cli` / `trae_cli` / `a2a`
    #[serde(default)]
    pub protocol: Option<String>,

    // ===== CLI 配置（kind=cli 时必填） =====
    /// 启动命令（如 "codex"、"claude"、"aider"）
    #[serde(default)]
    pub command: Option<String>,
    /// 命令参数
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// 工作目录（绝对路径）
    #[serde(default)]
    pub work_dir: Option<String>,
    /// 环境变量，形如 `[["KEY", "VALUE"], ...]`
    ///
    /// ⚠️ schema 必须用 `Vec<Vec<String>>` 表达，不能让它按真实类型 `Vec<(String, String)>` 生成：
    /// schemars 对元组会产出 `"items": [ {...}, {...} ], "minItems": 2, "maxItems": 2`
    /// 这种 draft-07 元组校验写法，而 OpenAI 兼容网关（火山方舟/豆包等）只接受
    /// `items` 为**对象**的 JSON Schema。一旦某个工具的 `parameters` 里出现数组形式的 `items`，
    /// 网关会对**整个 chat/completions 请求**报 `400 InvalidParameter` —— 即「毒工具」：
    /// 只要该工具在册，持有它的 Agent 的**每一轮**模型调用都会失败，且错误信息完全指不出是哪个工具。
    /// `Vec<Vec<String>>` 与 `Vec<(String, String)>` 的 wire format 同构（都是 `[["K","V"]]`），
    /// 故只影响 schema 生成、不影响反序列化与线上契约。
    #[serde(default)]
    #[schemars(with = "Option<Vec<Vec<String>>>")]
    pub env: Option<Vec<(String, String)>>,
    /// 超时时间（秒），默认 300
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 自定义 prompt 模板（使用 {prompt} 占位符）
    #[serde(default)]
    pub prompt_template: Option<String>,
    /// 下游 CLI 归一化运行选项（按 protocol 展示与翻译）
    #[serde(default)]
    pub options: Option<ExternalCliOptions>,

    // ===== Remote 配置（kind=remote 时必填） =====
    /// A2A Server 的 base URL
    #[serde(default)]
    pub endpoint: Option<String>,
    /// 目标 Agent 名称（可选，仅作展示/兼容字段；A2A v1.0 派单按 endpoint 走 SendMessage）
    #[serde(default)]
    pub agent_name: Option<String>,
    /// 认证 token（Bearer）
    #[serde(default)]
    pub auth_token: Option<String>,
}

/// 创建外部 Agent 响应
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreateExternalAgentResponse {
    /// Agent ID
    pub id: String,
    /// Agent 名称
    pub name: String,
    /// Agent 类型
    pub kind: String,
    /// 实际生效的下游协议（显式声明或按 command 推断）
    pub external_protocol: String,
    /// 创建时间戳
    pub created_at: i64,
}
