//! tests 单元测试（拆分自 default.rs）
//!
//! 文件瘦身：原 2090 行 → 1881 行，测试体 210 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use crate::models::prompt_builder::PromptBuilder;

/// 词表注入预算随 provider 容量变：同一份词表在三种容量下三种结果
///
/// - `None`（容量未配）⇒ 不裁，全量装（与改造前「正常全量注入」等价）
/// - `Some(4_000)` ⇒ 预算 60 token，连段首都装不下 ⇒ 整段让位 + 裁剪提示
/// - `Some(200_000)` ⇒ 预算 3_000 token，20 条全部装下
///
/// 改前这里是固定的 3_000 **字符**，换容量不会变 ⇒ 本用例改前应红（R66 档②）。
#[test]
fn lexicon_budget_follows_provider_capacity() {
    use common::ontology::{LexiconTermSummary, OntologyLexiconSummary};

    let terms: Vec<LexiconTermSummary> = (0..20)
        .map(|i| LexiconTermSummary {
            term_key: format!("term_{i}"),
            display_name: "词条".into(),
            description: "描".repeat(100),
        })
        .collect();
    let lexicon = OntologyLexiconSummary {
        relation_types: terms,
        ..Default::default()
    };

    let render = |capacity: Option<u64>| {
        let mut builder = DefaultPromptBuilder::default();
        builder.set_context_capacity_tokens(capacity);
        builder.ontology_lexicon(&lexicon);
        builder.build_common_context_sections()
    };

    let unset = render(None);
    let small = render(Some(4_000));
    let large = render(Some(200_000));

    assert!(
        !unset.contains("词表超出注入预算"),
        "容量未配 ⇒ 不裁（不猜兜底值）: {unset}"
    );
    assert!(unset.contains("term_19"), "未配置容量时全量装: {unset}");

    assert!(
        small.contains("词表超出注入预算"),
        "4K 容量下 60 token 预算装不下任何一段: {small}"
    );
    assert!(!small.contains("term_0"), "整段让位时一条都不露: {small}");

    assert!(
        !large.contains("词表超出注入预算"),
        "200K 容量下 3_000 token 够装 20 条: {large}"
    );
    assert!(large.contains("term_19"), "预算足够时末条也在: {large}");
    assert!(
        small.chars().count() < large.chars().count(),
        "同一词表按容量换取不同预算: small={} large={}",
        small.chars().count(),
        large.chars().count()
    );
}

/// 意图区块的逐条 / 摘要上限按 token 判，不按字符判
///
/// 同一份内容换语言：拉丁 600 字符 = 150 token（160 预算内，原样留），
/// CJK 400 字符 = 400 token（超预算，被裁）。角色反转的那一对在摘要上：
/// 拉丁 2_000 字符 = 500 token（800 预算内，原样留）、CJK 1_200 字符 = 1_200 token（被裁）。
///
/// 改前是 `chars().take(150)` / `chars().take(800)`：拉丁 600 字符与 CJK 1_200 字符
/// 都会被裁 ⇒ 本用例的两条「拉丁原样留」断言改前应红（R66 档②）。
#[test]
fn intent_section_budget_counts_tokens_not_chars() {
    use crate::models::intent_analysis::IntentAnalysis;

    let latin_item = "a".repeat(600);
    let cjk_item = "字".repeat(400);
    let item_ia = IntentAnalysis {
        intent_type: "Question".into(),
        confidence: 0.9,
        key_terms: vec![latin_item.clone()],
        retrieved_context: vec![cjk_item.clone()],
        summary: String::new(),
        ..Default::default()
    };
    let render = |capacity: Option<u64>, ia: IntentAnalysis| {
        let mut builder = DefaultPromptBuilder::default();
        builder.set_context_capacity_tokens(capacity);
        builder.intent_analysis = Some(ia);
        builder.render_intent_analysis_section()
    };

    let section = render(Some(200_000), item_ia.clone());
    assert!(
        section.contains(&latin_item),
        "拉丁 600 字符 = 150 token，160 token 预算内不该被裁: {section}"
    );
    assert!(
        !section.contains(&cjk_item),
        "CJK 400 字符 = 400 token，超 160 预算必须被裁: {section}"
    );

    // 容量未配 ⇒ 不裁：同一条 CJK 条目原样保留
    let unset = render(None, item_ia);
    assert!(unset.contains(&cjk_item), "容量未配 ⇒ 不裁: {unset}");

    let summary_ia = |summary: String| IntentAnalysis {
        intent_type: "Question".into(),
        confidence: 0.9,
        summary,
        ..Default::default()
    };
    let latin_summary = "b".repeat(2_000);
    let cjk_summary = "字".repeat(1_200);
    assert!(
        render(Some(200_000), summary_ia(latin_summary.clone())).contains(&latin_summary),
        "拉丁 2_000 字符 = 500 token，800 预算内不该被裁"
    );
    assert!(
        !render(Some(200_000), summary_ia(cjk_summary.clone())).contains(&cjk_summary),
        "CJK 1_200 字符 = 1_200 token，超 800 预算必须被裁"
    );
}

