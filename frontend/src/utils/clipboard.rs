//! 剪贴板复制（全站唯一实现）。
//!
//! ## 为什么不能直调 web-sys 的剪贴板 getter / writeText 绑定
//!
//! web-sys 0.3.103 的 `Navigator::clipboard(&self) -> Clipboard` 是**非 catch 的 getter**，
//! `Clipboard` 的 `writeText` 方法绑定同理。`navigator.clipboard` 只在**安全上下文**
//! （HTTPS / localhost）存在；用 `http://<内网 IP>:3000` 访问时它是 `undefined`，
//! 直接调那个 getter 会抛 JS `TypeError` 且 wasm-bindgen 不接 → `RuntimeError: unreachable`
//! （wasm trap）→ wasm 实例死亡、**整页所有事件回调失效**：表现为「点一下复制按钮
//! 整页卡住，其他按钮全无响应」。
//!
//! ## 三层防线（缺一不可）
//!
//! 1. `window.is_secure_context()` 先短路：非安全上下文直接返回 `Unavailable`，**不碰 clipboard**；
//! 2. `js_sys::Reflect::get(navigator, "clipboard")` 判存在（绝不经 panicking getter）；
//! 3. `writeText` 用 `js_sys::Function::call1` 包（wasm-bindgen `catch` 绑定）——
//!    同步异常变成 `Err` 被接住，不再 trap；异步 reject 走 `JsFuture` 的 `Err`。
//!
//! 所有调用点只负责把 [`CopyOutcome`] 三态翻成自己的 toast 文案，不再各写一套探测逻辑。

use wasm_bindgen::JsCast;

/// 复制结果三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOutcome {
    /// 已写入剪贴板（`writeText` 的 Promise 已 resolve）。
    Ok,
    /// 当前环境不可用（非安全上下文 / 没有 clipboard API / 没有 window）——未调用 writeText。
    Unavailable,
    /// 调用了 `writeText`，但同步抛错或 Promise reject。
    Failed,
}

/// 纯函数：当前环境能不能用异步剪贴板 API。
///
/// 两个条件同时成立才可用：安全上下文（HTTPS / localhost）且 `navigator.clipboard` 存在。
pub fn can_use_clipboard(is_secure_context: bool, has_clipboard: bool) -> bool {
    is_secure_context && has_clipboard
}

/// 用 `Reflect::get` 取 `navigator.clipboard`（不直调 panicking getter）。
///
/// 取不到（undefined / null）返回 `None`。
fn clipboard_object(navigator: &web_sys::Navigator) -> Option<wasm_bindgen::JsValue> {
    let value =
        js_sys::Reflect::get(navigator, &wasm_bindgen::JsValue::from_str("clipboard")).ok()?;
    if value.is_undefined() || value.is_null() {
        return None;
    }
    Some(value)
}

/// 调 `clipboard.writeText(content)`：用 `js_sys::Function::call1`（`catch` 绑定）包住，
/// 同步异常变 `Err`，不再让 wasm trap。返回 Promise（不是 Promise 也按失败处理）。
fn request_write(
    clipboard: &wasm_bindgen::JsValue,
    content: &str,
) -> Result<js_sys::Promise, wasm_bindgen::JsValue> {
    let write_text =
        js_sys::Reflect::get(clipboard, &wasm_bindgen::JsValue::from_str("writeText"))?;
    if !write_text.is_function() {
        return Err(wasm_bindgen::JsValue::from_str(
            "writeText is not a function",
        ));
    }
    let func: js_sys::Function = js_sys::Function::from(write_text);
    let arg = wasm_bindgen::JsValue::from_str(content);
    let promise_value: wasm_bindgen::JsValue = func.call1(clipboard, &arg)?;
    promise_value.dyn_into::<js_sys::Promise>()
}

/// 复制文本到剪贴板；完成后回调一次 [`CopyOutcome`]（同步不可用时同步回调）。
pub fn copy_text(content: &str, on_done: impl FnOnce(CopyOutcome) + 'static) {
    let Some(window) = web_sys::window() else {
        on_done(CopyOutcome::Unavailable);
        return;
    };
    // ① 非安全上下文先短路：不探测、不调用 clipboard（那里它必是 undefined）
    let is_secure = window.is_secure_context();
    if !is_secure {
        on_done(CopyOutcome::Unavailable);
        return;
    }
    // ② Reflect 探测（不直调 panicking getter）
    let clipboard = clipboard_object(&window.navigator());
    if !can_use_clipboard(is_secure, clipboard.is_some()) {
        on_done(CopyOutcome::Unavailable);
        return;
    }
    let Some(clipboard) = clipboard else {
        on_done(CopyOutcome::Unavailable);
        return;
    };
    // ③ writeText 走 js_sys::Function::call1（catch 绑定）：同步异常变 Err，不 trap
    let promise = match request_write(&clipboard, content) {
        Ok(p) => p,
        Err(_) => {
            on_done(CopyOutcome::Failed);
            return;
        }
    };
    wasm_bindgen_futures::spawn_local(async move {
        let outcome = match wasm_bindgen_futures::JsFuture::from(promise).await {
            Ok(_) => CopyOutcome::Ok,
            Err(_) => CopyOutcome::Failed,
        };
        on_done(outcome);
    });
}

