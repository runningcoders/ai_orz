//! Handler: 语音通话的两条控制路由（拨号 / 挂断）
//!
//! | 方法 | 路径 | 干什么 |
//! |---|---|---|
//! | `POST` | `/api/v1/voice/call/start` | 在 Reflex 项目下开一个**通话任务**并绑进反射会话 |
//! | `POST` | `/api/v1/voice/call/end`   | 退出反射模式（挂断），**不改任务状态** |
//!
//! # 「通话模式」不是新概念
//!
//! AMan 2026-12-13 拍板：「通话模式就是 reflex 项目下的一个新任务」。所以这里
//! **不新建项目、不新建模式枚举、不新建会话类型**——只是把 reflex 既有能力
//! （`ensure_reflex_project` 幂等复用项目 + `enter_reflex_impl` 显式成对绑上下文）
//! 按「一次通话 = 一个任务」组装起来。
//!
//! 顺带白拿的好处：reflex 项目被 `scheduler` 的停滞巡检豁免（`scheduler.rs:642`），
//! 通话任务不会因为「长时间没动」被催办。
//!
//! # 为什么 start 分两步（先建任务，再绑会话）
//!
//! `enter_reflex_impl` 在「已在 Reflex + 显式不同任务」时返回
//! [`RuntimeModeOutcome::SwitchRequired`] 并且**不做任何状态变更**。要把这层冲突语义
//! 完整保留，就必须在拨号失败时能退回去，所以把「建任务」和「绑会话」拆开：
//!
//! ```text
//! start_voice_call  → 建通话任务（失败则什么都没有发生）
//! enter_reflex      → 绑会话（冲突则原样返回，状态位/会话绑定零变更）
//! ```
//!
//! # 冲突时的孤儿任务
//!
//! 唯一副作用发生在**第二步失败**时：第一步已经把任务建出来了。这时不取消它，
//! 项目任务列表里就会挂着一条从未通话成功的「语音通话 …」冒充记录，事后无从分辨。
//! 所以两个失败分支都显式取消该任务（`TaskDal::cancel`，软删成 `Cancelled` 留痕），
//! **不会静默删除**：任务 ID 仍然可查，只是状态是「已取消」。
//!
//! 这么做之后真正该恒定的东西是恒定的：**会话绑定与运行模式状态位零变更**
//! （`enter_reflex_impl` 在冲突分支提前返回，压根没走到翻状态位那一步）。
//!
//! # 挂断为什么不改任务状态
//!
//! 挂断 ≠ 活干完。用户说完话挂电话，任务里的活可能才刚开始（旁路大脑还要接着干）。
//! 自动把任务置 `Completed` 会跳过项目 Owner 的验收，等于替别人宣布「这活做完了」。
//! 所以 `/call/end` 只做两件事：退出反射模式 + 日志留痕（`voice_call_end`）。
//!
//! # 挂断有两个入口，语义同一份
//!
//! - HTTP `POST /voice/call/end` → [`end_call`]；
//! - 通话 WS 断开 → `call_session.rs` 的 `on_closed`（WS 是通话的连接本体，断了就该收尾）。
//!
//! 两者都走同一条 `domain().exit_reflex(...)`（`mode.rs::exit_reflex_impl`，幂等：第二次
//! `changed=false`、`stopped=false`，不重复入队退出复盘），都**不改任务状态**。
//! 前端一炸 / 网络断没发 `/call/end` 时，`on_closed` 兜住 reflex，不会留下「永远专注模式 +
//! 再拨号永远 409」的死局。
//!
//! # 拨号撞 409 时的可判别信息（不自愈）
//!
//! `SwitchRequired` 的 409 响应除既有 `kind=switch_required` + `conflict` 外，还带两个
//! **现算的判别量**（不落库、不加状态位）：
//!
//! - `stale_call`：当前 reflex 绑定的任务是一通**语音通话**、且该通话已无在途 WS
//!   （`OrganismHost` 没有对应槽位 / 槽位 voice_id 对不上）⇒ `true`，说明是残留 reflex，
//!   走一次幂等的 `/voice/call/end` 即可恢复；`false` ⇒ 确有一通在途通话。
//! - `inflight_voice_id`：当前在途通话的 voice_id（无在途则为 `null`）。
//!
//! 为什么不自动清掉残留再重拨：`SwitchRequired` 是 `enter_reflex_impl` 「不静默重绑、
//! 先退出再重进」的唯一判据点；拨号自动 exit 等于在用户不知情时关掉一个专注会话，
//! 且 `/call/start` 返回 → WS 握手之间 `current_voice_slot` 恒为 `None`，并发双击拨号
//! 会把「刚拨号、WS 还没连上」误判成死通话。

