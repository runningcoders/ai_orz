use super::{
    BrainReportEntry, BrainReportState, MAX_BRAIN_REPORT_ENTRIES, MAX_RETRY_BACKOFF_MS,
    RETRY_BACKOFF_MS,
};

fn entry(key: &str) -> BrainReportEntry {
    BrainReportEntry {
        key: key.to_string(),
        reason: "StrategyStuck".to_string(),
        summary: "请大脑改规则树".to_string(),
        failed_at_ms: None,
        attempts: 0,
    }
}

#[test]
fn fingerprint_changes_with_scene_or_action() {
    let a = BrainReportState::fingerprint("s1", "left,attack");
    assert_eq!(a, "s1|left,attack");
    assert_ne!(a, BrainReportState::fingerprint("s2", "left,attack"));
    assert_ne!(a, BrainReportState::fingerprint("s1", "right"));
}

#[test]
fn mechanical_dedup_within_same_build() {
    let mut state = BrainReportState::default();
    let key = BrainReportState::fingerprint("s1", "left");
    assert!(!state.contains(&key));
    assert!(state.record("b1", entry(&key)));
    assert!(state.contains(&key));
    // 同一键再记一次不算新增，条目数不涨。
    assert!(!state.record("b1", entry(&key)));
    assert_eq!(state.len(), 1);
    // 新场景 / 新动作放行。
    let other = BrainReportState::fingerprint("s1", "right");
    assert!(state.record("b1", entry(&other)));
    assert_eq!(state.len(), 2);
}

#[test]
fn build_change_clears_reported_scenes() {
    let mut state = BrainReportState::default();
    let key = BrainReportState::fingerprint("s1", "left");
    assert!(state.record("b1", entry(&key)));
    assert!(state.sync_build("b2"));
    assert!(state.is_empty(), "策略版本变了要让新策略重新接受判定");
    assert!(!state.contains(&key));
    assert!(!state.sync_build("b2"), "同 build 不重复清");
    assert_eq!(state.build(), "b2");
}

#[test]
fn failure_enters_backoff_instead_of_reopening_immediately() {
    let mut state = BrainReportState::default();
    let key = BrainReportState::fingerprint("s1", "left");
    assert!(state.record("b1", entry(&key)));
    // 成功处理过 = 永久拦（同版本同情况不再唤醒）。
    assert!(state.should_block(&key, 1_000));

    // 思考失败：不清键，进入退避。
    assert!(state.mark_failed(&key, 10_000));
    assert!(state.contains(&key), "失败不能删条目，否则等于放开永久重试");
    assert!(state.should_block(&key, 10_000 + 1), "冷却期内拦下");
    assert!(
        !state.should_block(&key, 10_000 + RETRY_BACKOFF_MS),
        "冷却结束后允许重试"
    );

    // 第二轮放行并再次失败：失败次数保留，退避翻倍。
    state.record("b1", entry(&key));
    assert!(
        state.should_block(&key, 20_000),
        "重新入队后处于处理中，仍要拦住重复唤醒"
    );
    state.mark_failed(&key, 20_000);
    assert!(state.should_block(&key, 20_000 + RETRY_BACKOFF_MS));
    assert!(
        !state.should_block(&key, 20_000 + RETRY_BACKOFF_MS * 2),
        "第二次失败要等更久"
    );
}

#[test]
fn backoff_is_capped() {
    for attempts in 1..=6u32 {
        let backoff = BrainReportState::retry_backoff_ms(attempts);
        assert!(
            backoff >= RETRY_BACKOFF_MS,
            "{attempts} 次失败间隔不得小于首档"
        );
        assert!(backoff <= MAX_RETRY_BACKOFF_MS, "{attempts} 次失败超过上限");
    }
    assert_eq!(BrainReportState::retry_backoff_ms(99), MAX_RETRY_BACKOFF_MS);
}

#[test]
fn success_after_failure_blocks_again() {
    let mut state = BrainReportState::default();
    let key = BrainReportState::fingerprint("s1", "left");
    state.record("b1", entry(&key));
    state.mark_failed(&key, 10_000);
    state.mark_succeeded(&key);
    assert!(
        state.should_block(&key, 10_000),
        "成功后再出现同情况不再唤醒"
    );
}

#[test]
fn hot_entries_survive_cold_eviction() {
    let mut state = BrainReportState::default();
    let hot = BrainReportState::fingerprint("hot", "left");
    state.record("b1", entry(&hot));
    // 反复命中热场景：LRU 应该把它移到队尾。
    for i in 0..MAX_BRAIN_REPORT_ENTRIES + 5 {
        state.record(
            "b1",
            entry(&BrainReportState::fingerprint(&format!("s{i}"), "left")),
        );
        assert!(state.should_block(&hot, 1_000));
    }
    assert!(
        state.contains(&hot),
        "命中即置新：热场景不该被后来的一次性场景挤掉"
    );
}

#[test]
fn entries_are_bounded_and_lines_keep_order() {
    let mut state = BrainReportState::default();
    for i in 0..MAX_BRAIN_REPORT_ENTRIES + 5 {
        state.record(
            "b1",
            entry(&BrainReportState::fingerprint(&format!("s{i}"), "left")),
        );
    }
    assert_eq!(state.len(), MAX_BRAIN_REPORT_ENTRIES);
    let lines = state.lines();
    assert_eq!(lines.len(), MAX_BRAIN_REPORT_ENTRIES);
    assert!(
        lines[0].contains("s5|left"),
        "最早条目被挤掉，剩余按时间正序"
    );
    assert!(lines.last().unwrap().contains("StrategyStuck"));
}

#[test]
fn summary_is_truncated_to_budget() {
    let text = "字".repeat(1000);
    let summary = BrainReportState::summary(&text);
    assert!(summary.chars().count() < 1000);
    assert!(summary.ends_with('…'));
}
