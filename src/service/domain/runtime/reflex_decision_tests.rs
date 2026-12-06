use super::*;
use crate::pkg::policy::rule_set::game::TERM_ASK_BRAIN;
use crate::pkg::reflex::BrainInterveneReason;
use crate::pkg::reflex::ReflexDecisionSource;
use crate::pkg::reflex::decision::REFLECTION_CONFIDENCE_THRESHOLD;
use serde_json::json;

#[test]
fn signal_facts_pins_source_and_kind_then_flattens_payload() {
    let signal = SensorSignal::new("screen", "enemy_near", json!({ "hp": 12, "enemy": true }));
    let facts = signal_facts(&signal);
    assert_eq!(facts["source"], json!("screen"));
    assert_eq!(facts["kind"], json!("enemy_near"));
    assert_eq!(facts["hp"], json!(12));
    assert_eq!(facts["enemy"], json!(true));
}

#[test]
fn signal_facts_payload_can_override_fixed_keys() {
    let signal = SensorSignal::new("screen", "frame", json!({ "source": "manual" }));
    let facts = signal_facts(&signal);
    assert_eq!(facts["source"], json!("manual"));
}

#[test]
fn signal_facts_unwraps_shell_stdout_json_object() {
    // Shell 工具结果是 {success, stdout: "<JSON 文本>"}，compact 状态在 stdout 里；
    // poll 省略 pointer 时 payload 是这整个对象，signal_facts 再解一层 stdout JSON 平铺。
    // ⚠️ 若写 pointer=/stdout，payload 变成字符串，facts 不会解这一层——不要照那个写法。
    let compact = json!({
        "status": "playing",
        "distance_to_goal": 10,
        "player": {"x": 1, "y": 1}
    });
    let signal = SensorSignal::new(
        "game",
        "state",
        json!({
            "success": true,
            "exit_code": 0,
            "stdout": compact.to_string()
        }),
    );
    let facts = signal_facts(&signal);
    assert_eq!(facts["status"], json!("playing"));
    assert_eq!(facts["distance_to_goal"], json!(10));
    assert_eq!(facts["player"], json!({"x": 1, "y": 1}));
    assert_eq!(facts["success"], json!(true));
    assert_eq!(facts["source"], json!("game"));
}

#[test]
fn signal_facts_ignores_non_json_stdout() {
    let signal = SensorSignal::new("screen", "frame", json!({"stdout": "not json"}));
    let facts = signal_facts(&signal);
    assert_eq!(facts["stdout"], json!("not json"));
    assert_eq!(facts.len(), 3); // source / kind / stdout，不因坏 stdout 报错
}

#[test]
fn priority_gap_uses_branch_declaration_distance() {
    // 同分支序号（跨技能并列）→ 差距 0，需要小脑裁决
    assert_eq!(
        priority_gap(&[
            ("game_action_move.up".into(), 0),
            ("game_action_wait".into(), 0)
        ]),
        Some(0)
    );
    // 相邻分支 → 差距 1，仍属旗鼓相当
    assert_eq!(
        priority_gap(&[
            ("game_action_move.up".into(), 1),
            ("game_action_wait".into(), 2)
        ]),
        Some(1)
    );
    // 差距 5 → 规则集意见明确，可直返
    assert_eq!(
        priority_gap(&[
            ("game_action_move.up".into(), 0),
            ("game_action_wait".into(), 5)
        ]),
        Some(5)
    );
    assert_eq!(priority_gap(&[]), None);
    assert_eq!(priority_gap(&[("game_action_wait".into(), 0)]), None);
}

#[test]
fn binary_payload_is_redacted_from_text_decision() {
    let payload = serde_json::json!({
        "hp": 3,
        "screenshot": format!("data:image/png;base64,{}", "A".repeat(5000)),
        "nested": { "frame": "B".repeat(5000) },
    });
    let text = sanitized_payload_text(&payload);
    assert!(text.contains("\"hp\":3"), "普通判据应保留");
    assert!(
        !text.contains(&"A".repeat(100)),
        "data URL 不应进入文本上下文"
    );
    assert!(
        !text.contains(&"B".repeat(100)),
        "裸 base64 不应进入文本上下文"
    );
    assert_eq!(text.matches("二进制图像已省略").count(), 2);
}