use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain;
use crate::service::domain::runtime::mode::RuntimeModeOutcome;
use axum::Extension;
use axum::Json;
use common::api::ApiResponse;
use common::error::{Error, ErrorCode, ErrorField, Result};
use serde::{Deserialize, Serialize};

/// 拨号请求体（与 `AsrRequest` 同口径：`agent_id` 由入口层显式校验）
#[derive(Debug, Clone, Deserialize)]
pub struct CallStartRequest {
    /// **通话对象 Agent**（这通电话打给谁）。必填，但**故意不靠 serde 拒绝**。
    ///
    /// 与 `AsrRequest::agent_id` 同一理由：`ctx.agent_id` 在 HTTP 路径上恒为 `None`
    /// （`RequestContext::from_headers` 不读任何 agent 维度头部），"打给谁"在入口处
    /// 没有第二个来源。用 `Option` + 业务层显式报错，保证缺字段的错误形状与本仓
    /// `kind_error` 一致（判别值在 `field.extra["kind"]`）。
    #[serde(default)]
    pub agent_id: Option<String>,
    /// 通话任务标题（可选）。留空则自动生成 `语音通话 YYYY-MM-DD HH:MM`。
    #[serde(default)]
    pub title: Option<String>,
}

/// 拨号响应体
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallStartResponse {
    /// 本次通话的标识 —— **就是通话任务的 ID**（一次通话 = 一个任务）
    ///
    /// 单独给一个字段而不是让前端拿 `task_id` 当 call_id：两者当前同值，但
    /// 「通话标识」与「任务标识」是两层语义，将来若通话需要独立生命周期，
    /// 前端不用改字段。
    pub call_id: String,
    /// Reflex 项目 ID（同一 (用户, Agent) 恒定复用）
    pub project_id: String,
    /// 本次通话的任务 ID（每次拨号都是新的）
    pub task_id: String,
}

/// 挂断请求体
#[derive(Debug, Clone, Deserialize)]
pub struct CallEndRequest {
    /// 通话对象 Agent（必填，同 [`CallStartRequest::agent_id`]）
    #[serde(default)]
    pub agent_id: Option<String>,
}

/// 挂断响应体
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallEndResponse {
    pub agent_id: String,
    /// 挂断后的实际模式（正常情况下是 `standard`；已是标准态则幂等返回 `standard`）
    pub mode: String,
    /// 挂断前该会话绑定的项目 ID（**仅供前端关闭对应面板**，服务端不再引用）
    pub project_id: Option<String>,
    /// 挂断前该会话绑定的任务 ID
    ///
    /// ⚠️ 只读回显，**任务状态不因挂断而改变**（理由见模块文档末节）。
    pub task_id: Option<String>,
}

/// 构造带 `kind` 判别字段的错误（与 `asr::kind_error` 同形，形状一致才能用一条规则分诊）
fn kind_error(kind: &str, message: String) -> Error {
    let mut field = ErrorField::new();
    field.insert(
        "kind".to_string(),
        serde_json::Value::String(kind.to_string()),
    );
    Error::new(ErrorCode::InvalidRequest, message).with_field(field)
}

