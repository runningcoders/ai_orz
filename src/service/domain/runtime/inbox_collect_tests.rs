//! `inbox::collect` 循环分批的 DB 级回归测试
//!
//! 覆盖：一次唤醒处理 > 一批（10 条）的待处理消息、预算跨批累加、
//! 已判定 ID 排除、Pending 状态过滤、同上下文过滤。
//! 判定走 `brain=None` 的 fail-open 路径（全部放行并写缓存），
//! 因此本文件专注分批机制本身，不涉及小脑脚本。

use super::*;
use crate::models::file::FileMeta;
use crate::service::domain::runtime::inbox_relevance::InboxJudgeContext;
use sqlx::SqlitePool;

fn init(pool: SqlitePool) -> crate::pkg::RequestContext {
    let _ = crate::config::init();
    crate::service::dao::init_all();
    crate::service::dal::init_all();
    crate::service::dal::user::init();
    crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
}

fn anchor(id: &str) -> InboxAnchor {
    InboxAnchor {
        agent_id: "test-agent".to_string(),
        from_id: "test-user".to_string(),
        from_role: MessageRole::User,
        project_id: None,
        task_id: None,
        root_id: None,
        thread_id: None,
        message_type: MessageType::Text,
        created_at: 1000,
        id: id.to_string(),
        content: "帮我看一下登录页为什么打不开".to_string(),
        organization_id: None,
    }
}

fn make_msg(
    id: &str,
    created_at: i64,
    content: &str,
    project_id: Option<&str>,
    status: MessageStatus,
) -> Message {
    let mut msg = Message::new_with_context(
        id.to_string(),
        project_id.map(str::to_string),
        None,
        "test-user".to_string(),
        "test-agent".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "test-user".to_string(),
    );
    msg.po.created_at = created_at;
    msg.po.updated_at = created_at;
    msg.po.status = status;
    msg
}

fn judge_ctx(agent_id: &str) -> InboxJudgeContext {
    InboxJudgeContext {
        agent_id: agent_id.to_string(),
        agent_name: "test-agent".to_string(),
        scene: "Awaken".to_string(),
        situation: Vec::new(),
        trace_sink: None,
    }
}

async fn save(ctx: &crate::pkg::RequestContext, msg: &Message) {
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), msg)
        .await
        .expect("save message");
}

/// 把候选消息挂到锚点所在的那条链上（v2：无 task 时同上下文 = 同链 + 同 project）
fn chained(mut msg: Message, anchor: &InboxAnchor) -> Message {
    msg.po.root_id = Some(chain_root(anchor));
    msg
}

/// 把候选消息挂到指定的另一条链（用于「异链」反例）
fn rooted(mut msg: Message, root_id: &str) -> Message {
    msg.po.root_id = Some(root_id.to_string());
    msg
}
/// 25 条 Pending 跨 3 批（10 + 10 + 5）全部处理，不留到下一条唤醒
#[sqlx::test]
async fn collect_processes_all_batches(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    for i in 0..25 {
        save(
            &ctx,
            &chained(
                make_msg(
                    &format!("{tag}-m{i:02}"),
                    1001 + i as i64,
                    "补充内容",
                    None,
                    MessageStatus::Pending,
                ),
                &a,
            ),
        )
        .await;
    }

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        None,
        None,
    )
    .await
    .expect("collect");

    assert_eq!(outcome.injected.len(), 25, "25 条应跨 3 批全部吸收");
    assert_eq!(outcome.judged.len(), 25, "每条候选都只判定一次");
    assert_eq!(outcome.injected.first().unwrap().id, format!("{tag}-m00"));
    assert_eq!(outcome.injected.last().unwrap().id, format!("{tag}-m24"));
}

/// token 预算按批判断：一批内判定相关的消息全收（允许突破），
/// 批末发现预算用尽即停止拉新批，不会再把后续候选白判一遍
#[sqlx::test]
async fn collect_budget_accumulates_across_batches(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    // 每条正文 40 个 ASCII 字符 ⇒ estimate_tokens = 10
    let content = "x".repeat(40);
    for i in 0..25 {
        save(
            &ctx,
            &chained(
                make_msg(
                    &format!("{tag}-m{i:02}"),
                    1001 + i as i64,
                    &content,
                    None,
                    MessageStatus::Pending,
                ),
                &a,
            ),
        )
        .await;
    }

    // 预算 120 token：第 1 批 10 条（100）未触顶继续；第 2 批整批 10 条
    // （累计 200）突破预算后停拉，不再取第三批
    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        Some(120),
        None,
    )
    .await
    .expect("collect");

    assert_eq!(
        outcome.injected.len(),
        20,
        "两批判定相关的消息全部注入，批次内不按条截断"
    );
    assert_eq!(
        outcome.used_tokens, 200,
        "实际用量含突破部分，供外部扣减到 0"
    );
    assert_eq!(
        outcome.judged.len(),
        20,
        "两批各 10 条都已判定；预算触顶后不再拉第三批"
    );
}

