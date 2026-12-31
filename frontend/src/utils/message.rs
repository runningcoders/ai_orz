//! 消息辅助工具 - 消息类型常量、角色映射、乐观消息辅助

use common::api::MessageListItem;
use common::api::message::FileMetaInfo;

use super::time::now_ms;

/// 历史消息每页条数（初始加载与上拉翻页共用）
///
/// ⚠️ 这不是「最多能看到多少条」，而是「一次拉多少条」：对话页与工作台底部对话框
/// 都支持上拉续拉（`before_timestamp`），滚到顶会继续往前翻，直到确实没有更早的消息。
pub const HISTORY_PAGE_SIZE: usize = 50;

/// 历史翻页时「整页都被过滤空」允许连翻的最大页数
///
/// Global（后端 `project_id=None` 不过滤）与 Agent 私聊（to/from 是「或」关系）
/// 拿不到精确的服务端过滤，一页原始消息可能一条可见的都没有。若就此停手，
/// 用户会「滚到顶什么也没多出来」，而列表没变化就再也不会产生滚动事件。
pub const HISTORY_SCAN_MAX_PAGES: usize = 5;

/// 增量兜底轮询的周期（秒）
///
/// SSE 只承诺「在线时尽量实时」：浏览器休眠 / 换网会断线，内存 broadcast（容量 100）
/// 溢出会静默丢事件，两者都不会补发；而展示面是**查库**的，两边一旦漏就是
/// 「刷新才看到」。这条低频轮询把推送面重新对齐到展示面，顺带补上「别的标签页 /
/// 手机发的消息本页没有乐观气泡」。
///
/// 取 5s 是折中：比 SSE 慢但用户几乎无感，请求量 ≈ 12 次/分钟/标签页（不可见时休眠）。
pub const MESSAGE_POLL_SECS: u64 = 5;

/// 增量兜底轮询每次最多取多少条（一次补不完下一拍继续，游标只前进不回退）
pub const MESSAGE_POLL_LIMIT: usize = 50;

/// 把增量消息并入列表：按 `message_id` 去重、并入后保持 `created_at` 正序
///
/// 去重不是可选项：SSE 与轮询会同时送同一条消息（SSE 的 nack 重投也会），
/// 不去重就会出现「同一句话两遍」。
///
/// ⚠️ 同 ID 命中本地**乐观壳**时不是「重复」而是「回填」：发送成功后乐观气泡的
/// `message_id` 已被写成服务端返回的真实 ID（为了让 Agent 回复的引用块按 ID 找到
/// 目标），只剩 `from_id=OPTIMISTIC_USER_ID` / `tmp_` 前缀标记它是本地壳。用户发给
/// Agent 的消息后端不回推 SSE，`replace_tmp_with_real` 那条路永远等不到它；轮询拉回
/// 库里的真实消息若还按同 ID 跳过，乐观壳就会**永久滞留**（缺 `file_meta` / 真实
/// 发送者 / 落库状态，语音气泡的附件摘要也迟迟不刷新）。因此这里必须用真实消息
/// 就地替换，替换不计入 `added`（不触发回滚到底部，避免上翻阅读被打断）。
///
/// 排序同样不是可选项：轮询在**没有游标**时（会话刚切换 / 空会话）取的是「最新
/// 一页」而不是「游标之后的增量」，这一页可能含有列表里还没有的**更早**消息 ——
/// 直接 push 到尾部会让时间线错乱。`sort_by_key` 是稳定排序，同一毫秒内的多条
/// 消息因此保持原有相对顺序，不会因为重排而抖位置。
///
/// 返回实际新增条数，供调用方判断是否需要触发滚动 / 刷新面板。
pub fn append_new_messages(
    current: &mut Vec<MessageListItem>,
    incoming: impl IntoIterator<Item = MessageListItem>,
) -> usize {
    let mut added = 0;
    for msg in incoming {
        if let Some(pos) = current.iter().position(|m| {
            m.message_id == msg.message_id
                && (m.from_id == OPTIMISTIC_USER_ID || m.message_id.starts_with("tmp_"))
        }) {
            current[pos] = msg;
            continue;
        }
        if current.iter().any(|m| m.message_id == msg.message_id) {
            continue;
        }
        current.push(msg);
        added += 1;
    }
    if added > 0 {
        current.sort_by_key(|m| m.created_at);
    }
    added
}

/// 乐观用户消息的占位发送者 ID（见 [`build_optimistic_user_msg`]）
///
/// 后端推回真实消息前，气泡只能拿到这个占位符；比对「是不是我」时必须特判放行。
pub const OPTIMISTIC_USER_ID: &str = "user";

/// 消息类型常量
pub const MSG_TEXT: i32 = 0;
pub const MSG_IMAGE: i32 = 1;
pub const MSG_FILE: i32 = 2;
pub const MSG_AUDIO: i32 = 3;
pub const MSG_VIDEO: i32 = 4;
pub const MSG_TOOL_CALL_REQUEST: i32 = 5;
pub const MSG_TOOL_CALL_RESULT: i32 = 6;
pub const MSG_CONFIRM_REQUEST: i32 = 7;
pub const MSG_CONFIRM_RESPONSE: i32 = 8;
pub const MSG_TASK_ASSIGNMENT: i32 = 9;
pub const MSG_TASK_DISPATCH_NOTIFICATION: i32 = 10;
pub const MSG_PROJECT_FOLLOWUP_NOTIFICATION: i32 = 11;
pub const MSG_AGENT_NOTIFY: i32 = 12;
/// 任务完成回执（对应 common MessageType::TaskCompleted=14）
pub const MSG_TASK_COMPLETED: i32 = 14;
/// 任务待验收知会（对应 common MessageType::TaskPendingReview=15）
pub const MSG_TASK_PENDING_REVIEW: i32 = 15;
/// 混排消息（文本+资源引用混排，对应 common MessageType::Mixed=13；批3 混排主线）
pub const MSG_MIXED: i32 = 13;
/// 日程触发通知（对应 common MessageType::ScheduleTrigger=16；15 已被待验收占用）
pub const MSG_SCHEDULE_TRIGGER: i32 = 16;

