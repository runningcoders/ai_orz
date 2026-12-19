use dioxus::dioxus_core::{Runtime, current_scope_id};
use dioxus::prelude::*;
use dioxus_router::use_navigator;

pub mod use_attachments;
pub mod use_event_source;
pub mod use_resource;
pub mod use_ticker;
pub mod use_voice_message;
pub mod use_web_socket;
pub mod use_workspace_data;

// ─────────────────────────────────────────────────────────────────────────────
// 浏览器资源生命周期基建（SSE / WS / 周期器）
//
// 这三类资源有同一个形态：**创建即需配对销毁**。凡在业务里手写「创建 → 挂回调 →
// 卸载时清理」，几乎必然踩三个坑（本项目都真实发生过）：
//   1. `Closure::forget()` → 回调永久泄漏，sender 不释放，消费 task 挂到卸载；
//   2. 漏挂关闭回调 → 断线后停在假状态，还往死连接推数据；
//   3. 渲染体内裸 `spawn` 无限循环 → 信号写触发重渲染 → 循环指数累积 → 页面假死。
//
// 统一纪律：这类资源一律走 hooks/ 基建，业务只提供「URL / 回调 / 断线后怎么办」，
// 不碰 Closure 句柄、不自己 spawn 循环。三个基建：
//   - SSE：use_event_source（Closure 收进 Resource + Drop 解绑 + close）
//   - WS ：use_web_socket（同上，另含下行 channel + 幂等 close + 关闭时序纪律）
//   - 周期器：use_ticker（单例 use_future + 卸载取消，杜绝裸 spawn 累积）
// ─────────────────────────────────────────────────────────────────────────────

use crate::api::organization::get_current_user_info;
use crate::pages::Route;
use crate::store::auth::{is_logged_in, logout, save_role, save_user_identity, use_auth_state};
use crate::utils::local_store;
use std::sync::atomic::{AtomicBool, Ordering};
use wasm_bindgen::JsCast;

/// 单次应用生命周期内是否已完成身份回填（门闩）。
///
/// 之前 `use_require_auth` 仅在「localStorage 未存过 role」或「身份信息缺失」时才拉
/// `/user/me`；一旦旧 session 把错误/过期的 role 落盘且身份齐全，回填会被跳过，
/// 导致 `auth().role` 永远停在陈旧值（典型表现：超管却无管理员权限）。
/// 改为：每次应用启动都从服务端刷新一次身份与角色，以服务端为唯一事实源。
static IDENTITY_HYDRATED: AtomicBool = AtomicBool::new(false);

#[allow(unused_imports)]
pub use use_event_source::{EventSourceOptions, use_event_source};
#[allow(unused_imports)]
pub use use_resource::{ResourceState, use_resource};
#[allow(unused_imports)]
pub use use_ticker::use_ticker;
#[allow(unused_imports)]
pub use use_web_socket::{
    UseWebSocket, WsCallbacks, WsCloseKind, WsOpenError, WsOpened, use_web_socket,
};

pub fn use_breakpoint() -> Signal<bool> {
    use_context::<Signal<bool>>()
}

pub fn use_require_auth() -> bool {
    let mut auth = use_auth_state();
    let navigator = use_navigator();

    use_effect(move || {
        if !auth.read().logged_in {
            navigator.replace(Route::Reception {});
        } else if !IDENTITY_HYDRATED.swap(true, Ordering::SeqCst) {
            // 每次应用启动都从服务端刷新身份与角色（以服务端为唯一事实源），
            // 避免旧 session 落盘的陈旧 role 卡住管理员权限判定（超管却无编辑权限）。
            spawn(async move {
                match get_current_user_info().await {
                    Ok(resp) => {
                        let mut state = auth.write();
                        state.role = resp.data.role;
                        state.user_id = resp.data.user_id.clone();
                        state.username = resp.data.username.clone();
                        state.display_name = resp.data.display_name.clone().unwrap_or_default();
                        state.org_id = resp.data.organization_id.clone();
                        save_role(resp.data.role);
                        save_user_identity(&state.username, &state.display_name);
                    }
                    Err(e) => {
                        // 修 bug：后端清空数据/用户被删后 JWT 仍被浏览器携带，
                        // /user/me 返回 401（修复后端）或其他失败。
                        // 前端必须主动清登录态并跳接待页，否则进入"已登录但信息为空"
                        // 的假登录态。注意：网络层 handle_unauthorized 会对状态码
                        // 401 清 localStorage + 做 location 跳转，这里对非 401 的失败
                        // 做兜底（例：后端旧版返回 404、或网络层重入失败）。
                        let is_401 = e.http_status == 401;
                        logout(auth);
                        if !is_401 {
                            navigator.replace(Route::Reception {});
                        }
                    }
                }
            });
        }
    });

    auth.read().logged_in
}

