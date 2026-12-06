//! 反射会话内的历史决策聚合（规则集「读历史」的唯一入口）。
//!
//! ⚠️ 为什么需要它：`RuleSet::decide_all` 每帧新建 execution、黑板用 init+当前 facts
//! 整体覆盖，规则集**只看当前帧**。`A→B→A→B` 这类来回重试在每帧都是「明确命中」，
//! 现有 `ChangeDetector` 只比上一帧，反而把它当变化帧落盘，没人报警。
//!
//! 本模块把最近 N 帧的 `(scene_key, action_key)` 在**会话内**滚动保存，聚合出一组
//! 顶层标量 facts（`hist_*`），由 domain 在决策前注入规则集黑板。规则就能写
//! 「连续同动作 4 次 → 问小脑」「同场景小脑判定 ≥ 3 次 → 问大脑」这类守护分支。
//!
//! ⚠️ 边界：
//! - 只做**判定**，不做执行、不落盘；结果随 `ReflexTraceContext` 会话内传递，
//!   与 `change_detector`/`hit_stats` 同级，禁建 static 表（运行时数据出口红线）。
//! - 场景键 = `signal.kind`（一个 Reflex 会话内 game_id 固定，kind 就是场景类别）。
//!   决策前 facts 注入时用不上本帧决策结果，故场景键不能依赖 action_key。
//! - 小脑计数在**升级小脑时** +1，`AskBrain` 触发后由调用方 `clear_scene` 重计，
//!   避免大脑改完规则后旧计数立刻再次触发。
//! - 句柄 `Clone` 共享同一份内存（与 `ReflexChangeDetector` 同款语义）。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// 滚动窗口上限：128 帧（150ms 快节奏 poll 约覆盖 19 秒，慢节奏更久）。
/// 每帧只存 `(scene_key, action_group)` 两个短字符串，长窗口的内存与遍历开销可忽略；
/// 窗口越长越能覆盖长周期重试（如 A→B→C→A→B→C），但闭环仍不无限增长。
pub const HISTORY_WINDOW: usize = 128;

/// 一帧历史聚合量：全部是规则集 `Check` 可读的顶层标量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFacts {
    /// 末尾连续相同 `action_key` 的帧数（含最新一帧；0 = 无历史）
    pub repeat_n: i64,
    /// 最近 4 帧呈现 `A→B→A→B` 且 A≠B 时为 1
    pub oscillating: i64,
    /// 当前场景在窗口内出现的次数（含最新一帧）
    pub revisit_n: i64,
    /// 当前场景累计的小脑判定次数
    pub scene_cerebellum_n: i64,
}

#[derive(Debug, Default)]
struct HistoryState {
    frames: VecDeque<(String, String)>,
    cerebellum_by_scene: HashMap<String, i64>,
}

/// 会话内共享的历史决策句柄；clone 出的句柄指向同一份窗口与计数。
#[derive(Clone, Debug, Default)]
pub struct ReflexDecisionHistory {
    inner: Arc<Mutex<HistoryState>>,
}