#[test]
fn all_action_options_cover_full_action_ir_without_protocol() {
    // 协议未编译 / 旧产物：保持全集兼容。
    let artifact = ReflexArtifact::default();
    let options = all_action_options(&artifact);
    // 全部游戏动作 + 一个「交给大脑」选项
    assert_eq!(options.len(), all_actions().len() + 1);
    assert!(options.contains_key(GameAction::Wait.action_key()));
    assert!(options.contains_key(GameAction::Move(Direction::Left).action_key()));
    assert!(
        options
            .get(GameAction::Interact.action_key())
            .is_some_and(|text| !text.is_empty())
    );
    assert!(
        options
            .get(BRAIN_INTERVENE_ACTION_KEY)
            .is_some_and(|text| text.contains("大脑")),
        "小脑必须有「交给大脑」的一等选项"
    );
}

#[test]
fn action_options_follow_current_game_protocol() {
    // 有协议快照时只给游戏支持的动作，避免小脑选出无法翻译的动作。
    let artifact = ReflexArtifact {
        game_id: "bomberman".to_string(),
        protocol_actions: vec![
            "game_action_move.up".to_string(),
            "game_action_wait".to_string(),
        ],
        ..Default::default()
    };
    let options = all_action_options(&artifact);
    assert!(options.contains_key("game_action_move.up"));
    assert!(options.contains_key("game_action_wait"));
    assert!(!options.contains_key("game_action_move.down"));
    assert!(options.contains_key(BRAIN_INTERVENE_ACTION_KEY));
    assert!(!all_action_keys(&artifact).contains(&"game_action_interact".to_string()));
}

#[test]
fn action_options_fall_back_when_protocol_has_only_custom_keys() {
    // 协议只声明自定义键（不含本体通用动作）时不把选项清空，保留全集兼容。
    let artifact = ReflexArtifact {
        protocol_actions: vec!["game_action_chess_move.e4".to_string()],
        ..Default::default()
    };
    let options = all_action_options(&artifact);
    assert_eq!(options.len(), all_actions().len() + 1);
}

#[test]
fn brain_intervene_decision_never_tunes_poll() {
    let decision = ReflexDecision::brain_intervene(
        BRAIN_INTERVENE_ACTION_KEY,
        vec![("game_action_wait".to_string(), 0)],
        0.9,
        BTreeMap::new(),
    );
    assert!(decision.needs_brain, "介入决策带标记");
    assert_eq!(decision.source, ReflexDecisionSource::Cerebellum);
    assert!(
        !decision.needs_reflection,
        "介入不是反思，不重复唤醒大脑复盘"
    );
    assert!(!should_tune_poll(&decision), "非游戏内操作不参与 poll 调参");
    // 哨兵 action_key 不在协议 binding 表内，execute_action 天然查不到、不误执行。
    assert!(
        !all_action_keys(&ReflexArtifact::default())
            .iter()
            .any(|k| k.starts_with("game_action_") && k == &decision.action_key)
    );
}

#[test]
fn brain_intervene_flag_survives_serde_roundtrip_and_defaults_absent() {
    let decision =
        ReflexDecision::brain_intervene(BRAIN_INTERVENE_ACTION_KEY, vec![], 0.8, BTreeMap::new());
    let json = serde_json::to_string(&decision).unwrap();
    assert!(json.contains("\"needs_brain\":true"));
    let back: ReflexDecision = serde_json::from_str(&json).unwrap();
    assert!(back.needs_brain);

    // 老轨迹序列化文本没有该字段 → 默认 false，兼容历史。
    let plain = ReflexDecision::from_ruleset("game_action_wait", vec![]);
    let mut value = serde_json::to_value(plain).unwrap();
    value.as_object_mut().unwrap().remove("needs_brain");
    let legacy: ReflexDecision = serde_json::from_value(value).unwrap();
    assert!(!legacy.needs_brain);
}

