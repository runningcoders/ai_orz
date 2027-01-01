use super::*;
use crate::models::message::{Message, MessagePo};
use crate::pkg::RequestContext;
use crate::pkg::storage::test_support::init_for_test;
use crate::service::domain::runtime::soma::{
    Delivery, Destination, Lane, Processor, RouteDecision, Router, RunContext, Sensor, Session,
    SignalSink, Soma, SomaRun, SomaSignal, SomaSystem, SubmitOutcome,
};
use crate::service::domain::runtime::soma_business::signal::UtteranceContent;
use async_trait::async_trait;
use common::enums::{CallerType, MessageRole};
use common::error::Result;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn message(id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        from_id: "user-1".to_string(),
        to_id: "agent-1".to_string(),
        content: format!("content-{id}"),
        ..Default::default()
    })
}

#[test]
fn signal_declares_destination_delivery_and_correlation() {
    let msg = OrganismSignal::message(message("m1"));
    assert_eq!(msg.destination(), Destination::Auto);
    assert_eq!(msg.delivery(), Delivery::Latest);
    assert_eq!(msg.correlation(), None);

    let frame = OrganismSignal::reflex_frame(Vec::new());
    assert_eq!(frame.destination(), Destination::Auto);
    assert_eq!(frame.delivery(), Delivery::Latest);
    assert_eq!(frame.correlation(), None);

    let call = OrganismSignal::tool_call("c1", "search", serde_json::json!({"q": "x"}));
    assert_eq!(call.destination(), Destination::Tool);
    assert_eq!(call.delivery(), Delivery::Lossless);
    assert_eq!(call.correlation(), Some("c1"));

    let result = OrganismSignal::tool_result("c1", "ok", false);
    assert_eq!(result.destination(), Destination::Reply);
    assert_eq!(result.delivery(), Delivery::Lossless);
    assert_eq!(result.correlation(), Some("c1"));

    // 工具失败回执：仅 ToolCall 参与合成，回执为同关联的错误结果
    let failed = call.tool_failure("执行超时").expect("应合成失败回执");
    assert_eq!(failed.destination(), Destination::Reply);
    assert_eq!(failed.delivery(), Delivery::Lossless);
    assert_eq!(failed.correlation(), Some("c1"));
    assert!(matches!(
        failed,
        OrganismSignal::ToolResult { content, is_error: true, .. } if content == "Error: 执行超时"
    ));
    assert!(msg.tool_failure("x").is_none());
}

#[tokio::test]
async fn message_signal_binds_message_context_to_run() {
    let base = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let msg = Message::from_po(MessagePo {
        id: "m-ctx".to_string(),
        from_id: "user-9".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::User,
        project_id: Some("proj-1".to_string()),
        task_id: Some("task-1".to_string()),
        organization_id: Some("org-1".to_string()),
        root_user_id: "user-9".to_string(),
        ..Default::default()
    });
    let ctx = OrganismSignal::message(msg).run_context(&base);
    assert_eq!(ctx.agent_id().map(String::as_str), Some("agent-1"));
    assert_eq!(ctx.trigger_message_id().map(String::as_str), Some("m-ctx"));
    assert_eq!(ctx.project_id().map(String::as_str), Some("proj-1"));
    assert_eq!(ctx.task_id().map(String::as_str), Some("task-1"));
    assert_eq!(ctx.organization_id().map(String::as_str), Some("org-1"));
    assert_eq!(ctx.user_id().map(String::as_str), Some("user-9"));
    assert_eq!(ctx.caller_type(), CallerType::User);

    // 非消息信号沿用基准上下文
    let tool = OrganismSignal::tool_call("c1", "search", serde_json::json!({}));
    assert_eq!(tool.run_context(&base).user_id(), base.user_id());

    // 常驻基准上下文的上一轮运行字段不得泄漏到下一轮
    let stale = base
        .to_builder()
        .user_id("stale-user")
        .organization_id("stale-org")
        .project_id("stale-proj")
        .task_id("stale-task")
        .agent_id("stale-agent")
        .trigger_message_id("stale-msg")
        .build();
    let next = Message::from_po(MessagePo {
        id: "m-next".to_string(),
        from_id: "agent-2".to_string(),
        to_id: "agent-1".to_string(),
        from_role: MessageRole::Agent,
        ..Default::default()
    });
    let next_ctx = OrganismSignal::message(next).run_context(&stale);
    assert_eq!(next_ctx.user_id(), None);
    assert_eq!(next_ctx.organization_id(), None);
    assert_eq!(next_ctx.project_id(), None);
    assert_eq!(next_ctx.task_id(), None);
    assert_eq!(next_ctx.agent_id().map(String::as_str), Some("agent-1"));
    assert_eq!(
        next_ctx.trigger_message_id().map(String::as_str),
        Some("m-next")
    );

    // 显式携带上下文的消息信号原样采用（消费层补齐后的组织 / 归属用户 / 模型信息）
    let explicit = base
        .to_builder()
        .user_id("resolved-user")
        .organization_id("org-resolved")
        .trigger_message_id("m-explicit")
        .build();
    let passed =
        OrganismSignal::message_with_context(message("m-explicit"), explicit).run_context(&base);
    assert_eq!(passed.user_id().map(String::as_str), Some("resolved-user"));
    assert_eq!(
        passed.organization_id().map(String::as_str),
        Some("org-resolved")
    );
    assert_eq!(
        passed.trigger_message_id().map(String::as_str),
        Some("m-explicit")
    );
}

