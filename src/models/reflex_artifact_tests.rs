use super::{
    REFLEX_COMPILED_RULESET_FILE, REFLEX_GAME_MANUAL_FILE, REFLEX_MANUAL_FILE, ReflexPollSpec,
    RulesetChange, RulesetSuggestion, RulesetTarget, artifact_path, compiled_fs_path,
    compiled_path, compute_build,
};

#[test]
fn poll_spec_defaults_args_to_empty_object_and_clamps_interval() {
    let spec: ReflexPollSpec = serde_json::from_str(
        r#"{"tool_name":"game_read_state","interval_ms":50,
            "signal":{"source":"game","kind":"state","payload_pointer":"/body/state"},
            "enabled":true}"#,
    )
    .expect("缺省 args 应可解析");
    assert_eq!(
        spec.args,
        serde_json::json!({}),
        "缺省入参应是空对象，不是 null"
    );
    assert_eq!(spec.effective_interval_ms(), 100, "低于下限钳到 100ms");
    assert!(spec.is_actionable());

    let disabled = ReflexPollSpec {
        enabled: false,
        ..spec
    };
    assert!(!disabled.is_actionable(), "关闭后不启动 poll task");
}

#[test]
fn ruleset_suggestion_needs_name_and_payload_unless_removing() {
    let base = RulesetSuggestion {
        op: RulesetChange::Update,
        target: RulesetTarget::Definition,
        name: "dodge".to_string(),
        payload: serde_json::json!({"condition": "hp < 30"}),
    };
    assert!(base.is_actionable());

    let no_payload = RulesetSuggestion {
        payload: serde_json::Value::Null,
        ..base.clone()
    };
    assert!(!no_payload.is_actionable());
    let no_name = RulesetSuggestion {
        name: String::new(),
        ..base
    };
    assert!(!no_name.is_actionable());

    let remove = RulesetSuggestion {
        op: RulesetChange::Remove,
        target: RulesetTarget::Set,
        name: "old-dodge".to_string(),
        payload: serde_json::Value::Null,
    };
    assert!(remove.is_actionable());
}

#[test]
fn ruleset_suggestion_defaults_to_update_fragment() {
    let suggestion: RulesetSuggestion =
        serde_json::from_str(r#"{"name":"dodge","payload":{"priority":9}}"#)
            .expect("缺省操作/目标应可解析");
    assert_eq!(suggestion.op, RulesetChange::Update);
    assert_eq!(suggestion.target, RulesetTarget::Fragment);
}

#[test]
fn legacy_artifact_without_drafts_defaults_empty() {
    let artifact = serde_json::from_str::<super::ReflexArtifact>(r#"{"game_id":"tetris"}"#)
        .expect("旧索引应兼容");
    // 正文/规则树是 serde(skip) 的内存态，磁盘索引里永远不带；解析出来必为空。
    assert!(artifact.ruleset.is_none());
    assert!(artifact.manual.is_empty());
    assert!(artifact.game_manual.is_empty());
    assert!(artifact.ruleset_suggestions.is_empty());
    assert!(artifact.protocol.is_none());
    assert_eq!(artifact.schema_version, 3);
}

#[test]
fn serde_never_persists_compiled_bodies_or_build() {
    // 即便 JSON 里塞了 ruleset / manual / build，反序列化也必须忽略（serde skip）；
    // 序列化也不得把内存态正文写回磁盘索引——产物正文只由 FS 工具直接管。
    let artifact = serde_json::from_str::<super::ReflexArtifact>(
        r#"{"game_id":"tetris","build":"bdeadbeef","manual":"不该进索引","game_manual":"不该进索引","ruleset":{"name":"x","tree":{}}}"#,
    )
    .expect("多余字段应被忽略");
    assert!(artifact.build.is_empty());
    assert!(artifact.manual.is_empty());
    assert!(artifact.game_manual.is_empty());
    assert!(artifact.ruleset.is_none());
    assert!(artifact.protocol.is_none());
    let json = serde_json::to_string(&artifact).expect("索引应可序列化");
    assert!(!json.contains("\"manual\""));
    assert!(!json.contains("\"ruleset\""));
    assert!(!json.contains("\"build\""));
    assert!(!json.contains("\"protocol\""));
}

#[test]
fn render_index_shows_build_and_paths_but_no_bodies() {
    let artifact = super::ReflexArtifact {
        game_id: "bomberman".to_string(),
        skills: vec!["reflex-bomberman".to_string()],
        build: "b0000000000000001".to_string(),
        manual: "绝密战术细节".to_string(),
        game_manual: "所有操作清单".to_string(),
        ..Default::default()
    };
    let index = artifact.render_index();
    assert!(index.contains("b0000000000000001"));
    assert!(index.contains("bomberman"));
    assert!(index.contains(&compiled_fs_path(REFLEX_MANUAL_FILE)));
    assert!(index.contains(&compiled_fs_path(REFLEX_GAME_MANUAL_FILE)));
    assert!(index.contains(&compiled_fs_path(REFLEX_COMPILED_RULESET_FILE)));
    // 三份正文一个字都不能进 Prompt 索引。
    assert!(!index.contains("绝密战术细节"));
    assert!(!index.contains("所有操作清单"));
}

/// 协议快照编译出的平台侧操作键必须进 Prompt 索引：Agent 只有看到可用的操作集合，
/// 才能判断规则集里能新增 / 使用哪些动作，而不是凭空猜。
#[test]
fn render_index_lists_platform_actions_from_protocol_snapshot() {
    let artifact = super::ReflexArtifact {
        game_id: "bomberman".to_string(),
        protocol_version: 1,
        protocol_actions: vec![
            "game_action_interact".to_string(),
            "game_action_move.up".to_string(),
        ],
        ..Default::default()
    };
    let index = artifact.render_index();
    assert!(index.contains("game_action_interact"));
    assert!(index.contains("game_action_move.up"));
    assert!(!index.contains("协议未编译"));
}

#[test]
fn build_changes_with_any_compiled_body_and_is_stable() {
    let b = compute_build("m1", "g1", "r1");
    assert_eq!(b, compute_build("m1", "g1", "r1"));
    assert_ne!(b, compute_build("m2", "g1", "r1"));
    assert_ne!(b, compute_build("m1", "g2", "r1"));
    assert_ne!(b, compute_build("m1", "g1", "r2"));
    assert!(b.starts_with('b'));
}

/// 产物锚点必须与 fs_write / 产物注册同口径（用户维度私有工作区），
/// 否则大脑读不到索引、编译发布也读不到暂存正文。
#[test]
fn compiled_paths_anchor_to_user_private_workspace() {
    let base = std::path::Path::new("/data/.ai_orz");
    let index = artifact_path(base, "user-7", "agent-9");
    assert_eq!(
        index,
        std::path::PathBuf::from(
            "/data/.ai_orz/users/user-7/agents/agent-9/work/reflex/artifact.json"
        )
    );
    assert_eq!(
        compiled_path(base, "user-7", "agent-9", "manual.md"),
        std::path::PathBuf::from("/data/.ai_orz/users/user-7/agents/agent-9/work/reflex/manual.md")
    );
    // 不同用户同 id 的 Agent 必须落在不同根，杜绝跨用户读到产物。
    assert_ne!(index, artifact_path(base, "user-8", "agent-9"));
}
