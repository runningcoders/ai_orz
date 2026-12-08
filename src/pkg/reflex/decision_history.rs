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
//! - 场景键 = 场景指纹（`scene_fingerprint`：`kind` + payload 标量摘要），
//!   不是恒定的 `signal.kind`：一局内 kind 往往不变，只有态势变了才算离开场景。
//!   决策前 facts 注入时用不上本帧决策结果，故场景键不能依赖 action_key。
//! - 小脑计数在**升级小脑时** +1，且只累计**当前场景的连续驻留**：场景指纹一变
//!   就清零重计，大脑介入后也由调用方 `clear_scene` 重计，避免大脑改完规则后
//!   旧计数立刻再次触发。连续两次同场景仍走小脑 ⇒ 策略卡住，升级大脑。
//! - ⚠️ 行为指纹计数（`scene_action_cerebellum_n`）：小脑**产出决策后**记录
//!   `(场景指纹, 整组动作键)`，连续同场景同动作才累加；换招或换场景即重置为 1。
//!   判定时读它：=1 时注入「上次选的动作没用」反馈让小脑换招；≥2 说明带反馈
//!   重判后仍选同一个 ⇒ 升级大脑。避免「积极换招」被场景计数误判成卡住。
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

/// 连续同动作帧数达到此值即视为「重复」：即使规则集意见明确，也强制问小脑，
/// 让小脑给个新动作逃离循环。3 帧是下限——2 帧常见于正常连走，不算卡住。
pub const REPEAT_ESCAPE_N: i64 = 3;

/// 同一场景 + 同一行为指纹连续小脑判定达到此次仍未脱离 ⇒ 升级大脑。
/// 场景指纹或整组动作键一变就清零重计，所以「带反馈换招后还是同一动作」才算卡住。
pub const STRATEGY_STUCK_CEREBELLUM_N: i64 = 2;

