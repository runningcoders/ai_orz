//! 每 Agent 语音会话运行态（纯内存，随 [`crate::pkg::agent_runtime_state::AgentRuntimeStateManager`] 条目回收）
//!
//! # 为什么放这里
//!
//! 语音会话的「开关 / 在飞合成句柄 / 打断与 VAD 计数」是**每 Agent 一份、跨请求存活**的
//! 运行态，不是配置、也不是 DAO。进程内已有唯一的每 Agent 运行态载体
//! [`AgentRuntimeInfo`](crate::pkg::agent_runtime_state::AgentRuntimeInfo)，把这份状态挂在
//! 它的 `voice` 字段上即可：
//!
//! - **生命周期与 Agent 运行时条目一致**：`AgentRuntimeStateManager::remove(agent_id)`
//!   回收条目时，在飞合成句柄随 `Drop` 被 abort，不残留无人引用的任务；
//! - **不新增进程级 `HashMap<agent_id, _>`**：载体复用既有管理器；
//! - **无配置缓存**：provider 配置由 domain 每次按当前 Agent 配置重新装配，本状态只持
//!   「这次语音会话跑到哪了」。
//!
//! # 与 domain 的边界
//!
//! 本模块只做**纯状态**（原子计数 + 任务句柄），不认识 `TtsDao` / 控制帧语义。
//! 领域层 `ReflexAudioBridge` 持有 `Arc<VoiceSessionState>` 并解释控制帧。

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::task::JoinHandle;

/// 每 Agent 语音会话运行态
#[derive(Debug, Default)]
pub struct VoiceSessionState {
    /// 语音会话开关：关闭时控制帧与落库都不产生副作用
    enabled: AtomicBool,
    /// 当前在飞合成任务（同一时刻只允许一段机器说话，新任务顶替旧任务）
    playback: Mutex<Option<JoinHandle<()>>>,
    /// 真的停住在飞合成的次数（只在 abort 成功时 +1）
    cancels: AtomicUsize,
    /// VAD 语音起点计数
    vad_starts: AtomicUsize,
    /// VAD 语音终点计数
    vad_ends: AtomicUsize,
}

impl VoiceSessionState {
    /// 创建默认关闭的语音会话状态
    pub fn new() -> Self {
        Self::default()
    }

    /// 开启 / 关闭语音会话
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 语音会话是否开启
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// 已停住在飞合成的次数
    pub fn cancels(&self) -> usize {
        self.cancels.load(Ordering::SeqCst)
    }

    /// VAD 起点计数
    pub fn vad_starts(&self) -> usize {
        self.vad_starts.load(Ordering::SeqCst)
    }

    /// VAD 终点计数
    pub fn vad_ends(&self) -> usize {
        self.vad_ends.load(Ordering::SeqCst)
    }

    /// 是否有一段机器说话正在进行
    pub fn is_speaking(&self) -> bool {
        let guard = self.playback.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// 登记一段新的在飞合成任务（顶替旧句柄；旧句柄 drop 时仅 detach）
    pub fn track_playback(&self, handle: JoinHandle<()>) {
        let mut guard = self.playback.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(handle);
    }

    /// 取消在飞合成：仅在任务**尚未完成**时 abort 并交回句柄，成功后才计一次取消
    ///
    /// 已完成（或没有在飞）的任务返回 `None` 且不计数——abort 对已完成 future 是
    /// no-op，计入会退化成「收到几次 barge_in」。
    pub fn cancel_in_flight(&self) -> Option<JoinHandle<()>> {
        let mut guard = self.playback.lock().unwrap_or_else(|e| e.into_inner());
        let handle = guard.take()?;
        if handle.is_finished() {
            return None;
        }
        handle.abort();
        self.cancels.fetch_add(1, Ordering::SeqCst);
        Some(handle)
    }

    /// VAD 起点计数 +1
    pub fn inc_vad_start(&self) {
        self.vad_starts.fetch_add(1, Ordering::SeqCst);
    }

    /// VAD 终点计数 +1
    pub fn inc_vad_end(&self) {
        self.vad_ends.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for VoiceSessionState {
    fn drop(&mut self) {
        // Agent 运行时条目被回收（Agent 删除 / 测试清理）时中止在飞合成，避免 detached 任务继续打下游
        if let Ok(mut guard) = self.playback.lock()
            && let Some(handle) = guard.take()
            && !handle.is_finished()
        {
            handle.abort();
        }
    }
}
