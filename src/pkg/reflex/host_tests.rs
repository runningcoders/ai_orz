use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::enums::EventTopic;

use super::ReflexHost;
use crate::models::events::{ReflexInputEvent, ReflexOutputEvent};
use crate::models::reflex_artifact::ReflexArtifact;
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::aop::Event;
use crate::pkg::reflex::SensorSignal;
use crate::pkg::reflex::bridge::{ReflexArtifactStore, ReflexBrainHook};
use crate::pkg::reflex::context::ReflexContext;
use crate::pkg::reflex::stream::{GuidanceItem, SharedGuidanceStream};

#[test]
fn reflex_events_bind_to_distinct_topics() {
    let signal = SensorSignal::new("screen", "frame", serde_json::json!({"w": 1}));
    let input = ReflexInputEvent::new("agent-1", signal.clone());
    let output = ReflexOutputEvent::observed("agent-1", &signal);

    assert_eq!(input.kind(), EventTopic::AgentReflexInput);
    assert_eq!(output.kind(), EventTopic::AgentReflexOutput);
    assert_eq!(input.order_key(), "agent-1");
    assert_eq!(output.order_key(), "agent-1");
    // 输出只带摘要，不回传整帧 body
    assert!(output.payload.get("w").is_none());
}

#[tokio::test]
async fn host_start_stop_is_idempotent() {
    let host = ReflexHost::new();

    assert!(host.ensure_started("agent-1"));
    assert!(!host.ensure_started("agent-1"), "重复启动不得再开一个循环");

    assert!(host.stop("agent-1").await);
    assert!(!host.stop("agent-1").await, "重复停机是幂等 no-op");
}

/// 旁路系统 ctx 必须继承会话绑定的 organization_id，否则大脑回复落库时
/// organization_id 为 NULL，刷新后被按组织隔离的历史查询过滤掉（仅实时 SSE 可见）。
#[tokio::test]
async fn system_ctx_for_agent_carries_binding_organization_id() {
    crate::pkg::storage::test_support::init_for_test().await;
    let binding = ReflexContext::new("proj-1", "task-1", "user-1").with_organization_id("org-1");
    let ctx = super::system_ctx_for_agent("agent-1", Some(&binding));
    assert_eq!(ctx.organization_id(), Some(&"org-1".to_string()));
    assert_eq!(ctx.user_id(), Some(&"user-1".to_string()));
    assert_eq!(ctx.project_id(), Some(&"proj-1".to_string()));
    assert_eq!(ctx.task_id(), Some(&"task-1".to_string()));

    // 无组织绑定（旧调用 / 测试）不写空串
    let legacy = ReflexContext::new("proj-1", "task-1", "user-1");
    let ctx = super::system_ctx_for_agent("agent-1", Some(&legacy));
    assert_eq!(ctx.organization_id(), None);
}

#[test]
fn dropped_event_keeps_only_diagnostic_payload() {
    let signal = SensorSignal::new(
        "user",
        "message_guidance",
        serde_json::json!({
            "message_id": "msg-1",
            "content": "现在开始玩原神",
        }),
    );
    let event = ReflexOutputEvent::dropped("agent-1", &signal, "no_session");

    assert_eq!(event.output_kind, "signal_dropped");
    assert_eq!(event.kind(), EventTopic::AgentReflexOutput);
    assert_eq!(event.payload["reason"], "no_session");
    assert_eq!(event.payload["message_id"], "msg-1");
    assert!(
        event.payload.get("content").is_none(),
        "丢弃事件不得回传正文"
    );
}

#[tokio::test]
async fn route_input_without_session_is_a_no_error_drop() {
    // `RequestContext::new_system()` 内部取全局 Storage（AOP 测试同一约定）
    crate::pkg::storage::test_support::init_for_test().await;
    let host = ReflexHost::new();
    let signal = SensorSignal::new("game", "frame", serde_json::json!({"w": 1}));
    let event = serde_json::to_value(ReflexInputEvent::new("agent-1", signal)).unwrap();

    // 无会话时按快通道语义丢弃：不重建、不报错（output sink 未绑定，跳过事件上报）
    assert!(
        host.route_input(RequestContext::new_system(), event)
            .await
            .is_ok()
    );
    assert!(
        host.ensure_started("agent-1"),
        "丢弃事件不应顺手创建 session"
    );
    host.stop("agent-1").await;
}

