//! 思考瞬时故障有界重试（R2/R3/R4/R5）与字符水位（R6）
//!
//! 与 `think_tests.rs` 同级（`think_session` 模块的子模块），可直接访问
//! `ThinkSession` 私有件与 `THINK_MAX_RETRIES` 等常量。

use super::*;
use crate::models::cortex_types::{TokenUsage, ToolCallRequest};
use crate::service::domain::runtime::compaction::TurnChainMetrics;
use crate::service::domain::runtime::soma::SomaRun;
use crate::service::domain::runtime::soma::{Lane, SubmitOutcome};
use crate::service::domain::runtime::soma_business::abort::AbortKind;
use crate::service::domain::runtime::soma_business::compaction::TurnMemory;
use crate::service::domain::runtime::soma_business::test_support::*;
use serde_json::json;
use std::sync::Arc;

/// 一次异常中断兜底存档记录（kind, reason, user_message, rounds）
type AbortRecord = (&'static str, Option<String>, String, usize);

/// 最小记忆替身：只记录 save_abort
struct MemStub {
    aborts: std::sync::Mutex<Vec<AbortRecord>>,
}

impl MemStub {
    fn new() -> Self {
        Self {
            aborts: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl TurnMemory for MemStub {
    async fn save_compacted(
        &self,
        _run: &SomaRun,
        _summary: &str,
        _trace_ids: &[String],
    ) -> Option<String> {
        None
    }

    async fn save_quick_turn(
        &self,
        _run: &SomaRun,
        _user_message: &str,
        _reply: &str,
    ) -> Option<String> {
        None
    }

    async fn past_memories(&self, _run: &SomaRun, _exclude_id: Option<&str>) -> Vec<String> {
        Vec::new()
    }

    async fn should_archive(&self, _run: &SomaRun, _chain: &TurnChainMetrics) -> bool {
        false
    }

    async fn save_abort(
        &self,
        _run: &SomaRun,
        kind: AbortKind,
        reason: Option<&str>,
        user_message: &str,
        _messages: &[ChatMessage],
        rounds: usize,
    ) -> Option<String> {
        self.aborts.lock().unwrap().push((
            kind.as_str(),
            reason.map(str::to_string),
            user_message.to_string(),
            rounds,
        ));
        Some("mem-abort".to_string())
    }
}

/// 带更长超时的条件等待（重试退避合计可能到 ~1.5s）
async fn wait_long(mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if cond() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("等待条件超时");
}

fn has_reply_since(actions: &Arc<std::sync::Mutex<Vec<OrganismAction>>>, before: usize) -> bool {
    actions.lock().unwrap()[before..]
        .iter()
        .any(|a| matches!(a, OrganismAction::Reply { .. }))
}

fn rounds_of(actions: &Arc<std::sync::Mutex<Vec<OrganismAction>>>) -> usize {
    summarize(actions)
        .iter()
        .filter(|a| matches!(a, RecordedAction::Round { .. }))
        .count()
}

async fn start_sys(
    brain: Arc<dyn ThinkBrain>,
    processor_builder: impl FnOnce(ThinkProcessor) -> ThinkProcessor,
    memory: Arc<dyn TurnMemory>,
) -> (
    crate::service::domain::runtime::soma::SomaSystem<OrganismSignal, OrganismAction>,
    Arc<std::sync::Mutex<Vec<OrganismAction>>>,
) {
    let (effector, actions) = RecordingEffector::new();
    let processor = processor_builder(
        ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
            .with_turn_memory(memory),
    );
    let mut builder =
        crate::service::domain::runtime::soma::Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(
                crate::service::domain::runtime::soma_business::OrganismRouter,
            ))
            .processor(Lane::Think, Arc::new(processor))
            .effector(Arc::new(effector));
    let port = std::sync::Arc::new(EchoToolPort::new().0);
    builder = builder.tool(port);
    let soma = Arc::new(builder.build().expect("soma build"));
    let sys = crate::service::domain::runtime::soma::SomaSystem::start(
        "agent-1",
        "awaken",
        test_ctx().await,
        soma,
    )
    .expect("start");
    (sys, actions)
}

// ==================== R2：有界重试 ====================

/// 一次瞬时失败后重试成功：总尝试 2 次，最终产出 1 条 Reply、1 条 Round
#[tokio::test]
async fn transient_failure_is_retried_and_succeeds() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::TransientFail("transient boom".into()),
        Step::Final("recovered".into()),
    ]));
    let requests = brain.requests();
    let memory = Arc::new(MemStub::new());
    let (sys, actions) = start_sys(brain, |p| p, memory.clone()).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;

    assert_eq!(
        requests.lock().unwrap().len(),
        2,
        "1 次瞬时失败 + 1 次重试成功"
    );
    assert_eq!(rounds_of(&actions), 1, "只写一条 Round 事件");
    let replies = summarize(&actions)
        .into_iter()
        .filter(|a| matches!(a, RecordedAction::Reply { .. }))
        .count();
    assert_eq!(replies, 1, "用户可见 Reply 只落一次");
    assert!(
        memory.aborts.lock().unwrap().is_empty(),
        "重试成功不得写 abort 存档"
    );
    sys.shutdown();
}

