use super::*;
use serde_json::json;

fn key_action(action_key: &str) -> ScriptAction {
    ScriptAction {
        action_key: action_key.to_string(),
        args: None,
    }
}

fn script_output(route: ScriptRoute) -> ScriptOutput {
    ScriptOutput {
        route,
        actions: Vec::new(),
        reason: String::new(),
        ask: String::new(),
        options: Vec::new(),
        confidence: None,
        strategy_stuck: false,
        scene: String::new(),
        timeout_ms: None,
        poll_interval_ms: None,
        needs_reflection: false,
    }
}

#[test]
fn validate_script_actions_accepts_protocol_actions_and_trims() {
    let artifact = ReflexArtifact {
        protocol_actions: vec![
            "game_action_move.up".to_string(),
            "game_action_wait".to_string(),
        ],
        ..Default::default()
    };
    let validated = validate_script_actions(
        &artifact,
        &[
            key_action(" game_action_move.up "),
            key_action(""),
            key_action("game_action_wait"),
        ],
    )
    .unwrap();
    assert_eq!(
        validated
            .iter()
            .map(|action| action.action_key.as_str())
            .collect::<Vec<_>>(),
        vec!["game_action_move.up", "game_action_wait"]
    );
}

#[test]
fn validate_script_actions_rejects_sentinels_empty_and_out_of_protocol() {
    let artifact = ReflexArtifact {
        protocol_actions: vec!["game_action_wait".to_string()],
        ..Default::default()
    };
    for sentinel in [
        BRAIN_INTERVENE_ACTION_KEY,
        STRATEGY_UPDATE_ACTION_KEY,
        GameAction::AskCerebellum.action_key(),
        GameAction::AskBrain.action_key(),
    ] {
        assert!(
            validate_script_actions(&artifact, &[key_action(sentinel)]).is_err(),
            "元动作哨兵 `{sentinel}` 不能作为游戏动作下发"
        );
    }
    assert!(validate_script_actions(&artifact, &[]).is_err());
    assert!(
        validate_script_actions(&artifact, &[key_action("game_action_move.up")]).is_err(),
        "协议外动作必须拒绝"
    );
}

#[test]
fn script_scene_prefers_output_then_signal_type() {
    let signal = SensorSignal::new("screen", "frame", json!({}));
    let mut output = script_output(ScriptRoute::Brain);
    assert_eq!(script_scene(&signal, &output), "screen:frame");

    output.scene = "  login  ".to_string();
    assert_eq!(script_scene(&signal, &output), "login");
}

#[test]
fn script_brain_fallback_routes_to_brain_with_reason() {
    let decision = script_brain_fallback(None, "boom");
    assert!(decision.needs_brain);
    assert_eq!(decision.action_key, BRAIN_INTERVENE_ACTION_KEY);
    assert_eq!(decision.brain_scene.as_deref(), Some("script_fallback"));
    assert!(
        decision
            .brain_hint
            .as_deref()
            .is_some_and(|hint| hint.contains("boom"))
    );
}

#[test]
fn script_brain_decision_maps_strategy_stuck() {
    let signal = SensorSignal::new("screen", "frame", json!({}));
    let mut output = script_output(ScriptRoute::Brain);
    output.scene = "boss".to_string();
    output.ask = "打不过".to_string();

    let flow = script_brain_decision(&signal, &output);
    assert!(flow.needs_brain);
    assert_eq!(flow.action_key, BRAIN_INTERVENE_ACTION_KEY);
    assert_eq!(flow.brain_scene.as_deref(), Some("boss"));
    assert_eq!(flow.brain_hint.as_deref(), Some("打不过"));

    output.strategy_stuck = true;
    let stuck = script_brain_decision(&signal, &output);
    assert!(stuck.needs_brain);
    assert_eq!(stuck.action_key, STRATEGY_UPDATE_ACTION_KEY);
    assert_eq!(stuck.brain_scene.as_deref(), Some("boss"));
}

