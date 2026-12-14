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
mod tests {
    use super::*;

    // ==================== 判据：reject_reason ====================

    #[test]
    fn missing_agent_is_rejected_as_not_found() {
        // A1/A2/A3 的判据内核：查不到 ⇒ 必拒
        assert_eq!(reject_reason(None), Some(AgentReject::NotFound));
    }

    #[test]
    fn offboarded_agent_is_rejected_with_distinct_reason() {
        // A5 前半：已离职 ⇒ 拒，且原因与「不存在」必须不同（文案要能区分）
        assert_eq!(
            reject_reason(Some(AgentStatus::Offboarded)),
            Some(AgentReject::Offboarded)
        );
        assert_ne!(
            reject_reason(Some(AgentStatus::Offboarded)),
            reject_reason(None),
            "「已离职」与「不存在」必须可区分，否则人会把离职当成 ID 写错"
        );
    }

    #[test]
    fn onboarded_agent_passes() {
        // A4 判据内核：合法在役 Agent ⇒ 放行（零回归）
        assert_eq!(reject_reason(Some(AgentStatus::Onboarded)), None);
    }

    #[test]
    fn pending_offboard_passes_to_let_handover_finish() {
        // 「交接中」放行：入口不越权替路由侧判定「接不接新活」
        assert_eq!(reject_reason(Some(AgentStatus::PendingOffboard)), None);
    }

    #[test]
    fn other_lifecycle_states_are_unchanged() {
        // 维持改动前行为：本单只堵「ID 不存在」，不顺手动状态机准入
        for status in [
            AgentStatus::Incubating,
            AgentStatus::Interviewing,
            AgentStatus::PendingOnboard,
        ] {
            assert_eq!(
                reject_reason(Some(status)),
                None,
                "{status:?} 不在本单范围内，必须维持原有放行行为"
            );
        }
    }

    // ==================== 判据：describe_id ====================

    #[test]
    fn describe_id_counts_chars_not_bytes() {
        // 位数提示必须按字符数算，不能按字节数（否则一旦混入任何非 ASCII 就会误报）
        let (raw, len, is_full) = describe_id("00000006ab00ddc91e30eac");
        assert_eq!(
            raw, "00000006ab00ddc91e30eac",
            "必须原样回显，不 trim 不截断"
        );
        assert_eq!(len, 23);
        assert!(!is_full, "23 位不是合法长度，提示语要能点出来");
    }

    #[test]
    fn describe_id_accepts_full_length() {
        let (_, len, is_full) = describe_id("000000006ab00ddc91e30eac");
        assert_eq!(len, AGENT_ID_FULL_LEN);
        assert!(is_full);
    }

    // ==================== 判据：错误文案 ====================

    #[test]
    fn not_found_error_states_agent_missing_and_echoes_raw_id() {
        let bad = "00000006ab00ddc91e30eac"; // 23 位，少一个前导零
        let err = reject_error(AgentReject::NotFound, bad);
        let msg = err.to_string();

        assert!(
            msg.contains("agent 不存在"),
            "必须给出明确语义，实际: {msg}"
        );
        assert!(
            msg.contains(bad),
            "必须原样回显调用方传入的 ID，实际: {msg}"
        );
        assert!(msg.contains("list_agents"), "必须给下一步指引，实际: {msg}");
        assert!(
            msg.contains("23 位") && msg.contains("24 位"),
            "长度不符时要把「几位 vs 几位」摆明，实际: {msg}"
        );
        assert_eq!(
            err.code(),
            "resource_not_found",
            "错误码必须是 resource_not_found（引用不存在的实体），不是 invalid_request"
        );
    }

    #[test]
    fn full_length_but_missing_id_does_not_claim_zero_padding_hint() {
        // 反例防误伤：长度对但查不到时，不能瞎说「你少了前导零」
        let err = reject_error(AgentReject::NotFound, "000000006ab00ddc91e30eac");
        let msg = err.to_string();
        assert!(msg.contains("agent 不存在"), "实际: {msg}");
        assert!(
            !msg.contains("少写一个前导零"),
            "长度已对时不该给「补零」这种误导性提示，实际: {msg}"
        );
    }

    #[test]
    fn offboarded_error_is_distinguishable_from_not_found() {
        let id = "000000006ab00ddc91e30eac";
        let offboarded = reject_error(AgentReject::Offboarded, id).to_string();
        let not_found = reject_error(AgentReject::NotFound, id).to_string();

        assert!(offboarded.contains("已离职"), "实际: {offboarded}");
        assert!(
            offboarded.contains(id),
            "必须回显原文 ID，实际: {offboarded}"
        );
        assert!(
            offboarded.contains("list_agents"),
            "必须给指引，实际: {offboarded}"
        );
        assert_ne!(
            offboarded, not_found,
            "两类拒绝的文案必须不同，混在一起会让人以为 ID 又写错了"
        );
    }

