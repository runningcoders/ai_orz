//! 小脑决策点的上下文组织器（续令第 1 点 · 笔④）
//!
//! # 为什么有它
//! 小脑决策点（`summary_gate` / `chain_reply` 等）此前各自逐字重写同一段
//! state 装配：`Metrics::new().with("agent_id",…).with("agent_name",…)
//! .with("last_user_message",…)`。同类上下文重复拼装只是表层问题；真正的缺口是
//! `Brain.memories` 明明挂在结构上，却没有一个场景带上它 —— 要判「这是不是多步任务
//! 的中间句」「会不会聊过就忘」，却看不到任何上文。
//!
//! # 形态（仿 prompt builder，但不抽公共容器）
//! 一组消费型区块构造器 + 单一 [`ContextBundle::render`] 出口：
//! - 通用层（本模块）只做「收集 + 渲染」，**不认识任何 scene**；
//! - scene 特化留在各场景侧（决定「要哪几块」）；
//! - 用不上的块直接不 push（等价于 prompt builder 里「用不上的区块走默认空实现」）。
//!
//! 不抽公共容器：prompt builder 绑死大脑域实体类型且产出 `ChatMessage[]`，本模块
//! 只产 `DecisionRequest.state` 里的一个字符串，两者共享的只有四条判据（单一装配点
//! / 只追加不改写 / 确定性排序 / 空块跳过），不是代码。
//!
//! # 边界（不要越界）
//! 本模块**只碰 `DecisionRequest.state`，不碰问题与选项**：`QuestionSpec`
//! （qid / instructions / options / levels）仍归各场景与形态类。往这里塞 options
//! 会把「选项只放关键 id + 摘要」那条改造的范围吃掉。
//!
//! # state 形态
//! 出口经 [`STATE_KEY`] 落成 `{"context": "<分块正文>"}`：`collect_state` 一行不改，
//! DAL 与协议零改动（`CerebellumRequest.state` 本就是 `Value`，wire format doc 明写
//! 允许字符串 / 对象 / 数组）。
//!
//! # 两层预算（AMan 2026-11-11 口径：超推荐不收口，硬顶才收口）
//! - **推荐上下文长度**＝裁剪基准（软目标）：内容超了就按比例裁，**不判失败、
//!   不降级、不拦截**，请求照常发出（[`ContextBundle::render_within`] 的产物
//!   仍是合法分块正文）；
//! - **最大上下文长度**＝唯一硬顶：只有连它都装不下才收口，且本次预算永不越过它
//!   （[`context_capacity`] 用 `min(推荐, 最大)` 夹住）。
//!
//! 两层的分工必须写死在取值入口，不许各调用点自己判：配置里推荐值大于最大长度时
//! 按最大长度封顶（那不是「超过推荐」，是真超限 —— provider 会直接拒请求）。
//!
//! # 容量自截（已裁定：组织器自截，DAL 一行不动）
//! 曾经的 `dal/brain.rs::shrink_state_to_capacity` 只认 `last_user_message` 键（已删除，
//! 因为 7 个接入场景全部改用 `context` 单键后它永久空转），state 改成
//! `context` 单键后那条兜底不再命中 —— 这属**已发生的等价性缺口**，不是可选优化。
//! 处置已裁定为「组织器自截」：[`ContextBundle::render_within`] 按模型容量从尾部
//! 整块砍（标注省略块数 N），必要时对末块正文截尾，**保证不出现无 body 的裸
//! `## 标题`**。不改 dal 侧的两条理由：块边界（`## 标题` + 正文）是本模块的输出格式，
//! dal 侧要知道它就得硬编码 domain 约定，而 `dal` → `domain` 是反向依赖；且 dal 那个
//! 兜底点是 13 个 scene 共用的，改它要评估全部场景、回滚面也更大。

use crate::models::brain::Brain;
use crate::models::memory::{Memory, MemoryPo};

use crate::pkg::tokens::truncate_to_tokens;

/// state 里承载分块正文的键名
///
/// 单出口：所有接入场景都经 [`STATE_KEY`] 落到 state，不得各写字符串字面量。
pub(crate) const STATE_KEY: &str = "context";