#[test]
fn script_cerebellum_options_filter_and_always_keep_brain_sentinels() {
    let artifact = ReflexArtifact {
        protocol_actions: vec![
            "game_action_move.up".to_string(),
            "game_action_wait".to_string(),
        ],
        ..Default::default()
    };
    let mut output = script_output(ScriptRoute::Cerebellum);
    output.options = vec![
        "game_action_move.up".to_string(),
        "game_action_move.down".to_string(),
        BRAIN_INTERVENE_ACTION_KEY.to_string(),
        "  ".to_string(),
    ];
    let options = script_cerebellum_options(&artifact, &output);
    assert!(options.contains_key("game_action_move.up"));
    assert!(
        !options.contains_key("game_action_move.down"),
        "协议外候选应被剔除"
    );
    assert!(options.contains_key(BRAIN_INTERVENE_ACTION_KEY));
    assert!(options.contains_key(STRATEGY_UPDATE_ACTION_KEY));
}

#[test]
fn script_cerebellum_options_fall_back_to_all_supported_actions() {
    let artifact = ReflexArtifact {
        protocol_actions: vec!["game_action_wait".to_string()],
        ..Default::default()
    };
    let output = script_output(ScriptRoute::Cerebellum);
    assert_eq!(
        script_cerebellum_options(&artifact, &output),
        all_action_options(&artifact)
    );
}