/// 消息处理状态「已取消」：对齐 common `MessageStatus::Cancelled = 5`（末位追加，0..=4 不动）。
///
/// 终态、视同已处理，但消息**照常展示**（与 `Recalled=0` 撤回不展示相反）。
/// 前端只看 `MessageListItem.status` 这个 i32，因此用本地常量而**不引 common 枚举变体**
/// —— common 的 `Cancelled` 变体由 T3 在另一分支落地，本分支基线尚未合入。
pub const MSG_STATUS_CANCELLED: i32 = 5;

/// 消息状态角标：仅「已取消」（status == 5）给角标，其余状态不给（不回归其它状态展示）。
///
/// 返回 `(class, 文案)`：配色沿用 `badge hud-badge badge-sm` 基底 + 中性色
/// （自然终结、非异常 —— 对齐授权状态「已过期·已消耗 = neutral」的语义分层；
/// 取消是用户主动行为，不是失败，故不用 badge-error）。
pub fn message_status_badge(status: i32) -> Option<(&'static str, &'static str)> {
    if status == MSG_STATUS_CANCELLED {
        Some(("badge hud-badge badge-sm badge-neutral", "已取消"))
    } else {
        None
    }
}

/// 前端「待处理」展示口径：`Cancelled=5` 是终态（视同已处理），
/// 不得再计入未读角标 / 侧栏红点这类「还等着人看」的展示计数。
///
/// ⚠️ 只约束**展示层**计数；消息状态机本身归后端（status 仍是 i32，前端不改契约）。
pub fn message_counts_as_pending(status: i32) -> bool {
    status != MSG_STATUS_CANCELLED
}

/// 判断是否为旧式「纯附件」消息（图片/文件/视频）
///
/// 语音消息（`MSG_AUDIO`）**不在其中**：它是一等消息类型，走专用语音气泡
/// （原生音频播放 + 转写文字），不能被通用附件占位分支吞掉。
pub fn is_attachment_message(msg_type: i32) -> bool {
    matches!(msg_type, MSG_IMAGE | MSG_FILE | MSG_VIDEO)
}

/// 语音消息（`MSG_AUDIO`）的展示拆解视图
///
/// 语音消息正文承载（可选的平台自带）转写文案与音频附件引用；转写全文写入音频附件
/// `description`（与图片摘要同字段，Agent `listen_audio` 按需补齐），气泡以附件摘要为
/// 展示事实源、正文转写作拉取前 / 失败兜底。
/// 前端气泡与引用预览共用这一份拆解口径，避免两处各写一套解析。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceMessageView {
    /// 音频附件 ID（新形态取第一个 `attachment` 引用；历史存量 `content` 即附件 ID）
    pub audio_id: Option<String>,
    /// 音频文件名（缺省「语音」）
    pub audio_name: String,
    /// 附件字节数（仅历史存量 `file_meta` 可得）
    pub size: Option<u64>,
    /// 展示用转写文字（已剥离音频附件引用与 `[语音转写]` 前缀）
    pub transcript: String,
}

/// 拆解语音消息正文（`MSG_AUDIO`）→ 音频引用 + 转写文字
///
/// 两种存储形态：
/// - 新形态（渠道入站 / 站内语音）：`content` =（渠道平台转写时 `[语音转写]` 文字 +）
///   `[音频名](attachment:id)`（可带附言），
///   第一个 `attachment` 引用即语音音频文件（与 `MessageType::Audio` 的存储契约一致）；
/// - 历史存量：`content` = 附件 ID，`file_meta` 带名称 / 大小，无转写文字。
///
/// 音频引用或 `file_meta` 皆无时（例如附件落库失败仅余转写文本）仍保留文字展示。
pub fn voice_message_view(content: &str, file_meta: Option<&FileMetaInfo>) -> VoiceMessageView {
    if let Some((reference, name, span)) =
        common::markdown_protocol::extract_refs_with_spans(content)
            .into_iter()
            .find(|(reference, _, _)| reference.scheme == "attachment")
    {
        let before = content[..span.start].trim_end();
        let after = content[span.end..].trim_start();
        let rest = match (before.is_empty(), after.is_empty()) {
            (true, _) => after.to_string(),
            (_, true) => before.to_string(),
            (false, false) => format!("{before}\n\n{after}"),
        };
        let audio_name = name.trim();
        return VoiceMessageView {
            audio_id: Some(reference.id),
            audio_name: if audio_name.is_empty() {
                "语音".to_string()
            } else {
                audio_name.to_string()
            },
            size: None,
            transcript: strip_voice_prefix(rest.trim()),
        };
    }
    if let Some(meta) = file_meta {
        let id = content.trim();
        return VoiceMessageView {
            audio_id: (!id.is_empty()).then(|| id.to_string()),
            audio_name: if meta.name.trim().is_empty() {
                "语音".to_string()
            } else {
                meta.name.clone()
            },
            size: Some(meta.size),
            transcript: String::new(),
        };
    }
    VoiceMessageView {
        audio_id: None,
        audio_name: "语音".to_string(),
        size: None,
        transcript: strip_voice_prefix(content.trim()),
    }
}

/// 展示层剥离语音转写标记前缀；`content` 里保留原样（模型侧靠它识别这是转写）。
fn strip_voice_prefix(text: &str) -> String {
    text.strip_prefix("[语音转写]")
        .map(|rest| rest.trim_start().to_string())
        .unwrap_or_else(|| text.to_string())
}

