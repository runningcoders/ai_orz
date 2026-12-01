//! 反射通道的入站刺激：刻意不走 `messages` 表，也不要求自然语言。
//!
//! `SensorSignal` 是**开放结构**（source/kind 都是字符串，payload 是 JSON）：
//! 屏幕帧、键鼠事件、外部设备、手工注入都共用一种形状，协议语义留给下层规则集/IDL，
//! pkg 层不替业务枚举「什么叫一次按键」。

use common::constants::utils::current_timestamp_ms;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// 单通道缓冲上限：有界缓冲，避免快通道入站无限积压拖爆内存。
pub const DEFAULT_SIGNAL_CAPACITY: usize = 256;

/// 一次原始刺激（非 message 输入）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorSignal {
    /// 来源标识：`screen` / `keyboard` / `manual` / 业务自定义
    pub source: String,
    /// 刺激类型：开放字符串，由规则集事实键或 IDL 约定解释
    pub kind: String,
    /// 原始载荷（框架不解释）
    pub payload: serde_json::Value,
    /// 到达时间（毫秒，进程统一时钟）
    pub at_ms: i64,
}

impl SensorSignal {
    pub fn new(
        source: impl Into<String>,
        kind: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            source: source.into(),
            kind: kind.into(),
            payload,
            at_ms: current_timestamp_ms(),
        }
    }
}

/// 会话持有者分给生产者的发送端（可克隆，跨 task 传递）
#[derive(Debug, Clone)]
pub struct ReflexSignalSender(mpsc::Sender<SensorSignal>);

impl ReflexSignalSender {
    /// 异步投递；接收端（`ReflexSession`）已停止时返回 `false`
    pub async fn publish(&self, signal: SensorSignal) -> bool {
        self.0.send(signal).await.is_ok()
    }

    /// 非阻塞投递；通道满或接收端已停止时返回 `false`
    pub fn try_publish(&self, signal: SensorSignal) -> bool {
        self.0.try_send(signal).is_ok()
    }
}

/// 有界通道：session 持 receiver，调用方持有若干 sender
pub(crate) struct ReflexSignalChannel {
    pub(crate) tx: mpsc::Sender<SensorSignal>,
    pub(crate) rx: Option<mpsc::Receiver<SensorSignal>>,
}

impl ReflexSignalChannel {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::channel(DEFAULT_SIGNAL_CAPACITY);
        Self { tx, rx: Some(rx) }
    }

    pub(crate) fn sender(&self) -> ReflexSignalSender {
        ReflexSignalSender(self.tx.clone())
    }
}
