//! 旁路大脑的输入锚点（唤醒信号 + 单飞 + 增量游标，正文在 messages 表）。
//!
//! ⚠️ 正文不再由 signal payload 搬运，也不缓存在内存队列：消息落库后由
//! `agent.reflex.input` 只投一条触发信号（`message_id` + 项目/任务上下文）。
//! worker 被唤醒后，domain 侧按 `message_id` 读出首条正文，把游标立在该消息上；
//! 思考循环每轮用 `(agent, project, task) + 游标` 查 messages 表拉增量、推进游标。
//! 这样信号丢了也不丢正文——下一轮查库会把滞留的消息一并带上。
//!
//! 一个 Agent 一份锚点，由 `ReflexHost` 私有持有（不是 static 总线）。大小写
//! 的 `pending` 队列收集尚未启动思考的触发信号；`running` 标志保证同一 Agent
//! 同时只有一个旁路大脑 worker，避免连发消息拉起多个独立思考并发写产物。
//! `cursor` 是跨轮（也跨 worker 接力）的查库位置，只在更晚的消息上单调推进。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::signal::SensorSignal;

/// 增量查库游标：已消费到的最后一条消息（created_at + id 做同毫秒 tie-break）。
pub type GuidanceCursor = (i64, String);

/// 内部消息类型：统一入同一个锚点，由类型决定唤醒大脑还是小脑。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuidanceKind {
    /// 旁路大脑：指导 / 退出复盘（正文来自消息或 inline）。
    #[default]
    Brain,
    /// 小脑：poll 调参（第二个问题，不阻塞动作链路）。
    PollTune,
}

/// 一条旁路触发：正文在库里按 `message_id` 取；内部指令（退出复盘）不走库。
#[derive(Debug, Clone)]
pub struct GuidanceItem {
    /// 触发消息 id（已落库）。为空表示纯内部指令。
    pub message_id: String,
    /// 消息自带的项目上下文（优先于会话绑定）。
    pub project_id: String,
    /// 消息自带的任务上下文（优先于会话绑定）。
    pub task_id: String,
    /// 不落库的内部指令正文（退出复盘 / 调参升级）。有值时直接用，不查库、不进游标。
    pub inline: Option<String>,
    /// 内部指令的场景词；`None` = 按旧口径（inline → Review，否则 Guidance）。
    pub scene: Option<crate::models::prompt_builder::ReflexPromptScene>,
    /// 消息类型：路由到大脑还是小脑。
    pub kind: GuidanceKind,
    /// 小脑 poll 调参用的当帧刺激（仅 `PollTune`）。
    pub signal: Option<SensorSignal>,
    /// 小脑 poll 调参用的变化原因（仅 `PollTune`）。
    pub change_reason: Option<String>,
    /// 触发本轮的视觉输入（游戏画面等）：随内部消息一起给大脑/小脑。
    pub images: Vec<crate::models::cortex_types::ImagePart>,
    /// 大脑自动介入的判重键：思考失败时按它精确清掉“已反馈”记录。
    /// 普通消息 / 退出复盘为空。
    pub report_key: Option<String>,
}