/// 【相关知识】区块必须点名「按 id 反查详情」与「按节点 id 沿边展开」两条路
#[test]
fn retrieved_knowledge_hint_points_to_both_lookup_paths() {
    let mut builder = DefaultPromptBuilder::default();
    builder
        .retrieved_knowledge_lines
        .push("[索引] [st0] 示例行".to_string());
    let section = builder.render_retrieved_knowledge_section();

    assert!(section.contains("query_memory(ids="), "{section}");
    assert!(section.contains("seed_node_ids="), "{section}");
    assert!(section.contains("traversal_depth=1"), "{section}");
    assert!(
        section.contains("[关系 id]") && section.contains("query_memory(ids=[边id])"),
        "边行的反查 / 继续展开方式也要点名: {section}"
    );
    assert!(section.contains("- [索引] [st0] 示例行"), "{section}");
    assert!(
        !section.contains("- - "),
        "行前缀只能在区块里加一次: {section}"
    );
}

/// 没有技能时不拼装提醒：此时提醒读技能是无意义噪声，还会让「请回复」收尾分叉
#[test]
fn skill_recall_nudge_is_empty_without_skills() {
    let builder = DefaultPromptBuilder::default();
    assert!(builder.skill_recall_nudge().is_empty());
}

/// 有技能时必须提醒，且点名 get_skill（技能正文是按需加载，不提醒模型不会去读）
#[test]
fn skill_recall_nudge_points_to_get_skill() {
    let mut builder = DefaultPromptBuilder::default();
    builder.skills.push(SkillPo::default());
    let nudge = builder.skill_recall_nudge();
    assert!(!nudge.is_empty());
    assert!(nudge.contains("get_skill"), "{nudge}");
    assert!(nudge.contains("读全文的时机"), "{nudge}");
}

/// 前缀不变量：意图初始消息的 System / User 必须原样包含 Awaken base，
/// 意图指令只能是同一 user 消息的**尾部追加**（I1/I2/I4）。
#[test]
fn intent_initial_messages_reuse_awaken_base_as_prefix() {
    let mut builder = DefaultPromptBuilder {
        system_prompt: Some("PERSONA".to_string()),
        ..Default::default()
    };
    builder.skills.push(SkillPo::default());
    builder.current_message = Some("CURRENT".to_string());

    let base_system = builder.awaken_system_part();
    let base_user = builder.awaken_user_part();
    let messages = builder.build_intent_analyze_initial_messages();
    assert_eq!(messages.len(), 2);

    match &messages[0] {
        ChatMessage::System { content } => assert_eq!(content, &base_system),
        _ => panic!("首条必须是 System"),
    }
    match &messages[1] {
        ChatMessage::User { content } => {
            assert!(
                content.starts_with(&base_user),
                "意图指令只能追加在 base 之后"
            );
            assert!(
                content.contains("INTENT_ANALYSIS_START"),
                "缺少意图指令尾部"
            );
        }
        _ => panic!("次条必须是 User"),
    }
}