pub const AVAILABLE_THEMES: &[(&str, &str)] = &[("orz-hud", "HUD 深色"), ("orz-light", "Orz 默认")];

fn get_saved_theme() -> String {
    // 经组件层读取（ai_orz:theme）
    local_store::get_string(local_store::keys::THEME)
        .ok()
        .flatten()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "orz-hud".to_string())
}

fn set_html_theme(theme: &str) {
    if let Some(doc) = web_sys::window().and_then(|w| w.document())
        && let Some(html) = doc.document_element()
    {
        let _ = html.set_attribute("data-theme", theme);
    }
}

#[derive(Clone, Copy)]
pub struct ThemeController {
    theme: Signal<String>,
}

impl ThemeController {
    pub fn current(&self) -> String {
        (self.theme)()
    }

    pub fn set(&mut self, new_theme: String) {
        // 经组件层写入（ai_orz:theme，编码统一走版本包装）
        let _ = local_store::set_json(local_store::keys::THEME, &new_theme);
        set_html_theme(&new_theme);
        self.theme.set(new_theme);
    }
}

/// 在根组件初始化全局主题状态（与 use_toast 模式一致）
///
/// 必须在 App 顶层调用一次，后续子组件通过 `use_theme()` 共享同一份 Signal，
/// 避免每个组件独立 use_signal 导致主题切换不能跨组件联动
pub fn use_provide_theme() -> ThemeController {
    let theme = use_context_provider(|| Signal::new(get_saved_theme()));

    use_effect(move || {
        set_html_theme(&(theme)());
    });

    ThemeController { theme }
}

/// 获取全局主题控制器（子组件中使用）
pub fn use_theme() -> ThemeController {
    let theme = use_context::<Signal<String>>();
    ThemeController { theme }
}

