//! A2A (Agent-to-Agent) v1.0 Protocol Runtime DAO
//!
//! 纯协议实现下沉 `pkg::external_agent::a2a`；本模块保留 Runtime DAO 适配
//! 与跨组织联邦调用编排（签名 / 任务令牌 / 轮询）。

use crate::models::agent::AgentPo;
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::api::a2a::{A2aTask, A2aTaskState, GetTaskParams, methods};
use common::error::{Result, err};
use reqwest::Client;

pub(crate) use crate::pkg::external_agent::a2a::{build_send_message_params, call_a2a_jsonrpc};
pub use crate::pkg::external_agent::a2a::{execute_a2a_send, fetch_a2a_task};
pub(crate) use crate::pkg::external_agent::a2a_parse::{
    extract_text_from_task_result, parse_send_message_result,
};

use super::AgentRuntimeDao;

/// A2A 远程 Agent 执行配置
#[derive(Debug, Clone)]
pub struct A2aRuntimeConfig {
    /// 远程 Agent 的 A2A 端点 URL
    pub endpoint: String,
    /// 目标 Agent 名称（用于 agents/sendTask 的 agent_id 参数）
    pub agent_name: String,
    /// 认证 token（可选，通过 Authorization: Bearer <token> 传递）
    pub auth_token: Option<String>,
    /// 请求超时时间（秒）
    pub timeout_secs: u64,
}

/// 执行跨组织联邦 Agent 调用的配置（P4；S2 起鉴权为每请求 Ed25519 签名）
#[derive(Debug, Clone)]
pub struct FederatedCallConfig {
    /// 对端 A2A 端点（organization_links.endpoint）
    pub endpoint: String,
    /// 本端联邦私钥（明文 base64，出站每请求签名 + 任务令牌签发）
    pub signing_key: String,
    /// 对端组织 DID（任务令牌 aud；S2 建联后必有）
    pub peer_did: String,
    /// `X-Federation-Caller` 声明头（已序列化的 JSON 明文；None = 连接级匿名）
    pub caller_declaration: Option<String>,
    /// send + poll 全程总预算（秒），超时返回错误
    pub deadline_secs: u64,
    /// GetTask 轮询间隔（毫秒）
    pub poll_interval_ms: u64,
}

/// A2A Runtime DAO
#[derive(Debug, Clone)]
pub struct A2aRuntimeDao {
    config: A2aRuntimeConfig,
    http: Client,
}

impl A2aRuntimeDao {
    pub fn new(config: A2aRuntimeConfig) -> Self {
        let http = crate::pkg::http::presets::with_timeout(Some(std::time::Duration::from_secs(
            config.timeout_secs,
        )))
        .build()
        .expect("构建 A2A Runtime HTTP 客户端失败");
        Self { config, http }
    }

    /// 调用 GetTask 获取远程任务状态
    pub async fn fetch_task(&self, remote_task_id: &str) -> Result<A2aTask> {
        fetch_a2a_task(
            &self.http,
            &self.config.endpoint,
            &self.config.auth_token,
            remote_task_id,
        )
        .await
    }
}

#[async_trait]
impl AgentRuntimeDao for A2aRuntimeDao {
    async fn invoke(&self, _ctx: RequestContext, agent: &AgentPo, prompt: &str) -> Result<String> {
        execute_a2a_send(
            &self.http,
            &agent.id,
            &self.config.endpoint,
            &self.config.auth_token,
            prompt,
        )
        .await
    }
}

pub async fn execute_federated_agent_call(
    http: &Client,
    agent_id: &str,
    config: &FederatedCallConfig,
    prompt: &str,
) -> Result<String> {
    use crate::pkg::crypto::task_token::{TaskTokenClaims, issue_task_token};

    // 本端 DID（key_id 由签名推导；任务令牌 iss 与之同源）
    let local_did = crate::pkg::crypto::did::did_from_signing_key(&config.signing_key)?;

    let task_token = issue_task_token(
        &config.signing_key,
        &TaskTokenClaims {
            iss: local_did,
            aud: config.peer_did.clone(),
            task_id: String::new(),
            exp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or_default()
                + config.deadline_secs as i64
                + 600,
        },
    )?;

    let params = build_send_message_params(
        prompt,
        Some(serde_json::json!({ "federation_callback_token": task_token })),
    );
    let params_value = serde_json::to_value(&params).map_err(|e| {
        err!(
            Internal,
            "Agent {}: failed to serialize federated params: {}",
            agent_id,
            e
        )
    })?;

    let context = format!("Federated agent {}", agent_id);
    let extra_header = config
        .caller_declaration
        .as_deref()
        .map(|decl| (common::constants::http_header::FEDERATION_CALLER, decl));

    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(config.deadline_secs);

    let first_result = call_a2a_jsonrpc(
        http,
        &config.endpoint,
        &None,
        Some(&config.signing_key),
        extra_header,
        methods::SEND_MESSAGE,
        params_value,
        &context,
    )
    .await?;

    // 同步型对端直接返回终态 Task 或 Message
    let (direct_text, mut task) = parse_send_message_result(&first_result);
    if let Some(text) = direct_text {
        return Ok(text);
    }
    let Some(mut task) = task.take() else {
        return Err(err!(
            Internal,
            "{}: failed to parse A2aSendMessageResponse: {}",
            context,
            first_result
        ));
    };

    loop {
        match task.status.state {
            A2aTaskState::Completed => {
                return extract_text_from_task_result(
                    &serde_json::to_value(&task).unwrap_or_default(),
                )
                .ok_or_else(|| {
                    err!(
                        Internal,
                        "Agent {}: federated task completed but has no text content",
                        agent_id
                    )
                });
            }
            A2aTaskState::Failed | A2aTaskState::Canceled | A2aTaskState::Rejected => {
                return Err(err!(
                    Internal,
                    "Agent {}: federated task ended with state {:?}",
                    agent_id,
                    task.status.state
                ));
            }
            A2aTaskState::InputRequired | A2aTaskState::AuthRequired => {
                return Err(err!(
                    Internal,
                    "Agent {}: federated task requires interaction ({:?})",
                    agent_id,
                    task.status.state
                ));
            }
            A2aTaskState::Submitted | A2aTaskState::Working | A2aTaskState::Unspecified => {}
        }

        if tokio::time::Instant::now() >= deadline {
            return Err(err!(
                Internal,
                "Agent {}: federated task polling timed out after {}s",
                agent_id,
                config.deadline_secs
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(config.poll_interval_ms)).await;

        let get_params = GetTaskParams {
            id: task.id.clone(),
            history_length: None,
            metadata: None,
        };
        let result = call_a2a_jsonrpc(
            http,
            &config.endpoint,
            &None,
            Some(&config.signing_key),
            extra_header,
            methods::GET_TASK,
            serde_json::to_value(&get_params).unwrap_or_default(),
            &context,
        )
        .await?;
        task = serde_json::from_value(result)
            .map_err(|e| err!(Internal, "{}: failed to parse A2aTask: {}", context, e))?;
    }
}

#[cfg(test)]
#[path = "a2a_tests.rs"]
mod tests;