/// 本轮指引（回复仲裁 + 协作压力）必须 append-only 收尾：插入点之前的所有
/// 字节逐字节不变，且不进 System / 不并进【资源上下文】（prefix cache I1/I2 护栏）。
#[test]
fn guidance_block_is_append_only_and_preserves_stable_prefix() {
    let mut builder = DefaultPromptBuilder {
        system_prompt: Some("PERSONA".to_string()),
        ..Default::default()
    };
    // 直接给出 current_message 渲染后的文本形态（含【资源上下文】区块），
    // 本护栏测的是 build 层装配顺序，不需要再构造 Message 领域对象
    builder.current_message =
        Some("CURRENT\n\n【资源上下文】\n本条消息引用了以下资源：\n- ATTACHMENT.md\n".to_string());

    let before = builder.awaken_user_part();
    let system = builder.awaken_system_part();

    builder.set_turn_guidance_lines(vec![
        "【协作压力】链深 3，疲劳度 36/100。".to_string(),
        "- 本轮指引：请引入新信息或主动收敛".to_string(),
    ]);
    let after = builder.awaken_user_part();
    let pressure_at = after.find("【协作压力】").expect("压力区块必须渲染");

    assert_eq!(
        &after[..pressure_at],
        &before[..pressure_at],
        "压力块之前的前缀必须逐字节不变，否则跨唤醒缓存命中面被打穿"
    );
    assert!(
        pressure_at > before.find("【资源上下文】").unwrap(),
        "压力块不得并入或前移到【资源上下文】之前"
    );
    assert!(
        pressure_at > before.find("CURRENT").unwrap(),
        "压力块必须在当前消息之后"
    );
    assert!(
        !builder.awaken_system_part().contains("协作压力"),
        "System 是跨唤醒唯一可复用前缀，禁止携带每轮变化的压力值"
    );
    assert_eq!(system, builder.awaken_system_part());
    assert!(
        !after.contains("- 【协作压力】"),
        "压力行是独立区块，不是【资源上下文】的列表项"
    );
    // 收尾指令必须给出「可以回 NO_REPLY」的出口，否则老文案「请回复：」
    // 等于替 Agent 假定必须回，与仲裁区块自相矛盾
    assert!(
        after.ends_with("请输出本轮结果（无需回复时只输出 NO_REPLY）："),
        "有指引时的收尾指令必须暴露 NO_REPLY 出口：{after}"
    );

    // 跨唤醒压力值每轮递增，插入点之前的前缀仍必须逐字节一致
    builder.set_turn_guidance_lines(vec![
        "【协作压力】链深 8，疲劳度 96/100。".to_string(),
        "- 本轮指引：必须收敛".to_string(),
    ]);
    let next = builder.awaken_user_part();
    let next_at = next.find("【协作压力】").unwrap();
    assert_eq!(
        &next[..next_at],
        &before[..next_at],
        "压力值变化不得改动前缀，否则跨唤醒缓存命中面被打穿"
    );
}

/// 带指引行时两阶段仍需逐字节一致：意图指令只能继续在 base 尾部追加。
#[test]
fn guidance_lines_keep_intent_prefix_identical() {
    let mut builder = DefaultPromptBuilder {
        system_prompt: Some("PERSONA".to_string()),
        ..Default::default()
    };
    builder.current_message = Some("CURRENT".to_string());
    builder.set_turn_guidance_lines(vec!["【协作压力】链深 2".to_string()]);

    let base_system = builder.awaken_system_part();
    let base_user = builder.awaken_user_part();
    let messages = builder.build_intent_analyze_initial_messages();
    assert_eq!(messages.len(), 2);
    match (&messages[0], &messages[1]) {
        (ChatMessage::System { content: s }, ChatMessage::User { content: u }) => {
            assert_eq!(s, &base_system);
            assert!(u.starts_with(&base_user), "意图指令只能追加在 base 之后");
            assert!(u.contains("【协作压力】"), "Phase1 需看到同一份压力信号");
        }
        _ => panic!("两阶段首两条必须是 System + User"),
    }
}