/// 重试耗尽：最多 1 + THINK_MAX_RETRIES 次尝试，之后走首次失败的同一 abort 路径
#[tokio::test]
async fn transient_failure_exhausts_bounded_retries_then_aborts() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::TransientFail("eof-1".into()),
        Step::TransientFail("eof-2".into()),
        Step::TransientFail("eof-3".into()),
        Step::Final("should never run".into()),
    ]));
    let requests = brain.requests();
    let memory = Arc::new(MemStub::new());
    let (sys, actions) = start_sys(brain, |p| p, memory.clone()).await;

    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;

    assert_eq!(
        requests.lock().unwrap().len(),
        (THINK_MAX_RETRIES + 1) as usize,
        "总尝试 = 1 + 最多 {THINK_MAX_RETRIES} 次重试（有界）"
    );
    assert_eq!(rounds_of(&actions), 0, "失败轮不得写 Round 事件");
    let aborts = memory.aborts.lock().unwrap();
    assert_eq!(aborts.len(), 1, "重试耗尽后才写一条 abort 存档");
    assert_eq!(aborts[0].0, "error");
    assert_eq!(aborts[0].3, 0, "轮次计数不因重试失真（无成功轮）");
    drop(aborts);
    // 失败终态不得产出 Reply
    assert!(
        !summarize(&actions)
            .iter()
            .any(|a| matches!(a, RecordedAction::Reply { .. })),
        "重试耗尽不得落用户可见 Reply"
    );
    sys.shutdown();
}

/// R5：不可重试类（Failed）本层零次重试
#[tokio::test]
async fn permanent_failure_is_not_retried() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::Fail("401 unauthorized".into()),
        Step::Final("should never run".into()),
    ]));
    let requests = brain.requests();
    let memory = Arc::new(MemStub::new());
    let (sys, _actions) = start_sys(brain, |p| p, memory.clone()).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;
    assert_eq!(requests.lock().unwrap().len(), 1, "Failed 不重试");
    sys.shutdown();
}

/// R3：已吐正文增量后瞬时失败 ⇒ 不重试（避免重复可见文本）
#[tokio::test]
async fn streamed_delta_disables_retry() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::TransientAfterDelta("eof after delta".into()),
        Step::Final("should never run".into()),
    ]));
    let requests = brain.requests();
    let memory = Arc::new(MemStub::new());
    let (sys, actions) = start_sys(brain, |p| p, memory.clone()).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;
    assert_eq!(requests.lock().unwrap().len(), 1, "已流过正文增量不得重试");
    let deltas = summarize(&actions)
        .into_iter()
        .filter(|a| matches!(a, RecordedAction::Delta { content, .. } if content == "partial"))
        .count();
    assert_eq!(deltas, 1, "可见文本只投一次");
    sys.shutdown();
}