#[tokio::test]
async fn supervisor_recovers_crashed_session_only_while_mode_is_reflex() {
    crate::pkg::storage::test_support::init_for_test().await;
    let host = Arc::new(ReflexHost::new());
    host.start_supervisor();

    let agent_id = "agent-supervisor-test";
    AgentRuntimeStateManager::global().enter_reflex(agent_id, None, None);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        host.has_session(agent_id),
        "mode=Reflex 时监督者应补齐未就绪的 session"
    );

    assert!(host.crash_session_for_test(agent_id).await);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        host.has_session(agent_id),
        "意外结束的循环应被重建（仅恢复循环，不补信号）"
    );

    AgentRuntimeStateManager::global().exit_reflex(agent_id);
    assert!(host.stop(agent_id).await);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        !host.has_session(agent_id),
        "用户主动退出 reflex 后不得复活"
    );

    host.stop_supervisor().await;
    AgentRuntimeStateManager::global().enter_reflex(agent_id, None, None);
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        !host.has_session(agent_id),
        "AOP 停机屏障后不得再建 session"
    );
    AgentRuntimeStateManager::global().exit_reflex(agent_id);
}

#[derive(Debug, Default)]
struct StubArtifactStore {
    current: Mutex<Option<ReflexArtifact>>,
    changes: Mutex<usize>,
}

#[async_trait]
impl ReflexArtifactStore for StubArtifactStore {
    async fn load(&self, _ctx: &RequestContext, _agent_id: &str) -> Result<ReflexArtifact, String> {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "no artifact".to_string())
    }

    async fn on_changed(&self, _ctx: &RequestContext, _agent_id: &str, _artifact: &ReflexArtifact) {
        *self.changes.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    }
}

/// 产物生效语义护栏：锚点固定一份、覆盖写；宿主从锚点读到的新版本整体替换内存
/// 快照（不是 merge，旧 skills 不残留），未变化时不做任何通知。快通道只读这份
/// 内存缓存，因此「反射模式下加载哪一个」的答案是宿主缓存的最新一版。
#[tokio::test]
async fn artifact_refresh_replaces_whole_snapshot_only_on_change() {
    // `system_ctx_for_agent` 会经 `RequestContext` 取全局 Storage（与其他 AOP 用例同一约定）
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();
    let host = ReflexHost::new();
    let store = Arc::new(StubArtifactStore::default());
    host.bind_artifact_store(store.clone());
    let agent_id = "agent-artifact-refresh-test";

    let v1 = ReflexArtifact {
        game_id: "bomberman".to_string(),
        game_name: "泡泡堂".to_string(),
        skills: vec!["reflex-bomberman".to_string()],
        ..Default::default()
    };
    *store.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(v1.clone());

    host.refresh_artifact(&ctx, agent_id).await;
    assert_eq!(*store.changes.lock().unwrap_or_else(|e| e.into_inner()), 1);
    assert_eq!(
        host.artifacts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id),
        Some(&v1)
    );

    // 同一份内容再刷：不重复替换、不重复通知
    host.refresh_artifact(&ctx, agent_id).await;
    assert_eq!(*store.changes.lock().unwrap_or_else(|e| e.into_inner()), 1);

    // 新版本整体替换：旧 skills 不残留
    let v2 = ReflexArtifact {
        game_id: "tetris".to_string(),
        game_name: "俄罗斯方块".to_string(),
        skills: vec!["reflex-tetris".to_string()],
        updated_at: v1.updated_at + 1,
        ..Default::default()
    };
    *store.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(v2.clone());

    host.refresh_artifact(&ctx, agent_id).await;
    assert_eq!(*store.changes.lock().unwrap_or_else(|e| e.into_inner()), 2);
    let cached = host
        .artifacts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(agent_id)
        .cloned()
        .expect("刷新后应有缓存");
    assert_eq!(cached, v2);
    assert_eq!(cached.skills, vec!["reflex-tetris"]);
}