/// 正文为 Markdown 文本、应按 `MSG_TEXT` 走 MarkdownRenderer 的消息类型。
///
/// 除普通文本(0)/混排(13)外，以下类型的 `content` 同样是 Markdown 正文：
/// - 确认请求(7)/确认回复(8)
/// - 任务调度通知(10)/项目跟进通知(11)/Agent 知会(12)：`builder.rs` 用 `format!`
///   拼装的 Markdown（**加粗**、表格、有序列表），或 Agent 的原始输出
/// - 任务完成回执(14)/任务待验收知会(15)：Markdown 表格工作单
///
/// 这些类型若落到渲染器的纯文本兜底分支（`whitespace-pre-wrap`），Markdown 符号
/// 会原样显示，且丢掉统一宽度约束与 hover 操作排。归一化在渲染前完成，只影响
/// 局部类型变量，不改消息数据本身。
pub fn normalize_markdown_type(msg_type: i32) -> i32 {
    match msg_type {
        MSG_CONFIRM_REQUEST
        | MSG_CONFIRM_RESPONSE
        | MSG_TASK_DISPATCH_NOTIFICATION
        | MSG_PROJECT_FOLLOWUP_NOTIFICATION
        | MSG_AGENT_NOTIFY
        | MSG_TASK_COMPLETED
        | MSG_TASK_PENDING_REVIEW
        | MSG_SCHEDULE_TRIGGER => MSG_TEXT,
        other => other,
    }
}

/// 角色 → 头像字符（0=User, 1=Agent, 2=System）
pub fn role_avatar(role: i32) -> &'static str {
    match role {
        0 => "U",
        1 => "A",
        2 => "S",
        _ => "?",
    }
}

/// 角色 → 中文名（0=用户, 1=Agent, 2=系统）
///
/// 用于气泡头部的角色标签，以及发送者名字查不到时的兜底。
pub fn role_label(role: i32) -> &'static str {
    match role {
        0 => "用户",
        1 => "Agent",
        2 => "系统",
        _ => "未知",
    }
}

/// 角色 → CSS class 名（0=user, 1=agent, 2=system）
pub fn role_class(role: i32) -> &'static str {
    match role {
        0 => "user",
        1 => "agent",
        2 => "system",
        _ => "other",
    }
}

/// 名称查找表：实体 ID → 展示名
///
/// 由 `store::directory::Directory` 预载并缓存（Agent 全量 + 组织用户全量）。
pub type NameMap = std::collections::HashMap<String, String>;

/// 解析消息发送者的展示名
///
/// `MessageListItem` 只带 `from_id` / `from_role`，不含发送者名字，
/// 需要按角色到对应的名称表里查：
/// - `from_role = 2`（System）→ 直接返回「系统」
/// - `from_role = 1`（Agent）→ 查 Agent 名称表
/// - `from_role = 0`（User）→ 查用户名称表
///
/// 查不到时回退到 `角色 + ID 前 6 位`，**绝不返回 "user"/"agent" 这类英文角色码**
/// （历史上 message_bubble 曾直接把 `role_class()` 当可见文本渲染，气泡里会显示
/// "user"/"agent" 字样）。
pub fn resolve_sender_name(msg: &MessageListItem, agents: &NameMap, users: &NameMap) -> String {
    match msg.from_role {
        2 => "系统".to_string(),
        1 => agents
            .get(&msg.from_id)
            .cloned()
            .unwrap_or_else(|| short_id(&msg.from_id, "Agent")),
        0 => users
            .get(&msg.from_id)
            .cloned()
            // 查不到 → 就是当前登录用户：组织成员已由 `list_users` 全量预载，
            // 而乐观插入的自发消息 `from_id` 是占位符 "user"
            // （见 build_optimistic_user_msg），本就不该拿去查表。
            .unwrap_or_else(|| "我".to_string()),
        _ => "未知".to_string(),
    }
}

/// 解析消息接收方的展示名
///
/// 与 [`resolve_sender_name`] 对称：按 `to_role` 到对应名称表查 `to_id`。
/// - `to_role = 2`（System）→ 「系统」
/// - `to_role = 1`（Agent）→ Agent 名称表，查不到回退 `Agent + 短 ID`
/// - `to_role = 0`（User）→ 用户名称表；查不到即视为当前登录用户（本机单用户场景）
pub fn resolve_receiver_name(msg: &MessageListItem, agents: &NameMap, users: &NameMap) -> String {
    match msg.to_role {
        2 => "系统".to_string(),
        1 => agents
            .get(&msg.to_id)
            .cloned()
            .unwrap_or_else(|| short_id(&msg.to_id, "Agent")),
        0 => users
            .get(&msg.to_id)
            .cloned()
            .unwrap_or_else(|| "我".to_string()),
        _ => "未知".to_string(),
    }
}

/// 消息是否属于给定项目会话（`project_id = None` 表示「无项目的默认对话」）
///
/// 对话页与工作台的关系图对话框共用这一条判定 —— 两边的「历史加载 / 上拉翻页 /
/// SSE 推送」都必须与它同口径，否则会出现「实时推来的看得到、一刷新就没了」。
pub fn in_project_context(msg: &MessageListItem, project_id: Option<&str>) -> bool {
    match (project_id, msg.project_id.as_deref()) {
        (Some(a), Some(b)) => a == b,
        (None, None) => true,
        _ => false,
    }
}

/// 把内部对话上下文（`None` = 无项目）翻译成**请求侧**的 `project_id` 取值
///
/// 后端 `project_id = None` 的语义是「不限制该条件 / 返回全部消息」，只有传
/// [`DEFAULT_CONVERSATION_PROJECT_ID`](common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID)
/// 哨兵值才会被精确翻译成 `project_id IS NULL`。
///
/// ⚠️ **1V1 私聊不可用本函数**：工作台的 AgentDetail（点选 Agent）与 Global
/// （无上下文 = 与前台接待 Agent 的私聊）都应跨所有项目上下文拉「我 ↔ 目标 Agent」
/// 的双向记录，请求侧必须保持 `None` 并由 `participants` 收窄（统一收口在
/// `pages::workspace::helpers::request_project_scope`）。套用本函数会把带
/// `project_id` 的私聊消息丢掉，表现为「退出上下文后之前聊过的话突然消失」。
/// 本函数只用于专注的项目会话（原样透传 `Some(pid)`）以及 1V1 目标 Agent
/// 尚未就绪时的保守降级（哨兵 = 与我相关的无项目消息）。
///
/// ⚠️ 后端对哨兵还会额外按归属用户收窄（`list_messages` 注入 `root_user_id = ctx.uid()`）：
/// 降级态是「与我相关的无项目消息」集合，不再把同组织其他人的无项目消息拉回来。
/// 项目会话与 1V1 私聊（`None`）不受该收窄影响。
///
/// ⚠️ 前端内部状态（`selected_project` / `chat_project_id`）的 `None` 语义**不变**：
/// `mention_kinds_for`、`is_project_mode` 等都靠 `is_some()` 判定「是否项目会话」，
/// 翻译只发生在 API 调用边界，且只在请求上用翻译后的值，过滤仍用内部值。
pub fn request_scope(project_id: Option<&str>) -> Option<String> {
    match project_id {
        Some(id) => Some(id.to_string()),
        None => Some(common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID.to_string()),
    }
}

