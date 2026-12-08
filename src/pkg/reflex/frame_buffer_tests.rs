//! tests 单元测试（拆分自 frame_buffer.rs）
//!
//! 文件瘦身：原 924 行 → 628 行，测试体 297 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use crate::pkg::reflex::decision::ReflexDecisionSource;
use serde_json::json;

fn decision(action: &str) -> ReflexDecision {
    ReflexDecision::from_ruleset(action, vec![(action.to_string(), 0usize)])
}

fn signal_at(at_ms: i64) -> SensorSignal {
    SensorSignal {
        at_ms,
        ..SensorSignal::new("screen", "frame", json!({}))
    }
}

#[test]
fn buffer_keeps_only_last_limit_frames_in_time_order() {
    let buffer = ReflexKeyFrameBuffer::new();
    let signal = signal_at(1000);
    let total = KEY_FRAME_LIMIT + 2;
    for round in 1..=total {
        buffer.observe(ReflexKeyFrame::new(
            round,
            ReflexFrameKind::Sample,
            &signal,
            &decision("game_action_wait"),
        ));
    }
    let recent = buffer.recent();
    assert_eq!(recent.len(), KEY_FRAME_LIMIT);
    let expected: Vec<_> = ((total - KEY_FRAME_LIMIT + 1)..=total).collect();
    assert_eq!(
        recent.iter().map(|f| f.round).collect::<Vec<_>>(),
        expected,
        "超出上限丢最旧，剩余按时间正序"
    );
}

#[test]
fn cloned_handles_share_the_same_buffer() {
    let buffer = ReflexKeyFrameBuffer::new();
    let clone = buffer.clone();
    buffer.observe(ReflexKeyFrame::new(
        1,
        ReflexFrameKind::Change,
        &signal_at(1000),
        &decision("game_action_wait"),
    ));
    assert_eq!(buffer, clone);
    assert_eq!(clone.recent().len(), 1, "clone 应看到同一份缓冲");
}

#[test]
fn frame_carries_stimulus_timestamp() {
    let signal = signal_at(1_700_000_000_123);
    let frame = ReflexKeyFrame::new(1, ReflexFrameKind::Change, &signal, &decision("a"));
    assert_eq!(frame.at_ms, signal.at_ms, "帧时间戳与刺激到达时间同源");
    let unavailable = ReflexKeyFrame::unavailable(2, &signal);
    assert_eq!(unavailable.at_ms, signal.at_ms);
}

#[test]
fn tier_quotas_split_by_weight_with_remainder_to_near() {
    assert_eq!(frame_tier_quotas(100), [40, 30, 20, 10]);
    assert_eq!(frame_tier_quotas(10), [4, 3, 2, 1], "余数补给更近档");
    let sum: usize = frame_tier_quotas(101).iter().sum();
    assert_eq!(sum, 101, "配额总和守恒");
}

#[test]
fn skeleton_survives_all_tiers_and_payload_shrinks_with_distance() {
    let signal = SensorSignal {
        at_ms: 1000,
        ..SensorSignal::new("screen", "enemy_near", json!({"detail": "中".repeat(200)}))
    };
    let mut d = decision("game_action_move.up");
    d.source = ReflexDecisionSource::Cerebellum;
    d.confidence = Some(0.9);
    d.poll_tune = Some(crate::pkg::reflex::decision::ReflexPollTune {
        chosen: "fast".to_string(),
        interval_ms: Some(200),
        confidence: 0.9,
        escalated: false,
    });
    let frame = ReflexKeyFrame::new(9, ReflexFrameKind::Decision, &signal, &d);

    for tier in ReflexFrameTier::ALL {
        let line = frame.render_line(tier, Some(9000));
        assert!(line.contains("round=9"), "{tier:?} 必须保住轮次");
        assert!(line.contains("ts=1000"), "{tier:?} 必须保住时间戳");
        assert!(
            line.contains("action=game_action_move.up"),
            "{tier:?} 必须保住动作"
        );
        assert!(
            line.contains("source=cerebellum"),
            "{tier:?} 必须保住决策来源"
        );
        assert!(line.contains("age="), "{tier:?} 必须标注相对时间");
    }
    let full = frame.render_line(ReflexFrameTier::Full, Some(9000));
    assert!(full.contains("conf=0.90"));
    assert!(full.contains("candidates=[game_action_move.up(0)]"));
    assert!(full.contains("poll_tune=fast"));
    let skeleton = frame.render_line(ReflexFrameTier::Skeleton, Some(9000));
    assert!(!skeleton.contains("payload="), "Skeleton 丢载荷");
    assert!(!skeleton.contains("conf="), "Skeleton 丢辅助字段");
    assert!(
        estimate_tokens(&skeleton) < estimate_tokens(&full),
        "越远越简：Skeleton 信息量小于 Full"
    );
}

