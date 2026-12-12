//! HTTP Handler 层

pub mod a2a;
/// 派活 / 发消息入口共用的 `agent_id` 存在性守卫（见模块文档）
pub(crate) mod agent_guard;
pub mod finance;
pub mod health;
pub mod hr;
pub mod organization;
pub mod project;
pub mod system;
pub mod user;
pub mod voice;
