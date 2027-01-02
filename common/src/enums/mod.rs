//! Shared enumerations used by both backend and frontend

pub mod agent;
pub mod agent_kind;
pub mod artifact;
pub mod caller_type;
pub mod cron_trigger;
pub mod event_topic;
pub mod external_agent_protocol;
pub mod file;
pub mod mcp_server;
pub mod memory;
pub mod message;
pub mod message_channel;
pub mod ontology;
pub mod organization;
/// 外置 CLI 权限档位（业务层标准档位；协议层按 CLI 家族翻译为下游参数）
pub mod permission_tier;
pub mod project;
pub mod provider;
pub mod skill;
pub mod task;
/// 思考强度（0–100 分，平台内部统一刻度）
pub mod thinking_intensity;
/// 思考场景枚举（awaken/settle/summary/intent-analyze）
pub mod thinking_scene;
pub mod tool;
pub mod user;
pub mod vector;
/// 嘴巴（TTS）标准业务配置：音色风格（协议层按厂商翻译为下游参数）
pub mod voice_style;

pub use agent::{AgentRuntimeMode, AgentRuntimeState, AgentStatus, ModelProviderStatus};
pub use agent_kind::AgentKind;
pub use artifact::ArtifactSourceType;
pub use caller_type::CallerType;
pub use cron_trigger::{
    CreatorType, ScheduleDateTerm, TriggerBehavior, TriggerExecStatus, TriggerStatus, TriggerType,
};
pub use event_topic::EventTopic;
pub use external_agent_protocol::ExternalAgentProtocol;
pub use file::FileType;
pub use mcp_server::{McpServerStatus, McpTransport};
pub use memory::{
    KnowledgeRelationStatus, KnowledgeRelationType, MemoryRole, MemoryStatus, MemoryType,
};
pub use message::{MessageRole, MessageStatus, MessageType};
pub use message_channel::{ChannelStatus, ChannelType};
pub use ontology::OntologyStatus;
pub use organization::{
    FederationContractKind, FederationContractState, OrganizationLinkStatus, OrganizationScope,
    OrganizationStatus,
};
pub use permission_tier::PermissionTier;
pub use project::{ProjectKind, ProjectStatus};
pub use provider::{
    ChatApiFlavor, ModelAccessMode, ModelCapability, ProviderConfigField, ProviderType,
};
pub use skill::{SkillAuthorType, SkillStatus};
pub use task::{AssigneeType, TaskStatus};
pub use thinking_intensity::ThinkingIntensity;
pub use thinking_scene::ThinkingScene;
pub use tool::{ControlMode, ToolProtocol, ToolStatus};
pub use user::{UserRole, UserStatus};
pub use vector::VectorRebuildMode;
pub use voice_style::VoiceStyle;
