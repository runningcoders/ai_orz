//! `legacy_awaken` 的四个节点
//!
//! 这是把 `awakening.rs` 的 awaitaken 主循环（含 93 行装配）**按职责切碎**的结果。
//! 第一版刻意保持**行为等价**：每个节点内部仍调用老链路的能力，只是重新划分边界。
//! 逻辑本身的下沉（把 480 行 `run_think_loop` 拆成工具节点/守护节点）是后续的事。
//!
//! 节点间只通过总线通信，唯一的例外是 `AwakenDeps`（不可序列化的强类型依赖）。

use super::backend::{CompactInput, ThinkInput};
use super::context::{AwakenDeps, NodeBase, read_bus};
use super::summary_gate;
use crate::models::cortex_types::{ChatMessage, ImagePart};
use crate::models::memory::MemoryTrace;
use crate::models::message::Message;
use crate::pkg::agent_runtime_state::{AgentThinkRuntime, race_cancel};
use crate::pkg::stats::AgentAwakeEvent;
use crate::pkg::think_path::{
    ContextKey, LoadDepth, NodeContract, NodeId, NodeOutcome, NodeSignal, PhaseId, ThinkBus,
    ThinkNode,
};
use crate::service::dal::brain::BrainDal;
use crate::service::domain::runtime::awakening::PriorMessages;
use crate::service::domain::runtime::compaction::{CompactMode, CompactOutcome};
use crate::service::domain::runtime::graph_runtime::GraphRuntime;
use crate::service::domain::runtime::lifecycle::LifecycleRuntime;
use crate::service::domain::runtime::think_trace::TraceSink;
use crate::service::domain::runtime::types::{
    IntentAnalysis, ThinkLoopProgress, ThinkLoopResult, ThinkingOptions, WakeUsage, config_resolve,
};
use async_trait::async_trait;
use common::error::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 收尾节点的 id
///
/// ⚠️ 必须是单一真相：`ConsolidateNode::id()` 产出它、蓝图把它声明为终点、
/// `runner` 的终止护栏凭它判断「这次跑到底了没有」。三处各写一份字面量时，
/// 改名漏一处就会让护栏把正常结束误判成失败。
pub(crate) const NODE_CONSOLIDATE: &str = "consolidate";

// ==================== 出口信号与退出语义 ====================
//
// ⚠️⚠️ 这些常量不是为了「换个写法」，是为了消灭**四份互不相干的手写真相**：
// `map_think_result` 产出的 Tag、蓝图 `EdgeSpec.on` 匹配的 Tag、
// `Artifacts.exit` 的取值、`Consolidate` 的分支判断。
//
// 原先这个 Match 内联在 `async fn run` 里，四处的 `"overflow"` / `"max_rounds"` /
// `"cancelled"` 各写各的。改一处漏一处时**测试仍然全绿**，但运行时边匹配不上，
// run 会因无候选而静默终止 —— 不写 Trace、不报统计、不发事件，日志里也看不出来。
// 这正是设计文档里批评老链路「Match 分支漏一个就是静默丢路径」的原样复发。

/// `Deliberate` 产出信号的 Tag（蓝图边匹配的就是它）
pub(crate) const SIGNAL_OVERFLOW: &str = "overflow";
pub(crate) const SIGNAL_MAX_ROUNDS: &str = "max_rounds";
pub(crate) const SIGNAL_CANCELLED: &str = "cancelled";

/// `Intent` 命中简单直答时产出的信号：蓝图边直接连到 `consolidate`
pub(crate) const SIGNAL_DIRECT: &str = "direct";

/// `Intent` 判定信息不足、需要向用户澄清时产出的信号：同样直连 `consolidate`
///
/// 澄清问题在意图阶段已经写清楚，再进检索/装配/执行只会白跑一次 LLM——
/// 而这次调用恰恰拿不到任何新信息（缺的是用户输入，不是知识）。
pub(crate) const SIGNAL_CLARIFY: &str = "clarify";

/// `Artifacts.exit` 的取值：`Consolidate` 凭它决定做什么收尾
///
/// ⚠️ 这组取值同时是 **Trace 元数据 `exit_reason`** 和 **`AgentAwakeEvent.exit_reason`**
/// 的口径，必须与老 `awaken` 逐字节一致。换成「更好看」的写法会让同一份行为在
/// 监控里分裂成两个标签（如 `max_rounds` vs `maxroundsexceeded`）—— 既不报错
/// 也不会让测试失败，聚合却在静默失真。
pub(crate) const EXIT_FINAL: &str = "Final";
pub(crate) const EXIT_MAX_ROUNDS: &str = "MaxRoundsExceeded";
pub(crate) const EXIT_CANCELLED: &str = "cancelled";

/// 意图阶段直答（`IntentAnalysis.direct_answer` 非空）的退出来由
///
/// 这条路径没有进 `deliberate`，因此也不做后置压缩；监控里它与 `Final` 必须
/// 分开计数，否则「省了一次 LLM 调用」的收益会被混进正常唤醒里看不出来。
pub(crate) const EXIT_DIRECT: &str = "Direct";

/// 意图阶段判定信息不足、向用户提问后的退出来由
///
/// 与 `Direct` 分开计数：一个是我们替用户省了检索，一个是缺用户输入只能等——
/// 混在一个标签里会让「直答命中率」虚高。
pub(crate) const EXIT_CLARIFY: &str = "Clarify";

/// 只有压缩回环内部使用（`overflow` → compact → prepare）：下一次思考的结果会
/// 覆盖它，**永远不会被送到收尾节点**，因此不参与上面的监控口径。
pub(crate) const EXIT_OVERFLOW: &str = "overflow";

