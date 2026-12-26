//! Agent Card 端点（A2A v1.0）
//!
//! GET /.well-known/agent-card.json（并兼容 /.well-known/agent.json 别名）
//! 公开路由，无需认证。返回组织级能力描述。

use axum::response::Json;
use common::api::a2a::{AgentCapabilities, AgentCard, AgentInterface, AgentSkill};
use serde_json::json;

/// Agent Card handler
///
/// 返回组织对外能力描述。对外只暴露一个统一入口，不列具体内部 Agent。
/// 配置通过全局单例 `crate::config::get()` 读取。
pub async fn get_agent_card() -> Json<AgentCard> {
    let config = crate::config::get();

    let card = AgentCard {
        name: "ai_orz 组织".to_string(),
        description: "ai_orz 组织对外能力入口".to_string(),
        version: "1.0.0".to_string(),
        supported_interfaces: vec![AgentInterface {
            url: config.a2a_server.endpoint.clone(),
            protocol_binding: "JSONRPC".to_string(),
            protocol_version: config.a2a_server.protocol_version.clone(),
            tenant: None,
        }],
        capabilities: AgentCapabilities {
            streaming: false,
            push_notifications: true,
            extended_agent_card: Some(true),
            extensions: vec![],
        },
        default_input_modes: vec!["text/plain".to_string()],
        default_output_modes: vec!["text/plain".to_string()],
        skills: vec![AgentSkill {
            id: "chat".to_string(),
            name: "对话协作".to_string(),
            description: Some("与组织前台 Agent 对话".to_string()),
            tags: vec!["chat".to_string()],
            examples: None,
        }],
        provider: None,
        documentation_url: None,
        icon_url: None,
        security_schemes: Some(json!({
            "bearerAuth": { "http": { "scheme": "bearer" } }
        })),
        security_requirements: Some(vec![json!({ "bearerAuth": {} })]),
        signatures: None,
    };

    Json(card)
}
