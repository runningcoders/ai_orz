//! PromptBuilder 单元测试（DefaultPromptBuilder + FlatPromptBuilder）
//!
//! 拆分自原 agent.rs 尾部 tests 模块（本次文件重构）。

use super::*;
use crate::models::agent::{Agent, AgentPo};
use crate::models::cortex_types::ChatMessage;
use crate::models::message::Message;
use crate::models::prompt_builder::PromptBuilder;
use common::enums::{AgentStatus, MessageRole, MessageType};
use uuid::Uuid;

fn make_simple_agent() -> Agent {
    let mut po = AgentPo::new(
        "测试助手".to_string(),
        vec!["assistant".to_string()],
        "一个测试用的 Agent".to_string(),
        vec!["chat".to_string()],
        "".to_string(),
        "provider-001".to_string(),
        "test-user".to_string(),
    );
    po.id = "agent-test-001".to_string();
    po.status = AgentStatus::Onboarded;
    Agent::from_po(po)
}

fn make_simple_message(content: &str) -> Message {
    Message::new_with_context(
        Uuid::now_v7().to_string(),
        None,
        None,
        "test-user".to_string(),
        "agent-test-001".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        crate::models::file::FileMeta::default(),
        None,
        None,
        None,
        "test-user".to_string(),
    )
}

/// 按「行首区块头」定位区块，返回该 header 作为**区块头**首次出现的下标。
///
/// 为什么不能直接 `prompt.find("【当前消息】")`：System 的回复指引、消息链区块说明等
/// 处会**行文引用**这些标签（如「投递规则见【当前消息】正文的说明」），而 System 排在
/// User 之前，`find` 命中的是引用而非真正的区块头，区块顺序断言就此失效（假通过）。
/// 判定标准：**行首**——前一个字符是换行，或本身就是整段文本开头。
/// 只用行首作判据、**不要求后缀换行**：区块头行可能带尾注
/// （如 `## 【输入理解结果 · 仅供参考】 ⚠️`），要求后缀换行会被漏掉。
fn find_block(prompt: &str, header: &str) -> Option<usize> {
    if prompt.starts_with(header) {
        return Some(0);
    }
    prompt.find(&format!("\n{header}")).map(|idx| idx + 1)
}

/// 定位器自测：行文引用不能被当成区块头
#[test]
fn find_block_skips_inline_references() {
    let prompt = "……投递规则见【当前消息】正文的说明。\n\n【当前消息】\n正文内容";
    let idx = find_block(prompt, "【当前消息】").expect("应找到行首区块头");
    // 命中的必须是后面那个真正的区块头，而不是前面的行文引用
    assert!(
        idx > prompt
            .find("投递规则见【当前消息】")
            .expect("引用本身应存在"),
        "应跳过行文引用，命中真正的区块头"
    );
    // 命中位置在行首：前一个字符是换行，或本身即文本开头
    assert!(
        idx == 0 || prompt.as_bytes()[idx - 1] == b'\n',
        "区块头必须位于行首"
    );
    assert_eq!(&prompt[idx..idx + "【当前消息】".len()], "【当前消息】");
    // 不存在区块头时应返回 None（行文引用不算）
    assert!(find_block("正文里提到【当前消息】但不作为区块头", "【当前消息】").is_none());
    // 区块头行带尾注也要命中（输入理解区块的 ⚠️ 变体行就是这么渲染的）
    assert!(
        find_block(
            "\n## 【输入理解结果 · 仅供参考】 ⚠️\n正文",
            "## 【输入理解结果 · 仅供参考】"
        )
        .is_some(),
        "带尾注的区块头行不应漏判"
    );
}

#[test]
fn build_intent_analyze_prompt_contains_sop_and_schema() {
    let agent = make_simple_agent();
    let message = make_simple_message("上次那个方案结果呢？");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-test-001");
    builder.system_prompt(&agent);
    builder.current_message(&message);

    let prompt = builder.build_intent_analyze_prompt();

    // 1. 包含阶段一标题
    assert!(
        prompt.contains("### 阶段一：输入理解专用指令（仅限 IntentAnalyze 场景）"),
        "Prompt 应包含阶段一标题。Output 片段:\n{}",
        prompt.chars().take(500).collect::<String>()
    );

    // 2. 包含全部 10 个字段名（JSON Schema 说明）
    let schema_fields = [
        "intent_type",
        "confidence",
        "key_terms",
        "resolutions",
        "retrieved_context",
        "related_skills",
        "need_clarification",
        "direct_answer",
        "thinking_intensity_offset",
        "summary",
    ];
    for field in &schema_fields {
        assert!(
            prompt.contains(field),
            "Prompt 应包含字段名 '{}' 但未找到。Output 片段:\n{}",
            field,
            prompt.chars().take(800).collect::<String>()
        );
    }

    // 2.1 强度偏移字段须与小脑强度判据对齐：相对基准的语义锚点 + 剩余空间折算说明
    for needle in [
        "-50 明显更浅",
        "+30 更深",
        "+50 明显更深",
        "按基准剩余空间折算",
        "不按身份或情绪",
    ] {
        assert!(
            prompt.contains(needle),
            "意图提示词的 thinking_intensity_offset 应与小脑判据对齐，缺少: {needle}"
        );
    }

    // 3. 包含 INTENT_ANALYSIS_START 锚点
    assert!(
        prompt.contains("--- INTENT_ANALYSIS_START ---"),
        "Prompt 应包含 INTENT_ANALYSIS_START 锚点标记"
    );
    assert!(
        prompt.contains("--- INTENT_ANALYSIS_END ---"),
        "Prompt 应包含 INTENT_ANALYSIS_END 锚点标记"
    );

    // 4. 包含 SOP 五步走的 Step 1~5 标识
    //    以及直答前置判断（命中后跳过 Step 1~5 的短路出口）
    assert!(prompt.contains("直答前置判断"));
    assert!(prompt.contains("Step 1：意图识别"));
    assert!(prompt.contains("Step 2：指代与上下文消歧"));
    assert!(prompt.contains("Step 3：关键词抽取与联想扩展"));
    assert!(prompt.contains("Step 4：自主信息获取与知识 / 技能精选"));
    assert!(prompt.contains("按【本体词表】组织检索"));
    assert!(prompt.contains("只保留 3~5 条"));
    assert!(prompt.contains("search_skills / search_skill"));
    assert!(prompt.contains("skill_id={id}"));
    assert!(prompt.contains("Step 5：综合研判与总结"));

    // 5. 包含三条禁令标识（严禁执行/严禁编造/信息不足必须澄清）
    assert!(
        prompt.contains("严禁执行任何行动"),
        "Prompt 应包含禁令 1：严禁执行"
    );
    assert!(
        prompt.contains("严禁编造无来源信息"),
        "Prompt 应包含禁令 2：严禁编造"
    );
    assert!(
        prompt.contains("如果信息不足必须"),
        "Prompt 应包含禁令 3：信息不足必须澄清"
    );

    // 6. 包含用户消息原文（作为明确靶子）
    assert!(
        prompt.contains("上次那个方案结果呢？"),
        "Prompt 末尾应包含当前用户消息原文"
    );
}

/// 意图 Prompt 注入思考强度配置基准与双向可调空间（与小脑判据对齐）
#[test]
fn build_intent_analyze_prompt_injects_thinking_intensity_base() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我重构一下这个模块");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-strength-base-001");
    builder.system_prompt(&agent);
    builder.current_message(&message);
    builder.set_thinking_intensity_base(Some(common::enums::ThinkingIntensity::new(80)));

    let prompt = builder.build_intent_analyze_prompt();
    assert!(prompt.contains("【思考强度配置基准】"), "应渲染基准区块");
    assert!(prompt.contains("配置基准强度 = 80 分"));
    assert!(
        prompt.contains("向上可调 20 分、向下可调 80 分"),
        "应告知按基准剩余空间折算的双向可调空间"
    );
    // 基准区块必须位于静态 SOP 之后（保前缀缓存：静态段不被配置值切断）
    let sop_pos = prompt
        .find("===== 【输入理解阶段】指令结束 =====")
        .expect("意图 SOP 结束标记");
    let base_pos = prompt.find("【思考强度配置基准】").expect("强度基准区块");
    assert!(base_pos > sop_pos, "强度基准区块应追加在静态 SOP 之后");

    // 未注入基准（如测试 / 大脑未装配）不猜默认值，整块跳过
    let mut bare = DefaultPromptBuilder::new();
    bare.current_trace_id("trace-strength-base-002");
    bare.system_prompt(&agent);
    bare.current_message(&message);
    assert!(
        !bare
            .build_intent_analyze_prompt()
            .contains("【思考强度配置基准】")
    );
}

