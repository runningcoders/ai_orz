//! 反射帧传感器：按产物声明的节拍主动拉取外部状态（传入神经）
//!
//! 「有规律、有节奏的输入」在这里落地：传感器按 `ReflexPollSpec` 的间隔周期性调用
//! [`ReflexPollHook`](crate::pkg::reflex::bridge::ReflexPollHook)（domain 实现：调平台
//! 工具读状态），把一次拉取包成 [`SensorSignal`]，以 [`OrganismSignal::ReflexFrame`]
//! 提交中枢，由反射通路会话（策略脑）按批消化。节拍与配置随产物热更新
//! （[`ReflexAgentState::poll_ctl`]）：产物改了间隔 / 开关，当前这拍休眠立即被唤醒，
//! 下一拍按新配置跑。
//!
//! 策略编译快照未就绪时不拉游戏帧（新会话先等大脑写策略，避免空转帧）；
//! 指导类信号从 AOP 输入网关直接进来，不受这里的门控影响。

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use common::error::Result;

use crate::service::domain::runtime::soma::{Sensor, SignalSink, SomaRun};
use crate::service::domain::runtime::soma_business::OrganismSignal;

use super::state::{ReflexAgentState, ReflexShared, system_ctx_for_agent};

/// 反射帧传感器：按节拍拉取状态并提交 `ReflexFrame` 信号
pub struct ReflexFrameSensor {
    agent_id: String,
    shared: Arc<ReflexShared>,
    state: Arc<ReflexAgentState>,
}

impl ReflexFrameSensor {
    pub(crate) fn new(
        agent_id: impl Into<String>,
        shared: Arc<ReflexShared>,
        state: Arc<ReflexAgentState>,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            shared,
            state,
        }
    }
}

#[async_trait]
impl Sensor<OrganismSignal> for ReflexFrameSensor {
    fn name(&self) -> &str {
        "reflex-frame-sensor"
    }

    async fn run(&self, _run: &SomaRun, sink: SignalSink<OrganismSignal>) -> Result<()> {
        // 未注入拉取实现时传感器无事可做（没有外部轮询源）
        let Some(poll_hook) = self.shared.poll_hook() else {
            return Ok(());
        };
        loop {
            // 每拍重读配置：Agent 改产物（间隔 / 工具 / 开关）立即生效。
            if !self.state.poll_ctl.sleep().await {
                break;
            }
            // 策略脚本编译就绪前不拉游戏帧：新会话先让大脑写完产物，
            // 指导信号仍走会话收件箱，不会被这里挡住（不会死锁）。
            if !self.state.strategy_ready.load(Ordering::Acquire) {
                continue;
            }
            let Some(spec) = self
                .state
                .poll_spec
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                continue;
            };
            if !spec.is_actionable() {
                continue;
            }
            // 每拍重读会话上下文：poll 工具需要 project/task/user 归属，
            // 与会话内策略脑决策同源；会话重建 / 上下文更新都能即时看到。
            let binding = self.shared.binding(&self.agent_id);
            let poll_ctx = system_ctx_for_agent(&self.agent_id, binding.as_ref())
                .to_builder()
                .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
                .build();
            if let Some(signal) = poll_hook.poll(&poll_ctx, &self.agent_id, &spec).await {
                let _ = sink.submit(OrganismSignal::reflex_frame(vec![signal]));
            }
        }
        Ok(())
    }
}
