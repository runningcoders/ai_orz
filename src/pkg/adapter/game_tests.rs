//! tests 单元测试（拆分自 game.rs）
//!
//! 文件瘦身：原 737 行 → 454 行，测试体 284 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

use super::*;

fn protocol() -> GameProtocol {
    GameProtocol {
        game_id: "bomberman".to_string(),
        version: 1,
        batch: None,
        state: None,
        bindings: HashMap::from([
            (
                "game_action_move.up".to_string(),
                vec![GameInput {
                    target: "ArrowUp".to_string(),
                    hold_ms: 80,
                    args: None,
                }],
            ),
            (
                "game_action_interact".to_string(),
                vec![GameInput {
                    target: "Space".to_string(),
                    hold_ms: 0,
                    args: None,
                }],
            ),
            (
                "game_action_wait".to_string(),
                vec![], // 有意不输入
            ),
        ]),
    }
}

#[test]
fn compile_and_translate() {
    let compiled = CompiledGameProtocol::compile(protocol()).unwrap();
    assert_eq!(compiled.game_id(), "bomberman");
    assert_eq!(compiled.version(), 1);
    assert_eq!(
        compiled.translate("game_action_move.up"),
        Some(
            &[GameInput {
                target: "ArrowUp".to_string(),
                hold_ms: 80,
                args: None,
            }][..]
        )
    );
    // 有意空序列与未声明必须可区分
    assert_eq!(compiled.translate("game_action_wait"), Some(&[][..]));
    assert_eq!(compiled.translate("game_action_move.down"), None);
}

