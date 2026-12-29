//! 业务路由规则：把 `Destination::Auto` 信号分派到快 / 慢通路
//!
//! 路由只回答「这条信号该由谁处理」，不做门控（忙闲 / 权限 / 预算在 Guard 链）。
//! 工具调用与回执携带明确去向（Tool / Reply），不会进入本路由。

use crate::service::domain::runtime::soma::{Lane, RouteDecision, Router, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismSignal;

/// 有机体默认路由器
///
/// - 外部消息 → 慢通路（大脑）
/// - 反射帧批 → 快通路（小脑）
#[derive(Debug, Default)]
pub struct OrganismRouter;

impl Router<OrganismSignal> for OrganismRouter {
    fn name(&self) -> &str {
        "organism-router"
    }

    fn route(&self, _run: &SomaRun, signal: &OrganismSignal) -> RouteDecision {
        match signal {
            OrganismSignal::Message { .. } => RouteDecision::Dispatch(Lane::Think),
            OrganismSignal::ReflexFrame { .. } => RouteDecision::Dispatch(Lane::Reflex),
            OrganismSignal::Settle { .. } => RouteDecision::Dispatch(Lane::Settle),
            OrganismSignal::ReflexGuidance { .. } => RouteDecision::Dispatch(Lane::ReflexBrain),
            // 机制直投信号不应走业务路由；误入时忽略而不是误唤醒通路
            OrganismSignal::ToolCall { .. } | OrganismSignal::ToolResult { .. } => {
                RouteDecision::Ignore
            }
        }
    }
}
