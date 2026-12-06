//! 反射会话内的历史决策聚合（规则集「读历史」的唯一入口）。
//!
//! ⚠️ 为什么需要它：`RuleSet::decide_all` 每帧新建 execution、黑板用 init+当前 facts
//! 整体覆盖，规则集**只看当前帧**。`A→B→A→B` 这类来回重试在每帧都是「明确命中」，
//! 现有 `ChangeDetector` 只比上一帧，反而把它当变化帧落盘，没人报警。
//!
//! 本模块把最近若干帧的 `(scene_key, action_key)` 在**会话内**滚动保存，聚合出一组
//! 顶层标量 facts（`hist_*`），由 domain 在决策前注入规则集黑板。规则就能写
//! 「连续同动作 4 次 → 问小脑」「同场景小脑判定 ≥ 3 次 → 问大脑」这类守护分支。
//!
//! ⚠️ 容量 = `window_ms ÷ frame_interval_ms`（秒数 × 帧率），**算出来的，不是拍的常量**：
//! 大脑改 `artifact.json` 的 `history_window_ms` 定时间跨度，poll 的 `interval_ms` 定帧率，
//! 两者热更新时一起注入、重算容量。30 秒 @ 150ms = 200 帧，@ 100ms = 300 帧。
//!
//! ⚠️ 淘汰**只按数量，不按时间**：帧数没超过容量就一帧不踢；偶尔卡顿导致帧数变少
//! （低于容量）也全部保留——容量按配置的帧率算，不因实际卡顿而缩水。
//! 因此存帧**不带时间戳**，`snapshot` 也不按时间过滤，看的是全部已存帧。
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
/// 缺省帧间隔（毫秒）：与 `ReflexPollSpec::effective_interval_ms` 的下限一致。
/// 无 poll（低频场景）时用它推导容量；有 poll 时一律用实际 `interval_ms`。
pub const DEFAULT_FRAME_INTERVAL_MS: i64 = 100;

/// 一帧历史聚合量：全部是规则集 `Check` 可读的顶层标量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFacts {
    /// 末尾连续相同 `action_key` 的帧数（含最新一帧；0 = 无历史）
    pub repeat_n: i64,
    /// 最近 4 帧呈现 `A→B→A→B` 且 A≠B 时为 1
    pub oscillating: i64,
    /// 当前场景在已存历史帧中的出现次数（含最新一帧）
    pub revisit_n: i64,
    /// 当前场景累计的小脑判定次数
    pub scene_cerebellum_n: i64,
}

/// 一帧历史：场景 + 动作组（动作键）。无时间戳——淘汰只看数量。
#[derive(Debug)]
struct HistoryFrame {
    scene: String,
    action: String,
}

#[derive(Debug)]
struct HistoryState {
    frames: VecDeque<HistoryFrame>,
    /// 时间跨度（毫秒），大脑经 artifact 调。
    window_ms: i64,
    /// 帧间隔（毫秒），来自 poll spec；与 window_ms 一起算出容量。
    frame_interval_ms: i64,
    cerebellum_by_scene: HashMap<String, i64>,
}

