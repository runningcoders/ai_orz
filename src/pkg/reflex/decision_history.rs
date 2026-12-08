//! 反射会话内「同场景连续请求小脑」计数。
//!
//! 脚本化后跨帧观察、振荡检测、重复计数全部由脚本用 `mem_*` 自己维护，
//! 这里只保留一件框架侧仍需知道的事：**当前场景已经连续问过几次小脑**。
//! 同场景问够 [`STRATEGY_STUCK_CEREBELLUM_N`] 次还没脱身，就别再问了——
//! 直接用脚本给的兜底动作，避免脚本退化成「拿不准就问模型」的定时器。
//!
//! ⚠️ 边界：只做会话内计数，不落盘、不进 LLM 上下文、不做场景投影；
//! 场景键由脚本的 `scene` 字段给出（缺省回退 `source:kind`）。句柄 `Clone`
//! 共享同一份内存，生命周期与 ReflexSession 严格一致，禁建 static 表。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 同场景连续问够次数就不再问：直接用脚本的兜底动作。
pub const STRATEGY_STUCK_CEREBELLUM_N: i64 = 2;

#[derive(Debug, Default)]
struct HistoryState {
    /// 当前场景的连续小脑请求计数。场景指纹一变就清空重计。
    cerebellum_by_scene: HashMap<String, i64>,
    /// 上一次请求小脑的场景；用于识别「场景离开又回来」应重新计数。
    last_scene: Option<String>,
}

/// 会话内共享的场景计数句柄；clone 出的句柄指向同一份内存。
#[derive(Clone, Debug, Default)]
pub struct ReflexDecisionHistory {
    inner: Arc<Mutex<HistoryState>>,
}

impl ReflexDecisionHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求小脑时 +1：只累计**当前场景的连续驻留**，换场景即清零重计。
    pub fn note_cerebellum(&self, scene_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if state.last_scene.as_deref() != Some(scene_key) {
            state.cerebellum_by_scene.clear();
            state.last_scene = Some(scene_key.to_string());
        }
        *state
            .cerebellum_by_scene
            .entry(scene_key.to_string())
            .or_default() += 1;
    }

    /// 当前场景已连续请求小脑的次数（只读，不改写状态）。
    pub fn scene_cerebellum_count(&self, scene_key: &str) -> i64 {
        self.inner
            .lock()
            .ok()
            .and_then(|state| state.cerebellum_by_scene.get(scene_key).copied())
            .unwrap_or(0)
    }

    /// 大脑介入后清零当前场景计数：新策略要重新给一次机会，不能一发布就带着旧计数再拦。
    pub fn clear_scene(&self, scene_key: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.cerebellum_by_scene.clear();
        if state.last_scene.as_deref() == Some(scene_key) {
            state.last_scene = None;
        }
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
    fn fresh_counter_is_zero() {
        let h = ReflexDecisionHistory::new();
        assert_eq!(h.scene_cerebellum_count("frame"), 0);
    }

    #[test]
    fn cerebellum_count_resets_when_scene_changes() {
        let h = ReflexDecisionHistory::new();
        h.note_cerebellum("frame|player_x=3");
        h.note_cerebellum("frame|player_x=3");
        assert_eq!(h.scene_cerebellum_count("frame|player_x=3"), 2);
        // 场景离开（态势变了）：旧计数作废，重新从 1 计。
        h.note_cerebellum("frame|player_x=4");
        assert_eq!(h.scene_cerebellum_count("frame|player_x=4"), 1);
        assert_eq!(h.scene_cerebellum_count("frame|player_x=3"), 0);
    }

    #[test]
    fn clear_scene_resets_only_current_scene() {
        let h = ReflexDecisionHistory::new();
        h.note_cerebellum("frame|a=1");
        h.note_cerebellum("frame|a=1");
        assert_eq!(h.scene_cerebellum_count("frame|a=1"), 2);
        h.clear_scene("frame|a=1");
        assert_eq!(h.scene_cerebellum_count("frame|a=1"), 0);
        // 清除后下一次判定从 1 重新计。
        h.note_cerebellum("frame|a=1");
        assert_eq!(h.scene_cerebellum_count("frame|a=1"), 1);
    }

    #[test]
    fn cloned_handles_share_state() {
        let h = ReflexDecisionHistory::new();
        let clone = h.clone();
        assert_eq!(h, clone);
        h.note_cerebellum("frame");
        assert_eq!(clone.scene_cerebellum_count("frame"), 1);
    }
}
