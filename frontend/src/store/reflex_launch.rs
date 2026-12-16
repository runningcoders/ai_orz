//! 专注模式启动弹窗的全局状态
//!
//! 所有进入专注模式的入口（workspace 深链、任务卡片、运行时面板、dock）只投递一个
//! [`ReflexLaunchRequest`]，由应用根挂载的 `ReflexLaunchModal` 统一处理：锁定反射项目、
//! 选择任务上下文、拦截「已在 Reflex 想换任务」的切换冲突。

use dioxus::prelude::*;

/// 一次专注模式启动请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflexLaunchRequest {
    /// 目标 Agent（反射项目按 Agent 唯一）。
    pub agent_id: String,
    /// 入口自带的任务上下文 `(project_id, task_id)`；两者同时有值才算「预选」。
    ///
    /// 任务卡片入口自带，弹窗会优先用它锁定项目并预选任务；其余入口（深链 /
    /// 运行时面板 / dock）没有预选，由弹窗按 `kind=reflex + 负责人 Agent` 反查反射项目。
    /// ⚠️ 必须与后端 `explicit_reflex_context` 的成对契约一致：缺一即按未指定处理。
    pub preset: Option<(String, String)>,
}

impl ReflexLaunchRequest {
    /// 无预选上下文（深链 / 运行时面板 / dock）：弹窗自行反查反射项目。
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            preset: None,
        }
    }

    /// 带任务上下文（任务卡片）：project_id 与 task_id 成对传入，弹窗直接使用。
    pub fn with_task(
        agent_id: impl Into<String>,
        project_id: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            preset: Some((project_id.into(), task_id.into())),
        }
    }
}

/// 全局弹窗状态：`None` = 当前没有弹窗。
pub type ReflexLaunchState = Option<ReflexLaunchRequest>;

/// 应用根提供状态（只调用一次）。
pub fn use_provide_reflex_launch() -> Signal<ReflexLaunchState> {
    use_context_provider(|| Signal::new(None))
}

/// 读取全局状态（必须在 provider 之后调用）。
pub fn use_reflex_launch() -> Signal<ReflexLaunchState> {
    use_context()
}
