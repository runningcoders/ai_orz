//! 上下文压缩流程
//!
//! `compact_context` 是 `RuntimeDomainImpl` 的私有辅助方法，
//! 不属于 `RuntimeAwakening` trait（只在 awaken 内部调用）。
//!
//! # 设计要点：复用主循环上下文
//!
//! 压缩**不重新拼装 Prompt**，而是直接复用主循环已有的完整 `messages` 数组，
//! 仅在尾部追加一条「压缩指令」伪 User 消息。三个好处：
//!
//! 1. **命中 prefix caching**：追加前的前缀与上一次模型调用完全一致，
//!    provider 侧（Anthropic / OpenAI / DeepSeek 等）可直接复用缓存，
//!    省去重新拼装 System（人设+技能）与通用上下文（画像/工作空间）的开销。
//! 2. **信息零损失**：模型看到的就是完整原始对话，不是被按条截断过的二手摘要。
//! 3. **【当前消息】天然在上下文里**：无需再单独传「本轮用户原始消息」区块。
//!
//! 触发时机：
//! - 主循环上下文溢出（`ContextOverflow`）→ 压缩后 `continue` 重建循环
//! - 思考轮次耗尽（`MaxRoundsExceeded`）→ 压缩产出作为给用户回复
//! - 正常完成（`Final`）→ 按链路规模分流：简单轮次原文记账，复杂轮次压缩落盘短期记忆
//!
//! # 与 sleep_and_settle 的边界
//!
//! 压缩**不是**睡觉：目标是「本次对话 → 一条短期记忆」，不查知识图谱、不建关系、
//! 不改记忆状态；也**完全不操作 Agent 运行时状态**（不像 sleep_and_settle 会
//! set_resting / set_idle），因为压缩发生在 awaken 主循环内部，Agent 必须保持 Busy。

use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult};
use crate::models::events::AgentLoopEvent;
use crate::models::memory::{MemoryCreateParams, MemoryTrace, ShortTermMemoryIndexPo};
use crate::pkg::request_context::RequestContext;
use crate::service::domain::runtime::{RuntimeCompaction, RuntimeDomain, RuntimeDomainImpl};
use common::enums::{MemoryRole, MemoryStatus, ThinkingScene};
use common::error::Result;
use std::sync::Arc;

use super::awakening::build_scene_tool_descriptors;
use crate::pkg::text_budget;
use crate::pkg::tokens::{estimate_tokens, truncate_to_tokens};

/// 压缩场景的思考轮次上限（**溢出回环 / 正常收尾存档**用）
///
/// 压缩只需调用一次 `save_short_term_memory` 再输出 Final，给 3 轮足够容错
/// （工具参数写错时模型还有自纠机会）；同时它挡在用户等待的关键路径上，不宜给大预算。
///
/// ⚠️ 「轮次耗尽后的收尾回复」走的是另一份预算（Agent 的 `summary_max_rounds`），
/// 不消费本常量 —— 那条路径是唯一一次向用户交付结果的机会，允许配得更宽。
pub(crate) const COMPACT_MAX_ROUNDS: usize = 3;

/// 压缩场景允许递归调用的工具白名单守卫
///
/// 处于沉淀/压缩流程中时，模型再调 `settle_memory` 属于自我递归，
/// 直接跳过执行并回一条提示，避免「压缩里再触发一次完整沉淀」的雪崩。
#[allow(dead_code)] // T1 待定死代码：图引擎下线残留，T2 对照后定（见 task_report 清单）
pub(crate) const RECURSIVE_SETTLE_TOOL: &str = "settle_memory";

/// 短期记忆写入工具（沉淀场景禁止调用）
///
/// 待沉淀队列是本轮沉淀的**输入**：沉淀期间再写一条，框架刚把本批标记 Settled，
/// 回环的 `prepare` 又会立刻取到新写的这条 → 队列永远排不空，直到打满
/// `MAX_SETTLE_BATCHES` 并把整轮沉淀判失败重投（实测一次夜间沉淀因此跑了
/// 520 轮模型调用、耗时 2.5 小时）。压缩场景**不拦**：它的产出本来就是一条
/// 短期记忆。
pub(crate) const SHORT_TERM_WRITE_TOOL: &str = "save_short_term_memory";

/// 框架落库时给压缩记忆打的标签（便于后续识别/统计这类记忆）
const COMPACTION_TAG: &str = "compaction";

/// 框架轻量落档时打的标签（跳过 LLM 压缩的那部分轮次）
const QUICK_TURN_TAG: &str = "quick_turn";