/// 记录型大脑替身：每次 handle_guidance 取一条首指导，并把锚点里其余消息全部
/// drain 进来（模拟 run_think 每轮注入），验证单 worker + 接力不丢消息。
#[derive(Debug, Default)]
struct RecordingBrain {
    handled: Arc<Mutex<Vec<String>>>,
    calls: Arc<Mutex<usize>>,
}

#[async_trait]
impl ReflexBrainHook for RecordingBrain {
    async fn handle_guidance(
        &self,
        _ctx: &RequestContext,
        _agent_id: &str,
        item: &GuidanceItem,
        stream: &SharedGuidanceStream,
    ) {
        *self.calls.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        let mut got = vec![item.inline.clone().unwrap_or_default()];
        while let Some(next) = stream.drain_one() {
            got.push(next.inline.unwrap_or_default());
        }
        self.handled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(got);
    }
}

/// 连发指导只起一个 worker：消息全部进同一锚点，由 run_think drain 注入，
/// 不再每条 spawn 一个独立思考。worker 跑完确认队列已空才释放单飞标志。
#[tokio::test]
async fn enqueue_guidance_single_worker_drains_all() {
    crate::pkg::storage::test_support::init_for_test().await;
    let host = ReflexHost::new();
    let brain = Arc::new(RecordingBrain::default());
    host.bind_brain_hook(brain.clone());
    let ctx = RequestContext::new_system();

    assert!(host.enqueue_guidance(&ctx, "agent-stream", GuidanceItem::inline("第一条", "", "")));
    assert!(!host.enqueue_guidance(&ctx, "agent-stream", GuidanceItem::inline("第二条", "", "")));
    assert!(!host.enqueue_guidance(&ctx, "agent-stream", GuidanceItem::inline("第三条", "", "")));

    // worker 是异步 task：等它把所有消息处理完（drain_all 一次带走剩余两条）
    tokio::time::sleep(Duration::from_millis(100)).await;
    let handled = brain
        .handled
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(handled, vec!["第一条", "第二条", "第三条"]);
    assert_eq!(
        *brain.calls.lock().unwrap_or_else(|e| e.into_inner()),
        1,
        "只跑一次思考"
    );
}

/// worker 结束后新消息能再起一轮：退出复盘就是这条路径——会话已停，
/// 但异步大脑仍接得住新入队的复盘指令。
#[tokio::test]
async fn enqueue_after_idle_starts_a_new_worker() {
    crate::pkg::storage::test_support::init_for_test().await;
    let host = ReflexHost::new();
    let brain = Arc::new(RecordingBrain::default());
    host.bind_brain_hook(brain.clone());
    let ctx = RequestContext::new_system();

    assert!(host.enqueue_guidance(&ctx, "agent-2", GuidanceItem::inline("指导", "", "")));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !super::stream_for(&host.guidance, "agent-2").is_running(),
        "第一轮应已结束"
    );

    assert!(host.enqueue_guidance(&ctx, "agent-2", GuidanceItem::inline("退出复盘", "", "")));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let handled = brain
        .handled
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(handled, vec!["指导", "退出复盘"]);
    assert_eq!(
        *brain.calls.lock().unwrap_or_else(|e| e.into_inner()),
        2,
        "两轮各一次思考"
    );
}

