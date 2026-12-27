//! 意图识别节点：包 `analyze_input_intent` 的场景化实现
//!
//! 失败降级为空 `IntentAnalysis` 继续走图（`types.rs` `IntentAnalysis` doc 的既有
//! 约定：不阻塞主流程），错误只留日志——意图识别是增强，不是闸门。
//!
//! ⚠️ **取消不是失败**（T5）：`IntentOutcome::Cancelled` 不得走上面的降级分支
//! （降级会把取消吞掉，还顺手清掉上一轮的终态判断）。取消直接写 Budget 后
//! `short_circuit` 到 `EXIT_CANCELLED`（图上 `intent --cancelled--> consolidate`），
//! 由 consolidate 的 EXIT_CANCELLED 分支做 `finalize_abort(AbortKind::Cancelled)`。
//! 下游对空产物的自愈：`retrieve` 对空 key_terms 短路、`prepare` 的意图区块
//! 空则不渲染，链路等价于「没有 Phase 1」的老行为。

use super::backend::IntentInput;
use super::context::{AwakenDeps, NodeBase, read_bus};
use super::nodes::{
    Artifacts, EXIT_CANCELLED, EXIT_CLARIFY, EXIT_DIRECT, PromptPack, SIGNAL_CANCELLED,
    SIGNAL_CLARIFY, SIGNAL_DIRECT, write_artifacts,
};
use crate::models::events::AgentLoopEvent;
use crate::pkg::think_path::{
    ContextKey, LoadDepth, NodeContract, NodeId, NodeOutcome, NodeSignal, PhaseId, ThinkBus,
    ThinkNode,
};
use crate::service::domain::runtime::inbox::{InjectedMessage, IntentRevision};
use crate::service::domain::runtime::intent_analyze::IntentOutcome;
use crate::service::domain::runtime::types::IntentAnalysis;
use async_trait::async_trait;
use common::error::Result;
use std::sync::Arc;
use std::time::SystemTime;

/// 节点 id：蓝图声明、runner 注册、轨迹指纹三处共用的同一真相
pub(crate) const NODE_INTENT: &str = "intent";

/// `IntentNode` 对图输入的能力声明（节点侧定义）
///
/// 意图识别只关心：身份/请求上下文（`NodeBase`）、轨迹 id、意图增量修订的
/// 共享状态，以及「跑一次意图识别」。图负责把这些能力适配进来。
#[async_trait]
pub(crate) trait IntentNodeInput: NodeBase {
    /// 主运行轨迹 id（子轨迹为 `intent-{trace_id}`）
    fn trace_id(&self) -> &str;

    /// 取走待修订的新输入（回退重入时的增量输入）
    fn inbox_take_revision(&self) -> Option<Vec<InjectedMessage>>;

    /// 修订失败：把新输入降级为尾插转向消息
    fn inbox_fallback_revision(&self, batch: Vec<InjectedMessage>);

    /// 修订成功后清掉残留的降级输入
    fn inbox_clear_pending_turn(&self);

    /// 执行一次意图识别（带增量修订入参）：返回结论或「取消」（取消不是 Err）
    async fn analyze_intent(&self, revision: Option<IntentRevision>) -> Result<IntentOutcome>;
}

#[async_trait]
impl IntentNodeInput for AwakenDeps {
    fn trace_id(&self) -> &str {
        &self.trace_id
    }

    fn inbox_take_revision(&self) -> Option<Vec<InjectedMessage>> {
        self.runtime.inbox_take_revision()
    }

    fn inbox_fallback_revision(&self, batch: Vec<InjectedMessage>) {
        self.runtime.inbox_fallback_revision(batch);
    }

    fn inbox_clear_pending_turn(&self) {
        self.runtime.inbox_clear_pending_turn();
    }

    async fn analyze_intent(&self, revision: Option<IntentRevision>) -> Result<IntentOutcome> {
        self.backend
            .analyze_intent(self, IntentInput { revision })
            .await
    }
}

#[derive(Debug)]
pub struct IntentNode {
    input: Arc<dyn IntentNodeInput>,
}

impl IntentNode {
    pub fn new(input: Arc<dyn IntentNodeInput>) -> Self {
        Self { input }
    }
}

#[async_trait]
impl ThinkNode for IntentNode {
    fn id(&self) -> NodeId {
        NodeId::new(NODE_INTENT)
    }

    fn phase(&self) -> PhaseId {
        PhaseId::Triage
    }