/// 压缩 / 总结的入口类型：同时决定 trace 场景与是否产出用户回复
///
/// 把两个维度绑在一起，避免调用方拼出「总结场景却要用户回复字段」这种不一致组合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactMode {
    /// 上下文溢出：压缩后回 `Prepare` 继续主循环
    Overflow,
    /// 正常结束后的存档：总结本轮工作，不产出用户回复
    TurnArchive,
    /// 轮次耗尽的收尾：总结本轮工作，并把结果作为用户回复
    ForcedReply,
}

impl CompactMode {
    /// 对应的思考场景（轨迹 / AOP 统计口径）
    pub fn scene(self) -> ThinkingScene {
        match self {
            CompactMode::Overflow => ThinkingScene::Compact,
            // 正常结束与轮次耗尽都是「总结」，只有溢出才是「压缩」
            CompactMode::TurnArchive | CompactMode::ForcedReply => ThinkingScene::Summary,
        }
    }

    /// 是否把产物剥出 `<user_reply>` 作为回复发用户
    pub fn with_user_reply(self) -> bool {
        matches!(self, CompactMode::ForcedReply)
    }
}

// 轻量落档写入时的硬上限（兜底，不是分流阈值）不再是固定字符数：
// 它是 `text_budget::share::QUICK_TURN_HARD_CAP_BP`（模型容量的 0.6%）派生的
// token 预算，见 [`quick_turn_hard_cap_tokens`]。分流由策略引擎按链路规模决定
// （见 [`build_compaction_policy`]），这里只兜「单条原文别长期占着后续 prompt」。

/// 从 Agent 取模型上下文容量（**唯一入口**）
///
/// 只是把 `think_loop::context_overflow_threshold` 领到本模块：凡「按容量占比算
/// 预算」的消费点都经这里取数，不许各自 `agent.brain...` 拼一遍取值链。
pub(crate) fn context_capacity_of(agent: &Agent) -> Option<u64> {
    super::awakening::context_overflow_threshold(agent)
}

/// 原文记账的 token 硬上限（容量未配置 ⇒ `None` ＝ 不裁）
///
/// 与链路判据 [`compaction_chain_min_tool_tokens`] **同源同值**：两者问的是同一个量
/// ——「原文记账装不下多少」——各算一遍必然漂移，所以只留一条派生。
pub(crate) fn quick_turn_hard_cap_tokens(capacity: Option<u64>) -> Option<usize> {
    text_budget::tokens_of(capacity, text_budget::share::QUICK_TURN_HARD_CAP_BP)
}

/// 链路复杂度判据的三个阈值（任一命中即值得用 LLM 总结）
///
/// 与 `[agent].compaction_threshold_tokens` 分工：后者只看「用户原文 + 最终回复」
/// 的文本规模，是极端长问答的兜底；这里看本轮**真正产生过的中间过程**。
/// 原文记账（`quick_turn`）只保留首尾两侧，中间过程装不下才需要模型提炼。
///
/// 常量定义在业务侧而不新增配置项：它们描述的是「quick_turn 装不下多少信息」，
/// 属于实现语义，不需要按 Agent 调（YAGNI，避免牵动 DTO / 前端 / seed）。
///
/// - 轮次 >= 3：多轮推理意味着中间有查证 / 修正，首尾两侧装不下
/// - 工具调用 >= 2：单工具直查通常一条结果就能靠原文记账覆盖，
///   两次以上基本都有跨工具拼接的结论
/// - 工具结果 token >= [`compaction_chain_min_tool_tokens`]：原文记账会截断，必须提炼
pub(crate) const COMPACTION_CHAIN_MIN_ROUNDS: u64 = 3;
pub(crate) const COMPACTION_CHAIN_MIN_TOOL_CALLS: u64 = 2;

/// 「工具结果大到原文记账装不下」的阈值（token）
///
/// 与 [`quick_turn_hard_cap_tokens`] 同一个派生量：判据比的是「这批工具结果放不进
/// 原文记账的账本」，账本多大由同一个份额决定。**量纲必须是 token**：字符口径下
/// 同样 1200 字，中文是 1200 token、英文只有 300 token，英文侧永远撞不到阈值——
/// 判据会说反话（明明装不下却判「装得下」）。
///
/// 容量未配置 ⇒ `0`＝该维度禁用（不猜兜底值；另两个维度仍然生效）。
pub(crate) fn compaction_chain_min_tool_tokens(capacity: Option<u64>) -> u64 {
    quick_turn_hard_cap_tokens(capacity).unwrap_or(0) as u64
}

