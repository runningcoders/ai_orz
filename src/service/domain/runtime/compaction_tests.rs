//! tests 单元测试（拆分自 compaction.rs）
//!
//! 文件瘦身：原 966 行 → 722 行，测试体 245 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;
use crate::pkg::agent_runtime_state::AgentThinkRuntime;

/// 老判据只看首尾文本，长工具链 + 短回复会被整段漏掉
#[test]
fn chain_metrics_capture_long_tool_chain_with_short_reply() {
    let messages = vec![
        ChatMessage::System {
            content: "人设".repeat(2000),
        },
        ChatMessage::user("帮我查一下"),
        ChatMessage::Tool {
            tool_call_id: "t1".into(),
            content: "结果".repeat(700),
        },
        ChatMessage::Tool {
            tool_call_id: "t2".into(),
            content: "结果".repeat(700),
        },
    ];
    let m = measure_turn_chain(&messages, 2, "帮我查一下", "查到了");
    assert_eq!(m.rounds_used, 2);
    assert_eq!(m.tool_calls, 2);
    assert_eq!(
        m.tool_result_tokens,
        2 * estimate_tokens(&"结果".repeat(700)) as u64,
        "工具结果按真实校准比例折算"
    );
    // System 人设 / User 通用上下文是每轮重拼的样板，绝不能计入
    assert!(m.turn_tokens < 20, "首尾文本很短：{m:?}");
}

/// 核心回归：短回复 + 长工具链必须命中链路策略，走 LLM 总结
#[test]
fn compaction_policy_hits_chain_even_when_reply_is_short() {
    let messages = vec![
        ChatMessage::Tool {
            tool_call_id: "t1".into(),
            content: "x".repeat(50),
        },
        ChatMessage::Tool {
            tool_call_id: "t2".into(),
            content: "x".repeat(50),
        },
    ];
    let chain = measure_turn_chain(&messages, 2, "帮我查一下", "查到了");
    let hits = compaction_policy_for(1024, 1_200).evaluate(&chain.into_policy_metrics());
    assert!(
        hits.iter().any(|h| h == "compaction_chain"),
        "工具链应命中链路策略，实际 hits={hits:?}"
    );
    assert!(!hits.iter().any(|h| h == "compaction_threshold"));
}

/// 短闲聊仍走 quick_turn，不白跑一次 LLM
#[test]
fn compaction_policy_keeps_short_chit_chat_on_quick_turn() {
    let chain = measure_turn_chain(&[], 0, "你好", "你好，我是助手");
    assert!(
        compaction_policy_for(1024, 1_200)
            .evaluate(&chain.into_policy_metrics())
            .is_empty()
    );
}

/// 极长回复仍由文本维度兜住（调大阈值不等于关掉压缩）
#[test]
fn compaction_policy_still_hits_on_very_long_reply() {
    let chain = measure_turn_chain(
        &[],
        0,
        "请写一篇长文",
        &"很长".repeat((4_000.0 * crate::pkg::tokens::chars_per_token()) as usize),
    );
    let hits = compaction_policy_for(1024, 1_200).evaluate(&chain.into_policy_metrics());
    assert!(hits.iter().any(|h| h == "compaction_threshold"));
}

/// 多轮思考本身就是「有中间过程」的信号
#[test]
fn compaction_policy_hits_on_many_rounds_without_tools() {
    let chain = measure_turn_chain(&[], 3, "再想想", "好了");
    assert_eq!(chain.tool_calls, 0);
    let hits = compaction_policy_for(1024, 1_200).evaluate(&chain.into_policy_metrics());
    assert!(hits.iter().any(|h| h == "compaction_chain"));
}

/// 压缩与总结必须分场景：轨迹 / AOP 统计靠 scene 区分，不能都记成 compact
#[test]
fn compact_mode_binds_scene_and_reply_form() {
    assert_eq!(CompactMode::Overflow.scene(), ThinkingScene::Compact);
    assert_eq!(CompactMode::TurnArchive.scene(), ThinkingScene::Summary);
    assert_eq!(CompactMode::ForcedReply.scene(), ThinkingScene::Summary);
    // 只有轮次耗尽才需要给用户的收尾回复
    assert!(CompactMode::ForcedReply.with_user_reply());
    assert!(!CompactMode::Overflow.with_user_reply());
    assert!(!CompactMode::TurnArchive.with_user_reply());
}