    fn purpose(&self) -> &str {
        "意图识别：产出结构化 IntentAnalysis（失败降级空结构）"
    }

    fn contract(&self) -> NodeContract {
        NodeContract {
            requires: vec![],
            reads: vec![],
            // 直答分支还要补 Prompt / Artifacts 给收尾节点（见 run 内注释）
            writes: vec![
                ContextKey::Intent,
                ContextKey::Prompt,
                ContextKey::Artifacts,
            ],
        }
    }

    async fn run(&self, bus: &mut ThinkBus) -> Result<NodeOutcome> {
        let input = &self.input;
        // 子 trace 约定：intent-{主 trace_id}，监控里与主唤醒循环可区分
        let trace_id = format!("intent-{}", input.trace_id());
        let started = SystemTime::now();
        let _ = crate::pkg::aop::publish(
            input.ctx(),
            AgentLoopEvent::started(&input.agent().po.id, &trace_id, "intent-analyze", None),
        )
        .await;

        // 回退重入时 bus 里已有上次完整结论；首次识别则为 None。
        // 新增输入由 poll_front / poll_exit 暂存在共享收件箱里，这里取走并
        // 组装成一次增量修订（上次结论 + 新增输入）。
        let previous = read_bus::<IntentAnalysis>(bus, ContextKey::Intent).ok();
        let revision_batch = input.inbox_take_revision();
        let revision = match (&previous, &revision_batch) {
            (Some(prev), Some(batch)) if !batch.is_empty() => Some(IntentRevision {
                previous: prev.clone(),
                inputs: batch.iter().map(|item| item.content.clone()).collect(),
            }),
            _ => None,
        };

        // 失败降级：空 IntentAnalysis，主流程照常（retrieve 对空词自行短路）。
        // 事件口径与 awakening::analyze_input_intent 对齐：失败也发 finished 事件
        // （status=failed），监控才能追踪 Phase 1 的失败率与耗时。
        let (analysis, status) = match input.analyze_intent(revision.clone()).await {
            Ok(IntentOutcome::Analysis(ia)) => (ia, "success".to_string()),
            Ok(IntentOutcome::Cancelled { total_rounds }) => {
                // 取消不是失败：直接走取消出口，**不得**落入下面的 Err 降级分支。
                // 写 Budget（consolidate 的取消提示消息读 total_rounds；缺省也是 0），
                // 再 short_circuit 写 Prompt/Artifacts（consolidate 要求 bus 有 Prompt）。
                crate::log_info!(
                    &input.ctx(),
                    "legacy_awaken",
                    "intent analyze cancelled by user, agent_id={}, total_rounds={}",
                    input.agent().po.id,
                    total_rounds
                );
                bus.insert(
                    ContextKey::Budget,
                    LoadDepth::Shallow,
                    serde_json::json!({
                        "total_rounds": total_rounds,
                        "total_tokens": 0,
                        "elapsed_secs": 0,
                    }),
                );
                let duration_ms = started.elapsed().map(|d| d.as_millis() as u64).unwrap_or(0);
                let _ = crate::pkg::aop::publish(
                    input.ctx(),
                    AgentLoopEvent::finished(
                        &input.agent().po.id,
                        &trace_id,
                        "intent-analyze",
                        "cancelled",
                        duration_ms,
                        None,
                    ),
                )
                .await;
                return short_circuit(
                    bus,
                    EXIT_CANCELLED,
                    SIGNAL_CANCELLED,
                    String::new(),
                    "[取消路径] 用户在意图识别阶段取消，跳过检索与装配，直接进取消收尾。",
                );
            }
            Err(e) => {
                crate::log_error!(
                    &input.ctx(),
                    "legacy_awaken",
                    "intent analyze degraded: agent_id={}, error={}",
                    input.agent().po.id,
                    e
                );
                // 修订失败：保留旧理解结论，但必须清空针对上一条消息的终态判断；
                // 新输入降级为尾插转向消息，交给 prepare 拼到 Prompt 尾部。
                if let (Some(mut prev), Some(batch)) = (previous.clone(), revision_batch) {
                    prev.direct_answer.clear();
                    prev.need_clarification.clear();
                    prev.retrieved_context.clear();
                    prev.related_skills.clear();
                    // 清空后必须留自主检索提示：新输入的知识集合无人预取。
                    prev.mark_unanalyzed();
                    input.inbox_fallback_revision(batch);
                    (prev, format!("failed: {e}"))
                } else {
                    let mut degraded = IntentAnalysis::default();
                    degraded.mark_unanalyzed();
                    (degraded, format!("failed: {e}"))
                }
            }
        };

        // 修订成功：旧结论已被完整新结论替换，清掉可能残留的降级输入
        if revision.is_some() {
            input.inbox_clear_pending_turn();
        }

        crate::log_info!(
            &input.ctx(),
            "legacy_awaken",
            "intent node done, agent_id={}, intent_type={}, confidence={}, key_terms={}",
            input.agent().po.id,
            analysis.intent_type,
            analysis.confidence,
            analysis.key_terms.len()
        );

        let duration_ms = started.elapsed().map(|d| d.as_millis() as u64).unwrap_or(0);
        let _ = crate::pkg::aop::publish(
            input.ctx(),
            AgentLoopEvent::finished(
                &input.agent().po.id,
                &trace_id,
                "intent-analyze",
                &status,
                duration_ms,
                None,
            ),
        )
        .await;

        let value = serde_json::to_value(&analysis)
            .map_err(|e| common::error::err!(Internal, "encode intent analysis failed: {e}"))?;
        bus.insert(ContextKey::Intent, LoadDepth::Full, value);

        // 简单问题直答：图上是 `intent --direct--> consolidate`，跳过
        // retrieve / prepare / deliberate 三个节点，省掉一次完整 LLM 调用。
        if analysis.has_direct_answer() {
            crate::log_info!(
                &input.ctx(),
                "legacy_awaken",
                "intent direct answer hit, skip retrieve/prepare/deliberate, agent_id={}",
                input.agent().po.id
            );
            return short_circuit(
                bus,
                EXIT_DIRECT,
                SIGNAL_DIRECT,
                analysis.direct_answer.clone(),
                "[直答路径] 意图阶段判定为简单问题，跳过检索与装配直接作答。",
            );
        }

        // 信息不足需要澄清：图上 `intent --clarify--> consolidate`。
        // 缺的是用户输入而不是知识，往下走只会白跑一次 LLM。
        let questions: Vec<&str> = analysis
            .need_clarification
            .iter()
            .map(|q| q.trim())
            .filter(|q| !q.is_empty())
            .collect();
        if !questions.is_empty() {
            crate::log_info!(
                &input.ctx(),
                "legacy_awaken",
                "intent clarification hit, skip retrieve/prepare/deliberate, questions={}",
                questions.len()
            );
            return short_circuit(
                bus,
                EXIT_CLARIFY,
                SIGNAL_CLARIFY,
                build_clarification_reply(&questions),
                "[澄清路径] 意图阶段判定信息不足，跳过检索与装配直接向用户提问。",
            );
        }

        Ok(NodeOutcome::new(NodeSignal::Done))
    }
}

