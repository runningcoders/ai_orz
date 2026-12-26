//! tests 单元测试（拆分自 agent_runtime_state.rs）
//!
//! 文件瘦身：原 861 行 → 531 行，测试体 331 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;

#[test]
fn test_set_busy_records_task_and_project() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", Some("task-1"), Some("proj-1"));
    let info = mgr.get("agent-1").unwrap();
    assert_eq!(info.state, AgentRuntimeState::Busy);
    assert_eq!(info.current_message_id, Some("msg-1".to_string()));
    assert_eq!(info.task_id, Some("task-1".to_string()));
    assert_eq!(info.project_id, Some("proj-1".to_string()));
}

#[test]
fn test_set_busy_with_none_context() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    let info = mgr.get("agent-1").unwrap();
    assert_eq!(info.task_id, None);
    assert_eq!(info.project_id, None);
}

#[test]
fn test_try_set_busy_records_task_and_project() {
    let mgr = AgentRuntimeStateManager::new();
    let acquired = mgr.try_set_busy("agent-1", "msg-1", Some("task-1"), Some("proj-1"));
    assert!(acquired);
    let info = mgr.get("agent-1").unwrap();
    assert_eq!(info.task_id, Some("task-1".to_string()));
    assert_eq!(info.project_id, Some("proj-1".to_string()));
}

/// 按「正在处理的消息」反查 Agent：撤回在飞消息时的定位依据
#[test]
fn test_find_busy_agent_by_message() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    mgr.set_busy("agent-2", "msg-2", None, None);

    assert_eq!(
        mgr.find_busy_agent_by_message("msg-2"),
        Some(("agent-2".to_string(), AgentRuntimeMode::Standard))
    );
    // 无人处理的消息 → None（撤回会走「排队中」分支）
    assert_eq!(mgr.find_busy_agent_by_message("msg-404"), None);

    // 思考结束（转 Idle）后反向索引必须失效，否则撤回会去取消一个已经空闲的 Agent
    mgr.set_idle("agent-2");
    assert_eq!(mgr.find_busy_agent_by_message("msg-2"), None);
}

#[test]
fn test_try_set_resting_acquires_only_when_idle() {
    let mgr = AgentRuntimeStateManager::new();

    // Idle → 抢占成功
    assert!(mgr.try_set_resting("agent-1"));
    assert_eq!(mgr.get_state("agent-1"), AgentRuntimeState::Resting);

    // 已在 Resting → 抢占失败，状态不变
    assert!(!mgr.try_set_resting("agent-1"));
    assert_eq!(mgr.get_state("agent-1"), AgentRuntimeState::Resting);

    // Busy → 抢占失败，且不覆盖正在跑的唤醒
    mgr.set_busy("agent-2", "msg-2", None, None);
    assert!(!mgr.try_set_resting("agent-2"));
    let info = mgr.get("agent-2").unwrap();
    assert_eq!(info.state, AgentRuntimeState::Busy);
    assert_eq!(info.current_message_id, Some("msg-2".to_string()));
}

/// 抢占后的可观测语义：状态为 Resting、current_message_id 清空。
///
/// 不构造「Idle 且带 task/project」的 Agent —— `set_idle` 必清空二者，这种状态不可达；
/// `try_set_resting` 只是不去显式清空它们（与 `set_resting` 对齐）。
#[test]
fn test_try_set_resting_clears_message_id() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", Some("task-1"), Some("proj-1"));
    mgr.set_idle("agent-1");

    assert!(mgr.try_set_resting("agent-1"));
    let info = mgr.get("agent-1").unwrap();
    assert_eq!(info.state, AgentRuntimeState::Resting);
    assert_eq!(info.current_message_id, None);
    // 进入休息即被视为不可用：消息链路据此 nack 重投，不会与沉淀并发
    assert!(mgr.is_unavailable("agent-1"));
}

#[test]
fn test_set_idle_clears_context() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", Some("task-1"), Some("proj-1"));
    mgr.set_idle("agent-1");
    let info = mgr.get("agent-1").unwrap();
    assert_eq!(info.state, AgentRuntimeState::Idle);
    assert_eq!(info.current_message_id, None);
    assert_eq!(info.task_id, None);
    assert_eq!(info.project_id, None);
}

#[test]
fn test_set_resting_preserves_task_and_project() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", Some("task-1"), Some("proj-1"));
    mgr.set_resting("agent-1");
    let info = mgr.get("agent-1").unwrap();
    assert_eq!(info.state, AgentRuntimeState::Resting);
    // 沉淀场景：清空 message_id，但保留 task_id / project_id（同一业务上下文）
    assert_eq!(info.current_message_id, None);
    assert_eq!(info.task_id, Some("task-1".to_string()));
    assert_eq!(info.project_id, Some("proj-1".to_string()));
}