impl GuidanceItem {
    /// 落库消息：正文由 domain 按 `message_id` 查 messages 表获得。
    pub fn from_message(
        message_id: impl Into<String>,
        project_id: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Self {
        Self {
            message_id: message_id.into(),
            project_id: project_id.into(),
            task_id: task_id.into(),
            inline: None,
            scene: None,
            kind: GuidanceKind::Brain,
            signal: None,
            change_reason: None,
            images: Vec::new(),
            report_key: None,
        }
    }

    /// 不落库的内部指令（退出复盘）：正文直给，不查库、不进游标。
    pub fn inline(
        content: impl Into<String>,
        project_id: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Self {
        Self {
            message_id: String::new(),
            project_id: project_id.into(),
            task_id: task_id.into(),
            inline: Some(content.into()),
            scene: None,
            kind: GuidanceKind::Brain,
            signal: None,
            change_reason: None,
            images: Vec::new(),
            report_key: None,
        }
    }

    /// 小脑 poll 调参：一种特殊内部消息，统一走锚点，由小脑 worker 消费。
    ///
    /// 只带当帧刺激与变化原因；产物快照由宿主按 agent 缓存提供。
    pub fn poll_tune(
        signal: SensorSignal,
        change_reason: impl Into<String>,
        project_id: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Self {
        Self {
            message_id: String::new(),
            project_id: project_id.into(),
            task_id: task_id.into(),
            inline: None,
            scene: None,
            kind: GuidanceKind::PollTune,
            signal: Some(signal),
            change_reason: Some(change_reason.into()),
            images: Vec::new(),
            report_key: None,
        }
    }

    /// 指定场景词（内部指令用）：过程中调参升级走 Guidance，退出复盘走 Review。
    pub fn with_scene(mut self, scene: crate::models::prompt_builder::ReflexPromptScene) -> Self {
        self.scene = Some(scene);
        self
    }

    /// 携带视觉输入（小脑介入 / 调参带当帧画面；退出复盘无图）。
    pub fn with_images(mut self, images: Vec<crate::models::cortex_types::ImagePart>) -> Self {
        self.images = images;
        self
    }

    /// 标记大脑自动介入的判重键（失败时用于精确回滚“已反馈”记录）。
    pub fn with_report_key(mut self, key: impl Into<String>) -> Self {
        self.report_key = Some(key.into());
        self
    }

    /// 是否是不落库的内部指令。
    pub fn is_internal(&self) -> bool {
        self.inline.is_some()
    }
}

/// 旁路大脑的输入锚点（per-agent，由 host 持有）。
#[derive(Debug, Default)]
pub struct GuidanceStream {
    pending: Mutex<VecDeque<GuidanceItem>>,
    /// 小脑调参消息：只保留最新一条（调参是建议性的，旧帧没有价值）。
    tune_pending: Mutex<Option<GuidanceItem>>,
    /// CAS 单飞标志：false→true 成功者获得启动 worker 的权利。
    running: AtomicBool,
    /// 小脑调参 worker 的单飞标志（与大脑互不阻塞）。
    tune_running: AtomicBool,
    /// 增量查库游标：跨轮、跨 worker 接力单调推进。
    cursor: Mutex<GuidanceCursor>,
}

impl GuidanceStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一条触发信号。按类型路由：大脑进队列，小脑只保留最新一条。
    pub fn push(&self, item: GuidanceItem) {
        if item.kind == GuidanceKind::PollTune {
            *self.tune_pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(item);
            return;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.push_back(item);
    }

    /// 取走队首一条触发信号（worker 启动时用它定位首条指导）。
    pub fn drain_one(&self) -> Option<GuidanceItem> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    /// 取走当前所有待消费的触发信号（内联内部消息 + 落库消息项）。
    ///
    /// 正文不在队列里：内联项自带 `inline`，落库项只有 `message_id`，由
    /// `ReflexInbox` 按 id 查 messages 表补正文。一次取走整个队列，worker 跑完
    /// 一轮后不会再为队列残留项各起一次完整思考（对局停后仍在连响的根因）。
    pub fn drain_pending(&self) -> Vec<GuidanceItem> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *pending).into()
    }

    /// 取走最新一条小脑调参消息。
    pub fn drain_tune(&self) -> Option<GuidanceItem> {
        self.tune_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// 队列是否尚有未启动思考的触发信号（决定 worker 结束后是否接力）。
    pub fn has_pending(&self) -> bool {
        !self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// 是否尚有未消费的小脑调参消息。
    pub fn has_pending_tune(&self) -> bool {
        self.tune_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// 抢占 worker 权：已有 worker 在跑时返回 false（新信号只入队）。
    pub fn try_start(&self) -> bool {
        !self.running.swap(true, Ordering::AcqRel)
    }

    /// worker 自然结束：释放单飞标志，让后续新信号能再起一轮。
    pub fn finish(&self) {
        self.running.store(false, Ordering::Release);
    }

    /// 抢占小脑调参 worker 权（与大脑单飞互不影响）。
    pub fn try_start_tune(&self) -> bool {
        !self.tune_running.swap(true, Ordering::AcqRel)
    }

    /// 小脑调参 worker 自然结束。
    pub fn finish_tune(&self) {
        self.tune_running.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// 当前增量游标（已消费到的最后一条消息）。
    pub fn cursor(&self) -> GuidanceCursor {
        self.cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 单调推进游标：只有更晚的消息才能覆盖（防接力时旧锚点回退导致重复注入）。
    pub fn advance_cursor(&self, created_at: i64, id: &str) {
        let mut cursor = self.cursor.lock().unwrap_or_else(|e| e.into_inner());
        if created_at > cursor.0 || (created_at == cursor.0 && id > cursor.1.as_str()) {
            *cursor = (created_at, id.to_string());
        }
    }
}

/// host 持有的流式锚点句柄（按 agent_id 索引）。
pub type SharedGuidanceStream = Arc<GuidanceStream>;

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
