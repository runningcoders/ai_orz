//! 意图分析（Phase 1）
//!
//! `analyze_input_intent_inner` 是两阶段唤醒的 Phase 1 核心实现，
//! 跑一轮 IntentAnalyze 小循环产出结构化意图理解结果，**不执行任何业务动作**。
//!
//! JSON 解析函数（`parse_intent_analysis_json` 等）提供 6 级降级策略，
//! 尽量从 Agent 自由文本输出中提取结构化 IntentAnalysis。
//!
//! 取消语义（T5）：用户在意图循环产出 Final 之前取消 → 返回
//! `IntentOutcome::Cancelled`（**不是 Err**）——「取消不是失败」，不得被调用方
//! 当作意图失败降级吞掉。

use super::types::ThinkLoopParams;
use crate::models::agent::Agent;
use crate::models::cortex_types::ChatMessage;
use crate::models::message::Message;
use crate::models::skill::SkillPo;
use crate::pkg::request_context::RequestContext;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::RuntimeIntent;
use common::enums::ThinkingScene;
use common::error::{Result, err};

use super::awakening::{
    PromptBaseInput, build_scene_tool_descriptors, fetch_message_business_blocks, fill_prompt_base,
    init_think_runtime,
};
use super::types::config_resolve;
use super::types::{IntentAnalysis, ThinkingOptions};

pub(crate) struct IntentPhaseInput<'a> {
    /// 增量修订入参：上次完整结论 + 新增输入（首次识别为 `None`）
    pub revision: Option<&'a super::inbox::IntentRevision>,
    /// Phase 1 初始消息快照回写槽（由正式装配读取作为请求前缀）
    pub seed: Option<&'a std::sync::Mutex<Option<Vec<ChatMessage>>>>,
    /// 本唤醒已吸收消息携带的附件引用，合并进锚点视觉输入（首次识别为空）
    pub extra_attachment_ids: &'a [String],
    /// 强度判定槽（仅回意图重入时由 awaken 图传入）
    ///
    /// 回意图 = 新轮次：槽里的 `carried` 是上一轮 deliberate 的判定值，审题阶段
    /// 用 `max(carried, base)`，不重新判小脑。首轮意图没有上一轮，传 `None`，
    /// 退回配置基准。
    pub strength: Option<&'a super::thinking_strength::StrengthSlot>,
}

/// 意图分析的两种终局：产出结论，或用户在产出 Final 之前取消
///
/// 取消**不是失败**：不能编码成 `Err(Internal)` —— 那会被 intent_node 当「意图失败」
/// 降级成空 `IntentAnalysis` 继续走图（取消被吞、还顺手清掉上一轮的终态判断）。
/// 用独立枚举把「取消」这条通道与「失败」（Err）分开。
#[derive(Debug, Clone)]
pub(crate) enum IntentOutcome {
    /// 正常结论（含空输入本地短路）
    Analysis(IntentAnalysis),
    /// 用户在意图循环产出 Final 之前取消（ThinkLoopResult::Cancelled）
    Cancelled { total_rounds: usize },
}

/// 零信息量输入的意图结论：**不拆词、不检索、不进大脑**，只给 Phase 2 留一句
/// 自主检索提示。空输入没有可用检索词，`mark_unanalyzed` 让后续阶段知道本轮没有
/// 预取知识，避免静默空跑。
fn empty_input_analysis() -> IntentAnalysis {
    let mut analysis = IntentAnalysis::default();
    analysis.mark_unanalyzed();
    analysis
}

