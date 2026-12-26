//! tests 单元测试（拆分自 graph_runtime.rs）
//!
//! 文件瘦身：原 610 行 → 382 行，测试体 229 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use crate::service::domain::runtime::inbox::InboxAnchor;
use common::enums::{MessageRole, MessageType};

fn anchor() -> InboxAnchor {
    InboxAnchor {
        agent_id: "agent-1".to_string(),
        from_id: "sender-1".to_string(),
        from_role: MessageRole::User,
        project_id: None,
        task_id: None,
        root_id: None,
        thread_id: None,
        message_type: MessageType::Text,
        created_at: 1000,
        id: "msg-anchor".to_string(),
        content: "帮我看一下登录页".to_string(),
        organization_id: None,
    }
}

fn injected(id: &str, created_at: i64, content: &str) -> InjectedMessage {
    InjectedMessage {
        id: id.to_string(),
        created_at,
        content: content.to_string(),
        attachment_ids: Vec::new(),
    }
}

fn runtime(budget: Option<usize>) -> (Arc<GraphRuntime>, Arc<Mutex<InboxState>>) {
    let mut state = InboxState::new(anchor());
    state.set_remaining_inbox_tokens(budget);
    let inbox = Arc::new(Mutex::new(state));
    (
        Arc::new(GraphRuntime::new(
            Arc::clone(&inbox),
            RoundCollected::shared(),
        )),
        inbox,
    )
}

#[test]
fn record_judged_spends_shared_budget() {
    let (runtime, inbox) = runtime(Some(120));
    runtime
        .inbox_record_judged(&["m1".to_string(), "m2".to_string()], 45)
        .expect("record");
    // 先释放 state 的锁再调用 runtime 方法：`inbox_absorptions` 会再取同一把
    // Mutex，持锁调用会自死锁（std Mutex 不可重入）。
    {
        let state = inbox.lock().expect("lock");
        assert_eq!(state.remaining_inbox_tokens(), Some(75));
        assert_eq!(state.judged_ids().len(), 2);
    }
    assert_eq!(runtime.inbox_absorptions().expect("absorptions"), 0);
}

#[test]
fn revision_path_keeps_batch_for_intent_node() {
    let (runtime, inbox) = runtime(Some(100));
    runtime
        .inbox_advance_revision(vec![injected("m1", 1001, "改一下按钮颜色")])
        .expect("advance");
    assert_eq!(runtime.inbox_absorptions().expect("absorptions"), 1);
    let batch = runtime.inbox_take_revision().expect("revision");
    assert_eq!(batch.len(), 1);
    assert!(
        runtime.inbox_take_revision().is_none(),
        "取走后不再重复修订"
    );
    assert!(runtime.inbox_absorbed_attachment_ids().is_empty());
    assert_eq!(inbox.lock().expect("lock").cursor().id, "m1");
}

#[test]
fn round_advance_does_not_pollute_pending_turn() {
    let (runtime, _) = runtime(None);
    runtime
        .inbox_advance_round(&[injected("m1", 1001, "补充一句")])
        .expect("advance");
    let (resume, pending) = runtime.inbox_take_resume_append_and_pending();
    assert_eq!(
        (resume, pending.len()),
        (false, 0),
        "轮级尾插不进 pending_turn"
    );
    assert_eq!(runtime.inbox_absorptions().expect("absorptions"), 1);
    assert_eq!(runtime.inbox_injected_ids(), vec!["m1".to_string()]);
}

#[test]
fn supplement_on_exit_marks_resume_append() {
    let (runtime, _) = runtime(None);
    runtime
        .inbox_advance_supplement(vec![injected("m2", 1002, "再改一处")], true)
        .expect("advance");
    let (resume, pending) = runtime.inbox_take_resume_append_and_pending();
    assert!(resume);
    assert_eq!(pending, vec!["（补充输入 #1）\n再改一处".to_string()]);
    let (resume_again, pending_again) = runtime.inbox_take_resume_append_and_pending();
    assert!(!resume_again, "读取即清空");
    assert!(pending_again.is_empty());
}

#[test]
fn collected_records_and_hands_off_in_order() {
    let (runtime, _) = runtime(None);
    let resource = |id: &str| ProducedResource {
        scheme: "attachment",
        id: id.to_string(),
        name: format!("{id}.png"),
    };
    runtime.record_resources(vec![resource("att_1")]);
    runtime.record_resources(vec![resource("att_2")]);

    let handed_off = runtime.take_collected();
    assert_eq!(handed_off.resources.len(), 2, "跨周期写入累加");
    assert_eq!(handed_off.resources[0].id, "att_1");
    assert_eq!(handed_off.resources[1].id, "att_2", "移交保持产出顺序");
}