/// 用户 ↔ Agent 主流路径零变化：没有本轮指引时，收尾指令逐字节保持原样
#[test]
fn reply_tail_stays_unchanged_without_guidance() {
    let mut builder = DefaultPromptBuilder {
        system_prompt: Some("PERSONA".to_string()),
        ..Default::default()
    };
    builder.current_message = Some("CURRENT".to_string());
    let user = builder.awaken_user_part();
    assert!(user.ends_with("\n\n请回复："), "{user}");
    assert!(
        !user.contains("NO_REPLY"),
        "用户对话不该看到内部哨兵：{user}"
    );
}

/// 执行段（Phase 2）才是真正的决策点：同一份指引与 NO_REPLY 出口必须出现在这里，
/// 否则模型要回头翻 Phase 1 才知道「可以不回」，实际仍会每轮都答。
#[test]
fn execution_segment_carries_turn_guidance_and_reply_tail() {
    let mut builder = DefaultPromptBuilder {
        current_message: Some("CURRENT".to_string()),
        ..Default::default()
    };
    builder.set_turn_guidance_lines(vec![
        "【回复仲裁】本条来自另一个 Agent，在等你答复；是否回复由你决定。".to_string(),
    ]);
    let segment = builder.build_execution_segment();
    assert!(segment.contains("【回复仲裁】"), "{segment}");
    assert!(
        segment.contains("若判断无需回复来源方，只输出 NO_REPLY"),
        "{segment}"
    );
    assert!(
        segment.ends_with("请输出本轮结果（无需回复时只输出 NO_REPLY）："),
        "{segment}"
    );
}