#[test]
fn compact_instruction_forbids_compressing_boilerplate() {
    let s = compact_instruction(false);
    // 明确只压缩「真正干的活儿」
    assert!(s.contains("只压缩"));
    assert!(s.contains("真正干的活儿"));
    // 逐项排除每次都会重新注入的内容
    assert!(s.contains("人设"));
    assert!(s.contains("技能"));
    assert!(s.contains("【用户画像】"));
    assert!(s.contains("【项目上下文】"));
    assert!(s.contains("【任务上下文】"));
    assert!(s.contains("【工作空间与路径约定】"));
    assert!(s.contains("【前序消息】"));
    assert!(s.contains("【相关记忆（摘要）】"));
    // 给出可执行的判断标准
    assert!(s.contains("下一轮还会原样出现"));
    // 框架落库：不再要求模型调工具
    assert!(s.contains("不要调用任何工具"));
    assert!(!s.contains("save_short_term_memory 写入"));
    // 要求用标记包裹输出
    assert!(s.contains(SUMMARY_OPEN));
    assert!(s.contains(SUMMARY_CLOSE));
}

#[test]
fn compact_instruction_with_user_reply_demands_marker() {
    let s = compact_instruction(true);
    assert!(s.contains(USER_REPLY_OPEN));
    assert!(s.contains(USER_REPLY_CLOSE));
    assert!(s.contains("直接发送给用户"));
    // 无回复场景不该出现回复标记
    assert!(!compact_instruction(false).contains(USER_REPLY_OPEN));
}

/// 轻量落档必须同时留下「用户说了什么」和「助手回了什么」
///
/// 它是跳过压缩后下一轮唤醒能看到的唯一上下文，任一侧丢失都会断片。
#[test]
fn quick_turn_summary_keeps_both_sides() {
    let s = build_quick_turn_summary("  你好  ", " 你好，我是助手 ", Some(1_200)).expect("非空");
    assert_eq!(s, "用户：你好\n助手：你好，我是助手");
}

/// 阈值内的短对话保留**全文**，不做任何截断
///
/// 这是「按长度分流」的核心承诺：短内容就是原文记账，
/// 一旦仍按单侧 200 字截断，用户说的后半句就丢了，等于白记。
#[test]
fn quick_turn_summary_keeps_short_turn_verbatim() {
    let user: String = (0..300).map(|_| '问').collect();
    let reply: String = (0..80).map(|_| '答').collect();
    let s = build_quick_turn_summary(&user, &reply, Some(1_200)).expect("非空");
    assert_eq!(s, format!("用户：{user}\n助手：{reply}"));
    assert!(!s.ends_with('…'), "阈值内不应截断: {s}");
}

/// 超过硬上限的极长内容两侧均分截断兜底
///
/// 只有直答/澄清（没有 messages 可压缩）才可能走到这里；兜底是为了
/// 不让一条原文长期占用后续 ~20 轮 prompt 预算。
#[test]
fn quick_turn_summary_caps_extremely_long_turn() {
    let cap = quick_turn_hard_cap_tokens(Some(200_000)).expect("容量已配");
    let long: String = (0..(cap as f64 * crate::pkg::tokens::chars_per_token()) as usize + 500)
        .map(|_| '字')
        .collect();
    let s = build_quick_turn_summary(&long, "", Some(cap)).expect("非空");
    assert!(s.starts_with("用户："));
    assert!(s.ends_with('…'), "超硬上限应带省略号: {s}");
    assert!(!s.contains('\n'), "没有回复时不应出现助手行");
    // 截断按 token 而非字符/字节：整段落进预算内，且中文不切在半个字上
    assert!(estimate_tokens(&s) <= cap, "截后必须落在硬上限内: {s}");
    assert!(s.chars().count() < long.chars().count());
}