impl ReflexDecisionHistory {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HistoryState::default())),
        }
    }

    /// 决策产出后调用：把 `(scene_key, action_key)` 记入滚动窗口。
    pub fn observe(&self, scene_key: &str, action_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if state.frames.len() == HISTORY_WINDOW {
            state.frames.pop_front();
        }
        state
            .frames
            .push_back((scene_key.to_string(), action_key.to_string()));
    }

    /// 升级小脑时调用：当前场景的小脑判定计数 +1。
    pub fn note_cerebellum(&self, scene_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        *state
            .cerebellum_by_scene
            .entry(scene_key.to_string())
            .or_default() += 1;
    }

    /// `AskBrain` 升级后调用：清零当前场景的小脑计数，重新计一轮。
    pub fn clear_scene(&self, scene_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.cerebellum_by_scene.remove(scene_key);
    }

    /// 决策前调用：算出当前场景的聚合 facts（纯读，不改写窗口）。
    pub fn snapshot(&self, scene_key: &str) -> HistoryFacts {
        let Ok(state) = self.inner.lock() else {
            return HistoryFacts::default();
        };
        let mut out = HistoryFacts {
            scene_cerebellum_n: state
                .cerebellum_by_scene
                .get(scene_key)
                .copied()
                .unwrap_or(0),
            ..Default::default()
        };
        let Some((_, last_action)) = state.frames.back() else {
            return out;
        };
        // 末尾连续同动作数：从后往前数相同 action_key。
        out.repeat_n = state
            .frames
            .iter()
            .rev()
            .take_while(|(_, action)| action == last_action)
            .count() as i64;
        // 当前场景重访数：窗口内同场景帧数（末帧是刚观察的本场景，计入重访语义）。
        out.revisit_n = state
            .frames
            .iter()
            .filter(|(scene, _)| scene == scene_key)
            .count() as i64;
        // ABAB 振荡：最近 4 帧严格交替且两动作不同。
        let tail: Vec<&str> = state
            .frames
            .iter()
            .rev()
            .take(4)
            .map(|(_, action)| action.as_str())
            .collect();
        if tail.len() == 4 && tail[0] == tail[2] && tail[1] == tail[3] && tail[0] != tail[1] {
            out.oscillating = 1;
        }
        out
    }
}

/// `ReflexTraceContext` 带 `PartialEq/Eq` derive，句柄按身份比较。
impl PartialEq for ReflexDecisionHistory {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for ReflexDecisionHistory {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_history_is_all_zero() {
        let h = ReflexDecisionHistory::new();
        assert_eq!(h.snapshot("frame"), HistoryFacts::default());
    }

    #[test]
    fn repeat_counts_trailing_same_actions_only() {
        let h = ReflexDecisionHistory::new();
        h.observe("frame", "left");
        h.observe("frame", "left");
        h.observe("frame", "right");
        let facts = h.snapshot("frame");
        assert_eq!(facts.repeat_n, 1, "只有末帧 right 连续");
        assert_eq!(facts.revisit_n, 3);
        h.observe("frame", "right");
        assert_eq!(h.snapshot("frame").repeat_n, 2);
    }

    #[test]
    fn abab_is_oscillating() {
        let h = ReflexDecisionHistory::new();
        for action in ["left", "right", "left", "right"] {
            h.observe("frame", action);
        }
        assert_eq!(h.snapshot("frame").oscillating, 1);
        h.observe("frame", "right");
        assert_eq!(h.snapshot("frame").oscillating, 0, "ABABB 不再交替");
    }

    #[test]
    fn cerebellum_count_is_scene_scoped_and_clearable() {
        let h = ReflexDecisionHistory::new();
        h.note_cerebellum("frame");
        h.note_cerebellum("frame");
        h.note_cerebellum("enemy_near");
        assert_eq!(h.snapshot("frame").scene_cerebellum_n, 2);
        assert_eq!(h.snapshot("enemy_near").scene_cerebellum_n, 1);
        h.clear_scene("frame");
        assert_eq!(h.snapshot("frame").scene_cerebellum_n, 0);
        assert_eq!(h.snapshot("enemy_near").scene_cerebellum_n, 1);
    }

    #[test]
    fn window_is_bounded() {
        let h = ReflexDecisionHistory::new();
        for _ in 0..HISTORY_WINDOW + 10 {
            h.observe("frame", "left");
        }
        assert_eq!(h.snapshot("frame").revisit_n, HISTORY_WINDOW as i64);
    }

    #[test]
    fn cloned_handles_share_state() {
        let h = ReflexDecisionHistory::new();
        let clone = h.clone();
        h.observe("frame", "left");
        assert_eq!(h, clone);
        assert_eq!(clone.snapshot("frame").repeat_n, 1);
    }
}
