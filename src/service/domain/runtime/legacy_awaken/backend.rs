//! 思考执行层：`Deliberate` / `Compact` / `Consolidate` 里**会触碰 LLM** 的那部分
//!
//! 抽这个缝有两个目的：
//!
//! 1. **集成测试能在不打模型的前提下跑完真实流转。** 红线：集成测试报
//!    `connect error ... api.openai.com` 默认当真 bug。所以新链路的集成用例
//!    必须从这里注入后端，而不是裸调 `domain` —— 否则「测试通过」的含义
//!    取决于本机能不能连到 OpenAI。
//! 2. **它是后续把 480 行 `run_think_loop` 下沉成图内节点的替换点。**
//!    到时候只是多一个 `ThinkBackend` 实现，节点代码一行不用动。
//!
//! ⚠️ 缝的开法是「按语义切」，不是「把函数原样搬过来」：
//! `think` = 跑一轮完整思考（工具循环 + 退出策略裁决），
//! `compact` = 把对话压成短期记忆，
//! `analyze_intent` = 两阶段唤醒的 Phase 1（IntentAnalyze 场景小循环），
//! `discover` = 新发现识别（短聚焦单轮无工具）。
//! 这四个是 `legacy_awaken` 里全部的 LLM 触碰点，其余 Provision（装配）与
//! Consolidate（收尾）都是纯 I/O，保持真实实现才有测试价值。

use super::context::AwakenDeps;
use crate::models::cortex_types::{ChatMessage, ToolDescriptor};
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::service::domain::runtime::compaction::{CompactMode, CompactOutcome};
use crate::service::domain::runtime::intent_analyze::IntentOutcome;
use crate::service::domain::runtime::types::{ThinkLoopParams, ThinkLoopResult, WakeUsage};
use async_trait::async_trait;
use common::enums::ThinkingScene;
use common::error::Result;
use std::sync::{Arc, Mutex};

/// 一次「思考」的输入：全部由总线 + `AwakenDeps` 装配而来，后端不自行取数
pub struct ThinkInput {
    pub initial_messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDescriptor>,
    pub max_rounds: usize,
    /// 本次思考的起始轮次编号（= 本次唤醒已消耗的轮次）
    ///
    /// 唤醒级预算：`max_thinking_rounds` 是整次唤醒的天花板，本周期可用量
    /// = `max_rounds - start_round`。传 0 会把上限按周期数放大（历史缺陷）。
    pub start_round: usize,
    /// 意图识别产出的动态思考强度偏移（分），与场景偏移共同构成默认建议值
    ///
    /// 缺失/降级意图阶段时为 0，等价于未改造前的固定口径。
    pub thinking_intensity_offset: i32,
    /// 唤醒级用量表（思考循环每轮写回，跨周期累计）
    pub usage: Arc<Mutex<WakeUsage>>,
    /// 图级运行总线实例：`Some` 时轮级图启用 `poll_round`
    pub runtime: Option<Arc<crate::service::domain::runtime::graph_runtime::GraphRuntime>>,
    /// 本轮强度判定槽：deliberate 判一次写入，discover / compact 复用
    pub strength_slot: crate::service::domain::runtime::thinking_strength::StrengthSlot,
}

/// 一次「压缩 / 总结」的输入
pub struct CompactInput {
    pub messages: Vec<ChatMessage>,
    pub trace_ids: Vec<String>,
    /// 本次调用的入口类型：溢出 = `Overflow`；正常结束存档 = `TurnArchive`；
    /// 轮次耗尽收尾 = `ForcedReply`。场景与回复形态都由它派生。
    pub mode: CompactMode,
}

/// 一次「意图识别」的输入（其余上下文由 `AwakenDeps` 携带）
pub struct IntentInput {
    /// 增量修订入参：上次完整结论 + 新增输入（首次识别为 `None`）
    pub revision: Option<crate::service::domain::runtime::inbox::IntentRevision>,
}

/// 一次「新发现识别」的输入：短聚焦 prompt，单轮无工具
pub struct DiscoverInput {
    pub trace_id: String,
    pub prompt: String,
}

#[async_trait]
pub trait ThinkBackend: Send + Sync + std::fmt::Debug {
    async fn think(&self, deps: &AwakenDeps, input: ThinkInput) -> Result<ThinkLoopResult>;
    async fn compact(&self, deps: &AwakenDeps, input: CompactInput) -> Result<CompactOutcome>;
    /// 意图识别（两阶段唤醒 Phase 1）：产出 `IntentOutcome`（结论或取消）
    async fn analyze_intent(&self, deps: &AwakenDeps, input: IntentInput) -> Result<IntentOutcome>;
    /// 新发现识别：短聚焦单轮无工具思考，返回模型的原始文本
    /// （JSON 解析由 discover 节点负责，缝里不做）
    async fn discover(&self, deps: &AwakenDeps, input: DiscoverInput) -> Result<String>;
}

/// 生产后端：转调 `RuntimeDomainImpl` 的老函数，行为与 `awaken` 完全等价
#[derive(Debug)]
pub struct LegacyBackend;