/// 硬上限随 provider 容量变（同一会话换两个容量的 provider ⇒ 预算不同）
#[test]
fn quick_turn_cap_follows_provider_capacity() {
    assert_eq!(quick_turn_hard_cap_tokens(Some(200_000)), Some(1_200));
    assert_eq!(quick_turn_hard_cap_tokens(Some(64_000)), Some(384));
    assert_ne!(
        quick_turn_hard_cap_tokens(Some(200_000)),
        quick_turn_hard_cap_tokens(Some(64_000))
    );
    assert_eq!(
        quick_turn_hard_cap_tokens(None),
        None,
        "容量未配 ⇒ 不裁（不猜兜底值）"
    );
}

/// 判据语义：阈值与「原文记账装不下」同源，且**量纲是 token**
///
/// 改前按字符比：1200 个英文只算 1200「字符量」⇒ 撞不到阈值，判据说「装得下」，
/// 而实际上（按 token 记）它只占账本的 1/4。改后中英各一条边界都判得对。
#[test]
fn chain_tool_threshold_is_token_not_chars() {
    let thr = compaction_chain_min_tool_tokens(Some(200_000));
    assert_eq!(thr, 1_200);

    let ratio = crate::pkg::tokens::chars_per_token();
    let over = vec![ChatMessage::Tool {
        tool_call_id: "t".into(),
        content: "字".repeat((thr as f64 * ratio) as usize + 100),
    }];
    let m = measure_turn_chain(&over, 1, "问", "答");
    assert!(m.tool_result_tokens >= thr);
    let hits = compaction_policy_for(1_000_000, thr).evaluate(&m.into_policy_metrics());
    assert!(hits.iter().any(|h| h == "compaction_chain"), "超阈值应命中");

    let under = vec![ChatMessage::Tool {
        tool_call_id: "t".into(),
        content: "字".repeat((thr as f64 * ratio * 0.5) as usize),
    }];
    let m2 = measure_turn_chain(&under, 1, "问", "答");
    assert!(m2.tool_result_tokens < thr);
    let hits2 = compaction_policy_for(1_000_000, thr).evaluate(&m2.into_policy_metrics());
    assert!(
        !hits2.iter().any(|h| h == "compaction_chain"),
        "低于阈值不该命中"
    );
}

#[test]
fn quick_turn_summary_rejects_all_empty() {
    assert!(build_quick_turn_summary("   ", "\n", None).is_none());
}

/// 估算跟随真实响应校准的 `chars_per_token` 比例（不写死 CJK/拉丁系数）
#[test]
fn estimate_tokens_follows_calibrated_ratio() {
    let ratio = crate::pkg::tokens::chars_per_token();
    assert_eq!(estimate_tokens(""), 0);
    let mixed = "你好世界啊abcdefgh";
    assert_eq!(
        estimate_tokens(mixed),
        (mixed.chars().count() as f64 / ratio).ceil() as usize
    );
    assert!(estimate_tokens("你好世界啊abcdefgh") > estimate_tokens("你好世界"));
}

/// 分流依据是「用户 + 助手」的合计，不是单侧
///
/// 反例：2000 字报错 + 一句「改第 42 行」，只看回复会被误判成短对话。
#[test]
fn estimate_turn_tokens_sums_both_sides() {
    assert_eq!(
        estimate_turn_tokens("你好", "世界"),
        estimate_tokens("你好") + estimate_tokens("世界")
    );
    assert_eq!(estimate_turn_tokens("  ", "  "), 0);
}

#[test]
fn parse_compacted_summary_extracts_marked_block() {
    let text =
        format!("前面一段话\n{SUMMARY_OPEN}\n完成了 A，待办是 B\n{SUMMARY_CLOSE}\n后面一段话");
    assert_eq!(
        parse_compacted_summary(&text),
        Some("完成了 A，待办是 B".to_string())
    );
}

#[test]
fn parse_compacted_summary_tolerates_missing_close() {
    // 输出被截断时至少保住开头到结尾之间的内容
    let text = format!("{SUMMARY_OPEN}\n完成了 A");
    assert_eq!(parse_compacted_summary(&text), Some("完成了 A".to_string()));
}

