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
    assert!(THINK_MAX_RETRIES <= 2, "重试次数常量必须 ≤2（总尝试 ≤3）");
    assert!(THINK_MAX_RETRIES >= 1);
}