    // ==================== 真库集成：ensure_assignable_agent ====================
    //
    // 上面那些纯函数用例只证明「判据表写对了」。这一段拿真 SQLite 跑一遍
    // 守卫本体，证明三件事：①不存在的 ID 真的被拒 ②合法 ID 真的放行
    // ③软删的 Agent 在查询层就查不到（落到 None 分支）。

    use crate::models::agent::{Agent, AgentPo};
    use sqlx::SqlitePool;

    /// 初始化 HR Domain 依赖链（dao → dal → domain），顺序照 `hr::agent_test`。
    /// 少了任一环，`hr_domain()` 会拿到未初始化的单例。
    fn init_guard_test_env(pool: SqlitePool) -> RequestContext {
        use crate::service::{dal, dao};

        dao::memory::init();
        dao::ontology::init();
        dao::agent::init();
        dao::tool::init();
        dao::skill::init();
        dao::tool_call::init();
        dao::model_provider::init();
        dao::cortex::init();
        dao::organization::init();
        dao::organization_link::init();
        dao::organization_pairing::init();
        dao::federation_contract::init();

        dal::agent::init();
        dal::tool::init();
        dal::skill::init();
        dal::model_provider::init();
        dal::organization::init();
        dal::ontology::init();

        crate::service::domain::hr::init();

        crate::pkg::request_context_test_support::new_test_ctx("admin", pool)
    }

    fn sample_agent(name: &str) -> Agent {
        Agent::from_po(AgentPo::new(
            name.to_string(),
            vec!["worker".to_string()],
            "guard test agent".to_string(),
            vec!["coding".to_string()],
            "guard test agent".to_string(),
            "provider-id-1".to_string(),
            "admin".to_string(),
        ))
    }

    /// A1/A2/A3 的共同内核，在真库上验证：**不存在的 ID ⇒ 必拒**。
    #[sqlx::test]
    async fn rejects_agent_id_that_does_not_exist(pool: SqlitePool) {
        let ctx = init_guard_test_env(pool);

        // 形态照抄本案现场：24 位 ID 少写一个前导零 → 23 位
        let bad_id = "00000006ab00ddc91e30eac";
        let err = ensure_assignable_agent(&ctx, bad_id)
            .await
            .expect_err("不存在的 agent_id 必须被拒");

        let msg = err.to_string();
        assert!(msg.contains("agent 不存在"), "实际: {msg}");
        assert!(msg.contains(bad_id), "必须原样回显传入的 ID，实际: {msg}");
        assert_eq!(err.code(), "resource_not_found");
    }

    /// A4 判据内核：合法在役 Agent ⇒ 放行（零回归）。
    #[sqlx::test]
    async fn accepts_existing_onboarded_agent(pool: SqlitePool) {
        let ctx = init_guard_test_env(pool);

        let agent = sample_agent("GuardOkAgent");
        let real_id = agent.id().to_string();
        crate::service::domain::hr::domain()
            .agent_manage()
            .create_agent(ctx.clone(), &agent)
            .await
            .expect("建测试 Agent");

        ensure_assignable_agent(&ctx, &real_id)
            .await
            .expect("存在的 Agent 必须放行");
    }

    /// A5 反证：软删（Deleted）的 Agent 在 DAO 的 `status <> 0` 下不可见，
    /// 因此落到 `None` ⇒ 报「不存在」而不是「已离职」。
    #[sqlx::test]
    async fn soft_deleted_agent_is_invisible_and_reported_as_not_found(pool: SqlitePool) {
        let ctx = init_guard_test_env(pool);

        let agent = sample_agent("GuardDeletedAgent");
        let real_id = agent.id().to_string();
        let domain = crate::service::domain::hr::domain();
        domain
            .agent_manage()
            .create_agent(ctx.clone(), &agent)
            .await
            .expect("建测试 Agent");

        // DAO 层就过滤掉 status=0，这里直接用 SQL 把它置为 Deleted
        sqlx::query("UPDATE agents SET status = 0 WHERE id = ?")
            .bind(&real_id)
            .execute(ctx.db_pool())
            .await
            .expect("软删测试 Agent");

        // 读侧已不可见 ⇒ 与「查无此人」同一条路
        let found = domain
            .agent_manage()
            .get_agent(
                ctx.clone(),
                &real_id,
                crate::service::dal::agent::AgentFetchOptions::default(),
            )
            .await
            .expect("查询本身不该报错");
        assert!(found.is_none(), "软删 Agent 必须对读侧不可见");

        let err = ensure_assignable_agent(&ctx, &real_id)
            .await
            .expect_err("软删 Agent 必须被拒");
        assert!(
            err.to_string().contains("agent 不存在") && !err.to_string().contains("已离职"),
            "软删应报「不存在」（它已查不到），不该报「已离职」，实际: {err}"
        );
    }

    /// 空白 ID 不归本守卫管：交回各入口既有校验，避免同一错误两套文案。
    #[sqlx::test]
    async fn blank_id_is_left_to_caller_validation(pool: SqlitePool) {
        let ctx = init_guard_test_env(pool);
        ensure_assignable_agent(&ctx, "   ")
            .await
            .expect("空白 ID 由入口的『不能为空』校验负责，守卫直接放行");
    }
}