#[test]
fn within_budget_cuts_payload_but_keeps_skeleton() {
    let signal = SensorSignal {
        at_ms: 1000,
        ..SensorSignal::new("screen", "enemy_near", json!({"detail": "中".repeat(200)}))
    };
    let frame = ReflexKeyFrame::new(9, ReflexFrameKind::Decision, &signal, &decision("a"));
    let full = frame.render_within(ReflexFrameTier::Full, Some(9000), None);
    let clipped = frame.render_within(ReflexFrameTier::Full, Some(9000), Some(24));
    assert!(clipped.contains("round=9"), "结构化判据不能被预算裁掉");
    assert!(clipped.contains("ts=1000"), "时间戳不能被预算裁掉");
    assert!(
        estimate_tokens(&clipped) < estimate_tokens(&full),
        "预算不足时截短载荷"
    );
}

#[test]
fn plan_keeps_whole_frames_newest_first_and_drops_older() {
    let signal = signal_at(1000);
    let frames: Vec<_> = (1..=5)
        .map(|round| {
            ReflexKeyFrame::new(
                round,
                ReflexFrameKind::Sample,
                &signal,
                &decision("game_action_wait"),
            )
        })
        .collect();
    let plan = ReflexFramePlan::build(&frames, None);
    assert!(
        plan.tiers.iter().all(|t| *t == Some(ReflexFrameTier::Full)),
        "容量未配 ⇒ 不猜预算，全部完整保留"
    );
    let tight = ReflexFramePlan::build(&frames, Some(40));
    assert!(tight.tiers[4].is_some(), "最近帧恒在，不被整块丢弃");
    assert!(
        tight.tiers.iter().filter(|t| t.is_some()).count() < 5,
        "预算不足时更早的帧整帧丢弃，不降级不截半帧"
    );
    assert_eq!(tight.anchor_ms, Some(1000), "T0 = 最新帧时间戳");
}

#[test]
fn plan_never_clips_a_kept_frame() {
    let signal = SensorSignal {
        at_ms: 1000,
        ..SensorSignal::new("screen", "frame", json!({"detail": "中".repeat(120)}))
    };
    let frames: Vec<_> = (1..=5)
        .map(|round| {
            ReflexKeyFrame::new(
                round,
                ReflexFrameKind::Sample,
                &signal,
                &decision("game_action_wait"),
            )
        })
        .collect();
    let lines = ReflexFramePlan::render_lines(&frames, Some(260));
    assert!(!lines.is_empty(), "至少保留最近一帧");
    assert!(lines.len() < 5, "预算不足应丢弃更早的整帧");
    assert!(
        lines.last().unwrap().contains("payload="),
        "保留帧带完整载荷"
    );
    assert!(
        lines.iter().all(|line| !line.contains('…')),
        "保留帧不做半帧截断（实际：{lines:?}）"
    );
}

#[test]
fn recent_buffer_drops_frames_outside_five_second_window() {
    let buf = ReflexRecentFrameBuffer::new();
    let mk = |at_ms, round| ReflexRecentFrame::new(round, &signal_at(at_ms), "game_action_wait");
    // 时间正序写入，跨度 6 秒：最早一帧应被窗口淘汰。
    for (i, at_ms) in [1000, 2000, 3000, 4000, 5000, 7000].into_iter().enumerate() {
        buf.observe(mk(at_ms, i + 1));
    }
    let rounds: Vec<_> = buf.recent().iter().map(|f| f.round).collect();
    assert_eq!(rounds, vec![2, 3, 4, 5, 6], "仅保留最近 5 秒窗口内帧");
}