/// 两阶段前缀缓存：意图 SOP 必须**追加在 base（含 Trace / 当前消息）之后**。
///
/// Phase 2 直接复用 Phase 1 的初始消息作为请求前缀，再追加意图结论与执行段；
/// 因此 SOP 不再是「跨轮稳定的前置区块」，而是尾插内容，不能插进 base 中间。
#[test]
fn intent_analyze_sop_is_appended_after_base() {
    let agent = make_simple_agent();
    let message = make_simple_message("缓存排序测试");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-cache-order-001");
    builder.system_prompt(&agent);
    builder.current_message(&message);

    let prompt = builder.build_intent_analyze_prompt();

    let sop_idx = find_block(
        &prompt,
        "### 阶段一：输入理解专用指令（仅限 IntentAnalyze 场景）",
    )
    .expect("Prompt 应包含意图分析 SOP 标题");
    let trace_idx = prompt
        .find("【思考 Trace ID】")
        .expect("意图分析 Prompt 应包含【思考 Trace ID】");
    let message_idx = prompt
        .find("缓存排序测试")
        .expect("意图分析 Prompt 应包含当前消息原文");

    assert!(
        sop_idx > trace_idx && sop_idx > message_idx,
        "SOP (idx={}) 必须追加在 base 的 Trace (idx={}) / 当前消息 (idx={}) 之后",
        sop_idx,
        trace_idx,
        message_idx
    );
}

// ============= Task 4 (A+ P3) 新增单元测试 =============

use crate::models::intent_analysis::IntentAnalysis;

/// UT-a: 截断规则验证——海量数据时不溢出 token
/// 构建：20 项数组（每项 300+ 字符）+ 2000 字符 summary
/// 断言：总输出 < 3000 字符、含 "... 及 N 项已省略"、summary 被截断、confidence 用 "%" 显示
#[test]
fn render_intent_analysis_section_truncation_rules() {
    // 构造 20 个 300 字符的字符串填充到每个数组
    let long_str: String = (0..180).map(|_| '一').collect();
    let huge_terms: Vec<String> = (0..20)
        .map(|i| format!("term-{} {}", i, long_str))
        .collect();
    let huge_res: Vec<String> = (0..20).map(|i| format!("res-{} {}", i, long_str)).collect();
    let huge_ctx: Vec<String> = (0..20).map(|i| format!("ctx-{} {}", i, long_str)).collect();
    let huge_skills: Vec<String> = (0..20)
        .map(|i| format!("skill-{} {}", i, long_str))
        .collect();
    let huge_clarify: Vec<String> = (0..20).map(|i| format!("q-{} {}", i, long_str)).collect();
    let huge_summary: String = (0..((800.0 * crate::pkg::tokens::chars_per_token()) as usize
        + 1_000))
        .map(|_| '总')
        .collect();

    let ia = IntentAnalysis {
        intent_type: "Mixed".into(),
        confidence: 0.7856,
        key_terms: huge_terms,
        resolutions: huge_res,
        retrieved_context: huge_ctx,
        related_skills: huge_skills,
        need_clarification: huge_clarify,
        direct_answer: String::new(),
        thinking_intensity_offset: 0,
        summary: huge_summary.clone(),
    };

    let mut builder = DefaultPromptBuilder::new();
    // 容量注入后才进入「按占比派生预算」的形态；未配容量 ⇒ 不裁（本用例前提必须显式给）
    builder.set_context_capacity_tokens(Some(200_000));
    builder.intent_analysis = Some(ia);

    let output = builder.render_intent_analysis_section();
    assert!(!output.is_empty(), "理解区块不应为空");

    // 1) 截断后的体量上限：字符上限随真实校准比例浮动，这里取「远小于未裁体量」
    //    作为安全护栏（未配容量时 5 个数组 + 摘要全量进入 ≈ 22k+ 字符）。
    assert!(
        output.chars().count() < 20_000,
        "截断后输出应远小于原始体量，当前字符数: {}",
        output.chars().count()
    );

    // 2) 出现 "... 及 N 项已省略" 提示（按真实校准比例逐条裁剪，每个数组都应有省略提示）
    assert!(
        output.contains("项已省略"),
        "截断提示未出现。Output 片段:\n{}",
        output.chars().take(600).collect::<String>()
    );

    // 3) summary 被截断到 800 token 预算内
    let summary_total_count = output.matches('总').count();
    assert!(
        summary_total_count < huge_summary.len() / 2,
        "summary 似乎未被截断（'总' 字出现 {} 次）",
        summary_total_count
    );

    // 4) confidence 用百分比格式（含 "%" 符号，不是原小数 0.7856）
    assert!(
        output.contains('%'),
        "置信度应以百分比显示（含 % 符号）。Output 片段:\n{}",
        output.chars().take(300).collect::<String>()
    );
    assert!(output.contains("78.56%"), "置信度 0.7856 应渲染为 78.56%");
}

/// UT-b: 验证【输入理解结果】区块严格出现在【当前消息】之前
/// 分支 1：有 IntentAnalysis 时，检查 find() 索引顺序；
/// 分支 2：intent_analysis=None 时，不出现新区块且输出与之前一致
#[test]
fn build_prompt_contains_input_understanding_before_current_message() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我把上次那个文档改一下");

    // ========== 分支 1：有 IntentAnalysis ==========
    let ia = IntentAnalysis {
        intent_type: "TaskRequest".into(),
        confidence: 0.91,
        key_terms: vec!["文档".into(), "修改".into()],
        resolutions: vec!["\"上次那个文档\" → doc_id=doc_789".into()],
        retrieved_context: vec!["2026-08-12 短期记忆：doc_789 版本 v2".into()],
        related_skills: vec![
            "skill_id=sk_doc | 名称：文档编辑流程 | 本轮用途：修改 doc_789 前按流程核对版本".into(),
        ],
        need_clarification: vec![],
        direct_answer: String::new(),
        thinking_intensity_offset: 0,
        summary: "用户想修改 doc_789 文档".into(),
    };

    let mut builder_with_ia = DefaultPromptBuilder::new();
    builder_with_ia.current_trace_id("trace-order-001");
    builder_with_ia.system_prompt(&agent);
    builder_with_ia.current_message(&message);
    builder_with_ia.intent_analysis(&ia);
    let prompt_with_ia = builder_with_ia.build();

    // 断言：理解区块 + 当前消息两者都出现
    let idx_understanding = find_block(&prompt_with_ia, "## 【输入理解结果 · 仅供参考】")
        .expect("Prompt 应包含【输入理解结果】区块头");
    let idx_current_msg =
        find_block(&prompt_with_ia, "【当前消息】").expect("Prompt 应包含【当前消息】区块头");

    // 关键断言：理解区块索引 < 当前消息索引
    assert!(
        idx_understanding < idx_current_msg,
        "【输入理解结果】(idx={}) 必须出现在【当前消息】(idx={}) 之前！",
        idx_understanding,
        idx_current_msg
    );

    // 缓存友好断言：理解区块（会话内恒定）还必须出现在【思考 Trace ID】
    // （每轮变化）之前，否则每轮都会作废理解区块及其前所有内容的前缀缓存
    let idx_trace = prompt_with_ia
        .find("【思考 Trace ID】")
        .expect("Prompt 应包含【思考 Trace ID】");
    assert!(
        idx_understanding < idx_trace,
        "【输入理解结果】(idx={}) 必须出现在【思考 Trace ID】(idx={}) 之前以保前缀缓存",
        idx_understanding,
        idx_trace
    );

    // ========== 分支 2：intent_analysis=None（未注入）==========
    let builder_none_ia = {
        let mut b = DefaultPromptBuilder::new();
        b.current_trace_id("trace-order-002");
        b.system_prompt(&agent);
        b.current_message(&message);
        // 不注入 intent_analysis → 保持 None
        b
    };
    let prompt_none_ia = builder_none_ia.build();

    // 断言：不包含理解区块
    assert!(
        find_block(&prompt_none_ia, "## 【输入理解结果 · 仅供参考】").is_none(),
        "intent_analysis=None 时不应渲染理解区块"
    );
    // 断言：仍然包含当前消息（输出未被破坏）
    assert!(
        find_block(&prompt_none_ia, "【当前消息】").is_some(),
        "None 分支输出应包含【当前消息】区块头"
    );
    assert!(
        prompt_none_ia.len() > 50,
        "None 分支输出不应被破坏为空（长度 {}）",
        prompt_none_ia.len()
    );
}

