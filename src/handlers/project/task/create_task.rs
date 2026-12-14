//! Handler: POST /api/v1/tasks - Create a new task

use super::response;
use crate::models::events::TaskDispatchedEvent;
use crate::pkg::RequestContext;
use crate::pkg::aop;
use crate::service::domain::project::domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{CreateTaskRequest, CreateTaskResponse};
use common::enums::AssigneeType;
use common::error::{Result, bail_err};

/// Create a new task
#[register_handler_tool(
    id = "create_task",
    name = "Create Task",
    description = "Create a task with a required title and assignee_id, plus optional description, priority, tags, project_id, due date, and dependency task IDs; assignee_type defaults to Agent and root_user_id to the current user. dependencies holds the prerequisite task IDs forming the DAG: whenever this task depends on other tasks, their IDs MUST be listed, or the task will be treated as startable immediately and executed out of order. Returns the full task detail. When assigned to an agent, a task-assignment notification is sent automatically only after all prerequisite tasks are completed; otherwise it is dispatched as soon as the last prerequisite finishes.",
    params = "common::api::CreateTaskRequest",
    tags = "project_management"
)]
#[generate_http_handler]
pub async fn create_task(
    ctx: RequestContext,
    params: CreateTaskRequest,
) -> Result<CreateTaskResponse> {
    let current_user_id = ctx.uid();
    let assignee_type = params.assignee_type.unwrap_or(AssigneeType::Agent);
    if current_user_id.is_empty() {
        bail_err!(InvalidRequest, "当前请求缺少用户上下文");
    }
    if params.title.trim().is_empty() {
        bail_err!(InvalidRequest, "task title 不能为空");
    }
    if params.assignee_id.trim().is_empty() {
        bail_err!(InvalidRequest, "assignee_id 不能为空");
    }

    // 【存在性前置】assignee 是 Agent 时必须真查得到这个 Agent，否则一律不建任务。
    //
    // 为什么必须放在这里（而不是等投递失败再报）：任务行已落库、派单消息投递
    // 失败（status=4）之后，接收方从未被唤醒，调用方只看到「消息发不出去」这个
    // 下游症状；更糟的是任务会卡在「只有承接人 XXX 可以提交验收」而那个 ID
    // 根本不存在 ⇒ 单子死结、只能按废弃归档。见 `crate::handlers::agent_guard`。
    //
    // assignee_type=User 时不查 Agent 表：这条路径的承接人是自然人账号，
    // 拿 agent_id 去比对既无意义也会误伤（用户 ID 与 Agent ID 是两套命名空间）。
    if assignee_type == AssigneeType::Agent {
        crate::handlers::agent_guard::ensure_assignable_agent(&ctx, &params.assignee_id).await?;
    }

    // 归属用户是**身份**不是参数：任务落库的 `root_user_id` 会经派单消息一路传给
    // 被唤醒的 Agent，成为它的 `ctx.user_id`（工具凭据 / 用户画像的唯一来源）。
    // 允许调用方指定他人，等于开了一条「用 A 的凭据跑 B 的工具调用」的越权链。
    let root_user_id = resolve_root_user_id(&current_user_id, params.root_user_id.as_deref())?;

    let ctx = ctx
        .to_builder()
        .try_project_id(params.project_id.as_deref())
        .build();

    let assignee_id = params.assignee_id.clone();
    let task_description = params.description.clone();

    let task = domain()
        .task_manage()
        .create_with_options(
            ctx.clone(),
            params.title.clone(),
            task_description.clone().unwrap_or_default(),
            params.priority.unwrap_or_default(),
            params.tags.unwrap_or_default(),
            root_user_id,
            assignee_type,
            assignee_id.clone(),
            params.project_id.clone(),
            params.due_at,
            params.dependencies.unwrap_or_default(),
            current_user_id.clone(),
            params.acceptance_criteria.clone().unwrap_or_default(),
        )
        .await?;

    // 【依赖就绪才派发】DAG 判定统一收敛在 project domain。前置未完成时**不落**
    // 派单消息：省掉"发了又被唤醒门闩拦下"的空转，真正唤醒由 `TaskEventConsumer`
    // 在最后一个前置变 `Completed` 时补发（见 `dispatch_ready_successors`）。
    // 前置全部已就绪（含创建时就已完成）则立即派发。
    //
    // ⚠️ 仅在项目内才走这道门：补发依赖 `TaskStatusChanged` 事件里的 project_id，
    // 游离任务没有项目、无法可靠补发，只能维持"直接派发"（交给唤醒门闩判定）。
    // 查询失败时同样 fail-open 直接派发 —— 漏派会造一个没人再来唤醒的静默死任务。
    if assignee_type == AssigneeType::Agent {
        let should_dispatch = if params.project_id.is_none() {
            true
        } else {
            match domain()
                .task_manage()
                .classify_dependencies(ctx.clone(), &task.po.get_dependencies())
                .await
            {
                Ok(readiness) if readiness.all_ready() => true,
                Ok(readiness) => {
                    if !readiness.stale.is_empty() {
                        // 前置被撤销 / 归档 ⇒ 永远等不到完成，需人工介入
                        log_warn!(
                            &ctx,
                            "create_task",
                            task_id = %task.id(),
                            stale = ?readiness.stale,
                            "前置依赖已失效（撤销/归档），任务不会自动派发，需人工处理"
                        );
                    } else {
                        log_info!(
                            &ctx,
                            "create_task",
                            task_id = %task.id(),
                            pending = ?readiness.pending,
                            "前置依赖未就绪，暂不派发，待前置全部完成后自动补发"
                        );
                    }
                    false
                }
                Err(e) => {
                    log_warn!(
                        &ctx,
                        "create_task",
                        task_id = %task.id(),
                        error = ?e,
                        "依赖就绪度查询失败，降级为直接派发，由唤醒门闩二次判定"
                    );
                    true
                }
            }
        };

        if should_dispatch {
            // 【动作先行、消息后发】任务行已落库，这里只发布「派发」动作事件；
            // TaskAssignment 的消息类型、收件人、链锚点由 TaskDispatchConsumer 单点收口。
            // ⚠️ 该消费者是 Sync 内联执行：publish 返回时消息已落库，事件不进内存队列，
            // 因此不存在「任务已存在但重启后事件丢失」的静默死任务窗口。
            //
            // 身份三分解（不再做「用户身份中继」）：
            // - 派发者 = `initiator_agent_id`（本轮被唤醒的 Agent）；用户从管理面直接
            //   建任务时它为空，消费者退回以 `root_user_id`（用户本人）为派发者；
            // - 接收者 = `assignee_id`；
            // - 所属用户 = `root_user_id`，落消息行独立列，供工具凭据与用户画像使用。
            aop::publish(
                &ctx,
                TaskDispatchedEvent::new(
                    task.id(),
                    &task.po.title,
                    task_description.as_deref().unwrap_or_default(),
                    params.project_id.as_deref(),
                    &assignee_id,
                    &task.po.root_user_id,
                    &task.po.initiator_agent_id,
                    &task.po.trigger_message_id,
                ),
            )
            .await;
        }
    }

    Ok(response::to_detail(&task))
}