#[cfg(test)]
mod clipboard_guard_tests {
    use super::can_use_clipboard;

    /// 生产区（`#[cfg(test)]` 之前）：防测试文本自匹配。
    fn prod() -> &'static str {
        include_str!("clipboard.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("")
    }

    /// 正例：安全上下文 + clipboard 存在 → 可用。
    #[test]
    fn can_use_clipboard_requires_both_secure_context_and_api() {
        assert!(can_use_clipboard(true, true));
        // 反例：非安全上下文（http + 内网 IP）下 clipboard 可能是 undefined → 不可用
        assert!(!can_use_clipboard(false, true));
        assert!(!can_use_clipboard(true, false));
        assert!(!can_use_clipboard(false, false));
    }

    /// 症状① 正例：复制链路必须三层设防（is_secure_context 短路 + Reflect 探测 + call1 catch）。
    #[test]
    fn copy_text_is_guarded_and_uses_call1() {
        let src = prod();
        let body = &src[src.find("pub fn copy_text(").expect("copy_text must exist")..];
        assert!(
            body.contains("is_secure_context()"),
            "必须用 window.is_secure_context() 短路"
        );
        assert!(
            body.contains("clipboard_object("),
            "clipboard 必须经 Reflect 探测入口取得（不得直调 getter）"
        );
        let helper = &src[src
            .find("fn clipboard_object(")
            .expect("clipboard_object must exist")..];
        assert!(
            helper.contains("js_sys::Reflect::get(navigator")
                && helper.contains("is_undefined()")
                && helper.contains("is_null()"),
            "clipboard 必须经 Reflect::get 探测并显式处理 undefined/null"
        );
        let write = &src[src
            .find("fn request_write(")
            .expect("request_write must exist")..];
        assert!(
            write.contains("is_function()") && write.contains(".call1("),
            "writeText 必须经 js_sys::Function::call1 调用：同步异常变 Err，不再 wasm trap"
        );
        assert!(
            src.contains("JsFuture::from(promise).await"),
            "异步 reject 仍走 JsFuture 的 Err 分支"
        );
    }

    /// 症状① 反例：文件内不得出现直调 panicking getter / 非 catch 绑定。
    #[test]
    fn clipboard_getter_is_never_called_directly() {
        let src = prod();
        for banned in [
            "navigator.clipboard()",
            "navigator().clipboard()",
            ".write_text(",
            "Clipboard::write_text",
        ] {
            assert!(
                !src.contains(banned),
                "不得直调非 catch 绑定 `{banned}`（非安全上下文下 wasm trap → 整页卡死）"
            );
        }
    }

    /// 返工必改 1：5 处 call site（消息卡片 + 4 处同构 copy）必须收敛到同一个 helper。
    #[test]
    fn all_copy_call_sites_use_shared_helper() {
        let sites: [(&str, &str); 5] = [
            (
                "rich_message.rs",
                include_str!("../components/chat/rich_message.rs"),
            ),
            ("info.rs", include_str!("../pages/organization/info.rs")),
            ("backup.rs", include_str!("../pages/system/backup.rs")),
            (
                "skill_detail.rs",
                include_str!("../pages/hr/skill_detail.rs"),
            ),
            (
                "identity_wechat.rs",
                include_str!("../pages/finance/identity_wechat.rs"),
            ),
        ];
        for (name, full) in sites {
            // 只看生产区（`#[cfg(test)]` 之前）：测试文本里的禁串不能算
            let src = full.split("#[cfg(test)]").next().unwrap_or("");
            let at = src
                .find("fn copy_to_clipboard(")
                .unwrap_or_else(|| panic!("{name}: copy_to_clipboard must exist"));
            let body = &src[at..at + src[at..].find("\n}\n").expect("body end")];
            assert!(
                body.contains("copy_text("),
                "{name}: copy_to_clipboard 必须走 utils::clipboard::copy_text（不得各写一份）"
            );
            assert!(
                !src.contains(".clipboard()"),
                "{name}: 禁止再出现 navigator.clipboard() 直调"
            );
        }
    }
}