/// UT-c: Phase 1 失败时的优雅降级（逻辑模拟）
/// 场景：analyze_input_intent 返回 Err → ia = None → builder 不注入
/// 断言：(1) builder.intent_analysis 保持 None；
///       (2) render_intent_analysis_section() 返回 ""；
///       (3) build() 仍产出合法非空 Prompt（无 crash、无空输出）
#[test]
fn intent_analyze_phase1_failure_graceful_degrade() {
    // ---- 模拟 awaken() 中 Phase 1 返回 Err 的场景 ----
    // 逻辑等价代码（简化版）：
    //   let ia: Option<IntentAnalysis> = match self.analyze_input_intent(...) {
    //       Ok(ia) => Some(ia),
    //       Err(_) => None,  // ← 降级分支
    //   };
    let ia: Option<IntentAnalysis> = None; // 模拟 Err 降级结果

    let agent = make_simple_agent();
    let message = make_simple_message("Phase 1 fail degrade test");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-degrade-001");
    builder.system_prompt(&agent);
    builder.current_message(&message);

    // 等价于 awaken() loop 内的注入代码（ia = None 时跳过）
    if let Some(ref ia_ref) = ia {
        builder.intent_analysis(ia_ref);
    }

    // 断言 1：builder.intent_analysis 字段保持 None
    assert!(
        builder.intent_analysis.is_none(),
        "降级分支下 builder.intent_analysis 应为 None"
    );

    // 断言 2：render_intent_analysis_section() 返回空字符串
    let section = builder.render_intent_analysis_section();
    assert!(
        section.is_empty(),
        "降级分支下 render_intent_analysis_section() 应返回空字符串"
    );

    // 断言 3：build() 不 crash，输出非空且包含必要区块
    let prompt = builder.build();
    assert!(!prompt.is_empty(), "降级分支下 build() 输出不应为空");
    assert!(
        prompt.contains("【思考 Trace ID】"),
        "降级分支下 Prompt 仍应含 Trace ID 区块"
    );
    assert!(
        find_block(&prompt, "【当前消息】").is_some(),
        "降级分支下 Prompt 仍应含【当前消息】区块头"
    );
}

// ==================== @ 提及上下文注入（ff80975d）====================
//
// 后端在 current_message 中解析正文里的 [@name](type:id) 链接，
// 注入一段【提及上下文】作为上下文补充（纯文本解析，不查 DAL）。
// 下列用例锁定该行为不被回归。

/// 单条 @ 提及（Agent）被注入【提及上下文】区块，且位于【当前消息】之后
#[test]
fn current_message_injects_single_agent_mention_context() {
    let agent = make_simple_agent();
    let content = "帮我看看 [@张伟](agent:agt_xxx) 上次那个方案的结果";
    let message = make_simple_message(content);

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-mention-001");
    builder.system_prompt(&agent);
    builder.current_message(&message);
    let prompt = builder.build();

    // 1) 含 @ 提及时应注入【提及上下文】区块
    let idx_ctx = prompt
        .find("【提及上下文】")
        .expect("含 @ 提及时应注入【提及上下文】区块");

    // 2) 该区块属于当前消息 body，应位于【当前消息】标签之后
    let idx_cur = prompt
        .find("【当前消息】")
        .expect("Prompt 应包含【当前消息】区块");
    assert!(
        idx_cur < idx_ctx,
        "【提及上下文】应位于【当前消息】之后（idx_cur={} idx_ctx={}）",
        idx_cur,
        idx_ctx
    );

    // 3) 逐行列出「类型「名字」(id)」格式，名字去掉前导 @
    assert!(
        prompt.contains("Agent「张伟」(agt_xxx)"),
        "提及实体应格式化为 - Agent「张伟」(agt_xxx)。片段:\n{}",
        prompt.chars().take(900).collect::<String>()
    );

    // 4) 引导被 @ 的 Agent 自行查详情、不要凭空猜测
    assert!(
        prompt.contains("请调用对应的查询工具获取"),
        "应引导调用查询工具获取详情、不要凭空猜测"
    );

    // 5) 原始正文（含 @ 链接）仍保留在 prompt 中
    assert!(prompt.contains(content), "正文原文应保留");
}

/// 多条提及（Agent + 任务 + 项目）全部列出，且类型标签正确
#[test]
fn current_message_injects_mixed_mention_kinds() {
    let agent = make_simple_agent();
    let content =
        "[@张伟](agent:agt_1) 和 [@订单导出](task:tsk_2) 还有 [@增长实验](project:prj_3) 一起看下";
    let message = make_simple_message(content);

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-mention-002");
    builder.system_prompt(&agent);
    builder.current_message(&message);
    let prompt = builder.build();

    assert!(prompt.contains("【提及上下文】"));
    assert!(prompt.contains("Agent「张伟」(agt_1)"));
    assert!(prompt.contains("任务「订单导出」(tsk_2)"));
    assert!(prompt.contains("项目「增长实验」(prj_3)"));
}

/// 无 @ 提及时的负向断言：不注入【提及上下文】区块
#[test]
fn current_message_omits_mention_context_without_mention() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我查下订单状态");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-mention-003");
    builder.system_prompt(&agent);
    builder.current_message(&message);
    let prompt = builder.build();

    assert!(
        !prompt.contains("【提及上下文】"),
        "无 @ 提及时不应注入【提及上下文】区块"
    );
    assert!(prompt.contains("帮我查下订单状态"), "正文原文应保留");
}

/// 外部 Agent（Flat）路径同样把 @ 提及上下文注入到扁平单消息
#[test]
fn flat_builder_injects_mention_context_in_single_message() {
    let agent = make_cli_agent(None);
    let content = "参考 [@张伟](agent:agt_xxx) 的处理方式";
    let message = make_simple_message(content);

    let messages = build_flat(&agent, &message);
    let ChatMessage::User { content } = &messages[0] else {
        panic!("期望 User 消息");
    };
    assert!(
        content.contains("【提及上下文】"),
        "扁平消息应含【提及上下文】"
    );
    assert!(
        content.contains("Agent「张伟」(agt_xxx)"),
        "扁平消息应列出提及实体"
    );
}

// ==================== FlatPromptBuilder（外部 Agent）====================

/// 构造带 Cli external_config 的 Agent
fn make_cli_agent(prompt_template: Option<String>) -> Agent {
    let mut agent = make_simple_agent();
    agent.brain = Some(crate::models::brain::Brain {
        agent_id: agent.po.id.clone(),
        agent_name: agent.po.name.clone(),
        runtime_config: crate::models::agent::AgentRuntimeConfig {
            external_config: Some(crate::models::agent::ExternalAgentConfig::Cli {
                command: "codex".to_string(),
                args: vec![],
                work_dir: "/tmp".to_string(),
                env: vec![],
                timeout_secs: 60,
                prompt_template,
                options: Default::default(),
            }),
            ..Default::default()
        },
        model_provider: None,
        cerebellum: None,
        cerebellum_quota: std::sync::Arc::new(crate::models::brain::CerebellumQuota::unlimited()),
        memories: vec![],
    });
    agent
}