// # 输入预算的比例分账（**唯一事实源**）
//
// AMan 2026-11-11 口径：「这一部分数据占几成，那一部分几成，只要最终不超过
// 最大长度就可以」。故各块占比集中在本节，消费方只做「占比 × 预算」的乘法，
// **不得再各自拍固定 token 数**。唯一硬顶 = 各块之和 ≤ [`share::BASIS`]（100%）。

/// 小脑一次判据的输入预算分账（basis points；1 bp = 0.01%）
///
/// 取值的来源是**现状实测反推**，不是新拍：@输入 4000 token 时
/// `FRAME_BP` ⇒ 500（= 原 `FRAME_OVERHEAD_RESERVE`）、
/// `PENDING_REPLY_BP` ⇒ 600（= 原 `PENDING_REPLY_TOKEN_CAP`）、
/// `BODY_BP` ⇒ 2900（= 原 `4000 − 500 − 600`）——三项逐位复现改造前实值。
pub(crate) mod share {
    /// 判据骨架：instructions + options + 题面 + 协议包装
    pub(crate) const FRAME_BP: u32 = 1_250; // 12.5%
    /// 待发消息（本条默认准备发送的正文）
    pub(crate) const PENDING_REPLY_BP: u32 = 1_500; // 15%
    /// 正文池（链内消息 / state 正文）
    pub(crate) const BODY_BP: u32 = 7_250; // 72.5%

    /// 单条摘要片段（历史对话 / 检索候选 / 索引行）的正文份额
    ///
    /// **块内派生，不进 [`TOTAL_BP`]**：它切的是各块正文里的一行，不是独立预算池
    /// ——算进总和会把「同一块数据分几段写」重复计费。@输入 4000 ⇒ 160 token，
    /// 与改造前「160 字符」（CJK 最坏情况）逐位一致。
    pub(crate) const SNIPPET_BP: u32 = 400; // 4%

    /// 渠道入站判定：助手身份（名称 / 职责 / 能力 / 灵魂设定，10%）
    pub(crate) const INBOUND_AGENT_PROFILE_BP: u32 = 1_000;
    /// 渠道入站判定：群聊历史池（26%）
    pub(crate) const INBOUND_HISTORY_BP: u32 = 2_600;
    /// 渠道入站判定：正文检索到的相关记忆（13%）
    pub(crate) const INBOUND_SEARCHED_MEMORY_BP: u32 = 1_300;
    /// 渠道入站判定：Agent 最近短期记忆（13%）
    pub(crate) const INBOUND_RECENT_MEMORY_BP: u32 = 1_300;
    /// 渠道入站判定：本次消息（10%）
    pub(crate) const INBOUND_CURRENT_BP: u32 = 1_000;
    /// 渠道入站判定的上下文总和（必须 ≤ 正文池 `BODY_BP`）
    pub(crate) const INBOUND_TOTAL_BP: u32 = INBOUND_AGENT_PROFILE_BP
        + INBOUND_HISTORY_BP
        + INBOUND_SEARCHED_MEMORY_BP
        + INBOUND_RECENT_MEMORY_BP
        + INBOUND_CURRENT_BP;

    // Reflex 小脑请求：局面与关键上下文由脚本自己给（`ask`），框架只拼通用部分。
    /// Reflex 战术手册（活判据，按模型容量给足）
    pub(crate) const REFLEX_MANUAL_BP: u32 = 2_000;

    /// 基准：10_000 bp = 100%
    pub(crate) const BASIS: u32 = 10_000;
    /// 占比总和（自校验锚点，见 [`validate_share_sum`]）
    pub(crate) const TOTAL_BP: u32 = FRAME_BP + PENDING_REPLY_BP + BODY_BP;
}

// 入站判定 / Reflex 判据都是正文池的**子分配**，不得越过 `BODY_BP`
// （否则会挤占判据骨架）
const _: () = assert!(share::INBOUND_TOTAL_BP <= share::BODY_BP);

