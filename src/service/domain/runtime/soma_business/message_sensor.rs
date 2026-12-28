//! 消息输入模块：把外部消息持续归一化为有机体信号
//!
//! 两条来源合并成一个常驻 [`Sensor`]：
//! - **推送**：外部入口（handler / 渠道适配器）经 [`MessageIngress`] 投递已落库消息；
//! - **拉取**：可选 [`MessagePuller`] 按固定间隔补拉待处理消息（启动恢复 / 漏推兜底）。
//!
//! 推送通道有界并对上游背压（队列满时 `ingest().await` 等待），消息本体始终以
//! messages 表为事实源；传感器只做归一化，不做路由与业务判断。

use crate::models::message::Message;
use crate::service::domain::runtime::soma::{Sensor, SignalSink, SomaRun, SubmitOutcome};
use crate::service::domain::runtime::soma_business::OrganismSignal;
use async_trait::async_trait;
use common::error::{Result, err};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

/// 推送入口默认容量（有界，满时对上游背压）
pub const DEFAULT_MESSAGE_INGRESS_CAPACITY: usize = 256;

/// 主动拉取源：按 Agent 拉取当前待处理的外部消息（无则返回空列表）
#[async_trait]
pub trait MessagePuller: Send + Sync + 'static {
    /// 拉取一批待处理消息（由实现按 Agent 上下文查询，失败只记日志不终止传感器）
    async fn pull(&self, run: &SomaRun) -> Result<Vec<Message>>;
}

struct PullConfig {
    source: Arc<dyn MessagePuller>,
    interval: Duration,
}

/// 消息传感器（常驻输入源）
pub struct MessageSensor {
    rx: Mutex<Option<mpsc::Receiver<Message>>>,
    pull: Option<PullConfig>,
}

impl MessageSensor {
    /// 创建默认容量的消息传感器与推送入口
    pub fn new() -> (Self, MessageIngress) {
        Self::with_capacity(DEFAULT_MESSAGE_INGRESS_CAPACITY)
    }

    /// 创建指定推送容量的消息传感器与推送入口（容量至少为 1）
    pub fn with_capacity(capacity: usize) -> (Self, MessageIngress) {
        let capacity = capacity.max(1);
        let (tx, rx) = mpsc::channel(capacity);
        (
            Self {
                rx: Mutex::new(Some(rx)),
                pull: None,
            },
            MessageIngress { tx },
        )
    }

    /// 挂载主动拉取源（周期补拉；`interval` 至少 1ms）
    pub fn with_puller(mut self, source: Arc<dyn MessagePuller>, interval: Duration) -> Self {
        self.pull = Some(PullConfig {
            source,
            interval: interval.max(Duration::from_millis(1)),
        });
        self
    }
}

/// 外部消息推送入口（可克隆，供多个 handler / 渠道适配器共享）
#[derive(Clone)]
pub struct MessageIngress {
    tx: mpsc::Sender<Message>,
}

impl MessageIngress {
    /// 投递一条已落库消息；通道满时等待（背压），传感器停止后返回错误
    pub async fn ingest(&self, message: Message) -> Result<()> {
        self.tx
            .send(message)
            .await
            .map_err(|_| err!(Internal, "消息传感器已停止"))
    }

    /// 非阻塞投递；通道满或已停止时返回错误（消息仍在库中，可由拉取源兜底）
    pub fn try_ingest(&self, message: Message) -> Result<()> {
        self.tx.try_send(message).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => err!(Conflict, "消息传感器入口已满"),
            mpsc::error::TrySendError::Closed(_) => err!(Internal, "消息传感器已停止"),
        })
    }
}

#[async_trait]
impl Sensor<OrganismSignal> for MessageSensor {
    fn name(&self) -> &str {
        "message-sensor"
    }

    async fn run(&self, run: &SomaRun, sink: SignalSink<OrganismSignal>) -> Result<()> {
        let mut rx = self
            .rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| err!(Conflict, "消息传感器已启动"))?;
        match &self.pull {
            Some(pull) => {
                let mut ticker = tokio::time::interval(pull.interval);
                ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        maybe = rx.recv() => {
                            let Some(message) = maybe else { break; };
                            submit_message(run, &sink, message);
                        }
                        _ = ticker.tick() => {
                            match pull.source.pull(run).await {
                                Ok(messages) => {
                                    for message in messages {
                                        submit_message(run, &sink, message);
                                    }
                                }
                                Err(e) => crate::log_warn!(
                                    &run.ctx,
                                    "soma.message_sensor",
                                    agent_id = %run.agent_id,
                                    error = %e,
                                    "主动拉取消息失败"
                                ),
                            }
                        }
                    }
                }
            }
            None => {
                while let Some(message) = rx.recv().await {
                    submit_message(run, &sink, message);
                }
            }
        }
        Ok(())
    }
}

fn submit_message(run: &SomaRun, sink: &SignalSink<OrganismSignal>, message: Message) {
    let outcome = sink.submit(OrganismSignal::message(message));
    if matches!(
        outcome,
        SubmitOutcome::Dropped(_) | SubmitOutcome::Rejected(_)
    ) {
        crate::log_warn!(
            &run.ctx,
            "soma.message_sensor",
            agent_id = %run.agent_id,
            outcome = ?outcome,
            "消息信号未进入中枢"
        );
    }
}
