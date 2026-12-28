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
use crate::models::cortex_types::ModelCallOptions;
use crate::service::domain::runtime::soma_business::{
    AgentTools, BrainDalChannel, NeuralBrain, Organism, OrganismAssembler, PromptSource,
    ReplyEffector, ReplySender, RuntimeReplySender, RuntimeThinkContext, RuntimeToolPort,
    RuntimeTurnContext, ThinkBrain, ThinkContext, ThinkOutputEffector, ToolRunner,
    TurnContextProvider,
};
use common::error::{Result, err};
use std::sync::Arc;

/// 装配一个 Agent 的有机体（Agent 需已加载工具/技能且已装配大脑）
///
/// 模型调用选项由调用方按 Agent 运行配置传入（思考强度等）。
pub fn assemble_organism(agent: Agent, options: ModelCallOptions) -> Result<Organism> {
    let agent_id = agent.po.id.clone();
    let brain = agent
        .brain
        .clone()
        .ok_or_else(|| err!(Conflict, "Agent {agent_id} 大脑尚未装配"))?;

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
    let organism = OrganismAssembler::new(context, brain_port)
        .options(options)
        .tool_port(tool_port)
        .effector(Arc::new(ThinkOutputEffector::new()))
        .effector(Arc::new(ReplyEffector::new(reply_sender)))
        .build()?;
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
