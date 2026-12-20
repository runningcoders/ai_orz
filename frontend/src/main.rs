mod api;
mod components;
mod config;
mod hooks;
mod layouts;
mod pages;
mod store;
mod utils;

// Include compile-time generated configuration from build.rs
include!(concat!(env!("OUT_DIR"), "/compiled_config.rs"));

use dioxus::prelude::*;
use wasm_bindgen::JsCast;

#[allow(unused_imports)]
use store::auth::AuthState;
use store::directory::use_provide_directory;
use store::message_updates::use_provide_message_updates;
use store::reflex_launch::use_provide_reflex_launch;
use store::toast::use_provide_toast;

use crate::components::reflex_launch_modal::ReflexLaunchModal;
use crate::components::toast::ToastContainer;
use crate::hooks::{use_login_liveness, use_provide_theme};
use crate::pages::Route;

fn main() {
    launch(App);
}

#[component]
fn App() -> Element {
    use_context_provider(|| Signal::new(AuthState::restore()));
    let _toast = use_provide_toast();
    let _theme_ctrl = use_provide_theme();
    // 全局名称目录（Agent 名 / 用户名）：供消息气泡渲染发送者真实名字，一次加载全站共享
    let _directory = use_provide_directory();
    // 消息增量更新总线：SSE 收到附件描述等更新后递增 revision，气泡局部刷新
    let _message_updates = use_provide_message_updates();
    // 专注模式启动弹窗：所有入口只投递请求，由全局弹窗统一锁定项目 / 选任务 / 拦截切换
    let _reflex_launch = use_provide_reflex_launch();

    // 全生命周期登录态探活（切 tab 回来 / 最小化恢复 / 10 分钟发呆都会自检，
    // 假登录态不必等到切路由或用户点击才被发现；未登录时零请求开销）。
    use_login_liveness();

    // 初始化全局断点信号（移动端检测）
    let mut is_mobile = use_signal(|| false);
    use_effect(move || {
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(Some(mql)) = window.match_media("(max-width: 768px)") else {
            return;
        };
        is_mobile.set(mql.matches());
        let cb = wasm_bindgen::closure::Closure::new(move |e: web_sys::MediaQueryListEvent| {
            is_mobile.set(e.matches());
        });
        let _ = mql.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        std::mem::forget(cb);
    });
    use_context_provider(|| is_mobile);

    rsx! {
        document::Title { "AI Orz - AI 代理执行框架" }
        Router::<Route> {}
        ReflexLaunchModal {}
        ToastContainer {}
    }
}