#[test]
fn ruleset_decision_carries_ranked_candidates_without_reflection_flag() {
    let ranked = vec![
        ("game_action_move.up".to_string(), 0),
        ("game_action_wait".to_string(), 3),
    ];
    let decision = ReflexDecision::from_ruleset("game_action_move.up", ranked.clone());
    assert_eq!(decision.source, ReflexDecisionSource::Ruleset);
    assert_eq!(
        decision.candidates,
        vec!["game_action_move.up", "game_action_wait"]
    );
    assert_eq!(decision.ranked_candidates, ranked);
    assert!(!decision.needs_reflection);
    assert!(decision.confidence.is_none());
}

#[test]
fn cerebellum_marks_low_confidence_as_reflection_candidate() {
    let ranked = vec![("game_action_move.up".to_string(), 0)];
    let low = ReflexDecision::from_cerebellum(
        "game_action_move.up",
        ranked.clone(),
        0.3,
        BTreeMap::new(),
    );
    assert_eq!(low.source, ReflexDecisionSource::Cerebellum);
    assert!(low.needs_reflection, "低置信度应标记为待反思");

    let high = ReflexDecision::from_cerebellum(
        "game_action_move.up",
        ranked,
        REFLECTION_CONFIDENCE_THRESHOLD + 0.1,
        BTreeMap::new(),
    );
    assert!(!high.needs_reflection, "高置信度不应标记反思");
}

#[test]
fn decision_fallback_prefers_first_candidate_or_safe_wait() {
    let ranked = vec![
        ("game_action_move.up".to_string(), 0),
        ("game_action_wait".to_string(), 2),
    ];
    let fallback = ReflexDecision::fallback(&ranked).unwrap();
    assert_eq!(fallback.action_key, "game_action_move.up");
    assert_eq!(fallback.source, ReflexDecisionSource::Fallback);
    assert!(fallback.needs_reflection, "降级本身就是待复盘场景");
    assert!(ReflexDecision::fallback(&[]).is_none());
}

#[test]
fn fallback_decision_keeps_first_candidate_or_waits() {
    let ranked = vec![
        ("game_action_move.up".to_string(), 0),
        ("game_action_wait".to_string(), 2),
    ];
    let decided = fallback_decision(&ranked);
    assert_eq!(decided.action_key, "game_action_move.up");
    assert_eq!(decided.source, ReflexDecisionSource::Fallback);
    assert!(decided.needs_reflection);

    let empty = fallback_decision(&[]);
    assert_eq!(empty.action_key, GameAction::Wait.action_key());
}

#[test]
fn track_change_advances_baseline_and_attaches_result() {
    let detector = Arc::new(crate::pkg::reflex::ReflexChangeDetector::new());
    let trace = ReflexTraceContext {
        session_id: "s".to_string(),
        round: 1,
        hit_stats: Arc::new(crate::pkg::reflex::ReflexHitStats::new()),
        sample_due: false,
        change_detector: detector.clone(),
        decision_history: Arc::new(crate::pkg::reflex::ReflexDecisionHistory::new()),
        key_frames: Arc::new(crate::pkg::reflex::ReflexKeyFrameBuffer::new()),
        poll_tune_clock: Arc::new(crate::pkg::reflex::ReflexPollTuneClock::new()),
    };
    let signal = SensorSignal::new("screen", "frame", json!({}));

    let first = track_change(&trace, &signal, fallback_decision(&[]));
    assert!(!first.change.is_change(), "首帧只立基线");

    // kind 未变、动作未变 → 无变化
    let second = track_change(&trace, &signal, fallback_decision(&[]));
    assert!(!second.change.is_change());

    // kind 突变 → 变化帧
    let event = SensorSignal::new("screen", "enemy_near", json!({}));
    let third = track_change(&trace, &event, fallback_decision(&[]));
    assert!(third.change.kind_changed);
    assert!(!third.change.action_changed);
    assert_eq!(third.change.reason(), "kind");

    // 动作切换 → 变化帧（kind 保持）
    let ranked = vec![("game_action_move.up".to_string(), 0)];
    let fourth = track_change(&trace, &event, fallback_decision(&ranked));
    assert!(fourth.change.action_changed);
    assert!(!fourth.change.kind_changed);
    assert_eq!(fourth.change.reason(), "action");
}