/// 只流过推理摘要增量后瞬时失败 ⇒ 仍应重试（推理不入用户可见面，不构成幂等门槛）
///
/// 事故主形态：responses 流先吐 `response.reasoning_summary_text.delta`、
/// 再中途 EOF（content_deltas=0 / tool_dispatched=0）。旧口径把 reasoning 计入
/// `streamed` 会使这类失败一次也不重试，零重试放大故障未被修掉。
#[tokio::test]
async fn reasoning_delta_only_still_retries() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::TransientAfterReasoningDelta("eof after reasoning".into()),
        Step::Final("recovered".into()),
    ]));
    let requests = brain.requests();
    let memory = Arc::new(MemStub::new());
    let (sys, actions) = start_sys(brain, |p| p, memory.clone()).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;

    assert_eq!(
        requests.lock().unwrap().len(),
        2,
        "只流过推理增量不得阻断重试"
    );
    assert_eq!(rounds_of(&actions), 1, "只写一条 Round 事件");
    let replies = summarize(&actions)
        .into_iter()
        .filter(|a| matches!(a, RecordedAction::Reply { .. }))
        .count();
    assert_eq!(replies, 1, "用户可见 Reply 只落一次");
    assert!(
        memory.aborts.lock().unwrap().is_empty(),
        "重试成功不得写 abort 存档"
    );
    sys.shutdown();
}

/// 大脑替身：发一条 ToolCallReady（就绪即派），等工具端口真的被调用后再返回瞬时失败
///
/// 这样才真实验证「已派出过工具调用 ⇒ 重试不得重派同一 tool_call id」。
struct EarlyDispatchThenTransientBrain {
    call: ToolCallRequest,
    calls: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    requests:
        Arc<std::sync::Mutex<Vec<crate::service::domain::runtime::soma_business::ThinkRequest>>>,
}

#[async_trait::async_trait]
impl crate::service::domain::runtime::soma_business::ThinkBrain
    for EarlyDispatchThenTransientBrain
{
    async fn stream(
        &self,
        _run: &SomaRun,
        request: crate::service::domain::runtime::soma_business::ThinkRequest,
        on_event: &(
             dyn Fn(crate::service::domain::runtime::soma_business::ThinkStreamEvent) + Send + Sync
         ),
        _cancel: CancelToken,
    ) -> std::result::Result<
        crate::models::cortex_types::ThinkResult,
        crate::service::domain::runtime::soma_business::ThinkError,
    > {
        self.requests.lock().unwrap().push(request);
        on_event(
            crate::service::domain::runtime::soma_business::ThinkStreamEvent::ToolCallReady(
                self.call.clone(),
            ),
        );
        // 等工具端口真的收到这次派发（最多 2s）——证明早派已经发生
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while self.calls.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        Err(
            crate::service::domain::runtime::soma_business::ThinkError::Transient(
                "eof after early dispatch".into(),
            ),
        )
    }
}

/// R3：已「就绪即派」出工具调用后瞬时失败 ⇒ 不重试、不重派同一 tool_call id
#[tokio::test]
async fn early_dispatched_tool_call_disables_retry() {
    let call = ToolCallRequest {
        id: "call-1".into(),
        name: "echo".into(),
        arguments: json!({}),
    };
    let (port, calls) = EchoToolPort::new();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let brain = Arc::new(EarlyDispatchThenTransientBrain {
        call,
        calls: calls.clone(),
        requests: requests.clone(),
    });
    let memory = Arc::new(MemStub::new());
    let (effector, _actions) = RecordingEffector::new();
    let processor = ThinkProcessor::new(Arc::new(TestContext::new()), brain, Default::default())
        .with_turn_memory(memory.clone());
    let soma = Arc::new(
        crate::service::domain::runtime::soma::Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(
                crate::service::domain::runtime::soma_business::OrganismRouter,
            ))
            .processor(Lane::Think, Arc::new(processor))
            .effector(Arc::new(effector))
            .tool(Arc::new(port))
            .build()
            .expect("soma"),
    );
    let sys = crate::service::domain::runtime::soma::SomaSystem::start(
        "agent-1",
        "awaken",
        test_ctx().await,
        soma,
    )
    .expect("start");
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;

    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "早派过工具调用 ⇒ 不得重试"
    );
    let ids: Vec<String> = calls
        .lock()
        .unwrap()
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(
        ids,
        vec!["call-1".to_string()],
        "同一 tool_call id 只派一次"
    );
    sys.shutdown();
}