impl RuntimeDomainImpl {
    /// analyze_input_intent 的核心实现（由 trait 方法委托，外层负责 stats 包裹）
    ///
    /// 流程：构造 IntentAnalyze 场景 → 读短期记忆 → 过滤技能 → 拼 Prompt →
    /// think loop（轮次上限 = `[agent].intent_analyze_max_rounds`，见
    /// `common/config/ai_orz.toml`）→ 解析 IntentAnalysis JSON
    pub(crate) async fn analyze_input_intent_inner(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &ThinkingOptions,
        trace_id: &str,
        extra: IntentPhaseInput<'_>,
    ) -> Result<IntentOutcome> {
        // 0. 零信息量本地短路（零调用、零配额）：意图分析本身是大脑的一次完整 think
        //    loop，空输入不值得为它付一次大脑调用。这里只做形态判空，不做语义价值判断
        //    ——「值不值得做意图分析」曾由小脑门（intent_gate）裁决，但意图识别阶段已经
        //    产出 direct_answer / thinking_intensity_offset / 检索裁剪，前置再问一次小脑
        //    属于重复分流，已删除。
        if message.content().trim().is_empty() {
            return Ok(IntentOutcome::Analysis(empty_input_analysis()));
        }

        // 1. 强制构造出 IntentAnalyze 场景专用 options（覆盖 scene）
        let mut analyze_opts = options.clone();
        analyze_opts.scene = ThinkingScene::IntentAnalyze;

        // 2. 全量技能 + 业务块：与正式装配同一来源，保证 base 逐字节一致。
        //    前序消息先取，供下方语义召回拼接检索词（指代型消息靠它补上下文）。
        let skills: Vec<SkillPo> = agent.skills().iter().map(|s| s.po.clone()).collect();
        let blocks = fetch_message_business_blocks(
            &ctx,
            &agent.po.id,
            message,
            extra.extra_attachment_ids,
            config_resolve::prior_messages_limit(agent),
        )
        .await;

        // 3. 按当前消息 + 前序消息语义召回少量短期记忆摘要（替代整块【历史对话】索引）
        //    ⚠️ 同一次唤醒链内 Phase 1 快照与 Phase 2 重建必须取同一份召回结果：
        //    Local Agent 的 seed 路径直接复用 Phase 1 初始消息，不再重算。
        let memory_recall = self
            .recall_message_memories(
                ctx.clone(),
                &agent.po.id,
                message,
                &blocks.prior.items,
                config_resolve::memory_recall_top_k(agent),
            )
            .await;

        // 4. 唯一 base 装配（System + 公共上下文 + 历史 + 消息链 + 资源/视觉 + 当前消息）
        let mut builder = self.prompt_builder(agent);
        fill_prompt_base(
            builder.as_mut(),
            PromptBaseInput {
                ctx: &ctx,
                agent,
                message,
                options: &analyze_opts,
                trace_id,
                memory_recall: &memory_recall,
                prior_messages: &blocks.prior,
                skills: &skills,
                compacted: None,
                past_memories: &[],
                resource_lines: &blocks.resource_lines,
                vision_parts: &blocks.vision_parts,
            },
        )
        .await;

        // 增量修订：上次结论 + 新增输入追加在 base 尾部（不插入 base 中间）
        if let Some(revision) = extra.revision {
            builder.intent_revision(&revision.previous, &revision.inputs);
        }

        // 5. 初始消息 = base + 意图指令尾插；把同一份快照交给 Phase 2 作为请求前缀
        let initial_messages = builder.build_intent_analyze_initial_messages();
        if let Some(seed) = extra.seed
            && let Ok(mut slot) = seed.lock()
        {
            *slot = Some(initial_messages.clone());
        }

        // 6. Agent Brain 由 run_think_loop 内部解析（调用方需已通过 wake_agent_brain 装配）

        // 7. 工具描述符与正式阶段完全一致（全量）；允许集合改在 run_dispatch 调用时拦截
        let tool_descriptors = build_scene_tool_descriptors(agent, ThinkingScene::Awaken);

        // 8. 运行 think loop（轮次由配置决定，保证多步检索后有足够轮次输出 Final JSON）
        // IntentAnalyze 是 awaken 的 Phase 1 子流程，但同样是一个完整的 think_loop，
        // 需要独立的 think_runtime（覆盖 awaken 的，awaken 循环中会重新设置）
        let think_runtime = init_think_runtime(agent, trace_id);
        let mut params = ThinkLoopParams::new(
            ctx.clone(),
            agent,
            ThinkingScene::IntentAnalyze,
            trace_id,
            initial_messages,
            &tool_descriptors,
        )
        .with_brain_dal(self.brain_dal_handle())
        .with_rounds(config_resolve::intent_analyze_max_rounds(agent), 0)
        .with_monitoring(&think_runtime);
        // 回意图重入：带上强度槽，让 IntentAnalyze 场景读 carried 算 max(carried, base)。
        // 首轮没有槽（lifecycle/intent.rs 传 None），退回配置基准。
        if let Some(slot) = extra.strength {
            params = params.with_strength_slot(slot);
        }
        let think_result = self.run_think_loop(params).await?;

        // 9. 取最终回答文本
        let final_text = match think_result {
            super::types::ThinkLoopResult::Final { content, .. } => content,
            super::types::ThinkLoopResult::ContextOverflow { .. } => {
                return Err(err!(
                    Internal,
                    "analyze_input_intent context overflow (unexpected for 2-round limit)"
                ));
            }
            super::types::ThinkLoopResult::MaxRoundsExceeded { .. } => {
                return Err(err!(
                    Internal,
                    "analyze_input_intent max rounds exceeded without Final (Agent failed to output JSON)"
                ));
            }
            super::types::ThinkLoopResult::Cancelled { total_rounds, .. } => {
                // 取消不是失败（不得 Err，否则 intent_node 会把取消当意图失败降级吞掉）：
                // 走 IntentOutcome::Cancelled 通道，由调用方按「取消」收尾
                return Ok(IntentOutcome::Cancelled { total_rounds });
            }
        };

        // 10. 解析 IntentAnalysis JSON（6 级降级，全部失败则返回 Err，由调用方降级）
        //     retrieved_context 完全由大脑在本阶段检索后精选产出：系统不再机械追加
        //     用户认知种子，Phase 2 也不再二次宽召回覆盖它。
        parse_intent_analysis_json(&final_text).map(IntentOutcome::Analysis)
    }
}

