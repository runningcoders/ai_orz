//! 常驻反射会话（骨架）：只负责节拍、信号搬运与生命周期，不负责业务决策。
//!
//! ⚠️ 生产 executor 由 `ReflexHost` 注入（`ReflexBridgeExecutor`，当前只做通道自检），
//! `NoopReflexExecutor` 仅作占位/测试；「感知 → 规则集 → IDL 翻译 → 执行器」留到下一期。
//! session 的生命周期只经宿主管理，不散落成全局总线。

use std::fmt::Debug;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use common::error::Result;

use super::signal::{ReflexSignalChannel, ReflexSignalSender, SensorSignal};
use crate::pkg::aop::ProducerLoop;

/// 默认 tick 间隔（毫秒）：骨架期只用于证明循环活着，不代表生产节拍。
pub const DEFAULT_TICK_MS: u64 = 50;

/// 单 tick 最多搬运的信号数，防止信号风暴让一轮 tick 无限长。
const MAX_SIGNALS_PER_TICK: usize = 64;

/// 一次 tick 的输入快照：信号由 session 从有界 channel 搬出来，executor 只读。
#[derive(Debug, Clone, PartialEq)]
pub struct ReflexTick {
    pub agent_id: String,
    pub signals: Vec<SensorSignal>,
}

/// 反射动作执行点。下一期在这里接规则集与 IDL；本期只有空实现。
#[async_trait]
pub trait ReflexExecutor: Send + Sync + Debug {
    async fn execute(&self, tick: ReflexTick) -> Result<()>;
}

/// 首期占位：证明循环在跑，不产生任何业务副作用。
#[derive(Debug, Default)]
pub struct NoopReflexExecutor;

#[async_trait]
impl ReflexExecutor for NoopReflexExecutor {
    async fn execute(&self, _tick: ReflexTick) -> Result<()> {
        Ok(())
    }
}

/// 调用方持有的常驻反射会话。
///
/// - `start` 是同步的：spawn 后立即返回；`stop` 置位并**等循环退出**；
/// - receiver 只被取走一次（`start` 之后再 `start` 返回 false），避免两个循环抢信号；
/// - 会话由 `ReflexHost` 私有持有，Domain 只调宿主启停，不直接拿 session；
/// - 不散落成全局总线：与 `runtime_data_bus_design.md` 的红线一致。
pub struct ReflexSession {
    agent_id: String,
    interval: Duration,
    loop_ctl: Arc<ProducerLoop>,
    handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    channel: ReflexSignalChannel,
}

impl ReflexSession {
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self::with_interval(agent_id, Duration::from_millis(DEFAULT_TICK_MS))
    }

    pub fn with_interval(agent_id: impl Into<String>, interval: Duration) -> Self {
        Self {
            agent_id: agent_id.into(),
            interval,
            loop_ctl: Arc::new(ProducerLoop::new()),
            handle: Mutex::new(None),
            channel: ReflexSignalChannel::new(),
        }
    }

    /// 给信号生产者用的发送端；会话未 `start` 时也能先发，channel 会缓冲。
    pub fn sender(&self) -> ReflexSignalSender {
        self.channel.sender()
    }

    /// 启动常驻循环。重复启动返回 false（首期不支持 stop 后重启）。
    pub fn start(&mut self, executor: Arc<dyn ReflexExecutor>) -> bool {
        let mut handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if handle.is_some() || self.channel.rx.is_none() {
            return false;
        }

        let mut rx = self.channel.rx.take().expect("receiver checked above");
        let agent_id = self.agent_id.clone();
        let interval = self.interval;
        let loop_ctl = Arc::clone(&self.loop_ctl);

        *handle = Some(tokio::spawn(async move {
            loop {
                // 先搬信号再执行：下一期把这里换成「感知 → 裁决 → 动作」链路即可，
                // 生命周期骨架（节拍 + 可中断休眠 + 停机自检）不用改。
                let mut signals = Vec::with_capacity(MAX_SIGNALS_PER_TICK);
                while signals.len() < MAX_SIGNALS_PER_TICK {
                    match rx.try_recv() {
                        Ok(signal) => signals.push(signal),
                        Err(_) => break,
                    }
                }

                let tick = ReflexTick {
                    agent_id: agent_id.clone(),
                    signals,
                };
                if let Err(e) = executor.execute(tick).await {
                    sys_error!("[reflex] tick failed: agent_id={}, err={}", agent_id, e);
                }

                if !loop_ctl.sleep(interval).await {
                    break;
                }
            }
        }));

        true
    }

    /// 停机：置位并等循环真正退出（对齐 AOP Producer 的停机契约）。
    pub async fn stop(&self) {
        self.loop_ctl.stop();

        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// 会话是否需要宿主重建：主动停机过、或 tick task 意外结束。
    ///
    /// ⚠️ 只回答「健康状态」，不判断期望态——是否真重建由宿主查 `mode` 位决定，
    /// 避免用户主动退出 reflex 后被监督者复活。
    pub(crate) fn needs_recovery(&self) -> bool {
        if self.loop_ctl.is_stopped() {
            return true;
        }
        self.handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|handle| handle.is_finished())
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