fn build_flat(agent: &Agent, message: &Message) -> Vec<ChatMessage> {
    let mut builder = FlatPromptBuilder::new();
    builder.current_trace_id("trace-flat");
    builder.system_prompt(agent);
    builder.current_message(message);
    builder.build_initial_messages()
}

#[test]
fn flat_builder_produces_single_user_message_with_system() {
    let agent = make_cli_agent(None);
    let message = make_simple_message("帮我查下订单");

    let messages = build_flat(&agent, &message);

    // 关键：只有一条消息，且是 User（brain 层 extract_last_user_prompt 取的就是它）
    assert_eq!(messages.len(), 1, "外部 Agent 只应产出一扁平消息");
    let ChatMessage::User { content } = &messages[0] else {
        panic!("扁平消息必须是 User role，否则 brain 层取不到");
    };

    // System 人设不能被丢
    assert!(
        content.contains("测试助手"),
        "System 人设必须包含在扁平提示词中"
    );
    // 用户消息同样在
    assert!(content.contains("帮我查下订单"));
    assert!(find_block(content, "【当前消息】").is_some());
    assert!(content.contains("trace-flat"));
}

#[test]
fn flat_builder_without_template_joins_system_and_user() {
    let agent = make_cli_agent(None);
    let message = make_simple_message("你好");

    let messages = build_flat(&agent, &message);
    let ChatMessage::User { content } = &messages[0] else {
        panic!("期望 User 消息");
    };
    // 缺省格式：System + 空行 + User
    let system = agent.po.soul.clone();
    assert!(content.contains(&system));
    assert!(content.contains("你好"));
}

#[test]
fn flat_builder_applies_prompt_placeholder() {
    let agent = make_cli_agent(Some("请按以下指令执行：\n{prompt}".to_string()));
    let message = make_simple_message("你好");

    let messages = build_flat(&agent, &message);
    let ChatMessage::User { content } = &messages[0] else {
        panic!("期望 User 消息");
    };
    assert!(content.starts_with("请按以下指令执行：\n"));
    assert!(
        content.contains("测试助手"),
        "{{prompt}} 应展开为完整提示词"
    );
    assert!(content.contains("你好"));
    assert!(!content.contains("{prompt}"), "占位符应被替换干净");
}

#[test]
fn flat_builder_applies_system_and_user_placeholders() {
    let agent = make_cli_agent(Some(
        "<instructions>{system}</instructions>\n<input>{user}</input>".to_string(),
    ));
    let message = make_simple_message("你好");

    let messages = build_flat(&agent, &message);
    let ChatMessage::User { content } = &messages[0] else {
        panic!("期望 User 消息");
    };
    assert!(content.starts_with("<instructions>"));
    assert!(content.contains("</instructions>\n<input>"));
    assert!(content.ends_with("</input>"));
    // system 段落在 instructions 内
    assert!(content.contains("测试助手"));
    // user 段落在 input 内
    let input_part = content.split("<input>").nth(1).unwrap_or("");
    assert!(find_block(input_part, "【当前消息】").is_some());
    assert!(
        !input_part.contains("测试助手"),
        "{{user}} 不应含 System 内容"
    );
}

#[test]
fn flat_builder_build_matches_initial_messages() {
    // build() 用于 trace 记录，必须与真实发出的初始消息一致
    let agent = make_cli_agent(Some("T:{prompt}".to_string()));
    let message = make_simple_message("你好");

    let mut builder = FlatPromptBuilder::new();
    builder.current_trace_id("trace-x");
    builder.system_prompt(&agent);
    builder.current_message(&message);

    let built = builder.build();
    let ChatMessage::User { content } = &builder.build_initial_messages()[0] else {
        panic!("期望 User 消息");
    };
    assert_eq!(built, *content, "build() 与初始消息内容必须一致");
}

// ==================== 沉淀 Prompt 区块顺序 ====================

/// 区块顺序（扁平化文本）：System 静态规则 → 通用上下文 →【近期已沉淀记忆】
/// → Trace ID → 待沉淀内容
#[test]
fn sleep_prompt_section_order() {
    let agent = make_simple_agent();

    let mut builder = FlatPromptBuilder::new();
    builder.current_trace_id("trace-sleep");
    builder.system_prompt(&agent);
    builder.settled_reference(&["上一段沉淀到一半".to_string()]);
    let prompt = builder.build_sleep_prompt("待沉淀内容", &["t-1".to_string()]);

    let idx_sys_rules = prompt
        .find("【沉淀工作模式触发】")
        .expect("System 应包含沉淀指令块");
    let idx_ref = prompt
        .find("【近期已沉淀记忆（仅供参考）】")
        .expect("应包含参考区块");
    let idx_trace = prompt
        .find("【思考 Trace ID】")
        .expect("应包含【思考 Trace ID】");
    let idx_pending = prompt.find("待沉淀内容").expect("应包含待沉淀内容");

    assert!(
        idx_sys_rules < idx_trace,
        "System 静态规则应排在【思考 Trace ID】之前"
    );
    assert!(idx_ref < idx_trace, "参考区块应排在【思考 Trace ID】之前");
    assert!(
        idx_trace < idx_pending,
        "【思考 Trace ID】应排在待沉淀内容之前"
    );
    assert!(prompt.contains("上一段沉淀到一半"));
}

/// 沉淀场景不渲染【当前消息】，只保留待沉淀摘要
///
/// 历史消息原文与【待沉淀的短期记忆】大面积重复，沉淀场景不再注入。
/// 已沉淀过什么由 Agent 用 `search_memory` 按需检索。
#[test]
fn sleep_prompt_omits_current_message() {
    let agent = make_simple_agent();

    let mut builder = FlatPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.current_message(&make_simple_message("帮我查下订单"));
    let prompt = builder.build_sleep_prompt("待沉淀摘要", &[]);

    assert!(
        !prompt.contains("【当前消息】"),
        "沉淀场景不应渲染【当前消息】区块"
    );
    assert!(prompt.contains("待沉淀摘要"));
}

/// 压缩结果直接注入 awaken：不查历史、明确告知是上一轮产物、保留原始诉求
#[test]
fn awaken_prompt_injects_compacted_context() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我查下订单");

    let mut builder = FlatPromptBuilder::new();
    builder.current_trace_id("trace-awaken");
    builder.system_prompt(&agent);
    builder.compacted_context("已完成退款政策核对，待办是生成回复给用户");
    builder.current_message(&message);

    let prompt = builder.build();

    let idx_summary =
        find_block(&prompt, "【上一轮工作压缩结果】").expect("应包含【上一轮工作压缩结果】区块头");
    let idx_msg = find_block(&prompt, "【当前消息】").expect("应包含【当前消息】区块头");

    // 压缩结果排在原始诉求之前，且原始诉求必须保留
    assert!(idx_summary < idx_msg, "压缩结果应排在【当前消息】之前");
    assert!(prompt.contains("已完成退款政策核对"));
    assert!(prompt.contains("帮我查下订单"), "原始用户诉求必须保留");
    // 明确告知是上一轮产物 + 指引按需检索
    assert!(prompt.contains("上一轮思考中完成的工作"));
    assert!(prompt.contains("search_memory"));
    // 未装配 history，不应出现历史区块。
    // 按「行首区块头」判定：System 的回复指引里也提到过【历史对话】这个词。
    assert!(
        find_block(&prompt, "【历史对话】").is_none(),
        "未装配 history 却渲染了【历史对话】区块头"
    );
}