#[test]
fn test_set_think_runtime_attaches_to_busy_agent() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    let tr = Arc::new(AgentThinkRuntime::new("agent-1".into(), "trace-1".into()));
    mgr.set_think_runtime("agent-1", tr.clone());

    let info = mgr.get("agent-1").unwrap();
    assert!(info.think_runtime.is_some());
    assert_eq!(info.think_runtime.as_ref().unwrap().agent_id(), "agent-1");

    let snap = mgr.get_think_runtime_snapshot("agent-1").unwrap();
    assert_eq!(snap.trace_id, "trace-1");
}

#[test]
fn test_set_idle_clears_think_runtime() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    let tr = Arc::new(AgentThinkRuntime::new("agent-1".into(), "trace-1".into()));
    mgr.set_think_runtime("agent-1", tr);
    mgr.set_idle("agent-1");

    let info = mgr.get("agent-1").unwrap();
    assert!(info.think_runtime.is_none());
    assert!(mgr.get_think_runtime_snapshot("agent-1").is_none());
}

#[test]
fn test_cancel_thinking_signals_cancel() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    let tr = Arc::new(AgentThinkRuntime::new("agent-1".into(), "trace-1".into()));
    let flag = tr.cancel_flag();
    mgr.set_think_runtime("agent-1", tr);

    assert_ne!(
        mgr.get_think_runtime_snapshot("agent-1").unwrap().status,
        ThinkStatus::Cancelled
    );
    assert!(mgr.cancel_thinking("agent-1"));
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));

    let snap = mgr.get_think_runtime_snapshot("agent-1").unwrap();
    assert_eq!(snap.status, ThinkStatus::Cancelled);
}

#[test]
fn test_cancel_thinking_returns_false_when_not_thinking() {
    let mgr = AgentRuntimeStateManager::new();
    // Idle agent
    assert!(!mgr.cancel_thinking("agent-1"));

    // Busy but no think_runtime attached
    mgr.set_busy("agent-1", "msg-1", None, None);
    assert!(!mgr.cancel_thinking("agent-1"));
}

/// 软删 Agent 后的运行时注销：条目消失，且在跑的思考先收到取消信号
#[test]
fn test_remove_drops_entry_and_cancels_thinking() {
    let mgr = AgentRuntimeStateManager::new();
    assert!(!mgr.remove("agent-1"), "不存在的条目无可注销");

    mgr.set_busy("agent-1", "msg-1", None, None);
    let tr = Arc::new(AgentThinkRuntime::new("agent-1".into(), "trace-1".into()));
    let flag = tr.cancel_flag();
    mgr.set_think_runtime("agent-1", tr);

    assert!(mgr.remove("agent-1"));
    assert!(mgr.get("agent-1").is_none());
    assert!(mgr.list_runtime_agents(None, None, None).is_empty());
    assert!(
        flag.load(Ordering::Relaxed),
        "注销时必须要先取消在跑的思考，否则思考循环拿着已失效的运行时继续跑"
    );
}

#[test]
fn test_report_round_updates_snapshot() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    let tr = Arc::new(AgentThinkRuntime::new("agent-1".into(), "trace-1".into()));
    mgr.set_think_runtime("agent-1", tr.clone());

    tr.report_round("trace-1", ThinkingScene::Awaken, 3, 365, 1000, 500, 1500, 2);
    let snap = mgr.get_think_runtime_snapshot("agent-1").unwrap();
    assert_eq!(snap.round, 3);
    assert_eq!(snap.max_rounds, 365);
    assert_eq!(snap.tokens_input, 1000);
    assert_eq!(snap.tokens_output, 500);
    assert_eq!(snap.total_tokens, 1500);
    assert_eq!(snap.tool_call_count, 2);
    assert_eq!(snap.scene, ThinkingScene::Awaken);
}

#[test]
fn test_record_context_length_is_pure_memory() {
    let mgr = AgentRuntimeStateManager::new();
    // 未记录过：get 返回 Some(info) 但上下文长度为 0
    mgr.set_busy("agent-1", "msg-1", None, None);
    assert_eq!(mgr.get("agent-1").unwrap().context_length, 0);

    // 每轮覆盖：保留最后一次的值
    mgr.record_context_length("agent-1", 12_800);
    assert_eq!(mgr.get("agent-1").unwrap().context_length, 12_800);
    mgr.record_context_length("agent-1", 25_600);
    assert_eq!(mgr.get("agent-1").unwrap().context_length, 25_600);
}

#[test]
fn test_record_context_length_survives_idle_and_resting() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    mgr.record_context_length("agent-1", 3_200);

    // 思考结束 → Idle：上下文长度需保留（供回看最后一次上下文规模）
    mgr.set_idle("agent-1");
    assert_eq!(mgr.get("agent-1").unwrap().context_length, 3_200);

    // 沉淀 → Resting：同样保留
    mgr.set_busy("agent-1", "msg-2", None, None);
    mgr.set_resting("agent-1");
    assert_eq!(mgr.get("agent-1").unwrap().context_length, 3_200);
}

