//! Agent ID 存在性守卫：派活 / 发消息三类入口的共用前置校验
//!
//! ## 为什么要有这个模块
//!
//! 三个入口（`create_task` / `send_task_assignment_message` /
//! `send_message_to_agent`）原先对 `agent_id` 只做「非空」判断，**零存在性校验**。
//! 一旦调用方传错 ID（实务中真实发生过：24 位 ID 少写一个前导零写成 23 位），
//! 失败会推迟到很远的地方才暴露，而且形态各异：
//!
//! - 建任务**成功**了，但派单消息投递失败（`status=4`），接收方从未被唤醒；
//! - 任务卡在「只有承接人 XXX 可以提交验收」，而那个 ID 根本不存在 ⇒ 单子死结；
//! - 调用方 Agent 收到的是「消息投递失败」这类**下游症状**，看不到「ID 写错了」
//!   这个根因，于是它无法自我纠正。
//!
//! 所以本模块的职责只有一句话：**把「agent 不存在」这个事实前移到入口**，
//! 让调用方在动手之前就看见它，并且不留下任何实体。
//!
//! ## 边界（克制清单）
//!
//! - ❌ 不做前缀 / 模糊 / 相似度匹配，不列候选、不猜。
//! - ❌ 不做「唯一命中就自动采用并回写正确 ID」——那是静默改写调用方输入，
//!   会把「派错人」变成一个新的、更隐蔽的静默失败。
//! - ❌ 不把「长度 / 字符集」当独立门禁。长度只作为错误文案里的提示语出现，
//!   绝不拦合法 ID（见 `describe_id`）。
//! - ✅ 查得到就原样放行，不改任何既有成功路径的返回形状。

use crate::pkg::RequestContext;
use crate::service::domain::hr::domain as hr_domain;
use common::enums::AgentStatus;
use common::error::Result;

/// 合法 Agent ID 的完整长度（UUIDv7 去横线的十六进制形态）。
///
/// 只用于错误文案里「你传了几位、应该是几位」的对照，**不作为门禁**：
/// 判断存在性的是数据库查询，不是这个数字。
pub(crate) const AGENT_ID_FULL_LEN: usize = 24;

/// 拒绝原因（为什么这个 agent_id 不能收活）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentReject {
    /// 查不到：ID 写错、或该 Agent 已被删除（`status=Deleted` 在 DAO 层即不可见）
    NotFound,
    /// 存在但不可派活：已离职（`status=Offboarded`）
    Offboarded,
}

/// 纯判据：给定「按 ID 查出来的状态」决定是放行还是拒绝。
///
/// 拆成纯函数是为了能被单测独立覆盖——它不碰数据库，注入缺陷时会直接转红。
///
/// ## A5 裁定（软删 / 离职各是拒是放）
///
/// | 状态 | 处置 | 理由 |
/// |---|---|---|
/// | `Deleted` | 拒，文案报「**不存在**」 | DAO 的 `find_by_id` 带 `status <> 0`，软删 Agent 在查询层就不可见 ⇒ 落到 `None` 分支。语义上「已删除」与「查无此人」对调用方是同一件事：这个 ID 现在指不到任何可派活的主体，区分只会增加噪音。 |
/// | `Offboarded` | 拒，文案必须报「**已离职，不可派活**」 | 与「不存在」是两件事。若混为一谈，人会以为 ID 又写错了、反复核对位数，反而更难排查。 |
/// | `PendingOffboard` | **放行** | 「交接中」的权威语义是「停止接受新业务，在途业务跑完为止」。派单入口若也拦，会打断正在交接的活；「接不接新活」的判定归路由侧（`resolve_agent` 只挑 `Onboarded`），入口不该越权替它决定。 |
/// | 其余（`Incubating` / `Interviewing` / `PendingOnboard` / `Onboarded`） | 放行 | 维持改动前的行为。本单只堵「ID 不存在」这一个洞，不顺手动状态机准入。 |
pub(crate) fn reject_reason(status: Option<AgentStatus>) -> Option<AgentReject> {
    match status {
        None => Some(AgentReject::NotFound),
        Some(AgentStatus::Offboarded) => Some(AgentReject::Offboarded),
        Some(_) => None,
    }
}

/// 错误文案里回显的 ID 观测信息：原文 + 位数 + 是否等于标准长度。
///
/// 三个字段都是**观测**不是判定：`len` 与预期不符时只写进提示语，
/// 让调用方 Agent 自己数位数、自己去 `list_agents` 核对。
pub(crate) fn describe_id(agent_id: &str) -> (String, usize, bool) {
    let len = agent_id.chars().count();
    (agent_id.to_string(), len, len == AGENT_ID_FULL_LEN)
}

