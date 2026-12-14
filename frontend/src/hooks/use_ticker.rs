//! 通用周期器 hook：把「每隔 N 毫秒做一件事」收成单例、可取消的循环。
//!
//! # 为什么要有这一层
//!
//! 在 Dioxus 渲染函数体内裸 `spawn(async { loop { ...; signal.set(..) } })` 是
//! 指数累积的经典陷阱：`signal.set()` 触发重渲染 → 重渲染又跑一遍函数体 →
//! 再 spawn 一条新循环 → 1→2→4→8... 把主线程淹没。此前通话面板的时长显示
//! 几分钟跳到 8 小时、页面假死，根因就在这里。
//!
//! 本 hook 用 [`use_future`] 把循环挂在组件生命周期上：
//! - **单例**：future 只在挂载时建一次，重渲染不会新建；
//! - **卸载即取消**：组件 drop 时 future 一并取消，不泄漏；
//! - **自恢复**：每轮回调由业务自己读最新 state 决定是否干活，因此挂断 / 重拨
//!   无需重启 future（比「非活跃就 break」更强 —— break 后循环永久不再启动）。
//!
//! # 用法
//!
//! ```ignore
//! use_ticker(1_000, move || {
//!     if !dialer.read().is_connected() { return; }
//!     elapsed.set(call::advance_elapsed(&elapsed.read(), ...));
//! });
//! ```
//!
//! 回调必须**廉价且不阻塞**：它在每个 tick 被调用，空闲时应当只做一次 signal
//! read 就 early-return。需要 await 的编排请在回调里 `spawn`，不要在这里等。

use dioxus::prelude::*;

/// 挂载一个周期为 `interval_ms` 的单例循环。
///
/// `on_tick` 在每次 tick 被调用；它应捕获 `Copy` 的 Signal 并自行读取最新状态。
/// 本 hook 不提供「停止 / 重启」开关——停止语义交给业务回调自行判断（见模块文档）。
pub fn use_ticker<F>(interval_ms: u32, on_tick: F)
where
    F: FnMut() + Clone + 'static,
{
    // use_future 的闭包是 FnMut，重启时会再调用；on_tick 需 Clone 以便每次
    // 重启拿一份独立副本。单例由 use_future 保证：重渲染不会重新调用本闭包。
    use_future(move || {
        let mut on_tick = on_tick.clone();
        async move {
            loop {
                gloo_timers::future::TimeoutFuture::new(interval_ms).await;
                on_tick();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    /// 守卫：本 hook 必须由 use_future 持有循环，且不得在渲染体内裸 spawn——
    /// 否则「指数累积」的根因会从基建层重新漏回业务。
    #[test]
    fn ticker_is_a_single_use_future_loop() {
        let src = include_str!("use_ticker.rs");
        // 只取函数体：模块文档也在讲「裸 spawn」这个反模式，若扫描整段源码，
        // 断言自身的字面量会命中文档（自指恒假）。
        let body = src
            .split("pub fn use_ticker")
            .nth(1)
            .and_then(|rest| rest.split("#[cfg(test)]").next())
            .unwrap_or("");
        assert!(
            body.contains("use_future(move ||"),
            "周期器必须挂在 use_future 上（单例 + 卸载取消）"
        );
        assert!(
            body.contains("TimeoutFuture::new(interval_ms)"),
            "每轮必须由超时 future 驱动，不得忙等"
        );
        assert!(
            !body.contains("spawn(async"),
            "不得在 hook 内裸 spawn —— 那正是要根除的指数累积模式"
        );
    }

    /// 护栏：通话面板的时长循环必须走本基建，不得在渲染体裸 spawn。
    /// 该 bug 曾把几分钟通话的计时推到 8:47:38 并拖死页面。
    #[test]
    fn voice_elapsed_ticker_uses_hook() {
        let src = include_str!("../components/voice/mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("hooks::use_ticker(1_000"),
            "通话时长必须走 use_ticker 基建（单例 + 卸载取消）"
        );
        // 时长循环的正下方不得再出现裸的秒级 TimeoutFuture（energy ticker 用的是
        // 100ms / RESTART_SETTLE_MS，不是 1_000，故这条能精确锁定 elapsed 回潮）。
        assert!(
            !prod.contains("TimeoutFuture::new(1_000)"),
            "不得在渲染体裸起 1s 循环 —— 会指数累积拖死页面"
        );
    }
}
