//! Handler: POST /api/v1/hr/agents/external - 创建外部 Agent（Cli/Remote）
//!
//! 这是一个用户行为导向的 Handler：将 HTTP 请求参数转换为通用的 Agent 实体
//! （设置 kind + external_config），然后调用 Domain 层通用的 create_agent 方法。
//!
//! Domain 层不提供 create_external_agent 等同作用语法糖方法，
//! 用户行为差异通过不同 Handler 处理。

use crate::models::agent::{Agent, AgentPo, AgentRuntimeConfig, ExternalAgentConfig};
use crate::pkg::RequestContext;
use crate::service::domain::hr::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{CreateExternalAgentRequest, CreateExternalAgentResponse};
use common::enums::{AgentKind, ExternalAgentProtocol};
use common::error::{Error, Result, bail_err, err};

/// Create a new external AI agent (Cli or Remote kind)
#[register_handler_tool(
    id = "create_external_agent",
    name = "Register External Agent",
    description = "Register an external agent: kind='cli' (requires command and work_dir; optional args, env, timeout_secs, prompt_template, protocol and normalized options for model/reasoning_effort/permission_tier(read_only|workspace_write|full_access; default workspace_write; the ONLY permission field - vendor params are translated by protocol layer)/output_format/max_turns/max_budget_usd/add_dirs/skip_git_repo_check) or kind='remote' (requires A2A endpoint; optional agent_name for display, auth_token, timeout_secs). Protocol must match kind: cli accepts CLI protocols, remote only accepts 'a2a'. Unlike create_agent, it is not driven by a local model_provider. Returns the new agent's id, name, kind, external_protocol, and created_at.",
    params = "common::api::CreateExternalAgentRequest",
    tags = "agent_management,hr_specialist"
)]
#[generate_http_handler]
pub async fn create_external_agent(
    ctx: RequestContext,
    params: CreateExternalAgentRequest,
) -> Result<CreateExternalAgentResponse> {
    let user_id = ctx.uid();
    if user_id.is_empty() {
        bail_err!(InvalidRequest, "当前请求缺少用户上下文");
    }

    // 解析 kind
    let kind = match params.kind.as_str() {
        "cli" => AgentKind::Cli,
        "remote" => AgentKind::Remote,
        other => {
            return Err(Error::bad_request(format!(
                "Invalid kind '{}', expected 'cli' or 'remote'",
                other
            )));
        }
    };

    // 解析并校验显式协议与 kind 的一致性，避免执行路径与协议标记错配
    let protocol = match params.protocol.as_deref() {
        Some(raw) => Some(ExternalAgentProtocol::try_from_str(raw).ok_or_else(|| {
            Error::bad_request(format!(
                "Invalid protocol '{}', expected one of: generic_cli, codex_cli, claude_code_cli, workbuddy_code_cli, trae_cli, a2a",
                raw
            ))
        })?),
        None => None,
    };
    match (kind, protocol) {
        (AgentKind::Cli, Some(ExternalAgentProtocol::A2a)) => {
            return Err(Error::bad_request(
                "protocol 'a2a' is only valid for kind='remote'",
            ));
        }
        (AgentKind::Remote, Some(p)) if !p.is_a2a() => {
            return Err(Error::bad_request(format!(
                "kind='remote' only supports protocol 'a2a', got '{}'",
                p
            )));
        }
        _ => {}
    }

    // 按 kind 构造 external_config
    let external_config = match kind {
        AgentKind::Cli => {
            let command = params
                .command
                .as_ref()
                .ok_or_else(|| Error::bad_request("command is required for cli kind"))?;
            let work_dir = params
                .work_dir
                .as_ref()
                .ok_or_else(|| Error::bad_request("work_dir is required for cli kind"))?;
            ExternalAgentConfig::Cli {
                command: command.clone(),
                args: params.args.clone().unwrap_or_default(),
                work_dir: work_dir.clone(),
                env: params.env.clone().unwrap_or_default(),
                timeout_secs: params.timeout_secs.unwrap_or(300),
                prompt_template: params.prompt_template.clone(),
                options: Box::new(params.options.clone().unwrap_or_default()),
            }
        }
        AgentKind::Remote => {
            let endpoint = params
                .endpoint
                .as_ref()
                .ok_or_else(|| Error::bad_request("endpoint is required for remote kind"))?;
            // A2A v1.0 派单按 endpoint 走 SendMessage，agent_name 仅保留兼容/展示
            ExternalAgentConfig::Remote {
                endpoint: endpoint.clone(),
                agent_name: params.agent_name.clone().unwrap_or_default(),
                auth_token: params.auth_token.clone(),
                timeout_secs: params.timeout_secs.unwrap_or(300),
            }
        }
        AgentKind::Local => unreachable!(),
    };

    // 构造 AgentPo（外部 agent 的 model_provider_id 留空）
    let mut po = AgentPo::new(
        params.name.clone(),
        params.roles.unwrap_or_default(),
        params.description.unwrap_or_default(),
        params.capabilities.unwrap_or_default(),
        params.soul.unwrap_or_default(),
        String::new(),
        user_id.to_string(),
    );
    po.kind = kind;

    // 写入 external_config 与生效协议（显式优先，否则按 kind/command 推断并固化）
    let effective_protocol = protocol.unwrap_or_else(|| match kind {
        AgentKind::Cli => match &external_config {
            ExternalAgentConfig::Cli { command, .. } => {
                ExternalAgentProtocol::infer_from_command(command)
            }
            _ => ExternalAgentProtocol::GenericCli,
        },
        AgentKind::Remote => ExternalAgentProtocol::A2a,
        AgentKind::Local => unreachable!(),
    });
    let mut runtime_config: AgentRuntimeConfig = po.get_runtime_config();
    runtime_config.external_config = Some(external_config);
    runtime_config.external_protocol = Some(effective_protocol);
    po.set_runtime_config(&runtime_config);

    let agent = Agent::from_po(po);

    // 调用通用 create_agent（Domain 层按 kind 跳过 model_provider_id 校验）
    domain()
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await?;

    // 重新查询拿到 created_at
    let created = domain()
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await?
        .ok_or_else(|| err!(NotFound, "Agent {} not found", agent.id()))?;

    Ok(CreateExternalAgentResponse {
        id: created.id().to_string(),
        name: created.name().to_string(),
        kind: params.kind,
        external_protocol: created.po.external_protocol().to_string(),
        created_at: created.po.created_at,
    })
}
