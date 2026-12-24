//! 聊天输入区（对话页 / 工作台横幅 / 专注模式共用）
//!
//! 三处聊天入口本来就是同一个交互：文本输入、@ 提及、附件三路入口、
//! 快捷键发送、忙碌提示。差异只在「紧凑度」「回复引用」「焦点跟踪」这些
//! 场景参数上，绝不是三份实现——本组件是这三处的唯一输入区实现。
//!
//! 职责边界：组件自己订阅输入态 / slash / 拖放 / 提及并把它们写回传入的
//! signal；发送、上传、回复目标解析等业务逻辑由调用方以回调注入。

use dioxus::html::HasFileData;
use dioxus::prelude::*;
use wasm_bindgen::JsCast;

use crate::components::mention_picker::{
    MentionCandidate, MentionPickedBar, MentionPicker, MentionState, MentionTab,
};
use crate::components::state::Loading;
use crate::hooks::use_attachments::{PendingAttachment, clipboard_files_from_paste};
use crate::hooks::use_voice_message::{
    MAX_VOICE_RECORDING_SECS, format_voice_duration, use_voice_message_composer,
};
use crate::store::toast::use_toast;
use crate::utils::mention::{read_caret, restore_caret};
use common::api::MessageListItem;

/// 内置 slash 命令：对话页与工作台一律可用，避免两处菜单内容漂移
const SLASH_COMMANDS: [(&str, &str); 2] = [("/clear", "清空对话"), ("/help", "显示帮助")];