// ==================== IntentAnalysis JSON 解析（6 级降级）====================

/// 从 Agent Final 文本中按 5 级降级策略尽量提取并解析 IntentAnalysis JSON
///
/// # 降级策略
/// 1. 整段文本直接 JSON 反序列化
/// 2. 手动查找 ```json ... ``` 或 ``` ... ``` 代码块，提取内容再解析
/// 3. 查找 INTENT_ANALYSIS_START/END 锚点标记之间的内容
/// 4. 平衡括号法：从第一个 { 开始找到匹配的顶层 }，提取中间内容再解析
///    (含字段类型宽容修复：confidence 字符串→数字、缺省字段 Default)
/// 5. 取第一个 { 与最后一个 } 之间的子串尝试解析
/// 6. 全部失败 → 返回 Err（错误信息含文本前缀，便于调试日志）
pub fn parse_intent_analysis_json(text: &str) -> Result<IntentAnalysis> {
    let text = text.trim();
    if text.is_empty() {
        return Err(err!(Internal, "parse_intent_analysis_json: empty text"));
    }

    // ===== Level 1: 整段文本直接解析 =====
    if let Ok(ia) = serde_json::from_str::<IntentAnalysis>(text) {
        return Ok(ia);
    }

    // ===== Level 2: 手动查找 ```json ... ``` 或 ``` ... ``` 代码块 =====
    let mut cursor = text;
    while let Some(start) = cursor.find("```") {
        let after_first = &cursor[start + 3..];
        // 跳过可选的 "json" 标识符 + 空白
        let after_lang = if let Some(rest) = after_first.strip_prefix("json") {
            rest.trim_start_matches([' ', '\n', '\r', '\t'])
        } else {
            after_first.trim_start_matches([' ', '\n', '\r', '\t'])
        };
        if let Some(end) = after_lang.find("```") {
            let inner = after_lang[..end].trim();
            if !inner.is_empty() {
                if let Ok(ia) = serde_json::from_str::<IntentAnalysis>(inner) {
                    return Ok(ia);
                }
                // 如果直接 IntentAnalysis 失败，可能是锚点包裹或字段类型问题，
                // 进入宽容解析流程
                if let Some(ia) = try_lenient_parse(inner) {
                    return Ok(ia);
                }
            }
            // 继续在剩余文本中寻找下一组 ```
            cursor = &after_lang[end.saturating_add(3)..];
            continue;
        }
        break;
    }

    // ===== Level 3: 查找 INTENT_ANALYSIS_START/END 锚点之间的内容 =====
    if let Some(start_marker) = text.find("--- INTENT_ANALYSIS_START ---") {
        let after_start = &text[start_marker + "--- INTENT_ANALYSIS_START ---".len()..];
        if let Some(end_marker) = after_start.find("--- INTENT_ANALYSIS_END ---") {
            let inner = after_start[..end_marker].trim();
            if !inner.is_empty() {
                if let Ok(ia) = serde_json::from_str::<IntentAnalysis>(inner) {
                    return Ok(ia);
                }
                if let Some(ia) = try_lenient_parse(inner) {
                    return Ok(ia);
                }
            }
        }
    }

    // ===== Level 4: 平衡括号法提取第一个完整 JSON 对象 =====
    if let Some(json_obj) = extract_first_json_object(text) {
        if let Ok(ia) = serde_json::from_str::<IntentAnalysis>(json_obj) {
            return Ok(ia);
        }
        if let Some(ia) = try_lenient_parse(json_obj) {
            return Ok(ia);
        }
    }

    // ===== Level 5: 取第一个 { 到最后一个 } 之间的子串 =====
    let first_brace = text.find('{');
    let last_brace = text.rfind('}');
    if let (Some(first), Some(last)) = (first_brace, last_brace)
        && first < last
    {
        let inner = &text[first..=last];
        if let Ok(ia) = serde_json::from_str::<IntentAnalysis>(inner) {
            return Ok(ia);
        }
        if let Some(ia) = try_lenient_parse(inner) {
            return Ok(ia);
        }
    }

    // ===== Level 6 (全部失败): 返回 Err 含文本前缀便于调试 =====
    let preview: String = text.chars().take(120).collect();
    Err(err!(
        Internal,
        "parse_intent_analysis_json: all strategies failed. Text prefix: {}",
        preview
    ))
}