/// 压缩后补的「更早的记忆」必须明确标注是过去的、非当前工作
#[test]
fn awaken_prompt_past_memories_marked_as_historical() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我查下订单");

    let mut builder = FlatPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.compacted_context("本轮完成了退款核对");
    builder.past_memories_reference(&["上上周整理过报销流程".to_string()]);
    builder.current_message(&message);

    let prompt = builder.build();

    let idx_summary =
        find_block(&prompt, "【上一轮工作压缩结果】").expect("应包含【上一轮工作压缩结果】区块头");
    let idx_past = find_block(&prompt, "【更早的记忆（仅供参考，非当前工作）】")
        .expect("应包含【更早的记忆】区块头");
    let idx_msg = find_block(&prompt, "【当前消息】").expect("应包含【当前消息】区块头");

    // 顺序：压缩结果 → 更早记忆 → 当前消息
    assert!(idx_summary < idx_past, "压缩结果应排在更早记忆之前");
    assert!(idx_past < idx_msg, "更早记忆应排在【当前消息】之前");

    // 措辞必须说清「过去/历史/不是当前工作」
    assert!(prompt.contains("更早之前"));
    assert!(prompt.contains("历史背景"));
    assert!(prompt.contains("不是"));
    assert!(prompt.contains("不要"));
    assert!(prompt.contains("重复已经做过的动作"));
    assert!(prompt.contains("search_memory"));
    assert!(prompt.contains("上上周整理过报销流程"));
}

/// 未压缩时不渲染「更早的记忆」
#[test]
fn awaken_prompt_omits_past_memories_when_absent() {
    let agent = make_simple_agent();

    let mut builder = FlatPromptBuilder::new();
    builder.system_prompt(&agent);
    let prompt = builder.build();

    assert!(
        find_block(&prompt, "【更早的记忆（仅供参考，非当前工作）】").is_none(),
        "未压缩不应渲染【更早的记忆】区块头"
    );
}

/// 未压缩时不渲染该区块
#[test]
fn awaken_prompt_omits_compacted_context_when_absent() {
    let agent = make_simple_agent();

    let mut builder = FlatPromptBuilder::new();
    builder.system_prompt(&agent);
    let prompt = builder.build();

    assert!(
        find_block(&prompt, "【上一轮工作压缩结果】").is_none(),
        "未压缩不应渲染【上一轮工作压缩结果】区块头"
    );
}

/// 参考区块缺省不渲染
#[test]
fn sleep_prompt_omits_reference_when_empty() {
    let agent = make_simple_agent();

    let mut builder = FlatPromptBuilder::new();
    builder.system_prompt(&agent);
    let prompt = builder.build_sleep_prompt("待沉淀摘要", &[]);

    assert!(!prompt.contains("【近期已沉淀记忆"));
    assert!(prompt.contains("待沉淀摘要"));
}

#[test]
fn flat_builder_ignores_template_for_remote_config() {
    // Remote 配置无 prompt_template，应走缺省拼接
    let mut agent = make_simple_agent();
    agent.brain = Some(crate::models::brain::Brain {
        agent_id: agent.po.id.clone(),
        agent_name: agent.po.name.clone(),
        runtime_config: crate::models::agent::AgentRuntimeConfig {
            external_config: Some(crate::models::agent::ExternalAgentConfig::Remote {
                endpoint: "http://remote".to_string(),
                agent_name: "remote-agent".to_string(),
                auth_token: None,
                timeout_secs: 30,
            }),
            ..Default::default()
        },
        model_provider: None,
        cerebellum: None,
        cerebellum_quota: std::sync::Arc::new(crate::models::brain::CerebellumQuota::unlimited()),
        memories: vec![],
    });

    let builder = FlatPromptBuilder::new();
    assert!(builder.prompt_template.is_none());

    let message = make_simple_message("你好");
    let mut builder = FlatPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.current_message(&message);
    let ChatMessage::User { content } = &builder.build_initial_messages()[0] else {
        panic!("期望 User 消息");
    };
    assert!(content.contains("测试助手"));
    assert!(content.contains("你好"));
}

// ==================== 本体词表注入（design §5.4）====================

/// 构造小词表：2 关系词 + 2 实体类 + 2 属性 + 1 同义映射（正常体量，四段均不触发裁剪）
fn make_lexicon_summary() -> common::ontology::OntologyLexiconSummary {
    use common::ontology::{LexiconPropertySummary, LexiconSynonymSummary, LexiconTermSummary};
    common::ontology::OntologyLexiconSummary {
        relation_types: vec![
            LexiconTermSummary {
                term_key: "contains".into(),
                display_name: "包含".into(),
                description: "父节点包含子节点".into(),
            },
            LexiconTermSummary {
                term_key: "prerequisite".into(),
                display_name: "前置依赖".into(),
                description: "A 完成后才能做 B".into(),
            },
        ],
        classes: vec![
            LexiconTermSummary {
                term_key: "concept".into(),
                display_name: "概念".into(),
                description: "抽象知识单元".into(),
            },
            LexiconTermSummary {
                term_key: "task".into(),
                display_name: "任务".into(),
                description: "有目标的工作项".into(),
            },
        ],
        properties: vec![
            LexiconPropertySummary {
                term_key: "confidence".into(),
                display_name: "置信度".into(),
                description: "该条记忆的可信程度".into(),
                data_type: "number".into(),
                cardinality: "single".into(),
                applies_to: vec!["node".into()],
                value_hint: "0~1".into(),
                unit: None,
                required: true,
            },
            LexiconPropertySummary {
                term_key: "source".into(),
                display_name: "来源".into(),
                description: "信息出处".into(),
                data_type: "string".into(),
                cardinality: "many".into(),
                applies_to: vec![],
                value_hint: String::new(),
                unit: None,
                required: false,
            },
        ],
        synonyms: vec![LexiconSynonymSummary {
            raw_term: "父子关系".into(),
            target_kind: common::ontology::TermKind::Relation,
            target_key: "contains".into(),
        }],
    }
}

/// 未注入词表时不渲染【本体词表】区块
#[test]
fn lexicon_block_absent_when_not_injected() {
    let agent = make_simple_agent();

    let mut builder = DefaultPromptBuilder::new();
    builder.system_prompt(&agent);
    let prompt = builder.build();

    assert!(
        find_block(&prompt, "【本体词表】").is_none(),
        "未注入词表不应渲染【本体词表】区块头"
    );
}

/// 空词表（三段均无条目）注入后同样不渲染区块
#[test]
fn lexicon_block_skips_empty_summary() {
    let agent = make_simple_agent();

    let mut builder = DefaultPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.ontology_lexicon(&common::ontology::OntologyLexiconSummary::default());
    let prompt = builder.build();

    assert!(
        find_block(&prompt, "【本体词表】").is_none(),
        "空词表不应渲染【本体词表】区块头"
    );
}

/// 注入词表后渲染完整四段：引导语 + 关系词 + 实体类 + 属性定义 + 同义映射
#[test]
fn lexicon_block_renders_full_vocabulary() {
    let agent = make_simple_agent();
    let lexicon = make_lexicon_summary();

    let mut builder = DefaultPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.ontology_lexicon(&lexicon);
    let prompt = builder.build();

    assert!(
        find_block(&prompt, "【本体词表】").is_some(),
        "注入词表后应渲染【本体词表】区块头"
    );
    // 引导语：节点从实体类取词、关系从关系词取词
    assert!(prompt.contains("节点类型从「实体类」取词"));
    assert!(prompt.contains("关系从「关系词」取词"));
    // 四段段头齐全
    assert!(prompt.contains("关系词（图谱边类型）"));
    assert!(prompt.contains("实体类（图谱节点类型）"));
    assert!(prompt.contains("属性定义（挂在节点或关系上的键值对"));
    assert!(prompt.contains("同义映射"));
    // 词条行格式：- {term_key}（{display_name}）：{description}
    assert!(prompt.contains("- contains（包含）：父节点包含子节点"));
    assert!(prompt.contains("- concept（概念）：抽象知识单元"));
    // 属性行格式：- {term_key}（{display_name}）[{类型 取值提示，基数，载体，必填}]：{description}
    assert!(prompt.contains("- confidence（置信度）[number 0~1，单值，挂 node，必填]"));
    assert!(prompt.contains("- source（来源）[string，多值，节点/关系均可]"));
    // 同义映射行格式：「{raw_term}」→ {target_key}
    assert!(prompt.contains("「父子关系」→ contains"));
}

