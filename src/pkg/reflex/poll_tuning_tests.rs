use super::{PollTuneResolution, PollTuneSceneRule, PollTuneSpec, resolve_poll_tune};
use crate::pkg::policy::rule_set::Facts;
use serde_json::json;

fn spec(scenes: Vec<PollTuneSceneRule>) -> PollTuneSpec {
    PollTuneSpec {
        enabled: true,
        min_gap_ms: 60_000,
        bounds_ms: [100, 60_000],
        scenes,
    }
}

fn scene(name: &str, when: Vec<(&str, serde_json::Value)>, interval_ms: u64) -> PollTuneSceneRule {
    PollTuneSceneRule {
        name: name.to_string(),
        when: when.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        interval_ms,
    }
}

#[test]
fn disabled_or_absent_means_no_tuning() {
    let facts = Facts::from([("status".to_string(), json!("playing"))]);
    assert_eq!(
        resolve_poll_tune(&facts, None),
        PollTuneResolution::Disabled
    );
    let mut s = spec(vec![scene("对局", vec![("status", json!("playing"))], 150)]);
    s.enabled = false;
    assert_eq!(
        resolve_poll_tune(&facts, Some(&s)),
        PollTuneResolution::Disabled
    );
}

#[test]
fn fixed_scene_hits_without_cerebellum() {
    let facts = Facts::from([
        ("status".to_string(), json!("playing")),
        ("phase".to_string(), json!("match")),
    ]);
    let s = spec(vec![
        scene("匹配", vec![("phase", json!("match"))], 5_000),
        scene("对局", vec![("status", json!("playing"))], 150),
    ]);
    // 声明序优先：两条都命中时取第一条。
    assert_eq!(
        resolve_poll_tune(&facts, Some(&s)),
        PollTuneResolution::SceneHit {
            scene: "匹配".to_string(),
            interval_ms: 5_000,
        }
    );
}

#[test]
fn miss_or_dynamic_range_falls_back_to_cerebellum() {
    let facts = Facts::from([("status".to_string(), json!("paused"))]);
    let s = spec(vec![scene("对局", vec![("status", json!("playing"))], 150)]);
    // 动态范围 / 未声明场景写不进精确匹配 → 交小脑。
    assert_eq!(
        resolve_poll_tune(&facts, Some(&s)),
        PollTuneResolution::NeedCerebellum
    );
    // 空场景表同样兜底。
    assert_eq!(
        resolve_poll_tune(&facts, Some(&spec(vec![]))),
        PollTuneResolution::NeedCerebellum
    );
}

#[test]
fn scene_interval_is_clamped_to_bounds() {
    let facts = Facts::from([("status".to_string(), json!("playing"))]);
    let mut s = spec(vec![scene("对局", vec![("status", json!("playing"))], 10)]);
    s.bounds_ms = [200, 3_000];
    assert_eq!(
        resolve_poll_tune(&facts, Some(&s)),
        PollTuneResolution::SceneHit {
            scene: "对局".to_string(),
            interval_ms: 200,
        }
    );
    s.scenes[0].interval_ms = 99_999;
    assert_eq!(
        resolve_poll_tune(&facts, Some(&s)),
        PollTuneResolution::SceneHit {
            scene: "对局".to_string(),
            interval_ms: 3_000,
        }
    );
}

#[test]
fn type_mismatch_does_not_hit_scene() {
    let facts = Facts::from([("player_x".to_string(), json!(3))]);
    let s = spec(vec![scene("特定位置", vec![("player_x", json!("3"))], 150)]);
    // 数字 3 ≠ 字符串 "3"：严格等值，不隐式转换。
    assert_eq!(
        resolve_poll_tune(&facts, Some(&s)),
        PollTuneResolution::NeedCerebellum
    );
}

#[test]
fn effective_values_are_bounded() {
    let mut s = spec(vec![]);
    s.min_gap_ms = 1;
    s.bounds_ms = [0, 9_999_999];
    assert_eq!(s.effective_min_gap_ms(), 5_000);
    let [lo, hi] = s.effective_bounds_ms();
    assert_eq!((lo, hi), (100, 3_600_000));
}
