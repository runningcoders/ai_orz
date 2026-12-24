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
/// - 门闩认「本次 run 的执行者」`ctx.agent_id()`：唤醒态的 `caller_type` 取自触发
///   消息的 `from_role`（用户消息唤醒 → User），不能拿 `caller_role()` 当门闩；
///   状态槽 key 也用 `agent_id`（`caller_id_or_system()` 在 User 唤醒态会落到
///   user_id 上，取不到槽）。
/// - `ctx.trigger_message_id()` 是本次 run 的入口消息（双路并行时互不串线），
///   缺失时由 `AgentRuntimeInfo::reply_anchor` 兜底扫通路槽（跳过反射内部占位）——
///   这条 lane 扫描兜底只留给原路径（`caller_role() == Agent`），User / System
///   唤醒态没有 trigger 就返回 None，不得去扫别的 run 的在飞消息。
///
/// 判据落在状态模块单一实现，这里只负责取参数与前置校验。
pub(crate) fn auto_reply_to_id(ctx: &RequestContext, explicit: Option<&str>) -> Option<String> {
    if explicit.is_some() {
        return explicit.map(|s| s.to_string());
    }
    // 门闩认本次 run 的执行者（唤醒态 caller_role() 是触发消息的 from_role，会挡死用户唤醒）
    let agent_id = ctx.agent_id().filter(|s| !s.trim().is_empty())?;
    // system 哨兵不是真实 Agent，没有运行态槽可读
    if common::constants::message::is_system_sender(agent_id) {
        return None;
    }
    let info = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().get(agent_id)?;
    let trigger = ctx.trigger_message_id().map(String::as_str);
    // 双路并行不串线：无 trigger 时只有原路径（caller_role() == Agent）才扫 lane
    if trigger.is_some() || ctx.caller_role() == common::enums::MessageRole::Agent {
        info.reply_anchor(trigger)
    } else {
        None
    }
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

    /// 唤醒态 ctx：`caller_type` 取自触发消息的 from_role（用户消息唤醒 → User）。
    fn wake_ctx(agent_id: &str, caller_type: CallerType, trigger: Option<&str>) -> RequestContext {
        let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").expect("lazy pool");
        let mut builder = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
            .to_builder()
            .caller_type(caller_type)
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

    /// 用户消息唤醒态（caller_type=User）：门闩认 run 执行者 agent_id，不是 caller_role
    /// —— trigger 必须被挂成回复锚点（改前为 None）。
    #[tokio::test]
    async fn auto_reply_attaches_trigger_for_user_message_wakeup() {
        let mgr = AgentRuntimeStateManager::global();
        let id = "__auto_reply_user_wake";
        mgr.remove(id);
        mgr.enter_reflex(id, None, None);

        let ctx = wake_ctx(id, CallerType::User, Some("msg-user-trigger"));
        assert_eq!(
            auto_reply_to_id(&ctx, None).as_deref(),
            Some("msg-user-trigger")
        );
        mgr.remove(id);
    }

    /// System 唤醒态同理：caller_type=System 也要能挂 trigger。
    #[tokio::test]
    async fn auto_reply_attaches_trigger_for_system_caller_wakeup() {
        let mgr = AgentRuntimeStateManager::global();
        let id = "__auto_reply_system_wake";
        mgr.remove(id);
        mgr.enter_reflex(id, None, None);

        let ctx = wake_ctx(id, CallerType::System, Some("msg-system-trigger"));
        assert_eq!(
            auto_reply_to_id(&ctx, None).as_deref(),
            Some("msg-system-trigger")
        );
        mgr.remove(id);
    }

    /// 不串线反例：非 Agent caller 且无 trigger 时不得扫 lane ——
    /// 运行态槽里即使有在飞消息（那是别的 run 的），也必须返回 None。
    #[tokio::test]
    async fn auto_reply_non_agent_caller_without_trigger_never_scans_lanes() {
        let mgr = AgentRuntimeStateManager::global();
        let id = "__auto_reply_no_lane_scan";
        mgr.remove(id);
        mgr.enter_reflex(id, None, None);
        assert!(mgr.try_set_busy_in(id, AgentRuntimeMode::Reflex, "msg-other-run", None, None));

        for caller_type in [CallerType::User, CallerType::System] {
            let ctx = wake_ctx(id, caller_type, None);
            assert_eq!(
                auto_reply_to_id(&ctx, None),
                None,
                "无 trigger 的非 Agent caller 不得扫 lane（{caller_type:?}）"
            );
        }
        mgr.remove(id);
    }
}
