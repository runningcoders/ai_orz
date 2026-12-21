//! 意图分析结果（跨层共享的纯数据）
//!
//! 由 `RuntimeAwakening::analyze_input_intent()` 产出，需要被三个方向消费：
//! - 大脑 prompt 组装（`dal/agent/builder`）渲染【输入理解结果】区块；
//! - 外部入站适配器（飞书 / WS / HTTP 回调）路由消息前的预分析；
//! - 运行时图本身：`direct_answer` 非空时从 `intent` 直连 `consolidate`。
//!
//! ## 为什么在 models 而不是 runtime
//!
//! 它没有任何运行时行为依赖（既不含 DAL，也不含图上下文），但 `PromptBuilder`
//! 的签名要吃它 —— `PromptBuilder` 在 `models`、实现在 `dal`。放 runtime 会让
//! `models → domain`、`dal → domain` 两条反向边成立。这里是它唯一合法的位置：
//! models 在依赖链最底端，谁都能用。

/// 结构化意图分析结果
///
/// 说明：除了 confidence 用 f32，其余均为自由文本/数组，不做强枚举约束，
/// 避免未来新意图类型导致编译期改动；解析失败时降级为 Default::default()
/// 空结构，保证不阻塞主流程。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct IntentAnalysis {
    /// 主意图类型（推荐取值：Question / TaskRequest / Confirm /
    /// FollowUp / ClarificationResponse / Chat / Mixed）
    /// Agent 自主判断，不做强枚举
    pub intent_type: String,
    /// 意图置信度 0.0~1.0（Agent 自己打分）
    #[serde(default)]
    pub confidence: f32,
    /// 关键词/关键实体抽取（直接可复用于 search_memory 的 query）
    #[serde(default)]
    pub key_terms: Vec<String>,
    /// 指代消歧结果（自由文本数组，每条 Agent 写清楚"X → Y"）
    /// 例如：["\"上次那个方案\" → project=proj_123, task=task_456"]
    #[serde(default)]
    pub resolutions: Vec<String>,
    /// 大脑在意图阶段按本体组织检索后精选出的**最相关知识集合**。
    ///
    /// 每条是「结论 + 来源（node_id / message_id / 关系链）」的短摘要，只保留
    /// 后续阶段真正用得上的部分；Phase 2 直接消费本字段，系统不再机械宽召回
    /// 覆盖它。直答分支必须为空。
    #[serde(default)]
    pub retrieved_context: Vec<String>,
    /// 大脑在意图阶段精选的**相关技能集合**。
    ///
    /// 每条是「skill_id + 名称 + 为什么本轮用得上」的短摘要，只保留后续阶段
    /// 真正要读全文 / 要遵循的技能；Phase 2 直接消费本字段，系统不再机械
    /// 召回 `thinking_method` 技能覆盖它。直答分支必须为空。
    #[serde(default)]
    pub related_skills: Vec<String>,
    /// 需要进一步追问澄清的问题（空列表 = 理解充分）
    #[serde(default)]
    pub need_clarification: Vec<String>,
    /// 简单问题直答：给用户的最终答复（空串 = 必须走完整唤醒链路）
    ///
    /// 意图阶段判定「无需检索 / 工具 / 澄清即可作答」时填写。非空即视为直答，
    /// 图会从 `intent` 直接进 `consolidate`；`summary` 仍只放理解结论，不混入答复。
    #[serde(default)]
    pub direct_answer: String,
    /// 意图识别直接给出的**后续阶段思考强度推荐偏移**（-50..+50，0 = 与配置基准相当）
    ///
    /// 2026-12-21 AMan 拍板：意图阶段已经完整读过输入与检索结果，由它直接给出推荐
    /// 偏移，主思考链不再额外调用一次小脑做强度决策。正数表示比配置基准更深、
    /// 负数表示更浅；偏移语义与旧小脑判定一致（按剩余空间折算，量程 ±50）。
    /// 缺省 / 解析失败为 0（与配置基准相当），越界由消费侧钳制。
    #[serde(default)]
    pub thinking_intensity_offset: i32,
    /// 一句话总结：Agent 最终确认自己理解用户想要什么
    #[serde(default)]
    pub summary: String,
}

impl IntentAnalysis {
    /// 是否在意图阶段就给出了最终答复（非空即直答）
    pub fn has_direct_answer(&self) -> bool {
        !self.direct_answer.trim().is_empty()
    }

    /// 标记「意图预分析未完成」并给 Phase 2 留一句自主检索提示。
    ///
    /// 用于 gate skip / 解析失败 / 小循环失败 / 修订失败等降级路径：这些路径下
    /// `retrieved_context` / `related_skills` 为空，而 Phase 2 不再按 `key_terms`
    /// 机械兜底检索，必须明确提醒大脑自己按本体词表取知识，否则会静默空跑。
    /// 幂等：重复调用不叠加提示行；直答分支不调（它不进 Phase 2）。
    pub fn mark_unanalyzed(&mut self) {
        const HINT: &str = "⚠️ 本轮意图预分析未完成（成本门跳过或解析降级），未预取相关知识与技能；请按【本体词表】自行用 search_memory / search_skills 检索所需信息，不要假定系统已替你检索。";
        if !self.retrieved_context.iter().any(|line| line == HINT) {
            self.retrieved_context.push(HINT.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::IntentAnalysis;

    /// 降级提示：空集合补一行、幂等不叠加、正常集合不被污染。
    #[test]
    fn mark_unanalyzed_adds_one_hint_idempotently() {
        let mut degraded = IntentAnalysis::default();
        assert!(degraded.retrieved_context.is_empty());
        degraded.mark_unanalyzed();
        assert_eq!(degraded.retrieved_context.len(), 1);
        assert!(degraded.retrieved_context[0].contains("search_memory"));
        degraded.mark_unanalyzed();
        assert_eq!(
            degraded.retrieved_context.len(),
            1,
            "重复调用不叠加提示行（修订失败可能二次降级）"
        );

        let mut healthy = IntentAnalysis {
            retrieved_context: vec!["大脑精选的知识".to_string()],
            related_skills: vec!["sk_123".to_string()],
            ..Default::default()
        };
        healthy.mark_unanalyzed();
        assert_eq!(
            healthy.retrieved_context.len(),
            2,
            "正常路径只补提示，不清空精选集合"
        );
        assert_eq!(healthy.retrieved_context[0], "大脑精选的知识");
    }

    /// 思考强度推荐偏移由意图 JSON 直接携带：缺省为 0（与基准相当），有值原样保留。
    #[test]
    fn thinking_intensity_offset_defaults_to_zero_and_roundtrips() {
        let missing: IntentAnalysis =
            serde_json::from_str(r#"{"intent_type":"TaskRequest"}"#).expect("缺省字段应可解析");
        assert_eq!(missing.thinking_intensity_offset, 0);

        let picked: IntentAnalysis =
            serde_json::from_str(r#"{"intent_type":"Chat","thinking_intensity_offset":-20}"#)
                .expect("显式字段应可解析");
        assert_eq!(picked.thinking_intensity_offset, -20);

        let json = serde_json::to_string(&picked).expect("应可序列化");
        let back: IntentAnalysis = serde_json::from_str(&json).expect("应可回读");
        assert_eq!(back.thinking_intensity_offset, -20);
    }
}
