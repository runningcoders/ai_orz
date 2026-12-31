//! Agent 有机体宿主：按 Agent 维护常驻 `SomaSystem` 实例并等待一次运行结束
//!
//! 宿主只做生命周期与句柄管理：
//! - 首次唤醒按 Agent 装配（[`assemble_organism_with`]）并启动常驻实例；
//! - Agent 配置（工具 / 技能 / 模型 / 运行时配置）变化时重建实例；
//! - 每次唤醒注册按 `trigger_message_id` 定位的等待者，Run 结束由观察者回传
//!   [`RunReport`]（结束原因 + 失败原因），消费层据此提交消息终态与释放忙碌；
//! - 提供取消桥接（取消焦点思考时同步取消中枢活跃 Run）。

use crate::models::agent::Agent;
use crate::models::cortex_types::ModelCallOptions;
use crate::models::message::Message;
use crate::pkg::RequestContext;
use crate::service::dao::audio::AsrDao;
use crate::service::domain::runtime::soma::{
    Lane, Observer, RunEnd, SomaEvent, SomaSystem, SubmitOutcome,
};
use crate::service::domain::runtime::soma_business::voice::{
    DEFAULT_VOICE_CHANNEL_CAPACITY, VoiceEarHandle, VoiceEarSlot, VoiceEarState,
};
use crate::service::domain::runtime::soma_business::{
    OrganismAction, OrganismSignal, assemble_organism_with,
};
use common::error::{Result, err};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::oneshot;

/// 一次 Run 的结束报告（供消费层收尾）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// 运行标识
    pub run_id: String,
    /// 结束原因
    pub end: RunEnd,
    /// 失败原因（仅 `Failed` 时有值）
    pub error: Option<String>,
}

type Waiters = Arc<Mutex<HashMap<String, oneshot::Sender<RunReport>>>>;

/// 运行结束观察者：按 Run 上下文的触发消息 id 唤醒等待者
struct RunCompletionObserver {
    waiters: Waiters,
}

impl Observer<OrganismSignal, OrganismAction> for RunCompletionObserver {
    fn name(&self) -> &str {
        "run-completion-observer"
    }

    fn observe(&self, event: &SomaEvent<'_, OrganismSignal, OrganismAction>) {
        let SomaEvent::RunFinished {
            run, end, error, ..
        } = event
        else {
            return;
        };
        let Some(message_id) = run.ctx.trigger_message_id() else {
            return;
        };
        let sender = self
            .waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(message_id);
        if let Some(sender) = sender {
            let _ = sender.send(RunReport {
                run_id: run.run_id.clone(),
                end: *end,
                error: error.map(str::to_string),
            });
        }
    }
}

/// 一个 Agent 的常驻有机体条目
struct HostEntry {
    fingerprint: String,
    system: SomaSystem<OrganismSignal, OrganismAction>,
    waiters: Waiters,
    /// 耳运行态（通话装配往这里装槽位；随实例重建一起作废）
    voice: Arc<VoiceEarState>,
}

/// Agent 有机体宿主（进程级单例；测试可创建独立实例）
pub struct OrganismHost {
    entries: Mutex<HashMap<String, Arc<HostEntry>>>,
}

impl Default for OrganismHost {
    fn default() -> Self {
        Self::new()
    }
}