/// 决策 → 工具调用翻译：只有 tool: 步骤产出调用，args 透传给工具；
/// 按键步骤与未声明动作都返回空（IDL 是白名单，不猜工具）。
#[test]
fn resolve_action_tool_calls_reads_idl_bindings() {
    use crate::pkg::adapter::game::{GameInput, GameProtocol, registry};

    let game_id = "tool-backend-test";
    let protocol = GameProtocol {
        game_id: game_id.to_string(),
        version: 1,
        batch: None,
        bindings: [(
            "game_action_move.up".to_string(),
            vec![
                GameInput::tool("game_move", json!({"direction": "up"})),
                GameInput {
                    target: "ArrowUp".to_string(),
                    hold_ms: 0,
                    args: None,
                },
            ],
        )]
        .into_iter()
        .collect(),
    };
    registry()
        .upsert(crate::pkg::adapter::game::CompiledGameProtocol::compile(protocol).unwrap())
        .unwrap();

    assert_eq!(
        resolve_action_tool_calls(game_id, "game_action_move.up"),
        vec![("game_move".to_string(), json!({"direction": "up"}))],
        "按键步骤应被过滤，只留工具调用"
    );
    assert!(
        resolve_action_tool_calls(game_id, "game_action_wait").is_empty(),
        "未声明动作不猜工具"
    );
    assert!(
        resolve_action_tool_calls("unknown-game", "game_action_move.up").is_empty(),
        "未注册游戏不猜工具"
    );
}

/// 动作组：协议声明 batch 时一次提交；未声明则逐条单发。
#[test]
fn resolve_group_tool_calls_prefers_batch_then_falls_back() {
    use crate::pkg::adapter::game::{GameBatchSpec, GameInput, GameProtocol, registry};

    let game_id = "batch-backend-test";
    let protocol = GameProtocol {
        game_id: game_id.to_string(),
        version: 1,
        batch: Some(GameBatchSpec {
            tool: "game_batch".to_string(),
            op_template: "act:batch:{actions}".to_string(),
            separator: ",".to_string(),
            max_actions: 8,
            hint: String::new(),
        }),
        bindings: [
            (
                "game_action_move.up".to_string(),
                vec![GameInput::tool("game_batch", json!({"op": "act:up"}))],
            ),
            (
                "game_action_move.right".to_string(),
                vec![GameInput::tool("game_batch", json!({"op": "act:right"}))],
            ),
        ]
        .into_iter()
        .collect(),
    };
    registry()
        .upsert(crate::pkg::adapter::game::CompiledGameProtocol::compile(protocol).unwrap())
        .unwrap();

    let decision = ReflexDecision::from_action_group(
        "game_action_move.up",
        vec![
            "game_action_move.up".to_string(),
            "game_action_move.right".to_string(),
        ],
        vec![],
    );
    assert_eq!(
        resolve_group_tool_calls(game_id, &decision),
        vec![(
            "game_batch".to_string(),
            json!({"op": "act:batch:up,right"})
        )],
        "支持批量的协议只发一次工具调用"
    );

    let single = ReflexDecision::from_ruleset("game_action_move.up", vec![]);
    assert_eq!(
        resolve_group_tool_calls(game_id, &single),
        vec![("game_batch".to_string(), json!({"op": "act:up"}))],
        "单动作仍走原 binding，不套批量"
    );

    let no_batch_id = "no-batch-backend-test";
    let no_batch = GameProtocol {
        game_id: no_batch_id.to_string(),
        version: 1,
        batch: None,
        bindings: [
            (
                "game_action_move.up".to_string(),
                vec![GameInput::tool("game_move", json!({"op": "act:up"}))],
            ),
            (
                "game_action_move.right".to_string(),
                vec![GameInput::tool("game_move", json!({"op": "act:right"}))],
            ),
        ]
        .into_iter()
        .collect(),
    };
    registry()
        .upsert(crate::pkg::adapter::game::CompiledGameProtocol::compile(no_batch).unwrap())
        .unwrap();
    assert_eq!(
        resolve_group_tool_calls(no_batch_id, &decision),
        vec![
            ("game_move".to_string(), json!({"op": "act:up"})),
            ("game_move".to_string(), json!({"op": "act:right"})),
        ],
        "无批量声明时按 bindings 逐条单发"
    );
}