#[test]
fn test_record_context_length_threshold_pure_memory() {
    let mgr = AgentRuntimeStateManager::new();
    // 未记录过：0
    assert_eq!(mgr.get("agent-1").map(|i| i.context_length_threshold), None);

    // 写入阈值：纯内存、不随 set_idle 清零
    mgr.record_context_length_threshold("agent-1", 32_000);
    assert_eq!(mgr.get("agent-1").unwrap().context_length_threshold, 32_000);

    // 思考结束 → Idle：保留
    mgr.set_busy("agent-1", "msg-1", None, None);
    mgr.set_idle("agent-1");
    assert_eq!(mgr.get("agent-1").unwrap().context_length_threshold, 32_000);
}

#[test]
fn test_clear_think_runtime_explicit() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("agent-1", "msg-1", None, None);
    let tr = Arc::new(AgentThinkRuntime::new("agent-1".into(), "trace-1".into()));
    mgr.set_think_runtime("agent-1", tr);
    assert!(mgr.get_think_runtime_snapshot("agent-1").is_some());

    mgr.clear_think_runtime("agent-1");
    assert!(mgr.get_think_runtime_snapshot("agent-1").is_none());
}

/// 构造测试数据：4 个 Agent 覆盖 busy / resting / idle 与不同 task/project 组合
fn setup_list_runtime_agents(mgr: &AgentRuntimeStateManager) {
    // agent-1: busy, task-1, proj-1
    mgr.set_busy("agent-1", "msg-1", Some("task-1"), Some("proj-1"));
    // agent-2: busy, task-2, proj-1
    mgr.set_busy("agent-2", "msg-2", Some("task-2"), Some("proj-1"));
    // agent-3: resting, task-1, proj-2（沉淀保留 task/project）
    mgr.set_busy("agent-3", "msg-3", Some("task-1"), Some("proj-2"));
    mgr.set_resting("agent-3");
    // agent-4: idle（无上下文）
    mgr.set_busy("agent-4", "msg-4", None, None);
    mgr.set_idle("agent-4");
}

#[test]
fn test_list_runtime_agents_returns_all_when_no_filter() {
    let mgr = AgentRuntimeStateManager::new();
    setup_list_runtime_agents(&mgr);

    let agents = mgr.list_runtime_agents(None, None, None);
    assert_eq!(agents.len(), 4);
    let ids: Vec<&str> = agents.iter().map(|(id, _)| id.as_str()).collect();
    assert!(ids.contains(&"agent-1"));
    assert!(ids.contains(&"agent-2"));
    assert!(ids.contains(&"agent-3"));
    assert!(ids.contains(&"agent-4"));
}

#[test]
fn test_list_runtime_agents_filters_by_state() {
    let mgr = AgentRuntimeStateManager::new();
    setup_list_runtime_agents(&mgr);

    // busy：agent-1, agent-2
    let busy = mgr.list_runtime_agents(Some("busy"), None, None);
    assert_eq!(busy.len(), 2);

    // resting：agent-3
    let resting = mgr.list_runtime_agents(Some("resting"), None, None);
    assert_eq!(resting.len(), 1);
    assert_eq!(resting[0].0, "agent-3");

    // idle：agent-4
    let idle = mgr.list_runtime_agents(Some("idle"), None, None);
    assert_eq!(idle.len(), 1);
    assert_eq!(idle[0].0, "agent-4");

    // 不存在的 state：空结果
    let none = mgr.list_runtime_agents(Some("unknown"), None, None);
    assert!(none.is_empty());
}

#[test]
fn test_list_runtime_agents_filters_by_task_and_project_and_combination() {
    let mgr = AgentRuntimeStateManager::new();
    setup_list_runtime_agents(&mgr);

    // task-1：agent-1, agent-3
    let task1 = mgr.list_runtime_agents(None, Some("task-1"), None);
    assert_eq!(task1.len(), 2);

    // proj-1：agent-1, agent-2
    let proj1 = mgr.list_runtime_agents(None, None, Some("proj-1"));
    assert_eq!(proj1.len(), 2);

    // task-1 + proj-1：仅 agent-1
    let both = mgr.list_runtime_agents(None, Some("task-1"), Some("proj-1"));
    assert_eq!(both.len(), 1);
    assert_eq!(both[0].0, "agent-1");

    // busy + task-1：仅 agent-1（agent-3 是 resting 被排除）
    let combined = mgr.list_runtime_agents(Some("busy"), Some("task-1"), None);
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].0, "agent-1");

    // busy + proj-1：agent-1, agent-2
    let busy_proj1 = mgr.list_runtime_agents(Some("busy"), None, Some("proj-1"));
    assert_eq!(busy_proj1.len(), 2);

    // 不存在的 task：空结果
    let empty = mgr.list_runtime_agents(None, Some("not-exist"), None);
    assert!(empty.is_empty());
}

