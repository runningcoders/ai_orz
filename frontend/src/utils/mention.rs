//! 消息 @ 提及：前端渲染层
//!
//! 协议核心（解析 / 拼装 / 输入检测 / 提及提取 / 名字解析）已下沉到
//! `common::mention`，作为前后端共享的**单一事实源**——后端提取提及
//! （如 prompt 注入）与前端渲染走同一套解析，协议迭代不会产生差异。
//! 本模块只保留前端专属的部分：
//!
//! - pulldown-cmark 事件流拦截，把提及链接替换为 chip（[`transform_mentions`]）
//! - chip HTML 生成与 XSS 转义（[`render_mention_chip`]）
//! - 输入框光标读写（[`read_caret`] / [`restore_caret`]）——@ 查询的边界判定
//!   与插入位置都依赖真实光标，宿主 textarea 共用这两个 helper
//!
//! 下面的 `pub use` 把协议 API 原样转发，前端调用方（`mention_picker` /
//! `chat` / `markdown`）的 import 路径不受下沉影响。

pub use common::mention::{
    MentionKind, MentionQuery, MentionRef, apply_mention_pick, detect_mention_query,
    format_mention_ref, remove_mention_token, resolve_display_name,
};

use std::collections::HashMap;

use pulldown_cmark::Event;
use wasm_bindgen::JsCast;

use common::api::MessageListItem;
use common::markdown_protocol::{ProtocolRegistry, TransformOptions, transform};

use crate::utils::message::{NameMap, resolve_receiver_name};

/// 按 DOM id 取输入框元素
fn caret_element(id: &str) -> Option<web_sys::HtmlTextAreaElement> {
    web_sys::window()?
        .document()?
        .get_element_by_id(id)?
        .dyn_into::<web_sys::HtmlTextAreaElement>()
        .ok()
}

/// UTF-16 code unit 下标 → UTF-8 字节下标（用于把 DOM 光标换算成 Rust 字符串下标）
///
/// DOM 的 `selectionStart` 按 **UTF-16 code unit** 计数（一个汉字 = 1），
/// 而 Rust 字符串下标是 **字节**（一个汉字 = 3）。直接把 `selectionStart`
/// 当字节用，中文场景下光标会系统性「落后」：`我们@` 的 selectionStart 是 3，
/// 取 `&text[..3]` 得到的是 `我` —— 里面根本没有 `@`，于是菜单永远不弹。
/// 这正是「@ 打在开头能用、前面有中文就唤不出」的根因。
///
/// 落在代理对中间时回退到该字符起始字节（半个字符无法表达，取靠左的合法边界）。
fn utf16_to_byte(s: &str, units: usize) -> usize {
    let mut acc = 0usize;
    for (byte_idx, c) in s.char_indices() {
        if acc >= units {
            return byte_idx;
        }
        acc += c.len_utf16();
    }
    s.len()
}

/// UTF-8 字节下标 → UTF-16 code unit 下标（[`utf16_to_byte`] 的逆运算）
///
/// [`restore_caret`] 拿到的是 Rust 侧算出的字节偏移，写回 DOM 前必须换算回去，
/// 否则插入提及后光标会停在错误位置（中文越多偏得越离谱）。
fn byte_to_utf16(s: &str, byte: usize) -> usize {
    let mut acc = 0usize;
    for (byte_idx, c) in s.char_indices() {
        if byte_idx >= byte {
            return acc;
        }
        acc += c.len_utf16();
    }
    acc
}

/// 读取输入框光标位置（**字节下标**，可直接用于 Rust 字符串切片）
///
/// 内部把 DOM 的 UTF-16 下标经 [`utf16_to_byte`] 换算，调用方无需自行处理编码。
/// 读不到（元素不存在 / 浏览器拒绝）返回 `None`，调用方应回退到文本末尾——
/// 表现为「不弹菜单」，而不是错位插入。
pub fn read_caret(id: &str) -> Option<usize> {
    let el = caret_element(id)?;
    let units = el.selection_start().ok().flatten()? as usize;
    Some(utf16_to_byte(&el.value(), units))
}

/// 把光标放回输入框指定位置（并重新聚焦）
///
/// `pos` 是 Rust 侧的**字节下标**，内部换算成 DOM 的 UTF-16 下标后再写回。
///
/// 受控 textarea 的值由框架在事件结束后统一写回，因此用 0ms 定时器把恢复动作
/// 推到 DOM 更新之后，否则会被随后写入的 value 冲掉。
pub fn restore_caret(id: &'static str, pos: usize) {
    gloo_timers::callback::Timeout::new(0, move || {
        if let Some(el) = caret_element(id) {
            let units = byte_to_utf16(&el.value(), pos) as u32;
            let _ = el.set_selection_range(units, units);
            let _ = el.focus();
        }
    })
    .forget();
}