// 骨架预留不再有绝对上限：AMan 2026-11-11 终裁删掉 500。骨架 = 输入 × `share::FRAME_BP`
// 纯比例 —— 输入大时随容量线性增长（比例分账的本意就是「不超过最大长度即可」，
// 不该再叠一层与容量无关的固定封顶）。历史定标（实测骨架 ≈412）只用于确认
// `FRAME_BP` = 12.5% 在标准容量下与旧值逐位一致，不再作为写死的上界。

// 正文预算不再有「最小可判 token 数」这个绝对值：AMan 2026-11-11 终裁删掉 100。
// 判据换成结构性的「预算 == 0 ⇒ 不截」，`render_within` 与 `chain_reply` 各自
// 用同一句 `== 0` 判断（零魔法值）。

/// 待发消息占正文池的份额分母（最多 1/4）
const PENDING_SHARE_DIVISOR: usize = 4;

/// 占比之和校验：> 100% 即超限（**唯一硬顶**，不允许静默超限）
pub(crate) fn validate_share_sum(total_bp: u32) -> Result<(), String> {
    if total_bp > share::BASIS {
        return Err(format!(
            "cerebellum budget shares exceed the hard ceiling: {total_bp} bp > {} bp",
            share::BASIS
        ));
    }
    Ok(())
}

/// 按占比切分预算（1 bp = 0.01%，向下取整）
pub(crate) fn bp_of(input_budget: usize, bp: u32) -> usize {
    input_budget.saturating_mul(bp as usize) / share::BASIS as usize
}

/// 骨架预留 = 输入 × `FRAME_BP`（纯比例，无绝对上限）
pub(crate) fn frame_tokens(input_budget: usize) -> usize {
    debug_assert!(validate_share_sum(share::TOTAL_BP).is_ok());
    bp_of(input_budget, share::FRAME_BP)
}

/// 正文池 = 输入 − 骨架（不足归零，不下溢）
pub(crate) fn body_budget_tokens(input_budget: usize) -> usize {
    input_budget.saturating_sub(frame_tokens(input_budget))
}

/// 待发消息预算 = min(输入 × `PENDING_REPLY_BP`, 正文池 / 4)
///
/// 同一池分账（**不新增预算池**）：上限按输入的比例、再被正文池的四分之一夹住，
/// 小容量下自然收敛到 1/4，不会把链内证据挤掉。
pub(crate) fn pending_reply_tokens(input_budget: usize, body_budget: usize) -> usize {
    bp_of(input_budget, share::PENDING_REPLY_BP).min(body_budget / PENDING_SHARE_DIVISOR)
}

/// 一个上下文区块：标题 + 正文
pub(crate) struct ContextSection {
    title: &'static str,
    body: String,
}

/// 上下文集合：只追加、不改写，按注册序渲染
#[derive(Default)]
pub(crate) struct ContextBundle {
    sections: Vec<ContextSection>,
}

impl ContextBundle {
    /// 空集合
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 会话身份块（调用方从 `Brain` 取实际取值传入）
    pub(crate) fn with_identity(mut self, agent_id: &str, agent_name: &str) -> Self {
        // 逐字段判空：两个都空 = 没拿到身份 ⇒ 整块不 push（不留 `agent_name: ` 空占位）
        let mut lines = Vec::new();
        if !agent_id.trim().is_empty() {
            lines.push(format!("agent_id: {agent_id}"));
        }
        if !agent_name.trim().is_empty() {
            lines.push(format!("agent_name: {agent_name}"));
        }
        self.push("会话身份", lines.join("\n"));
        self
    }

    /// 当前场景块（让模型知道自己在判哪个决策点）
    pub(crate) fn with_scene(mut self, scene: &str) -> Self {
        self.push("当前场景", scene.to_string());
        self
    }