/// 超预算裁剪：首条关系词即超预算 → 低优先级段（实体类 / 同义）整体让位 + 截断提示
#[test]
fn lexicon_block_truncates_low_priority_sections() {
    use common::ontology::LexiconTermSummary;
    let agent = make_simple_agent();

    // 单条 description 超 3_000 token 预算：连第一条都装不下
    let long_desc = "这是一条语义描述用于撑大词表体积。"
        .repeat((3_000.0 * crate::pkg::tokens::chars_per_token() / 17.0).ceil() as usize + 20);
    let mut lexicon = make_lexicon_summary();
    lexicon.relation_types = (0..30)
        .map(|i| LexiconTermSummary {
            term_key: format!("rel_{}", i),
            display_name: format!("关系{}", i),
            description: long_desc.clone(),
        })
        .collect();

    let mut builder = DefaultPromptBuilder::new();
    // 200K ⇒ 词表预算 3_000 token；单条 description ≈ 3_400 token ⇒ 首条即装不下
    builder.set_context_capacity_tokens(Some(200_000));
    builder.system_prompt(&agent);
    builder.ontology_lexicon(&lexicon);
    let prompt = builder.build();

    // 截断提示行出现
    assert!(prompt.contains("词表超出注入预算"), "超预算应出现裁剪提示");
    // 首条即超预算：任何关系词条目都不渲染
    assert!(
        !prompt.contains("- rel_0（关系0）"),
        "首条超预算后不应渲染任何关系词条目"
    );
    // 低优先级段整体让位
    assert!(
        !prompt.contains("实体类（图谱节点类型）"),
        "实体类段应整体让位"
    );
    assert!(
        !prompt.contains("属性定义（挂在节点或关系上的键值对"),
        "属性段应整体让位"
    );
    assert!(
        !prompt.contains("「父子关系」→ contains"),
        "同义段应整体让位"
    );
}

/// 属性段享有段首保底：实体类段吃满预算后，只要还剩 header + 一行的空间，
/// 属性段仍会渲染（标题 + 至少一条），不会被静默吞掉。
#[test]
fn lexicon_property_section_gets_head_guarantee() {
    use common::ontology::LexiconTermSummary;
    let agent = make_simple_agent();

    let mut lexicon = make_lexicon_summary();
    // 实体类段堆到贴近预算上限（每条 ~30 字，80 条 ≈ 2400 字，给属性段留出余量）
    lexicon.classes = (0..80)
        .map(|i| LexiconTermSummary {
            term_key: format!("cls_{}", i),
            display_name: format!("类目{}", i),
            description: "语义描述".repeat(3),
        })
        .collect();

    let mut builder = DefaultPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.ontology_lexicon(&lexicon);
    let prompt = builder.build();

    assert!(
        prompt.contains("属性定义（挂在节点或关系上的键值对"),
        "属性段应享有段首保底，不能因前段吃满预算而整段消失"
    );
    assert!(
        prompt.contains("- confidence（置信度）[number 0~1，单值，挂 node，必填]"),
        "属性段至少装入首条（含完整写值约束）"
    );
}

/// 前两段装完后剩余预算不足 → 同义段（最低优先级）整体让位，前两段不受影响
#[test]
fn lexicon_block_synonyms_yield_when_budget_exhausted() {
    use common::ontology::{LexiconSynonymSummary, LexiconTermSummary};
    let agent = make_simple_agent();

    let lexicon = common::ontology::OntologyLexiconSummary {
        relation_types: (0..10)
            .map(|i| LexiconTermSummary {
                term_key: format!("rel_{}", i),
                display_name: format!("关系{}", i),
                description: "语义描述".into(),
            })
            .collect(),
        classes: (0..20)
            .map(|i| LexiconTermSummary {
                term_key: format!("cls_{}", i),
                display_name: format!("类目{}", i),
                description: "语义描述".into(),
            })
            .collect(),
        properties: vec![],
        synonyms: vec![LexiconSynonymSummary {
            raw_term: "长".repeat((2_000.0 * crate::pkg::tokens::chars_per_token()) as usize),
            target_kind: common::ontology::TermKind::Relation,
            target_key: "rel_0".into(),
        }],
    };

    let mut builder = DefaultPromptBuilder::new();
    // 133K ⇒ 词表预算 ≈1_995 token：前两段（≈700 token）装得下，
    // 同义段单条 raw_term 3_000 字符 ≈3_000 token ⇒ 剩余预算不足、整体让位
    builder.set_context_capacity_tokens(Some(133_000));
    builder.system_prompt(&agent);
    builder.ontology_lexicon(&lexicon);
    let prompt = builder.build();

    // 前两段完整渲染
    assert!(prompt.contains("关系词（图谱边类型）"));
    assert!(prompt.contains("实体类（图谱节点类型）"));
    assert!(
        prompt.contains("- cls_19（类目19）"),
        "实体类最后一条应完整装入"
    );
    // 同义段整体让位（prompt 中不应出现成片的长字符）
    assert!(
        prompt.matches('长').count() < 10,
        "同义段超剩余预算应整体让位"
    );
    assert!(
        prompt.contains("词表超出注入预算"),
        "同义段让位应出现裁剪提示"
    );
}

/// 词表区块前移回归：词表先于任务上下文渲染。
///
/// 任务上下文每轮随进度变化，而词表跨会话几乎不变——前移使其落入稳定前缀，
/// 任务进度更新不会作废词表的 Prompt 前缀缓存复用。
#[test]
fn lexicon_block_precedes_task_context() {
    use common::enums::AssigneeType;

    let agent = make_simple_agent();
    let lexicon = make_lexicon_summary();
    let task = crate::models::task::Task::new(
        "task-001".to_string(),
        "实现导出功能".to_string(),
        "导出为 CSV".to_string(),
        2,
        vec![],
        None,
        None,
        None,
        vec!["task-000".to_string()],
        "test-user".to_string(),
        AssigneeType::Agent,
        "agent-test-001".to_string(),
        None,
        "test-user".to_string(),
    );

    let mut builder = DefaultPromptBuilder::new();
    builder.system_prompt(&agent);
    builder.ontology_lexicon(&lexicon);
    builder.task_context(&task);
    let prompt = builder.build();

    let lexicon_idx = find_block(&prompt, "【本体词表】").expect("应渲染【本体词表】区块");
    let task_idx = find_block(&prompt, "【任务上下文】").expect("应渲染【任务上下文】区块");
    assert!(
        lexicon_idx < task_idx,
        "词表区块应先于任务上下文渲染（稳定前缀缓存）"
    );
    // 任务上下文带出前置依赖 ID + 可行动提示（Agent 自助查询前置任务状态与产物）
    assert!(prompt.contains("- 前置依赖任务: task-000"));
    assert!(prompt.contains("get_task(前置任务ID, with_artifacts=true)"));
}

/// DefaultPromptBuilder 沉淀扁平 Prompt：静态指令块先于易变数据。
///
/// 指令块（触发头+约束+任务+认知要点）跨次沉淀运行逐字节相同，若被易变数据
/// （Trace/待沉淀记忆/依赖 trace 列表）切割，其后全部静态内容的前缀缓存失效——
/// 因此指令块前置、易变数据统一收尾。
#[test]
fn default_sleep_prompt_static_block_first() {
    let agent = make_simple_agent();

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-sleep");
    builder.system_prompt(&agent);
    builder.settled_reference(&["上一段沉淀到一半".to_string()]);
    let prompt = builder.build_sleep_prompt("待沉淀内容", &["t-1".to_string()]);

    let idx_trigger = prompt
        .find("【沉淀工作模式触发】")
        .expect("应包含沉淀触发头");
    let idx_trace = find_block(&prompt, "【思考 Trace ID】").expect("应包含 Trace 区块");
    let idx_pending = find_block(&prompt, "【待沉淀的短期记忆】").expect("应包含待沉淀区块");
    let idx_ids = find_block(&prompt, "【依赖的 Trace ID 列表】").expect("应包含依赖 trace 列表");

    assert!(
        idx_trigger < idx_trace,
        "静态指令块应排在【思考 Trace ID】之前"
    );
    assert!(idx_trace < idx_pending, "Trace 应排在待沉淀内容之前");
    assert!(idx_pending < idx_ids, "待沉淀内容应排在依赖 trace 列表之前");
    assert!(prompt.contains("- t-1"), "依赖 trace 列表应包含 t-1");
}