/// 意图阶段的短路退出：不检索、不装配、不执行，带着面向用户的文本直接收尾
///
/// 直答与澄清共用。收尾节点要求 Prompt + Artifacts，这里补一份最小占位
/// （Prompt 只用于 Trace 的 input，不会被任何节点再读）。
fn short_circuit(
    bus: &mut ThinkBus,
    exit: &str,
    signal: &str,
    reply: String,
    prompt_note: &str,
) -> Result<NodeOutcome> {
    let pack = PromptPack {
        prompt: prompt_note.to_string(),
        initial_messages: Vec::new(),
    };
    let pack_value = serde_json::to_value(&pack).map_err(|e| {
        common::error::err!(Internal, "encode short-circuit prompt pack failed: {e}")
    })?;
    bus.insert(ContextKey::Prompt, LoadDepth::Full, pack_value);
    write_artifacts(
        bus,
        &Artifacts {
            exit: exit.to_string(),
            content: reply,
            messages: Vec::new(),
        },
    )?;
    Ok(NodeOutcome::new(NodeSignal::Yield(signal.to_string())))
}

/// 把意图阶段给出的澄清点拼成一句面向用户的追问
///
/// 单条直接问，多条列成编号清单（比一段连写更容易逐条回答）。
/// 入参已过滤空串，因此至少一条。
fn build_clarification_reply(questions: &[&str]) -> String {
    if questions.len() == 1 {
        return format!("为了准确处理，我需要先确认一下：{}", questions[0]);
    }
    let mut reply = String::from("为了准确处理，我需要先确认几点：\n");
    for (i, q) in questions.iter().enumerate() {
        reply.push_str(&format!("{}. {}\n", i + 1, q));
    }
    reply.trim_end().to_string()
}
