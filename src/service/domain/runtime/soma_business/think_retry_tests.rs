//! 思考瞬时故障有界重试（R2/R3/R4/R5）与 token 前置水位（R6）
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

// ==================== R6：token 水位 ====================

/// token 水位测试用上下文：无工具（排除 tools 底座干扰），首次 open 给一条很长的
/// 用户消息；压缩重建（`compacted.is_some()`）后只留一条短消息 ⇒ 水位不再命中。
struct TokenBudgetContext;

#[async_trait::async_trait]
impl crate::service::domain::runtime::soma_business::ThinkContext for TokenBudgetContext {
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
            None => v.push(ChatMessage::user("字".repeat(200))),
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

fn token_budget_processor(brain: Arc<dyn ThinkBrain>, threshold: Option<u64>) -> ThinkProcessor {
    let mut p = ThinkProcessor::new(Arc::new(TokenBudgetContext), brain, Default::default())
        .with_turn_memory(Arc::new(MemStub::new()));
    if let Some(t) = threshold {
        p = p.with_context_threshold(t);
    }
    p
}

/// 真实 token 水位：模型回报的 `usage.input_tokens` 达标后，**下一轮主动压缩**
///
/// 钉「不先于模型回报」：首轮发请求前本地估算已达 203 token（阈值 150），
/// 但真实回报为 0 ⇒ 不得压缩；第二轮真实回报 150 ⇒ 轮前才触发压缩。
#[tokio::test]
async fn real_token_watermark_triggers_compaction_before_next_round() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCallWithUsage(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
            TokenUsage {
                input_tokens: 150,
                ..Default::default()
            },
        ),
        Step::Final("<compacted_summary>真实token水位压缩摘要</compacted_summary>".into()),
        Step::Final("after real compaction".into()),
    ]));
    let requests = brain.requests();
    let processor = token_budget_processor(brain, Some(150));
    assert_eq!(
        processor.context_threshold, 150,
        "token 阈值由 text_budget::think_input_token_threshold 派生"
    );

    let (tool, _calls) = EchoToolPort::new();
    let (sys, actions) = start_with_tool_for_test(processor, Arc::new(tool)).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;

    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        3,
        "工具轮 + 一次压缩 + 重建后的最终轮（首轮估算超阈值不得抢跑）"
    );
    assert!(
        matches!(requests[1].messages.last(), Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")),
        "第 2 次请求应是压缩请求"
    );
    assert!(
        requests[2].messages.iter().any(|m| matches!(m, ChatMessage::System { content } if content.contains("真实token水位压缩摘要"))),
        "重建后的对话应带上压缩摘要"
    );
    drop(requests);
    sys.shutdown();
}

/// 本地估算远超阈值但模型真实回报未达标 ⇒ 绝不触发压缩（2027-01-02 事故回归）
///
/// 事故形态：启发式估算高估真实 token 约 2.4~2.9 倍，真实仅 ~100K / 262K
/// 就反复压缩。压缩触发必须只信真实 `usage.input_tokens`。
#[tokio::test]
async fn preflight_estimate_does_not_trigger_compaction() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("plain reply".into())]));
    let requests = brain.requests();
    let processor = token_budget_processor(brain, Some(150));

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
        "真实 token 为 0 ⇒ 估算再高也不得压缩"
    );
    sys.shutdown();
}

/// 容量未配（threshold = 0）⇒ token 水位不启用，不裁不压缩
#[tokio::test]
async fn unset_capacity_means_no_token_compaction() {
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("plain reply".into())]));
    let requests = brain.requests();
    let processor = token_budget_processor(brain, None);
    assert_eq!(
        processor.context_threshold, 0,
        "未配容量 ⇒ token 水位为 0（不启用）"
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

/// with_context_threshold(Some) 派生的 token 阈值与 text_budget 单一入口一致
#[test]
fn token_threshold_is_derived_from_single_source() {
    let p = ThinkProcessor::new(
        Arc::new(TestContext::new()),
        Arc::new(ScriptBrain::new(vec![])),
        Default::default(),
    )
    .with_context_threshold(300_000);
    assert_eq!(
        p.context_threshold,
        crate::pkg::text_budget::think_input_token_threshold(Some(300_000)).unwrap() as u64,
        "必须走 text_budget::think_input_token_threshold 单一真相源"
    );
    assert_eq!(
        p.context_threshold,
        crate::pkg::text_budget::share::THINK_INPUT_TOKEN_HARD_CAP as u64
    );
}

/// 工具描述符底座（估算很大）本身不得触发溢出压缩，只看真实 token 回报
///
/// 事故形态：59~125 个工具描述符被算进请求估算后，每次压缩重建都会立刻再次
/// 超限，连烧 `MAX_OVERFLOW_COMPACTIONS` 次后误报失败。
#[tokio::test]
async fn tools_baseline_without_real_usage_does_not_compact() {
    struct ToolsBaselineContext;
    #[async_trait::async_trait]
    impl crate::service::domain::runtime::soma_business::ThinkContext for ToolsBaselineContext {
        fn tools(&self) -> Vec<crate::models::cortex_types::ToolDescriptor> {
            vec![crate::models::cortex_types::ToolDescriptor {
                name: "big_tool".into(),
                description: "字".repeat(200),
                parameters: serde_json::json!({"type": "object"}),
            }]
        }
        async fn open(
            &self,
            _run: &SomaRun,
            _message: &crate::models::message::Message,
            _compacted: Option<&crate::service::domain::runtime::soma_business::CompactedTurn>,
        ) -> common::error::Result<Vec<ChatMessage>> {
            Ok(vec![ChatMessage::system("sys"), ChatMessage::user("hi")])
        }
        async fn render(
            &self,
            _run: &SomaRun,
            _message: &crate::models::message::Message,
        ) -> ChatMessage {
            ChatMessage::user("r")
        }
    }
    let brain = Arc::new(ScriptBrain::new(vec![Step::Final("ok".into())]));
    let requests = brain.requests();
    let processor = ThinkProcessor::new(Arc::new(ToolsBaselineContext), brain, Default::default())
        .with_context_threshold(150);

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
        "工具底座超阈值不得触发压缩空转"
    );
    sys.shutdown();
}