/// 全局登录态全生命周期探活（根组件 App 中仅需调用一次）
///
/// 背景：三道防线（/me 401 清 Cookie、受保护路由 use_require_auth 兜底、
/// 接待页自检）都依赖「切路由 / 发业务请求」触发。当用户停驻在已打开的受保护
/// 页面不做任何操作时，既不打 /user/me 也不发任何 HTTP，假登录态（后端清库、
/// 用户被删后 JWT Cookie 仍在）可残留到下次交互为止。
///
/// 本 hook 补上「即便是不操作也要能检出失效」这条最后一环，触发条件三选一：
///   1. 根组件挂载后立即探一次（冷启动兜底：打开页面就一直放着不动的情况）
///   2. 页面可见性从「隐藏 → 显示」切换时（切 tab 回来 / 最小化恢复 / 锁屏回来）
///   3. 每 10 分钟一次的弱心跳（前台发呆超过 10 分钟也会自检，而不是等交互）
///
/// 前提：仅当登录标志位（组件层键 ai_orz:auth_logged_in）或内存 AuthState 仍认为已登录
/// 时才会真正打请求；未登录时三条通路都空转，不浪费任何流量。
///
/// 节流：inflight 门闩 + 30 秒最小间隔，防止 visibilitychange 事件在切换瞬间
/// 被浏览器连续触发数遍时叠加请求。
///
/// 失败处理（与 use_require_auth / 接待页自检完全同构，三处行为保持一致）：
///   - 401：网络层 `handle_unauthorized` 已清 localStorage + location 跳 /login，
///     本处不再重复跳转（避免重复 location 写入历史栈）
///   - 非 401（旧后端返回 404、临时网络失败、服务端停机等）：主动 `logout`
///     清脏 localStorage + 内存 AuthState，再 `navigator.replace(Reception)` 兜底
///
/// 成功时顺便回填 AuthState，保证长时间停驻后用户信息（角色、显示名、组织）保持最新，这是一致性的免费福利。
pub fn use_login_liveness() {
    let auth = use_auth_state();
    // 记下本 hook 所在组件的 scope（App，main.rs）。探活任务必须挂在这个 scope 上，
    // 因为任务体内要读写 `auth` / `probe_inflight` / `last_probe_at`，它们都创建于
    // 本 scope——挂在别的 scope 上会被 dioxus 判成「值被提升到非后代 scope 使用」。
    let owner = current_scope_id();
    let mut probe_inflight = use_signal(|| false);
    let mut last_probe_at = use_signal(|| 0f64);

    // 单次探活闭包：逻辑与 use_require_auth Err 分支完全对齐
    let mut do_probe = move || {
        // 本地干净 → 不打请求（任何失败都会在三道防线的某处清掉 logged_in）
        if !is_logged_in() && !auth.read().logged_in {
            return;
        }
        if probe_inflight() {
            return;
        }
        // 30s 内已有发起 → 跳过（visibilitychange 切 tab 瞬间连打会触发这个）
        if let Some(perf) = web_sys::window().and_then(|w| w.performance()) {
            let now = perf.now();
            if now - last_probe_at() < 30_000.0 {
                return;
            }
            last_probe_at.set(now);
        }

        probe_inflight.set(true);
        let mut auth = auth;
        // 必须显式指定 scope，裸 `spawn` 和 `spawn_forever` 都不行：
        //   - 裸 `spawn` 内部走 `Runtime::with_current_scope(..)` → `current_scope_id()`，
        //     要求调用时正处在 Dioxus 的 scope 上下文中。而 `do_probe` 有两个调用点跑在
        //     **原生 JS 回调**里（下方 visibilitychange / setInterval 的 wasm-bindgen
        //     Closure），那时 scope 栈是空的 → `unwrap()` on None → panic。
        //   - `spawn_forever` 虽不读当前 scope，但它把任务固定挂在 `ScopeId::ROOT`
        //     （`Runtime::with_scope(ScopeId::ROOT, ..)`）。而 `auth` 等 signal 创建于
        //     App scope，ROOT 是它的**祖先**而非后代 → dioxus 每次读写都会 WARN
        //     「Copy Value ... used in a scope which is not a descendant of the owning
        //     scope」（运行时无害，ROOT 活得比 App 久，但噪音会淹没真问题）。
        // 故捕获本 hook 的 scope，显式在它上面 spawn：既能用于原生回调，又让 signal
        // 的读写发生在它自己的 owner scope 内。本 hook 挂在 App 根组件（main.rs），
        // 任务生命周期与 App 等价，无泄漏风险。
        Runtime::current().in_scope(owner, move || {
            spawn(async move {
                let res = get_current_user_info().await;
                probe_inflight.set(false);
                match res {
                    Ok(resp) => {
                        let mut state = auth.write();
                        state.logged_in = true;
                        state.role = resp.data.role;
                        state.user_id = resp.data.user_id.clone();
                        state.username = resp.data.username.clone();
                        state.display_name = resp.data.display_name.clone().unwrap_or_default();
                        state.org_id = resp.data.organization_id.clone();
                        save_role(resp.data.role);
                        save_user_identity(&state.username, &state.display_name);
                    }
                    Err(e) => {
                        let is_401 = e.http_status == 401;
                        logout(auth);
                        // 已在接待页就别再整页跳了：本 hook 挂在 App 上，接待页也会跑，
                        // 在那儿跳一次等于把自己刷新一遍（与 handle_unauthorized 同门闩）。
                        if !is_401 && !crate::utils::is_reception_page() {
                            // 后端异常（非 401）强制登出：本 hook 挂在 Router 祖先(App)上，
                            // 无法使用 use_navigator，改用 web_sys 整页跳转回登录流。
                            if let Some(window) = web_sys::window() {
                                let _ = window.location().replace("/");
                            }
                        }
                    }
                }
            });
        });
    };

    use_effect(move || {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Some(document) = window.document() else {
            return;
        };

        // 1) 挂载立刻探一次：冷启动兜底
        do_probe();

        // 2) 可见性事件：切 tab 回来 / 最小化恢复触发（只在 hidden=false 时探）
        let mut probe_vis = do_probe;
        let doc = document.clone();
        let cb_vis = wasm_bindgen::closure::Closure::new(move || {
            if doc.hidden() {
                return;
            }
            probe_vis();
        });
        let _ = document
            .add_event_listener_with_callback("visibilitychange", cb_vis.as_ref().unchecked_ref());
        std::mem::forget(cb_vis);

        // 3) 10 分钟弱心跳：前台发呆也会被扫到
        let mut probe_int = do_probe;
        let cb_int = wasm_bindgen::closure::Closure::new(move || {
            probe_int();
        });
        let _ = window.set_interval_with_callback_and_timeout_and_arguments_0(
            cb_int.as_ref().unchecked_ref(),
            10 * 60 * 1000,
        );
        std::mem::forget(cb_int);
    });
}