    /// 最近若干条历史块（尾部 N 条、时间正序保留；一条都取不到就整块不 push）
    ///
    /// `snippet_tokens` = 单条摘要的 token 预算（见 [`snippet_budget`]）；
    /// `None` ⇒ 不截断（模型容量未配置时不猜预算，与 `input_token_budget(None)`
    /// 的「容量未配不裁」同口径）。
    pub(crate) fn with_recent_dialogue(
        mut self,
        memories: &[Memory],
        limit: usize,
        snippet_tokens: Option<usize>,
    ) -> Self {
        let start = memories.len().saturating_sub(limit);
        let mut lines = Vec::new();
        for memory in &memories[start..] {
            let line = dialogue_line(memory, snippet_tokens);
            if !line.is_empty() {
                lines.push(format!("- {line}"));
            }
        }
        self.push("最近对话", lines.join("\n"));
        self
    }

    /// 追加一个区块
    ///
    /// 正文 `trim()` 后为空则**整块跳过**：绝不产出「标题 + 空 body」——
    /// 空标题对模型是噪音，对排查是误导（看起来带了上下文，其实什么都没带）。
    pub(crate) fn push(&mut self, title: &'static str, body: String) {
        if body.trim().is_empty() {
            return;
        }
        self.sections.push(ContextSection { title, body });
    }

    /// 唯一出口：按注册序渲染成 `## <标题>` 分块正文
    ///
    /// 注册序即渲染序（`Vec` 而非 `HashMap`）：同一组输入必然逐字节同输出，
    /// 前缀稳定性可被断言，也不给「两次调用得出不同上下文」留口子。
    pub(crate) fn render(&self) -> String {
        self.sections
            .iter()
            .map(|section| format!("## {}\n{}", section.title, section.body))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// 小脑模型容量（**两层夹逼后的本次预算**＝`min(软目标, 硬顶)`）
///
/// - 软目标未配置 ⇒ `None`（不裁，既有口径不变）；
/// - 硬顶未配置 ⇒ 直接用软目标；
/// - 软目标 > 硬顶（配置写反 / 推荐值虚高）⇒ 按硬顶封顶：越过最大长度的请求会被
///   provider 直接拒，那才是真超限。
///
/// 取值链收敛到 [`ModelProviderConfig::context_capacity_tokens`]（唯一实现），
/// 本函数只负责「从 Brain 上取」。
pub(crate) fn context_capacity(brain: &Brain) -> Option<u64> {
    brain
        .cerebellum
        .as_ref()
        .and_then(|po| po.context_capacity_tokens())
}

/// 单条摘要片段的 token 预算 = 输入预算 × `bp`（容量未配 ⇒ `None` ＝ 不截断）
///
/// `.max(1)` 是 `usize` 的最小非零值，属**结构性下限**而不是拍出来的整数：占比在
/// 极小容量下会向下取整成 0，而「0 token 的片段」等于有内容但看不见，与「不裁」
/// 自相矛盾。
pub(crate) fn snippet_budget(brain: &Brain, bp: u32) -> Option<usize> {
    context_capacity(brain).map(|capacity| {
        let input_budget = usize::try_from(capacity).unwrap_or(usize::MAX);
        bp_of(input_budget, bp).max(1)
    })
}

/// 历史对话单条摘要的 token 预算（四个摘要消费者共用同一条 `SNIPPET_BP`）
pub(crate) fn dialogue_snippet_tokens(brain: &Brain) -> Option<usize> {
    snippet_budget(brain, share::SNIPPET_BP)
}

/// 一条历史记忆压成一行摘要
///
/// `Brain.memories` 在唤醒链路里装的是短期记忆；取不到正文的形态直接返回空串
/// （由调用方按「空则跳过」处理，不塞占位符）。
fn dialogue_line(memory: &Memory, snippet_tokens: Option<usize>) -> String {
    if let MemoryPo::ShortTerm(short_term) = &memory.po {
        let body = short_term.summary.trim();
        return match snippet_tokens {
            Some(budget) => truncate_to_tokens(body, budget, ""),
            None => body.to_string(),
        };
    }
    String::new()
}
#[cfg(test)]
#[path = "cerebellum_context_budget_share_tests.rs"]
mod budget_share_tests;
#[cfg(test)]
#[path = "cerebellum_context_tests.rs"]
mod tests;