/// 消息气泡的视觉档位：决定配色与左右。
///
/// 视角恒为**当前用户**（会话发起者/归属者）：我发的在右，其余在左。
/// 只有我发的用彩色强调——亮橙红（`primary`）；会话目标 Agent=暗色（近黑，
/// 靠边框亮度突出）；系统提示用蓝（信息专用色），其余 Agent 往来（旁听）用暗灰并弱化。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BubbleTone {
    /// 我发的（含乐观消息）→ 右侧 + 亮橙红（primary）
    Mine,
    /// 会话目标 Agent 发的 → 左侧 + 暗色（近黑，边框突出）
    TargetAgent,
    /// 系统提示 → 左侧 + 蓝
    System,
    /// 其余 Agent 往来 → 左侧 + 暗灰 + 弱化
    Other,
}

/// 消息是否由当前用户发出（含乐观消息占位 ID）。
/// `user_id` 未就绪时仅乐观消息算本人，避免把别人的 User 消息误判成我的。
pub fn is_from_me(msg: &MessageListItem, user_id: &str) -> bool {
    msg.from_id == OPTIMISTIC_USER_ID || (!user_id.is_empty() && msg.from_id == user_id)
}

/// 消息的视觉档位：视角恒为当前用户，`target_agent_id` 只决定配色档位。
///
/// 判定顺序：我 → 系统 → 目标 Agent → 其余。乐观消息的 `from_id` 是占位符，
/// 走 [`is_from_me`] 归一后才不会被误判成旁听。
pub fn bubble_tone(
    msg: &MessageListItem,
    user_id: &str,
    target_agent_id: Option<&str>,
) -> BubbleTone {
    if is_from_me(msg, user_id) {
        return BubbleTone::Mine;
    }
    if msg.from_role == 2 {
        return BubbleTone::System;
    }
    if msg.from_role == 1 && target_agent_id.is_some_and(|id| msg.from_id == id) {
        return BubbleTone::TargetAgent;
    }
    BubbleTone::Other
}

/// 回退展示：`<前缀> <ID 前 6 位>`，避免把一长串内部 ID 直接铺到 UI 上
pub fn short_id(id: &str, prefix: &str) -> String {
    if id.is_empty() {
        return prefix.to_string();
    }
    // 按字符边界截断，避免多字节字符被切坏
    let short: String = id.chars().take(6).collect();
    format!("{} {}", prefix, short)
}

/// 生成乐观消息的临时 ID（tmp_<ms>_<random>，避免同毫秒碰撞）
pub fn tmp_msg_id() -> String {
    let random = (js_sys::Math::random() * 1_000_000_000.0) as u32;
    format!("tmp_{}_{:09}", now_ms(), random)
}

/// 用真实消息替换本地乐观气泡。
///
/// 匹配顺序：
/// 1. **按 message_id 精确对齐** —— 气泡在发送响应回来后已被重键为真实 ID
///    （见 `build_optimistic_user_msg` 各调用方），此时 ID 就是最稳的对应关系。
/// 2. 按 content 兜底 —— 覆盖尚未重键（仍是 `tmp_` 前缀）的气泡。
///
/// ⚠️ 只移除**本地气泡**（`tmp_` 前缀，或占位发送者 `OPTIMISTIC_USER_ID`）：
/// 真实消息的重复推送不得命中，否则会把列表里已有的同一条删掉再追加到末尾，
/// 表现为「消息跳到最后」。重复推送由调用方的 ID 去重拦掉。
/// 只移除第一条匹配，避免连发同内容消息时误删。
pub fn replace_tmp_with_real(msgs: &mut Vec<MessageListItem>, real_msg: &MessageListItem) {
    let is_provisional =
        |m: &MessageListItem| m.message_id.starts_with("tmp_") || m.from_id == OPTIMISTIC_USER_ID;

    if let Some(pos) = msgs
        .iter()
        .position(|m| is_provisional(m) && m.message_id == real_msg.message_id)
    {
        msgs.remove(pos);
        return;
    }

    if let Some(pos) = msgs
        .iter()
        .position(|m| m.message_id.starts_with("tmp_") && m.content == real_msg.content)
    {
        msgs.remove(pos);
    }
}

/// 构造乐观用户消息（发送成功后立即显示，SSE 真实消息到达后由 replace_tmp_with_real 替换）
/// 构造乐观用户消息（普通文本 / 混排；语音消息走 [`build_optimistic_voice_msg`]）
pub fn build_optimistic_user_msg(
    content: String,
    project_id: Option<String>,
    task_id: Option<String>,
    to_agent_id: Option<String>,
) -> MessageListItem {
    build_optimistic_message(content, project_id, task_id, to_agent_id, MSG_TEXT)
}

/// 构造乐观语音消息（`MSG_AUDIO`）：刚发出的语音立刻走专用语音气泡（音频播放器），
/// 不经过 `MSG_TEXT | MSG_MIXED` Markdown 路径
pub fn build_optimistic_voice_msg(
    content: String,
    project_id: Option<String>,
    task_id: Option<String>,
    to_agent_id: Option<String>,
) -> MessageListItem {
    build_optimistic_message(content, project_id, task_id, to_agent_id, MSG_AUDIO)
}