#[tokio::test]
async fn router_sends_message_to_think_and_frames_to_reflex() {
    let router = OrganismRouter;
    let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let ctx_run = SomaRun::new("agent-1", "awaken", ctx);
    assert_eq!(
        router.route(&ctx_run, &OrganismSignal::message(message("m1"))),
        RouteDecision::Dispatch(Lane::Think)
    );
    assert_eq!(
        router.route(&ctx_run, &OrganismSignal::reflex_frame(Vec::new())),
        RouteDecision::Dispatch(Lane::Reflex)
    );
    // 机制直投信号误入路由时忽略，不误唤醒通路
    assert_eq!(
        router.route(
            &ctx_run,
            &OrganismSignal::tool_call("c1", "search", serde_json::json!({}))
        ),
        RouteDecision::Ignore
    );
}

struct OncePuller;

#[async_trait]
impl MessagePuller for OncePuller {
    async fn pull(&self, _run: &SomaRun) -> Result<Vec<Message>> {
        Ok(vec![message("m-pull")])
    }
}

async fn wait_until(mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if cond() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("等待条件超时");
}

#[tokio::test]
async fn message_sensor_forwards_pushed_and_pulled_messages() {
    init_for_test().await;
    let run = SomaRun::new("agent-1", "awaken", RequestContext::new_system());
    let (sensor, ingress) = MessageSensor::with_capacity(4);
    let sensor = sensor.with_puller(Arc::new(OncePuller), Duration::from_millis(10));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = SignalSink::new({
        let seen = seen.clone();
        move |signal: OrganismSignal| {
            if let OrganismSignal::Message { message, .. } = signal {
                seen.lock().unwrap().push(message.id().to_string());
            }
            SubmitOutcome::Woken(Lane::Think)
        }
    });
    let handle = tokio::spawn(async move { sensor.run(&run, sink).await });

    ingress.ingest(message("m-push")).await.expect("推送成功");
    wait_until(|| {
        let seen = seen.lock().unwrap();
        seen.iter().any(|id| id == "m-push") && seen.iter().any(|id| id == "m-pull")
    })
    .await;
    handle.abort();
    let _ = handle.await;
}

#[tokio::test]
async fn message_ingress_reports_full_and_closed() {
    let (sensor, ingress) = MessageSensor::with_capacity(1);
    ingress
        .try_ingest(message("m1"))
        .expect("容量 1 首条应入队");
    assert!(ingress.try_ingest(message("m2")).is_err(), "满时应返回错误");
    drop(sensor);
    assert!(
        ingress.try_ingest(message("m3")).is_err(),
        "传感器关闭后应返回错误"
    );
}