/// 过程中指导 / 退出复盘是两套不同的场景词，不是同一段里的一句话开关。
/// 复盘必须包含「先固化产物 + 再总结沉淀」两步，且不再出现过程中专用的即时落地指令。
#[test]
fn reflex_tail_splits_guidance_and_review_scenes() {
    use crate::models::prompt_builder::ReflexPromptScene;

    let guidance = reflex_tail("/a", "/b", "proj", "task", ReflexPromptScene::Guidance);
    let review = reflex_tail("/a", "/b", "proj", "task", ReflexPromptScene::Review);

    // 公共块：两套都带编译产物索引与本体认知；但都不要求 Final 重复输出索引 JSON
    for text in [&guidance, &review] {
        assert!(text.contains("reflex/manual.md"), "{text}");
        assert!(text.contains("用本体提升认知"), "{text}");
        // 记忆自动兜底：压缩轮与 Final 都会自动总结为短期记忆，Agent 不必手动补写；
        // 两种场景都会拼这段公共块，退出复盘仍要把抽象知识统一沉淀图谱。
        assert!(text.contains("记忆自动兜底"), "{text}");
        assert!(text.contains("自动总结为短期记忆"), "{text}");
        assert!(text.contains("source_short_term_ids"), "{text}");
        assert!(text.contains("不含继承链与边的类约束"), "{text}");
        assert!(text.contains("search_memory"), "{text}");
        assert!(text.contains("search_skills"), "{text}");
        assert!(text.contains("get_skill"), "{text}");
        assert!(text.contains("user_context"), "{text}");
        assert!(text.contains("编译发布（必须，按顺序）"), "{text}");
        assert!(text.contains("protocol.json"), "{text}");
        assert!(text.contains("最终回答"), "{text}");
        assert!(
            !text.contains("REFLEX_ARTIFACT_START"),
            "Final 不该再输出 JSON 锚点: {text}"
        );
        assert!(
            !text.contains("并用下面两个锚点包裹"),
            "Final 不该再输出 JSON 锚点: {text}"
        );
        // 脚本契约：cerebellum 是「问一个问题」，答案回填 `input.brain` 后同帧重放。
        assert!(text.contains("input.brain"), "{text}");
        assert!(text.contains("`ask`"), "{text}");
        assert!(text.contains("timeout_ms"), "{text}");
        assert!(text.contains("兜底动作"), "{text}");
        // 脚本契约：route 列举必须含 tactic，且战术脑不受 timeout_ms 限制（撤销短超时后口径）。
        assert!(
            text.contains("act / cerebellum / tactic / brain / wait"),
            "route 列举漏 tactic 会让大脑写出旧脚本: {text}"
        );
        assert!(text.contains("问战术大脑"), "{text}");
        assert!(text.contains("不受 `timeout_ms` 限制"), "{text}");
        assert!(
            !text.contains("不再做动作兜底"),
            "小脑不可用已改为按兜底动作继续，旧表述会让脚本盲目升大脑: {text}"
        );
        assert!(
            !text.contains("写进 `hint`"),
            "`hint` 已更名 `ask`，旧表述会让脚本写错字段: {text}"
        );
    }

    // 过程中：只讲即时贴补丁，不讲复盘沉淀
    assert!(guidance.contains("本次是**过程中指导**"), "{guidance}");
    assert!(guidance.contains("本次任务：判断并即时落地"), "{guidance}");
    assert!(!guidance.contains("本次任务：复盘总结与沉淀"), "{guidance}");

    // 复盘：是及时反思的延伸，两步都做，且不带过程中的即时落地指令
    assert!(review.contains("本次是**退出复盘**"), "{review}");
    assert!(review.contains("及时反思的延伸"), "{review}");
    assert!(review.contains("本次任务：复盘总结与沉淀"), "{review}");
    assert!(review.contains("先固化产物"), "{review}");
    assert!(review.contains("再总结沉淀"), "{review}");
    assert!(review.contains("fs_write"), "{review}");
    assert!(review.contains("update_skill_file_content"), "{review}");
    assert!(review.contains("复盘报告"), "{review}");
    // 公共库：写脚本前查片段、复盘时把通用函数沉淀成片段（两条路径都要有，否则能力只有读过技能才会被想起）
    assert!(guidance.contains("list_policy_fragments"), "{guidance}");
    assert!(review.contains("list_policy_fragments"), "{review}");
    assert!(review.contains("save_policy_fragment"), "{review}");
    assert!(!review.contains("本次任务：判断并即时落地"), "{review}");
    assert!(guidance != review, "两套场景词不应相同");
}

/// 正常唤醒的两种前序口径必须给出各自可执行的继续查询方式。
#[test]
fn prior_messages_scope_renders_distinct_guidance() {
    let mut chain = DefaultPromptBuilder::default();
    chain.prior_messages(
        &["ROOT".to_string(), "M1".to_string()],
        PriorMessageScope::Chain,
        None,
    );
    let chain_text = chain.awaken_user_part();
    assert!(
        chain_text.contains("【前序消息（消息链上下文）】"),
        "{chain_text}"
    );
    assert!(
        chain_text.contains("root_id"),
        "链分支应引导按 root_id 查整链"
    );
    assert!(chain_text.contains("〔链头消息〕"), "{chain_text}");

    let mut conv = DefaultPromptBuilder::default();
    conv.prior_messages(
        &["M1".to_string()],
        PriorMessageScope::Conversation,
        Some(12345),
    );
    let conv_text = conv.awaken_user_part();
    assert!(
        conv_text.contains("【前序消息（同会话最近消息）】"),
        "{conv_text}"
    );
    assert!(conv_text.contains("before_timestamp=12345"), "{conv_text}");
    assert!(conv_text.contains("list_messages"));
    assert!(conv_text.contains("search_messages"));
}

