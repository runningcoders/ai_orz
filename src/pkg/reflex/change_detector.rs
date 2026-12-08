//! 反射关键帧的「明显变化」检测（每帧只做一次，落盘与 SSE 共用结果）。
//!
//! 高频刺激下绝大多数帧的 `kind` 与决策动作都和上一帧相同，这类帧不值得单独
//! 落盘/推送。检测器在会话内持有上一帧的 `(kind, action_key)` 基线：任一改变
//! 即判为 change 帧，作为独立的关键帧类型推 SSE 并写一份 trace（不受 3 秒抽样窗口限制）。
//!
//! ⚠️ 判定必须在 domain 产出 action_key 之后、写 trace 之前完成一次，结果随
//! [`crate::pkg::reflex::decision::ReflexTraceContext`] 下传给 SSE 分类，避免两边
//! 口径错位。首帧只立基线、不报变化（此时没有上一帧可比）。

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// 一帧相对上一帧的变化结果：kind 突变 / 动作切换可同时命中。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReflexChange {
    /// `signal.kind` 改变：重要事件触发（如 `frame` → `enemy_near`）
    pub kind_changed: bool,
    /// 最终决策的 `action_key` 改变：运动状态切换
    pub action_changed: bool,
}

impl ReflexChange {
    /// 任一维度改变即视为关键变化帧。
    pub fn is_change(self) -> bool {
        self.kind_changed || self.action_changed
    }

    /// 写进 trace detail 的稳定原因串。
    pub fn reason(self) -> &'static str {
        match (self.kind_changed, self.action_changed) {
            (true, true) => "kind+action",
            (true, false) => "kind",
            (false, true) => "action",
            (false, false) => "none",
        }
    }
}

#[derive(Debug, Default)]
struct ChangeState {
    last_kind: Option<String>,
    last_action: Option<String>,
}

/// 会话内共享的变化检测器句柄，clone 出的句柄指向同一份基线。
#[derive(Clone, Debug, Default)]
pub struct ReflexChangeDetector {
    inner: Arc<Mutex<ChangeState>>,
}

impl ReflexChangeDetector {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ChangeState::default())),
        }
    }

    /// 用本帧的 `(kind, action_key)` 与上一帧比较并刷新基线。
    /// 首帧只立基线、返回 `default`（无变化）。
    pub fn observe(&self, kind: &str, action_key: &str) -> ReflexChange {
        let Ok(mut state) = self.inner.lock() else {
            return ReflexChange::default();
        };
        let change = ReflexChange {
            kind_changed: state.last_kind.as_deref().is_some_and(|last| last != kind),
            action_changed: state
                .last_action
                .as_deref()
                .is_some_and(|last| last != action_key),
        };
        state.last_kind = Some(kind.to_string());
        state.last_action = Some(action_key.to_string());
        change
    }
}

/// `ReflexTraceContext` 带 `PartialEq/Eq` derive，检测器按句柄身份比较。
impl PartialEq for ReflexChangeDetector {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for ReflexChangeDetector {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_frame_only_sets_baseline() {
        let d = ReflexChangeDetector::new();
        assert_eq!(
            d.observe("frame", "game_action_wait"),
            ReflexChange::default()
        );
        assert!(!ReflexChange::default().is_change());
    }

    #[test]
    fn kind_and_action_changes_are_detected_independently() {
        let d = ReflexChangeDetector::new();
        d.observe("frame", "game_action_wait");
        assert_eq!(
            d.observe("enemy_near", "game_action_wait"),
            ReflexChange {
                kind_changed: true,
                action_changed: false,
            }
        );
        assert_eq!(
            d.observe("enemy_near", "game_action_move.up"),
            ReflexChange {
                kind_changed: false,
                action_changed: true,
            }
        );
        assert_eq!(
            d.observe("frame", "game_action_move.up"),
            ReflexChange {
                kind_changed: true,
                action_changed: false,
            }
        );
    }

    #[test]
    fn both_changed_and_reason_string() {
        let d = ReflexChangeDetector::new();
        d.observe("frame", "game_action_wait");
        let change = d.observe("enemy_near", "game_action_move.up");
        assert!(change.is_change());
        assert_eq!(change.reason(), "kind+action");
    }

    #[test]
    fn cloned_handles_share_the_baseline() {
        let d = ReflexChangeDetector::new();
        let clone = d.clone();
        d.observe("frame", "game_action_wait");
        assert_eq!(d, clone, "clone 是同一句柄");
        assert_eq!(
            clone.observe("frame", "game_action_wait"),
            ReflexChange::default(),
            "clone 写基线后 d 应看到同一份"
        );
        assert_eq!(
            d.observe("frame", "game_action_wait"),
            ReflexChange::default()
        );
    }
}
