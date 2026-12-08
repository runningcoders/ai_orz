use super::{BrainReportEntry, BrainReportState, MAX_BRAIN_REPORT_ENTRIES};

fn entry(key: &str) -> BrainReportEntry {
    BrainReportEntry {
        key: key.to_string(),
        reason: "StrategyStuck".to_string(),
        summary: "请大脑改规则树".to_string(),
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
fn record_auto_syncs_build_and_failure_clear_reopens_retry() {
    let mut state = BrainReportState::default();
    let key = BrainReportState::fingerprint("s1", "left");
    assert!(state.record("b1", entry(&key)));
    assert_eq!(state.build(), "b1");
    state.clear();
    assert!(!state.contains(&key), "大脑失败后同情况可重试");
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
fn remove_clears_one_key_without_touching_others() {
    let mut state = BrainReportState::default();
    let a = BrainReportState::fingerprint("s1", "left");
    let b = BrainReportState::fingerprint("s2", "right");
    assert!(state.record("b1", entry(&a)));
    assert!(state.record("b1", entry(&b)));
    assert!(state.remove(&a));
    assert!(!state.contains(&a));
    assert!(state.contains(&b), "失败只回滚当前场景，别的场景不受影响");
    assert!(!state.remove(&a), "重复删除返回 false");
}

#[test]
fn summary_is_truncated_to_budget() {
    let text = "字".repeat(1000);
    let summary = BrainReportState::summary(&text);
    assert!(summary.chars().count() < 1000);
    assert!(summary.ends_with('…'));
}
