//! 外部 Agent 协议枚举：决定协议层如何把统一派单参数翻译成下游调用
//!
//! 外部 Agent 不是「我们的大脑」，而是独立的外包个体：业务侧只投一份纯文本
//! 任务书，下游自己完成内部循环并交付结果。协议差异（参数拼装、输出解析）
//! 全部收敛在 `pkg::external_agent`，本枚举是唯一的协议选择面。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// 外部 Agent 下游协议
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExternalAgentProtocol {
    /// 通用 CLI：prompt 走 stdin，stdout 纯文本即结果（历史默认行为）
    #[default]
    GenericCli,
    /// Codex CLI：`codex exec -`，stdin 传 prompt，stdout 纯文本
    CodexCli,
    /// Claude Code CLI：`claude -p --output-format text`，stdin 传 prompt
    ClaudeCodeCli,
    /// WorkBuddy Code CLI：`codebuddy -p -y --output-format text`，prompt 走 argv
    #[serde(rename = "workbuddy_code_cli")]
    WorkBuddyCodeCli,
    /// Trae CLI：`traecli exec --json --skip-git-repo-check`，从 JSON 提取结果文本
    TraeCli,
    /// A2A v1.0 远程 Agent：HTTP JSON-RPC `SendMessage` / `GetTask`
    A2a,
}

impl ExternalAgentProtocol {
    /// 稳定字符串标识（配置 / 日志 / 观测）
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::GenericCli => "generic_cli",
            Self::CodexCli => "codex_cli",
            Self::ClaudeCodeCli => "claude_code_cli",
            Self::WorkBuddyCodeCli => "workbuddy_code_cli",
            Self::TraeCli => "trae_cli",
            Self::A2a => "a2a",
        }
    }

    /// 严格解析显式协议；不认识的值返回 `None`，供创建入口报错
    pub fn try_from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "generic_cli" | "generic" => Some(Self::GenericCli),
            "codex_cli" | "codex" => Some(Self::CodexCli),
            "claude_code_cli" | "claude" => Some(Self::ClaudeCodeCli),
            "workbuddy_code_cli" | "workbuddy" | "cbc" | "codebuddy" => {
                Some(Self::WorkBuddyCodeCli)
            }
            "trae_cli" | "trae" => Some(Self::TraeCli),
            "a2a" | "remote" => Some(Self::A2a),
            _ => None,
        }
    }

    /// 从字符串解析；不认识的值回退 `GenericCli`（仅用于兼容历史配置）
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        Self::try_from_str(s).unwrap_or(Self::GenericCli)
    }

    /// 是否为 CLI 子进程协议
    pub fn is_cli(&self) -> bool {
        !matches!(self, Self::A2a)
    }

    /// 是否为 A2A 远程协议
    pub fn is_a2a(&self) -> bool {
        matches!(self, Self::A2a)
    }

    /// 按可执行命令的文件名推断协议；未命中返回 `GenericCli`
    ///
    /// 用于历史配置（无显式 `protocol` 字段）向后兼容，无需改库即可自动识别
    /// 主流下游 CLI。显式声明的 `protocol` 永远优先于本推断。
    pub fn infer_from_command(command: &str) -> Self {
        let name = command
            .replace('\\', "/")
            .rsplit('/')
            .next()
            .unwrap_or(command)
            .to_ascii_lowercase();
        let stem = name.strip_suffix(".exe").unwrap_or(&name);
        match stem {
            "codex" => Self::CodexCli,
            "claude" => Self::ClaudeCodeCli,
            "codebuddy" | "cbc" | "workbuddy" => Self::WorkBuddyCodeCli,
            "traecli" | "trae" => Self::TraeCli,
            _ => Self::GenericCli,
        }
    }
}

impl fmt::Display for ExternalAgentProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_generic_cli() {
        assert_eq!(
            ExternalAgentProtocol::default(),
            ExternalAgentProtocol::GenericCli
        );
        assert!(ExternalAgentProtocol::GenericCli.is_cli());
        assert!(ExternalAgentProtocol::A2a.is_a2a());
    }

    #[test]
    fn serde_is_snake_case() {
        assert_eq!(
            serde_json::to_string(&ExternalAgentProtocol::WorkBuddyCodeCli).unwrap(),
            "\"workbuddy_code_cli\""
        );
        assert_eq!(
            serde_json::from_str::<ExternalAgentProtocol>("\"a2a\"").unwrap(),
            ExternalAgentProtocol::A2a
        );
    }

    #[test]
    fn infer_from_command_paths() {
        assert_eq!(
            ExternalAgentProtocol::infer_from_command("/usr/local/bin/codebuddy"),
            ExternalAgentProtocol::WorkBuddyCodeCli
        );
        assert_eq!(
            ExternalAgentProtocol::infer_from_command("C:\\bin\\codex.exe"),
            ExternalAgentProtocol::CodexCli
        );
        assert_eq!(
            ExternalAgentProtocol::infer_from_command("/opt/bin/traecli"),
            ExternalAgentProtocol::TraeCli
        );
        assert_eq!(
            ExternalAgentProtocol::infer_from_command("/opt/bin/aider"),
            ExternalAgentProtocol::GenericCli
        );
    }

    #[test]
    fn from_str_aliases() {
        assert_eq!(
            ExternalAgentProtocol::from_str("Claude"),
            ExternalAgentProtocol::ClaudeCodeCli
        );
        assert_eq!(
            ExternalAgentProtocol::from_str("cbc"),
            ExternalAgentProtocol::WorkBuddyCodeCli
        );
        assert_eq!(
            ExternalAgentProtocol::from_str("unknown"),
            ExternalAgentProtocol::GenericCli
        );
        assert_eq!(ExternalAgentProtocol::try_from_str("unknown"), None);
    }
}