// ---------- 链深判定小脑熔断（载体 = AgentRuntimeInfo，纯内存/不落库/重启归零） ----------

#[test]
fn cerebellum_guard_opens_at_three_and_heals_on_answer() {
    let mgr = AgentRuntimeStateManager::new();
    assert_eq!(
        mgr.cerebellum_guard_verdict("a"),
        CerebellumGuardVerdict::Allow,
        "从未失败过 ⇒ 放行"
    );
    assert_eq!(mgr.record_cerebellum_transport_failure("a"), 1);
    assert_eq!(mgr.record_cerebellum_transport_failure("a"), 2);
    assert!(!mgr.is_cerebellum_circuit_open("a"), "2 < 3 仍未熔断");
    assert_eq!(mgr.record_cerebellum_transport_failure("a"), 3);
    assert!(mgr.is_cerebellum_circuit_open("a"), "连续 3 次必须熔断");

    // 有应答即清零（低置信也算「端点活着」）
    mgr.record_cerebellum_healthy("a");
    assert_eq!(mgr.cerebellum_consecutive_failures("a"), 0);
    assert!(!mgr.is_cerebellum_circuit_open("a"));
}

#[test]
fn cerebellum_guard_skips_then_probes_on_cycle() {
    let mgr = AgentRuntimeStateManager::new();
    for _ in 0..CEREBELLUM_FAILURE_THRESHOLD {
        mgr.record_cerebellum_transport_failure("a");
    }
    assert!(mgr.is_cerebellum_circuit_open("a"));

    // 周期 = CEREBELLUM_PROBE_EVERY 次尝试：前 N-1 次跳过，第 N 次是真探针
    let mut verdicts = Vec::new();
    for _ in 0..CEREBELLUM_PROBE_EVERY {
        verdicts.push(mgr.cerebellum_guard_verdict("a"));
    }
    assert!(
        verdicts[..CEREBELLUM_PROBE_EVERY - 1]
            .iter()
            .all(|v| *v == CerebellumGuardVerdict::Skip),
        "周期未到必须全部跳过"
    );
    assert_eq!(
        verdicts[CEREBELLUM_PROBE_EVERY - 1],
        CerebellumGuardVerdict::Probe,
        "到周期必须放一次真探针"
    );
    // 探针发出后周期归零 ⇒ 下一次重新回到 Skip
    assert_eq!(
        mgr.cerebellum_guard_verdict("a"),
        CerebellumGuardVerdict::Skip
    );
    // 探针失败（再记一次失败）仍保持开闸
    assert_eq!(mgr.record_cerebellum_transport_failure("a"), 4);
    assert!(mgr.is_cerebellum_circuit_open("a"));
}

#[test]
fn cerebellum_guard_survives_busy_idle_resting_transitions() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.record_cerebellum_transport_failure("a");
    mgr.record_cerebellum_transport_failure("a");
    assert_eq!(mgr.cerebellum_consecutive_failures("a"), 2);

    mgr.set_busy("a", "msg-1", None, None);
    assert_eq!(
        mgr.cerebellum_consecutive_failures("a"),
        2,
        "set_busy 不得清零熔断计数"
    );
    mgr.set_idle("a");
    assert_eq!(
        mgr.cerebellum_consecutive_failures("a"),
        2,
        "set_idle 不得清零熔断计数（否则熔断等于从未存在）"
    );
    mgr.set_resting("a");
    assert_eq!(
        mgr.cerebellum_consecutive_failures("a"),
        2,
        "set_resting 不得清零熔断计数"
    );
}

// ==================== 运行模式（Standard / Reflex 正交维度） ====================

#[test]
fn reflex_mode_is_independent_from_state_transitions() {
    let mgr = AgentRuntimeStateManager::new();

    // 默认 Standard
    assert_eq!(mgr.get_mode("a"), AgentRuntimeMode::Standard);

    // 进入 reflex 后，state 转换不触碰 mode
    assert!(mgr.enter_reflex("a", None, None));
    assert_eq!(mgr.get_mode("a"), AgentRuntimeMode::Reflex);

    mgr.set_busy("a", "msg-1", None, None);
    assert_eq!(mgr.get_state("a"), AgentRuntimeState::Busy);
    assert_eq!(
        mgr.get_mode("a"),
        AgentRuntimeMode::Reflex,
        "Busy + Reflex 合法组合"
    );

    mgr.set_idle("a");
    assert_eq!(mgr.get_state("a"), AgentRuntimeState::Idle);
    assert_eq!(
        mgr.get_mode("a"),
        AgentRuntimeMode::Reflex,
        "set_idle 不得清 mode"
    );

    mgr.set_resting("a");
    assert_eq!(
        mgr.get_mode("a"),
        AgentRuntimeMode::Reflex,
        "set_resting 不得清 mode"
    );
}