/// 估算「用户消息 + 助手回复」的合计 token 数（首尾两侧文本规模）
///
/// ⚠️ 只是分流的一个**兜底维度**，不能单独代表「这轮该不该总结」：
/// 长工具链 + 短回复在这里看起来很轻，中间过程却全是该留存的信息。
pub(crate) fn estimate_turn_tokens(user_message: &str, reply: &str) -> usize {
    estimate_tokens(user_message.trim()) + estimate_tokens(reply.trim())
}

/// 一次唤醒收尾时的「链路规模」事实桶，喂给记忆分流策略组
///
/// 键名与 `builtin.compaction.script` 的输入字段一一对应。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TurnChainMetrics {
    /// 用户原文 + 最终回复的估算 token（首尾两侧文本规模）
    pub turn_tokens: u64,
    /// 本次唤醒累计思考轮次（跨压缩周期，取 `BudgetState.total_rounds`）
    pub rounds_used: u64,
    /// 本轮工具调用次数
    pub tool_calls: u64,
    /// 本轮工具结果合计 token（判据口径；与 prompt 侧同一套估算）
    pub tool_result_tokens: u64,
}

impl TurnChainMetrics {
    /// 摊平成策略引擎的 Metrics
    pub fn into_policy_metrics(self) -> crate::pkg::policy::Metrics {
        crate::pkg::policy::Metrics::new()
            .with("turn_tokens", self.turn_tokens)
            .with("rounds_used", self.rounds_used)
            .with("tool_calls", self.tool_calls)
            .with("tool_result_tokens", self.tool_result_tokens)
    }
}

/// 从主循环完整对话里量出「这一轮到底干了多少活」
///
/// ⚠️ 只统计 `ChatMessage::Tool`（工具结果）与 `Assistant.tool_calls`：
/// System 人设 / 技能、User 里的画像 / 项目 / 工作空间等**每轮都会重拼**的
/// 样板内容不能计入 —— 它们在压缩指令里被明确排除，一旦计入会让每一轮
/// 都超阈值，摘要反而全是冗余。
pub(crate) fn measure_turn_chain(
    messages: &[ChatMessage],
    rounds_used: usize,
    user_message: &str,
    reply: &str,
) -> TurnChainMetrics {
    let mut assistant_calls = 0u64;
    let mut tool_results = 0u64;
    let mut tool_result_tokens = 0u64;
    for msg in messages {
        match msg {
            ChatMessage::Assistant {
                tool_calls: Some(calls),
                ..
            } => assistant_calls += calls.len() as u64,
            ChatMessage::Tool { content, .. } => {
                tool_results += 1;
                // 与 prompt 侧同一套估算：判据比的是「放不放得下」，不是字符数
                tool_result_tokens += estimate_tokens(content) as u64;
            }
            _ => {}
        }
    }
    TurnChainMetrics {
        turn_tokens: estimate_turn_tokens(user_message, reply) as u64,
        rounds_used: rounds_used as u64,
        // 两种口径取大：一次 Assistant 可能带多个 tool_calls，
        // 也可能脚本后端只回填了 Tool 结果而没回填 Assistant
        tool_calls: assistant_calls.max(tool_results),
        tool_result_tokens,
    }
}

/// 分流脚本缺失时的兜底：宁可走 LLM 压缩，也不静默丢弃本轮工作。
fn fallback_program() -> Arc<crate::pkg::reflex::script::ScriptProgram> {
    static PROGRAM: std::sync::OnceLock<Arc<crate::pkg::reflex::script::ScriptProgram>> =
        std::sync::OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            Arc::new(
                crate::pkg::reflex::script::ScriptProgram::compile(
                    r#"fn evaluate(f) { "compaction_fallback" }"#,
                )
                .expect("内置 fallback 压缩脚本必须可编译"),
            )
        })
        .clone()
}