#[test]
fn parse_compacted_summary_returns_none_when_absent_or_empty() {
    assert_eq!(parse_compacted_summary("没有标记的一段话"), None);
    let empty = format!("{SUMMARY_OPEN}\n   \n{SUMMARY_CLOSE}");
    assert_eq!(parse_compacted_summary(&empty), None);
}

#[test]
fn extract_user_reply_takes_marked_sentence_only() {
    let text = format!(
        "{SUMMARY_OPEN}\n内部摘要：已完成 A，待办 B\n{SUMMARY_CLOSE}\n\
         {USER_REPLY_OPEN}\n已完成三件事，因轮次耗尽停止。\n{USER_REPLY_CLOSE}"
    );
    assert_eq!(
        extract_user_reply(&text),
        Some("已完成三件事，因轮次耗尽停止。".to_string())
    );
}

/// 最关键的一条防线：模型漏打任何标记时，**绝不能**把内部摘要当回复
///
/// 旧实现 `strip_summary_block` 在无标记时原样返回整段，用户会收到
/// 「已完成的工作 / 还没做完的待办」这种内部口吻的摘要。
#[test]
fn extract_user_reply_never_leaks_summary() {
    // 只有摘要、没有回复标记
    let summary_only = format!("{SUMMARY_OPEN}\n已完成 A，待办 B\n{SUMMARY_CLOSE}");
    assert_eq!(extract_user_reply(&summary_only), None);

    // 完全没标记：无法区分是「纯摘要」还是「纯回复」，一律不发给用户
    assert_eq!(extract_user_reply("已完成 A，待办 B"), None);

    // 标记内为空
    let empty = format!("{USER_REPLY_OPEN}\n  \n{USER_REPLY_CLOSE}");
    assert_eq!(extract_user_reply(&empty), None);
}

// ══════ T5：压缩 / 总结豁免取消（结构性钉死） ══════