impl OrganismHost {
    /// 创建独立宿主
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// 进程级全局宿主
    pub fn global() -> &'static Self {
        static HOST: OnceLock<OrganismHost> = OnceLock::new();
        HOST.get_or_init(OrganismHost::new)
    }

    /// 唤醒一次：提交消息并等待对应 Run 结束
    ///
    /// `ctx` 为消费层按消息还原 / 补齐后的运行上下文（组织、归属用户、模型信息），
    /// 原样绑定到本次 Run。
    pub async fn wake(
        &self,
        agent: Agent,
        options: ModelCallOptions,
        ctx: RequestContext,
        message: Message,
    ) -> Result<RunReport> {
        let agent_id = agent.po.id.clone();
        let entry = self.entry_for(agent, options, &ctx)?;
        if entry.system.is_active(Lane::Think) {
            return Err(err!(Conflict, "Agent {agent_id} 已有运行中的有机体 Run"));
        }
        let message_id = message.po.id.clone();
        let (tx, rx) = oneshot::channel();
        entry
            .waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(message_id.clone(), tx);

        let outcome = entry.system.submit(OrganismSignal::message_with_context(
            message.clone(),
            ctx.clone(),
        ));
        match outcome {
            SubmitOutcome::Woken(_) => {}
            other => {
                entry
                    .waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&message_id);
                return Err(err!(
                    Conflict,
                    "Agent {agent_id} 消息未能进入有机体: {other:?}"
                ));
            }
        }
        match rx.await {
            Ok(report) => Ok(report),
            Err(_) => Err(err!(
                Internal,
                "Agent {agent_id} 有机体运行未返回结果（实例已关闭或被重建）"
            )),
        }
    }

    /// 开启一次语音通话：装耳槽位 → 取消旧 `Lane::Voice` Run（若有）→ 投 `VoiceStream`
    ///
    /// `voice_id` 是通话锚（= 通话任务 ID）。成功时返回耳写端句柄，handler 把它
    /// 收到的音频帧 `send_audio(...).await` 进专属有界通道（满则挂起 = 背压）。
    pub async fn voice_ear(
        &self,
        agent: Agent,
        options: ModelCallOptions,
        ctx: RequestContext,
        voice_id: &str,
        asr: Arc<dyn AsrDao>,
        asr_timeout: Duration,
    ) -> Result<VoiceEarHandle> {
        let agent_id = agent.po.id.clone();
        let entry = self.entry_for(agent, options, &ctx)?;
        let (slot, handle) = VoiceEarSlot::new(
            voice_id,
            ctx.clone(),
            asr,
            asr_timeout,
            DEFAULT_VOICE_CHANNEL_CAPACITY,
        );
        // 顶替旧通话：先装新槽位（旧槽位 retired + best-effort Close），再取消旧的
        // Voice lane Run —— 否则 `deliver` 会把 VoiceStream 投进旧会话的收件箱，
        // 新槽位的通道读端永远不会被 `VoiceProcessor::open` 取走。
        entry.voice.install(slot);
        if entry.system.is_active(Lane::Voice) {
            entry.system.cancel(Lane::Voice);
        }
        let outcome = entry
            .system
            .submit(OrganismSignal::voice_stream(voice_id, Arc::new(ctx)));
        match outcome {
            SubmitOutcome::Woken(Lane::Voice) | SubmitOutcome::Delivered(Lane::Voice) => Ok(handle),
            other => Err(err!(
                Conflict,
                "Agent {agent_id} 语音耳未能进入有机体: {other:?}"
            )),
        }
    }

    /// 当前在途的语音耳槽位（无实例 / 无在途通话 → None）
    ///
    /// 只读访问口：`handlers::voice` 的 WS 收尾用它判断「本次 voice_id 是否仍是
    /// 当前通话锚」，避免旧连接的 `on_closed` 误清新通话的 reflex。
    pub fn current_voice_slot(&self, agent_id: &str) -> Option<Arc<VoiceEarSlot>> {
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned()?;
        entry.voice.current()
    }

    /// 取消指定 Agent 的活跃思考 Run（返回是否确有活跃 Run 被取消）
    pub fn cancel(&self, agent_id: &str) -> bool {
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .cloned();
        let Some(entry) = entry else {
            return false;
        };
        entry.system.is_active(Lane::Think) && entry.system.cancel(Lane::Think)
    }

    /// 关闭并移除指定 Agent 的常驻实例
    pub fn shutdown(&self, agent_id: &str) {
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
        if let Some(entry) = entry {
            entry.system.shutdown();
        }
    }

    /// 关闭全部常驻实例
    pub fn shutdown_all(&self) {
        let entries: Vec<_> = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in entries {
            entry.system.shutdown();
        }
    }

    /// 取或创建 Agent 的常驻实例（指纹变化时重建）
    fn entry_for(
        &self,
        agent: Agent,
        options: ModelCallOptions,
        ctx: &RequestContext,
    ) -> Result<Arc<HostEntry>> {
        let agent_id = agent.po.id.clone();
        let fingerprint = fingerprint_of(&agent);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(&agent_id) {
            if entry.fingerprint == fingerprint {
                return Ok(entry.clone());
            }
            // 旧实例有活跃 Run 时绝不重建：沿用旧实例直到本轮结束（下一轮重新加载 Agent 后指纹若仍不同再重建）
            if entry.system.is_active(Lane::Think) {
                return Ok(entry.clone());
            }
        }

        let waiters: Waiters = Arc::new(Mutex::new(HashMap::new()));
        let observer: Arc<dyn Observer<OrganismSignal, OrganismAction>> =
            Arc::new(RunCompletionObserver {
                waiters: waiters.clone(),
            });
        let organism = assemble_organism_with(agent, options, vec![observer])?;
        let voice = organism.voice_state();
        let system = organism.start(agent_id.clone(), "awaken", ctx.clone())?;
        // 新实例就绪后再关闭旧实例（其传感器任务随之退出）
        if let Some(old) = entries.remove(&agent_id) {
            old.system.shutdown();
        }
        let entry = Arc::new(HostEntry {
            fingerprint,
            system,
            waiters,
            voice,
        });
        entries.insert(agent_id, entry.clone());
        Ok(entry)
    }
}

/// 装配指纹：Agent 配置 / 工具 / 技能任一变化都触发实例重建
fn fingerprint_of(agent: &Agent) -> String {
    let mut parts: Vec<String> = vec![
        agent.po.id.clone(),
        agent.po.updated_at.to_string(),
        agent.po.model_provider_id.clone(),
        agent.po.runtime_config.clone(),
        agent.po.soul.clone(),
        agent.po.kind.to_string(),
    ];
    for tool in &agent.tools {
        parts.push(format!("t:{}:{}", tool.po.id, tool.po.updated_at));
    }
    for skill in &agent.skills {
        parts.push(format!("s:{}", skill.po.id));
    }
    parts.join("|")
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