/// 真实 token 持续达标时压缩有界（MAX_OVERFLOW_COMPACTIONS 兜底，不无限空转）
#[tokio::test]
async fn overflow_compaction_is_bounded_by_max_attempts() {
    let mut steps = Vec::new();
    for _ in 0..(MAX_OVERFLOW_COMPACTIONS + 2) {
        steps.push(Step::ToolCallWithUsage(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
            TokenUsage {
                input_tokens: 150,
                ..Default::default()
            },
        ));
        steps.push(Step::Final(
            "<compacted_summary>摘要</compacted_summary>".into(),
        ));
    }
    let brain = Arc::new(ScriptBrain::new(steps));
    let requests = brain.requests();
    let mem = Arc::new(MemStub::new());
    let mut processor = token_budget_processor(brain, Some(150));
    processor = processor.with_turn_memory(mem.clone());

    let (tool, _calls) = EchoToolPort::new();
    let (sys, _actions) = start_with_tool_for_test(processor, Arc::new(tool)).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| !sys.is_active(Lane::Think)).await;
    let aborts = mem.aborts.lock().unwrap();
    assert_eq!(aborts.len(), 1, "达上限应以终态失败收尾");
    assert!(
        aborts[0]
            .1
            .as_deref()
            .is_some_and(|r| r.contains("上下文溢出压缩达到上限")),
        "失败原因应指明压缩上限：{:?}",
        aborts[0].1
    );
    drop(aborts);
    assert_eq!(
        requests.lock().unwrap().len(),
        2 * MAX_OVERFLOW_COMPACTIONS + 1,
        "压缩次数应被上限截断"
    );
    sys.shutdown();
}

/// 压缩的整体输入直取模型响应真实 `usage.input_tokens`：发前不按本地估算裁 messages
/// （旧消息原样保留，只兜上游 1 MiB 字符硬顶；真实 token 达标后下一轮主动压缩）
#[tokio::test]
async fn compact_request_is_not_trimmed_by_local_estimate() {
    let brain = Arc::new(ScriptBrain::new(vec![
        Step::ToolCallWithUsage(
            vec![ToolCallRequest {
                id: "c1".into(),
                name: "echo".into(),
                arguments: json!({}),
            }],
            None,
            TokenUsage {
                input_tokens: 150,
                ..Default::default()
            },
        ),
        Step::Final("<compacted_summary>压缩完成</compacted_summary>".into()),
        Step::Final("done".into()),
    ]));
    let requests = brain.requests();
    let processor = token_budget_processor(brain, Some(150));
    let (tool, _calls) = EchoToolPort::new();
    let (sys, actions) = start_with_tool_for_test(processor, Arc::new(tool)).await;
    assert_eq!(
        sys.submit(OrganismSignal::message(message("m1"))),
        SubmitOutcome::Woken(Lane::Think)
    );
    wait_long(|| has_reply_since(&actions, 0)).await;
    wait_long(|| !sys.is_active(Lane::Think)).await;

    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 3, "工具轮 + 压缩 + Final");
        let compact_req = &reqs[1];
        assert!(
            matches!(compact_req.messages.last(), Some(ChatMessage::User { content }) if content.contains("【上下文压缩任务】")),
            "压缩指令必须保留在最后"
        );
        // 原始那条 200 字符的旧 user 消息必须原样保留：不再按本地估算提前裁剪
        let head = &compact_req.messages[..compact_req.messages.len().saturating_sub(1)];
        assert!(
            head.iter()
                .any(|m| matches!(m, ChatMessage::User { content } if content.len() >= 200)),
            "发前不应按本地估算裁掉旧 user 消息：{head:?}"
        );
    }
    sys.shutdown();
}

/// 带指定工具端口启动 Think 系统（真实 token 触发压缩的用例需要工具回执驱动下一轮）
async fn start_with_tool_for_test(
    processor: ThinkProcessor,
    tool: Arc<dyn crate::service::domain::runtime::soma::ToolPort<OrganismSignal>>,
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
            .tool(tool)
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
