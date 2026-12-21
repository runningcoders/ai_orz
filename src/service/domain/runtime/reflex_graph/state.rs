//! 跨节点可变状态：反射外层图各节点通过 `Arc<Mutex<..>>` 共享
//!
//! 与 `think_round::state` 同构——图节点是 `'static`，不能借用 `LifecycleTurn`，
//! 于是把「随回环变化的东西」（messages / usage / 轮次 / Final 正文）收敛到这里。
//! 图跑完后由 `runner` 把 `final_content` 取回给 lifecycle。

use crate::models::cortex_types::ChatMessage;
use crate::service::domain::runtime::types::WakeUsage;
use std::sync::{Arc, Mutex, MutexGuard};

/// 一次 Reflex 外层 run 的可变状态
#[derive(Debug)]
pub(crate) struct ReflexRuntime {
    /// 当前一轮要喂给 `run_think_loop` 的 messages（溢出重跑时由 compact 节点重建）
    pub(crate) messages: Vec<ChatMessage>,
    /// 整次旁路思考唯一的用量池（压缩回环与首轮共用，防无限续命）
    pub(crate) usage: Arc<Mutex<WakeUsage>>,
    /// 累计起始轮次（取 results.rounds 与计量表快照的较大值，防倒退）
    pub(crate) start_round: usize,
    /// Final 正文：archive 节点归档后由 runner 取回给 lifecycle 回写触发者
    pub(crate) final_content: Option<String>,
    /// 图的最终结论：节点把成功/失败写这里，runner 跑完取回决定 Ok/Err
    ///
    /// ⚠️ 引擎对 `NodeSignal::Fail` 只做 trace 标记、照常仲裁下一跳，不会自动
    /// 把图变成 `Err`。真正的失败语义必须经此字段由 runner 转成 `Err`。
    pub(crate) outcome: Option<common::error::Result<()>>,
}

impl ReflexRuntime {
    pub(crate) fn new(messages: Vec<ChatMessage>, usage: Arc<Mutex<WakeUsage>>) -> Self {
        Self {
            messages,
            usage,
            start_round: 0,
            final_content: None,
            outcome: None,
        }
    }
}

/// 取状态锁：锁中毒属于编程错误，直接中止本次思考
pub(crate) fn lock(
    state: &Arc<Mutex<ReflexRuntime>>,
) -> common::error::Result<MutexGuard<'_, ReflexRuntime>> {
    state
        .lock()
        .map_err(|_| common::error::err!(Internal, "reflex graph state lock poisoned"))
}
