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
//! ⚠️ 窗口按**时间**滚动（`window_ms`，默认 30 秒）：poll 间隔运行时会被小脑调，
//! 固定帧数换算出的时长会漂移；时间窗口才是「前 30 秒」的稳定语义。大脑改
//! `artifact.json` 的 `history_window_ms` 即热更新（与 poll 间隔同一套机制）。
//! 帧数上限只作兜底，防信号风暴把内存撑爆。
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

/// 历史窗口默认时长（毫秒）：大脑可在 `artifact.json` 调 `history_window_ms`。
pub const DEFAULT_HISTORY_WINDOW_MS: i64 = 30_000;
/// 窗口时长下限：短于 1 秒不足以覆盖一次决策-反馈闭环。
pub const MIN_HISTORY_WINDOW_MS: i64 = 1_000;
/// 窗口时长上限：超过 5 分钟内存与遍历开销不可控。
pub const MAX_HISTORY_WINDOW_MS: i64 = 300_000;
/// 帧数硬上限：防信号风暴（间隔极小 / 消息直投快通道）撑爆内存。
/// 正常 30s @ 150ms ≈ 200 帧，512 留足余量但不无限增长。
pub const MAX_HISTORY_FRAMES: usize = 512;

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

/// 一帧历史：时间 + 场景 + 动作组（动作键）。
#[derive(Debug)]
struct HistoryFrame {
    at_ms: i64,
    scene: String,
    action: String,
}

#[derive(Debug)]
struct HistoryState {
    frames: VecDeque<HistoryFrame>,
    /// 窗口时长（毫秒），运行时可改（大脑改 artifact.json 热更新）。
    window_ms: i64,
    cerebellum_by_scene: HashMap<String, i64>,
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            window_ms: DEFAULT_HISTORY_WINDOW_MS,
            cerebellum_by_scene: HashMap::new(),
        }
    }
}

/// 会话内共享的历史决策句柄；clone 出的句柄指向同一份窗口与计数。
#[derive(Clone, Debug, Default)]
pub struct ReflexDecisionHistory {
    inner: Arc<Mutex<HistoryState>>,
}

