use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::super::sensor::ReflexFrameSensor;
use super::*;
use crate::models::events::ReflexOutputEvent;
use crate::models::reflex_artifact::{ReflexArtifact, ReflexPollSignalSpec, ReflexPollSpec};
use crate::pkg::RequestContext;
use crate::pkg::reflex::bridge::{
    ReflexBrainHook, ReflexDecisionHook, ReflexPollHook, ReflexSessionClose,
};
use crate::pkg::reflex::decision::ReflexDecisionSource;
use crate::pkg::reflex::script::ScriptProgram;
use crate::pkg::reflex::stream::SharedGuidanceStream;
use crate::service::domain::runtime::soma::{Lane, Soma, SomaSystem};
use crate::service::domain::runtime::soma_business::OrganismRouter;
use crate::service::domain::runtime::soma_business::test_support::{
    RecordingEffector, test_ctx, wait_until,
};
use crate::service::domain::runtime::soma_business::{OrganismAction, OrganismSignal};

/// 可编译的最小策略脚本（仅用于让产物带「编译快照已就绪」标记）
fn ready_artifact(poll: Option<ReflexPollSpec>) -> ReflexArtifact {
    let program = ScriptProgram::compile(
        r#"fn decide(input) { #{ route: "act", actions: ["game_action_move.up"] } }"#,
    )
    .expect("测试脚本必须可编译");
    ReflexArtifact {
        game_id: "bomberman".to_string(),
        game_name: "泡泡堂".to_string(),
        skills: vec!["reflex-bomberman".to_string()],
        build: "b1".to_string(),
        script_program: Some(Arc::new(program)),
        poll,
        ..Default::default()
    }
}

/// 固定返回同一份决策的策略脑替身
#[derive(Debug)]
struct FixedDecision {
    decision: ReflexDecision,
    calls: Arc<Mutex<usize>>,
}

impl FixedDecision {
    fn new(decision: ReflexDecision) -> Self {
        Self {
            decision,
            calls: Arc::new(Mutex::new(0)),
        }
    }
}

#[async_trait]
impl ReflexDecisionHook for FixedDecision {
    async fn decide(
        &self,
        _ctx: &RequestContext,
        _agent_id: &str,
        _artifact: &ReflexArtifact,
        _signals: &[SensorSignal],
        _trace: &crate::pkg::reflex::decision::ReflexTraceContext,
    ) -> Option<ReflexDecision> {
        *self.calls.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Some(self.decision.clone())
    }

    async fn on_session_stopped(
        &self,
        _ctx: &RequestContext,
        _agent_id: &str,
        _trace: &crate::pkg::reflex::decision::ReflexTraceContext,
        _close: ReflexSessionClose,
    ) {
    }
}

/// 记录型大脑替身：记下入队指导的内容
#[derive(Debug, Default)]
struct RecordingBrain {
    items: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ReflexBrainHook for RecordingBrain {
    async fn handle_guidance(
        &self,
        _ctx: &RequestContext,
        _agent_id: &str,
        item: &GuidanceItem,
        _stream: &SharedGuidanceStream,
    ) {
        self.items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(item.inline.clone().unwrap_or_default());
    }
}

/// 固定返回一帧的拉取替身
#[derive(Debug)]
struct FixedPoll {
    polls: Arc<Mutex<usize>>,
}

#[async_trait]
impl ReflexPollHook for FixedPoll {
    async fn poll(
        &self,
        _ctx: &RequestContext,
        _agent_id: &str,
        _spec: &ReflexPollSpec,
    ) -> Option<SensorSignal> {
        *self.polls.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Some(SensorSignal::new(
            "game",
            "state",
            serde_json::json!({"hp": 100}),
        ))
    }
}

/// 装配一个只挂反射处理器（与可选传感器）的中枢实例，挂到记录效应器上
async fn start_reflex_system(
    shared: Arc<ReflexShared>,
    state: Arc<ReflexAgentState>,
    with_sensor: bool,
) -> (
    SomaSystem<OrganismSignal, OrganismAction>,
    Arc<Mutex<Vec<OrganismAction>>>,
) {
    let ctx = test_ctx().await;
    let (effector, actions) = RecordingEffector::new();
    let mut builder = Soma::<OrganismSignal, OrganismAction>::builder()
        .router(Arc::new(OrganismRouter))
        .processor(
            Lane::Reflex,
            Arc::new(ReflexProcessor::new(
                Arc::clone(&shared),
                Arc::clone(&state),
            )),
        )
        .effector(Arc::new(effector));
    if with_sensor {
        builder = builder.sensor(Arc::new(ReflexFrameSensor::new("agent-1", shared, state)));
    }
    let soma = Arc::new(builder.build().expect("soma 应构建成功"));
    let system = SomaSystem::start("agent-1", "reflex", ctx, soma).expect("中枢实例应启动成功");
    (system, actions)
}

async fn shut_down(system: SomaSystem<OrganismSignal, OrganismAction>) {
    system.cancel(Lane::Reflex);
    wait_until(|| !system.is_active(Lane::Reflex)).await;
    system.shutdown();
}

fn output_events(actions: &Arc<Mutex<Vec<OrganismAction>>>) -> Vec<ReflexOutputEvent> {
    actions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|action| match action {
            OrganismAction::ReflexOutput { event } => Some(event.clone()),
            _ => None,
        })
        .collect()
}

