//! 消息增量更新的前端总线（配合后端 SSE `message_update` 事件）
//!
//! 已上屏消息的关联资源（附件 description / 卡片正文等）可能在落库之后继续变化：
//! 典型例子是 Agent 调 `listen_audio` 把语音转写写进附件 `description`。后端写入后推一条
//! `MessageUpdateEvent`，本 store 按 `target_id`（附件 ID）递增一个 revision，相关气泡
//! 把 revision 纳入附件详情拉取的 effect 依赖，从而实现「写入即上屏」。
//!
//! 用 revision 计数（而非直接存 description 文本）的考量：
//! - 附件详情的展示事实源仍是 `get_attachment`（与图片摘要同口径），store 只做「失效信号」；
//! - 同一资源多次更新只递增计数，不缓存内容，避免两处事实源漂移；
//! - 天然支持未来的卡片式增量更新：任何 target_id 都能挂 revision。

use dioxus::prelude::*;
use std::collections::HashMap;

/// 全局消息更新 revision：`target_id -> 累计更新次数`
pub type MessageUpdates = Signal<HashMap<String, u64>>;

/// 在根组件挂载一次，返回总线句柄
pub fn use_provide_message_updates() -> MessageUpdates {
    use_context_provider(|| Signal::new(HashMap::<String, u64>::new()))
}

/// 读取全局总线（须在 `use_provide_message_updates` 之后调用）
pub fn use_message_updates() -> MessageUpdates {
    use_context::<MessageUpdates>()
}

/// 取某个 target 的当前 revision（0 = 从未更新）
pub fn message_update_revision(updates: MessageUpdates, target_id: &str) -> u64 {
    updates.read().get(target_id).copied().unwrap_or(0)
}

/// 标记某个 target 有更新（SSE 收到更新事件时调用）
pub fn bump_message_update(mut updates: MessageUpdates, target_id: impl Into<String>) {
    let mut map = updates.write();
    let entry = map.entry(target_id.into()).or_insert(0);
    *entry = entry.saturating_add(1);
}