/// 把拒绝原因渲染成面向调用方 Agent 的错误。
///
/// 文案三要素（缺一不可）：① `agent 不存在` / `已离职` 的明确语义
/// ② 回显调用方传入的**原文 ID**（原样，不 trim 不截断，便于人眼数位数）
/// ③ 一句下一步指引（用 `list_agents` 取全量名册核对）。
pub(crate) fn reject_error(reason: AgentReject, agent_id: &str) -> common::error::Error {
    let (raw, len, is_full_len) = describe_id(agent_id);
    match reason {
        AgentReject::NotFound => {
            // 长度不符时把「几位 vs 几点」摆在明面上——这正是本案 23 位漏零的形态。
            let hint = if is_full_len {
                format!("该 ID 长度 {len} 位，格式看起来完整，但仍查不到对应 Agent")
            } else {
                format!(
                    "注意：你传入的 ID 是 {len} 位，而合法 Agent ID 应为 {AGENT_ID_FULL_LEN} 位（常见错法是少写一个前导零）"
                )
            };
            let mut field = common::error::ErrorField::new();
            field.insert("agent_id".to_string(), serde_json::json!(raw));
            field.insert("agent_id_len".to_string(), serde_json::json!(len));
            field.insert(
                "agent_id_expected_len".to_string(),
                serde_json::json!(AGENT_ID_FULL_LEN),
            );
            field.insert("lookup".to_string(), serde_json::json!("not_found"));
            common::error::Error::new(
                common::error::ErrorCode::ResourceNotFound,
                format!(
                    "agent 不存在：{raw}。{hint}。请用 list_agents 取全量名册核对完整 ID 后重试；不要自行补零或猜测 ID。"
                ),
            )
            .with_field(field)
        }
        AgentReject::Offboarded => {
            let mut field = common::error::ErrorField::new();
            field.insert("agent_id".to_string(), serde_json::json!(raw));
            field.insert("lookup".to_string(), serde_json::json!("offboarded"));
            field.insert("agent_status".to_string(), serde_json::json!("Offboarded"));
            common::error::Error::new(
                common::error::ErrorCode::ResourceNotFound,
                format!(
                    "agent 不存在（该 Agent 已离职，不可派活）：{raw}。已离职 Agent 不再接收新任务，请用 list_agents 选择在役 Agent 后重试。"
                ),
            )
            .with_field(field)
        }
    }
}

/// 入口守卫：确认 `agent_id` 指向一个**可接收派活**的 Agent，否则立即返回错误。
///
/// 本函数**只读**：不建任务、不发消息、不落任何实体、不改任何状态。
/// 失败即 `Err`，调用方据此直接 return，天然满足「拒绝时不产生实体」。
///
/// `ctx` 用 `&RequestContext` 是为了让 handler 保留所有权继续往下走；
/// 内部按需 `clone()` 传进 DAL（`RequestContext` 本身就是 clone-cheap 的句柄）。
pub(crate) async fn ensure_assignable_agent(ctx: &RequestContext, agent_id: &str) -> Result<()> {
    // 空白 ID 属于「参数没填」，交回各入口既有校验（它们报 InvalidRequest），
    // 本函数不抢这个判定，避免同一个错误出现两套文案。
    if agent_id.trim().is_empty() {
        return Ok(());
    }

    // 只查实体本身，不加载工具 / 技能 / 统计——存在性判断不需要它们，
    // 少一次装配就少一次在派单热路径上多查几表的机会。
    let agent = hr_domain()
        .agent_manage()
        .get_agent(
            ctx.clone(),
            agent_id,
            crate::service::dal::agent::AgentFetchOptions::default(),
        )
        .await?;

    match reject_reason(agent.as_ref().map(|a| a.po.status)) {
        Some(reason) => Err(reject_error(reason, agent_id)),
        None => Ok(()),
    }
}

/// 错误码选型说明（三处入口共用，避免各写一遍理由）：
///
/// 选 `ResourceNotFound`（`resource_not_found` / HTTP 404）而不是 `InvalidRequest`：
/// 请求本身形状是合法的（字段齐、类型对），错的是**它指向的那个实体不存在**——
/// 这是「引用了不存在的资源」的教科书语义。调用方看到 404 + `lookup: not_found`
/// 能立刻与「参数格式不对」（400 `invalid_request`）区分开，不会去反复改字段名。
///
/// 本模块用 `Error::new(..).with_field(..)` 而非 `bail_err!`：需要带结构化 field，
/// 而 `bail_err!` 的 field 分支收的是 `ErrorField` 实例，形态更繁。
fn _code_rationale() {}
#[cfg(test)]
#[path = "agent_guard_tests.rs"]
mod tests;