/// 工具后端：target = tool:<id>，args 是工具入参（真实协议在工具层）。
#[test]
fn tool_call_step_parses_and_round_trips() {
    let step = GameInput::tool("game_move", serde_json::json!({"direction": "up"}));
    assert_eq!(step.target, "tool:game_move");
    assert_eq!(step.tool_name(), Some("game_move"));
    assert!(step.is_tool_call());
    assert_eq!(step.args, Some(serde_json::json!({"direction": "up"})));

    // 普通按键步骤不算工具调用
    let key = GameInput {
        target: "ArrowUp".to_string(),
        hold_ms: 0,
        args: None,
    };
    assert!(!key.is_tool_call());
    assert_eq!(key.tool_name(), None);

    // serde 往返：无 args 的旧 IDL 仍可反序列化
    let legacy: GameInput = serde_json::from_str(r#"{"target":"Space","hold_ms":0}"#).unwrap();
    assert_eq!(legacy.args, None);
    let json = serde_json::to_string(&step).unwrap();
    assert_eq!(serde_json::from_str::<GameInput>(&json).unwrap(), step);
}

/// 空工具 name 必须在编译期 fail fast，不让运行期静默找不到工具。
#[test]
fn rejects_empty_tool_name() {
    let mut p = protocol();
    p.bindings.insert(
        "game_action_charge".to_string(),
        vec![GameInput {
            target: "tool:".to_string(),
            hold_ms: 0,
            args: None,
        }],
    );
    assert!(CompiledGameProtocol::compile(p).is_err());
}

#[test]
fn rejects_malformed_action_key() {
    let mut p = protocol();
    p.bindings.insert(
        "place_bomb".to_string(), // 缺 game_action_ 前缀
        vec![GameInput {
            target: "Space".to_string(),
            hold_ms: 0,
            args: None,
        }],
    );
    assert!(CompiledGameProtocol::compile(p).is_err());
}

/// 本体尚未收录的新操作是「新认知输入」：编译期只校验形态，放行。
#[test]
fn new_term_compiles_without_ontology() {
    let mut p = protocol();
    p.bindings.insert(
        "game_action_charge".to_string(),
        vec![GameInput {
            target: "KeyC".to_string(),
            hold_ms: 300,
            args: None,
        }],
    );
    let compiled = CompiledGameProtocol::compile(p).unwrap();
    assert!(compiled.translate("game_action_charge").is_some());
}

#[test]
fn rejects_empty_input_target() {
    let mut p = protocol();
    p.bindings.insert(
        "game_action_move.down".to_string(),
        vec![GameInput {
            target: " ".to_string(),
            hold_ms: 0,
            args: None,
        }],
    );
    assert!(CompiledGameProtocol::compile(p).is_err());
}

#[test]
fn registry_rejects_duplicate_game_id() {
    let reg = GameProtocolRegistry::new();
    reg.register(CompiledGameProtocol::compile(protocol()).unwrap())
        .unwrap();
    assert!(
        reg.register(CompiledGameProtocol::compile(protocol()).unwrap())
            .is_err()
    );
    assert!(
        reg.replace(CompiledGameProtocol::compile(protocol()).unwrap())
            .is_ok()
    );
    // upsert 是加载语义：已存在的 game_id 覆盖成功
    assert!(
        reg.upsert(CompiledGameProtocol::compile(protocol()).unwrap())
            .is_ok()
    );
}

#[test]
fn idl_json_round_trip() {
    let json = serde_json::to_string(&protocol()).unwrap();
    assert_eq!(GameProtocol::from_json(&json).unwrap(), protocol());
}

/// 本体覆盖比对：已收录的 term 归 covered，新 term 归 uncovered（新认知输入）。
#[test]
fn ontology_coverage_splits_new_cognition() {
    use common::ontology::OntologyLexicon;

    let lexicon = OntologyLexicon {
        class_keys: [
            "game_action_move",
            "game_action_interact",
            "game_action_wait",
        ]
        .into_iter()
        .map(|s| s.to_string())
        .collect(),
        ..Default::default()
    };
    let mut p = protocol();
    p.bindings.insert(
        "game_action_charge".to_string(),
        vec![GameInput {
            target: "KeyC".to_string(),
            hold_ms: 0,
            args: None,
        }],
    );
    let compiled = CompiledGameProtocol::compile(p).unwrap();
    let report = check_ontology_coverage(&compiled, &lexicon);
    assert_eq!(report.covered_terms.len(), 3);
    assert_eq!(report.uncovered_terms, vec!["game_action_charge"]);
    assert!(!report.is_fully_covered());
}

fn batch_protocol(max_actions: usize) -> GameProtocol {
    let mut p = protocol();
    // 批量要求动作名从单动作 tool binding 的 op 推导，补齐两条工具绑定。
    p.bindings.insert(
        "game_action_move.up".to_string(),
        vec![GameInput::tool(
            "bomberman",
            serde_json::json!({"op": "act:up"}),
        )],
    );
    p.bindings.insert(
        "game_action_interact".to_string(),
        vec![GameInput::tool(
            "bomberman",
            serde_json::json!({"op": "act:interact"}),
        )],
    );
    p.batch = Some(GameBatchSpec {
        tool: "bomberman".to_string(),
        op_template: "act:batch:{actions}".to_string(),
        separator: ",".to_string(),
        max_actions,
        hint: "批量优先".to_string(),
    });
    p
}

#[test]
fn batch_call_compiles_action_group_into_one_tool_call() {
    let compiled = CompiledGameProtocol::compile(batch_protocol(8)).unwrap();
    assert!(compiled.supports_batch());
    let call = compiled
        .batch_tool_call(&[
            "game_action_move.up",
            "game_action_move.up",
            "game_action_interact",
        ])
        .unwrap();
    // 动作名从单动作 binding 的 op 推导，重复动作保留。
    assert_eq!(
        call,
        (
            "bomberman".to_string(),
            serde_json::json!({"op": "act:batch:up,up,interact"})
        )
    );
    assert!(compiled.batch_tool_call(&["game_action_charge"]).is_none());
    assert!(
        compiled.batch_tool_call(&["game_action_move.up"]).is_none(),
        "单动作不绕批量"
    );
}

#[test]
fn batch_is_opt_in_and_respects_limit() {
    let single = CompiledGameProtocol::compile(protocol()).unwrap();
    assert!(!single.supports_batch());
    assert!(
        single
            .batch_tool_call(&["game_action_move.up", "game_action_interact"])
            .is_none()
    );

    let limited = CompiledGameProtocol::compile(batch_protocol(2)).unwrap();
    assert!(
        limited
            .batch_tool_call(&["game_action_move.up", "game_action_interact"])
            .is_some()
    );
    assert!(
        limited
            .batch_tool_call(&[
                "game_action_move.up",
                "game_action_move.up",
                "game_action_interact",
            ])
            .is_none()
    );
}

#[test]
fn malformed_batch_declaration_fails_compile() {
    let mut p = batch_protocol(8);
    p.batch.as_mut().unwrap().op_template = "act:batch".to_string();
    assert!(CompiledGameProtocol::compile(p).is_err());

    let mut p = batch_protocol(8);
    p.batch.as_mut().unwrap().tool = String::new();
    assert!(CompiledGameProtocol::compile(p).is_err());
}

#[test]
fn malformed_state_declaration_fails_compile() {
    let mut p = protocol();
    p.state = Some(GameStateProtocol {
        fields: vec![GameStateField {
            name: "status".to_string(),
            path: "status".to_string(),
            label: String::new(),
            semantic: String::new(),
            volatile: false,
        }],
        ..Default::default()
    });
    assert!(CompiledGameProtocol::compile(p).is_err());

    let mut p = protocol();
    p.state = Some(GameStateProtocol {
        fields: vec![GameStateField {
            name: String::new(),
            path: "/status".to_string(),
            label: String::new(),
            semantic: String::new(),
            volatile: false,
        }],
        ..Default::default()
    });
    assert!(CompiledGameProtocol::compile(p).is_err());
}

#[test]
fn malformed_root_pointer_fails_compile() {
    let mut p = protocol();
    p.state = Some(GameStateProtocol {
        root_pointer: Some("stdout".to_string()),
        ..Default::default()
    });
    assert!(
        CompiledGameProtocol::compile(p).is_err(),
        "root_pointer 必须是 JSON pointer，写错会静默取不到字段"
    );

    // 空串等价于「整个结果就是状态根」，但 state 仍必须声明至少一个字段。
    let mut p = protocol();
    p.state = Some(GameStateProtocol {
        root_pointer: Some(String::new()),
        fields: vec![GameStateField {
            name: "status".to_string(),
            path: "/status".to_string(),
            label: String::new(),
            semantic: String::new(),
            volatile: false,
        }],
    });
    assert!(CompiledGameProtocol::compile(p).is_ok());

    // 声明了 state 却没有字段 = 静默丢掉所有 payload facts，必须报错。
    let mut p = protocol();
    p.state = Some(GameStateProtocol::default());
    assert!(CompiledGameProtocol::compile(p).is_err());
}

#[test]
fn duplicate_state_field_name_fails_compile() {
    let mut p = protocol();
    p.state = Some(GameStateProtocol {
        fields: vec![
            GameStateField {
                name: "status".to_string(),
                path: "/status".to_string(),
                label: String::new(),
                semantic: String::new(),
                volatile: false,
            },
            GameStateField {
                name: "status".to_string(),
                path: "/phase".to_string(),
                label: String::new(),
                semantic: String::new(),
                volatile: false,
            },
        ],
        ..Default::default()
    });
    assert!(CompiledGameProtocol::compile(p).is_err());
}