// ==================== 总线上的载荷结构 ====================

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WorkspacePaths {
    pub default: String,
    pub user_home: String,
    pub user_shared: String,
    pub user_agent: Option<String>,
    pub agent: Option<String>,
    pub project: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct BusinessContext {
    /// 统一前序消息（链 / 同会话）
    #[serde(default)]
    pub prior: PriorMessages,
    pub resource_lines: Vec<String>,
    pub vision_parts: Vec<crate::models::cortex_types::ImagePart>,
    /// 仅本批吸收消息贡献的图像：seed / 续跑追加时只补这些，避免重复注入
    pub injected_vision_parts: Vec<crate::models::cortex_types::ImagePart>,
    pub past_memories: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct PromptPack {
    pub prompt: String,
    pub initial_messages: Vec<crate::models::cortex_types::ChatMessage>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct BudgetState {
    /// 本次唤醒已消耗的思考轮次（跨压缩 / 跨周期累计）
    pub total_rounds: usize,
    /// 本次唤醒已消耗的 token（input + output）
    #[serde(default)]
    pub total_tokens: u64,
    /// 本次唤醒已消耗的墙钟秒数
    #[serde(default)]
    pub elapsed_secs: u64,
}

/// 退出来由与本轮的产出：Consolidate 全靠它决定做什么收尾
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Artifacts {
    /// `final` / `max_rounds` / `cancelled`
    pub exit: String,
    pub content: String,
    pub messages: Vec<crate::models::cortex_types::ChatMessage>,
}

fn read_budget(bus: &ThinkBus) -> BudgetState {
    read_bus::<BudgetState>(bus, ContextKey::Budget).unwrap_or_default()
}

fn read_artifacts(bus: &ThinkBus) -> Result<Artifacts> {
    read_bus::<Artifacts>(bus, ContextKey::Artifacts)
}

/// 写 PromptPack 到总线（三条装配路径共用）
fn write_prompt_pack(bus: &mut ThinkBus, pack: &PromptPack) -> Result<()> {
    let value = serde_json::to_value(pack)
        .map_err(|e| common::error::err!(Internal, "encode prompt pack failed: {e}"))?;
    bus.insert(ContextKey::Prompt, LoadDepth::Full, value);
    Ok(())
}

/// 预算状态原样透传（轮次 / token / 时长都是唤醒级累计值，Prepare 不改写）
fn echo_budget(bus: &mut ThinkBus) -> Result<()> {
    let budget = read_budget(bus);
    bus.insert(
        ContextKey::Budget,
        LoadDepth::Shallow,
        serde_json::to_value(budget)
            .map_err(|e| common::error::err!(Internal, "encode budget failed: {e}"))?,
    );
    Ok(())
}

/// 续跑追加（`poll_exit` rethink）的 user 文本：只描述新输入，不重复意图 JSON 正文
fn resume_append_text(pending: &[String]) -> String {
    let mut s = String::from(
        "上一条 assistant JSON 是本次意图识别结论。以下是对话过程中新到达的输入，请据此继续推进：\n\n",
    );
    if pending.is_empty() {
        s.push_str("（本轮没有新的文本输入，请继续推进当前任务。）\n");
    } else {
        for item in pending {
            s.push_str(item);
            s.push('\n');
        }
    }
    s.push_str("\n注意：不要重复已完成的步骤，也不要再次输出 INTENT_ANALYSIS JSON。\n\n请回复：");
    s
}

/// 把本批吸收消息的图片并入最后一条用户消息，保持「只有一条多模态用户消息」约束
///
/// 去重按 base64：Phase 1 修订阶段可能已经把同一批图片放进 seed；续跑追加时
/// `existing.messages` 里也可能已有锚点图片。超 4 张的部分直接丢弃（资源行里
/// 已有「未注入视觉输入」的占位说明），不新建第二条多模态消息。
fn append_injected_images_to_last_user(messages: &mut [ChatMessage], new_images: &[ImagePart]) {
    if new_images.is_empty() {
        return;
    }
    let Some(index) = messages
        .iter()
        .rposition(|m| matches!(m, ChatMessage::UserMultimodal { .. }))
        .or_else(|| {
            messages
                .iter()
                .rposition(|m| matches!(m, ChatMessage::User { .. }))
        })
    else {
        return;
    };
    let (text, mut images) = match &messages[index] {
        ChatMessage::User { content } => (content.clone(), Vec::new()),
        ChatMessage::UserMultimodal { text, images } => (text.clone(), images.clone()),
        _ => return,
    };
    let mut existing: HashSet<String> = images.iter().map(|i| i.data_base64.clone()).collect();
    for image in new_images {
        if existing.contains(&image.data_base64)
            || images.len() >= crate::service::domain::runtime::awakening::MAX_IMAGES_PER_MESSAGE
        {
            continue;
        }
        // 同步更新去重集合：`new_images` 内部若有同 base64 的不同附件，
        // 只注入第一张，避免重复视觉 token。
        existing.insert(image.data_base64.clone());
        images.push(image.clone());
    }
    messages[index] = ChatMessage::user_multimodal(text, images);
}

/// 把最终初始消息拼成 Trace 用的扁平文本（仅用于 `trace.input`，不参与模型请求）
fn render_seed_prompt(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for (index, message) in messages.iter().enumerate() {
        match message {
            ChatMessage::System { content } | ChatMessage::User { content } => {
                out.push_str(content);
            }
            ChatMessage::UserMultimodal { text, .. } => out.push_str(text),
            ChatMessage::Assistant {
                content: Some(content),
                ..
            } => out.push_str(content),
            _ => continue,
        }
        if index + 1 < messages.len() {
            out.push_str("\n\n");
        }
    }
    out
}

/// discover 回环补查命中 → 追加成一条 assistant 消息（append-only，不碰 base 前缀）。
///
/// 与 Phase 1 的意图 JSON 同位置（seed / base 之后、执行段之前），模型能直接看到
/// 新线索补查到的知识；`knowledge_hits` 为空时不产出。⚠️ A 续跑追加路径刻意不调
/// 本函数：那条路径的 messages 已含此前装配，且 pack 不会清空，重复追加会叠行。
fn supplement_knowledge_message(pack: &super::context::RetrievalPack) -> Option<ChatMessage> {
    if pack.knowledge_hits.is_empty() {
        return None;
    }
    let mut text = String::from(
        "【补查知识】上一轮思考发现新线索后补查到的知识（仅供参考，以你当下判断为准）：\n\
         带 [索引] 前缀的行只有元信息与摘要：完整内容用 query_memory(ids=[...]) 按 id 反查，\
         关联边用 search_memory(seed_node_ids=[节点id], traversal_depth=1) 沿图展开。\n",
    );
    for line in &pack.knowledge_hits {
        text.push_str("- ");
        text.push_str(line);
        text.push('\n');
    }
    Some(ChatMessage::assistant(text))
}

/// 写 Artifacts 到总线（`Intent` 直答分支与各思考节点共用同一份编码逻辑）
pub(super) fn write_artifacts(bus: &mut ThinkBus, artifacts: &Artifacts) -> Result<()> {
    let value = serde_json::to_value(artifacts)
        .map_err(|e| common::error::err!(Internal, "encode artifacts failed: {e}"))?;
    bus.insert(ContextKey::Artifacts, LoadDepth::Full, value);
    Ok(())
}

// ==================== 节点输入契约（节点侧定义）====================
//
// 每个节点声明自己需要的图能力；图负责把自己的承载结构（如 `AwakenDeps`）
// 适配成这些 trait 再交给节点。节点不再直接依赖 `AwakenDeps`，因此同一种
// 节点只要换一份输入实现，就能挂到别的图上复用。

/// `PrepareNode` 对图输入的能力声明
#[async_trait]
pub(crate) trait PrepareNodeInput: NodeBase {
    fn message(&self) -> &Message;
    fn options(&self) -> &ThinkingOptions;
    fn trace_id(&self) -> &str;
    fn runtime(&self) -> &GraphRuntime;
    fn domain(&self) -> &dyn LifecycleRuntime;
}

/// `DeliberateNode` 对图输入的能力声明
#[async_trait]
pub(crate) trait DeliberateNodeInput: NodeBase {
    fn options(&self) -> &ThinkingOptions;
    /// 图级运行时（`Some` 时轮级图启用 poll_round）
    fn runtime(&self) -> Arc<GraphRuntime>;
    /// 执行一轮完整思考（工具循环 + 退出策略裁决）
    async fn think(&self, input: ThinkInput) -> Result<ThinkLoopResult>;
}

/// `CompactNode` 对图输入的能力声明
#[async_trait]
pub(crate) trait CompactNodeInput: NodeBase {
    fn trace_id(&self) -> &str;
    fn progress(&self) -> &ThinkLoopProgress;
    fn runtime(&self) -> &GraphRuntime;
    /// 思考运行时：取 cancel watch 做「压缩 await × 取消」竞争（T5）
    fn think_runtime(&self) -> &Arc<AgentThinkRuntime>;
    /// 把对话压成短期记忆
    async fn compact(&self, input: CompactInput) -> Result<CompactOutcome>;
}

/// `ConsolidateNode` 对图输入的能力声明
#[async_trait]
pub(crate) trait ConsolidateNodeInput: NodeBase {
    fn message(&self) -> &Message;
    fn trace_id(&self) -> &str;
    fn shadow(&self) -> bool;
    fn started_at(&self) -> Instant;
    fn trace_snapshot(&self) -> MemoryTrace;
    fn progress(&self) -> &ThinkLoopProgress;
    fn trace_sink(&self) -> TraceSink;
    fn domain(&self) -> &dyn LifecycleRuntime;
    /// 小脑判定 DAL（总结门）；由装配期注入，图内不取全局单例
    fn brain_dal(&self) -> Arc<dyn BrainDal>;
    /// 思考运行时：取消提示消息要读 in-flight 行动槽
    fn think_runtime(&self) -> &Arc<AgentThinkRuntime>;
    /// 完成后压缩（`TurnArchive`）
    async fn compact(&self, input: CompactInput) -> Result<CompactOutcome>;
}

#[async_trait]
impl PrepareNodeInput for AwakenDeps {
    fn message(&self) -> &Message {
        &self.message
    }

    fn options(&self) -> &ThinkingOptions {
        &self.options
    }

    fn trace_id(&self) -> &str {
        &self.trace_id
    }

    fn runtime(&self) -> &GraphRuntime {
        &self.runtime
    }

    fn domain(&self) -> &dyn LifecycleRuntime {
        self.domain.as_ref()
    }
}

#[async_trait]
impl DeliberateNodeInput for AwakenDeps {
    fn options(&self) -> &ThinkingOptions {
        &self.options
    }

    fn runtime(&self) -> Arc<GraphRuntime> {
        Arc::clone(&self.runtime)
    }

    async fn think(&self, input: ThinkInput) -> Result<ThinkLoopResult> {
        self.backend.think(self, input).await
    }
}

#[async_trait]
impl CompactNodeInput for AwakenDeps {
    fn trace_id(&self) -> &str {
        &self.trace_id
    }

    fn progress(&self) -> &ThinkLoopProgress {
        &self.progress
    }

    fn runtime(&self) -> &GraphRuntime {
        &self.runtime
    }

    fn think_runtime(&self) -> &Arc<AgentThinkRuntime> {
        &self.think_runtime
    }

    async fn compact(&self, input: CompactInput) -> Result<CompactOutcome> {
        self.backend.compact(self, input).await
    }
}

#[async_trait]
impl ConsolidateNodeInput for AwakenDeps {
    fn message(&self) -> &Message {
        &self.message
    }

    fn trace_id(&self) -> &str {
        &self.trace_id
    }

    fn shadow(&self) -> bool {
        self.shadow
    }

    fn started_at(&self) -> Instant {
        self.started_at
    }

    fn trace_snapshot(&self) -> MemoryTrace {
        // 锁中毒自愈：Mutex 里没有任何可 panic 代码，中毒只说明上一任持锁者
        // panic 了，数据本身仍然可信（与迁移前的收尾口径一致）。
        self.trace
            .lock()
            .map(|t| t.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn progress(&self) -> &ThinkLoopProgress {
        &self.progress
    }

    fn trace_sink(&self) -> TraceSink {
        AwakenDeps::trace_sink(self)
    }

    fn domain(&self) -> &dyn LifecycleRuntime {
        self.domain.as_ref()
    }

    fn brain_dal(&self) -> Arc<dyn BrainDal> {
        Arc::clone(&self.brain_dal)
    }

    fn think_runtime(&self) -> &Arc<AgentThinkRuntime> {
        &self.think_runtime
    }

    async fn compact(&self, input: CompactInput) -> Result<CompactOutcome> {
        self.backend.compact(self, input).await
    }
}

// ==================== Prepare：统一装配 ====================

/// 装配节点：把散落在老 awaitaken 里的十余次查询收拢到一个地方
///
/// 之所以**不把 awaitaken 的 prompt 装配整个做成 ContextProvider**：
/// 装配要跨分区合成（`history()` 吃 `&[Memory]`，且 `Memory` 不可序列化），
/// 而 Provider 的接口只负责「单一分区的取数」。跨分区合成是节点的活。
#[derive(Debug)]
pub struct PrepareNode {
    input: Arc<dyn PrepareNodeInput>,
    id: NodeId,
}

impl PrepareNode {
    pub fn new(input: Arc<dyn PrepareNodeInput>) -> Self {
        Self {
            input,
            id: NodeId::new("prepare"),
        }
    }
}

#[async_trait]
impl ThinkNode for PrepareNode {
    fn id(&self) -> NodeId {
        self.id.clone()
    }

    fn phase(&self) -> PhaseId {
        PhaseId::Prepare
    }

    fn purpose(&self) -> &str {
        "装配本轮 Prompt：记忆 / 工具 / 技能 / 工作空间 / 业务上下文"
    }

    fn contract(&self) -> NodeContract {
        NodeContract {
            requires: vec![
                (ContextKey::Runtime, LoadDepth::Shallow),
                (ContextKey::Skills, LoadDepth::Shallow),
                (ContextKey::Business, LoadDepth::Full),
                (ContextKey::Intent, LoadDepth::Shallow),
            ],
            reads: vec![
                ContextKey::Runtime,
                ContextKey::Tools,
                ContextKey::Skills,
                ContextKey::Business,
                ContextKey::Intent,
                ContextKey::Knowledge,
            ],
            writes: vec![ContextKey::Prompt, ContextKey::Budget],
        }
    }

    async fn run(&self, bus: &mut ThinkBus) -> Result<NodeOutcome> {
        let input = &self.input;
        let ctx = input.ctx();

        crate::log_info!(
            ctx,
            "legacy_awaken",
            "prepare node start, agent_id={}",
            input.agent().po.id
        );

        let slot = input.runtime().compaction_slot();

        let ws = read_bus::<WorkspacePaths>(bus, ContextKey::Runtime)?;
        let skills = read_bus::<Vec<crate::models::skill::SkillPo>>(bus, ContextKey::Skills)?;
        let mut biz = read_bus::<BusinessContext>(bus, ContextKey::Business)?;
        // Business  provider 只在图首跑一次；poll_exit / poll_round 之后新增的
        // 带图消息不在旧快照里。有吸收附件时按共享收件箱重新解析一次，让三条
        // 装配路径（续跑追加 / seed 续接 / 重建）看到的都是同一份最新视觉输入。
        let absorbed = input.runtime().inbox_absorbed_attachment_ids();
        if !absorbed.is_empty() {
            let fresh = super::super::awakening::fetch_message_business_blocks(
                ctx,
                &input.agent().po.id,
                input.message(),
                &absorbed,
                config_resolve::prior_messages_limit(input.agent()),
            )
            .await;
            biz.prior = fresh.prior;
            biz.resource_lines = fresh.resource_lines;
            biz.vision_parts = fresh.vision_parts;
            biz.injected_vision_parts = fresh.injected_vision_parts;
        }
        // 思考图上游产物：分区缺失 = 空产物（intent 降级为空结构、首轮无 discover
        // 摘要都是合法路径），unwrap_or_default 吞错是有意的——图语义允许降级装配
        // Intent 分区整个缺失（连 gate skip 的结论都没有）= 最深的降级：
        // 只在此时补提示，正常路径的 IntentAnalysis 已有大脑精选集合，不能污染。
        // 直答路径在 intent 节点就短路，不进 prepare，故不会误伤。
        let intent = match read_bus::<IntentAnalysis>(bus, ContextKey::Intent) {
            Ok(ia) => ia,
            Err(_) => {
                let mut degraded = IntentAnalysis::default();
                degraded.mark_unanalyzed();
                degraded
            }
        };
        let pack = read_bus::<super::context::RetrievalPack>(bus, ContextKey::Knowledge)
            .unwrap_or_default();

        // 三条装配路径的优先级：续跑追加（poll_exit）> 意图 seed 续接（首次装配）
        // > 重建（压缩回环 / 无 seed / 脚本后端）。
        // 新输入只允许在尾部追加：读取即清空，避免 compact→prepare / rethink 重复渲染。
        let (resume_append, pending) = input.runtime().inbox_take_resume_append_and_pending();

        // 外部 Agent（Cli / Remote）走 `FlatPromptBuilder`：初始消息会被压成**单条**
        // user，而 `BrainDal::think` 的 Cli/Remote 分支只取最后一条 user
        // (`extract_last_user_prompt`)。追加 assistant + 执行段后，base 原文会落在
        // 倒数第二条 user 上、被整块丢弃（人设、当前消息、消息链全丢）。它们也没有
        // provider 级 prompt cache，追加化收益为零，因此统一退回重建，保持既有行为。
        let append_ok = matches!(input.agent().po.kind, common::enums::AgentKind::Local);
        // seed 读取即清空：即使外部 Agent 不用，也必须消费掉，避免后续 rethink
        // 拿到与当前装配不一致的旧快照
        let seed = input.runtime().take_intent_seed();

        // A. 续跑追加：以 `Artifacts.messages` 为既有对话，只在尾部加一条 user 消息
        if append_ok
            && resume_append
            && let Some(existing) = read_artifacts(bus).ok().filter(|a| !a.messages.is_empty())
        {
            let mut messages = existing.messages;
            // 补充消息的图片并入既有多模态消息（无则最后一条 user），不另起一条
            append_injected_images_to_last_user(&mut messages, &biz.injected_vision_parts);
            let tail = resume_append_text(&pending);
            messages.push(ChatMessage::user(tail.clone()));
            crate::log_info!(
                ctx,
                "legacy_awaken",
                "prepare resumed (append-only), agent_id={}, messages={}",
                input.agent().po.id,
                messages.len()
            );
            write_prompt_pack(
                bus,
                &PromptPack {
                    prompt: tail,
                    initial_messages: messages,
                },
            )?;
            echo_budget(bus)?;
            return Ok(NodeOutcome::new(NodeSignal::Done));
        }
        // `Artifacts.messages` 为空（脚本后端 / 外部执行器）：退回重建，保证兼容

        // B. 意图 seed 续接：Phase 2 初始消息 = Phase 1 初始消息 + assistant 结论 + 执行段
        //    压缩回环（slot.summary 非空）不能续接：压缩是有损变换，必须重建
        if append_ok
            && let Some(seed) = seed
            && slot.summary.is_none()
        {
            let mut exec = input.domain().prompt_builder(input.agent());
            // 知识与技能集合只来自 Phase 1 大脑精选的 IntentAnalysis
            // （整份 JSON 作为 assistant 消息拼在 seed 后）；不再机械注入 retrieve 命中。
            if let Some(summary) = &pack.prior_thinking_summary {
                exec.prior_thinking_summary(summary);
            }
            exec.current_message(input.message());
            if !pending.is_empty() {
                exec.injected_inputs(&pending);
            }
            // Phase 2 是真正的执行段，决策点在它的收尾：把同一份指引行再挂一次，
            // 模型不必回头翻 Phase 1 的 base 才能看到「要不要回 / 已经多累」。
            // 同源（`input.options()`）保证与 base 数值一致，不会出现两个口径。
            if !input.options().turn_guidance_lines.is_empty() {
                exec.set_turn_guidance_lines(input.options().turn_guidance_lines.clone());
            }
            let intent_json = serde_json::to_string(&intent)
                .map_err(|e| common::error::err!(Internal, "encode intent analysis failed: {e}"))?;
            let segment = exec.build_execution_segment();
            let mut messages = seed.clone();
            // Phase 1 修订若已把图片放进 seed，这里按 base64 去重，不会重复注入
            append_injected_images_to_last_user(&mut messages, &biz.injected_vision_parts);
            messages.push(ChatMessage::assistant(intent_json));
            // discover 回环补查命中的知识追加为 assistant 消息：不碰 seed 前缀，
            // 首轮 pack.knowledge_hits 为空 → 不追加（与旧行为逐字节一致）。
            if let Some(msg) = supplement_knowledge_message(&pack) {
                messages.push(msg);
            }
            messages.push(ChatMessage::user(segment));
            let prompt = render_seed_prompt(&messages);
            crate::log_info!(
                ctx,
                "legacy_awaken",
                "prepare seeded from intent, agent_id={}, seed_messages={}, final_messages={}",
                input.agent().po.id,
                seed.len(),
                messages.len()
            );
            write_prompt_pack(
                bus,
                &PromptPack {
                    prompt,
                    initial_messages: messages,
                },
            )?;
            echo_budget(bus)?;
            return Ok(NodeOutcome::new(NodeSignal::Done));
        }

        // C. 重建（唯一允许重建的常规路径；压缩回环也走这里）
        let mut builder = input.domain().prompt_builder(input.agent());
        builder.current_trace_id(input.trace_id());
        builder.system_prompt(input.agent());
        builder.skills(&skills);
        builder.workspace_context(
            ws.default,
            ws.user_home,
            ws.user_shared,
            ws.user_agent,
            ws.agent,
            ws.project,
        );
        if let Some(project) = &input.options().project {
            builder.project_context(project);
        }
        if let Some(task) = &input.options().task {
            builder.task_context(task);
        }
        if let Some(user) = &input.options().user_profile {
            builder.user_profile(user);
        }
        super::super::awakening::mount_ontology_lexicon(ctx, builder.as_mut()).await;
        // 正常唤醒：按当前消息语义召回少量短期记忆摘要；压缩回环沿用现状，
        // 只保留【上一轮工作压缩结果】与【更早的记忆】，不召回。
        if slot.summary.is_none() {
            let recalled = input
                .domain()
                .recall_message_memories(
                    ctx.clone(),
                    &input.agent().po.id,
                    input.message(),
                    &biz.prior.items,
                    config_resolve::memory_recall_top_k(input.agent()),
                )
                .await;
            builder.memory_recall(&recalled);
        }
        // 重建路径保留「重点前置」的短聚焦装配：意图理解（含大脑精选的
        // retrieved_context / related_skills）+ 上一轮思考摘要；空集合跳过。
        // 机械检索命中的 knowledge_hits 不再注入，避免与意图 JSON 里的知识集合重复。
        builder.intent_analysis(&intent);
        if let Some(summary) = &pack.prior_thinking_summary {
            builder.prior_thinking_summary(summary);
        }
        if let Some(summary) = &slot.summary {
            builder.compacted_context(summary);
        }
        if !biz.past_memories.is_empty() {
            builder.past_memories_reference(&biz.past_memories);
        }
        if !biz.resource_lines.is_empty() {
            builder.set_resource_context_lines(biz.resource_lines);
        }
        // 重建路径与 fill_prompt_base 同口径：本轮指引独立尾部区块，
        // 值与 seed 相同（同一份 ThinkingOptions），不破坏两阶段前缀一致。
        if !input.options().turn_guidance_lines.is_empty() {
            builder.set_turn_guidance_lines(input.options().turn_guidance_lines.clone());
        }
        if !biz.vision_parts.is_empty() {
            builder.set_current_message_vision(biz.vision_parts);
        }
        builder.current_message(input.message());
        // 统一前序消息
        builder.prior_messages(&biz.prior.items, biz.prior.scope, biz.prior.oldest_ts_ms);
        if !pending.is_empty() {
            builder.injected_inputs(&pending);
        }

        let mut initial_messages = builder.build_initial_messages();
        // 与 B 路径同口径：补查知识追加在 base 之后，不进 builder 的区块
        // （避免每轮可变内容插进稳定前缀），首轮空命中不追加。
        if let Some(msg) = supplement_knowledge_message(&pack) {
            initial_messages.push(msg);
        }
        write_prompt_pack(
            bus,
            &PromptPack {
                prompt: builder.build(),
                initial_messages,
            },
        )?;
        echo_budget(bus)?;

        Ok(NodeOutcome::new(NodeSignal::Done))
    }
}

// ==================== Deliberate：跑一轮思考 ====================

/// 一次翻译的产物：`Deliberate` 把 `ThinkLoopResult` 翻译成节点信号 + 语义标签
///
/// ⚠️ `rounds` 是**绝对轮次**（本次唤醒累计到第几轮），四个分支一律原样透传：
/// 唤醒级累计后，`start_round` 已带上前几个周期的量，任何分支再做加法都会重复计。
/// 老实现按周期重置 `start_round`，才有「Final 不累加 / overflow 累加 /
/// max_rounds 覆盖 / cancelled 累加」那套分支特异加减法 —— 已随重置语义一起废弃。
#[derive(Debug, Clone)]
pub(crate) struct ExitMapping {
    pub signal: NodeSignal,
    /// 语义标签，写进 `Artifacts.exit`，`Consolidate` 凭它决定做什么收尾
    pub exit: &'static str,
    pub content: String,
    pub messages: Vec<crate::models::cortex_types::ChatMessage>,
    /// 绝对轮次（回写 `ContextKey::Budget`）
    pub rounds: usize,
}

/// `ThinkLoopResult` → `ExitMapping`
///
/// ⚠️ **节点信号 Tag 的唯一真相来源**。抽成纯函数不是洁癖：
/// 原先内联在 `async fn run` 里，`tests.rs` 只能靠一个手写字面量数组去断言
/// 「这些 Tag 有对应的边」—— 那本身就是第三份真相，改了映射它还绿。
/// 现在测试可以从四个变体直接推导出 Tag 再去蓝图里找边（见 `tests.rs`）。
pub(crate) fn map_think_result(result: ThinkLoopResult) -> ExitMapping {
    match result {
        ThinkLoopResult::Final {
            content,
            messages,
            rounds_used,
        } => ExitMapping {
            signal: NodeSignal::Done,
            exit: EXIT_FINAL,
            content,
            messages,
            rounds: rounds_used,
        },
        ThinkLoopResult::ContextOverflow {
            messages,
            rounds_used,
            ..
        } => ExitMapping {
            signal: NodeSignal::Yield(SIGNAL_OVERFLOW.into()),
            exit: EXIT_OVERFLOW,
            content: String::new(),
            messages,
            rounds: rounds_used,
        },
        ThinkLoopResult::MaxRoundsExceeded {
            messages,
            total_rounds,
        } => ExitMapping {
            signal: NodeSignal::Yield(SIGNAL_MAX_ROUNDS.into()),
            exit: EXIT_MAX_ROUNDS,
            content: String::new(),
            messages,
            rounds: total_rounds,
        },
        ThinkLoopResult::Cancelled {
            messages,
            total_rounds,
        } => ExitMapping {
            signal: NodeSignal::Yield(SIGNAL_CANCELLED.into()),
            exit: EXIT_CANCELLED,
            content: String::new(),
            messages,
            rounds: total_rounds,
        },
    }
}

/// 每个 `ThinkLoopResult` 变体一个样例：测试用它穷举，而不是手写字面量数组
#[cfg(test)]
pub(crate) fn sample_results() -> Vec<ThinkLoopResult> {
    vec![
        ThinkLoopResult::Final {
            content: "ok".to_string(),
            messages: Vec::new(),
            rounds_used: 2,
        },
        ThinkLoopResult::ContextOverflow {
            messages: Vec::new(),
            input_tokens: 0,
            rounds_used: 1,
        },
        ThinkLoopResult::MaxRoundsExceeded {
            messages: Vec::new(),
            total_rounds: 3,
        },
        ThinkLoopResult::Cancelled {
            messages: Vec::new(),
            total_rounds: 2,
        },
    ]
}

/// 思考节点：老链路里「一次 awaitaken 循环」的位置
///
/// 第一版内部仍是 `run_think_loop`（480 行，含小脑路由、工具二分、8 个退出策略），
/// 此处只负责把它出现的结果翻译成**节点信号** —— 跳转让边决定，而不是栗子 Match 外传。
///
/// ## 轮次预算：一次唤醒 = 一个池子
///
/// `max_thinking_rounds` 是**整次唤醒**的上限（跨压缩、跨周期累计）。
/// 每个周期的起始轮次 = 已消耗轮次（`BudgetState.total_rounds`），因此：
/// - 前面周期多用了，后面周期的可用量自动变少（无需再乘一个「周期数」）；
/// - 轨迹里的轮次编号连续递增，不再每个周期从 1 重新数；
/// - 场景内部的固定开销（压缩 / 意图 / 收尾总结）各有独立小预算，不从这个池子里扣。
#[derive(Debug)]
pub struct DeliberateNode {
    input: Arc<dyn DeliberateNodeInput>,
    /// 唤醒级用量表（轮次 / token / 时长），跨周期唯一载体
    usage: Arc<Mutex<WakeUsage>>,
}

impl DeliberateNode {
    pub fn new(input: Arc<dyn DeliberateNodeInput>) -> Self {
        Self {
            input,
            usage: WakeUsage::shared(),
        }
    }
}

#[async_trait]
impl ThinkNode for DeliberateNode {
    fn id(&self) -> NodeId {
        NodeId::new("deliberate")
    }

    fn phase(&self) -> PhaseId {
        PhaseId::Deliberate
    }

    fn purpose(&self) -> &str {
        "执行一轮完整思考（工具循环 + 退出策略裁决）"
    }

    fn contract(&self) -> NodeContract {
        NodeContract {
            requires: vec![
                (ContextKey::Prompt, LoadDepth::Full),
                (ContextKey::Tools, LoadDepth::Shallow),
            ],
            reads: vec![
                ContextKey::Prompt,
                ContextKey::Tools,
                ContextKey::Budget,
                ContextKey::Intent,
            ],
            writes: vec![ContextKey::Artifacts, ContextKey::Budget],
        }
    }

    async fn run(&self, bus: &mut ThinkBus) -> Result<NodeOutcome> {
        let input = &self.input;
        let pack = read_bus::<PromptPack>(bus, ContextKey::Prompt)?;
        let tools =
            read_bus::<Vec<crate::models::cortex_types::ToolDescriptor>>(bus, ContextKey::Tools)?;
        let total_rounds = read_budget(bus).total_rounds;
        // 轮次上限直接采用配置值。曾在此问小脑「这条要不要浅答」（wake_gate），判浅答
        // 则压到 1 轮、强度强制 0；但意图识别阶段已产出 direct_answer 直答短路与
        // thinking_intensity_offset 强度分流，再问一次属于重复分流，已删除。
        let max_rounds = input.options().effective_max_rounds();

        // 意图阶段可能被跳过/降级：读不到就按默认空结构处理（偏移 0，即老口径）。
        // 强度由意图识别直接给推荐偏移，主思考链不再额外调用小脑判定。
        let intent = read_bus::<IntentAnalysis>(bus, ContextKey::Intent).unwrap_or_default();
        let thinking_intensity_offset = intent.thinking_intensity_offset;

        crate::log_info!(
            &input.ctx(),
            "legacy_awaken",
            "deliberate node start, agent_id={}, max_rounds={}, total_rounds={}, intent_type={}, confidence={}, intensity_offset={}",
            input.agent().po.id,
            max_rounds,
            total_rounds,
            intent.intent_type,
            intent.confidence,
            thinking_intensity_offset,
        );

        let result = input
            .think(ThinkInput {
                initial_messages: pack.initial_messages,
                tools,
                max_rounds,
                // 跨周期累计：上一周期吃到第几轮，这一周期就从第几轮接着算。
                // 可用量 = max_rounds - total_rounds，由 `run_think_loop` 自行折算。
                start_round: total_rounds,
                thinking_intensity_offset,
                usage: Arc::clone(&self.usage),
                runtime: Some(input.runtime()),
                strength_slot: input.runtime().strength_slot(),
            })
            .await;

        let ExitMapping {
            signal,
            exit,
            content,
            messages,
            rounds,
        } = map_think_result(result?);

        // 轮次以**结果**为权威：后端可能不经过 `run_think_loop`（脚本后端 /
        // 外部执行器），计量表不会增长；token 与时长只有计量表知道，取表值。
        // 三者都取 max，保证单调不倒退。
        let spent = WakeUsage::snapshot(&self.usage);
        let spent = WakeUsage {
            rounds: rounds.max(total_rounds).max(spent.rounds),
            ..spent
        };

        crate::log_info!(
            &input.ctx(),
            "legacy_awaken",
            "deliberate node done, agent_id={}, exit={}, rounds={}, tokens={}, elapsed={}s",
            input.agent().po.id,
            exit,
            spent.rounds,
            spent.tokens,
            spent.elapsed_secs
        );

        bus.insert(
            ContextKey::Budget,
            LoadDepth::Shallow,
            json!({
                "total_rounds": spent.rounds,
                "total_tokens": spent.tokens,
                "elapsed_secs": spent.elapsed_secs,
            }),
        );
        write_artifacts(
            bus,
            &Artifacts {
                exit: exit.to_string(),
                content,
                messages,
            },
        )?;
        Ok(NodeOutcome::new(signal))
    }
}

// ==================== Compact：上下文压缩 ====================

/// 压缩节点：把当前对话压成一条短期记忆
///
/// `ForcedReply` 时压缩产物剥掉摘要标记后**作为回复发给用户**（轮次耗尽退出流程）；
/// `Overflow` 只是内部产物，压完回到 `Prepare` 继续下一轮；`TurnArchive` 是正常结束
/// 后的存档总结。入口类型同时决定 trace 场景（溢出 = compact，其余 = summary）。
#[derive(Debug)]
pub struct CompactNode {
    input: Arc<dyn CompactNodeInput>,
    id: NodeId,
    mode: CompactMode,
}

impl CompactNode {
    /// 溢出压缩：压完回 `Prepare` 重开一轮
    pub fn overflow(input: Arc<dyn CompactNodeInput>) -> Self {
        Self {
            input,
            id: NodeId::new("compact"),
            mode: CompactMode::Overflow,
        }
    }

    /// 轮次耗尽退出：压缩的 Final 文本就是发给用户的内容
    pub fn forced(input: Arc<dyn CompactNodeInput>) -> Self {
        Self {
            input,
            id: NodeId::new("force_compact"),
            mode: CompactMode::ForcedReply,
        }
    }
}

#[async_trait]
impl ThinkNode for CompactNode {
    fn id(&self) -> NodeId {
        self.id.clone()
    }

    fn phase(&self) -> PhaseId {
        PhaseId::Prepare
    }

    fn purpose(&self) -> &str {
        "上下文压缩：把本轮对话沉淀为短期记忆"
    }

    fn contract(&self) -> NodeContract {
        NodeContract {
            requires: Vec::new(),
            reads: vec![ContextKey::Artifacts],
            writes: vec![ContextKey::Artifacts, ContextKey::Business],
        }
    }

    async fn run(&self, bus: &mut ThinkBus) -> Result<NodeOutcome> {
        let input = &self.input;
        crate::log_info!(
            &input.ctx(),
            "legacy_awaken",
            "compact node start, agent_id={}, mode={:?}, scene={}",
            input.agent().po.id,
            self.mode,
            self.mode.scene().as_str()
        );
        let mut artifacts = read_artifacts(bus)?;
        let trace_ids = vec![input.trace_id().to_string()];

        // 压缩 / 总结**豁免取消**（T5 口径，2026-12-27 AMan 修订）：
        // ① 压缩循环本身收不到取消 —— `compact_context` 内部用局部
        //    `AgentThinkRuntime::new`（不注册全局，cancel_thinking 打不到）。
        //    **不得**把它改成注册全局：那会把主循环的取消信号打进压缩循环，
        //    违反「压缩 / 总结不得被取消打断」。
        // ② 主链**不再等它**：把 compact future 交给 `tokio::spawn`，用
        //    `race_cancel` 与取消信号竞争。取消赢 → 主链立即走 `EXIT_CANCELLED`
        //    （consolidate 的 finalize_abort(Cancelled) + 取消提示消息），
        //    压缩在后台继续跑完、产出照常落库。
        // ③ ⚠️ `JoinHandle` 被 drop 只是 detach，**不是 abort** —— 不得调用
        //    `abort()`：abort 会打断压缩 / 总结，同样违反豁免口径。
        let mut cancel_watch = input.think_runtime().cancel_watch();
        let compact_input = CompactInput {
            messages: artifacts.messages.clone(),
            trace_ids: trace_ids.clone(),
            mode: self.mode,
        };
        let bg_input = Arc::clone(&self.input);
        let handle = tokio::spawn(async move { bg_input.compact(compact_input).await });

        let mut pending_slot = None;
        match race_cancel(Some(&mut cancel_watch), handle).await {
            None => {
                // 取消赢：主链立即走 Cancelled 出口；压缩在后台继续（detach，不 abort）。
                // 不 reset progress / 不设 pending_slot —— 本轮不再往下走。
                crate::log_info!(
                    &input.ctx(),
                    "legacy_awaken",
                    "compact node cancelled while compacting: main chain exits now, compaction continues in background, agent_id={}, mode={:?}",
                    input.agent().po.id,
                    self.mode
                );
                artifacts.exit = EXIT_CANCELLED.to_string();
                write_artifacts(bus, &artifacts)?;
                return Ok(NodeOutcome::new(NodeSignal::Yield(
                    SIGNAL_CANCELLED.to_string(),
                )));
            }
            Some(Ok(Ok(outcome))) => {
                if self.mode.with_user_reply() {
                    // 只认 `<user_reply>` 标记：没有标记就兜底，绝不把摘要区块
                    // （内部口吻的「已完成/待办」）当成回复发给用户。
                    artifacts.content =
                        super::super::compaction::extract_user_reply(&outcome.final_text)
                            .unwrap_or_else(|| {
                                "任务因思考轮次耗尽而终止，已执行上下文压缩退出流程。".to_string()
                            });
                    artifacts.exit = EXIT_MAX_ROUNDS.to_string();
                } else {
                    input.progress().reset();
                    pending_slot = Some(super::super::graph_runtime::CompactionSlot {
                        summary: outcome.compacted_summary,
                        memory_id: outcome.compacted_memory_id,
                    });
                }
            }
            Some(Ok(Err(e))) => {
                crate::log_warn!(
                    &input.ctx(),
                    "legacy_awaken",
                    "compaction failed: {:?}, continuing",
                    e
                );
            }
            Some(Err(join_err)) => {
                crate::log_warn!(
                    &input.ctx(),
                    "legacy_awaken",
                    "compaction task join failed: {:?}, continuing",
                    join_err
                );
            }
        }

        if let Some(slot) = pending_slot {
            input.runtime().set_compaction_slot(slot);
            // 压缩产物会改变下一轮的取数结果：让 Business / Prompt 失效重算
            bus.invalidate(ContextKey::Business);
            bus.invalidate(ContextKey::Prompt);
        }
        write_artifacts(bus, &artifacts)?;
        crate::log_info!(
            &input.ctx(),
            "legacy_awaken",
            "compact node done, agent_id={}, with_user_reply={}",
            input.agent().po.id,
            self.mode.with_user_reply()
        );
        Ok(NodeOutcome::new(NodeSignal::Done))
    }
}

/// 取消提示消息：以 Agent→User 普通消息写进消息链（`to_role=User`：只投递，不唤醒）。
///
/// 四段文案：停在哪（阶段 + 轮次）/ 最近一次行动（已跑时长、PID、log 路径）/
/// 本次 in-flight call_id 名下仍在 Running 的进程 / 之后怎么处理。
/// 读 in-flight 行动槽（取消时不清）+ 进程 registry（按 call_id 精确过滤，
/// 不扫全表）。发送失败只记 warn —— 取消本身已经生效，不能因提示失败阻断收尾。
async fn send_cancel_notice(input: &dyn ConsolidateNodeInput, total_rounds: usize) {
    let notice = crate::service::domain::runtime::cancel_notice::notice_from_runtime(
        input.think_runtime(),
        total_rounds,
        common::constants::utils::current_timestamp_ms() as u64,
    );

    let ctx = input.ctx().clone();
    let to_user_id = if !input.message().po.root_user_id.is_empty() {
        input.message().po.root_user_id.clone()
    } else {
        ctx.user_id().cloned().unwrap_or_else(|| ctx.uid())
    };
    if to_user_id.is_empty() {
        crate::log_warn!(
            &ctx,
            "legacy_awaken",
            "cancel notice skipped: no recipient user id (agent={}, message={})",
            input.agent().po.id,
            input.message().po.id
        );
        return;
    }

    // 先绑定 Arc 再取 delivery：直接链式调用会让临时 Arc 在 await 前被 drop。
    let message_domain = crate::service::domain::message::domain();
    let sent = message_domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            crate::service::domain::message::SendToUserCommand {
                from_agent_id: &input.agent().po.id,
                to_user_id: &to_user_id,
                content: &notice,
                project_id: ctx.project_id().map(String::as_str),
                task_id: ctx.task_id().map(String::as_str),
                reply_to_id: Some(input.message().po.id.as_str()),
            },
        )
        .await;
    match sent {
        Ok(message) => crate::log_info!(
            &ctx,
            "legacy_awaken",
            "cancel notice sent: message_id={}",
            message.po.id
        ),
        Err(e) => crate::log_warn!(&ctx, "legacy_awaken", "cancel notice send failed: {:?}", e),
    }
}

// ==================== Consolidate：收尾 ====================

/// 收尾节点：写 Trace / 完成后压缩 / 统计 / 循环完成事件
///
/// 老 `awaken` 的 Step 5~8 全在这里。它是**唯一**知道「这次是怎么结束的」的节点，
/// 凭的是总线上的 `Artifacts.exit` —— 不再靠调用方的 Match 分支区分语义。
#[derive(Debug)]
pub struct ConsolidateNode {
    input: Arc<dyn ConsolidateNodeInput>,
}

impl ConsolidateNode {
    pub fn new(input: Arc<dyn ConsolidateNodeInput>) -> Self {
        Self { input }
    }
}

#[async_trait]
impl ThinkNode for ConsolidateNode {
    fn id(&self) -> NodeId {
        NodeId::new(NODE_CONSOLIDATE)
    }

    fn phase(&self) -> PhaseId {
        PhaseId::Consolidate
    }

    fn purpose(&self) -> &str {
        "收尾：写 Trace、产出已完成后压缩、上报统计"
    }

    fn contract(&self) -> NodeContract {
        NodeContract {
            requires: Vec::new(),
            reads: vec![
                ContextKey::Prompt,
                ContextKey::Artifacts,
                ContextKey::Budget,
                ContextKey::Intent,
            ],
            writes: vec![ContextKey::Artifacts],
        }
    }

    async fn run(&self, bus: &mut ThinkBus) -> Result<NodeOutcome> {
        let input = &self.input;
        let trace_id = input.trace_id().to_string();
        let artifacts = read_artifacts(bus)?;

        // 意图阶段的直答 / 澄清短路（intent --direct|clarify--> poll_exit --> consolidate）
        // 绕过了 deliberate，因而从未创建 Awaken 场景的 `TraceFinishGuard`：
        // 没有 run_think_loop 就没有 close 行。若本轮恰好在下方的 summary_gate 落下
        // 一条 fact 留痕，`(agent, run, awaken)` 分组就只有 fact、没有 close，
        // 查询侧 `merge_same_run` 会把它永久标成半成品，前端一直显示「进行中」。
        // 在这里按 exit 补一行兜底 close（与 guard 同口径：`reason=short_circuit:<exit>`），
        // 仅限这两条短路出口；正常路径已由 persist_trace 写完整 close，不重复写。
        // ⚠️ 影子模式不落任何副作用（含 trace），与整图 shadow 契约保持一致。
        if !input.shadow() && (artifacts.exit == EXIT_DIRECT || artifacts.exit == EXIT_CLARIFY) {
            input
                .trace_sink()
                .close_once(&format!("short_circuit:{}", artifacts.exit));
        }

        crate::log_info!(
            &input.ctx(),
            "legacy_awaken",
            "consolidate node start, agent_id={}, exit={}",
            input.agent().po.id,
            artifacts.exit
        );
        let pack = read_bus::<PromptPack>(bus, ContextKey::Prompt)?;
        let budget = read_budget(bus);
        // 意图分析可能被跳过（外部直调）或降级，读不到就按默认空结构处理
        let intent = read_bus::<IntentAnalysis>(bus, ContextKey::Intent).unwrap_or_default();
        let duration_ms = input.started_at().elapsed().as_millis() as u64;

        let mut artifacts = artifacts;
        if artifacts.exit == EXIT_CANCELLED {
            if !input.shadow() {
                let outcome = input
                    .domain()
                    .finalize_abort(super::super::abort_summary::AbortFinalizeParams {
                        ctx: input.ctx().clone(),
                        agent: input.agent(),
                        trace: input.trace_snapshot(),
                        prompt: &pack.prompt,
                        user_message: input.message().content(),
                        message_id: &input.message().po.id,
                        progress: input.progress(),
                        total_rounds: budget.total_rounds,
                        trace_ids: std::slice::from_ref(&trace_id),
                        kind: super::super::abort_summary::AbortKind::Cancelled,
                        error: None,
                    })
                    .await;
                crate::log_info!(
                    &input.ctx(),
                    "legacy_awaken",
                    "cancelled abort-summary persisted: memory_id={:?}",
                    outcome.memory_id
                );
                let _ = crate::record_event!(
                    input.ctx(),
                    AgentAwakeEvent {
                        agent_id: input.agent().po.id.clone(),
                        project_id: input.ctx().project_id().cloned(),
                        task_id: input.ctx().task_id().cloned(),
                        organization_id: input.ctx().organization_id.clone(),
                        user_id: Some(input.ctx().uid()),
                        message_id: Some(input.message().po.id.clone()),
                        call_count: 1,
                        duration_ms: duration_ms,
                        status: "cancelled".to_string(),
                        exit_reason: EXIT_CANCELLED.to_string(),
                    }
                );
                let _ = crate::pkg::aop::publish(
                    input.ctx(),
                    crate::models::events::AgentLoopEvent::finished(
                        &input.agent().po.id,
                        &trace_id,
                        "awaken",
                        "cancelled",
                        duration_ms,
                        Some(&input.message().po.id),
                    ),
                )
                .await;
                // 取消提示消息：Agent→User 普通消息进消息链（to_role=User：只投递，不唤醒）。
                send_cancel_notice(input.as_ref(), budget.total_rounds).await;
            }
            write_artifacts(bus, &artifacts)?;
            return Ok(NodeOutcome::new(NodeSignal::Done));
        }

        if artifacts.content.is_empty() {
            artifacts.content = "任务因思考轮次耗尽而终止，已执行上下文压缩退出流程。".to_string();
        }

        if !input.shadow() {
            // Trace 快照是克隆：锁内没有任何可 panic 代码，中毒只说明上一任持锁者
            // panic 了，数据本身仍然可信（与迁移前收尾口径一致）。
            let snapshot = {
                let mut trace = input.trace_snapshot();
                trace.input = pack.prompt.clone();
                trace.complete(artifacts.content.clone());
                trace.metadata.insert("scene".into(), "awaken".into());
                trace
                    .metadata
                    .insert("message_id".into(), input.message().po.id.clone());
                trace
                    .metadata
                    .insert("exit_reason".into(), artifacts.exit.clone());
                trace
                    .metadata
                    .insert("rounds_used".into(), budget.total_rounds.to_string());
                if let Some(task_id) = input.ctx().task_id() {
                    trace.metadata.insert("task_id".into(), task_id.clone());
                }
                if let Some(project_id) = input.ctx().project_id() {
                    trace
                        .metadata
                        .insert("project_id".into(), project_id.clone());
                }
                trace
            };
            // ⚠️ 与老 `awaken` 同口径：Trace 落库失败要 `?` 传播。
            // 用 `let _ =` 吞掉会把「工作做完了但没留痕」变成一次**假装成功**的
            // 正常返回 —— 用户拿到了回复，运维却查不到任何 trace。
            input
                .domain()
                .write_thinking_trace(input.ctx().clone(), snapshot)
                .await?;

            // 正常完成后按「实际链路规模」分流记忆：简单轮次原文记账，
            // 有中间过程（多轮 / 多工具 / 大工具结果）或极长问答才交给模型总结
            //
            // ⚠️ 判据不能只看「用户原文 + 最终回复」：原文记账只保留首尾两侧，
            // 长工具链里查到的路径 / ID / 参数 / 报错会整段丢。事实桶由
            // `measure_turn_chain` 从主循环完整 messages 量出，交给 OR 策略组裁决；
            // 以后换「小脑」判断只改策略组，这里不动。
            //
            // ⚠️ 不压缩 ≠ 不写记忆：唤醒时注入的近期对话读的就是短期记忆，
            // 这里不补一条，下一轮追问在历史里就看不到刚才那轮，表现为「聊过就忘」。
            let chain = super::super::compaction::measure_turn_chain(
                &artifacts.messages,
                budget.total_rounds,
                input.message().content(),
                &artifacts.content,
            );
            let compaction_policy =
                super::super::compaction::build_compaction_policy(input.agent());
            let chain_metrics = chain.into_policy_metrics();
            let hits = compaction_policy.evaluate(&chain_metrics);
            let would_compress = !hits.is_empty();
            // 策略执行留痕：命中 / 未命中都发，统计口径与 think_loop 一致。
            // 本节点 async 且无锁，可直接 await 发布；落库由 consumer 负责。
            crate::pkg::aop::publish(
                input.ctx(),
                crate::models::events::PolicyExecEvent::from_policy(
                    compaction_policy.as_ref(),
                    &chain_metrics,
                    hits.first().cloned().unwrap_or_else(|| "none".to_string()),
                    would_compress,
                ),
            )
            .await;
            // 总结门（P3-c / K6）：优先级 = 阈值策略先判、小脑只做减法。
            // 只有「本来要压」且「不是 max_rounds 收尾」时才问小脑 —— 后者已在
            // `CompactNode` / force_compact 压过，再问一次只会多一次调用且无出口。
            // 不问时零调用、零配额、零轨迹（门内的 ⓪ 本地判据与本处的短路同义）。
            let skip_summary = if would_compress && artifacts.exit != EXIT_MAX_ROUNDS {
                summary_gate::maybe_skip(
                    input.ctx(),
                    input.brain_dal(),
                    input.agent().brain.as_ref(),
                    input.message().content(),
                    &input.trace_sink(),
                    would_compress,
                )
                .await
            } else {
                None
            };
            // 唯一翻译点：本节点不得自行翻译判决（故此处不出现 `Some(SkipSummary)`
            // 分支；`apply` 的 `None` 分支逐字节等价于改造前）。
            let should_compress = summary_gate::apply(skip_summary, would_compress);
            crate::log_info!(
                &input.ctx(),
                "legacy_awaken",
                "post-completion compaction decision: should_compress={}, hits={:?}, chain={:?}, condition={}, exit={}, intent_type={}",
                should_compress,
                hits,
                chain,
                compaction_policy.condition_desc(),
                artifacts.exit,
                intent.intent_type
            );

            if !should_compress {
                let quick_memory_id = input
                    .domain()
                    .persist_turn_memory(
                        input.ctx().clone(),
                        &input.agent().po.id,
                        input.message().content(),
                        &artifacts.content,
                        &trace_id,
                        // 原文记账硬上限按模型容量的占比派生（未配置 ⇒ 不裁）
                        super::super::compaction::quick_turn_hard_cap_tokens(
                            super::super::compaction::context_capacity_of(input.agent()),
                        ),
                    )
                    .await;
                crate::log_info!(
                    &input.ctx(),
                    "legacy_awaken",
                    "quick-store turn memory (no compaction dimension hit), exit={}, chain={:?}, quick_memory_id={:?}",
                    artifacts.exit,
                    chain,
                    quick_memory_id
                );
            } else if artifacts.exit != EXIT_MAX_ROUNDS {
                // max_rounds 路径已在 CompactNode / force_compact 压过，不能重复压。
                //
                // 直答 / 澄清没进主循环，`artifacts.messages` 为空：用「用户原文 +
                // 本轮回复」合成最小对话，压缩语义与正常路径一致（压缩指令本身
                // 会要求排除人设/技能/历史等每轮重拼的样板）。
                let messages = if artifacts.messages.is_empty() {
                    vec![
                        ChatMessage::user(input.message().content()),
                        ChatMessage::Assistant {
                            content: Some(artifacts.content.clone()),
                            tool_calls: None,
                        },
                    ]
                } else {
                    artifacts.messages.clone()
                };
                // 归档产出只用于框架写入短期记忆（及留痕），不回填本轮回复，
                // 所以不阻塞 Final 交付：异步执行，失败仅 warn（与反射 archive 同口径）。
                let archive_input = Arc::clone(&self.input);
                let archive_ctx = input.ctx().clone();
                let archive_trace_id = trace_id.clone();
                tokio::spawn(async move {
                    if let Err(e) = archive_input
                        .compact(CompactInput {
                            messages,
                            trace_ids: vec![archive_trace_id],
                            // 正常结束后的存档是「总结本轮工作」，不是上下文溢出压缩
                            mode: CompactMode::TurnArchive,
                        })
                        .await
                    {
                        crate::log_warn!(
                            &archive_ctx,
                            "legacy_awaken",
                            "post-completion compaction failed: {:?}, continuing (non-fatal)",
                            e
                        );
                    }
                });
            }

            let _ = crate::record_event!(
                input.ctx(),
                AgentAwakeEvent {
                    agent_id: input.agent().po.id.clone(),
                    project_id: input.ctx().project_id().cloned(),
                    task_id: input.ctx().task_id().cloned(),
                    organization_id: input.ctx().organization_id.clone(),
                    user_id: Some(input.ctx().uid()),
                    message_id: Some(input.message().po.id.clone()),
                    call_count: 1,
                    duration_ms: duration_ms,
                    status: "success".to_string(),
                    // 与老 `awaken` 同口径：统计标签是小写的 exit reason
                    exit_reason: artifacts.exit.to_lowercase(),
                }
            );
            let _ = crate::pkg::aop::publish(
                input.ctx(),
                crate::models::events::AgentLoopEvent::finished(
                    &input.agent().po.id,
                    &trace_id,
                    "awaken",
                    "success",
                    duration_ms,
                    Some(&input.message().po.id),
                ),
            )
            .await;
        }

        write_artifacts(bus, &artifacts)?;
        Ok(NodeOutcome::new(NodeSignal::Done))
    }
}

#[cfg(test)]
mod image_merge_tests {
    use super::*;

    fn image(id: &str) -> ImagePart {
        ImagePart {
            mime_type: "image/png".to_string(),
            data_base64: id.to_string(),
        }
    }

    #[test]
    fn merges_into_existing_multimodal_and_dedups() {
        let mut messages = vec![
            ChatMessage::system("sys"),
            ChatMessage::user_multimodal("base", vec![image("anchor")]),
            ChatMessage::assistant("intent"),
        ];
        append_injected_images_to_last_user(
            &mut messages,
            &[image("anchor"), image("injected-1"), image("injected-2")],
        );
        match &messages[1] {
            ChatMessage::UserMultimodal { text, images } => {
                assert_eq!(text, "base");
                assert_eq!(
                    images
                        .iter()
                        .map(|i| i.data_base64.as_str())
                        .collect::<Vec<_>>(),
                    vec!["anchor", "injected-1", "injected-2"],
                    "同一张图只注入一次，两条消息的图片合并进同一条多模态消息"
                );
            }
            other => panic!("期望仍是多模态用户消息，实际 {other:?}"),
        }
        assert!(matches!(messages[2], ChatMessage::Assistant { .. }));
    }

    #[test]
    fn upgrades_plain_user_and_caps_at_four_images() {
        let mut messages = vec![ChatMessage::user("补充输入")];
        let six: Vec<ImagePart> = (1..=6).map(|i| image(&format!("img-{i}"))).collect();
        append_injected_images_to_last_user(&mut messages, &six);
        match &messages[0] {
            ChatMessage::UserMultimodal { text, images } => {
                assert_eq!(text, "补充输入");
                assert_eq!(images.len(), 4, "总张数仍受单条 4 张上限约束");
            }
            other => panic!("期望升级为多模态用户消息，实际 {other:?}"),
        }
    }

    #[test]
    fn two_supplement_images_merge_into_one_multimodal_message() {
        // 场景：本批两条各带一张图的补充消息 → 两张图都进同一条 UserMultimodal
        let mut messages = vec![ChatMessage::user("锚点问题")];
        append_injected_images_to_last_user(
            &mut messages,
            &[image("supplement-1"), image("supplement-2")],
        );
        match &messages[0] {
            ChatMessage::UserMultimodal { images, .. } => {
                assert_eq!(images.len(), 2, "两张补充图都进同一条多模态消息");
            }
            other => panic!("期望升级为多模态用户消息，实际 {other:?}"),
        }
    }

    #[test]
    fn dedups_within_new_images_by_base64() {
        // 两条不同附件 ID 指向同一张图（同 base64）时只注入一次
        let mut messages = vec![ChatMessage::user("补充输入")];
        append_injected_images_to_last_user(
            &mut messages,
            &[image("same"), image("same"), image("other")],
        );
        match &messages[0] {
            ChatMessage::UserMultimodal { images, .. } => {
                assert_eq!(images.len(), 2, "同 base64 的重复图只保留一张");
            }
            other => panic!("期望升级为多模态用户消息，实际 {other:?}"),
        }
    }
}

#[cfg(test)]
mod supplement_knowledge_tests {
    use super::*;

    #[test]
    fn empty_hits_produce_no_message() {
        let pack = super::super::context::RetrievalPack::default();
        assert!(
            supplement_knowledge_message(&pack).is_none(),
            "首轮 retrieve 短路写空 pack ⇒ 不追加消息，与旧行为逐字节一致"
        );
    }

    #[test]
    fn hits_become_one_assistant_message_with_all_lines() {
        let pack = super::super::context::RetrievalPack {
            knowledge_hits: vec![
                "[知识] 项目X 方案A 已定稿（node_id=kn_1）".to_string(),
                "[索引] 另一条摘要（node_id=kn_2）".to_string(),
            ],
            ..Default::default()
        };
        let msg = supplement_knowledge_message(&pack).expect("非空命中必须产出消息");
        let ChatMessage::Assistant {
            content: Some(text),
            ..
        } = msg
        else {
            panic!("补查知识必须是 assistant 消息，实际 {msg:?}");
        };
        assert!(text.contains("【补查知识】"));
        assert!(text.contains("query_memory(ids=[...])"));
        assert!(text.contains("项目X 方案A"));
        assert!(text.contains("另一条摘要"));
        assert_eq!(text.matches("- [").count(), 2, "每条命中一行，不丢条目");
    }
}