/// 语音信号契约：Utterance / VoiceStream / VoiceTurnCommitted 三条都是 Auto + Lossless + 无关联 id
#[tokio::test]
async fn voice_signals_declare_auto_lossless_and_no_message_id() {
    init_for_test().await;
    let utt = OrganismSignal::utterance(
        "voice-1",
        3,
        UtteranceContent::Text("你好".to_string()),
        None,
    );
    assert_eq!(utt.destination(), Destination::Auto);
    assert_eq!(utt.delivery(), Delivery::Lossless);
    assert_eq!(utt.correlation(), None);
    assert!(utt.tool_failure("x").is_none());
    let json = serde_json::to_value(&utt).expect("序列化");
    assert_eq!(json["type"], "utterance");
    assert_eq!(json["voice_id"], "voice-1");
    assert_eq!(json["seq"], 3);
    assert_eq!(json["chars"], 2);
    assert!(
        json.get("message_id").is_none(),
        "Utterance 不落库、不携带 message_id"
    );

    let stream = OrganismSignal::voice_stream("voice-1", Arc::new(RequestContext::new_system()));
    assert_eq!(stream.destination(), Destination::Auto);
    assert_eq!(stream.delivery(), Delivery::Lossless);
    assert_eq!(stream.correlation(), None);
    assert_eq!(
        serde_json::to_value(&stream).unwrap()["type"],
        "voice_stream"
    );

    let committed = OrganismSignal::voice_turn_committed("voice-1", 7);
    assert_eq!(committed.destination(), Destination::Auto);
    assert_eq!(committed.delivery(), Delivery::Lossless);
    assert_eq!(committed.correlation(), None);
    let json = serde_json::to_value(&committed).unwrap();
    assert_eq!(json["type"], "voice_turn_committed");
    assert_eq!(json["voice_id"], "voice-1");
    assert_eq!(json["seq"], 7, "提交回执必须带提交 turn 的段号");

    // 通路枚举：Lane::Voice 的稳定标识
    assert_eq!(Lane::Voice.as_str(), "voice");
}

#[tokio::test]
async fn utterance_signal_carries_its_own_context() {
    let base = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let call_ctx = base
        .to_builder()
        .user_id("user-7")
        .agent_id("agent-1")
        .project_id("proj-v")
        .task_id("task-v")
        .build();
    let signal = OrganismSignal::utterance(
        "voice-1",
        1,
        UtteranceContent::Text("hi".to_string()),
        Some(Arc::new(call_ctx)),
    );
    let run_ctx = signal.run_context(&base);
    assert_eq!(run_ctx.user_id().map(String::as_str), Some("user-7"));
    assert_eq!(run_ctx.project_id().map(String::as_str), Some("proj-v"));
    assert_eq!(run_ctx.task_id().map(String::as_str), Some("task-v"));
    assert_eq!(run_ctx.agent_id().map(String::as_str), Some("agent-1"));
}

#[tokio::test]
async fn router_dispatches_voice_signals_to_think_and_voice_lanes() {
    let router = OrganismRouter;
    let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    assert_eq!(
        router.route(
            &run,
            &OrganismSignal::utterance("voice-1", 1, UtteranceContent::Text("hi".into()), None)
        ),
        RouteDecision::Dispatch(Lane::Think),
        "Utterance 进慢通路思考"
    );
    assert_eq!(
        router.route(
            &run,
            &OrganismSignal::voice_stream("voice-1", Arc::new(RequestContext::new_system()))
        ),
        RouteDecision::Dispatch(Lane::Voice),
        "VoiceStream 唤醒耳器官（Lane::Voice）"
    );
    assert_eq!(
        router.route(&run, &OrganismSignal::voice_turn_committed("voice-1", 1)),
        RouteDecision::Dispatch(Lane::Voice),
        "VoiceTurnCommitted 回耳侧清 uncommitted"
    );
}

/// 永不读取收件箱的 Think 处理器：把无损队列占满（验证 Utterance 满时拒绝而非覆盖）
struct HoldProcessor;

impl Processor<OrganismSignal, OrganismAction> for HoldProcessor {
    fn name(&self) -> &str {
        "hold-think"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        Ok(Box::new(HoldSession))
    }
}