/// 传入的 `judged_ids` 在首批 SQL 就被排除，不会重复判定/占位
#[sqlx::test]
async fn collect_excludes_judged_ids(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    for i in 0..15 {
        save(
            &ctx,
            &chained(
                make_msg(
                    &format!("{tag}-m{i:02}"),
                    1001 + i as i64,
                    "补充内容",
                    None,
                    MessageStatus::Pending,
                ),
                &a,
            ),
        )
        .await;
    }
    let pre_judged: BTreeSet<String> = (0..10).map(|i| format!("{tag}-m{i:02}")).collect();

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &pre_judged,
        &judge_ctx(&a.agent_id),
        None,
        None,
        None,
    )
    .await
    .expect("collect");

    assert_eq!(outcome.injected.len(), 5, "前 10 条已判定，只吸收后 5 条");
    assert_eq!(outcome.judged.len(), 5, "judged 只含本轮新判定的候选");
}

/// 每批都强制 `status = Pending` 与 v2 同上下文过滤：
/// 同链 + 同 project 收；同 project 但异链拒；同链但异 project 拒；Processed 拒
#[sqlx::test]
async fn collect_filters_status_and_context(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let mut a = anchor(&format!("anchor-{tag}"));
    // A-1 档：有 project、无 task ⇒ 同链 + 同 project
    a.project_id = Some("p-ctx".to_string());
    a.root_id = None; // root 缺省 ⇒ chain_root = a.id（锚点自身为链根）
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    for i in 0..3 {
        save(
            &ctx,
            &chained(
                make_msg(
                    &format!("{tag}-m{i:02}"),
                    1001 + i as i64,
                    "补充内容",
                    Some("p-ctx"),
                    MessageStatus::Pending,
                ),
                &a,
            ),
        )
        .await;
    }
    save(
        &ctx,
        &chained(
            make_msg(
                &format!("{tag}-done"),
                1010,
                "补充内容",
                Some("p-ctx"),
                MessageStatus::Processed,
            ),
            &a,
        ),
    )
    .await;
    // 同 project 但异链（root 指向别人）⇒ 拒
    save(
        &ctx,
        &rooted(
            make_msg(
                &format!("{tag}-other-chain"),
                1011,
                "补充内容",
                Some("p-ctx"),
                MessageStatus::Pending,
            ),
            "someone-else-chain",
        ),
    )
    .await;
    // 同链但异 project ⇒ 拒
    save(
        &ctx,
        &chained(
            make_msg(
                &format!("{tag}-other-project"),
                1012,
                "补充内容",
                Some("other-project"),
                MessageStatus::Pending,
            ),
            &a,
        ),
    )
    .await;

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        None,
        None,
    )
    .await
    .expect("collect");

    assert_eq!(
        outcome.injected.len(),
        3,
        "只有 Pending + 同链 + 同 project 的 3 条进"
    );
    assert_eq!(outcome.judged.len(), 3, "被过滤的候选不参与判定");
}

/// A-3 档：无 project 无 task ⇒ 同链 **且候选无 project**（带 project 的拒）
#[sqlx::test]
async fn collect_no_context_requires_same_chain_and_no_project(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    // 同链 + 无 project ⇒ 收
    save(
        &ctx,
        &chained(
            make_msg(
                &format!("{tag}-none"),
                1001,
                "补充内容",
                None,
                MessageStatus::Pending,
            ),
            &a,
        ),
    )
    .await;
    // 同链 + 有 project ⇒ 拒（project 是群隔离维度：A-3 也只收无 project 的）
    save(
        &ctx,
        &chained(
            make_msg(
                &format!("{tag}-p1"),
                1002,
                "补充内容",
                Some("p-any"),
                MessageStatus::Pending,
            ),
            &a,
        ),
    )
    .await;
    // 异链（无 project）⇒ 拒
    save(
        &ctx,
        &rooted(
            make_msg(
                &format!("{tag}-other-chain"),
                1003,
                "补充内容",
                None,
                MessageStatus::Pending,
            ),
            "other-root",
        ),
    )
    .await;

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        None,
        None,
    )
    .await
    .expect("collect");

    assert_eq!(
        outcome.injected.len(),
        1,
        "只收同链且无 project 的那一条：同链带 project 拒、异链拒"
    );
    assert_eq!(outcome.judged.len(), 1, "被 SQL 粗筛过滤掉的不参与判定");
}