/// HTML 转义（chip 的展示名与 id 拼进 HTML 前必过）
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 渲染提及 chip 的 HTML（供 `Event::InlineHtml` 注入）
///
/// 带 `data-mention-kind` / `data-mention-id`，供样式与后续点击跳转挂钩。
/// 跨组织联邦提及（`agent:<id>@<org_id>`）叠加 `mention-federated` 修饰类
/// （虚线边框）并携带 `data-mention-org`。
pub fn render_mention_chip(m: &MentionRef, display_name: &str) -> String {
    let kind = m.kind.as_str();
    let cls = m.kind.chip_class();
    let id = escape_html(&m.id);
    let name = escape_html(display_name);
    match &m.org {
        Some(org) => {
            let org = escape_html(org);
            format!(
                r#"<span class="mention-chip {cls} mention-federated" data-mention-kind="{kind}" data-mention-id="{id}" data-mention-org="{org}" title="{kind}: {id}@{org}">@{name}</span>"#
            )
        }
        None => format!(
            r#"<span class="mention-chip {cls}" data-mention-kind="{kind}" data-mention-id="{id}" title="{kind}: {id}">@{name}</span>"#
        ),
    }
}

/// 渲染资源引用 chip 的 HTML（批2：attachment / artifact 协议引用，供 `Event::InlineHtml` 注入）
///
/// 复用 mention chip 样式与转义纪律（AMan 批2 决策点③：复用 mention chip 形态，
/// 渲染差异仅 `data-mention-kind` 与文案）；展示名优先快照文本（站内 SSE 不查
/// DAL，实时名解析归批3 混排主线）。
pub fn render_resource_chip(scheme: &str, id: &str, display_name: &str) -> String {
    let kind = escape_html(scheme);
    let id = escape_html(id);
    let name = escape_html(display_name);
    format!(
        r#"<span class="mention-chip mention-{kind}" data-mention-kind="{kind}" data-mention-id="{id}" title="{kind}: {id}">{name}</span>"#
    )
}

/// 附件引用的展示元信息（`MarkdownRenderer` 异步拉一次 `get_attachment` 得到）。
///
/// 图片 / 文件的渲染分派只看 `mime_type`。整个 map 为 `None`（该页面未开启拉取）
/// 时维持既有的 `<img>` 形态，避免文档中心等场景凭空改观；聊天渲染点全部开启，
/// 因此真实发送链路上的 PDF / 文档 / 音视频都能拿到元信息并正确分派。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AttachmentMeta {
    /// AI 识别摘要（图片的 figcaption）
    pub description: String,
    /// MIME 类型，决定是否内联出图
    pub mime_type: String,
    /// 原始文件名（下载链接的展示名 / `download` 属性）
    pub original_name: String,
}

impl AttachmentMeta {
    /// 仅位图内联出图，白名单与后端 `pkg::http::file::is_inline_safe` 的位图段一致。
    /// `image/svg+xml` 被排除（服务端强制 attachment 下载防同源 XSS），
    /// 音视频也不进 `<img>`（交给文件 chip，播放器只在详情页）。
    pub fn is_inline_image(&self) -> bool {
        let base = self
            .mime_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        matches!(
            base.as_str(),
            "image/png"
                | "image/jpeg"
                | "image/gif"
                | "image/webp"
                | "image/bmp"
                | "image/avif"
                | "image/heic"
                | "image/heif"
        )
    }

    /// 音频附件内联出原生播放器（`audio/*`，与服务端 `FileType::Audio` 判定同口径）。
    pub fn is_inline_audio(&self) -> bool {
        let base = self
            .mime_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        base.starts_with("audio/")
    }
}

/// 渲染 attachment 内联引用为内联图片（批2 扩展）
///
/// `[图片](attachment:att_1)`（如微信图片消息）渲染成 `<img>`，src 指向
/// `/api/v1/finance/attachments/{id}/file` 原始字节流接口（按 mime 返回真实 Content-Type，
/// 同源 cookie 鉴权可用）。注意 `/content` 是 JSON 文本信封、`<img>` 无法渲染，故不能用。
/// 仅 attachment 这类「图片型资源引用」走此分支，artifact 等其余资源引用仍走
/// [`render_resource_chip`]。
///
/// `id` 经 `escape_html` 转义后拼入 src，杜绝注入；alt 为固定文案，不含用户输入。
///
/// 当 `description` 非空（附件被识别后写入的摘要，见 `AttachmentPo.description`）时，
/// 在图片正下方追加 `<figcaption>` 显示文字总结（同样经 `escape_html`），形成
/// `<figure><img><figcaption>` 结构，与图片语义对齐。空描述则只输出 `<img>`。
pub fn render_attachment_image(id: &str, description: &str) -> String {
    let id = escape_html(id);
    let img = format!(
        r#"<img class="markdown-attachment-image" src="/api/v1/finance/attachments/{id}/file" alt="附件图片" loading="lazy">"#
    );
    let desc = description.trim();
    if desc.is_empty() {
        img
    } else {
        let desc = escape_html(desc);
        format!(
            r#"<figure class="attachment-figure">{img}<figcaption>{desc}</figcaption></figure>"#
        )
    }
}