struct HoldSession;

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for HoldSession {
    async fn run(&mut self, _cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        std::future::pending::<()>().await;
        Ok(())
    }
}

/// C5：Utterance 是无损投递 —— 无损队列满时被拒（不覆盖最旧），并计入 inbox_rejected
#[tokio::test]
async fn utterance_is_lossless_rejected_when_inbox_full() {
    let soma = Arc::new(
        Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(OrganismRouter))
            .processor(Lane::Think, Arc::new(HoldProcessor))
            .inbox_capacity(4)
            .lossless_capacity(1)
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = SomaSystem::start(
        "agent-1",
        "awaken",
        crate::service::domain::runtime::soma_business::test_support::test_ctx().await,
        soma,
    )
    .expect("实例应启动成功");

    assert_eq!(
        sys.submit(OrganismSignal::utterance(
            "voice-1",
            1,
            UtteranceContent::Text("第一段".into()),
            None
        )),
        SubmitOutcome::Woken(Lane::Think),
        "首条 Utterance 唤醒 Think Run"
    );
    let second = sys.submit(OrganismSignal::utterance(
        "voice-1",
        2,
        UtteranceContent::Text("第一段第二段".into()),
        None,
    ));
    assert!(
        matches!(second, SubmitOutcome::Dropped(_)),
        "无损队列满 ⇒ 拒绝（不覆盖最旧），实际 {second:?}"
    );
    assert_eq!(sys.stats().inbox_rejected, 1, "拒绝计数 +1");
    sys.shutdown();
}

/// A1 回归：耳会话已退出（`VoiceEarState` 无在途槽位）后投一条 `VoiceTurnCommitted`
/// 到 `Lane::Voice` —— Run 数必须在有限步内收敛，不得进入「空 Run 自循环」。
///
/// 事故根因：`IdleSession::run` 不消费收件箱就返回 → `RunDriver::drive` 把同一条
/// 唤醒信号 re-submit 给自己 → 立刻又开一个 Run → 无限循环（峰值 ~1.3 万对/秒，
/// 把 soma_trace 写到 66.5 GiB）。修前此用例必失败（woken 失控增长）。
#[tokio::test]
async fn voice_turn_committed_without_active_call_converges_without_self_loop() {
    let ctx = crate::service::domain::runtime::soma_business::test_support::test_ctx().await;
    let state =
        Arc::new(crate::service::domain::runtime::soma_business::voice::VoiceEarState::new());
    let soma = Arc::new(
        Soma::<OrganismSignal, OrganismAction>::builder()
            .router(Arc::new(OrganismRouter))
            .processor(
                Lane::Voice,
                Arc::new(
                    crate::service::domain::runtime::soma_business::voice::VoiceProcessor::new(
                        state,
                    ),
                ),
            )
            .build()
            .expect("soma 应构建成功"),
    );
    let sys = SomaSystem::start("agent-1", "awaken", ctx, soma).expect("实例应启动成功");

    let outcome = sys.submit(OrganismSignal::voice_turn_committed("voice-1", 1));
    assert_eq!(
        outcome,
        SubmitOutcome::Woken(Lane::Voice),
        "无在途通话时 VoiceTurnCommitted 仍会唤醒一次 Voice Run"
    );

    // 给足时间让 re-submit 链跑完：若存在自激，woken 会疯涨（修前实测上千）
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stats = sys.stats();
    // 收紧到「源头切断」而非「被止损兜住」：空会话自己排空收件箱 ⇒ 不会有可重投的信号，
    // 因此既不该多开 Run，也不该触发框架止损（否则测的是 A2 兜底、不是 ear 的修复）。
    assert_eq!(
        stats.woken, 1,
        "源头切断：只应开 1 个 Run（空会话排空后不再重投）：woken={} runs_finished={}",
        stats.woken, stats.runs_finished
    );
    assert_eq!(
        stats.resubmit_aborted, 0,
        "耳空会话应在源头收敛，不应依赖框架止损兜底"
    );
    assert!(!sys.is_active(Lane::Voice), "收敛后不应仍有活跃 Voice Run");
    sys.shutdown();
}