/// 进入专注模式的首次产物加载失败（还没有任何产物）只记日志，不自动拉起大脑思考；
/// 运行期产物更新失败才通知大脑闭环修正。
#[tokio::test]
async fn artifact_load_failure_on_entry_does_not_spawn_brain() {
    crate::pkg::storage::test_support::init_for_test().await;
    let host = ReflexHost::new();
    let store = Arc::new(StubArtifactStore::default());
    host.bind_artifact_store(store);
    let brain = Arc::new(RecordingBrain::default());
    host.bind_brain_hook(brain.clone());
    let ctx = RequestContext::new_system();
    let agent_id = "agent-entry-silent-test";

    AgentRuntimeStateManager::global().enter_reflex(agent_id, None, None);
    host.refresh_artifact_on_entry(&ctx, agent_id, None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        brain
            .handled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "进入专注模式时缺产物不得自动拉起大脑思考"
    );

    host.refresh_artifact(&ctx, agent_id).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let handled = brain
        .handled
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(handled.len(), 1, "运行期更新失败仍应通知大脑一次");
    assert!(
        handled[0].contains("反射产物加载失败"),
        "通知正文应说明产物加载失败: {handled:?}"
    );
    AgentRuntimeStateManager::global().exit_reflex(agent_id);
}

/// 大脑思考失败清掉本 build 的已反馈记录，保证同情况可重试；
/// 成功推进轮次只切 trace run_id，不动判重状态（它按产物 build 分区）。
#[tokio::test]
async fn failed_brain_thought_clears_reported_scenes() {
    use crate::pkg::reflex::{BrainReportEntry, BrainReportState};

    let host = ReflexHost::new();
    assert!(host.ensure_started("agent-report"));

    let report = {
        let sessions = host.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions
            .get("agent-report")
            .expect("会话应已注册")
            .brain_report()
    };
    let key = BrainReportState::fingerprint("frame|x=3", "left,attack");
    let entry = || BrainReportEntry {
        key: key.clone(),
        reason: "StrategyStuck".to_string(),
        summary: "请大脑改规则树".to_string(),
        failed_at_ms: None,
        attempts: 0,
    };
    assert!(
        report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record("b1", entry())
    );

    host.clear_brain_report("agent-report");
    assert!(
        !report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key),
        "失败重试必须清掉已反馈记录"
    );

    report
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record("b1", entry());
    assert_eq!(host.advance_strategy_round("agent-report"), Some(2));
    assert!(
        report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key),
        "轮次只切 trace run_id，不清按 build 分区的判重状态"
    );

    assert!(host.stop("agent-report").await);
}

#[test]
fn signal_context_falls_back_to_session_binding() {
    assert_eq!(
        super::non_empty_or_binding(Some("proj-msg"), Some("proj-bind")),
        "proj-msg"
    );
    assert_eq!(
        super::non_empty_or_binding(Some("   "), Some("proj-bind")),
        "proj-bind"
    );
    assert_eq!(
        super::non_empty_or_binding(None, Some("proj-bind")),
        "proj-bind"
    );
    assert_eq!(super::non_empty_or_binding(None, None), "");
}

#[test]
fn brain_intervene_lead_distinguishes_strategy_stuck_from_flow() {
    use crate::pkg::reflex::BrainInterveneReason;

    let stuck = super::brain_intervene_lead(BrainInterveneReason::StrategyStuck, Some("frame"), 3);
    assert!(stuck.contains("策略卡住"), "策略卡住要有明确标题");
    assert!(stuck.contains("fs_write"), "策略卡住必须引导大脑改脚本");
    assert!(stuck.contains("script.rhai"));
    assert!(stuck.contains("fn decide(input)"));
    assert!(stuck.contains("mem_incr"), "跨帧历史要引导用 mem_* 自维护");
    assert!(!stuck.contains("ruleset"), "不得再引导改旧规则集");
    assert!(!stuck.contains("hist_"), "框架不再注入 hist_*");
    assert!(
        stuck.contains("frame") && stuck.contains("3 次"),
        "带上场景与计数"
    );

    let flow = super::brain_intervene_lead(BrainInterveneReason::FlowOperation, None, 0);
    assert!(flow.contains("流程动作"), "流程介入保持原提示");
    assert!(!flow.contains("fs_write"), "流程介入不该要求改规则");
}
