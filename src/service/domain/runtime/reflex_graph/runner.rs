//! 反射外层图的装配与驱动
//!
//! 从 `ReflexLifecycle::prepare` 已装配好的数据构造 [`ReflexDeps`]，跑一张
//! [`reflex_blueprint`]，最后从共享状态取回 Final 正文与最终结论。
//!
//! 引擎与 awaken / think_round 共用同一台 [`ThinkPathEngine`]；这里不碰
//! BusyGuard / 双通路状态机 / trace 口径——那些由 lifecycle 在图外持有。

use super::blueprint::reflex_blueprint;
use super::deps::ReflexDeps;
use super::nodes::build_nodes;
use super::state::{ReflexRuntime, lock};
use crate::pkg::think_path::{Arbiter, ProviderSet, Stimulus, ThinkPathEngine};
use common::error::{Result, err};
use std::sync::{Arc, Mutex};

/// 驱动一次反射外层图
///
/// 返回 `(final_content, outcome)`：调用方把 `final_content` 写回 lifecycle 供
/// bridge 回写触发者；`outcome` 决定本次 execute 的 Ok/Err。
pub(crate) async fn run(deps: Arc<ReflexDeps>) -> Result<(Option<String>, Result<()>)> {
    let engine = ThinkPathEngine::new(
        reflex_blueprint()?,
        build_nodes(Arc::clone(&deps)),
        Arbiter::deterministic(),
        ProviderSet::new(),
    )?;

    // 反射外层图不需要额外的 context provider：所有素材已在 deps 里 owned。
    // 节点自身产出信号驱动回环，不依赖总线的惰性加载。
    let outcome = engine.run(deps.run_id.clone(), Stimulus::default()).await;

    let (final_content, node_outcome) = {
        let mut state = lock(&deps.runtime)?;
        (state.final_content.clone(), state.outcome.take())
    };

    // 节点直接返回 Err（如 prompt 重建失败）时引擎会 propagate；此时 state 里
    // 可能没有 outcome，用引擎的错误兜底，保证失败不静默。
    match (outcome, node_outcome) {
        (Ok(_), Some(result)) => Ok((final_content, result)),
        (Ok(_), None) => Err(err!(
            Internal,
            "reflex graph 结束但未写入 outcome（可能预算耗尽前无合法候选）"
        )),
        (Err(e), _) => Ok((final_content, Err(e))),
    }
}

/// 组装共享状态（供 lifecycle 构造 deps 用）
pub(crate) fn new_runtime(
    messages: Vec<crate::models::cortex_types::ChatMessage>,
    usage: Arc<Mutex<crate::service::domain::runtime::types::WakeUsage>>,
) -> Arc<Mutex<ReflexRuntime>> {
    Arc::new(Mutex::new(ReflexRuntime::new(messages, usage)))
}
