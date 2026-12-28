//! ExternalSessionDao —— 一次外部 Agent 派单会话的出站 DAO
//!
//! 外部 Agent 不进入我们的大脑/思考循环：这里只表达「组织好任务书 → 派单 →
//! 等交付结果」三步中的派单一出站。协议转换下沉 `pkg::external_agent`，
//! 本层只做配置解析、协议分发、超时与观测打点。

use crate::models::agent::{AgentPo, ExternalAgentConfig};
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::error::{Result, err};
use std::time::Duration;

use super::AgentRuntimeDao;

/// 外部 Agent 派单会话 Dao
#[derive(Debug, Clone)]
pub struct ExternalSessionDao {
    client: reqwest::Client,
}

impl Default for ExternalSessionDao {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalSessionDao {
    /// 创建派单会话（HTTP 客户端供 A2A 协议使用；CLI 超时由配置单独控制）
    pub fn new() -> Self {
        // 不在 HTTP 客户端层设固定 600s 上限，由 Remote.timeout_secs 统一兑现
        let client = crate::pkg::http::presets::with_timeout(None)
            .build()
            .expect("构建 ExternalSessionDao HTTP 客户端失败");
        Self { client }
    }

    /// 一次性派单并等待交付结果
    ///
    /// `ExternalAgentConfig::Remote.timeout_secs` 通过外层超时兑现（CLI 的超时由
    /// `CliInvocation.timeout_secs` 自己控制）。
    pub async fn dispatch(
        &self,
        ctx: &RequestContext,
        agent: &AgentPo,
        prompt: &str,
    ) -> Result<String> {
        let config = agent
            .get_external_config()
            .ok_or_else(|| err!(Internal, "Agent {} 缺少 external_config", agent.id))?;
        let protocol = agent.external_protocol();
        let provider = crate::pkg::external_agent::external_agent_provider(protocol);
        crate::log_info!(
            ctx,
            "external_agent_dispatch",
            "agent_id={}, protocol={}",
            agent.id,
            provider.protocol_tag()
        );
        let dispatch_fut = provider.dispatch(&self.client, &agent.id, prompt, &config);
        if let ExternalAgentConfig::Remote { timeout_secs, .. } = &config {
            return tokio::time::timeout(Duration::from_secs((*timeout_secs).max(1)), dispatch_fut)
                .await
                .map_err(|_| {
                    err!(
                        Internal,
                        "Agent {}: A2A dispatch timed out after {} seconds",
                        agent.id,
                        timeout_secs
                    )
                })?;
        }
        dispatch_fut.await
    }
}

#[async_trait]
impl AgentRuntimeDao for ExternalSessionDao {
    async fn invoke(&self, ctx: RequestContext, agent: &AgentPo, prompt: &str) -> Result<String> {
        self.dispatch(&ctx, agent, prompt).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::enums::{AgentKind, ExternalAgentProtocol};

    fn cli_agent() -> AgentPo {
        let mut po = AgentPo::new(
            "外包".to_string(),
            vec![],
            String::new(),
            vec![],
            String::new(),
            String::new(),
            "u1".to_string(),
        );
        po.kind = AgentKind::Cli;
        po.set_external_config(crate::models::agent::ExternalAgentConfig::Cli {
            command: "cat".to_string(),
            args: vec![],
            work_dir: "/tmp".to_string(),
            env: vec![],
            timeout_secs: 10,
            prompt_template: None,
            options: Default::default(),
        });
        po
    }

    #[test]
    fn resolves_protocol_from_command() {
        let agent = cli_agent();
        assert_eq!(agent.external_protocol(), ExternalAgentProtocol::GenericCli);
    }

    #[tokio::test]
    async fn dispatch_returns_delivery_text() {
        crate::pkg::storage::test_support::init_for_test().await;
        let ctx = RequestContext::new_system()
            .to_builder()
            .user_id("u1")
            .build();
        let session = ExternalSessionDao::new();
        let result = session.dispatch(&ctx, &cli_agent(), "任务书").await;
        assert_eq!(result.unwrap(), "任务书");
    }

    #[tokio::test]
    async fn invoke_matches_dispatch() {
        crate::pkg::storage::test_support::init_for_test().await;
        let ctx = RequestContext::new_system()
            .to_builder()
            .user_id("u1")
            .build();
        let session = ExternalSessionDao::new();
        let result = session.invoke(ctx, &cli_agent(), "任务书").await;
        assert_eq!(result.unwrap(), "任务书");
    }
}