/// 按给定文本阈值构造分流策略（纯函数，便于单测）
///
/// 判定逻辑在策略配置中心的 `builtin.compaction.script` 里：文本规模兜底 +
/// 链路复杂度，脚本返回命中的策略 id 数组。Rust 只负责喂事实与阈值。
pub(crate) fn compaction_policy_for(
    threshold_tokens: u64,
    min_tool_tokens: u64,
) -> Arc<dyn crate::pkg::policy::Policy> {
    use crate::pkg::policy::Facts;
    use crate::pkg::policy::script::ScriptPolicy;
    use crate::pkg::policy::script_registry;

    let program = script_registry::get(crate::pkg::policy::builtin_scripts::COMPACTION_SCRIPT_NAME)
        .unwrap_or_else(fallback_program);
    let mut init_facts = Facts::new();
    init_facts.insert(
        "cfg.threshold_tokens".to_string(),
        serde_json::json!(threshold_tokens),
    );
    init_facts.insert(
        "cfg.chain_min_rounds".to_string(),
        serde_json::json!(COMPACTION_CHAIN_MIN_ROUNDS),
    );
    init_facts.insert(
        "cfg.chain_min_tool_calls".to_string(),
        serde_json::json!(COMPACTION_CHAIN_MIN_TOOL_CALLS),
    );
    init_facts.insert(
        "cfg.min_tool_tokens".to_string(),
        serde_json::json!(min_tool_tokens),
    );
    Arc::new(ScriptPolicy::new(
        "compaction.script",
        "记忆分流（脚本）",
        format!(
            "turn_tokens >= {threshold_tokens} 或 轮次 >= {COMPACTION_CHAIN_MIN_ROUNDS} 或 工具调用 >= {COMPACTION_CHAIN_MIN_TOOL_CALLS} 或 工具结果 token >= {min_tool_tokens}"
        ),
        program,
        init_facts,
    ))
}

/// 构造记忆分流策略组（命中 = 本轮值得走 LLM 压缩）
pub(crate) fn build_compaction_policy(agent: &Agent) -> Arc<dyn crate::pkg::policy::Policy> {
    // 文本维度不允许「完全不启用」：配置误填成 0 时（策略引擎里 0 = 未启用）
    // 至少按 1 处理；链路维度本身不依赖配置，不会退化成全部原文记账。
    let threshold = super::types::config_resolve::compaction_threshold_tokens(agent).max(1);
    // 容量取全仓唯一入口（推荐值 > max × 60% > 未配置）
    let capacity = super::awakening::context_overflow_threshold(agent);
    compaction_policy_for(threshold as u64, compaction_chain_min_tool_tokens(capacity))
}

/// 轻量落档的摘要文本（纯函数，便于单测）
///
/// 保留「用户说了什么 + 助手回了什么」的原始对照即可：它是下一轮唤醒
/// 注入【历史对话】时的可见内容，丢掉任何一侧都会让上下文断片。
/// 两侧全空返回 `None`（没有可记的东西，不写空记忆）。
///
/// 阈值内的短对话**保留全文**（"直接记下来"要名副其实）；只有超过硬上限的
/// 极长内容（仅直答/澄清可能触发）才两侧均分截断兜底。
fn build_quick_turn_summary(
    user_message: &str,
    reply: &str,
    hard_cap: Option<usize>,
) -> Option<String> {
    let user = user_message.trim();
    let reply = reply.trim();
    if user.is_empty() && reply.is_empty() {
        return None;
    }

    // 预算未配置 ⇒ 不裁（不猜兜底值）；配置了才按 token 均分两侧截断
    let total = estimate_tokens(user) + estimate_tokens(reply);
    let (user, reply) = match hard_cap {
        Some(cap) if total > cap => {
            let half = cap / 2;
            (
                truncate_to_tokens(user, half, TRUNCATION_SUFFIX),
                truncate_to_tokens(reply, cap - half, TRUNCATION_SUFFIX),
            )
        }
        _ => (user.to_string(), reply.to_string()),
    };

    Some(if reply.is_empty() {
        format!("用户：{user}")
    } else {
        format!("用户：{user}\n助手：{reply}")
    })
}

/// 轻量落档两侧截断时追加的省略标注
const TRUNCATION_SUFFIX: &str = "…";

/// 压缩摘要的起止标记
///
/// 压缩产出由**框架**落库（不交给模型调工具），因此要求模型把摘要包在标记里，
/// 框架从 Final 文本中解析。选这种朴素标记而非 JSON：压缩轮可能已被截断，
/// 结构化输出一旦不完整就整体解析失败，标记法至少能保住开头到结尾之间的内容。
const SUMMARY_OPEN: &str = "<compacted_summary>";
const SUMMARY_CLOSE: &str = "</compacted_summary>";

/// 「给用户的一句话」的起止标记（仅轮次耗尽场景）
///
/// 与摘要区块**物理分离**：摘要永不发给用户，回复只认这个标记。
/// 这样即使模型漏打摘要标记，也不可能把内部摘要当回复泄漏出去。
const USER_REPLY_OPEN: &str = "<user_reply>";
const USER_REPLY_CLOSE: &str = "</user_reply>";

