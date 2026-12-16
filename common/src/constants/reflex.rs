//! Reflex 工作区项目命名常量与创建辅助
//!
//! 进入 Reflex 模式时，`ensure_reflex_project` 按 (user, agent) 复用一个宿主项目，
//! 承载游戏任务与产物快照。这类项目由 Reflex 自己的 poll 循环驱动，**不参与
//! 常规「项目停滞巡检」催办**（见 `scheduler::handle_project_followup`）。
//!
//! 项目类型由 `projects.kind`（`ProjectKind::Reflex`）唯一决定；名字前缀仅作
//! 展示/命名约定，tags 不再承担类型判据。`REFLEX_PROJECT_TAG` 仍用于反射宿主
//! 任务的标签。

/// 反射项目名前缀（`Reflex · {agent_id}`，仅命名约定，不作类型判据）
pub const REFLEX_PROJECT_NAME_PREFIX: &str = "Reflex · ";

/// 反射任务标签（用于 Reflex 宿主任务，不作项目类型判据）
pub const REFLEX_PROJECT_TAG: &str = "reflex";

/// 反射项目名（与后端 `ensure_reflex_project` 同源）
pub fn reflex_project_name(agent_id: &str) -> String {
    format!("{REFLEX_PROJECT_NAME_PREFIX}{agent_id}")
}