#[test]
fn poll_tune_choices_cover_all_options_and_keep_means_no_change() {
    for id in poll_tune_options().keys() {
        assert!(
            parse_poll_tune_choice(id).is_some(),
            "每个给小脑的选项都必须能解析，否则模型选了却静默"
        );
    }
    assert_eq!(
        parse_poll_tune_choice("keep"),
        Some(None),
        "保持 = 不改内存"
    );
    assert_eq!(parse_poll_tune_choice("pause"), Some(Some(0)));
    assert_eq!(parse_poll_tune_choice("fast"), Some(Some(150)));
    assert_eq!(parse_poll_tune_choice("bogus"), None);
}

#[test]
fn sample_frames_never_tune_poll() {
    let ranked = vec![("game_action_wait".to_string(), 0usize)];
    let sample = ReflexDecision::from_ruleset("game_action_wait", ranked.clone());
    assert!(!should_tune_poll(&sample), "抽样帧只是心跳，不问小脑");

    let changed = sample
        .clone()
        .with_change(crate::pkg::reflex::ReflexChange {
            kind_changed: true,
            action_changed: false,
        });
    assert!(should_tune_poll(&changed), "变化帧驱动调参");

    let cerebellum =
        ReflexDecision::from_cerebellum("game_action_wait", ranked.clone(), 0.9, BTreeMap::new());
    assert!(should_tune_poll(&cerebellum), "判定帧驱动调参");
    assert!(
        should_tune_poll(&ReflexDecision::fallback(&ranked).unwrap()),
        "降级判定帧驱动调参"
    );

    let mut reflecting = sample;
    reflecting.needs_reflection = true;
    assert!(should_tune_poll(&reflecting), "待反思标记也是判定帧");
}

#[test]
fn reflex_inputs_are_capped_by_model_capacity_share() {
    let manual = "中".repeat(1000);
    assert_eq!(
        within_budget(&manual, None, share::REFLEX_MANUAL_BP),
        manual,
        "容量未配 ⇒ 不猜、不截"
    );

    let small = within_budget(&manual, Some(4_000), share::REFLEX_MANUAL_BP);
    let large = within_budget(&manual, Some(200_000), share::REFLEX_MANUAL_BP);
    assert!(small.ends_with('…'));
    assert!(
        crate::pkg::tokens::estimate_tokens(&small) <= 800,
        "4000 token × 20% 份额 = 800，不按写死字符截"
    );
    assert_eq!(large, manual, "大容量手册装得下就整段保留");

    let line = format!("- signal=screen/frame payload={}", "中".repeat(200));
    let clipped = budget_lines(&[line], Some(4_000), share::REFLEX_KEY_FRAME_BP);
    assert!(
        clipped[0].starts_with("- signal=screen/frame"),
        "结构化前缀不能在截断中丢失"
    );
    assert!(
        crate::pkg::tokens::estimate_tokens(&clipped[0])
            <= crate::pkg::text_budget::tokens_of(Some(4_000), share::REFLEX_KEY_FRAME_BP)
                .unwrap_or(usize::MAX),
        "按份额换算的 token 预算截断，不写死字符数"
    );
}

fn image_part(seed: char) -> ImagePart {
    ImagePart {
        mime_type: "image/png".to_string(),
        data_base64: seed.to_string().repeat(128),
    }
}

#[test]
fn decision_state_without_images_keeps_single_key_object() {
    let state = decision_state("当前态势", &[]);
    assert_eq!(state, json!({ "context": "当前态势" }));
}