/// 从请求体取 Agent ID（必填，缺失/空串/纯空白一律报 `missing_agent_id`）
fn resolve_agent_id(raw: Option<&str>) -> Result<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            kind_error(
                "missing_agent_id",
                "agent_id 必填：它指明这通电话打给哪个 Agent（HTTP 路径上没有第二来源，服务端不猜）"
                    .to_string(),
            )
        })
}

/// 把 `SwitchRequired` 原样包成 409 冲突错误
///
/// # 为什么不返回 `200 + switch_required 字段`
///
/// 拨号**没有成功**：会话没绑上、没有通话上下文可用。返 200 会让前端必须"先看
/// 字段再判成败"，与既有的 `enter_reflex` handler（`hr/agent/enter_reflex.rs`
/// 走 `200 + switch_required` DTO）不同——那条是幂等切换接口，本端点是"新开一通
/// 电话"，语义更接近「资源冲突」。用 409 让「成败」由状态码承载。
///
/// 但**结构不重造**：`bound/target` 两对 id 直接复用
/// [`ReflexSwitchConflict::to_dto`]（判据源唯一，不在这里拼第二份）。
/// 拨号撞冲突时附带的**现算判别量**（不落库、不引入新状态位）
///
/// 见模块文档「拨号撞 409 时的可判别信息」：`stale_call=true` 表示绑定的是一通已经没有
/// 在途 WS 的语音通话（残留 reflex），调用方据此可与「真有一通在途通话」区分开。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConflictDiagnostics {
    /// 绑定的任务是不是**语音通话**任务（描述锚判据，见 `is_voice_call_task`）
    bound_is_call: bool,
    /// 当前在途通话的 voice_id（`OrganismHost` 当前槽位；无在途 / 槽位已作废为 `None`）
    inflight_voice_id: Option<String>,
    /// 绑定的是一通已无在途会话的语音通话（判据见 [`stale_call_reflex`]）
    stale_call: bool,
}

/// 「reflex 绑的是一通死通话」判据：**绑定的是语音通话任务** 且 **没有在途槽位对上它**
///
/// `inflight_voice_id` 取 `OrganismHost::current_voice_slot` 的 voice_id，但排除已 retired
/// 的槽位（被顶替的旧槽位不再算「在途」，见 `VoiceEarState::install`）。
/// 非通话任务（普通专注会话）恒 `false`——不误判。
pub(super) fn stale_call_reflex(
    bound_is_call: bool,
    bound_task_id: Option<&str>,
    inflight_voice_id: Option<&str>,
) -> bool {
    if !bound_is_call {
        return false;
    }
    inflight_voice_id != bound_task_id
}

/// 读当前在途通话的 voice_id（`OrganismHost` 当前槽位且未 retired）
fn inflight_voice_id(agent_id: &str) -> Option<String> {
    crate::service::domain::runtime::soma_business::OrganismHost::global()
        .current_voice_slot(agent_id)
        .filter(|slot| !slot.is_retired())
        .map(|slot| slot.voice_id().to_string())
}

/// 算冲突时的判别量（只读两次：任务行 + 在途槽位）
async fn conflict_diagnostics(
    ctx: &RequestContext,
    agent_id: &str,
    conflict: &crate::service::domain::runtime::mode::ReflexSwitchConflict,
) -> ConflictDiagnostics {
    let bound_task_id = conflict.bound_task_id.as_deref();
    let bound_is_call = match bound_task_id {
        Some(task_id) => crate::service::dal::task::dal()
            .find_by_id(ctx.clone(), task_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|task| crate::service::domain::runtime::is_voice_call_task(&task)),
        None => false,
    };
    let inflight = inflight_voice_id(agent_id);
    let stale_call = stale_call_reflex(bound_is_call, bound_task_id, inflight.as_deref());
    ConflictDiagnostics {
        bound_is_call,
        inflight_voice_id: inflight,
        stale_call,
    }
}