#[async_trait]
impl ThinkBackend for LegacyBackend {
    async fn think(&self, deps: &AwakenDeps, input: ThinkInput) -> Result<ThinkLoopResult> {
        crate::log_info!(
            &deps.ctx,
            "legacy_awaken",
            "backend think start, agent_id={}, max_rounds={}, start_round={}, messages={}, tools={}",
            deps.agent.po.id,
            input.max_rounds,
            input.start_round,
            input.initial_messages.len(),
            input.tools.len(),
        );

        // 老链路每轮都要重设：BusyGuard 的 Drop 会清掉 think_runtime
        AgentRuntimeStateManager::global()
            .set_think_runtime(&deps.agent.po.id, deps.think_runtime.clone());

        let mut params = ThinkLoopParams::new(
            deps.ctx.clone(),
            &deps.agent,
            ThinkingScene::Awaken,
            &deps.trace_id,
            input.initial_messages,
            &input.tools,
        )
        .with_brain_dal(Arc::clone(&deps.brain_dal))
        .with_rounds(input.max_rounds, input.start_round)
        .with_usage(&input.usage)
        .with_monitoring(&deps.think_runtime)
        .with_progress(&deps.progress)
        .with_thinking_intensity_offset(input.thinking_intensity_offset)
        .with_strength_slot(&input.strength_slot)
        // 影子跑不发布实时观测事件，与根图观测者的开关保持一致
        .with_silent(deps.shadow);
        if let Some(runtime) = &input.runtime {
            params = params.with_runtime(runtime);
        }

        let result = deps.domain.run_think_loop(params).await;

        match &result {
            Ok(_) => crate::log_info!(
                &deps.ctx,
                "legacy_awaken",
                "backend think done, agent_id={}",
                deps.agent.po.id
            ),
            Err(e) => crate::log_error!(
                &deps.ctx,
                "legacy_awaken",
                "backend think failed, agent_id={}, error={}",
                deps.agent.po.id,
                e
            ),
        }
        result
    }

    async fn compact(&self, deps: &AwakenDeps, input: CompactInput) -> Result<CompactOutcome> {
        deps.domain
            .compact_context(
                deps.ctx.clone(),
                &input.messages,
                &deps.agent,
                &deps.trace_id,
                &input.trace_ids,
                input.mode,
                &deps.runtime.strength_slot(),
            )
            .await
    }

    async fn analyze_intent(&self, deps: &AwakenDeps, input: IntentInput) -> Result<IntentOutcome> {
        // 只做转调：started/finished 事件包裹由 IntentNode 负责（含降级语义），
        // 避免缝里先发一份「成功」事件、节点又降级，监控口径分裂。
        //
        // Prompt 与 Phase 2 共用主 trace_id；`intent-{main}` 只用于事件子轨迹。
        // 初始消息快照写入图运行时的 intent_seed 槽供正式装配续接。
        // 回 intent 重识别时把已吸收消息的附件一并交给视觉装配（图片不另起消息）。
        let extra_attachment_ids = deps.runtime.inbox_absorbed_attachment_ids();
        let intent_seed_slot = deps.runtime.intent_seed_slot();
        // 回意图 = 新轮次：把强度槽交给意图阶段，让它用 max(carried, base) 审题。
        // 局部变量持有槽（strength_slot() 返回 Clone），借给 IntentPhaseInput。
        let strength_slot = deps.runtime.strength_slot();
        deps.domain
            .analyze_input_intent_inner(
                deps.ctx.clone(),
                &deps.agent,
                &deps.message,
                &deps.options,
                &deps.trace_id,
                super::super::intent_analyze::IntentPhaseInput {
                    revision: input.revision.as_ref(),
                    seed: Some(intent_seed_slot),
                    extra_attachment_ids: &extra_attachment_ids,
                    strength: Some(&strength_slot),
                },
            )
            .await
    }

    async fn discover(&self, deps: &AwakenDeps, input: DiscoverInput) -> Result<String> {
        // 与 think 同口径：独立小循环前重设 think_runtime
        // （BusyGuard 的 Drop 会清掉，老链路每轮都要重设）
        AgentRuntimeStateManager::global()
            .set_think_runtime(&deps.agent.po.id, deps.think_runtime.clone());

        let result = deps
            .domain
            .run_think_loop(
                ThinkLoopParams::new(
                    deps.ctx.clone(),
                    &deps.agent,
                    ThinkingScene::Awaken,
                    &input.trace_id,
                    vec![ChatMessage::user(input.prompt)],
                    &[],
                )
                .with_brain_dal(Arc::clone(&deps.brain_dal))
                .with_rounds(1, 0)
                .with_strength_slot(&deps.runtime.strength_slot()),
            )
            .await?;

        match result {
            ThinkLoopResult::Final { content, .. } => Ok(content),
            // 单轮无工具的小循环拿不到 Final 即视为模型抖动，
            // 交由 discover 节点降级退出（no_new_findings），不炸主流程
            _ => Err(common::error::err!(
                Internal,
                "discover loop ended without Final"
            )),
        }
    }
}