/// 压缩豁免取消的钉死测试（TL 2026-12-27 口径）：
///
/// - 取消要**真的翻转**全局那个 think_runtime 的 cancel_flag（否则证明的是「根本没人取消」）；
/// - `compact_context` 用的是局部 `AgentThinkRuntime::new`（不注册全局）→ 收不到取消 →
///   必须照常跑到 Final 并把摘要落进短期记忆（tag=compaction）；
/// - `get_think_runtime_snapshot` 仍等于 sentinel —— 这条抓「有人把局部 runtime 注册到
///   全局」的回归。
#[sqlx::test]
async fn compact_context_is_exempt_from_cancel_and_never_registers_global_runtime(
    pool: sqlx::SqlitePool,
) {
    use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
    use crate::service::dao::memory::MemoryQuery;
    use std::sync::atomic::Ordering;

    // ── 环境：storage 单例（状态变更事件异步发布需要）+ service 全量单例 + think_exit 脚本 ──
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    crate::service::dal::policy::PolicyDal::new(crate::service::dao::policy::sqlite::new())
        .seed_builtin(ctx.clone())
        .await
        .expect("seed builtin.think_exit.script");

    // ── Agent（带 Brain 的最小装配；照 think_loop 取消单测的夹具形状）──
    let agent_id = format!("agent-compact-exempt-{}", uuid::Uuid::now_v7());
    let agent = make_compact_exempt_agent(&agent_id);
    // cancel_thinking_impl 先做存在性校验（agents 表要有这一行）
    crate::service::dal::agent::dal()
        .create(ctx.clone(), &agent)
        .await
        .expect("seed agent");

    // ── 全局挂 sentinel（trace_id 可辨识）：取消打的是它 ──
    let mgr = AgentRuntimeStateManager::global();
    assert!(mgr.try_set_busy(&agent_id, "msg-compact-exempt", None, None));
    let sentinel = Arc::new(AgentThinkRuntime::new(
        agent_id.clone(),
        "trace-sentinel-main-loop".to_string(),
    ));
    mgr.set_think_runtime(&agent_id, sentinel.clone());

    // ── 走真实取消入口：真翻 flag（不翻就是「根本没人取消」，证明不了豁免） ──
    let outcome = crate::service::domain::runtime::domain()
        .cancel_thinking(ctx.clone(), &agent_id)
        .await
        .expect("cancel_thinking must succeed");
    assert_eq!(
        outcome,
        crate::service::domain::runtime::CancelOutcome::Cancelled,
        "前置：取消必须真的投递到等待中的 think_runtime"
    );
    assert!(
        sentinel.cancel_flag().load(Ordering::SeqCst),
        "前置：cancel_flag 必须被真翻转（否则证明不了豁免）"
    );

    // ── 压缩：取消已置位，但压缩用局部 runtime —— 必须照常跑到 Final ──
    let dal = Arc::new(FinalSummaryBrainDal);
    let domain = RuntimeDomainImpl::new(dal.clone());
    let messages = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("请帮我整理一下今天的进展"),
    ];
    let compacted = domain
        .compact_context(
            ctx.clone(),
            &messages,
            &agent,
            "parent-trace-exempt",
            &["trace-exempt-1".to_string()],
            CompactMode::Overflow,
        )
        .await
        .expect("compact_context 不得因全局取消而失败");

    assert_eq!(
        compacted.compacted_summary.as_deref(),
        Some("豁免测试摘要"),
        "取消置位后压缩必须仍跑到 Final（拿到 <compacted_summary> 摘要）"
    );

    // ── 短期记忆真落库（tag=compaction）──
    let mems = crate::service::dal::memory::dal()
        .query(
            ctx.clone(),
            MemoryQuery {
                agent_id: Some(agent_id.clone()),
                tags: Some(vec![COMPACTION_TAG.to_string()]),
                ..Default::default()
            },
        )
        .await
        .expect("query short-term memory");
    assert!(
        !mems.is_empty(),
        "压缩摘要必须照常落库短期记忆（tag=compaction）"
    );

    // ── 局部 runtime 不得注册全局：sentinel 快照原封不动 ──
    let snap = mgr
        .get_think_runtime_snapshot(&agent_id)
        .expect("sentinel 仍在全局槽位");
    assert_eq!(
        snap.trace_id, "trace-sentinel-main-loop",
        "压缩不得把局部 think_runtime 注册到全局（会覆盖主循环的取消目标）"
    );

    mgr.set_idle(&agent_id);
}