/// 构造压缩指令（作为伪 User 消息追加到现有对话尾部）
///
/// 只要求模型**输出**摘要，不要求它调用任何工具 —— 落库由框架统一完成，
/// 这样 trace_ids / tags 由框架填写（保证正确），也杜绝「模型没调工具导致工作丢失」。
///
/// `with_user_reply` 为 true 时（轮次耗尽场景），额外要求模型在摘要之后
/// 再用一句话向用户说明进展，该文本会作为 `raw_output` 发给用户。
pub(crate) fn compact_instruction(with_user_reply: bool) -> String {
    let mut s = String::new();
    s.push_str("【上下文压缩任务】\n\n");
    s.push_str(
        "你的上下文已接近上限，需要把**本次对话**压缩成一份摘要，以便你在后续轮次中接着工作。\n\n",
    );

    s.push_str("## 压缩范围（**严格遵守**）\n\n");
    s.push_str("**只压缩「真正干的活儿」**：从【当前消息】开始的用户诉求，以及此后产生的全部\n");
    s.push_str("对话与工具调用过程 —— 即 Assistant 消息与工具结果：做了什么、查到了什么、\n");
    s.push_str("结论是什么、还有什么没做完。\n\n");
    s.push_str("**绝对不要压缩以下内容**（它们每轮都会由框架重新拼接注入，写进记忆纯属冗余）：\n");
    s.push_str("- System 区块：你的**人设 / 灵魂 / 技能方法论 / 回复规则指引**\n");
    s.push_str("- User 区块里的**通用上下文**：【用户画像】、【项目上下文】、【任务上下文】、\n");
    s.push_str("  【工作空间与路径约定】、【思考 Trace ID】\n");
    s.push_str("- 【前序消息】与【相关记忆（摘要）】里的既有条目\n");
    s.push_str("- 任何与**当前这一轮工作**无关的固定说明文字\n\n");
    s.push_str("判断标准很简单：**如果这段内容下一轮还会原样出现，就不要压缩它。**\n\n");

    s.push_str("## 你要做的\n\n");
    s.push_str("**直接输出摘要即可，不要调用任何工具** —— 保存由框架在收到你的输出后统一完成，\n");
    s.push_str("你不需要也不应该自己去写记忆。\n\n");
    s.push_str(&format!(
        "请把摘要放在 `{}` 与 `{}` 之间：\n\n",
        SUMMARY_OPEN, SUMMARY_CLOSE
    ));
    s.push_str(SUMMARY_OPEN);
    s.push('\n');
    s.push_str("已完成的工作 / 查到的关键事实 / 得出的结论 / 还没做完的待办\n");
    s.push_str(SUMMARY_CLOSE);
    s.push_str("\n\n");
    s.push_str("摘要要求：\n");
    s.push_str("- 提炼，不要流水账；保留后续接着做所必需的具体信息（文件路径、ID、参数、报错）\n");
    s.push_str("- 只写**这一轮**的事，历史记忆不必复述\n");

    if with_user_reply {
        s.push_str(&format!(
            "\n摘要区块**之外**，再用 `{}` 与 `{}` 包住**一句话**，告诉用户：\
             你进行到了哪一步、为什么停在这里。\n\
             这份文本会**直接发送给用户**（摘要区块不会）；没有这个标记就等于没有回复。\n",
            USER_REPLY_OPEN, USER_REPLY_CLOSE
        ));
        s.push_str(USER_REPLY_OPEN);
        s.push('\n');
        s.push_str("进行到了哪一步、为什么停在这里（一句话）\n");
        s.push_str(USER_REPLY_CLOSE);
        s.push('\n');
    } else {
        s.push_str("\n除摘要外不要输出其它内容。\n");
    }
    s
}

/// 从压缩 Final 中提取「给用户的一句话」
///
/// **只认显式标记**：摘要区块与回复区块物理分离，杜绝「模型漏打摘要标记时，
/// 整段内部摘要被当成回复发给用户」——那是最坏情况（用户收到的是
/// 「已完成的工作 / 还没做完的待办」这种内部口吻）。
///
/// 没有 `<user_reply>` 标记返回 `None`，调用方用兜底文案：宁可少说一句，
/// 也不把内部产物泄漏到用户侧。
pub(crate) fn extract_user_reply(final_text: &str) -> Option<String> {
    let start = final_text.find(USER_REPLY_OPEN)? + USER_REPLY_OPEN.len();
    let rest = &final_text[start..];
    let end = rest.find(USER_REPLY_CLOSE).unwrap_or(rest.len());
    let reply = rest[..end].trim();
    if reply.is_empty() {
        return None;
    }
    Some(reply.to_string())
}