/// 解析任务的归属用户：缺省取当前用户，显式指定时**必须**是当前用户本人
///
/// 为什么不允许指定他人：任务归属会随派单消息落 `MessagePo.root_user_id`，
/// 消费侧据它还原被唤醒 Agent 的 `ctx.user_id`（工具凭据、用户画像、`AI_ORZ_USER_ID`
/// 的唯一来源）。放开就等于让调用方借用别人的身份凭据。
fn resolve_root_user_id(current_user_id: &str, requested: Option<&str>) -> Result<String> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uid) if uid != current_user_id => bail_err!(
            InvalidRequest,
            "root_user_id 只能是当前用户（{}），不能指定他人",
            current_user_id
        ),
        Some(uid) => Ok(uid.to_string()),
        None => Ok(current_user_id.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_current_user() {
        assert_eq!(
            resolve_root_user_id("user-1", None).expect("缺省归属当前用户"),
            "user-1"
        );
    }

    #[test]
    fn accepts_explicit_self() {
        // 前端会显式回传当前用户（历史习惯），不能因此被拦
        assert_eq!(
            resolve_root_user_id("user-1", Some("user-1")).expect("本人可显式指定"),
            "user-1"
        );
        // 空串视同缺省
        assert_eq!(
            resolve_root_user_id("user-1", Some("  ")).expect("空串按缺省处理"),
            "user-1"
        );
    }

    /// 全套 service 初始化（`main` 用的同一入口），保证 handler 依赖的单例就位。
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

    fn params_for(assignee_id: &str) -> CreateTaskRequest {
        CreateTaskRequest {
            title: "guard-test".to_string(),
            description: None,
            priority: None,
            tags: None,
            root_user_id: None,
            assignee_type: None,
            assignee_id: assignee_id.to_string(),
            project_id: None,
            due_at: None,
            dependencies: None,
            acceptance_criteria: None,
        }
    }

    /// A1 判据：assignee_id 指向不存在的 Agent ⇒ 报错，且**库中零新增任务**。
    ///
    /// 「零新增」是这条用例的重点：契约要求是「不建任务」，
    /// 不是「建了再删」——后者会留下 id 空洞与事件残影。
    #[sqlx::test]
    async fn rejects_missing_assignee_without_persisting(pool: sqlx::SqlitePool) {
        init_full_service();
        let ctx = test_ctx(pool);

        let before = domain()
            .task_manage()
            .query(ctx.clone(), Default::default())
            .await
            .expect("改动前任务计数")
            .total;

        // 形态照抄本案现场：24 位 ID 少写一个前导零 → 23 位
        let err = create_task(ctx.clone(), params_for("00000006ab00ddc91e30eac"))
            .await
            .expect_err("不存在的 assignee_id 必须被拒");
        let msg = err.to_string();
        assert!(msg.contains("agent 不存在"), "实际: {msg}");
        assert!(
            msg.contains("00000006ab00ddc91e30eac"),
            "必须原样回显传入的 ID，实际: {msg}"
        );
        assert_eq!(err.code(), "resource_not_found");

        let after = domain()
            .task_manage()
            .query(ctx, Default::default())
            .await
            .expect("改动后任务计数")
            .total;
        assert_eq!(before, after, "拒绝时必须零新增任务（不是建了再删）");
    }

    /// A4 反例防误伤：assignee_type=User 时不走 Agent 校验，
    /// 不能因为「用户 ID 不是 Agent」就把合法的用户指派拦下来。
    #[sqlx::test]
    async fn user_assignee_skips_agent_guard(pool: sqlx::SqlitePool) {
        init_full_service();
        let ctx = test_ctx(pool);

        let mut params = params_for("BKL52KLBU3KZJYFK");
        params.assignee_type = Some(AssigneeType::User);

        let task = create_task(ctx, params)
            .await
            .expect("用户指派不得被 Agent 校验误伤");
        // 返回体里的 assignee_type 是 i32（见 `response::to_detail`），0 = User
        assert_eq!(task.assignee_type, AssigneeType::User as i32);
    }

    #[test]
    fn rejects_other_user() {
        let err =
            resolve_root_user_id("user-1", Some("user-2")).expect_err("不得把任务归属到他人名下");
        assert!(
            err.to_string().contains("不能指定他人"),
            "错误信息须点明不能指定他人，实际: {err}"
        );
    }
}
