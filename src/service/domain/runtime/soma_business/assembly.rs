//! 真实有机体装配：把已加载的 Agent / Brain 与 Runtime Domain 端口装配成可运行实例
//!
//! 装配只绑定既有端口实现，不含任何业务策略：
//! - 思考上下文 [`RuntimeThinkContext`]（提示词基础设施 + 真实回合上下文）；
//! - 大脑 [`NeuralBrain`]（`BrainDalChannel` 走神经双向信道）；
//! - 工具端口 [`RuntimeToolPort`]（Agent 工具目录 + Runtime 执行入口）；
//! - 效应器：轮次输出投影 [`ThinkOutputEffector`] + 答复路由 [`ReplyEffector`]
//!   （ [`RuntimeReplySender`] ）。
//!
//! 消费层拿到 [`Organism`] 后经 `Organism::start` 启动常驻实例，再通过
//! `ingress()` 投递消息。

use crate::models::agent::Agent;
use crate::models::brain::Brain;
use crate::models::cortex_types::ModelCallOptions;
use crate::service::domain::runtime::soma::{Observer, SomaTraceObserver};
use crate::service::domain::runtime::soma_business::compaction::{RuntimeTurnMemory, TurnMemory};
use crate::service::domain::runtime::soma_business::voice::VoiceEarState;
use crate::service::domain::runtime::soma_business::{
    AgentTools, BrainDalChannel, NeuralBrain, Organism, OrganismAction, OrganismAssembler,
    OrganismSignal, PromptSource, ReplyEffector, ReplySender, RuntimeReplySender,
    RuntimeThinkContext, RuntimeToolPort, RuntimeTurnContext, ThinkBrain, ThinkContext,
    ThinkOutputEffector, ThinkRuntimeObserver, ToolRunner, TurnContextProvider,
};
use crate::service::domain::runtime::thinking_strength::{strength_base, strength_fallback};
use crate::service::domain::runtime::types::config_resolve;
use common::enums::ThinkingScene;
use common::error::{Result, err};
use std::sync::Arc;

/// 未显式指定时的默认思考强度口径（与旧思考链无小脑裁决时一致）
///
/// Provider 未配置 `thinking_intensity` 时保持 `None`（请求体不下发该字段）。
fn default_call_options(brain: &Brain) -> ModelCallOptions {
    let thinking_intensity = brain
        .model_provider()
        .and_then(|po| po.thinking_intensity())
        .map(|_| {
            strength_fallback(
                strength_base(brain),
                ThinkingScene::Awaken.thinking_intensity_offset(),
                0,
            )
        });
    ModelCallOptions { thinking_intensity }
}

/// 装配一个 Agent 的有机体（Agent 需已加载工具/技能且已装配大脑）
///
/// 模型调用选项由调用方按 Agent 运行配置传入（思考强度等）。
pub fn assemble_organism(agent: Agent, options: ModelCallOptions) -> Result<Organism> {
    assemble_organism_with(agent, options, Vec::new())
}

/// 装配一个 Agent 的有机体并挂载额外观察者（生命周期宿主 / 监控用）
pub fn assemble_organism_with(
    agent: Agent,
    options: ModelCallOptions,
    observers: Vec<Arc<dyn Observer<OrganismSignal, OrganismAction>>>,
) -> Result<Organism> {
    let agent_id = agent.po.id.clone();
    let brain = agent
        .brain
        .clone()
        .ok_or_else(|| err!(Conflict, "Agent {agent_id} 大脑尚未装配"))?;
    let options = if options.thinking_intensity.is_none() {
        default_call_options(&brain)
    } else {
        options
    };

    let domain = crate::service::domain::runtime::domain_impl();
    let prompt: Arc<dyn PromptSource> = domain.clone();
    let turn: Arc<dyn TurnContextProvider> = Arc::new(RuntimeTurnContext::new());
    let context: Arc<dyn ThinkContext> = Arc::new(RuntimeThinkContext::with_turn_context(
        prompt,
        agent.clone(),
        turn,
    ));

    let channel = Arc::new(BrainDalChannel::new(
        crate::service::dal::brain::dal(),
        brain,
    ));
    let brain_port: Arc<dyn ThinkBrain> = Arc::new(NeuralBrain::new(channel));

    let tools = Arc::new(AgentTools::new(agent.tools.clone()));
    let runner: Arc<dyn ToolRunner> = domain;
    let tool_port = Arc::new(RuntimeToolPort::new(tools, runner));

    let reply_sender: Arc<dyn ReplySender> = Arc::new(RuntimeReplySender::new());
    let turn_memory: Arc<dyn TurnMemory> = Arc::new(RuntimeTurnMemory::new(&agent));
    let max_rounds = crate::config::try_get()
        .map(|_| config_resolve::max_thinking_rounds(&agent))
        .unwrap_or(365);
    let summary_max_rounds = crate::config::try_get()
        .map(|_| config_resolve::summary_max_rounds(&agent).max(1))
        .unwrap_or(3);
    let context_threshold =
        crate::service::domain::runtime::awakening::context_overflow_threshold(&agent).unwrap_or(0);
    // 耳运行态：随有机体实例生灭（HostEntry 持有，通话装配往里面装槽位）
    let voice_state = Arc::new(VoiceEarState::new());
    let mut assembler = OrganismAssembler::new(context, brain_port)
        .voice_state(voice_state)
        .options(options)
        .max_rounds(max_rounds)
        .context_threshold(context_threshold)
        .summary_max_rounds(summary_max_rounds)
        .turn_memory(turn_memory)
        .tool_port(tool_port)
        .effector(Arc::new(ThinkOutputEffector::new()))
        .effector(Arc::new(ReplyEffector::new(reply_sender)))
        // 运行态观察者先于调用方观察者注册：RunFinished 时先把快照置终态，
        // 再唤醒等待方（消费层据此拼取消提示 / 收尾）
        .observer(Arc::new(ThinkRuntimeObserver::new(
            max_rounds,
            context_threshold,
        )));
    // 新轨迹写穿骨架：仅在运行时显式注入落盘基址后挂载（测试环境不初始化 → 不写文件）
    if let Some(base) = crate::service::domain::runtime::soma_business::trace_base_path() {
        assembler = assembler.observer(Arc::new(SomaTraceObserver::new(base)));
    }
    for observer in observers {
        assembler = assembler.observer(observer);
    }
    let organism = assembler.build()?;
    Ok(organism)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::agent::AgentPo;

    fn bare_agent() -> Agent {
        Agent::from_po(AgentPo::new(
            "装配测试 Agent".to_string(),
            vec!["worker".to_string()],
            String::new(),
            Vec::new(),
            String::new(),
            String::new(),
            "admin".to_string(),
        ))
    }

    #[test]
    fn assemble_organism_requires_woken_brain() {
        let err = assemble_organism(bare_agent(), ModelCallOptions::default())
            .err()
            .expect("没有大脑的 Agent 不应装配成功");
        assert!(err.to_string().contains("大脑尚未装配"), "{err}");
    }
}