fn switch_conflict_error(
    conflict: &crate::service::domain::runtime::mode::ReflexSwitchConflict,
    diagnostics: &ConflictDiagnostics,
) -> Error {
    let mut field = ErrorField::new();
    field.insert(
        "kind".to_string(),
        serde_json::Value::String("switch_required".to_string()),
    );
    field.insert(
        "conflict".to_string(),
        serde_json::to_value(conflict.to_dto()).unwrap_or(serde_json::Value::Null),
    );
    field.insert(
        "stale_call".to_string(),
        serde_json::Value::Bool(diagnostics.stale_call),
    );
    field.insert(
        "inflight_voice_id".to_string(),
        match &diagnostics.inflight_voice_id {
            Some(id) => serde_json::Value::String(id.clone()),
            None => serde_json::Value::Null,
        },
    );
    field.insert(
        "bound_is_call".to_string(),
        serde_json::Value::Bool(diagnostics.bound_is_call),
    );
    let message = if diagnostics.stale_call {
        "该 Agent 正在专注中：当前绑定的是一通已结束（没有在途 WS）的语音通话，\
         先退出再拨号（或直接 POST /api/v1/voice/call/end，幂等）；本次拨号没有做任何会话变更"
            .to_string()
    } else {
        "该 Agent 正在专注中，先退出再拨号：本次拨号没有做任何会话变更".to_string()
    };
    Error::new(ErrorCode::Conflict, message).with_field(field)
}

/// 取消这一步已经建出来的通话任务（失败分支的补偿）
///
/// 用 `TaskDal::cancel` 而不是直接改 status：它同时清理向量索引，且是仓内
/// 「取消任务」的唯一入口（口径一致）。**软删除**——任务行留痕可查。
async fn cancel_call_task(ctx: &RequestContext, agent_id: &str, task_id: &str) {
    let modified_by = ctx.user_id().map(String::as_str).unwrap_or(agent_id);
    match crate::service::dal::task::dal()
        .cancel(ctx.clone(), task_id, modified_by)
        .await
    {
        Ok(()) => log_warn!(
            ctx,
            "voice_call_rollback",
            agent_id = %agent_id,
            task_id = %task_id,
            "拨号未成功：已取消刚建的通话任务（避免孤儿任务冒充一次通话）"
        ),
        Err(error) => log_warn!(
            ctx,
            "voice_call_rollback_failed",
            agent_id = %agent_id,
            task_id = %task_id,
            err = %error,
            "拨号未成功且通话任务取消失败：该任务会以 Pending 留在项目里，需人工清理"
        ),
    }
}