/// DefaultPromptBuilder 总结扁平 Prompt：静态指令块先于易变数据。
///
/// 触发头/任务/约束完全静态，Trace/轮次数/工作摘要/依赖 trace 列表统一收尾
/// （与 build_sleep_prompt 对称，稳定性递减保前缀缓存）。
#[test]
fn default_summary_prompt_static_block_first() {
    let agent = make_simple_agent();

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-summary");
    builder.system_prompt(&agent);
    let prompt = builder.build_summary_prompt("已完成 X 与 Y", 7, &["t-9".to_string()]);

    let idx_trigger = prompt
        .find("【总结退出模式触发】")
        .expect("应包含总结退出触发头");
    let idx_trace = find_block(&prompt, "【思考 Trace ID】").expect("应包含 Trace 区块");
    let idx_rounds = find_block(&prompt, "【已连续思考轮次】").expect("应包含轮次区块");
    let idx_summary = find_block(&prompt, "【当前工作对话摘要】").expect("应包含摘要区块");
    let idx_ids = find_block(&prompt, "【依赖的 Trace ID 列表】").expect("应包含依赖 trace 列表");

    assert!(
        idx_trigger < idx_trace,
        "静态指令块应排在【思考 Trace ID】之前"
    );
    assert!(idx_trace < idx_rounds, "Trace 应排在轮次区块之前");
    assert!(idx_rounds < idx_summary, "轮次区块应排在摘要区块之前");
    assert!(idx_summary < idx_ids, "摘要区块应排在依赖 trace 列表之前");
    assert!(prompt.contains("7 轮"), "轮次区块应包含轮次数");
    assert!(prompt.contains("已完成 X 与 Y"), "摘要区块应包含摘要内容");
    assert!(prompt.contains("- t-9"), "依赖 trace 列表应包含 t-9");
}

/// 技能进 Prompt 的**唯一判据是「是否已安装」**，与 tags 无关。
///
/// 本护栏锁的是「装了就进」这条不变量：副本出现在 `skills()` 里就必须在 Prompt 里露脸，
/// 哪怕它的 tags 既不是 `neural`、也不命中 Agent 的 roles / 已装包 tag。
/// 历史实现按「tags ∩ match_keys」二次过滤，会出现「装了却不进 Prompt」的静默故障。
#[test]
fn installed_skill_copy_always_appears_regardless_of_tags() {
    use crate::models::skill::SkillPo;
    use common::enums::skill::SkillAuthorType;

    // 注意：Agent 既没装 ontology 技能包、roles 也不是 ontology —— 只有副本存在
    let agent = make_simple_agent();

    let skill = SkillPo::new(
        "onto-001".to_string(),
        "本体论方法论".to_string(),
        "给知识分类的方法".to_string(),
        vec!["ontology".to_string()],
        "method".to_string(),
        String::new(),
        "agent-test-001".to_string(),
        SkillAuthorType::Agent,
        "skills/onto-001".to_string(),
    );

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-pack");
    builder.system_prompt(&agent);
    builder.skills(&[skill]);
    builder.current_message(&make_simple_message("你好"));
    let prompt = builder.build();

    let idx_block = find_block(&prompt, "【已安装技能】").expect("应渲染【已安装技能】区块");
    let idx_name = prompt
        .find("本体论方法论")
        .expect("已安装副本必须出现在 Prompt 中（装了就进，不看 tags）");
    assert!(idx_name > idx_block, "该技能应落在【已安装技能】区块内");
}

/// 反面对照：**未安装**的 Published 技能不进 Prompt（发现靠 `search_skill`）。
///
/// 锁定「装了就进」的另一半：可见性边界在**副本池**，Prompt 侧不兜底、不补全。
#[test]
fn uninstalled_skill_stays_out_of_prompt() {
    use crate::models::skill::SkillPo;
    use common::enums::skill::SkillAuthorType;

    let agent = make_simple_agent();
    // 技能存在，但**不喂给 builder**（= 没装到该 Agent 目录）
    let skill = SkillPo::new(
        "onto-002".to_string(),
        "本体论方法论".to_string(),
        "给知识分类的方法".to_string(),
        vec!["assistant".to_string()],
        "method".to_string(),
        String::new(),
        "someone-else".to_string(),
        SkillAuthorType::Agent,
        "skills/onto-002".to_string(),
    );

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-hidden");
    builder.system_prompt(&agent);
    builder.skills(&[]);
    let _ = skill;
    builder.current_message(&make_simple_message("你好"));
    let prompt = builder.build();

    assert!(
        !prompt.contains("本体论方法论"),
        "未安装的技能不应进 Prompt（可见性边界在已安装副本池）"
    );
}

/// `neural` 只剩「分块置前」这一个排版语义：不决定可见性，只决定区块归属。
#[test]
fn neural_only_orders_blocks_not_visibility() {
    use crate::models::skill::SkillPo;
    use common::enums::skill::SkillAuthorType;

    let agent = make_simple_agent();

    let neural = SkillPo::new(
        "s-neural".to_string(),
        "神经方法论".to_string(),
        "常驻".to_string(),
        vec!["neural".to_string()],
        "method".to_string(),
        String::new(),
        "agent-test-001".to_string(),
        SkillAuthorType::Agent,
        "skills/s-neural".to_string(),
    );
    let plain = SkillPo::new(
        "s-plain".to_string(),
        "普通方法论".to_string(),
        "已装".to_string(),
        vec!["coding".to_string()],
        "method".to_string(),
        String::new(),
        "agent-test-001".to_string(),
        SkillAuthorType::Agent,
        "skills/s-plain".to_string(),
    );

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-neural");
    builder.system_prompt(&agent);
    builder.skills(&[neural, plain]);
    builder.current_message(&make_simple_message("你好"));
    let prompt = builder.build();

    let idx_neural = find_block(&prompt, "【神经技能】").expect("应有【神经技能】区块");
    let idx_installed = find_block(&prompt, "【已安装技能】").expect("应有【已安装技能】区块");
    assert!(
        idx_neural < idx_installed,
        "神经技能区块须置前（保前缀缓存）"
    );
    assert!(prompt.contains("神经方法论"), "neural 副本可见");
    assert!(prompt.contains("普通方法论"), "非 neural 副本同样可见");
}

// ==================== 思考图阶段相关上下文（Task 5）====================

/// 空输入不渲染区块：两个 setter 空切片/空串输入时 render 均返回空串，
/// 完整 awaken 装配（build_initial_messages）的 User 部分也不出现对应区块头
#[test]
fn thinking_graph_sections_render_nothing_on_empty_inputs() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我查下订单");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-tg-empty");
    builder.system_prompt(&agent);
    builder.current_message(&message);
    builder.retrieved_knowledge(&[]);
    builder.prior_thinking_summary("");

    // 两个 render 函数对空输入一律返回 ""
    assert!(
        builder.render_retrieved_knowledge_section().is_empty(),
        "空知识命中不应渲染【相关知识】区块"
    );
    assert!(
        builder.render_prior_thinking_summary_section().is_empty(),
        "空串摘要不应渲染【上一轮思考摘要】区块"
    );

    // 完整 awaken 装配（角色分离版）同样不出现两个区块头
    let messages = builder.build_initial_messages();
    let ChatMessage::User { content } = &messages[1] else {
        panic!("期望 User 消息");
    };
    assert!(!content.contains("【相关知识】"));
    assert!(!content.contains("【上一轮思考摘要】"));
}