#[test]
fn reflex_mode_does_not_gate_busy_preemption() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.enter_reflex("a", None, None);

    // reflex 不占用「一次性认知 run」的状态位 ⇒ 仍可被消息抢占
    assert!(mgr.try_set_busy("a", "msg-1", None, None));
    assert_eq!(mgr.get_state("a"), AgentRuntimeState::Busy);
    assert_eq!(mgr.get_mode("a"), AgentRuntimeMode::Reflex);
}

#[test]
fn enter_exit_reflex_are_idempotent() {
    let mgr = AgentRuntimeStateManager::new();

    assert!(mgr.enter_reflex("a", None, None), "首次进入应返回 true");
    assert!(!mgr.enter_reflex("a", None, None), "重复进入应返回 false");
    assert_eq!(mgr.get_mode("a"), AgentRuntimeMode::Reflex);

    assert!(mgr.exit_reflex("a"), "首次退出应返回 true");
    assert!(!mgr.exit_reflex("a"), "重复退出应返回 false");
    assert_eq!(mgr.get_mode("a"), AgentRuntimeMode::Standard);
}

#[test]
fn exit_reflex_does_not_cancel_ongoing_thinking() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("a", "msg-1", None, None);
    let runtime = Arc::new(AgentThinkRuntime::new(
        "a".to_string(),
        "trace-1".to_string(),
    ));
    mgr.set_think_runtime("a", runtime);

    mgr.enter_reflex("a", None, None);
    mgr.exit_reflex("a");

    assert_eq!(
        mgr.get_state("a"),
        AgentRuntimeState::Busy,
        "退出 reflex 不改 state"
    );
    assert!(mgr.cancel_thinking("a"), "退出 reflex 不取消慢通道思考");
}

#[test]
fn reflex_locks_business_context_in_its_own_lane_only() {
    let mgr = AgentRuntimeStateManager::new();

    // 进入时把 task/project 锁进反射通路自己的槽，常规通路字段纹丝不动
    assert!(mgr.enter_reflex("a", Some("t-locked"), Some("p-locked")));
    let reflex = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(reflex.task_id.as_deref(), Some("t-locked"));
    assert_eq!(reflex.project_id.as_deref(), Some("p-locked"));
    let standard = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Standard);
    assert_eq!(standard.task_id, None);
    assert_eq!(standard.project_id, None);

    // 反射通路 Busy → Idle：锁定上下文在空闲时保留（复盘收尾 / BusyGuard drop 都走这里）
    assert!(mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-1", None, None));
    mgr.set_idle_in("a", AgentRuntimeMode::Reflex);
    let reflex = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(reflex.state, AgentRuntimeState::Idle);
    assert_eq!(reflex.task_id.as_deref(), Some("t-locked"));
    assert_eq!(reflex.project_id.as_deref(), Some("p-locked"));

    // 游离消息带空上下文进反射通路 Busy，不得抹掉锁定值
    assert!(mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-2", None, None));
    let reflex = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(reflex.state, AgentRuntimeState::Busy);
    assert_eq!(reflex.current_message_id.as_deref(), Some("msg-2"));
    assert_eq!(reflex.task_id.as_deref(), Some("t-locked"));
    assert_eq!(reflex.project_id.as_deref(), Some("p-locked"));

    // 常规通路消息上下文照常跟消息走，与反射锁定互不覆盖
    assert!(mgr.try_set_busy_in(
        "a",
        AgentRuntimeMode::Standard,
        "msg-3",
        Some("t-std"),
        Some("p-std")
    ));
    let standard = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Standard);
    assert_eq!(standard.task_id.as_deref(), Some("t-std"));
    assert_eq!(standard.project_id.as_deref(), Some("p-std"));
    let reflex = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(reflex.task_id.as_deref(), Some("t-locked"));
    assert_eq!(reflex.project_id.as_deref(), Some("p-locked"));
}

#[test]
fn reflex_reenter_does_not_overwrite_locked_context() {
    let mgr = AgentRuntimeStateManager::new();
    assert!(mgr.enter_reflex("a", Some("t1"), Some("p1")));
    // 已在 Reflex 时重复进入（同任务幂等 / 换任务已被上层拦下）：不覆盖锁定值
    assert!(!mgr.enter_reflex("a", Some("t2"), Some("p2")));
    let snap = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(snap.task_id.as_deref(), Some("t1"));
    assert_eq!(snap.project_id.as_deref(), Some("p1"));
}

#[test]
fn standard_busy_context_follows_message_not_locked_value() {
    let mgr = AgentRuntimeStateManager::new();
    // 常规模式：上下文跟消息走，来一条带 task/project 的消息就写入
    mgr.set_busy("a", "msg-1", Some("t-msg"), Some("p-msg"));
    let info = mgr.get("a").unwrap();
    assert_eq!(info.task_id.as_deref(), Some("t-msg"));
    assert_eq!(info.project_id.as_deref(), Some("p-msg"));

    // 常规模式 set_idle 清空上下文（与反射锁定语义相反）
    mgr.set_idle("a");
    let info = mgr.get("a").unwrap();
    assert_eq!(info.task_id, None);
    assert_eq!(info.project_id, None);
}