/// SQL 粗筛的 `file_type IS NULL` 守卫：带附件的候选不进 SQL 结果，
/// 既不注入也不被记入 judged（否则会白占一批 10 条的扫描窗口被判一次）。
#[sqlx::test]
async fn collect_sql_filters_out_attachment_candidates(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    // 同链 + 同源 + Text + 无 project（其它条件全满足），唯一不合规项是 file_type
    let mut attachment_msg = chained(
        make_msg(
            &format!("{tag}-img"),
            1001,
            "看这张图",
            None,
            MessageStatus::Pending,
        ),
        &a,
    );
    attachment_msg.po.file_type = Some(common::enums::FileType::Image);
    save(&ctx, &attachment_msg).await;

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        None,
        None,
    )
    .await
    .expect("collect");

    assert!(
        outcome.injected.is_empty(),
        "带附件的候选不得注入（accepts 的 file_type.is_none() 兜住）"
    );
    assert!(
        outcome.judged.is_empty(),
        "带附件的候选不应进入判定：SQL 侧 file_type_is_null 缺了就会在这里变红"
    );
}
/// 带协议附件的 Mixed 消息与 Text 锚点同上下文时应被收集，且携带附件引用
#[sqlx::test]
async fn collect_carries_attachment_refs_from_mixed_messages(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    let mut mixed = chained(
        make_msg(
            &format!("{tag}-mixed"),
            1001,
            "再看 [这张图](attachment:att-1)",
            None,
            MessageStatus::Pending,
        ),
        &a,
    );
    mixed.po.message_type = MessageType::Mixed;
    save(&ctx, &mixed).await;

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        None,
        None,
    )
    .await
    .expect("collect");

    assert_eq!(outcome.injected.len(), 1);
    assert_eq!(
        outcome.injected[0].attachment_ids,
        vec!["att-1".to_string()]
    );
}

/// 非整除预算 + 批次边界：预算 120、每条 11 token，第一批 110 未触顶，
/// 第二批整批注入后累计 220 触顶 ⇒ 停拉，不会刷完 25 条。
#[sqlx::test]
async fn collect_stops_at_batch_boundary_when_budget_exceeded(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    // 44 个 ASCII 字符 ⇒ estimate_tokens = 11；120/11 非整除，余 10。
    let content = "x".repeat(44);
    for i in 0..25 {
        save(
            &ctx,
            &chained(
                make_msg(
                    &format!("{tag}-m{i:02}"),
                    1001 + i as i64,
                    &content,
                    None,
                    MessageStatus::Pending,
                ),
                &a,
            ),
        )
        .await;
    }

    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        Some(120),
        None,
    )
    .await
    .expect("collect");

    // 第一批 10 条（110）未触顶；第二批整批 10 条注入后累计 220 触顶 ⇒ 停。
    assert_eq!(
        outcome.injected.len(),
        20,
        "批次内不逐条截断，两批相关的消息全部注入"
    );
    assert_eq!(
        outcome.used_tokens, 220,
        "返回本次实际用量（含突破部分），供外部扣减到 0"
    );
    assert_eq!(
        outcome.judged.len(),
        20,
        "预算触顶后不得继续拉库判完所有候选"
    );
}

/// 剩余预算语义：模拟 poll_front 已用掉 110，外部把剩余 10 传进来；
/// collect 只认传入的剩余值，本批判定相关的消息仍整批注入（阈值突破），
/// `used_tokens` 返回本次实际用量（55，而非累计 165），外部扣减后剩余归零。
#[sqlx::test]
async fn collect_honours_reduced_remaining_budget_from_earlier_poll(pool: SqlitePool) {
    let ctx = init(pool);
    let tag = uuid::Uuid::now_v7().to_string();
    let a = anchor(&format!("anchor-{tag}"));
    let cursor = InboxCursor {
        created_at: a.created_at,
        id: a.id.clone(),
    };
    let content = "x".repeat(44);
    for i in 0..5 {
        save(
            &ctx,
            &chained(
                make_msg(
                    &format!("{tag}-m{i:02}"),
                    1001 + i as i64,
                    &content,
                    None,
                    MessageStatus::Pending,
                ),
                &a,
            ),
        )
        .await;
    }

    // 外部总账已用 110、总预算 120 ⇒ 本次传入剩余 10。
    let outcome = collect(
        &ctx,
        &a,
        &cursor,
        &BTreeSet::new(),
        &judge_ctx(&a.agent_id),
        None,
        Some(10),
        None,
    )
    .await
    .expect("collect");

    assert_eq!(
        outcome.injected.len(),
        5,
        "单批允许突破剩余预算，已判定的消息不能白判"
    );
    assert_eq!(
        outcome.used_tokens, 55,
        "返回本次实际用量（5×11），不是累计用量（165）"
    );
}