/// 宽容解析：先 parse 成 serde_json::Value，再手动按字段提取并做类型宽容转换
/// （解决 Agent 偶发把 confidence 写成字符串、数组里混非字符串等问题）
fn try_lenient_parse(s: &str) -> Option<IntentAnalysis> {
    use serde_json::Value;

    let val: Value = serde_json::from_str(s).ok()?;
    let intent_type = val
        .get("intent_type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let confidence = val
        .get("confidence")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
        .unwrap_or(0.0) as f32;
    let extract_str_arr = |key: &str| -> Vec<String> {
        val.get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| match x {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        Value::Bool(b) => Some(b.to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let key_terms = extract_str_arr("key_terms");
    let resolutions = extract_str_arr("resolutions");
    let retrieved_context = extract_str_arr("retrieved_context");
    let related_skills = extract_str_arr("related_skills");
    let need_clarification = extract_str_arr("need_clarification");
    let direct_answer = val
        .get("direct_answer")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let summary = val
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // 思考强度推荐偏移：数字或数字字符串都接，缺省 / 非法值按 0（与基准相当）
    let thinking_intensity_offset = val
        .get("thinking_intensity_offset")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_f64().map(|f| f.round() as i64))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0) as i32;

    // 至少要有 intent_type / summary / 直答答复任一非空，才算解析出有效结果
    if intent_type.is_empty() && summary.is_empty() && direct_answer.is_empty() {
        return None;
    }

    Some(IntentAnalysis {
        intent_type,
        confidence,
        key_terms,
        resolutions,
        retrieved_context,
        related_skills,
        need_clarification,
        direct_answer,
        thinking_intensity_offset,
        summary,
    })
}

/// 简易括号匹配：从字符串中找到第一个顶层的 { ... } 完整 JSON 对象
///
/// 支持字符串内部出现大括号的情况：遇到未转义的双引号进入字符串模式，
/// 字符串内部的 {} 不计入括号计数。
pub fn extract_first_json_object(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut depth = 0;
            let start = i;
            let mut in_string = false;
            let mut escape = false;
            while i < bytes.len() {
                let b = bytes[i];
                if escape {
                    escape = false;
                    i += 1;
                    continue;
                }
                if b == b'\\' {
                    escape = true;
                    i += 1;
                    continue;
                }
                if b == b'"' {
                    in_string = !in_string;
                    i += 1;
                    continue;
                }
                if !in_string {
                    if b == b'{' {
                        depth += 1;
                    } else if b == b'}' {
                        depth -= 1;
                        if depth == 0 {
                            let end = i + 1;
                            return Some(&s[start..end]);
                        }
                    }
                }
                i += 1;
            }
            return None;
        }
        i += 1;
    }
    None
}

#[async_trait::async_trait]
impl RuntimeIntent for RuntimeDomainImpl {
    async fn analyze_input_intent_inner(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &ThinkingOptions,
        trace_id: &str,
        extra: IntentPhaseInput<'_>,
    ) -> Result<IntentOutcome> {
        RuntimeDomainImpl::analyze_input_intent_inner(
            self, ctx, agent, message, options, trace_id, extra,
        )
        .await
    }
}