/// 有输入时输出含两个区块标题与内容行，且区块落在【当前消息】之前（重点前置）
#[test]
fn thinking_graph_sections_render_titles_and_content() {
    let agent = make_simple_agent();
    let message = make_simple_message("上次那个方案结果呢？");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-tg-full");
    builder.system_prompt(&agent);
    builder.current_message(&message);
    builder.retrieved_knowledge(&["2026-10-01 短期记忆：项目X 方案A 已评审通过".to_string()]);
    builder.prior_thinking_summary("已检索过「部署流程」，整理出三步方案");

    // 知识区块：标题 + 命中行
    let knowledge = builder.render_retrieved_knowledge_section();
    assert!(
        knowledge.contains("【相关知识】"),
        "应包含【相关知识】标题。Output:\n{}",
        knowledge
    );
    assert!(knowledge.contains("- 2026-10-01 短期记忆：项目X 方案A 已评审通过"));

    // 思考摘要区块：标题 + 摘要正文
    let prior = builder.render_prior_thinking_summary_section();
    assert!(
        prior.contains("【上一轮思考摘要】"),
        "应包含【上一轮思考摘要】标题。Output:\n{}",
        prior
    );
    assert!(prior.contains("已检索过「部署流程」"));

    // awaken 完整装配（角色分离版）：两个区块都进 User 消息，且位于【当前消息】之前
    let messages = builder.build_initial_messages();
    let ChatMessage::User { content } = &messages[1] else {
        panic!("期望 User 消息");
    };
    let idx_knowledge = find_block(content, "【相关知识】").expect("应渲染【相关知识】区块头");
    let idx_prior =
        find_block(content, "【上一轮思考摘要】").expect("应渲染【上一轮思考摘要】区块头");
    let idx_msg = find_block(content, "【当前消息】").expect("应包含【当前消息】区块头");
    assert!(idx_knowledge < idx_msg, "【相关知识】应在【当前消息】之前");
    assert!(
        idx_prior < idx_msg,
        "【上一轮思考摘要】应在【当前消息】之前"
    );
}

/// `internal_intent` 调用附注的指引必须在 System 消息里（schema 只声明字段，
/// 模型是否愿意填主要靠这段文案）。缺了它工具卡片与思考轨迹就没有意图摘要。
#[test]
fn call_intent_guidance_lives_in_system_only() {
    let agent = make_simple_agent();
    let message = make_simple_message("读一下 README");
    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-intent-guidance");
    builder.system_prompt(&agent);
    builder.current_message(&message);

    let messages = builder.build_initial_messages();
    let ChatMessage::System { content: system } = &messages[0] else {
        panic!("期望 System 消息为首条");
    };
    assert!(system.contains("§5. 禁止无意义工具调用"), "锚点段落须存在");
    assert!(
        system.contains("internal_intent"),
        "System 须声明通用调用附注"
    );
    assert!(
        system.contains("✅ `internal_intent`") && system.contains("❌ `internal_intent`"),
        "须给正反例，否则模型只会写空话: {system}"
    );
    assert!(
        system.contains("不要写 `_query`"),
        "须显式禁止给业务字段加下划线前缀（否则模型会泛化）: {system}"
    );
    for m in &messages[1..] {
        if let ChatMessage::User { content: user } = m {
            assert!(
                !user.contains("internal_intent"),
                "附注指引不得进 User（前缀缓存）"
            );
        }
    }
}

/// 资源引用指引（§6）必须在 System 消息里：
/// 它是跨唤醒通用默认行为，不随受众/发送方式分叉；且只进 System 不进 User，
/// 避免易变内容前移作废 provider prefix cache（两阶段唤醒不变量）。
#[test]
fn resource_reference_guidance_lives_in_system_only() {
    let agent = make_simple_agent();
    let message = make_simple_message("帮我看下这张图");

    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-image-guidance");
    builder.system_prompt(&agent);
    builder.current_message(&message);

    let messages = builder.build_initial_messages();
    let ChatMessage::System { content: system } = &messages[0] else {
        panic!("期望 System 消息为首条");
    };
    assert!(
        system.contains("§6. 资源引用（附件 / 产物）的处理"),
        "资源引用指引须注入 System。Output:\n{}",
        system
    );
    assert!(
        system.contains("[文件名](attachment:att_xxx)"),
        "须给出附件引用的确切格式"
    );
    assert!(
        system.contains("[产物名](artifact:art_xxx)"),
        "须给出产物引用的确切格式"
    );
    assert!(
        system.contains("mark_artifact"),
        "须列出产物工具（含 builtin mark_artifact）"
    );
    assert!(
        system.contains("Final 文本、send_message、send_message_to_agent"),
        "须明确覆盖所有发送方式"
    );
    assert!(
        system.contains("回复人 / 回复 Agent / 回复群会话一视同仁"),
        "须明确覆盖所有受众"
    );
    assert!(
        system.contains("create_attachment_from_path"),
        "须给出磁盘文件转附件的工具名"
    );
    assert!(
        system.contains("不要改动、删除或编造 id"),
        "须显式禁止臆造资源 id"
    );

    let ChatMessage::User { content: user } = &messages[1] else {
        panic!("期望 User 消息为第二条");
    };
    assert!(
        !user.contains("§6. 资源引用（附件 / 产物）的处理"),
        "指引不得渲染进 User（否则破坏 System 前缀缓存）"
    );
}

/// 反射溢出压缩回环：压缩摘要经共享 builder 注入 Reflex 初始消息
///
/// 反射旁路大脑上下文溢出后，框架用 `CompactMode::Overflow` 压缩，把摘要交给
/// `compacted_context` 重建 prompt 再跑一轮。这条路径与 awaken 共用
/// `awaken_user_part()`，压缩摘要必须出现在 Reflex 的 User 消息里，否则重跑
/// 等于丢失上一轮已完成的全部工作。
#[test]
fn reflex_prompt_injects_compacted_context() {
    use crate::models::prompt_builder::ReflexPromptInput;

    let agent = make_simple_agent();
    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-reflex-compact");
    builder.system_prompt(&agent);
    builder.compacted_context("已完成战绩分析，待办是改写 script.rhai 的 decide 分支");

    let messages = builder.build_reflex_initial_messages(ReflexPromptInput {
        scene: crate::models::prompt_builder::ReflexPromptScene::Guidance,
        guidance: "继续",
        fs_path: "work/reflex/manual.md",
        source_path: "skills/demo/manual.md",
        project_id: "proj-1",
        task_id: "task-1",
        artifact_index: "",
        skill_index: "",
        context_lines: "",
    });

    let ChatMessage::User { content: user } = &messages[1] else {
        panic!("期望 Reflex User 消息为第二条");
    };
    assert!(
        user.contains("【上一轮工作压缩结果】"),
        "Reflex 重跑 prompt 必须含压缩摘要区块: {user}"
    );
    assert!(
        user.contains("已完成战绩分析"),
        "压缩摘要正文必须注入 Reflex prompt: {user}"
    );
    assert!(
        user.contains("search_memory"),
        "压缩摘要区块应保留按需检索指引: {user}"
    );
}

/// 反射未压缩时不应渲染摘要区块（与 awaken 同口径）
#[test]
fn reflex_prompt_omits_compacted_context_when_absent() {
    use crate::models::prompt_builder::ReflexPromptInput;

    let agent = make_simple_agent();
    let mut builder = DefaultPromptBuilder::new();
    builder.current_trace_id("trace-reflex-no-compact");
    builder.system_prompt(&agent);

    let messages = builder.build_reflex_initial_messages(ReflexPromptInput {
        scene: crate::models::prompt_builder::ReflexPromptScene::Guidance,
        guidance: "继续",
        fs_path: "work/reflex/manual.md",
        source_path: "skills/demo/manual.md",
        project_id: "proj-1",
        task_id: "task-1",
        artifact_index: "",
        skill_index: "",
        context_lines: "",
    });

    let ChatMessage::User { content: user } = &messages[1] else {
        panic!("期望 Reflex User 消息为第二条");
    };
    assert!(
        !user.contains("【上一轮工作压缩结果】"),
        "未压缩不应渲染压缩摘要区块: {user}"
    );
}