/// 从压缩循环的 Final 文本里解析出压缩摘要
///
/// 找不到标记时返回 None —— 说明模型没按格式输出，调用方应据此降级
/// （此时本轮工作会丢失，必须告警）。
pub(crate) fn parse_compacted_summary(final_text: &str) -> Option<String> {
    let start = final_text.find(SUMMARY_OPEN)? + SUMMARY_OPEN.len();
    let rest = &final_text[start..];
    let end = rest.find(SUMMARY_CLOSE).unwrap_or(rest.len());
    let summary = rest[..end].trim();
    if summary.is_empty() {
        return None;
    }
    Some(summary.to_string())
}

/// 压缩流程的产出
#[allow(dead_code)] // T1 待定死代码：图引擎下线残留，T2 对照后定（见 task_report 清单）
pub(crate) struct CompactOutcome {
    /// 压缩循环最后输出的 Final 文本（轮次耗尽场景作为给用户的回复）
    pub final_text: String,
    /// 压缩出的内容，同时已由框架写入短期记忆
    ///
    /// None 表示模型没按标记格式输出，本轮工作未能留存（已记 warn）。
    /// 调用方（awaken）在 None 时应按「没有压缩结果」处理。
    pub compacted_summary: Option<String>,
    /// 框架落库那条压缩记忆的 id
    ///
    /// 下一轮组装「更早的记忆」参考块时要**排除它**：它的内容已经在
    /// 【上一轮工作压缩结果】里了，再放进参考块就是重复占用预算。
    pub compacted_memory_id: Option<String>,
}

impl RuntimeDomainImpl {
    /// 由框架把压缩摘要写入短期记忆
    ///
    /// 与交给模型调 `save_short_term_memory` 的区别：
    /// - `trace_ids` / `tags` 由框架填写，**保证正确**（模型经常漏填）
    /// - 只要解析到摘要就一定会落库，不存在「模型没调工具导致工作丢失」
    ///
    /// 失败只记 warn：压缩流程本身不因落库失败而中断，
    /// 下一轮仍会拿到 `compacted_summary`（只是记忆库里没有这条）。
    pub(crate) async fn persist_compacted_memory(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        summary: &str,
        trace_ids: &[String],
        parent_trace_id: &str,
    ) -> Option<String> {
        self.insert_short_term(
            ctx,
            agent_id,
            summary,
            &[COMPACTION_TAG],
            trace_ids,
            parent_trace_id,
        )
        .await
    }

    /// 轻量落档：不调模型，把本轮问答机械写进短期记忆
    ///
    /// 直答 / 澄清 / 闲聊路径跳过了 LLM 压缩，但**不能跳过记忆写入**：
    /// 唤醒时注入的「近期对话」读的就是短期记忆（`get_recent_context`）——
    /// 这里不留一条，下一轮追问在历史里看不到刚才那轮，表现为「聊过就忘」。
    ///
    /// 质量刻意低于压缩摘要（原文截断、不做归纳）：它只负责「别丢上下文」，
    /// 真正的经验沉淀仍由休息沉淀与显式 `save_short_term_memory` 负责。
    ///
    /// 返回落库的 memory_id；内容全空或落库失败返回 `None`（不阻断收尾）。
    pub(crate) async fn persist_turn_memory(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        user_message: &str,
        reply: &str,
        trace_id: &str,
        hard_cap: Option<usize>,
    ) -> Option<String> {
        let summary = build_quick_turn_summary(user_message, reply, hard_cap)?;
        self.insert_short_term(
            ctx,
            agent_id,
            &summary,
            &[QUICK_TURN_TAG],
            &[trace_id.to_string()],
            trace_id,
        )
        .await
    }

    /// 短期记忆索引的统一落库口径（压缩摘要与轻量落档共用）
    ///
    /// `trace_ids` / `tags` 由框架填写而非模型：模型经常漏填，交给它就等于
    /// 放弃可追溯性。落库失败只记 warn，不阻断调用方后续流程。
    async fn insert_short_term(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        summary: &str,
        tags: &[&str],
        trace_ids: &[String],
        parent_trace_id: &str,
    ) -> Option<String> {
        let now = common::constants::utils::current_timestamp_ms();
        let memory_id = common::new_id!(ShortTerm);
        let index = ShortTermMemoryIndexPo {
            id: memory_id.clone(),
            agent_id: agent_id.to_string(),
            task_id: ctx.task_id().cloned(),
            role: "assistant".to_string(),
            summary: summary.to_string(),
            tags: serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string()),
            trace_ids: serde_json::to_string(trace_ids).unwrap_or_else(|_| "[]".to_string()),
            status: MemoryStatus::Active,
            created_at: now,
            updated_at: now,
        };

