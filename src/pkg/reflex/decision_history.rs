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
//! ⚠️ 选帧是**时间 + 数量双重策略**：优先取 `window_ms`（默认 30 秒）内的帧；
//! 若时间窗口内不足 `MIN_HISTORY_FRAMES` 帧（如决策后停顿、poll 间隔被调大），
//! 就往前补足到该帧数。停顿时「前 30 秒」可能只有两三帧，`hist_oscillating`
//! 这类判据会失灵——补帧保证最小上下文。大脑改 `artifact.json` 的
//! `history_window_ms` 即热更新（与 poll 间隔同一套机制）。
//! 存储层**只按时间淘汰**：新帧进来，队头帧龄 > `window_ms` 即出队，
//! 但至少保留 `MIN_HISTORY_FRAMES` 帧（停顿时窗口内可能只剩几帧，保底供补帧）。
//! 保留帧数 = `window_ms ÷ 实际帧间隔`，高频几千帧、低频几帧，自然算出，
//! 不设拍脑袋的帧数上限。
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
/// 最小历史帧数：时间窗口内不足这些帧时，从更早的帧补足。
/// 覆盖 ABAB（4 帧）加数轮重试；停顿或 poll 调稀时保证判据仍有足够上下文。
pub const MIN_HISTORY_FRAMES: usize = 16;
// 无帧数硬上限：保留多少帧由 `window_ms ÷ 实际帧间隔` 自然算出。
// 高频（10ms）30 秒窗口留 3000 帧，低频（1000ms）只留 30 帧，
// 既不拍魔法数字，也不会让帧数提前截断时间窗口。
// 内存有界由时间窗口 + 保底帧数共同保证。

/// 一帧历史聚合量：全部是规则集 `Check` 可读的顶层标量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFacts {
    /// 末尾连续相同 `action_key` 的帧数（含最新一帧；0 = 无历史）
    pub repeat_n: i64,
    /// 最近 4 帧呈现 `A→B→A→B` 且 A≠B 时为 1
    pub oscillating: i64,
    /// 当前场景在选帧范围（时间窗口优先，不足则补更早帧）内的出现次数（含最新一帧）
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
    /// ⚠️ 调小立即生效（snapshot 按新时长过滤）；调大后已被时间淘汰的旧帧
    /// 不会回来（存储层按时间删帧），只影响后续新帧。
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
    /// 淘汰按时间：队头帧龄 > `window_ms` 即出队，**但至少留 `MIN_HISTORY_FRAMES`
    /// 帧**（停顿时窗口内可能只剩几帧，保底作补帧来源）。保留帧数因此 =
    /// `window_ms ÷ 实际帧间隔`，高频自然几千帧、低频几帧，不由魔法数字截断。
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
        while state.frames.len() > MIN_HISTORY_FRAMES
            && state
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
    /// 选帧是**时间 + 数量双重策略**：先数窗口内（帧龄 ≤ `window_ms`）的帧数，
    /// 少于 `MIN_HISTORY_FRAMES` 就从更早的帧补足到该帧数（保底帧由 `observe` 保留）。
    /// 停顿时窗口内可能只有两三帧，补帧保证判据有最小上下文。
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
        let recent_n = state
            .frames
            .iter()
            .filter(|f| now_ms.saturating_sub(f.at_ms) <= window_ms)
            .count();
        let take_n = recent_n.max(MIN_HISTORY_FRAMES).min(state.frames.len());
        let skip = state.frames.len() - take_n;
        let frames: Vec<&HistoryFrame> = state.frames.iter().skip(skip).collect();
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
    fn short_window_backfills_older_frames_up_to_minimum() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(1_000);
        h.observe("frame", "left", 1000);
        h.observe("frame", "left", 1500);
        h.observe("frame", "right", 2100);
        // 窗口内只剩 1500/2100 两帧，不足 MIN_HISTORY_FRAMES → 补上 1000ms 那帧。
        let facts = h.snapshot("frame", 2100);
        assert_eq!(facts.revisit_n, 3);
        assert_eq!(facts.repeat_n, 1);
        // 3 帧少于保底 16，未被时间淘汰：调大窗口后仍参与。
        h.set_window_ms(3_000);
        assert_eq!(h.snapshot("frame", 2100).revisit_n, 3);
    }

    #[test]
    fn enough_recent_frames_do_not_pull_older_ones() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(1_000);
        // 窗口外 20 帧是别的场景；窗口内 20 帧是 frame。
        for i in 0..20 {
            h.observe("other", "left", 1_000 + i as i64 * 100);
        }
        for i in 0..20 {
            h.observe("frame", "right", 3_000 + i as i64 * 50);
        }
        // 窗口内 20 帧 ≥ MIN_HISTORY_FRAMES → 不补更早帧，恰好取 20 帧。
        let facts = h.snapshot("frame", 3_950);
        assert_eq!(facts.revisit_n, 20);
        assert_eq!(facts.repeat_n, 20);
    }

    #[test]
    fn paced_abab_still_oscillates_via_backfill() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(500);
        // ABAB 四帧每帧间隔 10 秒（走一步停一会儿）：窗口内只有末帧，
        // 补帧后仍能识别来回重试。
        for (i, action) in ["left", "right", "left", "right"].into_iter().enumerate() {
            h.observe("frame", action, 1_000 + i as i64 * 10_000);
        }
        assert_eq!(h.snapshot("frame", 31_000).oscillating, 1);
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
    fn high_frequency_keeps_all_frames_in_window() {
        let h = ReflexDecisionHistory::new();
        // 10ms 一帧、窗口 1s → 100 帧全留，不被任何魔法数字截断。
        h.set_window_ms(1_000);
        for i in 0..100 {
            h.observe("frame", "left", 1_000 + i as i64 * 10);
        }
        let facts = h.snapshot("frame", 1_990);
        assert_eq!(facts.revisit_n, 100);
        assert_eq!(facts.repeat_n, 100);
    }

    #[test]
    fn time_eviction_keeps_minimum_frames_as_backfill_source() {
        let h = ReflexDecisionHistory::new();
        h.set_window_ms(1_000);
        // 每帧间隔 10s，远超窗口；但保底帧数不被删，作为补帧来源。
        for i in 0..MIN_HISTORY_FRAMES + 8 {
            h.observe("frame", "left", 1_000 + i as i64 * 10_000);
        }
        let now = 1_000 + (MIN_HISTORY_FRAMES + 7) as i64 * 10_000;
        // 存储层保底留 MIN_HISTORY_FRAMES 帧，snapshot 全部取用。
        assert_eq!(
            h.snapshot("frame", now).revisit_n,
            MIN_HISTORY_FRAMES as i64
        );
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