/// R4：重试耗尽后 abort_brief 的轮次计数不因重试失真（先成功 1 轮再瞬时失败）
#[tokio::test]
async fn retries_do_not_distort_abort_rounds_count() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCallWithUsage(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
            TokenUsage::default(),
        ),
        Step::TransientFail("eof-1".into()),
        Step::TransientFail("eof-2".into()),
        Step::TransientFail("eof-3".into()),
    ]));
    let requests = brain.requests();
    let memory = Arc::new(MemStub::new());
    let (sys, _actions) = start_sys(brain, |p| p, memory.clone()).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| sys.stats().runs_finished == 1 && !sys.is_active(Lane::Think)).await;
    assert_eq!(
        requests.lock().unwrap().len(),
        1 + 1 + (THINK_MAX_RETRIES as usize),
        "第 1 轮成功 + 第 2 轮 1 次首发 + 最多 {THINK_MAX_RETRIES} 次重试"
    );
    let aborts = memory.aborts.lock().unwrap();
    assert_eq!(aborts.len(), 1);
    assert_eq!(aborts[0].3, 1, "只计已完成的 1 轮，重试不计轮次");
    sys.shutdown();
}

// ==================== 退避纯函数（R2） ====================

#[test]
fn retry_backoff_is_bounded_and_grows() {
    // 无抖动：200 / 400
    assert_eq!(think_retry_backoff_ms(1, 0), THINK_RETRY_BASE_BACKOFF_MS);
    assert_eq!(think_retry_backoff_ms(2, 0), 400);
    // 指数封顶：远超上限的 attempt 不越界
    assert_eq!(think_retry_backoff_ms(64, 0), THINK_RETRY_MAX_BACKOFF_MS);
    // 抖动有界：总上界 = MAX + BASE/2
    let max = THINK_RETRY_MAX_BACKOFF_MS + THINK_RETRY_BASE_BACKOFF_MS / 2;
    for a in 1..=5u32 {
        for j in [0u64, 1, 17, 999, u64::MAX] {
            let b = think_retry_backoff_ms(a, j);
            assert!(b <= max, "backoff {b} exceeds {max} at attempt {a}");
            assert!(b >= THINK_RETRY_BASE_BACKOFF_MS);
        }
    }
}

#[test]
fn max_retries_constant_is_within_cap() {
    const {
        assert!(THINK_MAX_RETRIES <= 2, "重试次数常量必须 ≤2（总尝试 ≤3）");
        assert!(THINK_MAX_RETRIES >= 1);
    }
    assert_eq!(THINK_MAX_RETRIES, 2, "当前定档 2 次重试 / 总尝试 3");
}

// ==================== R6：字符水位 ====================

/// 字符水位测试用上下文：无工具（排除 tools 字符干扰），首次 open 给一条很长的
/// 用户消息；压缩重建（`compacted.is_some()`）后只留一条短消息 ⇒ 水位不再命中。
struct CharBudgetContext;

#[async_trait::async_trait]
impl crate::service::domain::runtime::soma_business::ThinkContext for CharBudgetContext {
    fn tools(&self) -> Vec<crate::models::cortex_types::ToolDescriptor> {
        Vec::new()
    }

