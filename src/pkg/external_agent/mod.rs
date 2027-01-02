//! 外部 Agent 协议层（基建层）
//!
//! # 定位
//!
//! 外部 Agent 是「外包」：我们只投一份纯文本任务书，它内部自行循环调用自己的
//! 工具并交付结果。协议差异（argv / stdin 拼装、输出解析、A2A JSON-RPC）全部
//! 收敛在本模块，业务层只传统一派单参数。
//!
//! # 双轴解耦（对标 `pkg::provider`）
//!
//! ```text
//! DAO (service/dao/agent_runtime/external_session.rs)  ← 按 protocol 分发 + 超时 + 打点
//!     │  调能力 trait
//!     ▼
//! pkg/external_agent (本模块)                           ← 纯协议层：provider struct × 派单 trait
//!     trait 默认方法 = 通用 stdin→stdout 纯文本；异协议只 override 差异方法
//! ```
//!
//! # 红线
//!
//! - 本模块**不依赖** `service/dao|dal|domain`：只依赖 `models`/`pkg`/`common`。
//! - 统计打点、Trace、忙碌状态、取消语义都不在本层（留在 DAO/Domain）。
//! - `ExternalAgentProtocol` 是 provider struct 内部的协议变体选择，DAO 不认识 vendor。

pub mod a2a;
pub(crate) mod a2a_parse;
pub mod cli;
pub mod events;
pub mod failure;
pub mod presets;

use crate::models::agent::ExternalAgentConfig;
use async_trait::async_trait;
use cli::CliInvocation;
use common::enums::ExternalAgentProtocol;
use common::error::Result;
use reqwest::Client;

/// 外部 Agent 派单协议
#[async_trait]
pub trait ExternalAgentProvider: Send + Sync {
    /// 把统一任务书翻译成下游 CLI 调用参数
    fn build_invocation(
        &self,
        config: &ExternalAgentConfig,
        prompt: &str,
    ) -> Result<CliInvocation> {
        presets::default_invocation(config, prompt)
    }

    /// 把下游 stdout 翻译成交付文本（按配置的 output_format 决定 text / JSON 解析）
    fn parse_output(&self, stdout: &str, config: &ExternalAgentConfig) -> Result<String> {
        presets::parse_cli_output(stdout, config)
    }

    /// 一次性派单并等待交付结果（无 our-side 工具循环）
    async fn dispatch(
        &self,
        client: &Client,
        agent_id: &str,
        prompt: &str,
        config: &ExternalAgentConfig,
    ) -> Result<String> {
        match config {
            ExternalAgentConfig::Cli { .. } => {
                let invocation = self.build_invocation(config, prompt)?;
                let stdout = cli::run_cli(agent_id, &invocation).await?;
                self.parse_output(&stdout, config)
            }
            ExternalAgentConfig::Remote {
                endpoint,
                auth_token,
                timeout_secs,
                ..
            } => {
                a2a::execute_a2a_send_with_timeout(
                    client,
                    agent_id,
                    endpoint,
                    auth_token,
                    prompt,
                    std::time::Duration::from_secs((*timeout_secs).max(1)),
                )
                .await
            }
        }
    }

    /// 协议标识（供 DAO 打点与 Trace 使用）
    fn protocol_tag(&self) -> &'static str;
}

macro_rules! provider_struct {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(Debug, Clone, Copy, Default)]
            pub struct $name;
        )*
    };
}

provider_struct!(
    GenericCliProvider,
    CodexCliProvider,
    ClaudeCodeCliProvider,
    WorkBuddyCodeCliProvider,
    TraeCliProvider,
    A2aProvider,
);

impl ExternalAgentProvider for GenericCliProvider {
    fn protocol_tag(&self) -> &'static str {
        ExternalAgentProtocol::GenericCli.as_str()
    }
}

#[async_trait]
impl ExternalAgentProvider for CodexCliProvider {
    fn build_invocation(
        &self,
        config: &ExternalAgentConfig,
        prompt: &str,
    ) -> Result<CliInvocation> {
        presets::codex_invocation(config, prompt)
    }

    fn protocol_tag(&self) -> &'static str {
        ExternalAgentProtocol::CodexCli.as_str()
    }
}

#[async_trait]
impl ExternalAgentProvider for ClaudeCodeCliProvider {
    fn build_invocation(
        &self,
        config: &ExternalAgentConfig,
        prompt: &str,
    ) -> Result<CliInvocation> {
        presets::claude_code_invocation(config, prompt)
    }

    fn protocol_tag(&self) -> &'static str {
        ExternalAgentProtocol::ClaudeCodeCli.as_str()
    }
}

#[async_trait]
impl ExternalAgentProvider for WorkBuddyCodeCliProvider {
    fn build_invocation(
        &self,
        config: &ExternalAgentConfig,
        prompt: &str,
    ) -> Result<CliInvocation> {
        presets::workbuddy_code_invocation(config, prompt)
    }

    fn protocol_tag(&self) -> &'static str {
        ExternalAgentProtocol::WorkBuddyCodeCli.as_str()
    }
}

#[async_trait]
impl ExternalAgentProvider for TraeCliProvider {
    fn build_invocation(
        &self,
        config: &ExternalAgentConfig,
        prompt: &str,
    ) -> Result<CliInvocation> {
        presets::trae_invocation(config, prompt)
    }

    fn protocol_tag(&self) -> &'static str {
        ExternalAgentProtocol::TraeCli.as_str()
    }
}

impl ExternalAgentProvider for A2aProvider {
    fn protocol_tag(&self) -> &'static str {
        ExternalAgentProtocol::A2a.as_str()
    }
}

/// 按协议取派单实现（唯一分发点）
pub fn external_agent_provider(
    protocol: ExternalAgentProtocol,
) -> &'static dyn ExternalAgentProvider {
    match protocol {
        ExternalAgentProtocol::GenericCli => &GenericCliProvider,
        ExternalAgentProtocol::CodexCli => &CodexCliProvider,
        ExternalAgentProtocol::ClaudeCodeCli => &ClaudeCodeCliProvider,
        ExternalAgentProtocol::WorkBuddyCodeCli => &WorkBuddyCodeCliProvider,
        ExternalAgentProtocol::TraeCli => &TraeCliProvider,
        ExternalAgentProtocol::A2a => &A2aProvider,
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