fn game_signal(x: i64) -> SensorSignal {
    SensorSignal::new("game", "state", serde_json::json!({"x": x}))
}

#[test]
fn brain_intervene_lead_distinguishes_strategy_stuck_from_flow() {
    let stuck = brain_intervene_lead(BrainInterveneReason::StrategyStuck, Some("frame"), 3);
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

    let flow = brain_intervene_lead(BrainInterveneReason::FlowOperation, None, 0);
    assert!(flow.contains("流程动作"), "流程介入保持原提示");
    assert!(!flow.contains("fs_write"), "流程介入不该要求改规则");
}

#[tokio::test]
async fn game_frame_decides_through_policy_port_and_emits_action() {
    let shared = Arc::new(ReflexShared::new());
    let artifact = ready_artifact(None);
    shared
        .artifacts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert("agent-1".to_string(), artifact.clone());
    let hook = Arc::new(FixedDecision::new(ReflexDecision::from_script(
        vec!["game_action_move.up".to_string()],
        true,
    )));
    *shared
        .decision_hook
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook.clone());
    let state = Arc::new(ReflexAgentState::new("agent-1", Some(&artifact)));
    let (system, actions) =
        start_reflex_system(Arc::clone(&shared), Arc::clone(&state), false).await;

    assert_eq!(
        system.submit(OrganismSignal::reflex_frame(vec![game_signal(1)])),
        crate::service::domain::runtime::soma::SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| !output_events(&actions).is_empty()).await;

    let events = output_events(&actions);
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.output_kind, "reflex_decision");
    assert_eq!(event.action_key.as_deref(), Some("game_action_move.up"));
    assert_eq!(event.payload["frame_kind"], "reflex_decision");
    assert_eq!(event.payload["load_state"], "ready");
    assert_eq!(event.payload["batch_size"], 1);
    assert_eq!(event.payload["trace_round"], 1);
    assert_eq!(
        event.payload["decision"]["source"],
        ReflexDecisionSource::Script.as_str()
    );
    assert_eq!(
        *hook.calls.lock().unwrap_or_else(|e| e.into_inner()),
        1,
        "整批只调用一次策略脑"
    );
    assert_eq!(state.decision_round.load(Ordering::Relaxed), 1);

    shut_down(system).await;
}

#[tokio::test]
async fn guidance_signal_enqueues_brain_without_calling_policy() {
    let shared = Arc::new(ReflexShared::new());
    let artifact = ready_artifact(None);
    let brain = Arc::new(RecordingBrain::default());
    let decision = Arc::new(FixedDecision::new(ReflexDecision::from_script(
        vec!["game_action_move.up".to_string()],
        true,
    )));
    *shared.brain_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(brain.clone());
    *shared
        .decision_hook
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(decision.clone());
    let state = Arc::new(ReflexAgentState::new("agent-1", Some(&artifact)));
    let (system, actions) =
        start_reflex_system(Arc::clone(&shared), Arc::clone(&state), false).await;

    let guidance = SensorSignal::new(
        "user",
        "message_guidance",
        serde_json::json!({"message_id": "msg-1", "content": "现在开始玩"}),
    );
    assert_eq!(
        system.submit(OrganismSignal::reflex_frame(vec![guidance])),
        crate::service::domain::runtime::soma::SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| !output_events(&actions).is_empty()).await;

    let events = output_events(&actions);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["route"], "brain");
    assert_eq!(events[0].payload["brain"]["mode"], "inbox");
    assert_eq!(events[0].payload["brain"]["worker"], "started");
    assert_eq!(
        *decision.calls.lock().unwrap_or_else(|e| e.into_inner()),
        0,
        "指导信号不进入策略脑"
    );

    wait_until(|| {
        !brain
            .items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    })
    .await;
    assert_eq!(
        brain.items.lock().unwrap_or_else(|e| e.into_inner()).len(),
        1
    );

    shut_down(system).await;
}