/// 被取消的前序消息：区块头出现「已取消消息」引导（仅当确有取消条目时），
/// 且条目前缀标记原样保留；无取消消息时区块与改动前一致（不含引导）。
#[test]
fn prior_messages_cancelled_hint_is_conditional_on_marked_items() {
    use crate::models::prompt_builder::CANCELLED_PRIOR_MARKER;

    let marked = format!("{CANCELLED_PRIOR_MARKER}\n【消息 ID】m_old");
    let plain = "【消息 ID】m_plain".to_string();

    // 有取消条目（两种 scope 都要拼引导）
    let mut chain = DefaultPromptBuilder::default();
    chain.prior_messages(
        &[marked.clone(), plain.clone()],
        PriorMessageScope::Chain,
        None,
    );
    let chain_text = chain.awaken_user_part();
    assert!(
        chain_text.contains("【已取消的消息】"),
        "链 scope 有取消条目应出现引导：{chain_text}"
    );
    assert!(chain_text.contains(CANCELLED_PRIOR_MARKER));

    let mut conv = DefaultPromptBuilder::default();
    conv.prior_messages(
        std::slice::from_ref(&marked),
        PriorMessageScope::Conversation,
        Some(1),
    );
    let conv_text = conv.awaken_user_part();
    assert!(
        conv_text.contains("【已取消的消息】"),
        "会话 scope 有取消条目应出现引导：{conv_text}"
    );

    // 无取消条目：不出现引导（行为不回归）
    let mut plain_conv = DefaultPromptBuilder::default();
    plain_conv.prior_messages(&[plain], PriorMessageScope::Conversation, Some(1));
    let plain_text = plain_conv.awaken_user_part();
    assert!(
        !plain_text.contains("【已取消的消息】"),
        "无取消条目不得出现引导：{plain_text}"
    );

    // 引导在导语之后、条目之前
    let hint_at = chain_text.find("【已取消的消息】").unwrap();
    let item_at = chain_text.find(CANCELLED_PRIOR_MARKER).unwrap();
    assert!(hint_at < item_at, "引导应位于条目之前");
}

/// 记忆摘要必须显式区别消息原文，避免模型把摘要当成完整对话。
#[test]
fn memory_recall_block_explains_summary_vs_raw_messages() {
    let mut builder = DefaultPromptBuilder::default();
    builder.memory_recall(&["[m1] 某条摘要".to_string()]);
    let text = builder.awaken_user_part();
    assert!(text.contains("【相关记忆（摘要）】"), "{text}");
    assert!(text.contains("摘要，不是消息原文"), "{text}");
    assert!(text.contains("search_memory"));
    assert!(text.contains("query_memory"));
    assert!(text.contains("list_messages"));
    assert!(text.contains("search_messages"));
}