/// 带 Brain 的最小测试 Agent（照 think_loop cancel 单测的 make_cancel_test_agent）
fn make_compact_exempt_agent(agent_id: &str) -> Agent {
    use crate::models::agent::AgentPo;
    use crate::models::brain::Brain;
    use crate::models::model_provider::ModelProviderPo;
    use common::enums::{AgentStatus, ModelCapability, ProviderType};

    let mut po = AgentPo::new(
        "Compact Exempt Agent".to_string(),
        vec!["assistant".to_string()],
        "desc".to_string(),
        vec!["chat".to_string()],
        "soul".to_string(),
        "provider-001".to_string(),
        "test-user".to_string(),
    );
    po.id = agent_id.to_string();
    po.status = AgentStatus::Onboarded;

    let mut agent = Agent::from_po(po);
    let provider = ModelProviderPo {
        id: "mock-provider".to_string(),
        name: "Mock Provider".to_string(),
        provider_type: ProviderType::OpenAI,
        model_name: "gpt-4".to_string(),
        capability: ModelCapability::Agent,
        api_key: "fake-key".to_string(),
        base_url: None,
        description: None,
        config: "{}".to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "test-user".to_string(),
        modified_by: "test-user".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    agent.brain = Some(Brain::new_local(
        agent_id.to_string(),
        "Compact Exempt Agent".to_string(),
        Default::default(),
        provider,
        vec![],
    ));
    agent
}

/// 永远返回 Final 摘要的 BrainDal 桩：压缩循环第一轮即收尾
struct FinalSummaryBrainDal;

#[async_trait::async_trait]
impl crate::service::dal::brain::BrainDal for FinalSummaryBrainDal {
    async fn wake_brain(
        &self,
        _ctx: crate::pkg::RequestContext,
        _agent: &crate::models::agent::AgentPo,
        _memories: Vec<crate::models::memory::Memory>,
    ) -> common::error::Result<crate::models::brain::Brain> {
        unimplemented!("compact exempt test: wake_brain not needed")
    }

    async fn test_connection(
        &self,
        _ctx: crate::pkg::RequestContext,
        _provider: &crate::models::model_provider::ModelProvider,
        _prompt: &str,
    ) -> common::error::Result<String> {
        unimplemented!("compact exempt test: test_connection not needed")
    }

    async fn think(
        &self,
        _ctx: crate::pkg::RequestContext,
        _brain: &crate::models::brain::Brain,
        _messages: &[ChatMessage],
        _tools: &[crate::models::cortex_types::ToolDescriptor],
        _options: &crate::models::cortex_types::ModelCallOptions,
    ) -> common::error::Result<crate::models::cortex_types::ThinkResult> {
        Ok(crate::models::cortex_types::ThinkResult::Final {
            content: format!("{SUMMARY_OPEN}\n豁免测试摘要\n{SUMMARY_CLOSE}"),
            usage: Default::default(),
            reasoning_items: Vec::new(),
        })
    }

    async fn decide(
        &self,
        _ctx: crate::pkg::RequestContext,
        _brain: &crate::models::brain::Brain,
        _requests: Vec<crate::pkg::policy::DecisionRequest>,
    ) -> crate::service::dal::brain::DecisionOutcome {
        unimplemented!("compact exempt test: decide not needed (no cerebellum)")
    }

    async fn embed_entity(
        &self,
        _ctx: crate::pkg::RequestContext,
        _entity: &dyn crate::models::vector::Vectorizable,
    ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }

    async fn embed_text_for_search(
        &self,
        _ctx: crate::pkg::RequestContext,
        _text: &str,
    ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }
}

/// 异常中断兜底记忆落库：tags = ["loop_abort", kind]（与压缩记忆的 `compaction` 区分）
#[sqlx::test]
async fn persist_abort_memory_writes_loop_abort_tag(pool: sqlx::SqlitePool) {
    use crate::service::dao::memory::MemoryQuery;

    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let agent_id = format!("agent-abort-{}", uuid::Uuid::now_v7());
    let dal = Arc::new(FinalSummaryBrainDal);
    let domain = RuntimeDomainImpl::new(dal);
    let kind = crate::service::domain::runtime::soma_business::abort::AbortKind::Error;
    let detail = "【中断的任务】本轮工作未完成，以下是中断时刻的进度存档。";
    let memory_id = domain
        .persist_abort_memory(
            ctx.clone(),
            &agent_id,
            detail,
            kind,
            &["trace-abort-1".to_string()],
            "trace-abort-1",
        )
        .await
        .expect("兜底记忆必须落库");

    let mems = crate::service::dal::memory::dal()
        .query(
            ctx.clone(),
            MemoryQuery {
                agent_id: Some(agent_id.clone()),
                tags: Some(vec!["loop_abort".to_string()]),
                ..Default::default()
            },
        )
        .await
        .expect("query short-term memory");
    assert_eq!(mems.len(), 1, "应查出一条 loop_abort 记忆");
    let (_, summary) = mems[0].short_term_summary().expect("应能取到短期记忆摘要");
    assert!(summary.contains("中断的任务"), "{summary}");
    assert!(!memory_id.is_empty());

    // 反例：取消类型同样落库、但 tag 是 cancelled（与 error 区分）
    let cancelled_id = domain
        .persist_abort_memory(
            ctx.clone(),
            &agent_id,
            detail,
            crate::service::domain::runtime::soma_business::abort::AbortKind::Cancelled,
            &[],
            "trace-abort-2",
        )
        .await
        .expect("取消兜底也须落库");
    assert_ne!(cancelled_id, memory_id);
    let cancelled = crate::service::dal::memory::dal()
        .query(
            ctx.clone(),
            MemoryQuery {
                agent_id: Some(agent_id.clone()),
                tags: Some(vec!["cancelled".to_string()]),
                ..Default::default()
            },
        )
        .await
        .expect("query cancelled memory");
    assert_eq!(cancelled.len(), 1);
}