#[tokio::test]
async fn brain_intervene_is_dispatched_once_then_degrades_to_wait() {
    let shared = Arc::new(ReflexShared::new());
    let artifact = ready_artifact(None);
    shared
        .artifacts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert("agent-1".to_string(), artifact.clone());
    let brain = Arc::new(RecordingBrain::default());
    *shared.brain_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(brain.clone());
    let mut intervention =
        ReflexDecision::brain_intervene("term_ask_brain", Vec::new(), 0.5, BTreeMap::new());
    intervention.brain_reason = BrainInterveneReason::StrategyStuck;
    intervention.brain_scene = Some("scene-x".to_string());
    intervention.brain_hint = Some("现场：玩家血量见底".to_string());
    let hook = Arc::new(FixedDecision::new(intervention));
    *shared
        .decision_hook
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    let state = Arc::new(ReflexAgentState::new("agent-1", Some(&artifact)));
    let (system, actions) =
        start_reflex_system(Arc::clone(&shared), Arc::clone(&state), false).await;

    // 第一帧：放行并记录已反馈，入队大脑指导
    assert_eq!(
        system.submit(OrganismSignal::reflex_frame(vec![game_signal(1)])),
        crate::service::domain::runtime::soma::SubmitOutcome::Woken(Lane::Reflex)
    );
    wait_until(|| output_events(&actions).len() == 1).await;
    let first = output_events(&actions)[0].clone();
    assert_eq!(first.output_kind, "reflex_decision");
    assert_eq!(first.payload["needs_brain"], true);
    assert_eq!(first.payload["brain"]["mode"], "intervene");
    assert_eq!(first.payload["brain"]["dispatched"], true);
    assert_eq!(first.payload["brain"]["worker"], "started");
    wait_until(|| {
        !brain
            .items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    })
    .await;
    let content = brain.items.lock().unwrap_or_else(|e| e.into_inner())[0].clone();
    assert!(content.contains("策略卡住"));
    assert!(content.contains("现场：玩家血量见底"));
    assert!(content.contains("当前刺激：game/state"));

    // 第二帧同场景同动作组：判重拦下，降级 Wait 且不再入队
    assert_eq!(
        system.submit(OrganismSignal::reflex_frame(vec![game_signal(2)])),
        crate::service::domain::runtime::soma::SubmitOutcome::Delivered(Lane::Reflex)
    );
    wait_until(|| output_events(&actions).len() == 2).await;
    let second = output_events(&actions)[1].clone();
    assert_eq!(second.output_kind, "reflex_decision");
    assert_eq!(second.action_key.as_deref(), Some("game_action_wait"));
    assert_eq!(second.payload["needs_brain"], false);
    assert_eq!(second.payload["brain"]["dispatched"], false);
    assert_eq!(second.payload["brain"]["reason"], "already_reported");
    assert_eq!(second.payload["brain"]["fallback"], "wait");
    assert_eq!(
        brain.items.lock().unwrap_or_else(|e| e.into_inner()).len(),
        1,
        "同场景不重复唤醒大脑"
    );

    shut_down(system).await;
}

#[tokio::test]
async fn frame_sensor_polls_on_interval_and_feeds_processor() {
    let poll = ReflexPollSpec {
        tool_name: "game_state".to_string(),
        args: serde_json::json!({}),
        interval_ms: 100,
        signal: ReflexPollSignalSpec {
            source: "game".to_string(),
            kind: "state".to_string(),
            payload_pointer: None,
        },
        enabled: true,
    };
    let shared = Arc::new(ReflexShared::new());
    let artifact = ready_artifact(Some(poll));
    shared
        .artifacts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert("agent-1".to_string(), artifact.clone());
    *shared.poll_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(FixedPoll {
        polls: Arc::new(Mutex::new(0)),
    }));
    *shared
        .decision_hook
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(FixedDecision::new(
        ReflexDecision::from_script(vec!["game_action_move.up".to_string()], true),
    )));
    let state = Arc::new(ReflexAgentState::new("agent-1", Some(&artifact)));
    let (system, actions) =
        start_reflex_system(Arc::clone(&shared), Arc::clone(&state), true).await;

    wait_until(|| !output_events(&actions).is_empty()).await;
    let event = &output_events(&actions)[0];
    assert_eq!(event.payload["route"], "ruleset");
    assert_eq!(event.payload["source"], "game");
    assert_eq!(event.payload["kind"], "state");

    // 停止后传感器不再产出
    shut_down(system).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let count_after_shutdown = output_events(&actions).len();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        output_events(&actions).len(),
        count_after_shutdown,
        "停机后不得再拉帧/决策"
    );
}