#[test]
fn recent_frame_keeps_only_input_and_output() {
    let signal = SensorSignal {
        at_ms: 7_000,
        ..SensorSignal::new(
            "screen",
            "enemy_near",
            json!({"hp": 30, "enemies": [{"x": 1, "y": 2}]}),
        )
    };
    let frame = ReflexRecentFrame::new(7, &signal, "game_action_move.up");
    let line = frame.render_line(7_000);
    assert!(line.contains("r7"), "带轮次");
    assert!(line.contains("age=0ms"), "本帧即 T0，距最新帧 0ms");
    assert!(line.contains("screen/enemy_near"), "保住输入类型");
    assert!(line.contains("game_action_move.up"), "保住输出动作");
    assert!(!line.contains("hp"), "剔除载荷细节");
    assert!(!line.contains("enemies"), "剔除载荷细节");
}

#[test]
fn recent_frame_age_direction_is_anchor_minus_at() {
    // anchor 是最新帧（时间最大），历史帧更早 ⇒ age 为正，不能恒为 0。
    let older = ReflexRecentFrame::new(1, &signal_at(1_000), "game_action_wait");
    let line = older.render_line(4_500);
    assert!(
        line.contains("age=3500ms"),
        "历史帧应显示距 T0 3500ms，方向反了会被 max(0) 抹成 0（实际 {line}）"
    );
}

#[test]
fn recent_render_samples_across_window_not_only_latest() {
    let buf = ReflexRecentFrameBuffer::new();
    // 5 秒内 20 帧（每 250ms 一帧），时间戳各异。
    for i in 0..20 {
        buf.observe(ReflexRecentFrame::new(
            i + 1,
            &signal_at(1000 + i as i64 * 250),
            "game_action_wait",
        ));
    }
    let lines = buf.render_lines(Some(60));
    assert!(
        lines.len() < 20,
        "预算不足应抽样（实际 {} 行）",
        lines.len()
    );
    assert!(lines.first().unwrap().contains("r1"), "最旧帧要在块里");
    assert!(lines.last().unwrap().contains("r20"), "最新帧要在块里");
}

#[test]
fn key_frame_buffer_carries_independent_recent_queue() {
    let buffer = ReflexKeyFrameBuffer::new();
    let clone = buffer.clone();
    buffer.observe(ReflexKeyFrame::new(
        1,
        ReflexFrameKind::Decision,
        &signal_at(1000),
        &decision("a"),
    ));
    buffer.observe_recent(ReflexRecentFrame::new(2, &signal_at(1250), "a"));
    // 关键帧与流水互不干扰；clone 句柄共享两份。
    assert_eq!(buffer.recent().len(), 1);
    assert_eq!(clone.recent_frames().recent().len(), 1);
    assert!(clone.render_recent_block(None).contains("screen/frame"));
}

#[test]
fn render_block_states_history_and_includes_prior_decision() {
    let buffer = ReflexKeyFrameBuffer::new();
    assert!(buffer.is_empty(), "空缓存不该注入提示词区块");
    buffer.observe(ReflexKeyFrame::new(
        1,
        ReflexFrameKind::Sample,
        &signal_at(1000),
        &decision("game_action_wait"),
    ));
    let block = buffer.render_block(None);
    assert!(block.contains("历史"), "必须显式说明这是历史帧");
    assert!(block.contains("当时的决策"));
    assert!(block.contains("整帧丢弃"), "必须说明整帧保留口径");
    assert!(block.contains("round=1"));
    assert!(block.contains("ts=1000"));
    assert!(block.contains("source=ruleset"));
    assert!(block.contains("candidates=[game_action_wait(0)]"));
}

#[test]
fn trace_lines_are_bounded_but_kept_frames_stay_whole() {
    let signal = SensorSignal {
        at_ms: 1000,
        ..SensorSignal::new("screen", "frame", json!({"detail": "中".repeat(120)}))
    };
    let buffer = ReflexKeyFrameBuffer::new();
    for round in 1..=24 {
        buffer.observe(ReflexKeyFrame::new(
            round,
            ReflexFrameKind::Sample,
            &signal,
            &decision("game_action_wait"),
        ));
    }
    let lines = buffer.render_trace_lines();
    assert!(
        lines.len() < 24,
        "落盘详情必须有界，实际 {} 行",
        lines.len()
    );
    assert!(
        lines.last().unwrap().contains("未在详情展开"),
        "未展开的帧要留条数说明"
    );
    assert!(
        lines[..lines.len() - 1]
            .iter()
            .all(|line| !line.contains('…')),
        "保留帧必须是整帧原样，不做半帧截断"
    );
}
