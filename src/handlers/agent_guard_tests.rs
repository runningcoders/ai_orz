//! tests 单元测试（拆分自 agent_guard.rs）
//!
//! 文件瘦身：原 440 行 → 170 行，测试体 271 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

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