#[test]
fn exit_reflex_unlocks_business_context() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.enter_reflex("a", Some("t1"), Some("p1"));
    assert!(mgr.exit_reflex("a"));
    let info = mgr.get("a").unwrap();
    assert_eq!(info.focus, AgentRuntimeMode::Standard);
    let snap = info.lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(snap.task_id, None, "退出反射即解锁反射通路的锁定上下文");
    assert_eq!(snap.project_id, None);
}

#[test]
fn enter_reflex_never_touches_standard_lane() {
    let mgr = AgentRuntimeStateManager::new();
    assert!(mgr.try_set_busy("a", "msg-std", Some("t-std"), Some("p-std")));
    let rt = Arc::new(AgentThinkRuntime::new(
        "a".to_string(),
        "trace-std".to_string(),
    ));
    mgr.set_think_runtime("a", rt);

    // 自主进入反射：焦点切走，但常规通路的 state / 上下文 / think_runtime 原样保留
    assert!(mgr.enter_reflex("a", Some("t-reflex"), Some("p-reflex")));
    let info = mgr.get("a").unwrap();
    let std = info.lane_snapshot(AgentRuntimeMode::Standard);
    assert_eq!(std.state, AgentRuntimeState::Busy);
    assert_eq!(std.current_message_id.as_deref(), Some("msg-std"));
    assert_eq!(std.task_id.as_deref(), Some("t-std"));
    assert_eq!(std.project_id.as_deref(), Some("p-std"));
    assert!(std.think_runtime.is_some());

    // 焦点视图 = 反射通路（展示以 focus 为准）
    assert_eq!(info.focus_snapshot().lane, AgentRuntimeMode::Reflex);
}