#[test]
fn all_action_options_cover_full_action_ir_without_protocol() {
    // 协议未编译 / 旧产物：保持全集兼容。
    let artifact = ReflexArtifact::default();
    let options = all_action_options(&artifact);
    // 全部游戏动作 + 「交给大脑」+「请求更新策略」两个一等选项
    assert_eq!(options.len(), all_actions().len() + 2);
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
    assert!(
        options
            .get(STRATEGY_UPDATE_ACTION_KEY)
            .is_some_and(|text| text.contains("策略")),
        "小脑必须有「请求更新策略」的一等选项"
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
    assert!(options.contains_key(STRATEGY_UPDATE_ACTION_KEY));
}

#[test]
fn action_options_fall_back_when_protocol_has_only_custom_keys() {
    // 协议只声明自定义键（不含本体通用动作）时不把选项清空，保留全集兼容。
    let artifact = ReflexArtifact {
        protocol_actions: vec!["game_action_chess_move.e4".to_string()],
        ..Default::default()
    };
    let options = all_action_options(&artifact);
    assert_eq!(options.len(), all_actions().len() + 2);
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
    let plain = ReflexDecision::from_script(vec!["game_action_wait".to_string()], false);
    let mut value = serde_json::to_value(plain).unwrap();
    value.as_object_mut().unwrap().remove("needs_brain");
    let legacy: ReflexDecision = serde_json::from_value(value).unwrap();
    assert!(!legacy.needs_brain);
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
        state: None,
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
        resolve_action_tool_calls(game_id, "game_action_move.up", None).unwrap(),
        vec![("game_move".to_string(), json!({"direction": "up"}))],
        "按键步骤应被过滤，只留工具调用"
    );
    assert!(
        resolve_action_tool_calls(game_id, "game_action_wait", None)
            .unwrap()
            .is_empty(),
        "未声明动作不猜工具"
    );
    assert!(
        resolve_action_tool_calls("unknown-game", "game_action_move.up", None)
            .unwrap()
            .is_empty(),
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
        state: None,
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

    let decision = ReflexDecision::from_script(
        vec![
            "game_action_move.up".to_string(),
            "game_action_move.right".to_string(),
        ],
        false,
    );
    assert_eq!(
        resolve_group_tool_calls(game_id, &decision).unwrap(),
        vec![(
            "game_batch".to_string(),
            json!({"op": "act:batch:up,right"})
        )],
        "支持批量的协议只发一次工具调用"
    );

    let single = ReflexDecision::from_script(vec!["game_action_move.up".to_string()], false);
    assert_eq!(
        resolve_group_tool_calls(game_id, &single).unwrap(),
        vec![("game_batch".to_string(), json!({"op": "act:up"}))],
        "单动作仍走原 binding，不套批量"
    );

    let no_batch_id = "no-batch-backend-test";
    let no_batch = GameProtocol {
        game_id: no_batch_id.to_string(),
        version: 1,
        state: None,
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
        resolve_group_tool_calls(no_batch_id, &decision).unwrap(),
        vec![
            ("game_move".to_string(), json!({"op": "act:up"})),
            ("game_move".to_string(), json!({"op": "act:right"})),
        ],
        "无批量声明时按 bindings 逐条单发"
    );
}

/// 脚本动作带 args：与 binding 基础 args 合并（脚本同名键覆盖），
/// 且整组含带参动作时回退逐条单发，不套批量模板。
#[test]
fn resolve_group_tool_calls_merges_action_args_and_skips_batch() {
    use crate::pkg::adapter::game::{
        CompiledGameProtocol, GameBatchSpec, GameInput, GameProtocol, registry,
    };

    let game_id = "action-args-merge-test";
    let protocol = GameProtocol {
        game_id: game_id.to_string(),
        version: 1,
        state: None,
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
                vec![GameInput::tool(
                    "game_batch",
                    json!({"op": "act:up", "speed": 1}),
                )],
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
        .upsert(CompiledGameProtocol::compile(protocol).unwrap())
        .unwrap();

    let decision = ReflexDecision::from_script_actions(
        vec![
            ScriptAction {
                action_key: "game_action_move.up".to_string(),
                args: Some(json!({"speed": 9, "room_id": 12345})),
            },
            key_action("game_action_move.right"),
        ],
        false,
    );
    assert_eq!(
        resolve_group_tool_calls(game_id, &decision).unwrap(),
        vec![
            (
                "game_batch".to_string(),
                json!({"op": "act:up", "speed": 9, "room_id": 12345})
            ),
            ("game_batch".to_string(), json!({"op": "act:right"})),
        ],
        "带动作参数时逐条单发：脚本值与 binding 基础 args 合并，同名键脚本优先"
    );
}

#[test]
fn validate_script_actions_requires_single_tool_step_for_action_args() {
    use crate::pkg::adapter::game::{GameInput, GameProtocol};

    let protocol = GameProtocol {
        game_id: "args-validation-test".to_string(),
        version: 1,
        state: None,
        batch: None,
        bindings: [
            (
                "game_action_move.up".to_string(),
                vec![GameInput::tool("game_move", json!({"op": "act:up"}))],
            ),
            (
                "game_action_interact".to_string(),
                vec![
                    GameInput::tool("game_move", json!({"op": "act:interact"})),
                    GameInput::tool("game_report", json!({"op": "act:report"})),
                ],
            ),
        ]
        .into_iter()
        .collect(),
    };
    let artifact = ReflexArtifact {
        game_id: protocol.game_id.clone(),
        protocol_actions: vec![
            "game_action_move.up".to_string(),
            "game_action_interact".to_string(),
        ],
        protocol: Some(protocol),
        ..Default::default()
    };

    let single_step = validate_script_actions(
        &artifact,
        &[ScriptAction {
            action_key: "game_action_move.up".to_string(),
            args: Some(json!({"x": 1})),
        }],
    )
    .unwrap();
    assert_eq!(single_step[0].args, Some(json!({"x": 1})));

    let multi_step = validate_script_actions(
        &artifact,
        &[ScriptAction {
            action_key: "game_action_interact".to_string(),
            args: Some(json!({"x": 1})),
        }],
    )
    .expect_err("多工具步骤 binding 无法确定 args 合并目标，必须拒绝");
    assert!(multi_step.contains("恰好一个工具步骤"), "{multi_step}");

    let non_object = validate_script_actions(
        &artifact,
        &[ScriptAction {
            action_key: "game_action_move.up".to_string(),
            args: Some(json!([1, 2])),
        }],
    )
    .expect_err("args 非对象必须拒绝");
    assert!(non_object.contains("JSON 对象"), "{non_object}");
}

#[test]
fn reflex_inputs_are_capped_by_model_capacity_share() {
    let manual = "中".repeat((1_000.0 * crate::pkg::tokens::chars_per_token()) as usize + 500);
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
fn meta_action_keys_are_never_translated_to_tools() {
    for key in [GameAction::AskCerebellum, GameAction::AskBrain] {
        assert!(is_meta_action_key(key.action_key()));
        assert!(
            resolve_action_tool_calls("bomberman", key.action_key(), None)
                .unwrap()
                .is_empty(),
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
    use crate::pkg::policy::rule_set::game::TERM_ASK_BRAIN;

    let game_id = "meta-action-filter-test";
    let protocol = GameProtocol {
        game_id: game_id.to_string(),
        version: 1,
        state: None,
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
    let decision = ReflexDecision::from_script(
        vec![
            "game_action_move.up".to_string(),
            TERM_ASK_BRAIN.to_string(),
        ],
        false,
    );
    let calls = resolve_group_tool_calls(game_id, &decision).unwrap();
    let serialized = serde_json::to_string(&calls).unwrap();
    assert!(
        !serialized.contains(TERM_ASK_BRAIN),
        "元动作 key 不得出现在任何工具调用参数里（批量展开也算）"
    );
    assert_eq!(calls.len(), 1, "剩余游戏动作仍走批量（过滤不影响正常出招）");
}

/// 高频帧的 trace 只能按抽样写盘；脚本标记的关键帧、变化帧和错误帧例外。
/// 回归护栏：曾经每帧都带记忆快照同步落盘，10 帧/秒几分钟就撑爆 JSONL。
#[test]
fn script_round_trace_is_sampled_except_for_key_frames() {
    let ordinary = ReflexDecision::from_script(vec!["game_action_wait".to_string()], false);
    assert!(!ReflexDecisionImpl::should_write_script_round(
        false, &ordinary, false
    ));
    assert!(ReflexDecisionImpl::should_write_script_round(
        true, &ordinary, false
    ));
    assert!(ReflexDecisionImpl::should_write_script_round(
        false, &ordinary, true
    ));

    let reflected = ReflexDecision::from_script(vec!["game_action_wait".to_string()], true);
    assert!(ReflexDecisionImpl::should_write_script_round(
        false, &reflected, false
    ));

    let changed = ReflexDecision::from_script(vec!["game_action_wait".to_string()], false)
        .with_change(crate::pkg::reflex::ReflexChange {
            action_changed: true,
            ..Default::default()
        });
    assert!(ReflexDecisionImpl::should_write_script_round(
        false, &changed, false
    ));
}

#[test]
fn parse_tactic_pick_accepts_exact_and_single_mention() {
    let options = BTreeMap::from([
        ("game_action_move.up".to_string(), "向上".to_string()),
        ("game_action_wait".to_string(), "等待".to_string()),
    ]);
    // 整段恰好是候选 key（大小写不敏感）。
    assert_eq!(
        parse_tactic_pick(" GAME_ACTION_MOVE.UP ", &options),
        Some("game_action_move.up".to_string())
    );
    // 带引号/反引号包裹也能解析。
    assert_eq!(
        parse_tactic_pick("`game_action_wait`", &options),
        Some("game_action_wait".to_string())
    );
    // 回复里只提到一个候选。
    assert_eq!(
        parse_tactic_pick("我选 game_action_wait。", &options),
        Some("game_action_wait".to_string())
    );
}

#[test]
fn parse_tactic_pick_rejects_ambiguous_unknown_and_empty() {
    let options = BTreeMap::from([
        ("game_action_move.up".to_string(), "向上".to_string()),
        ("game_action_wait".to_string(), "等待".to_string()),
    ]);
    // 提到多个候选 = 没决断 → 失败，退回小脑。
    assert_eq!(
        parse_tactic_pick("game_action_move.up 或 game_action_wait 都行", &options),
        None
    );
    // 编造 bindings 外的动作 → 失败。
    assert_eq!(parse_tactic_pick("game_action_fly", &options), None);
    assert_eq!(parse_tactic_pick("   ", &options), None);
}

#[test]
fn parse_tactic_pick_uses_key_boundary_for_prefix_candidates() {
    let options = BTreeMap::from([
        ("game_action_move.up".to_string(), "向上".to_string()),
        (
            "game_action_move.up_long".to_string(),
            "长按向上".to_string(),
        ),
        ("game_action_wait".to_string(), "等待".to_string()),
    ]);
    // 只提到长 key：短 key 是它的前缀，裸 contains 会误判成「两个候选都出现」。
    assert_eq!(
        parse_tactic_pick("我选 game_action_move.up_long。", &options),
        Some("game_action_move.up_long".to_string())
    );
    // 只提到短 key：后接标点，边界成立。
    assert_eq!(
        parse_tactic_pick("我选 game_action_move.up。", &options),
        Some("game_action_move.up".to_string())
    );
    // 前缀后仍是 key 字符 → 不是完整 key，不能算命中。
    assert_eq!(
        parse_tactic_pick("game_action_move.upgrade", &options),
        None
    );
    // UTF-8 文本不能把匹配位置切在字符中间。
    assert_eq!(
        parse_tactic_pick("中文前缀 game_action_wait 中文后缀", &options),
        Some("game_action_wait".to_string())
    );
}
