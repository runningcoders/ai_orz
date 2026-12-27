//! Handler: 发送任务分配消息（神经工具）

use crate::pkg::RequestContext;
use crate::service::domain::message::{self, SendTaskAssignmentCommand};
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{SendTaskAssignmentMessageParams, SendTaskAssignmentMessageResponse};
use common::error::Result;

/// 发送任务分配消息
///
/// Agent 通过此工具给其他 Agent 分配任务。
/// 消息发送后立即返回，接收 Agent 在下一轮 awaken 中收到任务分配通知。
///
/// tags：`messaging`（消息能力面的通用归属）+ `project_management`（派单是项目
/// 协作动作，`install_tool_pack("project_management")` 要能整包拿到它，否则
/// 项目管理技能教 Agent「用 send_task_assignment_message 派活」时会指向一个
/// 只在 messaging 包里出现的工具）。`neural` 由宏参数给出，保证出生可达。
#[register_handler_tool(
    id = "send_task_assignment_message",
    name = "Assign Task via Message",
    description = "Send a structured task assignment message (task_id, task_title, optional task_description) to another agent. Returns immediately with the message_id; the receiving agent picks up the assignment at its next awakening. Omitted project_id inherits the current call context automatically; pass it only to target a different project. Use send_message_to_agent for plain conversation. Context check before sending: whenever project_id / task_id is clearly determinable — explicitly present in the message text or arguments, directly inherited from the current call context for an instruction, reply, or follow-up about that same task or project, or an unambiguous sole candidate referred to as 'this task' / 'this project' — fill it in proactively; when it is vague, only mentioned in passing, or merely a guess, do not pass a guessed value. Deliverable hard gate for every assigned task (both artifacts: create_text_artifact with project_id + task_id): BEFORE coding, produce a 《任务级设计方案》 artifact (tags=[\"task_design\"]): current-state survey with file:line → change list → verification → non-goals & risks — one page, table, with file:line; BEFORE mark_done, produce a 《任务级执行报告》 artifact (tags=[\"task_report\"]): key results / key outputs (artifact IDs) / deviations from the design. On acceptance the owner must get_task(id, with_artifacts=true) and verify both artifacts are attached to the task_id — missing either ⇒ reject_task directly (name the missing one), do not enter technical review.",
    params = "common::api::SendTaskAssignmentMessageParams",
    neural,
    tags = "messaging,project_management"
)]
#[generate_http_handler]
pub async fn send_task_assignment_message(
    ctx: RequestContext,
    params: SendTaskAssignmentMessageParams,
) -> Result<SendTaskAssignmentMessageResponse> {
    // 发送方 = 消息的发送者本人：后台唤醒场景 ctx 的 caller_type 是 System，
    // 但执行者是被唤醒的 Agent（项目 / 任务 owner Agent），见 message_sender_id /
    // message_sender_role（from_id 落 Agent 时 from_role 必须同为 Agent，避免
    // 「Agent ID + System 角色」的错位记录）
    // 【存在性前置】to_agent_id 必须指向一个真实可派活的 Agent。
    //
    // 没有这一步时，错号会一路走到投递域：消息落成 status=4（Failed）、重试
    // 8 次后静默丢弃，而**接收方从未被唤醒**——调用方看到的只是「发失败了」，
    // 看不到「ID 写错了」这个根因，也就无法自我纠正。
    // 注意这里是「根本不入队」，不是「入队后投递失败」，两者对调用方完全不同。
    crate::handlers::agent_guard::ensure_assignable_agent(&ctx, &params.to_agent_id).await?;

    let from_id = ctx.message_sender_id();
    let from_role = ctx.message_sender_role();
    // 先克隆再借用：cmd 持有 &str，若直接借 ctx 会与下方 move ctx 冲突
    let trigger_message_id = ctx.trigger_message_id().cloned().unwrap_or_default();
    // 所属用户 = 本轮正在服务的用户（工具凭据 / 交付终点），与派发者正交：
    // 派发者是上面的 `from_id`（Agent 或用户），二者不能互相推导。
    let root_user_id = ctx.user_id().cloned().unwrap_or_default();

    let cmd = SendTaskAssignmentCommand {
        task_id: &params.task_id,
        task_title: &params.task_title,
        task_description: params.task_description.as_deref(),
        from_id: &from_id,
        from_role,
        to_agent_id: &params.to_agent_id,
        root_user_id: &root_user_id,
        // 写路径归一化：默认会话哨兵折叠回 None（落库仍为 NULL），见
        // `common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID`；
        // 空串视同未填，由投递域从 ctx 继承当前项目上下文。
        project_id: common::constants::message::normalize_project_id(params.project_id.as_deref())
            .filter(|s| !s.trim().is_empty()),
        // 派单是本轮入口消息的衍生消息，挂回原链而不是另起新链
        reply_to_id: (!trigger_message_id.is_empty()).then_some(trigger_message_id.as_str()),
    };

    let message = message::domain()
        .delivery()
        .send_task_assignment(ctx, cmd)
        .await?;

    Ok(SendTaskAssignmentMessageResponse {
        message_id: message.po.id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::api::SendTaskAssignmentMessageParams;

    fn init_full_service() {
        // 配置单例必须最先就位：`src/config.rs::get()` 是 `OnceLock::unwrap`，
        // 任何走到它（如依赖注入 / 超时预算）的代码路径都会在未初始化时 panic。
        let _ = crate::config::init();
        // handler 层的 `log_info!` / 工具留痕会走 ToolCallLogger 单例；
        // 测试里给它一个临时目录即可（不写业务数据）。
        let dir = std::env::temp_dir().join(format!(
            "ai_orz_handler_test_{}_{}",
            std::process::id(),
            module_path!().replace("::", "_")
        ));
        std::fs::create_dir_all(&dir).ok();
        crate::pkg::tool_tracing::logger::ToolCallLogger::init(dir);
        crate::service::init();
    }

    fn test_ctx(pool: sqlx::SqlitePool) -> RequestContext {
        crate::pkg::request_context_test_support::new_test_ctx("user-1", pool)
    }

    fn params_for(to_agent_id: &str) -> SendTaskAssignmentMessageParams {
        SendTaskAssignmentMessageParams {
            task_id: "task-x".to_string(),
            task_title: "guard-test".to_string(),
            task_description: None,
            to_agent_id: to_agent_id.to_string(),
            project_id: None,
        }
    }

    async fn message_count(ctx: RequestContext) -> usize {
        message::domain()
            .management()
            .query(ctx, Default::default())
            .await
            .expect("消息列表")
            .len()
    }

    /// A2 判据：to_agent_id 指向不存在的 Agent ⇒ 报错，且**零新增消息**。
    ///
    /// 关键区别：契约要求「根本不入队」，不是「入队后投递失败（status=4）」。
    /// 后者会让调用方看到「发送失败」这个下游症状，而看不到根因。
    #[sqlx::test]
    async fn rejects_missing_agent_without_queueing(pool: sqlx::SqlitePool) {
        init_full_service();
        let ctx = test_ctx(pool);

        let before = message_count(ctx.clone()).await;

        let err = send_task_assignment_message(ctx.clone(), params_for("00000006ab00ddc91e30eac"))
            .await
            .expect_err("不存在的 to_agent_id 必须被拒");
        let msg = err.to_string();
        assert!(msg.contains("agent 不存在"), "实际: {msg}");
        assert!(
            msg.contains("00000006ab00ddc91e30eac"),
            "必须原样回显传入的 ID，实际: {msg}"
        );

        assert_eq!(
            before,
            message_count(ctx).await,
            "拒绝时必须零新增消息（不能落一条 status=4 的失败记录）"
        );
    }
}