    async fn open(
        &self,
        _run: &SomaRun,
        _message: &crate::models::message::Message,
        compacted: Option<&crate::service::domain::runtime::soma_business::CompactedTurn>,
    ) -> common::error::Result<Vec<ChatMessage>> {
        let mut v = vec![ChatMessage::system("sys")];
        match compacted {
            Some(c) => v.push(ChatMessage::system(format!("c:{}", c.summary))),
            None => v.push(ChatMessage::user("x".repeat(200))),
        }
        Ok(v)
    }

    async fn render(
        &self,
        _run: &SomaRun,
        _message: &crate::models::message::Message,
    ) -> ChatMessage {
        ChatMessage::user("r")
    }
}

fn char_budget_processor(
    brain: Arc<dyn ThinkBrain>,
    char_threshold: Option<usize>,
) -> ThinkProcessor {
    let mut p = ThinkProcessor::new(Arc::new(CharBudgetContext), brain, Default::default())
        .with_turn_memory(Arc::new(MemStub::new()));
    if let Some(chars) = char_threshold {
        // 通过阈值反推：把 capacity 设为该字符数（份额 100%，< 1MiB）⇒ 派生同一值
        p = p.with_context_threshold(chars as u64);
    }
    p
}

/// 字符水位：上下文很短但阈值很低 ⇒ 命中字符水位，走一次溢出压缩再继续
///
/// 同时钉「先于 token 水位」：token 用量极小（从不更新 `last_input_tokens`，
/// token 水位根本不可能触发），只有字符维能把它拦下来。
#[tokio::test]
async fn char_watermark_triggers_compaction_before_token_watermark() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::Final("<compacted_summary>字符水位压缩摘要</compacted_summary>".into()),
        Step::Final("after char compaction".into()),
    ]));
    let requests = brain.requests();
    // capacity = 150 ⇒ 字符阈值 150（初始 203 字符 ⇒ 命中）；token 阈值 150 但
    // `last_input_tokens` 恒 0（从未成功过一轮）⇒ token 维不触发
    let processor = char_budget_processor(brain, Some(150));
    assert_eq!(
        processor.context_char_threshold, 150,
        "字符阈值由 text_budget::think_input_char_threshold 派生"
    );

    let (sys, actions) = start_with_processor_for_test(processor).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;

    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "字符水位命中 ⇒ 先走一次压缩，再重建对话后 Final 一轮"
    );
    assert!(
        matches!(requests[0].messages.last(), Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")),
        "第 1 次请求应是压缩请求"
    );
    drop(requests);
    sys.shutdown();
}

/// 容量未配（threshold = 0）⇒ 字符水位不启用，不裁不压缩
#[tokio::test]
async fn unset_capacity_means_no_char_compaction() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("plain reply".into())]));
    let requests = brain.requests();
    let processor = char_budget_processor(brain, None);
    assert_eq!(
        processor.context_char_threshold, 0,
        "未配容量 ⇒ 字符水位字段为 0（不启用）"
    );

    let (sys, actions) = start_with_processor_for_test(processor).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "容量未配 ⇒ 不裁不压缩，直接一轮 Final"
    );
    sys.shutdown();
}

/// with_context_threshold(Some) 派生的字符阈值与 text_budget 单一入口一致
#[test]
fn char_threshold_is_derived_from_single_source() {
    let p = ThinkProcessor::new(
        Arc::new(TestContext::new()),
        Arc::new(ScriptBrain::new(vec![])),
        Default::default(),
    )
    .with_context_threshold(300_000);
    assert_eq!(
        p.context_char_threshold,
        crate::pkg::text_budget::think_input_char_threshold(Some(300_000)).unwrap(),
        "必须走 text_budget::think_input_char_threshold 单一真相源"
    );
    assert_eq!(p.context_char_threshold, 300_000);
}