#[test]
fn compaction_slot_writes_then_reads_snapshot() {
    let (runtime, _) = runtime(None);
    assert!(runtime.compaction_slot().summary.is_none());
    runtime.set_compaction_slot(super::CompactionSlot {
        summary: Some("压缩摘要".to_string()),
        memory_id: Some("mem-1".to_string()),
    });
    let slot = runtime.compaction_slot();
    assert_eq!(slot.summary.as_deref(), Some("压缩摘要"));
    assert_eq!(slot.memory_id.as_deref(), Some("mem-1"));
}

#[test]
fn intent_seed_take_clears_but_peek_does_not() {
    let (runtime, _) = runtime(None);
    let seed = crate::models::cortex_types::ChatMessage::user("意图前缀");
    *runtime.intent_seed_slot().lock().expect("lock") = Some(vec![seed]);
    assert_eq!(runtime.intent_seed_messages().expect("peek").len(), 1);
    assert_eq!(
        runtime.intent_seed_messages().expect("peek again").len(),
        1,
        "偷看不清空"
    );
    let taken = runtime.take_intent_seed().expect("take");
    assert_eq!(taken.len(), 1);
    assert!(runtime.take_intent_seed().is_none(), "读走即清空");
}

#[test]
fn retrieval_state_accumulates_terms_and_rounds() {
    let (runtime, _) = runtime(None);
    assert!(runtime.queried_terms().is_empty());
    assert_eq!(runtime.discovery_rounds(), 0);
    assert_eq!(runtime.retrieve_search_count(), 0);

    runtime.record_queried_terms(vec!["甲".to_string(), "乙".to_string()]);
    runtime.record_queried_terms(vec!["丙".to_string()]);
    assert_eq!(
        runtime.queried_terms(),
        vec!["甲".to_string(), "乙".to_string(), "丙".to_string()],
        "跨轮追加保持顺序"
    );
    runtime.note_discovery_round();
    runtime.note_discovery_round();
    assert_eq!(runtime.discovery_rounds(), 2);
    assert_eq!(runtime.note_retrieve_search(), 1, "返回自增后的累计次数");
    assert_eq!(runtime.note_retrieve_search(), 2);
    assert_eq!(runtime.retrieve_search_count(), 2);
}

/// 总线公开面登记：`GraphRuntime` 新增/删除 `pub(crate)` 方法必须同步本清单
///
/// 节点通过总线拿到的是**命令式契约**（推进游标、扣注入预算……），
/// `NodeContract.writes` 覆盖不到。方法面一旦膨胀，总线就会重新变成上帝对象。
/// 这里把 30 条隐式契约钉死：任何漂移都会让测试变红，迫使评审时确认
/// 「这个能力是否应该落在节点的 Input trait，而不是再加一个裸访问器」。
#[test]
fn graph_runtime_public_surface_is_registered() {
    const REGISTERED: &[&str] = &[
        "new",
        "strength_slot",
        "carry_strength_to_new_round",
        "queried_terms",
        "record_queried_terms",
        "discovery_rounds",
        "note_discovery_round",
        "note_retrieve_search",
        "retrieve_search_count",
        "set_queried_terms",
        "set_discovery_rounds",
        "with_judge_dal",
        "with_message_dal",
        "set_judge_dal",
        "record_resources",
        "take_collected",
        "inbox_absorptions",
        "inbox_remaining_tokens",
        "inbox_collect",
        "inbox_record_judged",
        "inbox_advance_revision",
        "inbox_advance_round",
        "inbox_advance_supplement",
        "inbox_take_revision",
        "inbox_fallback_revision",
        "inbox_clear_pending_turn",
        "inbox_take_resume_append_and_pending",
        "inbox_absorbed_attachment_ids",
        "inbox_injected_ids",
        "compaction_slot",
        "set_compaction_slot",
        "intent_seed_slot",
        "take_intent_seed",
        "intent_seed_messages",
    ];
    let actual: Vec<String> = include_str!("graph_runtime.rs")
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line
                .strip_prefix("pub(crate) fn ")
                .or_else(|| line.strip_prefix("pub(crate) async fn "))?;
            Some(rest.split('(').next()?.trim().to_string())
        })
        .collect();
    assert_eq!(
        actual, REGISTERED,
        "GraphRuntime 公开面发生漂移：新增/删除方法必须同步本清单，并确认该能力\
         是否应落在节点 Input trait，而不是再加一个裸访问器"
    );
}
