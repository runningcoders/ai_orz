//! 消息辅助工具 - 消息类型常量、角色映射、乐观消息辅助

use common::api::MessageListItem;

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

/// 判断是否为附件消息（图片/文件/音频/视频）
pub fn is_attachment_message(msg_type: i32) -> bool {
    matches!(msg_type, MSG_IMAGE | MSG_FILE | MSG_AUDIO | MSG_VIDEO)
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

/// 把内部对话上下文（`None` = 默认对话）翻译成**请求侧**的 `project_id` 取值
///
/// 后端 `project_id = None` 的语义是「不限制该条件 / 返回全部消息」，只有传
/// [`DEFAULT_CONVERSATION_PROJECT_ID`](common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID)
/// 哨兵值才会被精确翻译成 `project_id IS NULL`。所以默认对话在发请求前必须翻一刀，
/// 否则拉回来的是全组织消息、只能靠前端过滤，`total` / `has_more` 会失真，
/// 一页被滤空还会让上拉卡在原地翻不到更早的历史。
///
/// ⚠️ 只对**默认对话**用。Agent 私聊的 `None` 含义是「不过滤 / 全部消息」——
/// 它没有项目域、另按 to/from 收窄，套用本函数会把带 `project_id` 的私聊消息丢掉。
///
/// ⚠️ 后端对哨兵还会额外按归属用户收窄（`list_messages` 注入 `root_user_id = ctx.uid()`）：
/// 默认对话现在是「与我相关的无项目消息」集合，不再把同组织其他人的无项目消息拉回来。
/// 项目会话与 Agent 私聊（`None`）不受该收窄影响。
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
pub fn build_optimistic_user_msg(
    content: String,
    project_id: Option<String>,
    task_id: Option<String>,
    to_agent_id: Option<String>,
) -> MessageListItem {
    MessageListItem {
        message_id: tmp_msg_id(),
        project_id,
        task_id,
        from_id: OPTIMISTIC_USER_ID.to_string(),
        from_role: 0,
        to_id: to_agent_id.unwrap_or_default(),
        to_role: 1,
        message_type: MSG_TEXT,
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
    fn optimistic_msg_stays_text_without_mixed_leak() {
        // 乐观消息硬编码 MSG_TEXT（批3 方案 §7 不改面）：Mixed=13 写入路径仅 handler
        // 单点（前端零写入路径），协议 chip 化由渲染层统一承担。
        //
        // ⚠️ 不直接调用 build_optimistic_user_msg：其内部 tmp_msg_id() 依赖
        // js_sys（wasm-bindgen 导入函数），原生测试 target 会 panic；改用源码结构守卫。
        let src = include_str!("message.rs");
        let occurrences = code_region(src).matches("message_type: MSG_TEXT,").count();
        assert_eq!(
            occurrences, 1,
            "build_optimistic_user_msg 须维持硬编码 MSG_TEXT（零 Mixed 泄漏）"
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

    #[test]
    fn rich_message_all_text_paths_are_collapsible() {
        // 长消息折叠是「所有消息」的保护，不是 TEXT/MIXED 的专属装饰。
        // rich_message.rs 有且仅有 5 条正文渲染路径，每条都必须包 CollapsibleContent：
        //   1) TEXT/MIXED 主路径   2) 未知类型兜底（历史 ae27fe4c 漏包处）
        //   3) 工具卡 JSON 解析失败  4) 任务卡 JSON 解析失败
        //   5) 任务卡 JSON 解析成功后的 description 正文（Ok 分支同样会超长）
        // 任一处漏包，该类型的长消息就会把整屏消息流顶走。
        let rich = code_region(include_str!("../components/chat/rich_message.rs"));
        assert_eq!(
            rich.matches("CollapsibleContent {").count(),
            5,
            "富消息 5 条正文渲染路径都须包 CollapsibleContent（含兜底与任务卡 Ok/Err）"
        );
        assert_eq!(
            rich.matches("Err(_) => rsx! {").count(),
            2,
            "工具卡 / 任务卡各一条 JSON 解析失败分支"
        );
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
    fn counter_states_only_react_to_messages_addressed_to_me() {
        // 受众推送上线后，项目内的 Agent 间交流 / 任务知会 / 工具调用也会推到本端。
        // 它们是**旁听内容**：正常上屏即可，但不能驱动两个「计数型」状态 ——
        // 未读角标按条 `+= 1`（会暴涨）、`is_typing`（会在 Agent 还在干活时被提前清掉）。
        let chat = include_str!("../pages/message/chat.rs");
        assert!(
            chat.contains("msg.to_role == 0 && msg.message_type == MSG_TEXT"),
            "未读角标分支必须限定 to_role == 0（发给我的），否则旁观消息会让角标暴涨"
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
}