impl HistoryState {
    /// 容量 = ceil(window_ms / interval_ms)，至少 1 帧。
    /// 纯计算：秒数 × 帧率，无魔法帧数常量；参数已分别钳过，这里只防 0。
    fn capacity(&self) -> usize {
        let interval = self.frame_interval_ms.max(1);
        let window = self.window_ms.max(interval);
        ((window + interval - 1) / interval) as usize
    }
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            window_ms: DEFAULT_HISTORY_WINDOW_MS,
            frame_interval_ms: DEFAULT_FRAME_INTERVAL_MS,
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
    /// 容量随 `window_ms ÷ frame_interval_ms` 重算；容量缩小时多出的旧帧在下次
    /// `observe` 时挤出（不在读路径改状态，保持 `snapshot` 纯读）。
    pub fn set_window_ms(&self, window_ms: i64) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.window_ms = window_ms.clamp(MIN_HISTORY_WINDOW_MS, MAX_HISTORY_WINDOW_MS);
    }

    /// 运行时调整帧间隔（来自 poll spec，`None` = 回退缺省间隔）。
    /// 与 `set_window_ms` 一样只改参数、重算容量，不在读路径淘汰。
    pub fn set_frame_interval_ms(&self, interval_ms: Option<i64>) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.frame_interval_ms = interval_ms
            .unwrap_or(DEFAULT_FRAME_INTERVAL_MS)
            .clamp(1, MAX_HISTORY_WINDOW_MS);
    }

    /// 当前窗口时长（毫秒），供 trace / 诊断读取。
    pub fn window_ms(&self) -> i64 {
        self.inner
            .lock()
            .map(|state| state.window_ms)
            .unwrap_or(DEFAULT_HISTORY_WINDOW_MS)
    }

    /// 当前容量（帧数 = 秒数 × 帧率），供 trace / 诊断读取。
    pub fn capacity(&self) -> usize {
        self.inner.lock().map(|state| state.capacity()).unwrap_or(1)
    }

    /// 决策产出后调用：把 `(scene_key, action_group)` 记入滚动窗口。
    ///
    /// 淘汰**只按数量**：`len > 容量` 即从队头挤出。帧数低于容量（卡顿、低频）
    /// 时一帧不踢，全部保留——容量按配置帧率算，不因实际帧少而缩水。
    pub fn observe(&self, scene_key: &str, action_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.frames.push_back(HistoryFrame {
            scene: scene_key.to_string(),
            action: action_key.to_string(),
        });
        let capacity = state.capacity();
        while state.frames.len() > capacity {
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
    /// 看的是**全部已存帧**（数量已被 `observe` 限制在容量内，不按时间过滤）。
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
        let Some(last) = state.frames.back() else {
            return out;
        };
        // 末尾连续同动作数：从后往前数相同 action_key。
        out.repeat_n = state
            .frames
            .iter()
            .rev()
            .take_while(|f| f.action == last.action)
            .count() as i64;
        // 当前场景重访数：已存帧内同场景帧数（末帧是刚观察的本场景，计入重访语义）。
        out.revisit_n = state.frames.iter().filter(|f| f.scene == scene_key).count() as i64;
        // ABAB 振荡：最近 4 帧严格交替且两动作不同。
        let tail: Vec<&str> = state
            .frames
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
    fn capacity_is_window_divided_by_interval() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(1_000);
        h.set_frame_interval_ms(Some(100));
        assert_eq!(h.capacity(), 10);
        h.set_frame_interval_ms(Some(300));
        assert_eq!(h.capacity(), 4, "ceil(1000/300) = 4");
        h.set_window_ms(30_000);
        h.set_frame_interval_ms(Some(150));
        assert_eq!(h.capacity(), 200);
    }

    #[test]
    fn eviction_is_by_count_only_not_time() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(1_000);
        h.set_frame_interval_ms(Some(100)); // 容量 10
        // 帧间隔极大（每帧 10s，远超窗口）：只要没超容量，全部保留，不按时间淘汰。
        for i in 0..10 {
            h.observe("frame", "left");
            let _ = i;
        }
        assert_eq!(h.snapshot("frame").revisit_n, 10);
        // 第 11 帧才挤出最早一帧，仍留 10 帧。
        h.observe("frame", "left");
        assert_eq!(h.snapshot("frame").revisit_n, 10);
    }

    #[test]
    fn sparse_frames_are_kept_when_under_capacity() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(30_000);
        h.set_frame_interval_ms(Some(100)); // 容量 300
        // 卡顿：只来了 4 帧，远低于容量 → 一帧不丢，ABAB 仍能识别。
        for action in ["left", "right", "left", "right"] {
            h.observe("frame", action);
        }
        let facts = h.snapshot("frame");
        assert_eq!(facts.revisit_n, 4);
        assert_eq!(facts.oscillating, 1);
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
    fn cloned_handles_share_state() {
        let h = ReflexDecisionHistory::new();
        let clone = h.clone();
        h.observe("frame", "left");
        assert_eq!(h, clone);
        assert_eq!(clone.snapshot("frame").repeat_n, 1);
        clone.set_window_ms(2_000);
        assert_eq!(h.window_ms(), 2_000);
    }
}