#[test]
fn decision_state_with_images_uses_openai_vision_parts() {
    let images = vec![image_part('A')];
    let state = decision_state("当前态势", &images);
    let parts = state
        .as_array()
        .expect("有图时 state 应是 content parts 数组");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], json!({"type": "text", "text": "当前态势"}));
    assert_eq!(parts[1]["type"], json!("image_url"));
    assert_eq!(
        parts[1]["image_url"]["url"],
        json!(format!("data:image/png;base64,{}", "A".repeat(128)))
    );
}

#[test]
fn trace_state_records_image_count_without_payload() {
    let state = trace_state("当前态势", &[image_part('A'), image_part('B')]);
    assert_eq!(state["context"], json!("当前态势"));
    assert_eq!(state["images"], json!(2));
    let text = serde_json::to_string(&state).unwrap();
    assert!(
        !text.contains(&"A".repeat(64)),
        "trace 只记图片数量，绝不写 base64"
    );
}

#[test]
fn history_facts_are_top_level_scalars() {
    let mut facts = Facts::new();
    inject_history_facts(
        &mut facts,
        HistoryFacts {
            repeat_n: 4,
            oscillating: 1,
            revisit_n: 3,
            scene_cerebellum_n: 2,
        },
    );
    assert_eq!(facts["hist_repeat_n"], json!(4));
    assert_eq!(facts["hist_oscillating"], json!(1));
    assert_eq!(facts["hist_revisit_n"], json!(3));
    assert_eq!(facts["hist_scene_cerebellum_n"], json!(2));
}

#[test]
fn meta_action_keys_are_never_translated_to_tools() {
    for key in [GameAction::AskCerebellum, GameAction::AskBrain] {
        assert!(is_meta_action_key(key.action_key()));
        assert!(
            resolve_action_tool_calls("bomberman", key.action_key()).is_empty(),
            "元动作不进协议 binding"
        );
    }
    assert!(!is_meta_action_key(GameAction::Wait.action_key()));
}

#[test]
fn meta_action_keys_are_filtered_out_of_action_groups() {
    use crate::pkg::adapter::game::{
        CompiledGameProtocol, GameBatchSpec, GameInput, GameProtocol, registry,
    };

    let game_id = "meta-action-filter-test";
    let protocol = GameProtocol {
        game_id: game_id.to_string(),
        version: 1,
        batch: Some(GameBatchSpec {
            tool: "game_batch".to_string(),
            op_template: "act:batch:{actions}".to_string(),
            separator: ",".to_string(),
            max_actions: 8,
            hint: String::new(),
        }),
        bindings: [(
            "game_action_move.up".to_string(),
            vec![GameInput {
                target: "tool:game_batch".to_string(),
                hold_ms: 0,
                args: Some(json!({"op": "act:up"})),
            }],
        )]
        .into_iter()
        .collect(),
    };
    registry()
        .upsert(CompiledGameProtocol::compile(protocol).unwrap())
        .unwrap();
    let decision = ReflexDecision::from_action_group(
        "game_action_move.up",
        vec![
            "game_action_move.up".to_string(),
            TERM_ASK_BRAIN.to_string(),
        ],
        vec![],
    );
    let calls = resolve_group_tool_calls(game_id, &decision);
    let serialized = serde_json::to_string(&calls).unwrap();
    assert!(
        !serialized.contains(TERM_ASK_BRAIN),
        "元动作 key 不得出现在任何工具调用参数里（批量展开也算）"
    );
    assert_eq!(calls.len(), 1, "剩余游戏动作仍走批量（过滤不影响正常出招）");
}

#[test]
fn strategy_stuck_decision_carries_scene_context() {
    let decision = ReflexDecision::strategy_stuck("frame", 3, vec![]);
    assert!(decision.needs_brain);
    assert_eq!(decision.brain_reason, BrainInterveneReason::StrategyStuck);
    assert_eq!(decision.brain_scene.as_deref(), Some("frame"));
    assert_eq!(decision.brain_cerebellum_n, 3);
    assert_eq!(decision.action_key, TERM_ASK_BRAIN);
}