/// 渲染 attachment 内联引用为原生音频播放器（语音消息 / 混排中的音频附件）
///
/// `[语音.webm](attachment:att_1)` → `<audio controls preload="metadata" src=.../file>`；
/// 非空 `description`（语音转写 / 音频摘要，与图片摘要同字段）在播放器下方追加
/// `<figcaption>`，与图片 `<figure><img><figcaption>` 保持同一图注口径。
/// `id` 与描述文本都经 `escape_html`，属性 / 文本注入安全。
pub fn render_attachment_audio(id: &str, description: &str) -> String {
    let id = escape_html(id);
    let audio = format!(
        r#"<audio class="markdown-attachment-audio" src="/api/v1/finance/attachments/{id}/file" controls preload="metadata"></audio>"#
    );
    let desc = description.trim();
    if desc.is_empty() {
        audio
    } else {
        let desc = escape_html(desc);
        format!(
            r#"<figure class="attachment-figure">{audio}<figcaption>{desc}</figcaption></figure>"#
        )
    }
}

/// 非图片/非音频附件引用 → 可点击下载的文件 chip（复用 `.mention-chip` HUD 样式）。
///
/// PDF / 文档 / 视频的字节塞进 `<img>` 必然裂图，因此按 MIME 分派到链接；
/// 音频已由 [`render_attachment_audio`] 出原生播放器。`download` 用 `original_name`
/// （与服务端 `Content-Disposition` 同名、带扩展名），不会下到打不开的无后缀文件。
/// id 与展示名都经 `escape_html`，属性注入安全。
pub fn render_attachment_file(id: &str, name: &str) -> String {
    let id = escape_html(id);
    let name = escape_html(name);
    format!(
        r#"<a class="mention-chip mention-attachment-file" href="/api/v1/finance/attachments/{id}/file" download="{name}" data-mention-kind="attachment" data-mention-id="{id}" title="下载 {name}"><span class="attachment-file-icon" aria-hidden="true">↓</span> {name}</a>"#
    )
}

/// 消息接收方的「提及 chip」HTML（气泡头部拼出「这条消息发给谁」）
///
/// 群聊（项目会话）里消息不止你 ↔ 一个 Agent 两条线，Agent 之间也会互相说话。
/// 在气泡头部用**与正文 @ 提及完全一致**的写法标出接收方（同样的 `.mention-chip`
/// 样式、同样的 `@名` 形态），一眼就能看出「谁在跟谁聊」，再配合旁观消息的
/// 降透明度（`bubble_tone` 的「其余」档），就不会觉得每条都冲着自己来。
///
/// 接收方是 Agent 时直接复用 [`render_mention_chip`]（info 配色 + `data-mention-*`，
/// 与正文提及视觉同源）；是用户 / 系统时降级为基础 chip ——
/// `MentionKind` 只有 Agent / Task / Project 三种，用户不在提及协议里。
///
/// `to_id` 为空（如未锚定收件人的默认对话）时返回 `None`，不渲染空 chip。
pub fn receiver_mention_html(
    msg: &MessageListItem,
    agents: &NameMap,
    users: &NameMap,
) -> Option<String> {
    if msg.to_id.trim().is_empty() {
        return None;
    }
    let name = resolve_receiver_name(msg, agents, users);
    match msg.to_role {
        1 => Some(render_mention_chip(
            &MentionRef {
                kind: MentionKind::Agent,
                id: msg.to_id.clone(),
                org: None,
            },
            &name,
        )),
        _ => Some(format!(
            r#"<span class="mention-chip" title="{}">@{}</span>"#,
            escape_html(&msg.to_id),
            escape_html(&name)
        )),
    }
}