fn build_optimistic_message(
    content: String,
    project_id: Option<String>,
    task_id: Option<String>,
    to_agent_id: Option<String>,
    message_type: i32,
) -> MessageListItem {
    MessageListItem {
        message_id: tmp_msg_id(),
        project_id,
        task_id,
        from_id: OPTIMISTIC_USER_ID.to_string(),
        from_role: 0,
        to_id: to_agent_id.unwrap_or_default(),
        to_role: 1,
        message_type,
        status: 3,
        content,
        reply_to_id: None,
        root_id: None,
        created_at: now_ms(),
        file_type: None,
        file_meta: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 源码结构守卫辅助：切出 tests 模块之前的代码区（include_str! 是全文件，
    /// 测试模块自身字符串字面量也会被计入，必须排除）。
    fn code_region(src: &str) -> &str {
        src.split("#[cfg(test)]").next().unwrap_or(src)
    }

    #[test]
    fn msg_mixed_constant_matches_backend_mixed() {
        // 批3：前端 MSG_MIXED 与 common MessageType::Mixed 数值（13）对齐
        assert_eq!(MSG_MIXED, 13);
        assert_ne!(MSG_MIXED, MSG_TEXT);
        assert_ne!(MSG_MIXED, MSG_TASK_ASSIGNMENT);
    }

    #[test]
    fn optimistic_msg_types_are_text_or_audio_without_mixed_leak() {
        // 乐观消息只允许两种明确类型：普通消息 MSG_TEXT、语音消息 MSG_AUDIO。
        // Mixed=13 写入路径仅 handler 单点（前端零写入路径），协议 chip 化由渲染层统一承担。
        //
        // ⚠️ 不直接调用 build_optimistic_*：其内部 tmp_msg_id() 依赖 js_sys
        // （wasm-bindgen 导入函数），原生测试 target 会 panic；改用源码结构守卫。
        let src = include_str!("message.rs");
        let code = code_region(src);
        assert!(
            !code.contains("message_type: MSG_MIXED"),
            "乐观消息不得硬编码 Mixed"
        );
        assert!(
            code.contains(
                "build_optimistic_message(content, project_id, task_id, to_agent_id, MSG_TEXT)"
            ),
            "普通乐观消息必须走 MSG_TEXT"
        );
        assert!(
            code.contains(
                "build_optimistic_message(content, project_id, task_id, to_agent_id, MSG_AUDIO)"
            ),
            "语音乐观消息必须走 MSG_AUDIO（专用语音气泡）"
        );
        assert!(
            code.contains("pub fn build_optimistic_voice_msg("),
            "语音消息必须有独立的乐观构建入口（走 MSG_AUDIO 专用气泡）"
        );
        assert_eq!(
            code.matches("build_optimistic_message(").count(),
            3,
            "内部统一构建函数 + 两个公开入口（Text / Audio）"
        );
    }

    #[test]
    fn text_and_mixed_share_render_paths() {
        // 批3 主副渲染分支合并守卫：MSG_MIXED 与 MSG_TEXT 同路直渲染，
        // 任一渲染面回退/移除 MSG_MIXED 分支时本测试即失败暴露。
        // 富消息渲染已抽到共享组件（对话页 / 专注态复用），守卫跟着指向新位置。
        let rich = include_str!("../components/chat/rich_message.rs");
        assert_eq!(
            rich.matches("MSG_TEXT | MSG_MIXED => {").count(),
            1,
            "rich_message.rs 主渲染 match 须恰一处 MSG_TEXT|MSG_MIXED 合并臂"
        );
        // 对话页不得再保留第二套富消息渲染：两处漂移正是本次抽取要消除的问题
        let chat = include_str!("../pages/message/chat.rs");
        assert_eq!(
            chat.matches("MSG_TEXT | MSG_MIXED => {").count(),
            0,
            "chat.rs 不应再保留本地富消息渲染（须复用 RichMessageItem）"
        );
        let bubble = include_str!("../components/chat/message_bubble.rs");
        // 副渲染把归一化结果落在局部 `message_type`（不 clone 整条 MessageListItem，
        // 见 `render_content` 注释），守卫跟着认这个形态。
        assert_eq!(
            bubble
                .matches("message_type == MSG_TEXT || message_type == MSG_MIXED")
                .count(),
            1,
            "message_bubble.rs 副渲染须恰一处 Text||Mixed 合并条件"
        );
    }

    /// A7：语音提交的消息（不做 SSE 推送，后端 `voice/commit.rs` 直写 Processed）
    /// 只能靠 `feed.rs` 的 5s 兜底轮询上屏 —— 这条断言钉住「不刷新也能在 ≤5s 内看到」的 SLA。
    /// 断的是：有人把间隔调大到 >5s（或删掉轮询）就会红。
    #[test]
    fn a7_poll_interval_meets_visible_sla() {
        let secs: u64 = super::MESSAGE_POLL_SECS;
        assert!(
            secs <= 5,
            "语音提交后不刷新可见的 SLA 是 ≤5s（当前 {secs}s）"
        );
        let feed = include_str!("../pages/workspace/feed.rs");
        assert!(
            feed.contains("use_polling_fallback(signals, auth)"),
            "工作台必须挂兜底轮询：语音提交不发 SSE 事件，撤了轮询就只剩刷新可见"
        );
    }

    #[test]
    fn rich_message_all_text_paths_are_collapsible() {
        // 长消息折叠是「所有消息」的保护，不是 TEXT/MIXED 的专属装饰。
        // 正文渲染路径每条都必须包 CollapsibleContent：
        //   rich_message.rs 5 条：
        //     1) TEXT/MIXED 主路径   2) 未知类型兜底（历史 ae27fe4c 漏包处）
        //     3) 工具卡 JSON 解析失败  4) 任务卡 JSON 解析失败
        //     5) 任务卡 JSON 解析成功后的 description 正文（Ok 分支同样会超长）
        //   voice_message.rs 1 条（Audio 专用气泡的转写图注，富消息与备用气泡共用）：
        //     6) 语音附件摘要转写
        // 任一处漏包，该类型的长消息就会把整屏消息流顶走。
        let rich = code_region(include_str!("../components/chat/rich_message.rs"));
        let voice = code_region(include_str!("../components/chat/voice_message.rs"));
        assert_eq!(
            rich.matches("CollapsibleContent {").count(),
            5,
            "富消息 5 条正文渲染路径须包 CollapsibleContent（含兜底与任务卡）"
        );
        assert_eq!(
            voice.matches("CollapsibleContent {").count(),
            1,
            "语音气泡转写图注须包 CollapsibleContent（共享组件 voice_message.rs）"
        );
        assert_eq!(
            rich.matches("Err(_) => rsx! {").count(),
            2,
            "工具卡 / 任务卡各一条 JSON 解析失败分支"
        );
    }

    /// 语音消息是一等类型（`Audio`）：走专用语音气泡（音频播放 + 转写文字），
    /// 不归一为 `Mixed`、不被 `is_attachment_message` 当旧式附件，也不走 Text/Mixed 渲染臂。
    ///
    /// 后端 producer 按 `Audio` 提交（正文仅音频引用 + 可选附言/平台自带转写；Agent 需要时
    /// 调 `listen_audio` 按需转写）；若哪天改回 `Text`/`Mixed`，
    /// 专用播放/渲染逻辑就失效，本守卫随即变红。
    #[test]
    fn voice_messages_use_dedicated_audio_path_not_mixed_or_attachment() {
        assert!(
            !is_attachment_message(MSG_AUDIO),
            "语音消息不得被归入旧式纯附件类型"
        );
        assert!(
            !is_attachment_message(MSG_MIXED),
            "Mixed 不得被当成旧式附件占位消息"
        );
        assert_eq!(normalize_markdown_type(MSG_AUDIO), MSG_AUDIO);
        assert_eq!(normalize_markdown_type(MSG_MIXED), MSG_MIXED);

        let rich = code_region(include_str!("../components/chat/rich_message.rs"));
        let voice_branch = rich
            .find("if msg.message_type == MSG_AUDIO {")
            .expect("富消息气泡必须先分派 Audio 专用渲染");
        let attachment_branch = rich
            .find("if is_attachment_message(msg.message_type) {")
            .expect("富消息保留旧式附件分支");
        assert!(
            voice_branch < attachment_branch,
            "Audio 分支必须在通用附件分支之前，否则语音会被附件占位吞掉"
        );
        assert!(
            rich.contains("fn render_voice_message("),
            "语音气泡须由专用渲染函数承担（音频播放器 + 附件摘要图注）"
        );
        assert!(
            rich.contains("VoiceMessageBody {"),
            "语音气泡展示须走共享组件（拉附件 description 作图注）"
        );

        let bubble = code_region(include_str!("../components/chat/message_bubble.rs"));
        let bubble_voice = bubble
            .find("if message_type == MSG_AUDIO {")
            .expect("备用消息气泡必须先分派 Audio 专用渲染");
        let bubble_attachment = bubble
            .find("if is_attachment_message(message_type) {")
            .expect("备用消息气泡保留旧式附件分支");
        assert!(
            bubble_voice < bubble_attachment,
            "message_bubble 的 Audio 分支同样必须先于附件分支"
        );
        assert!(
            bubble.contains("VoiceMessageBody {"),
            "备用气泡的语音展示同样须走共享组件"
        );

        // producer 源码守卫：语音入站固定按 Audio 提交（不归一为 Mixed），
        // 转写文本写入音频附件 description（与图片摘要同字段）
        let producer = include_str!("../../../src/producer/message_channel.rs");
        assert!(
            producer.contains("MessageType::Audio"),
            "入站语音必须按 Audio 提交"
        );
        assert!(
            producer
                .contains("if audio_attachment_id.is_some() && inbound_attachments.len() == 1 {"),
            "语音类型判定须以音频附件落库成功且为唯一附件为准（Audio 特化契约）"
        );
        assert!(
            producer.contains("describe_attachment"),
            "语音转写须写入音频附件 description（与图片摘要同字段）"
        );
        assert!(
            producer.contains("DESCRIPTION_SOURCE_ASR"),
            "语音转写摘要须标记 ASR 来源"
        );
    }

    #[test]
    fn voice_message_view_splits_transcript_and_audio_ref() {
        let view = voice_message_view(
            "[语音转写] 今天天气不错\n\n[voice.webm](attachment:att_voice_1)",
            None,
        );
        assert_eq!(view.audio_id.as_deref(), Some("att_voice_1"));
        assert_eq!(view.audio_name, "voice.webm");
        assert_eq!(view.transcript, "今天天气不错");
        assert_eq!(view.size, None);
    }

    #[test]
    fn voice_message_view_keeps_caption_and_only_strips_transcript_prefix() {
        let view = voice_message_view(
            "[语音转写] 帮我记一下\n\n[voice.ogg](attachment:att_voice_2)\n\n[语音转写] 第二段",
            None,
        );
        assert_eq!(view.audio_id.as_deref(), Some("att_voice_2"));
        assert_eq!(view.audio_name, "voice.ogg");
        assert_eq!(view.transcript, "帮我记一下\n\n[语音转写] 第二段");
    }

    #[test]
    fn voice_message_view_supports_legacy_file_meta_shape() {
        let meta = FileMetaInfo {
            name: "legacy.webm".to_string(),
            mime_type: "audio/webm".to_string(),
            size: 42,
        };
        let view = voice_message_view("att_legacy_1", Some(&meta));
        assert_eq!(view.audio_id.as_deref(), Some("att_legacy_1"));
        assert_eq!(view.audio_name, "legacy.webm");
        assert_eq!(view.size, Some(42));
        assert_eq!(view.transcript, "");
    }

    #[test]
    fn voice_message_view_without_audio_ref_or_meta_keeps_transcript_only() {
        let view = voice_message_view("[语音转写] 只有文字", None);
        assert_eq!(view.audio_id, None);
        assert_eq!(view.audio_name, "语音");
        assert_eq!(view.transcript, "只有文字");

        let unavailable = voice_message_view("[语音消息]（转写暂不可用）", None);
        assert_eq!(unavailable.audio_id, None);
        assert_eq!(unavailable.transcript, "[语音消息]（转写暂不可用）");
    }

    #[test]
    fn notification_types_normalize_to_markdown_text() {
        // 通知/伴生类（正文是 Markdown）须归一到 MSG_TEXT 走 MarkdownRenderer
        for t in [
            MSG_CONFIRM_REQUEST,
            MSG_CONFIRM_RESPONSE,
            MSG_TASK_DISPATCH_NOTIFICATION,
            MSG_PROJECT_FOLLOWUP_NOTIFICATION,
            MSG_AGENT_NOTIFY,
            MSG_TASK_COMPLETED,
            MSG_TASK_PENDING_REVIEW,
        ] {
            assert_eq!(normalize_markdown_type(t), MSG_TEXT, "type={t}");
        }
        // 结构化载荷与普通文本/混排保持原值，不能被误归一
        for t in [
            MSG_TEXT,
            MSG_MIXED,
            MSG_IMAGE,
            MSG_FILE,
            MSG_TOOL_CALL_REQUEST,
            MSG_TOOL_CALL_RESULT,
            MSG_TASK_ASSIGNMENT,
        ] {
            assert_eq!(normalize_markdown_type(t), t, "type={t}");
        }
    }

    /// 构造一条最小可用的消息（`build_optimistic_user_msg` 依赖 js_sys，原生测试用不了）
    fn item(id: &str, created_at: i64) -> MessageListItem {
        MessageListItem {
            message_id: id.to_string(),
            project_id: Some("p1".to_string()),
            task_id: None,
            from_id: "a1".to_string(),
            from_role: 1,
            to_id: "u1".to_string(),
            to_role: 0,
            message_type: MSG_TEXT,
            status: 3,
            content: id.to_string(),
            reply_to_id: None,
            root_id: None,
            created_at,
            file_type: None,
            file_meta: None,
        }
    }

    #[test]
    fn append_dedupes_and_keeps_timeline_sorted() {
        // 无游标的轮询取的是「最新一页」，其中可能含有列表里还没有的**更早**消息；
        // 直接 push 到尾部会让时间线错乱（表现为新消息插在历史中间之后）。
        let mut current = vec![item("m2", 200), item("m3", 300)];
        let added = append_new_messages(
            &mut current,
            vec![
                item("m1", 100),
                // 与 m2 同毫秒：稳定排序须保持「已在列表的在前」
                item("m2", 200),
                item("m2-dup", 200),
                item("m4", 400),
            ],
        );
        assert_eq!(added, 3, "按 message_id 去重后应新增 3 条");
        let ids: Vec<&str> = current.iter().map(|m| m.message_id.as_str()).collect();
        assert_eq!(ids, vec!["m1", "m2", "m2-dup", "m3", "m4"]);
    }

    #[test]
    fn append_returns_zero_without_touching_order() {
        let mut current = vec![item("m1", 100), item("m2", 200)];
        assert_eq!(append_new_messages(&mut current, vec![item("m1", 100)]), 0);
        let ids: Vec<&str> = current.iter().map(|m| m.message_id.as_str()).collect();
        assert_eq!(ids, vec!["m1", "m2"], "全为重复时不得重排（避免界面抖动）");
    }

    #[test]
    fn append_replaces_optimistic_shell_with_real_message() {
        // 乐观气泡发送成功后已被回填真实 ID（引用块要按 ID 解析），只剩占位 from_id
        // 可辨；用户发给 Agent 的消息后端不回推 SSE，轮询是唯一回填通道 —— 同 ID
        // 必须是"替换"而非"跳过"，否则乐观壳永久滞留（缺 file_meta / 真实发送者）。
        let mut shell = item("real-1", 100);
        shell.from_id = OPTIMISTIC_USER_ID.to_string();
        shell.from_role = 0;
        let mut current = vec![shell];

        let mut real = item("real-1", 100);
        real.from_id = "u1".to_string();
        real.content = "完整正文".to_string();
        assert_eq!(append_new_messages(&mut current, vec![real]), 0); // 替换不计新增
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].from_id, "u1", "乐观壳必须被真实消息替换");
        assert_eq!(current[0].content, "完整正文");

        // 再拉一次同一条（此刻已是真身）不得重复推送、不得被当成新消息
        assert_eq!(
            append_new_messages(&mut current, vec![item("real-1", 100)]),
            0
        );
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].from_id, "u1", "真实消息不得被后续轮询覆盖");
    }

    #[test]
    fn voice_bubble_refreshes_attachment_meta_on_message_backfill() {
        let body = include_str!("../components/chat/voice_message.rs");
        assert!(
            body.contains("&(audio_id.clone(), refresh_key, revision)"),
            "语音气泡须把消息身份 + 增量更新 revision 纳入附件详情拉取依赖（写入即上屏）"
        );
        for src in [
            include_str!("../components/chat/rich_message.rs"),
            include_str!("../components/chat/message_bubble.rs"),
        ] {
            assert!(
                src.contains("refresh_key: msg.from_id.clone()"),
                "两处 VoiceMessageBody 调用点都须传 refresh_key（乐观壳回填后触发重拉）"
            );
        }
    }

    #[test]
    fn counter_states_only_react_to_messages_addressed_to_me() {
        // 受众推送上线后，项目内的 Agent 间交流 / 任务知会 / 工具调用也会推到本端。
        // 它们是**旁听内容**：正常上屏即可，但不能驱动两个「计数型」状态 ——
        // 未读角标按条 `+= 1`（会暴涨）、`is_typing`（会在 Agent 还在干活时被提前清掉）。
        let chat = include_str!("../pages/message/chat.rs");
        // 未读角标分支：必须限定 to_role == 0（发给我的），否则旁观消息会让角标暴涨；
        // 且已取消（status=5）是终态 → 由 `message_counts_as_pending` 排除在未读计数外（T6）。
        // 逐词比对前先压掉空白：条件跨行后精确字符串断言会失效，语义不变。
        let chat_flat: String = chat.split_whitespace().collect();
        assert!(
            chat_flat.contains(
                "msg.to_role==0&&msg.message_type==MSG_TEXT&&message_counts_as_pending(msg.status)"
            ),
            "未读角标分支必须限定 to_role == 0（发给我的）且排除已取消，否则旁观/取消消息会污染角标"
        );
        assert!(
            chat.contains("let for_me = msg.to_role == 0;"),
            "SSE 分支须按 to_role 判定「回复到了」，旁观消息不得清 is_typing"
        );
        assert!(
            chat.contains("let for_me = fresh.iter().any(|m| m.to_role == 0);"),
            "轮询兜底分支同样不得被旁观消息清 is_typing"
        );
    }

    #[test]
    fn bubble_tone_decides_side_not_role() {
        // 视角恒为用户：我发的在右，其余在左 —— 不再按 Role=User 恒在右
        let from_agent = item("m1", 100); // a1(Agent) → u1(User)
        assert_eq!(
            bubble_tone(&from_agent, "u1", Some("a1")),
            BubbleTone::TargetAgent
        );
        let mut from_me = item("m2", 200);
        from_me.from_id = "u1".to_string();
        from_me.from_role = 0;
        assert_eq!(bubble_tone(&from_me, "u1", Some("a1")), BubbleTone::Mine);
        // 关键回归：同组织另一个用户发的消息，在 A 的视角下不靠右、且弱化
        let mut from_other = item("m3", 300);
        from_other.from_id = "u2".to_string();
        from_other.from_role = 0;
        assert_eq!(
            bubble_tone(&from_other, "u1", Some("a1")),
            BubbleTone::Other
        );
        // 乐观消息（刚发出、未回填真实 ID）算我
        let mut optimistic = item("m4", 400);
        optimistic.from_id = OPTIMISTIC_USER_ID.to_string();
        optimistic.from_role = 0;
        assert_eq!(bubble_tone(&optimistic, "u1", Some("a1")), BubbleTone::Mine);
    }

    #[test]
    fn bubble_tone_four_tiers() {
        // 四档：我=亮橙红(primary) / 目标 Agent=暗色(近黑) / 系统=蓝 / 其余 Agent=暗灰弱化
        let mut system = item("m1", 100);
        system.from_role = 2;
        system.from_id = "system".to_string();
        assert_eq!(bubble_tone(&system, "u1", Some("a1")), BubbleTone::System);

        // 系统消息优先于目标 Agent：即使 from_id 恰好等于 target_agent_id 也判 System
        let mut system_collision = item("m3", 150);
        system_collision.from_role = 2;
        system_collision.from_id = "a1".to_string();
        assert_eq!(
            bubble_tone(&system_collision, "u1", Some("a1")),
            BubbleTone::System
        );

        // 目标 Agent 发的 = 主色；非目标 Agent 发的 = 其余（灰）
        let mut peer_agent = item("m2", 200);
        peer_agent.from_role = 1;
        peer_agent.from_id = "a2".to_string();
        peer_agent.to_id = "a3".to_string();
        peer_agent.to_role = 1;
        assert_eq!(
            bubble_tone(&peer_agent, "u1", Some("a1")),
            BubbleTone::Other
        );
        peer_agent.from_id = "a1".to_string();
        assert_eq!(
            bubble_tone(&peer_agent, "u1", Some("a1")),
            BubbleTone::TargetAgent
        );

        // 无目标 Agent（项目群聊未指定 owner）时，所有 Agent 消息落「其余」
        peer_agent.from_id = "a2".to_string();
        assert_eq!(bubble_tone(&peer_agent, "u1", None), BubbleTone::Other);
    }

    // ── T6：「已取消」角标（status == 5，照常展示） ──

    /// 断的是：status == 5 → 恰好返回「已取消」角标；0..=4 各状态一律不给角标。
    /// （角标只在已取消出现，其他状态不回归。）
    #[test]
    fn cancelled_status_gets_badge_and_other_statuses_do_not() {
        let (cls, text) = message_status_badge(5).expect("status==5 必须给「已取消」角标");
        assert_eq!(text, "已取消");
        assert!(
            cls.starts_with("badge hud-badge badge-sm "),
            "角标基底须与全站 hud-badge 统一: {cls}"
        );
        for st in 0..=4 {
            assert!(
                message_status_badge(st).is_none(),
                "status={st} 不得出现「已取消」角标"
            );
        }
    }

    /// 断的是：Cancelled 是终态、不算「待处理」—— 未读角标 / 侧栏红点的口径
    /// （message_counts_as_pending）对它返回 false，其余状态保持 true。
    #[test]
    fn cancelled_is_not_counted_as_pending() {
        assert!(!message_counts_as_pending(5));
        for st in [0, 1, 2, 3, 4] {
            assert!(message_counts_as_pending(st), "status={st} 不得被误排除");
        }
    }

    /// 断的是：三处消息渲染（富消息气泡 / 简版气泡 / 话题链）都通过
    /// message_status_badge(msg.status) 挂角标 —— 少一处即「某个页面看不到已取消」。
    #[test]
    fn all_message_renderers_attach_cancelled_badge() {
        for (name, src) in [
            (
                "rich_message",
                include_str!("../components/chat/rich_message.rs"),
            ),
            (
                "message_bubble",
                include_str!("../components/chat/message_bubble.rs"),
            ),
            (
                "thread_chain",
                include_str!("../components/chat/thread_chain.rs"),
            ),
        ] {
            assert!(
                src.contains("message_status_badge(msg.status)"),
                "{name} 未按 msg.status 挂「已取消」角标"
            );
        }
    }

    /// 断的是：已取消消息**照常展示** —— 前端各处过滤（上下文过滤 / 展示白名单）
    /// 不得按 status 把 status==5 滤掉（与「撤回不展示」相反）。
    #[test]
    fn cancelled_messages_are_not_filtered_out_of_lists() {
        let helpers = include_str!("../pages/workspace/helpers.rs");
        let code = code_region(helpers);
        assert!(
            !code.contains("msg.status"),
            "消息上下文过滤不得读 status（已取消要照常展示）"
        );
        let utils = code_region(include_str!("message.rs"));
        assert!(
            !utils.contains("MSG_STATUS_CANCELLED => false"),
            "不得在消息展示链路上把 Cancelled 判为不可见"
        );
    }
}