#[test]
fn lanes_run_in_parallel_and_guard_only_its_own_slot() {
    let mgr = AgentRuntimeStateManager::new();
    assert!(mgr.enter_reflex("a", Some("t-r"), Some("p-r")));

    // 常规通路与反射通路可以同时 Busy（道间并行）
    assert!(mgr.try_set_busy("a", "msg-std", Some("t-s"), Some("p-s")));
    assert!(mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-reflex", None, None));
    assert_eq!(mgr.get_state("a"), AgentRuntimeState::Busy);
    assert_eq!(mgr.reflex_state("a"), AgentRuntimeState::Busy);

    // 常规通路的 guard 收尾只清常规槽，不碰并行的反射 run
    let reflex_rt = Arc::new(AgentThinkRuntime::new(
        "a".to_string(),
        "trace-reflex".to_string(),
    ));
    mgr.set_think_runtime_in("a", AgentRuntimeMode::Reflex, reflex_rt);
    mgr.set_idle_in("a", AgentRuntimeMode::Standard);
    assert_eq!(mgr.get_state("a"), AgentRuntimeState::Idle);
    assert_eq!(mgr.reflex_state("a"), AgentRuntimeState::Busy);
    assert!(mgr.cancel_thinking_in("a", AgentRuntimeMode::Reflex));

    // 道内串行：同一通路已有 Busy 时再次抢占失败
    assert!(mgr.try_set_busy("a", "msg-s2", None, None));
    assert!(!mgr.try_set_busy("a", "msg-s3", None, None));
}

#[test]
fn resting_is_global_quiet_across_lanes() {
    let mgr = AgentRuntimeStateManager::new();
    assert!(mgr.enter_reflex("a", Some("t"), Some("p")));
    // 反射通路在跑时不能进入沉淀（全局静默）
    assert!(mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-r", None, None));
    assert!(!mgr.try_set_resting("a"));
    mgr.set_idle_in("a", AgentRuntimeMode::Reflex);
    assert!(mgr.try_set_resting("a"));

    // 沉淀中任何通路都起不来新 run
    assert!(!mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-r2", None, None));
    assert!(!mgr.try_set_busy("a", "msg-s", None, None));
}

#[test]
fn cancel_thinking_targets_focus_lane_and_remove_cancels_both() {
    let mgr = AgentRuntimeStateManager::new();
    let std_rt = Arc::new(AgentThinkRuntime::new("a".to_string(), "t-std".to_string()));
    let reflex_rt = Arc::new(AgentThinkRuntime::new(
        "a".to_string(),
        "t-reflex".to_string(),
    ));
    mgr.set_think_runtime("a", std_rt.clone());
    mgr.set_think_runtime_in("a", AgentRuntimeMode::Reflex, reflex_rt.clone());

    // 焦点在反射：cancel_thinking 只取消反射通路的思考，常规通路照跑
    mgr.enter_reflex("a", None, None);
    assert!(mgr.cancel_thinking("a"));
    assert!(reflex_rt.is_cancelled());
    assert!(!std_rt.is_cancelled());

    // remove 取消两条通路
    let std_rt2 = Arc::new(AgentThinkRuntime::new(
        "a".to_string(),
        "t-std2".to_string(),
    ));
    let reflex_rt2 = Arc::new(AgentThinkRuntime::new("a".to_string(), "t-r2".to_string()));
    mgr.set_think_runtime("a", std_rt2.clone());
    mgr.set_think_runtime_in("a", AgentRuntimeMode::Reflex, reflex_rt2.clone());
    assert!(mgr.remove("a"));
    assert!(std_rt2.is_cancelled());
    assert!(reflex_rt2.is_cancelled());
}

#[test]
fn focus_snapshot_switches_with_attention_and_recall_locates_lane() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.set_busy("a", "msg-std", Some("t-std"), Some("p-std"));
    mgr.enter_reflex("a", Some("t-r"), Some("p-r"));
    mgr.set_busy_in("a", AgentRuntimeMode::Reflex, "msg-r", None, None);

    // focus = Reflex → 焦点快照展示反射通路
    let info = mgr.get("a").unwrap();
    assert_eq!(info.focus_snapshot().lane, AgentRuntimeMode::Reflex);
    assert_eq!(
        info.focus_snapshot().current_message_id.as_deref(),
        Some("msg-r")
    );

    // 撤回定位按消息反查通路，不误判
    assert_eq!(
        mgr.find_busy_agent_by_message("msg-std"),
        Some(("a".to_string(), AgentRuntimeMode::Standard))
    );
    assert_eq!(
        mgr.find_busy_agent_by_message("msg-r"),
        Some(("a".to_string(), AgentRuntimeMode::Reflex))
    );

    // exit 后焦点回到常规通路
    mgr.exit_reflex("a");
    let info = mgr.get("a").unwrap();
    assert_eq!(info.focus_snapshot().lane, AgentRuntimeMode::Standard);
    assert_eq!(
        info.focus_snapshot().current_message_id.as_deref(),
        Some("msg-std")
    );
}

#[test]
fn exit_reflex_defers_unlock_while_reflex_run_in_flight() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.enter_reflex("a", Some("t1"), Some("p1"));
    assert!(mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-r", None, None));

    // 反射 run 还在跑：退出只切焦点，不提前清锁定上下文
    assert!(mgr.exit_reflex("a"));
    let snap = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(snap.task_id.as_deref(), Some("t1"));
    assert_eq!(snap.project_id.as_deref(), Some("p1"));

    // 收尾（反射槽回到 Idle，且焦点已回常规）才真正解锁
    mgr.set_idle_in("a", AgentRuntimeMode::Reflex);
    let snap = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(snap.task_id, None);
    assert_eq!(snap.project_id, None);
}

#[test]
fn reflex_context_normalizes_empty_and_prefers_locked_value() {
    let mgr = AgentRuntimeStateManager::new();
    // 空串进入 → 不写入幽灵上下文
    assert!(mgr.enter_reflex("a", Some(""), Some("   ")));
    let snap = mgr
        .get("a")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(snap.task_id, None);
    assert_eq!(snap.project_id, None);

    // 空闲时带空串起 run → 仍为空
    assert!(mgr.try_set_busy_in("a", AgentRuntimeMode::Reflex, "msg-1", Some(""), Some("")));
    let info = mgr.get("a").unwrap();
    assert_eq!(info.reflex.task_id, None);
    assert_eq!(info.reflex.project_id, None);
    mgr.set_idle_in("a", AgentRuntimeMode::Reflex);

    // 锁定值优先于传入值
    mgr.enter_reflex("b", Some("t-locked"), Some("p-locked"));
    assert!(mgr.try_set_busy_in(
        "b",
        AgentRuntimeMode::Reflex,
        "msg-2",
        Some("t-other"),
        Some("p-other")
    ));
    let snap = mgr
        .get("b")
        .unwrap()
        .lane_snapshot(AgentRuntimeMode::Reflex);
    assert_eq!(snap.task_id.as_deref(), Some("t-locked"));
    assert_eq!(snap.project_id.as_deref(), Some("p-locked"));
}

#[test]
fn aggregate_state_any_lane_busy_and_active_snapshot_follows_busy_lane() {
    let mgr = AgentRuntimeStateManager::new();
    mgr.enter_reflex("a", Some("t-r"), Some("p-r"));
    // 主路（反射）空闲，旁路（常规）Busy：聚合态为 Busy，活跃快照取常规通路
    assert!(mgr.try_set_busy("a", "msg-std", Some("t-std"), Some("p-std")));
    let info = mgr.get("a").unwrap();
    assert_eq!(info.aggregate_state(), AgentRuntimeState::Busy);
    let active = info.active_snapshot();
    assert_eq!(active.lane, AgentRuntimeMode::Standard);
    assert_eq!(active.current_message_id.as_deref(), Some("msg-std"));
    assert_eq!(mgr.aggregate_state_of("a"), AgentRuntimeState::Busy);

    // 两路都空闲后回到 Idle，活跃快照回退焦点通路
    mgr.set_idle("a");
    let info = mgr.get("a").unwrap();
    assert_eq!(info.aggregate_state(), AgentRuntimeState::Idle);
    assert_eq!(info.active_snapshot().lane, AgentRuntimeMode::Reflex);

    // 沉淀（Resting）全局静默，聚合态为 Resting
    mgr.exit_reflex("a");
    assert!(mgr.try_set_resting("a"));
    assert_eq!(mgr.aggregate_state_of("a"), AgentRuntimeState::Resting);
    assert_eq!(mgr.aggregate_state_of("missing"), AgentRuntimeState::Idle);
}

#[test]
fn list_runtime_agents_filters_by_aggregate_state_and_any_lane_context() {
    let mgr = AgentRuntimeStateManager::new();
    // 主路（反射）空闲，常规旁路 Busy 在 task-1 / proj-1
    mgr.enter_reflex("a", Some("t-r"), Some("p-r"));
    mgr.set_busy("a", "msg-std", Some("task-1"), Some("proj-1"));

    let busy = mgr.list_runtime_agents(Some("busy"), None, None);
    assert_eq!(busy.len(), 1);
    assert_eq!(busy[0].0, "a");
    assert!(mgr.list_runtime_agents(Some("idle"), None, None).is_empty());
    assert_eq!(
        mgr.list_runtime_agents(None, Some("task-1"), None).len(),
        1,
        "旁路在跑的任务也应命中过滤"
    );
    assert_eq!(
        mgr.list_runtime_agents(None, None, Some("p-r")).len(),
        1,
        "焦点通路的锁定项目仍应命中过滤"
    );
}

// ==================== 取消原语：watch 通道（T1） ====================

/// watch 通道：`cancel()` 之后订阅者立即看到 true（与 AtomicBool 快照读同源）
#[test]
fn cancel_watch_sees_cancel_after_cancel_call() {
    let rt = AgentThinkRuntime::new("agent-watch".to_string(), "trace-watch".to_string());
    let rx = rt.cancel_watch();
    assert!(!*rx.borrow(), "初始未取消");
    rt.cancel();
    assert!(*rx.borrow(), "cancel() 之后 watch 订阅必须立刻看到取消信号");
    assert!(rt.is_cancelled(), "AtomicBool 快照读同步翻转");
}

/// watch 通道：订阅晚于 cancel() 也不丢信号（send_replace 持久化当前值）
#[test]
fn cancel_watch_subscribe_after_cancel_still_sees_signal() {
    let rt = AgentThinkRuntime::new("agent-watch".to_string(), "trace-watch".to_string());
    rt.cancel();
    let rx = rt.cancel_watch();
    assert!(*rx.borrow(), "cancel 先于订阅也不得丢信号");
}

/// race_cancel：取消已置位 → 立刻返回 None（不等 future）
#[tokio::test]
async fn race_cancel_returns_none_when_already_cancelled() {
    let rt = AgentThinkRuntime::new("agent-watch".to_string(), "trace-watch".to_string());
    rt.cancel();
    let mut rx = rt.cancel_watch();
    let out = race_cancel(Some(&mut rx), std::future::pending::<u8>()).await;
    assert!(
        out.is_none(),
        "已取消时 race_cancel 必须立刻返回 None，不等待 future"
    );
}

/// race_cancel：未取消且 future 先完成 → 原样透传输出
#[tokio::test]
async fn race_cancel_returns_future_output_when_future_wins() {
    let rt = AgentThinkRuntime::new("agent-watch".to_string(), "trace-watch".to_string());
    let mut rx = rt.cancel_watch();
    let out = race_cancel(Some(&mut rx), async { 41 + 1 }).await;
    assert_eq!(out, Some(42));
}

/// race_cancel：取消在 await 中途广播 → 立刻打断挂起的 future
#[tokio::test]
async fn race_cancel_interrupts_pending_future_when_cancel_broadcast() {
    let rt = Arc::new(AgentThinkRuntime::new(
        "agent-watch".to_string(),
        "trace-watch".to_string(),
    ));
    let mut rx = rt.cancel_watch();
    let canceller = Arc::clone(&rt);
    let canceller_task = tokio::spawn(async move {
        // 稍后广播：确保 race_cancel 已进入等待
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        canceller.cancel();
    });

    let out = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        race_cancel(Some(&mut rx), std::future::pending::<u8>()),
    )
    .await
    .expect("取消到达后 race_cancel 必须立即返回，不能等 pending future");
    assert!(out.is_none());

    canceller_task.await.expect("canceller task");
}

/// race_cancel：无信号源（cancel=None）退化为普通 await，行为与改造前一致
#[tokio::test]
async fn race_cancel_without_signal_source_awaits_future() {
    let out = race_cancel(None, async { 7 }).await;
    assert_eq!(out, Some(7));
}