/// 在 pulldown-cmark 事件流里把提及链接替换为 chip
///
/// 顺带承担源文 HTML 的转义（`Html` / `InlineHtml` → `Text`），
/// 因此调用方不需要再单独做一层转义映射。
///
/// 提及链接内部的事件由 common 协议层吞掉并收集为展示名快照（Markdown 不允许
/// 链接嵌套链接，单层状态机即可）；拦截资格以注册表为准，未注册 scheme
/// （如 `user:`）降级为普通链接原样透传。批2 起 attachment/artifact 资源引用
/// 渲染为资源 chip（复用 mention chip 样式，`data-mention-kind` 区分），批1
/// 登记的「快照吐回」语义边界随 render 接管自然消解。
pub fn transform_mentions<'a, I>(
    events: I,
    agents: Option<&NameMap>,
    attachments: Option<&HashMap<String, AttachmentMeta>>,
) -> Vec<Event<'a>>
where
    I: Iterator<Item = Event<'a>>,
{
    let registry = ProtocolRegistry::default_registry();
    let opts = TransformOptions {
        demote_raw_html: true,
    };
    transform(events, &registry, &opts, |r, snapshot, _| {
        // mention 族（agent/task/project）→ 提及 chip（实时名优先，快照回退）；
        // 批2：attachment/artifact 资源引用 → 资源 chip（复用 mention chip 样式，
        // data-mention-kind 区分资源类型），render 恒 Some——common 层「快照吐回」
        // 分支不再触发，批1 登记语义边界（结构化内层链接吐回快照纯文本）随之消解。
        if let Some(m) = r.to_mention() {
            let name = resolve_display_name(&m, snapshot, agents);
            return Some(Event::InlineHtml(render_mention_chip(&m, &name).into()));
        }
        // attachment 内联引用（`[文件名](attachment:id)`）：按 MIME 分派。
        // 位图 → <img>（/file 原始字节流）+ 摘要 figcaption；
        // 音频 → <audio controls> + 摘要 figcaption（语音转写与图片摘要同字段同图注口径）；
        // PDF / 文档 / 视频 / SVG → 可下载文件 chip（塞进 <img> 只会裂图）。
        // 元信息整体缺失（页面未开启拉取）时维持既有 <img> 形态。
        if r.scheme == "attachment" {
            let Some(meta) = attachments.and_then(|m| m.get(&r.id)) else {
                return Some(Event::InlineHtml(render_attachment_image(&r.id, "").into()));
            };
            if meta.is_inline_image() {
                return Some(Event::InlineHtml(
                    render_attachment_image(&r.id, &meta.description).into(),
                ));
            }
            if meta.is_inline_audio() {
                return Some(Event::InlineHtml(
                    render_attachment_audio(&r.id, &meta.description).into(),
                ));
            }
            let stored_name = meta.original_name.trim();
            let name = if stored_name.is_empty() {
                snapshot
            } else {
                stored_name
            };
            return Some(Event::InlineHtml(
                render_attachment_file(&r.id, name).into(),
            ));
        }
        Some(Event::InlineHtml(
            render_resource_chip(&r.scheme, &r.id, snapshot).into(),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端：Markdown 源文 → HTML，提及链接变成 chip
    fn render(md: &str, agents: Option<&NameMap>) -> String {
        let mut options = pulldown_cmark::Options::empty();
        options.insert(pulldown_cmark::Options::ENABLE_TABLES);
        let parser = pulldown_cmark::Parser::new_ext(md, options);
        let events = transform_mentions(parser, agents, None);
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());
        html
    }

    /// 光标单位换算：DOM 的 UTF-16 下标 → Rust 字节下标
    ///
    /// 回归守卫：曾把 `selectionStart` 直接当字节用，导致中文前缀后打 `@`
    /// 一律唤不出菜单（`@` 被截在切片之外）。
    #[test]
    fn caret_utf16_to_byte_conversion() {
        let s = "我们@";
        // DOM 光标停在 `@` 之后 = 3 个 code unit，字节下标是 7
        assert_eq!(utf16_to_byte(s, 3), 7);
        let q = detect_mention_query(s, utf16_to_byte(s, 3)).expect("中文前缀后打 @ 应触发");
        assert_eq!(q.query, "");
        // 不换算就会漏掉：拿 3 当字节只截出「我」，里面根本没有 @
        assert!(detect_mention_query(s, 3).is_none());
    }

    #[test]
    fn caret_byte_to_utf16_roundtrip() {
        let s = "看下@张伟 进度";
        for (byte_idx, _) in s.char_indices() {
            assert_eq!(utf16_to_byte(s, byte_to_utf16(s, byte_idx)), byte_idx);
        }
        assert_eq!(byte_to_utf16("我们@abc", 7), 3);
    }

    #[test]
    fn render_mention_chip_escapes_html() {
        let m = MentionRef {
            kind: MentionKind::Agent,
            id: "agt_1".to_string(),
            org: None,
        };
        let html = render_mention_chip(&m, "<img src=x onerror=alert(1)>");
        assert!(html.contains("&lt;img"));
        assert!(!html.contains("<img"));
        assert!(html.contains("data-mention-id=\"agt_1\""));
        assert!(html.contains("mention-agent"));
    }

    #[test]
    fn transform_renders_mention_as_chip() {
        let html = render("[@张伟](agent:agt_7f3) 看下进度", None);
        assert!(html.contains("mention-chip"));
        assert!(html.contains("mention-agent"));
        assert!(html.contains("data-mention-id=\"agt_7f3\""));
        // 原链接语法不出现在产物里
        assert!(!html.contains("agent:agt_7f3\""));
        assert!(html.contains("看下进度"));
    }

    #[test]
    fn transform_supports_multiple_task_mentions() {
        // @任务可多选：两个任务提及应各自渲染成 chip
        let html = render("[@A](task:t1) 和 [@B](task:t2) 都阻塞了", None);
        assert_eq!(html.matches("mention-task").count(), 2);
        assert!(html.contains("data-mention-id=\"t1\""));
        assert!(html.contains("data-mention-id=\"t2\""));
    }

    #[test]
    fn transform_leaves_normal_links_untouched() {
        let html = render("[文档](https://example.com) 参考", None);
        assert!(html.contains("<a href=\"https://example.com\">"));
        assert!(!html.contains("mention-chip"));
    }

    #[test]
    fn transform_still_escapes_raw_html() {
        // 源文 HTML 仍要被转义（不能因为加了提及链路就放开 XSS）
        let html = render("<script>alert(1)</script>", None);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn transform_uses_directory_name_when_available() {
        let mut agents = NameMap::new();
        agents.insert("agt_7f3".to_string(), "李雷".to_string());
        let html = render("[@张伟](agent:agt_7f3) 你好", Some(&agents));
        // 目录里有实时名时，覆盖文本里的快照名
        assert!(html.contains("@李雷"));
        assert!(!html.contains("@张伟"));
    }

    #[test]
    fn reexports_match_common_protocol() {
        // 前端转发与 common 协议保持同源：拼装出来的语法能被解析还原
        // （format_mention 仅有本测试使用，不进 pub use 转发面，避免 bin 构建未用导入）
        let token = common::mention::format_mention(MentionKind::Project, "prj_1", "平台");
        let parsed = token
            .split_once("](")
            .and_then(|(_, dest)| common::mention::parse_mention_dest(dest.trim_end_matches(')')));
        assert_eq!(
            parsed,
            Some(MentionRef {
                kind: MentionKind::Project,
                id: "prj_1".to_string(),
                org: None
            })
        );
    }

    /// 批1 T2 黄金输出快照：TL 下发 12 输入 + 增补 2 输入（attachment 已注册
    /// scheme 的降级吐回 / 强调内层吞并），期望值为切换前旧 transform_mentions
    /// 实现的真实端到端渲染快照（捕获留痕 shell call 01a1035c-1b8d-7562-b055），
    /// 薄封装切换后逐字节复现，防 chip HTML / 降级行为漂移。
    const GOLDEN_HTML_CASES: &[(&str, bool, &str)] = &[
        (
            "[@张伟](agent:agt_7f3) 看下进度",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-agent" data-mention-kind="agent" data-mention-id="agt_7f3" title="agent: agt_7f3">@张伟</span> 看下进度</p>"#,
                "\n"
            ),
        ),
        (
            "[@张伟](agent:agt_7f3) 你好",
            true,
            concat!(
                r#"<p><span class="mention-chip mention-agent" data-mention-kind="agent" data-mention-id="agt_7f3" title="agent: agt_7f3">@李雷</span> 你好</p>"#,
                "\n"
            ),
        ),
        (
            "[@A](task:t1) 和 [@B](task:t2) 都阻塞了",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-task" data-mention-kind="task" data-mention-id="t1" title="task: t1">@A</span> 和 <span class="mention-chip mention-task" data-mention-kind="task" data-mention-id="t2" title="task: t2">@B</span> 都阻塞了</p>"#,
                "\n"
            ),
        ),
        (
            "[@远端助手](agent:agt_9@org-B12) 跨组织",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-agent mention-federated" data-mention-kind="agent" data-mention-id="agt_9" data-mention-org="org-B12" title="agent: agt_9@org-B12">@远端助手</span> 跨组织</p>"#,
                "\n"
            ),
        ),
        (
            "[文档](https://example.com) 参考",
            false,
            concat!(
                r#"<p><a href="https://example.com">文档</a> 参考</p>"#,
                "\n"
            ),
        ),
        (
            "[x](user:u1) 未注册 scheme 降级普通链接",
            false,
            concat!(
                r#"<p><a href="user:u1">x</a> 未注册 scheme 降级普通链接</p>"#,
                "\n"
            ),
        ),
        (
            "[x](task:tsk_1@org) 非 agent 带 org 降级",
            false,
            concat!(
                r#"<p><a href="task:tsk_1@org">x</a> 非 agent 带 org 降级</p>"#,
                "\n"
            ),
        ),
        (
            "<script>alert(1)</script> 与 <b>粗体</b> 源文 HTML 转义",
            false,
            r#"&lt;script&gt;alert(1)&lt;/script&gt; 与 &lt;b&gt;粗体&lt;/b&gt; 源文 HTML 转义"#,
        ),
        (
            "[](agent:agt_e) 空名回退 id",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-agent" data-mention-kind="agent" data-mention-id="agt_e" title="agent: agt_e">@agt_e</span> 空名回退 id</p>"#,
                "\n"
            ),
        ),
        (
            "[@a\\]b](task:tsk_1) 转义名",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-task" data-mention-kind="task" data-mention-id="tsk_1" title="task: tsk_1">@a]b</span> 转义名</p>"#,
                "\n"
            ),
        ),
        (
            "[@多\n行](agent:agt_m) 换行名",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-agent" data-mention-kind="agent" data-mention-id="agt_m" title="agent: agt_m">@多 行</span> 换行名</p>"#,
                "\n"
            ),
        ),
        (
            "无任何链接的普通文本",
            false,
            concat!(r#"<p>无任何链接的普通文本</p>"#, "\n"),
        ),
        (
            "[设计稿](attachment:att_1) 参考",
            false,
            concat!(
                r#"<p><img class="markdown-attachment-image" src="/api/v1/finance/attachments/att_1/file" alt="附件图片" loading="lazy"> 参考</p>"#,
                "\n"
            ),
        ),
        (
            "[**张伟**](agent:agt_1) 强调内层",
            false,
            concat!(
                r#"<p><span class="mention-chip mention-agent" data-mention-kind="agent" data-mention-id="agt_1" title="agent: agt_1">@张伟</span> 强调内层</p>"#,
                "\n"
            ),
        ),
    ];

    #[test]
    fn transform_renders_artifact_resource_chip() {
        let html = render("[调研报告](artifact:art_1) 已交付", None);
        assert!(html.contains("mention-chip mention-artifact"));
        assert!(html.contains("data-mention-kind=\"artifact\""));
        assert!(html.contains("data-mention-id=\"art_1\""));
        // 协议 dest 不裸奔给渲染层
        assert!(!html.contains("artifact:art_1\""));
        assert!(html.contains("已交付"));
    }

    /// 批1 登记语义边界消解实证：已注册非 mention scheme + 结构化内层（加粗）链接，
    /// 批1 吐回「Start+快照纯文本+End」（内层格式丢失且 dest 裸奔），批2 render
    /// 恒 Some 接管后输出资源 chip——吐回分支不再触发。
    #[test]
    fn batch1_semantic_boundary_resolved_by_render_takeover() {
        let html = render("[**张伟**](attachment:att_1) 看看", None);
        // 消解：attachment 内联引用渲染为内联 <img>（复用 /file 字节流接口），内层结构事件被吞并
        assert!(html.contains("markdown-attachment-image"));
        assert!(html.contains("/api/v1/finance/attachments/att_1/file"));
        // 不再退化为 chip（data-mention-id 等 chip 属性不应出现）
        assert!(!html.contains("mention-chip mention-attachment"));
        // 吐回分支（dest 裸奔为 <a href>）不再触发
        assert!(!html.contains("<a href=\"attachment:att_1\">"));
    }

    #[test]
    fn resource_chip_escapes_html() {
        let html = render_resource_chip("attachment", "att_<1>", "<img src=x>");
        assert!(html.contains("&lt;img src=x&gt;"));
        assert!(html.contains("data-mention-id=\"att_&lt;1&gt;\""));
        assert!(html.contains("mention-attachment"));
    }

    fn image_meta(description: &str) -> AttachmentMeta {
        AttachmentMeta {
            description: description.to_string(),
            mime_type: "image/png".to_string(),
            original_name: "设计稿.png".to_string(),
        }
    }

    /// 内联 attachment 引用携带识别摘要时，应在图片下方渲染 <figcaption> 文字总结。
    ///
    /// 回归守卫：description 来自 `AttachmentPo.description`（图片被 AI 识别后写入），
    /// 经 escape_html 后拼入 figcaption，杜绝注入。空描述则只输出 <img>。
    #[test]
    fn attachment_image_renders_figcaption_with_description() {
        let mut map = HashMap::new();
        map.insert("att_1".to_string(), image_meta("一张包含季度图表的截图"));

        let mut options = pulldown_cmark::Options::empty();
        options.insert(pulldown_cmark::Options::ENABLE_TABLES);
        let parser = pulldown_cmark::Parser::new_ext("[设计稿](attachment:att_1) 参考", options);
        let events = transform_mentions(parser, None, Some(&map));
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());

        assert!(html.contains("attachment-figure"));
        assert!(html.contains("<figcaption>"));
        assert!(html.contains("一张包含季度图表的截图"));
        assert!(html.contains("/api/v1/finance/attachments/att_1/file"));
        // 关键：摘要文本必须被转义，不能原样注入
        let mut bad = HashMap::new();
        bad.insert("att_2".to_string(), image_meta("<script>alert(1)</script>"));
        let p2 = pulldown_cmark::Parser::new_ext("[x](attachment:att_2)", options);
        let e2 = transform_mentions(p2, None, Some(&bad));
        let mut h2 = String::new();
        pulldown_cmark::html::push_html(&mut h2, e2.into_iter());
        assert!(
            h2.contains("&lt;script&gt;"),
            "figcaption 文本必须转义：{h2}"
        );
        assert!(!h2.contains("<script>alert"));
    }

    #[test]
    fn attachment_image_omits_figcaption_when_description_empty() {
        // 未提供元信息 map → 维持既有 <img>，无 figure/figcaption
        let mut options = pulldown_cmark::Options::empty();
        options.insert(pulldown_cmark::Options::ENABLE_TABLES);
        let parser = pulldown_cmark::Parser::new_ext("[设计稿](attachment:att_1) 参考", options);
        let events = transform_mentions(parser, None, None);
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());
        assert!(html.contains("<img"));
        assert!(!html.contains("attachment-figure"));
        assert!(!html.contains("figcaption"));

        // 提供了 map 但该 id 无元信息 → 同样维持 <img>
        let mut empty_map = HashMap::new();
        empty_map.insert("other".to_string(), image_meta("别的"));
        let p2 = pulldown_cmark::Parser::new_ext("[设计稿](attachment:att_1) 参考", options);
        let e2 = transform_mentions(p2, None, Some(&empty_map));
        let mut h2 = String::new();
        pulldown_cmark::html::push_html(&mut h2, e2.into_iter());
        assert!(h2.contains("<img"));
        assert!(!h2.contains("attachment-figure"));
    }

    /// 音频附件引用（语音消息 / 混排中的音频）：按 MIME 渲染原生播放器 + 摘要图注，
    /// 与图片 figcaption 同口径（摘要 = 语音转写 / 音频摘要）；摘要必须转义，空摘要不插图注。
    #[test]
    fn attachment_audio_renders_player_and_figcaption() {
        let mut map = HashMap::new();
        map.insert(
            "att_voice".to_string(),
            AttachmentMeta {
                description: "今天天气不错".to_string(),
                mime_type: "audio/webm".to_string(),
                original_name: "voice.webm".to_string(),
            },
        );
        let options = pulldown_cmark::Options::empty();
        let parser = pulldown_cmark::Parser::new_ext("[voice.webm](attachment:att_voice)", options);
        let events = transform_mentions(parser, None, Some(&map));
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());
        assert!(html.contains("<audio"), "音频应渲染原生播放器: {html}");
        assert!(html.contains("class=\"markdown-attachment-audio\""));
        assert!(html.contains("/api/v1/finance/attachments/att_voice/file"));
        assert!(html.contains("attachment-figure"));
        assert!(html.contains("<figcaption>今天天气不错</figcaption>"));
        assert!(!html.contains("<img"), "音频不得渲染成图片: {html}");
        assert!(
            !html.contains("mention-attachment-file"),
            "音频不走文件下载 chip: {html}"
        );

        // 空摘要只出播放器，不插空 figure/figcaption
        let mut empty_desc = HashMap::new();
        empty_desc.insert(
            "att_v2".to_string(),
            AttachmentMeta {
                description: "  ".to_string(),
                mime_type: "audio/ogg".to_string(),
                original_name: "v2.ogg".to_string(),
            },
        );
        let p2 = pulldown_cmark::Parser::new_ext("[v2.ogg](attachment:att_v2)", options);
        let e2 = transform_mentions(p2, None, Some(&empty_desc));
        let mut h2 = String::new();
        pulldown_cmark::html::push_html(&mut h2, e2.into_iter());
        assert!(h2.contains("<audio"));
        assert!(!h2.contains("figcaption"));

        // 摘要文本必须转义，不能原样注入
        let mut evil = HashMap::new();
        evil.insert(
            "att_v3".to_string(),
            AttachmentMeta {
                description: "<script>alert(1)</script>".to_string(),
                mime_type: "audio/mpeg".to_string(),
                original_name: "v3.mp3".to_string(),
            },
        );
        let p3 = pulldown_cmark::Parser::new_ext("[v3.mp3](attachment:att_v3)", options);
        let e3 = transform_mentions(p3, None, Some(&evil));
        let mut h3 = String::new();
        pulldown_cmark::html::push_html(&mut h3, e3.into_iter());
        assert!(h3.contains("&lt;script&gt;"));
        assert!(!h3.contains("<script>alert"));
    }

    /// 真实意图回归守卫：附件不只图片。PDF / 文档 / 视频引用绝不能渲染成 <img>
    /// （浏览器拿到非图片字节只会裂图），必须出可点击下载的文件 chip。
    #[test]
    fn non_image_attachment_renders_download_chip() {
        let mut map = HashMap::new();
        for (id, mime, name) in [
            ("att_pdf", "application/pdf", "季度报告.pdf"),
            ("att_mp4", "video/mp4", "演示.mp4"),
            ("att_doc", "application/msword", "会议纪要.doc"),
        ] {
            map.insert(
                id.to_string(),
                AttachmentMeta {
                    description: String::new(),
                    mime_type: mime.to_string(),
                    original_name: name.to_string(),
                },
            );
        }
        let mut options = pulldown_cmark::Options::empty();
        options.insert(pulldown_cmark::Options::ENABLE_TABLES);
        for id in ["att_pdf", "att_mp4", "att_doc"] {
            let md = format!("[文件](attachment:{id})");
            let parser = pulldown_cmark::Parser::new_ext(&md, options);
            let events = transform_mentions(parser, None, Some(&map));
            let mut html = String::new();
            pulldown_cmark::html::push_html(&mut html, events.into_iter());
            assert!(!html.contains("<img"), "{id} 不应出 <img>：{html}");
            assert!(html.contains("mention-attachment-file"), "{id} 缺文件 chip");
            assert!(html.contains("/file\""), "{id} 缺下载链接");
        }
        // 下载名取元信息里的原始文件名（带扩展名），不拿正文快照的「文件」覆盖
        let parser = pulldown_cmark::Parser::new_ext("[文件](attachment:att_pdf)", options);
        let events = transform_mentions(parser, None, Some(&map));
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());
        assert!(html.contains("季度报告.pdf"), "{html}");
    }

    /// SVG 被服务端强制 attachment 下载（防同源 XSS），MIME 未拉到时落 default
    /// 也不能当图片，两者都走文件 chip 而不是裂图。
    #[test]
    fn svg_and_missing_mime_are_not_inline_images() {
        let mut map = HashMap::new();
        map.insert(
            "att_svg".to_string(),
            AttachmentMeta {
                mime_type: "image/svg+xml".to_string(),
                original_name: "图.svg".to_string(),
                ..Default::default()
            },
        );
        map.insert("att_unknown".to_string(), AttachmentMeta::default());
        let options = pulldown_cmark::Options::empty();
        for id in ["att_svg", "att_unknown"] {
            let md = format!("[图](attachment:{id})");
            let parser = pulldown_cmark::Parser::new_ext(&md, options);
            let events = transform_mentions(parser, None, Some(&map));
            let mut html = String::new();
            pulldown_cmark::html::push_html(&mut html, events.into_iter());
            assert!(!html.contains("<img"), "{id} 不应出 <img>：{html}");
            assert!(html.contains("mention-attachment-file"));
        }
    }

    /// 文件 chip 的 id / 文件名进 HTML 属性，必须转义（防止 `"` 提前闭合属性）。
    #[test]
    fn attachment_file_chip_escapes_html() {
        let html = render_attachment_file("att_\"1", "a\"><script>b.pdf");
        assert!(html.contains("att_&quot;1"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn golden_snapshot_matches_after_thin_wrapper_switch() {
        let mut agents = NameMap::new();
        agents.insert("agt_7f3".to_string(), "李雷".to_string());
        for (md, use_agents, expected) in GOLDEN_HTML_CASES {
            let a = if *use_agents { Some(&agents) } else { None };
            let html = render(md, a);
            assert_eq!(html, *expected, "黄金快照不一致：{md}");
        }
    }

    /// 气泡头部的接收方 chip：Agent 走复用 path（info 配色），用户降级为基础 chip，
    /// 无收件人时不渲染（避免出现空的 `@`）
    #[test]
    fn receiver_chip_renders_agent_and_user() {
        let mut agents = NameMap::new();
        agents.insert("agt_9".to_string(), "李雷".to_string());
        let users = NameMap::new();

        let base = MessageListItem {
            message_id: "m1".to_string(),
            project_id: Some("prj_1".to_string()),
            task_id: None,
            from_id: "user".to_string(),
            from_role: 0,
            to_id: "agt_9".to_string(),
            to_role: 1,
            message_type: 0,
            status: 3,
            content: "进度如何".to_string(),
            reply_to_id: None,
            root_id: None,
            created_at: 0,
            file_type: None,
            file_meta: None,
        };

        let html = receiver_mention_html(&base, &agents, &users).unwrap();
        assert!(html.contains("@李雷"));
        assert!(html.contains("mention-agent"));
        assert!(html.contains("data-mention-id=\"agt_9\""));

        // 接收方是用户 → 基础 chip，不套 Agent 配色
        let mut to_user = base.clone();
        to_user.from_id = "agt_9".to_string();
        to_user.from_role = 1;
        to_user.to_id = "u_1".to_string();
        to_user.to_role = 0;
        let html = receiver_mention_html(&to_user, &agents, &users).unwrap();
        assert!(html.contains("@我"));
        assert!(!html.contains("mention-agent"));

        // 无收件人（默认对话未锚定）→ 不渲染
        let mut no_to = base;
        no_to.to_id = String::new();
        assert!(receiver_mention_html(&no_to, &agents, &users).is_none());
    }
}
