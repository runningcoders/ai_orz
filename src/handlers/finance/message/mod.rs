//! Message 管理 HTTP 接口
//! 按方法粒度拆分，每个方法单独一个文件。

pub mod list_messages;
pub mod recall_message;
pub mod search_messages;
pub mod send_message;
pub mod send_message_to_agent;
pub mod send_task_assignment_message;
pub mod subscribe_sse;

pub use list_messages::list_messages_handler;
pub use recall_message::recall_message_handler;
pub use search_messages::search_messages_handler;
pub use send_message::send_message_handler;
pub use send_message_to_agent::send_message_to_agent_handler;
pub use send_task_assignment_message::send_task_assignment_message_handler;
pub use subscribe_sse::subscribe_sse_handler;

use crate::pkg::RequestContext;

/// 回复 id 自动兜底：Agent 在思考过程中调用消息工具且未显式指定 reply_to_id 时，
/// 默认挂到它当前正在处理的消息上；非思考上下文（用户/HTTP 直调）返回 None。
///
/// 归属按 **run owner** 精确判定，不看注意力焦点：
/// `ctx.trigger_message_id()` 是本次 run 的入口消息（双路并行时互不串线），
/// 缺失时由 `AgentRuntimeInfo::reply_anchor` 兜底扫通路槽（跳过反射内部占位）。
/// 判据落在状态模块单一实现，这里只负责取参数与前置校验。
pub(crate) fn auto_reply_to_id(ctx: &RequestContext, explicit: Option<&str>) -> Option<String> {
    if explicit.is_some() {
        return explicit.map(|s| s.to_string());
    }
    let caller = ctx.caller_id_or_system();
    if ctx.caller_role() != common::enums::MessageRole::Agent || caller.is_empty() {
        return None;
    }
    let info = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().get(&caller)?;
    info.reply_anchor(ctx.trigger_message_id().map(String::as_str))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use common::enums::{AgentRuntimeMode, CallerType};

    fn agent_ctx(agent_id: &str, trigger: Option<&str>) -> RequestContext {
        // lazy pool 不真实建连，仅满足 RequestContext::builder 对 storage 的依赖
        let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("lazy pool");
        let mut builder = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
            .to_builder()
            .caller_type(CallerType::Agent)
            .agent_id(agent_id);
        if let Some(id) = trigger {
            builder = builder.trigger_message_id(id);
        }
        builder.build()
    }

    #[tokio::test]
    async fn auto_reply_prefers_trigger_message_regardless_of_focus() {
        let mgr = AgentRuntimeStateManager::global();
        let id = "__auto_reply_trigger";
        mgr.remove(id);
        mgr.enter_reflex(id, None, None);
        // 焦点通路有在飞消息，但本次 run 的入口消息才是权威锚点
        assert!(mgr.try_set_busy_in(id, AgentRuntimeMode::Reflex, "msg-reflex", None, None));

        let ctx = agent_ctx(id, Some("msg-trigger"));
        assert_eq!(auto_reply_to_id(&ctx, None).as_deref(), Some("msg-trigger"));
        // 显式指定始终优先
        assert_eq!(
            auto_reply_to_id(&ctx, Some("msg-explicit")).as_deref(),
            Some("msg-explicit")
        );
        mgr.remove(id);
    }

    #[tokio::test]
    async fn auto_reply_fallback_skips_reflex_sentinels_and_uses_real_message_lane() {
        let mgr = AgentRuntimeStateManager::global();
        let id = "__auto_reply_fallback";
        mgr.remove(id);
        mgr.enter_reflex(id, None, None);
        // 内部复盘占位不是真实消息 → 不能作为回复锚点
        assert!(mgr.try_set_busy_in(
            id,
            AgentRuntimeMode::Reflex,
            crate::pkg::reflex::REFLEX_REVIEW_BUSY_ID,
            None,
            None
        ));
        let ctx = agent_ctx(id, None);
        assert_eq!(auto_reply_to_id(&ctx, None), None);

        // 旁路（常规通路）在跑真实消息、焦点在空闲的反射通路 → 兜底取到真实消息
        mgr.set_idle_in(id, AgentRuntimeMode::Reflex);
        assert!(mgr.try_set_busy(id, "msg-std", None, None));
        assert_eq!(auto_reply_to_id(&ctx, None).as_deref(), Some("msg-std"));
        mgr.remove(id);
    }
}