/// 同场景同行为连续判定达到此值（=1）时，向小脑注入「上次选的这个没用」反馈，
/// 引导它换一个不同动作；真正升级大脑要等反馈后仍重复（见 `STRATEGY_STUCK_CEREBELLUM_N`）。
pub const CEREBELLUM_RETRY_FEEDBACK_N: i64 = 1;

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
    /// 当前场景 + 当前待选行为指纹的连续小脑判定次数（判定前读，本帧动作尚未产出）。
    /// 由上次产出动作的 `observe_cerebellum_action` 维护：换招或换场景即重置为 1。
    pub scene_action_cerebellum_n: i64,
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
    /// 当前场景的小脑判定次数；场景指纹变化时清零重计。
    cerebellum_by_scene: HashMap<String, i64>,
    /// 上一次升级小脑时的场景指纹；用于识别「场景离开又回来」应重新计数。
    last_cerebellum_scene: Option<String>,
    /// 上次小脑**产出**的真实游戏动作指纹（整组动作键 join），以及它所属场景。
    /// 只在小脑正常 Pick 真实动作时写；升级哨兵 / 降级回退不写。
    last_cerebellum_action: Option<(String, String)>,
    /// 同场景 + 同动作指纹的连续小脑判定次数（含上次产出那次）。
    scene_action_cerebellum_n: i64,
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
            last_cerebellum_scene: None,
            last_cerebellum_action: None,
            scene_action_cerebellum_n: 0,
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

    /// 升级小脑时调用：当前场景的判定次数 +1。
    ///
    /// ⚠️ 只累计**当前场景的连续驻留**：场景指纹一变就清空旧计数、从 1 重计。
    /// 「判了两次还没离开这个场景」才升级大脑；中间离开过就不算连续卡住。
    pub fn note_cerebellum(&self, scene_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if state.last_cerebellum_scene.as_deref() != Some(scene_key) {
            // 场景变了：旧场景的驻留计数全部作废，重新计一轮。
            state.cerebellum_by_scene.clear();
            state.last_cerebellum_scene = Some(scene_key.to_string());
        }
        *state
            .cerebellum_by_scene
            .entry(scene_key.to_string())
            .or_default() += 1;
    }

    /// 小脑正常 Pick 真实游戏动作产出后调用：记录行为指纹，累计同场景同行为次数。
    ///
    /// ⚠️ 与 `note_cerebellum` 的差别：那个是「升级小脑时 +1」（判定前，本帧动作未知），
    /// 这个是「小脑选完动作后」（判定后，才有整组动作键）。行为指纹 = 整组动作键 join，
    /// 场景或动作任一变化就重置为 1，所以「小脑换招」能打断卡住计数。
    pub fn observe_cerebellum_action(&self, scene_key: &str, action_group: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        let same = state
            .last_cerebellum_action
            .as_ref()
            .is_some_and(|(scene, action)| scene == scene_key && action == action_group);
        state.scene_action_cerebellum_n = if same {
            state.scene_action_cerebellum_n + 1
        } else {
            1
        };
        state.last_cerebellum_action = Some((scene_key.to_string(), action_group.to_string()));
    }

    /// 上次小脑产出的真实动作指纹（供判定前的 trace detail 归因，不参与规则判定）。
    pub fn last_cerebellum_action(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|state| {
            state
                .last_cerebellum_action
                .as_ref()
                .map(|(_, a)| a.clone())
        })
    }

    /// 大脑介入升级后调用：清零当前场景的驻留计数，重新计一轮。
    pub fn clear_scene(&self, scene_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.cerebellum_by_scene.clear();
        if state.last_cerebellum_scene.as_deref() == Some(scene_key) {
            state.last_cerebellum_scene = None;
        }
        // 行为指纹计数同步清零：大脑改完策略后，同场景同动作要重新给一次换招机会。
        if state
            .last_cerebellum_action
            .as_ref()
            .is_some_and(|(scene, _)| scene == scene_key)
        {
            state.last_cerebellum_action = None;
            state.scene_action_cerebellum_n = 0;
        }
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
            // 只有上次产出动作的场景与当前查询场景一致时，行为计数才有效；
            // 场景刚切换 → 沿用旧动作计数会误判，返回 0 让小脑先正常判一次。
            scene_action_cerebellum_n: state
                .last_cerebellum_action
                .as_ref()
                .filter(|(scene, _)| scene == scene_key)
                .map(|_| state.scene_action_cerebellum_n)
                .unwrap_or(0),
            ..Default::default()
        };
        let Some(last) = state.frames.back() else {
            return out;
        };
        // 末尾连续同动作数：从后往前数相同 action_key，且**必须属于同一场景**。
        // 连续移动时场景指纹每帧都变，动作相同不等于卡住；只看同态势内的重复。
        out.repeat_n = state
            .frames
            .iter()
            .rev()
            .take_while(|f| f.action == last.action && f.scene == last.scene)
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
    fn repeat_counts_only_within_same_scene() {
        let h = ReflexDecisionHistory::new();
        h.observe("frame|player_x=3", "left");
        h.observe("frame|player_x=3", "left");
        // 位置变了 = 场景变了：连续移动不能算“卡住”，repeat 从新场景重新数。
        h.observe("frame|player_x=2", "left");
        assert_eq!(h.snapshot("frame|player_x=2").repeat_n, 1);
        h.observe("frame|player_x=2", "left");
        assert_eq!(h.snapshot("frame|player_x=2").repeat_n, 2);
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
    fn cerebellum_count_resets_when_scene_changes() {
        let h = ReflexDecisionHistory::new();
        h.note_cerebellum("frame|player_x=3");
        h.note_cerebellum("frame|player_x=3");
        assert_eq!(h.snapshot("frame|player_x=3").scene_cerebellum_n, 2);
        // 场景离开（态势变了）：旧计数作废，重新从 1 计。
        h.note_cerebellum("frame|player_x=4");
        assert_eq!(h.snapshot("frame|player_x=4").scene_cerebellum_n, 1);
        assert_eq!(h.snapshot("frame|player_x=3").scene_cerebellum_n, 0);
    }

    #[test]
    fn cerebellum_count_clear_scene_resets_only_current() {
        let h = ReflexDecisionHistory::new();
        h.note_cerebellum("frame|a=1");
        h.note_cerebellum("frame|a=1");
        assert_eq!(h.snapshot("frame|a=1").scene_cerebellum_n, 2);
        h.clear_scene("frame|a=1");
        assert_eq!(h.snapshot("frame|a=1").scene_cerebellum_n, 0);
        // 清除后下一次判定从 1 重新计。
        h.note_cerebellum("frame|a=1");
        assert_eq!(h.snapshot("frame|a=1").scene_cerebellum_n, 1);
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
    fn scene_action_count_accumulates_only_when_action_repeats() {
        let h = ReflexDecisionHistory::new();
        h.observe_cerebellum_action("frame|a=1", "left,attack");
        assert_eq!(h.snapshot("frame|a=1").scene_action_cerebellum_n, 1);
        // 同场景同动作 ⇒ 累加
        h.observe_cerebellum_action("frame|a=1", "left,attack");
        assert_eq!(h.snapshot("frame|a=1").scene_action_cerebellum_n, 2);
        // 换招 ⇒ 重置为 1（小脑成功逃离，不算卡住）
        h.observe_cerebellum_action("frame|a=1", "right");
        assert_eq!(h.snapshot("frame|a=1").scene_action_cerebellum_n, 1);
        // 换场景 ⇒ 旧场景读到 0，新场景从 1 起
        h.observe_cerebellum_action("frame|a=2", "right");
        assert_eq!(h.snapshot("frame|a=1").scene_action_cerebellum_n, 0);
        assert_eq!(h.snapshot("frame|a=2").scene_action_cerebellum_n, 1);
        assert_eq!(h.last_cerebellum_action().as_deref(), Some("right"));
    }

    #[test]
    fn clear_scene_resets_action_count_for_that_scene_only() {
        let h = ReflexDecisionHistory::new();
        h.observe_cerebellum_action("frame|a=1", "left");
        h.observe_cerebellum_action("frame|a=1", "left");
        assert_eq!(h.snapshot("frame|a=1").scene_action_cerebellum_n, 2);
        h.clear_scene("frame|a=1");
        assert_eq!(h.snapshot("frame|a=1").scene_action_cerebellum_n, 0);
        assert_eq!(h.last_cerebellum_action(), None);
        // 其他场景不受影响
        h.observe_cerebellum_action("frame|a=2", "up");
        h.clear_scene("frame|a=1");
        assert_eq!(h.snapshot("frame|a=2").scene_action_cerebellum_n, 1);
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