/// 统一聊天输入区
///
/// - `input_id` / `file_input_id`：DOM id 由调用方给。光标读写按 id 定位，
///   同一页面里任一时刻只有一个输入区，但仍显式传参避免写死场景。
/// - `compact`：工作台横幅 / 专注态用紧凑样式；对话页用宽松样式。
/// - `agent_state`：Some 时按运行时状态显示忙碌占位文案；None 表示不提示。
/// - `reply_preview` / `on_cancel_reply`：仅对话页有回复引用条。
/// - `focus_selector` / `on_focus` / `on_blur`：工作台需要「焦点在对话框内
///   就不收起横幅」的延时判定；对话页三者都传 None。
#[component]
#[allow(clippy::too_many_arguments)]
pub fn ChatInputArea(
    input_text: Signal<String>,
    pending_attachments: Signal<Vec<PendingAttachment>>,
    drag_hover: Signal<bool>,
    uploading: Signal<bool>,
    on_files: Callback<Vec<dioxus::html::FileData>>,
    on_send: Callback,
    messages: Signal<Vec<MessageListItem>>,
    mention: MentionState,
    tabs: Vec<MentionTab>,
    input_id: &'static str,
    file_input_id: &'static str,
    compact: bool,
    agent_state: Option<Signal<i32>>,
    reply_preview: Option<(String, String)>,
    on_cancel_reply: Option<EventHandler<MouseEvent>>,
    on_remove_mention: Option<EventHandler<String>>,
    focus_selector: Option<&'static str>,
    on_focus: Option<EventHandler<()>>,
    on_blur: Option<EventHandler<()>>,
    /// 发送闸门（P0-6 任务锚点三态）：`Some(reason)` = 禁发（发送按钮置灰 +
    /// placeholder 显示 `reason`，快捷键提交同样拦住）。其余场景为 `None`。
    #[props(default)]
    blocked_reason: Option<&'static str>,
) -> Element {
    let toast = use_toast();
    let mut input_text = input_text;
    let mut pending_attachments = pending_attachments;
    let mut drag_hover = drag_hover;
    let messages = messages;
    // 语音消息：点按钮开始录音，再点结束（或录满 60 秒自动停止）→ 自动上传附件
    // → 独占待发送列表（语音消息只能有一个语音附件），等用户点发送
    let voice = use_voice_message_composer(toast, pending_attachments, uploading);

    // 附件入口守卫：语音附件独占待发送列表，录音 / 启动 / 上传语音期间也不接受普通附件，
    // 避免「语音 + 其它附件」的非法组合经回形针 / 粘贴 / 拖放混进来
    let pending_guard = pending_attachments;
    let guarded_on_files = Callback::new(move |files: Vec<dioxus::html::FileData>| {
        if files.is_empty() {
            return;
        }
        if (voice.recording)()
            || (voice.starting)()
            || (voice.uploading)()
            || pending_guard.peek().iter().any(|a| a.voice)
        {
            toast.warning("语音消息只能单独发送，请先发送或移除语音消息");
            return;
        }
        on_files.call(files);
    });
    // slash 态内聚在输入区：调用方不再持有 show_slash_menu / selected_index，
    // 也就不会出现一处开菜单、另一处关菜单的交叉。
    let mut show_slash_menu = use_signal(|| false);
    let selected_slash_index = use_signal(|| 0i32);

    let mut input_text_pick = input_text;
    let on_pick_mention = Callback::new(move |_item: MentionCandidate| {
        if let Some((text, caret)) = mention.confirm(&input_text_pick()) {
            input_text_pick.set(text);
            restore_caret(input_id, caret);
        }
    });
    let mut input_text_remove = input_text;
    let remove_mention = on_remove_mention;
    let on_remove_mention = Callback::new(move |key: String| {
        let text = mention.remove_picked(&input_text_remove(), &key);
        input_text_remove.set(text);
        if let Some(handler) = remove_mention {
            handler.call(key);
        }
    });

    // 统一的提交入口：slash 命令在此消费，不把 "/clear" 当消息发出去。
    // 发送按钮与 Alt+回车共用，两个入口行为完全一致。
    let mut submit_text = input_text;
    let mut submit_messages = messages;
    let mut submit_menu = show_slash_menu;
    let submit_index = selected_slash_index;
    let submit_toast = toast;
    // 录音 / 上传语音期间发送按钮已禁用；快捷键（Alt+回车 / slash 回车）走同一
    // 提交口也必须拦住，否则会绕过 disabled 把消息提前发出去
    let submit = Callback::new(move |_| {
        if (voice.recording)() || (voice.starting)() || (voice.uploading)() {
            return;
        }
        // 发送闸门（P0-6）：锚点未就绪 / 游离任务无 Agent 负责人时，快捷键也不放行
        if blocked_reason.is_some() {
            return;
        }
        if submit_menu() {
            let prefix = submit_text().trim_start().to_lowercase();
            let filtered: Vec<(&str, &str)> = SLASH_COMMANDS
                .iter()
                .copied()
                .filter(|(cmd, _)| cmd.starts_with(&prefix))
                .collect();
            if !filtered.is_empty() {
                let idx = submit_index().min(filtered.len() as i32 - 1).max(0) as usize;
                match filtered[idx].0 {
                    "/clear" => {
                        submit_messages.set(Vec::new());
                        submit_text.set(String::new());
                        submit_toast.info("对话已清空");
                    }
                    "/help" => {
                        submit_toast.info("可用指令: /clear - 清空对话, /help - 显示帮助");
                    }
                    _ => {}
                }
                submit_menu.set(false);
                return;
            }
        }
        on_send.call(());
    });

    let filtered: Vec<(&str, &str)> = if show_slash_menu() {
        let prefix = input_text().trim_start().to_lowercase();
        SLASH_COMMANDS
            .iter()
            .copied()
            .filter(|(cmd, _)| cmd.starts_with(&prefix))
            .collect()
    } else {
        Vec::new()
    };

    rsx! {
        div { class: if compact { "relative" } else { "p-3 border-t border-base-300 bg-base-100 relative" },
            if !filtered.is_empty() {
                {
                    let selected = selected_slash_index()
                        .min(filtered.len() as i32 - 1)
                        .max(0) as usize;
                    let input_text = input_text;
                    let menu = show_slash_menu;
                    let index = selected_slash_index;
                    rsx! {
                        div { class: "absolute bottom-full left-3 right-3 mb-1 orz-popover overflow-hidden",
                            for (i, (cmd, desc)) in filtered.iter().enumerate() {
                                {
                                    let cmd = cmd.to_string();
                                    let cmd_clone = cmd.clone();
                                    let desc = *desc;
                                    let is_selected = i == selected;
                                    let mut input_text = input_text;
                                    let mut messages = messages;
                                    let mut menu = menu;
                                    let mut index = index;
                                    rsx! {
                                        div {
                                            class: if is_selected { "px-3 py-2 cursor-pointer bg-primary/10 flex gap-3 items-center" } else { "px-3 py-2 cursor-pointer hover:bg-base-200 flex gap-3 items-center" },
                                            onclick: move |_| {
                                                match cmd_clone.as_str() {
                                                    "/clear" => {
                                                        messages.set(Vec::new());
                                                        input_text.set(String::new());
                                                        toast.info("对话已清空");
                                                    }
                                                    "/help" => {
                                                        toast.info("可用指令: /clear - 清空对话, /help - 显示帮助");
                                                    }
                                                    _ => {}
                                                }
                                                menu.set(false);
                                            },
                                            onmouseenter: move |_| index.set(i as i32),
                                            span { class: "font-mono font-semibold text-primary", "{cmd}" }
                                            span { class: "text-sm text-base-content/60", "{desc}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if mention.is_open() {
                MentionPicker { state: mention, tabs: tabs.clone(), on_pick: on_pick_mention }
            }
            MentionPickedBar { picked: mention.picked(), on_remove: on_remove_mention }
            if let Some((sender, content)) = reply_preview {
                div { class: "flex items-center gap-2 mb-2 rounded-lg border border-base-300 bg-base-200/70 px-2 py-1 text-xs",
                    span { class: "text-base-content/60 shrink-0", "回复" }
                    span { class: "font-medium shrink-0", "{sender}" }
                    span { class: "text-base-content/60 truncate flex-1", "{content}" }
                    button {
                        class: "btn hud-btn btn-ghost btn-xs btn-circle shrink-0",
                        title: "取消回复",
                        onclick: move |e| {
                            if let Some(handler) = on_cancel_reply {
                                handler.call(e);
                            }
                        },
                        "×"
                    }
                }
            }
            if !pending_attachments().is_empty() {
                div { class: if compact { "flex flex-wrap gap-1 px-2 pt-2" } else { "flex flex-wrap gap-2 mb-2" },
                    for att in pending_attachments().iter() {
                        div {
                            class: if compact { "badge orz-tag badge-sm gap-1" } else { "badge orz-tag badge-lg gap-2" },
                            key: "{att.id}",
                            span { if att.voice { "🎙️" } else { "📎" } }
                            span { "{att.name}" }
                            button {
                                class: "btn hud-btn btn-ghost btn-xs btn-circle",
                                onclick: {
                                    let id = att.id.clone();
                                    move |_| {
                                        let mut current = pending_attachments.write();
                                        current.retain(|a| a.id != id);
                                    }
                                },
                                "×"
                            }
                        }
                    }
                }
            }
            if (voice.recording)() || (voice.starting)() || (voice.uploading)() {
                div { class: if compact { "flex items-center gap-1 px-2 pt-1 text-xs" } else { "flex items-center gap-1 mb-1 text-xs" },
                    if (voice.recording)() {
                        span { class: "inline-block w-2 h-2 rounded-full bg-error animate-pulse" }
                        span { class: "text-error font-mono", "{format_voice_duration((voice.elapsed_secs)())} / {format_voice_duration(MAX_VOICE_RECORDING_SECS)}" }
                        span { class: "text-error", "录音中…再点麦克风结束并上传（最长 60 秒）" }
                    } else if (voice.starting)() {
                        span { class: "text-base-content/60", "正在启动录音…" }
                    } else {
                        span { class: "text-base-content/60", "语音消息上传中…" }
                    }
                }
            }
            div { class: if compact {
                "border-t border-base-content/10 p-2 flex items-end gap-2"
            } else {
                "flex items-end gap-2"
            },
                input {
                    r#type: "file",
                    multiple: "true",
                    class: "hidden",
                    id: file_input_id,
                    onchange: move |e| guarded_on_files.call(e.files()),
                }
                // 麦克风 + 回形针竖排成一组，避免与右侧输入框/发送按钮横排时左右不对称
                div { class: "flex flex-col gap-1",
                    button {
                        class: if (voice.recording)() {
                            "btn hud-btn btn-error btn-square animate-pulse"
                        } else {
                            "btn hud-btn btn-ghost btn-square"
                        },
                        r#type: "button",
                        title: if (voice.recording)() {
                            "录音中：点击停止并上传"
                        } else if (voice.starting)() {
                            "正在请求麦克风权限…"
                        } else {
                            "录制语音消息（最长 60 秒，录完自动上传，点发送送出）"
                        },
                        disabled: (voice.uploading)() || (voice.starting)(),
                        onclick: move |_| voice.on_toggle.call(()),
                        if (voice.uploading)() || (voice.starting)() {
                            Loading { size: "sm" }
                        } else if (voice.recording)() {
                            "⏹"
                        } else {
                            "🎙️"
                        }
                    }
                    button {
                        class: "btn hud-btn btn-ghost btn-square",
                        r#type: "button",
                        // 语音附件独占待发送列表 / 录音与上传期间，普通附件入口一并禁用
                        // （guarded_on_files 仍是最终兜底，键盘粘贴与拖放同样拦得住）
                        disabled: uploading()
                            || (voice.recording)()
                            || (voice.starting)()
                            || (voice.uploading)()
                            || pending_attachments().iter().any(|a| a.voice),
                        onclick: move |_| {
                            if let Some(window) = web_sys::window()
                                && let Some(doc) = window.document()
                                && let Some(el) = doc.get_element_by_id(file_input_id)
                            {
                                let _ = el.dyn_into::<web_sys::HtmlElement>().map(|h| h.click());
                            }
                        },
                        if uploading() { Loading { size: "sm" } } else { "📎" }
                    }
                }
                textarea {
                    class: {
                        let base = if compact {
                            "textarea textarea-bordered flex-1 bg-transparent resize-none"
                        } else {
                            "textarea textarea-bordered w-full resize-none"
                        };
                        if drag_hover() {
                            format!("{base} border-primary ring-2 ring-primary/40")
                        } else {
                            base.to_string()
                        }
                    },
                    rows: if compact { "1" } else { "2" },
                    id: input_id,
                    value: "{input_text}",
                    // 忙碌时只提示、不阻断：消息照常排队发送。
                    // 发送闸门（P0-6）：锚点未就绪时优先显示禁用原因。
                    placeholder: if let Some(reason) = blocked_reason {
                        reason
                    } else if agent_state.map(|s| s() != 0).unwrap_or(false) {
                        "对方正在思考中，你的消息会排队处理…"
                    } else {
                        "输入消息...（Alt+回车发送，@ 提及 Agent / 任务 / 项目）"
                    },
                    onpaste: {
                        let upload = guarded_on_files;
                        move |e: dioxus::events::ClipboardEvent| {
                            let files = clipboard_files_from_paste(&e);
                            if files.is_empty() {
                                // 纯文本粘贴照常工作
                                return;
                            }
                            e.prevent_default();
                            upload.call(files);
                        }
                    },
                    ondrop: {
                        let upload = guarded_on_files;
                        move |e: dioxus::events::DragEvent| {
                            // 阻止浏览器把拖进来的文件当文档打开
                            e.prevent_default();
                            drag_hover.set(false);
                            let files = e.files();
                            if !files.is_empty() {
                                upload.call(files);
                            }
                        }
                    },
                    ondragover: move |e: dioxus::events::DragEvent| {
                        // HTML5 铁律：不 preventDefault，drop 不会触发
                        e.prevent_default();
                        if !drag_hover() {
                            drag_hover.set(true);
                        }
                    },
                    ondragleave: move |_| {
                        if drag_hover() {
                            drag_hover.set(false);
                        }
                    },
                    onfocus: move |_| {
                        if let Some(handler) = on_focus {
                            handler.call(());
                        }
                    },
                    onblur: move |_| {
                        let Some(selector) = focus_selector else {
                            if let Some(handler) = on_blur {
                                handler.call(());
                            }
                            return;
                        };
                        // 点击对话框内部（消息区等）不收起；焦点真移出才通知调用方
                        gloo_timers::callback::Timeout::new(150, move || {
                            let still_inside = web_sys::window()
                                .and_then(|w| w.document())
                                .and_then(|d| d.active_element())
                                .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok())
                                .and_then(|el| el.closest(selector).ok().flatten())
                                .is_some();
                            if !still_inside && let Some(handler) = on_blur {
                                handler.call(());
                            }
                        })
                        .forget();
                    },
                    oninput: {
                        let mut selected_slash_index = selected_slash_index;
                        move |e| {
                        let value = e.value();
                        // 光标位置决定 @ 查询边界；读不到就退回末尾（表现为不弹菜单）
                        let caret = read_caret(input_id).unwrap_or(value.len());
                        mention.sync(&value, caret);
                        input_text.set(value.clone());
                        let trimmed = value.trim_start();
                        if trimmed.starts_with('/') && !trimmed.contains(' ') {
                            show_slash_menu.set(true);
                            selected_slash_index.set(0);
                        } else {
                            show_slash_menu.set(false);
                        }
                        }
                    },
                    onkeydown: {
                        let mut input_text = input_text;
                        let mut menu = show_slash_menu;
                        let mut index = selected_slash_index;
                        move |e| {
                            // @ 菜单优先级最高，其次 slash，最后 Alt+回车
                            if mention.is_open() {
                                match e.key() {
                                    Key::ArrowDown => {
                                        e.prevent_default();
                                        mention.move_selection(1);
                                        return;
                                    }
                                    Key::ArrowUp => {
                                        e.prevent_default();
                                        mention.move_selection(-1);
                                        return;
                                    }
                                    Key::Enter if e.modifiers().is_empty() => {
                                        e.prevent_default();
                                        if let Some((text, caret)) = mention.confirm(&input_text()) {
                                            input_text.set(text);
                                            restore_caret(input_id, caret);
                                        } else {
                                            mention.close();
                                        }
                                        return;
                                    }
                                    Key::Escape => {
                                        e.prevent_default();
                                        mention.close();
                                        return;
                                    }
                                    _ => {}
                                }
                            }
                            if menu() {
                                let prefix = input_text().trim_start().to_lowercase();
                                let count = SLASH_COMMANDS
                                    .iter()
                                    .filter(|(cmd, _)| cmd.starts_with(&prefix))
                                    .count();
                                if count > 0 {
                                    match e.key() {
                                        Key::ArrowDown => {
                                            e.prevent_default();
                                            index.set((index() + 1).min(count as i32 - 1));
                                            return;
                                        }
                                        Key::ArrowUp => {
                                            e.prevent_default();
                                            index.set((index() - 1).max(0));
                                            return;
                                        }
                                        Key::Enter if e.modifiers().is_empty() => {
                                            e.prevent_default();
                                            submit.call(());
                                            return;
                                        }
                                        Key::Escape => {
                                            e.prevent_default();
                                            menu.set(false);
                                            return;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if e.key() == Key::Enter && e.modifiers().alt() {
                                e.prevent_default();
                                submit.call(());
                            }
                        }
                    },
                }
                button {
                    class: if compact { "btn hud-btn btn-primary btn-sm" } else { "btn hud-btn btn-primary" },
                    onclick: move |_| submit.call(()),
                    disabled: (input_text().trim().is_empty() && pending_attachments().is_empty())
                        || (voice.recording)()
                        || (voice.starting)()
                        || (voice.uploading)()
                        || blocked_reason.is_some(),
                    "发送"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// P0-6 源码守卫：`blocked_reason` 发送闸门必须真的接进三个出口 ——
    /// placeholder 显示原因 / 提交回调（快捷键）拦住 / 发送按钮置灰。
    #[test]
    fn blocked_reason_gates_placeholder_submit_and_send_button() {
        let src = include_str!("input_area.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("blocked_reason: Option<&'static str>"),
            "ChatInputArea 必须暴露 blocked_reason prop（P0-6 发送闸门）"
        );
        // ① placeholder：blocked_reason 优先于忙碌文案
        assert!(
            prod.contains("if let Some(reason) = blocked_reason {\n                        reason"),
            "placeholder 必须优先显示 blocked_reason（「任务上下文加载中…」）"
        );
        // ② 提交回调：blocked 时快捷键提交直接 return
        assert!(
            prod.contains("if blocked_reason.is_some() {\n            return;"),
            "提交回调（快捷键）必须被 blocked_reason 拦住"
        );
        // ③ 发送按钮：disabled 追加 blocked_reason.is_some()
        assert!(
            prod.contains("|| blocked_reason.is_some(),"),
            "发送按钮 disabled 必须追加 blocked_reason.is_some()"
        );
    }
}