/// R7：压缩请求自身超字符上界 ⇒ 进入压缩循环前就被裁剪（旧消息不再出现在请求里）
#[tokio::test]
async fn compact_request_is_trimmed_to_char_budget() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::Final("<compacted_summary>压缩完成</compacted_summary>".into()),
        Step::Final("done".into()),
    ]));
    let requests = brain.requests();
    let processor = char_budget_processor(brain, Some(150));

    let (sys, actions) = start_with_processor_for_test(processor).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;

    {
        let reqs = requests.lock().unwrap();
        assert!(reqs.len() >= 2, "字符水位触发压缩 + Final");
        let compact_req = &reqs[0];
        assert!(
            matches!(compact_req.messages.last(), Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")),
            "压缩指令必须保留在最后"
        );
        // 原始那条 200 字符的旧 user 消息必须先被丢掉（否则请求仍超上界）
        // 注意排除最后一条压缩指令（它本身就 ~1000 字符，且必须完整保留）
        let head = &compact_req.messages[..compact_req.messages.len().saturating_sub(1)];
        assert!(
            !head
                .iter()
                .any(|m| matches!(m, ChatMessage::User { content } if content.len() >= 200)),
            "超长的旧 user 消息必须已被裁掉：{head:?}"
        );
        // chars 估算不再包含那 200 字符
        let msg_chars =
            crate::service::domain::runtime::soma_business::think_budget::messages_chars(
                &compact_req.messages,
            );
        assert!(
            msg_chars < 1300,
            "裁剪后消息字符（含 ~900 字符压缩指令）不应再背着 200 字符旧消息：{msg_chars}"
        );
    }
    sys.shutdown();
}

/// 用给定处理器起一个 Think 系统（带 echo 工具端口），返回 (sys, actions)
async fn start_with_processor_for_test(
    processor: ThinkProcessor,
) -> (
    crate::service::domain::runtime::soma::SomaSystem<OrganismSignal, OrganismAction>,
    Arc<std::sync::Mutex<Vec<OrganismAction>>>,
) {
    let (effector, actions) = RecordingEffector::new();
    let soma = Arc::new(
        crate::service::domain::runtime::soma::Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(
                crate::service::domain::runtime::soma_business::OrganismRouter,
            ))
            .processor(Lane::Think, Arc::new(processor))
            .effector(Arc::new(effector))
            .build()
            .expect("soma"),
    );
    let sys = crate::service::domain::runtime::soma::SomaSystem::start(
        "agent-1",
        "awaken",
        test_ctx().await,
        soma,
    )
    .expect("start");
    (sys, actions)
}

// ==================== R4：重试 warn 留痕（attempt/max/backoff_ms/reason） ====================

#[derive(Clone, Default)]
struct CaptureWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl CaptureWriter {
    fn text(&self) -> String {
        let buf = self.0.lock().expect("capture lock");
        String::from_utf8_lossy(buf.as_slice()).into_owned()
    }
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_subscriber(writer: CaptureWriter) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish()
}

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime")
        .block_on(fut)
}

/// 每次重试打一条 warn，四条要素齐（attempt / max / backoff_ms / reason）
#[test]
fn retry_emits_warn_with_four_fields() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());
    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            let brain = Arc::new(ScriptBrain::new(vec![
                Step::TransientFail("EOF during chunk size line".into()),
                Step::Final("ok".into()),
            ]));
            let memory = Arc::new(MemStub::new());
            let (sys, actions) = start_sys(brain, |p| p, memory).await;
            assert_eq!(
                sys.submit(OrganismSignal::message(message("m1"))),
                SubmitOutcome::Woken(Lane::Think)
            );
            wait_long(|| has_reply_since(&actions, 0)).await;
            wait_long(|| !sys.is_active(Lane::Think)).await;
            sys.shutdown();
        });
    });

    let text = writer.text();
    assert!(
        text.contains("思考瞬态失败，本轮内重试"),
        "重试必须留 warn 痕：{text}"
    );
    for field in ["attempt", "max", "backoff_ms", "reason"] {
        assert!(text.contains(field), "warn 缺字段 {field}：{text}");
    }
    assert!(
        text.contains("EOF during chunk size line"),
        "reason 应带原失败原因：{text}"
    );
}