        match self
            .memory()
            .create(ctx.clone(), MemoryCreateParams::CreateShortTerm(index))
            .await
        {
            Ok(_) => Some(memory_id),
            Err(e) => {
                crate::log_warn!(
                    &ctx,
                    "compact",
                    parent_trace_id = %parent_trace_id,
                    error = ?e,
                    "框架写入短期记忆失败"
                );
                None
            }
        }
    }

    /// 上下文总结 / 压缩：把当前工作对话压缩为一条短期记忆
    ///
    /// 三处入口共用同一套「追加指令 + 复用主循环上下文」的执行方式，入口类型由
    /// [`CompactMode`] 区分：
    /// - 上下文溢出 → [`CompactMode::Overflow`]（场景 `compact`，压完继续）
    /// - 正常结束后的存档 → [`CompactMode::TurnArchive`]（场景 `summary`）
    /// - 轮次耗尽的收尾回复 → [`CompactMode::ForcedReply`]（场景 `summary`，并产出用户回复）
    ///
    /// # 与 sleep_and_settle 的差异
    /// - 复用 `work_messages` 全量上下文（追加指令而非重建），命中 prefix caching
    /// - **不操作 Agent 运行时状态**（不 set_resting / set_busy / set_idle）
    /// - 轮次预算是**场景级**的，不从唤醒总轮次里扣：
    ///   溢出回环 → [`COMPACT_MAX_ROUNDS`]；轮次耗尽的收尾回复（`with_user_reply`）
    ///   → Agent 的 `summary_max_rounds`（至少 1 轮）
    ///
    /// # 产物去向
    /// - 摘要由**框架**写入短期记忆（trace_ids / tags 由框架填写，不依赖模型）
    /// - 同一份摘要通过 [`CompactOutcome::compacted_summary`] 返回，
    ///   供 awaken 主循环直接注入下一轮，不再依赖重新查询历史记忆
    ///
    /// # 返回
    /// [`CompactOutcome`]。压缩失败不向上抛错 —— 它不该阻断主流程，调用方按需降级。
    ///
    /// 不接收 `brain`：压缩循环内部与 run_think_loop 一致地从 `agent.brain` 解析。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn compact_context(
        &self,
        ctx: RequestContext,
        work_messages: &[ChatMessage],
        agent: &Agent,
        parent_trace_id: &str,
        trace_ids: &[String],
        mode: CompactMode,
        _strength_slot: &super::thinking_strength::StrengthSlot,
    ) -> Result<CompactOutcome> {
        // 场景与回复形态都由入口类型决定，避免拼出不一致的组合
        let scene = mode.scene();
        let with_user_reply = mode.with_user_reply();
        let start_time = std::time::Instant::now();

        // 场景内轮次预算：压缩是「一次总结调用」，不再走多轮思考环；
        // 轮次耗尽收尾回复同样只跑一次模型调用（只产出正文，不执行工具）。

        // 1. 构造场景 trace（不写 Agent 状态，仅用于审计追溯）
        //    log_id 用场景前缀，压缩与总结在记忆轨迹里也能一眼区分
        let mut trace = MemoryTrace::new(
            agent.po.id.clone(),
            format!("{}-{}", scene.as_str(), parent_trace_id),
            ctx.uid(),
            ctx.organization_id.clone().unwrap_or_default(),
            MemoryRole::System,
            String::new(),
            ctx.task_id().cloned(),
        );
        let trace_id = trace.id.clone();

        // 2. 复用主循环完整上下文 + 追加压缩指令
        //
        // 关键：只 push，不重建。push 之前的前缀与上一次模型调用逐字节一致，
        // 因此 provider 侧 prefix caching 可直接命中。
        let mut messages = work_messages.to_vec();
        let instruction = compact_instruction(with_user_reply);
        messages.push(ChatMessage::user(&instruction));
        trace.input = instruction.clone();

        // 3. 发布循环启动事件
        let _ = crate::pkg::aop::publish(
            &ctx,
            AgentLoopEvent::started(&agent.po.id, &trace_id, scene.as_str(), None),
        )
        .await;

        // 4. 执行一次总结调用（单次模型调用，不经多轮工具环）
        //
        // 工具描述符必须与主循环（Awaken）逐字节一致：provider 的 prefix cache
        // 从 tools 段开始匹配，裁剪 schema 会让整段前缀失配。
        // ⚠️ 压缩 / 总结豁免取消：这里用独立未取消令牌，`cancel_thinking` 打不到它。
        let tool_descriptors = build_scene_tool_descriptors(agent, ThinkingScene::Awaken);
        let thinking_intensity = agent.brain.as_ref().and_then(|brain| {
            brain
                .model_provider()
                .and_then(|po| po.thinking_intensity())
                .map(|_| {
                    super::thinking_strength::strength_fallback(
                        super::thinking_strength::strength_base(brain),
                        scene.thinking_intensity_offset(),
                        0,
                    )
                })
        });
        let output = match agent.brain.clone() {
            Some(brain_entity) => {
                let channel = Arc::new(super::soma_business::BrainDalChannel::new(
                    self.brain_dal_handle(),
                    brain_entity,
                ));
                let brain = super::soma_business::NeuralBrain::new(channel);
                let run =
                    super::soma::SomaRun::new(agent.po.id.clone(), scene.as_str(), ctx.clone())
                        .with_run_id(trace_id.clone());
                let request = super::soma_business::ThinkRequest {
                    messages,
                    tools: tool_descriptors,
                    options: ModelCallOptions { thinking_intensity },
                };
                match super::soma_business::ThinkBrain::stream(
                    &brain,
                    &run,
                    request,
                    &|_| {},
                    super::soma::CancelToken::new(),
                )
                .await
                {
                    Ok(ThinkResult::Final { content, .. }) => content,
                    Ok(_) => {
                        crate::log_warn!(&ctx, "compact", "compact call did not reach Final");
                        String::new()
                    }
                    Err(e) => {
                        crate::log_warn!(&ctx, "compact", "compact call failed: {:?}", e);
                        String::new()
                    }
                }
            }
            None => {
                crate::log_warn!(&ctx, "compact", "agent brain not assembled");
                String::new()
            }
        };
        let compacted_summary = if output.is_empty() {
            None
        } else {
            parse_compacted_summary(&output)
        };

        // 5.5 由框架落库：trace_ids / tags 我们填，保证可追溯且不会漏写。
        //
        // 交给模型调工具时，它完全可能不调或填错参数，那份工作就静默丢了；
        // 框架主动写则不存在这个问题。
        let compacted_memory_id = if let Some(summary) = &compacted_summary {
            self.persist_compacted_memory(
                ctx.clone(),
                &agent.po.id,
                summary,
                trace_ids,
                parent_trace_id,
            )
            .await
        } else {
            // 模型没按格式输出 = 本轮工作丢失（轮次会被丢弃且无内容补上），必须告警
            crate::log_warn!(
                &ctx,
                "compact",
                "compaction produced no {}{} block; the compacted work will be lost",
                SUMMARY_OPEN,
                SUMMARY_CLOSE
            );
            None
        };

        // 6. 写 Trace
        trace.output = Some(output.clone());
        let _ = self
            .memory()
            .write_thinking_trace(ctx.clone(), trace)
            .await
            .map_err(|e| {
                crate::log_warn!(&ctx, "compact", "write compact trace failed: {:?}", e);
                e
            });

        let _ = crate::pkg::aop::publish(
            &ctx,
            AgentLoopEvent::finished(
                &agent.po.id,
                &trace_id,
                scene.as_str(),
                "success",
                start_time.elapsed().as_millis() as u64,
                None,
            ),
        )
        .await;

        Ok(CompactOutcome {
            final_text: output,
            compacted_summary,
            compacted_memory_id,
        })
    }
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;

#[async_trait::async_trait]
impl RuntimeCompaction for RuntimeDomainImpl {
    async fn compact_context(
        &self,
        ctx: RequestContext,
        work_messages: &[ChatMessage],
        agent: &Agent,
        parent_trace_id: &str,
        trace_ids: &[String],
        mode: CompactMode,
        strength_slot: &super::thinking_strength::StrengthSlot,
    ) -> Result<CompactOutcome> {
        RuntimeDomainImpl::compact_context(
            self,
            ctx,
            work_messages,
            agent,
            parent_trace_id,
            trace_ids,
            mode,
            strength_slot,
        )
        .await
    }
}