/// 「人设自检索」引导：紧跟核心灵魂记忆（system_prompt）之后、回复规则之前，
/// 且只进 System 不进 User（前缀缓存）。无 system_prompt 时不拼。
#[test]
fn persona_recall_hint_sits_between_soul_and_reply_rules() {
    let mut builder = DefaultPromptBuilder {
        system_prompt: Some("PERSONA".to_string()),
        ..Default::default()
    };
    builder.skills.push(SkillPo::default());
    builder.current_message = Some("CURRENT".to_string());

    let system = builder.awaken_system_part();
    let hint_at = system
        .find("【人设自检索 · 可以这样做】")
        .expect("应渲染人设自检索引导");
    assert!(
        hint_at > system.find("PERSONA").unwrap(),
        "引导须在核心灵魂记忆之后"
    );
    assert!(
        hint_at < system.find("【回复规则（必须严格遵守）】").unwrap(),
        "引导须在回复规则之前"
    );
    assert!(
        hint_at < system.find("§0. 先审题再回答").unwrap(),
        "引导须在回复规则 §0 之前"
    );
    // 精准口径的四要素：触发条件 / 工具与用法 / 停止条件 / 不许编造；语气是「可以」
    for anchor in [
        "不是每轮都搜",
        "search_memory",
        "query_memory(ids=[...])",
        "seed_node_ids + traversal_depth",
        "够用即止",
        "不要编造",
        "以【灵魂设定】为准",
    ] {
        assert!(system.contains(anchor), "缺关键句「{anchor}」: {system}");
    }
    assert!(
        !builder.awaken_user_part().contains("【人设自检索"),
        "引导不得进 User 区（会破跨唤醒前缀缓存）"
    );

    // 无 system_prompt ⇒ 没有「自检索人设」这件事，不拼
    let bare = DefaultPromptBuilder::default();
    assert!(
        !bare.awaken_system_part().contains("【人设自检索"),
        "无 system_prompt 时不该出现引导段"
    );
}

/// 新增段是静态常量：awaken / 意图分析两阶段的 System 逐字节一致（I1 不变量），
/// 且同一份 builder 连拼两次不变（无时变值）。
#[test]
fn persona_recall_hint_keeps_two_phase_system_identical() {
    let mut builder = DefaultPromptBuilder {
        system_prompt: Some("PERSONA".to_string()),
        ..Default::default()
    };
    builder.current_message = Some("CURRENT".to_string());

    let base = builder.awaken_system_part();
    let awaken = builder.build_initial_messages();
    let intent = builder.build_intent_analyze_initial_messages();
    for (label, messages) in [("awaken", &awaken), ("intent", &intent)] {
        match &messages[0] {
            ChatMessage::System { content } => {
                assert_eq!(content, &base, "{label} 的 System 必须与 base 逐字节一致");
                assert!(content.contains("【人设自检索"), "{label} 缺引导段");
            }
            _ => panic!("{label} 首条必须是 System"),
        }
    }
    assert_eq!(base, builder.awaken_system_part(), "引导段须为静态常量");
}

/// AGENTS.md 引导行：静态一行，不读文件、不依赖任务内容（两阶段 base 共享同一渲染路径）。
///
/// 防静默摘除：这行是「在代码仓库里动手前先读仓库根 AGENTS.md」的唯一提示。
#[test]
fn workspace_block_carries_static_agents_md_guide() {
    const GUIDE: &str = "- 若在代码仓库内工作，动手前先读仓库根的 AGENTS.md（不存在则忽略）。";

    let mut builder = DefaultPromptBuilder::default();
    builder.workspace_context(
        "/default".into(),
        "/home".into(),
        "/shared".into(),
        Some("/user_agent".into()),
        Some("/agent".into()),
        Some("/project".into()),
    );

    let block = builder.build_common_context_sections();
    let header_at = block
        .find("【工作空间与路径约定】")
        .expect("应渲染工作空间区块");
    let guide_at = block
        .find(GUIDE)
        .unwrap_or_else(|| panic!("工作空间区块缺 AGENTS.md 引导行: {block}"));
    assert!(
        guide_at > header_at,
        "引导行须落在【工作空间与路径约定】区块内"
    );
    assert_eq!(
        block,
        builder.build_common_context_sections(),
        "引导行须为静态常量（连拼两次逐字节一致）"
    );

    // 不依赖任务 / 项目内容：路径入参全缺省时那行仍原样渲染
    let bare = {
        let mut b = DefaultPromptBuilder::default();
        b.workspace_context(
            "/default".into(),
            "/home".into(),
            "/shared".into(),
            None,
            None,
            None,
        );
        b.build_common_context_sections()
    };
    assert!(
        bare.contains(GUIDE),
        "无 user_agent/agent/project 路径时引导行仍须存在: {bare}"
    );
}
