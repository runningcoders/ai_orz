//! Reflex 会话绑定的任务上下文（纯值对象，pkg 侧可持有）。
//!
//! 进入 reflex 模式时由 domain 分配 project_id / task_id 并注入宿主，作为专注通路自身的
//! 上下文：专注通路只承接**显式携带并匹配该绑定**的消息；未声明上下文的消息留在常规
//! 通路，不再由绑定兜底。pkg 只搬运这些 id，不解释任务语义，也不反向依赖 domain / dal。

/// 一条 reflex 会话的项目 / 任务归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflexContext {
    /// 产物硬绑定项目（`artifacts.project_id NOT NULL`），必须是真实项目 id，
    /// 不能用 `__default__` 查询哨兵。
    pub project_id: String,
    /// 本次 reflex 会话的宿主任务；旁路大脑可在该项目下为不同游戏再建任务。
    pub task_id: String,
    /// 归属用户：产物工具要求 `ctx.uid()` 非空，System 身份的旁路 ctx 从这里补。
    pub user_id: String,
    /// 组织归属：旁路 ctx 发消息 / 落库必须带 organization_id，否则消息
    /// 落成 NULL，刷新后会被按组织隔离的列表查询过滤掉（仅实时推送可见）。
    /// 测试或旧调用方可为空串，系统 ctx 构造时按「非空才写入」处理。
    pub organization_id: String,
}

impl ReflexContext {
    pub fn new(
        project_id: impl Into<String>,
        task_id: impl Into<String>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            project_id: project_id.into(),
            task_id: task_id.into(),
            user_id: user_id.into(),
            organization_id: String::new(),
        }
    }

    /// 补上组织归属（来自进入 reflex 时的请求上下文）。
    pub fn with_organization_id(mut self, organization_id: impl Into<String>) -> Self {
        self.organization_id = organization_id.into();
        self
    }

    /// 消息是否属于本会话上下文（隔离判据，消费端与增量收件箱共用）。
    ///
    /// 专注通路只处理专注上下文：消息必须**显式携带且两侧都匹配**绑定的
    /// `project_id` / `task_id`。未声明（NULL / 空串）不再视为命中，交由常规通路处理
    /// （两条通路各管各的）。
    pub fn accepts(&self, project_id: Option<&str>, task_id: Option<&str>) -> bool {
        if self.project_id.is_empty() || self.task_id.is_empty() {
            return false;
        }
        Self::accepts_values(
            Some(&self.project_id),
            Some(&self.task_id),
            project_id,
            task_id,
        )
    }

    /// 无绑定对象时的同款判据（增量收件箱从触发信号里拿期望值）。
    ///
    /// `expected` 缺失/空串表示调用方未声明期望上下文（不启用过滤）；一旦声明，消息侧
    /// 必须显式携带同一个值才算命中。
    pub fn accepts_values(
        expected_project: Option<&str>,
        expected_task: Option<&str>,
        project_id: Option<&str>,
        task_id: Option<&str>,
    ) -> bool {
        fn matches(expected: Option<&str>, actual: Option<&str>) -> bool {
            match expected.filter(|e| !e.is_empty()) {
                None => true,
                Some(e) => actual.is_some_and(|a| a == e),
            }
        }
        matches(expected_project, project_id) && matches(expected_task, task_id)
    }
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