/// 拨号核心逻辑（可测薄壳，不依赖 HTTP）
///
/// # 三步，顺序不可换
///
/// 1. `start_voice_call` —— 在 Reflex 项目下建**本次通话**的任务；
/// 2. `enter_reflex` —— 显式成对传 `(project_id, task_id)` 绑进反射会话；
/// 3. 失败补偿 —— 冲突/错误时取消第 1 步建的任务。
///
/// **不许**只传 `project_id` 不传 `task_id`：`enter_reflex_impl` 里
/// `explicit_reflex_context` 会把半绑定当"未指定"处理，于是它去
/// `bind_reflex_context` **再建一个宿主任务** —— 一次拨号两条任务（C4-3 就是守这个）。
pub async fn start_call(
    ctx: &RequestContext,
    agent_id: &str,
    title: &str,
) -> Result<CallStartResponse> {
    let runtime = domain();

    // 1. 建通话任务（内部复用 Reflex 项目，幂等）
    let context = runtime
        .start_voice_call(ctx.clone(), agent_id, title)
        .await?;

    // 2. 绑会话：显式成对传，两个 id 都来自上面同一个 `ReflexContext`
    let explicit_title = {
        let trimmed = title.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let outcome = runtime
        .enter_reflex(
            ctx.clone(),
            agent_id,
            Some(&context.project_id),
            Some(&context.task_id),
            explicit_title,
        )
        .await;

    match outcome {
        Ok(RuntimeModeOutcome::SwitchRequired(conflict)) => {
            // 冲突：会话绑定与状态位**零变更**（`enter_reflex_impl` 提前返回，
            // 没翻状态位、没动宿主）。只剩第 1 步那个任务要收拾。
            cancel_call_task(ctx, agent_id, &context.task_id).await;
            // 判别量现算（只读）：绑定的任务是不是语音通话 + 有没有在途 WS。不自愈（理由见模块文档）
            let diagnostics = conflict_diagnostics(ctx, agent_id, &conflict).await;
            log_info!(
                ctx,
                "voice_call_start_conflict",
                agent_id = %agent_id,
                bound_task_id = ?conflict.bound_task_id,
                bound_is_call = diagnostics.bound_is_call,
                stale_call = diagnostics.stale_call,
                inflight_voice_id = ?diagnostics.inflight_voice_id,
                "拨号撞 switch_required：会话绑定与状态位零变更；stale_call=true 表示绑定的是一通已无在途 WS 的通话"
            );
            Err(switch_conflict_error(&conflict, &diagnostics))
        }
        Ok(outcome) => {
            log_info!(
                ctx,
                "voice_call_start",
                agent_id = %agent_id,
                project_id = %context.project_id,
                task_id = %context.task_id,
                mode = %outcome.mode().as_str(),
                "拨号成功：通话任务已建、反射会话已绑定"
            );
            Ok(CallStartResponse {
                call_id: context.task_id.clone(),
                project_id: context.project_id,
                task_id: context.task_id,
            })
        }
        Err(error) => {
            // 绑会话失败（如 Agent 不存在）：任务已建，同样要收拾，否则孤儿任务
            cancel_call_task(ctx, agent_id, &context.task_id).await;
            Err(error)
        }
    }
}

/// 挂断核心逻辑（可测薄壳）
///
/// **只退出反射模式 + 留痕**：不自动改任务状态（挂断 ≠ 活干完，且不该绕过
/// 项目 Owner 的验收）。
pub async fn end_call(ctx: &RequestContext, agent_id: &str) -> Result<CallEndResponse> {
    // 先取绑定：`ReflexHost::stop` 会清掉它，之后就取不到了（只用于回显）
    let binding =
        crate::service::domain::runtime::soma_business::ReflexHost::global().context(agent_id);

    let outcome = domain().exit_reflex(ctx.clone(), agent_id).await?;
    let mode = outcome.mode();

    log_info!(
        ctx,
        "voice_call_end",
        agent_id = %agent_id,
        mode = %mode.as_str(),
        changed = matches!(outcome, RuntimeModeOutcome::Exited),
        project_id = ?binding.as_ref().map(|b| b.project_id.clone()),
        task_id = ?binding.as_ref().map(|b| b.task_id.clone()),
        "通话结束：反射会话已停机；任务状态**未改**（挂断 ≠ 活干完）"
    );

    Ok(CallEndResponse {
        agent_id: agent_id.to_string(),
        mode: mode.as_str().to_string(),
        project_id: binding.as_ref().map(|b| b.project_id.clone()),
        task_id: binding.as_ref().map(|b| b.task_id.clone()),
    })
}

/// axum handler: `POST /api/v1/voice/call/start`
pub async fn call_start_handler(
    Extension(ctx): Extension<RequestContext>,
    Json(params): Json<CallStartRequest>,
) -> Result<Json<ApiResponse<CallStartResponse>>> {
    let agent_id = resolve_agent_id(params.agent_id.as_deref())?;
    let response = start_call(&ctx, &agent_id, params.title.as_deref().unwrap_or("")).await?;
    Ok(Json(ApiResponse::success(response)))
}

/// axum handler: `POST /api/v1/voice/call/end`
pub async fn call_end_handler(
    Extension(ctx): Extension<RequestContext>,
    Json(params): Json<CallEndRequest>,
) -> Result<Json<ApiResponse<CallEndResponse>>> {
    let agent_id = resolve_agent_id(params.agent_id.as_deref())?;
    let response = end_call(&ctx, &agent_id).await?;
    Ok(Json(ApiResponse::success(response)))
}