impl ReflexDecisionHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 运行时调整窗口时长（大脑改产物热更新）：钳到 `[1s, 5min]`。
    ///
    /// ⚠️ 调小立即生效（snapshot 按新时长过滤）；调大后已被淘汰的旧帧不会回来，
    /// 只影响后续新帧——这是内存有界换来的正常降级。
    pub fn set_window_ms(&self, window_ms: i64) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.window_ms = window_ms.clamp(MIN_HISTORY_WINDOW_MS, MAX_HISTORY_WINDOW_MS);
    }

    /// 当前窗口时长（毫秒），供 trace / 诊断读取。
    pub fn window_ms(&self) -> i64 {
        self.inner
            .lock()
            .map(|state| state.window_ms)
            .unwrap_or(DEFAULT_HISTORY_WINDOW_MS)
    }

    /// 决策产出后调用：把 `(at_ms, scene_key, action_group)` 记入滚动窗口。
    ///
    /// 淘汰条件（任一满足即从队头出队）：帧龄 > `window_ms` 或总数 > `MAX_HISTORY_FRAMES`。
    /// 用 `saturating_sub` 防时钟回拨 / 乱序到达产生的负数。
    pub fn observe(&self, scene_key: &str, action_key: &str, at_ms: i64) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.frames.push_back(HistoryFrame {
            at_ms,
            scene: scene_key.to_string(),
            action: action_key.to_string(),
        });
        let window_ms = state.window_ms;
        while state.frames.len() > MAX_HISTORY_FRAMES
            || state
                .frames
                .front()
                .is_some_and(|f| at_ms.saturating_sub(f.at_ms) > window_ms)
        {
            state.frames.pop_front();
        }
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
    ///
    /// `now_ms` 传当前信号时间；只统计窗口内的帧（帧龄 ≤ `window_ms`）。
    pub fn snapshot(&self, scene_key: &str, now_ms: i64) -> HistoryFacts {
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
        let window_ms = state.window_ms;
        let frames: Vec<&HistoryFrame> = state
            .frames
            .iter()
            .filter(|f| now_ms.saturating_sub(f.at_ms) <= window_ms)
            .collect();
        let Some(last) = frames.last() else {
            return out;
        };
        // 末尾连续同动作数：从后往前数相同 action_key。
        out.repeat_n = frames
            .iter()
            .rev()
            .take_while(|f| f.action == last.action)
            .count() as i64;
        // 当前场景重访数：窗口内同场景帧数（末帧是刚观察的本场景，计入重访语义）。
        out.revisit_n = frames.iter().filter(|f| f.scene == scene_key).count() as i64;
        // ABAB 振荡：最近 4 帧严格交替且两动作不同。
        let tail: Vec<&str> = frames
            .iter()
            .rev()
            .take(4)
            .map(|f| f.action.as_str())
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
        assert_eq!(h.snapshot("frame", 1000), HistoryFacts::default());
    }

    #[test]
    fn repeat_counts_trailing_same_actions_only() {
        let h = ReflexDecisionHistory::new();
        h.observe("frame", "left", 1000);
        h.observe("frame", "left", 1100);
        h.observe("frame", "right", 1200);
        let facts = h.snapshot("frame", 1200);
        assert_eq!(facts.repeat_n, 1, "只有末帧 right 连续");
        assert_eq!(facts.revisit_n, 3);
        h.observe("frame", "right", 1300);
        assert_eq!(h.snapshot("frame", 1300).repeat_n, 2);
    }

    #[test]
    fn abab_is_oscillating() {
        let h = ReflexDecisionHistory::new();
        for (i, action) in ["left", "right", "left", "right"].into_iter().enumerate() {
            h.observe("frame", action, 1000 + i as i64 * 100);
        }
        assert_eq!(h.snapshot("frame", 1300).oscillating, 1);
        h.observe("frame", "right", 1400);
        assert_eq!(h.snapshot("frame", 1400).oscillating, 0, "ABABB 不再交替");
    }

    #[test]
    fn cerebellum_count_is_scene_scoped_and_clearable() {
        let h = ReflexDecisionHistory::new();
        h.note_cerebellum("frame");
        h.note_cerebellum("frame");
        h.note_cerebellum("enemy_near");
        assert_eq!(h.snapshot("frame", 1000).scene_cerebellum_n, 2);
        assert_eq!(h.snapshot("enemy_near", 1000).scene_cerebellum_n, 1);
        h.clear_scene("frame");
        assert_eq!(h.snapshot("frame", 1000).scene_cerebellum_n, 0);
        assert_eq!(h.snapshot("enemy_near", 1000).scene_cerebellum_n, 1);
    }

    #[test]
    fn frames_outside_time_window_are_excluded() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(1_000);
        h.observe("frame", "left", 1000);
        h.observe("frame", "left", 1500);
        h.observe("frame", "right", 2100);
        // 1000ms 帧已过期（2100-1000 > 1000），只剩 1500/2100 两帧。
        let facts = h.snapshot("frame", 2100);
        assert_eq!(facts.revisit_n, 2);
        assert_eq!(facts.repeat_n, 1);
    }

    #[test]
    fn window_ms_is_runtime_tunable_and_clamped() {
        let h = ReflexDecisionHistory::new();
        assert_eq!(h.window_ms(), DEFAULT_HISTORY_WINDOW_MS);
        h.set_window_ms(5_000);
        assert_eq!(h.window_ms(), 5_000);
        h.set_window_ms(1);
        assert_eq!(h.window_ms(), MIN_HISTORY_WINDOW_MS);
        h.set_window_ms(i64::MAX);
        assert_eq!(h.window_ms(), MAX_HISTORY_WINDOW_MS);
    }

    #[test]
    fn frame_count_is_bounded() {
        let h = ReflexDecisionHistory::new();
        for i in 0..MAX_HISTORY_FRAMES + 10 {
            h.observe("frame", "left", 1000 + i as i64 * 10);
        }
        let facts = h.snapshot("frame", 1000 + (MAX_HISTORY_FRAMES + 9) as i64 * 10);
        assert_eq!(facts.revisit_n, MAX_HISTORY_FRAMES as i64);
    }

    #[test]
    fn cloned_handles_share_state() {
        let h = ReflexDecisionHistory::new();
        let clone = h.clone();
        h.observe("frame", "left", 1000);
        assert_eq!(h, clone);
        assert_eq!(clone.snapshot("frame", 1000).repeat_n, 1);
        clone.set_window_ms(2_000);
        assert_eq!(h.window_ms(), 2_000);
    }
}
