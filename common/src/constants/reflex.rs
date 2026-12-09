//! Reflex 工作区项目识别判据
//!
//! 进入 Reflex 模式时，`ensure_reflex_project` 按 (user, agent) 复用一个宿主项目，
//! 承载游戏任务与产物快照。这类项目由 Reflex 自己的 poll 循环驱动，**不参与
//! 常规「项目停滞巡检」催办**（见 `scheduler::handle_project_followup`）——给它
//! 发跟进通知既不会推进游戏，还会把无关消息塞进反射会话。
//!
//! 前后端都需要识别它（前端限入口/图标，后端限巡检/催办），判据下沉本模块，
//! 避免两份实现漂移。⚠️ 名字前缀与 tag 任一命中即认定，兼容早期未打 tag 的存量项目。

/// 反射项目名前缀（`Reflex · {agent_id}`）
pub const REFLEX_PROJECT_NAME_PREFIX: &str = "Reflex · ";

/// 反射项目标签（项目创建时写入 `tags`）
pub const REFLEX_PROJECT_TAG: &str = "reflex";

/// 反射项目名（与后端 `ensure_reflex_project` 同源）
pub fn reflex_project_name(agent_id: &str) -> String {
    format!("{REFLEX_PROJECT_NAME_PREFIX}{agent_id}")
}

/// 是否为 Reflex 工作区项目
pub fn is_reflex_project(name: &str, tags: &[String]) -> bool {
    name.starts_with(REFLEX_PROJECT_NAME_PREFIX) || tags.iter().any(|t| t == REFLEX_PROJECT_TAG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_by_name_or_tag() {
        let name = reflex_project_name("agent-1");
        assert_eq!(name, "Reflex · agent-1");
        assert!(is_reflex_project(&name, &[]), "名字前缀应命中");
        assert!(is_reflex_project(
            "普通项目",
            &["other".into(), REFLEX_PROJECT_TAG.into()]
        ));
        assert!(!is_reflex_project("普通项目", &[]));
        assert!(!is_reflex_project("Reflex笔记 · 不是工作区", &[]));
    }
}
