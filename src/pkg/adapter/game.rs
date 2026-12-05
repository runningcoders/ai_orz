//! 游戏输入协议适配器（IDL）：把内部动作语义翻译成具体游戏的输入序列。
//!
//! # 分层与边界（用户拍板）
//!
//! - 规则集产出内部 `GameAction`（通用 IR，语义是 `game_action_*` 本体类）；
//! - 每个游戏用一份**声明式协议**（IDL）定义 `action_key → 输入步骤`，零 Rust 代码；
//! - 本模块只做「编译（启动期校验）+ 翻译（运行期查表）」，**不执行任何输入**；
//! - 输入执行器（持有会话句柄）由调用方持有，绝不进全局注册表——
//!   那是 `run_id → 会话` 的总线，踩项目红线。
//!
//! ```text
//! 规则集 → GameAction.action_key() → 编译协议查表 → Vec<GameInput> → 调用方执行
//! ```
//!
//! # 为什么是动态协议而非静态 adapter
//!
//! 游戏数量多、协议差异大，为每个游戏写 Rust adapter 并重新编译不可扩展。
//! 这里把差异收敛为数据：新游戏 = 写一份 IDL + 注册，规则集与引擎零改动。
//!
//! # 本体可演进（用户拍板）
//!
//! 本体是认知骨架，不是封闭白名单。协议引用了本体尚未收录的操作 term 时，
//! **不拒绝注册**，而是由 [`check_ontology_coverage`] 把它归入「新认知输入」，
//! 供上层提示、供后续思考决定是否纳入本体。编译期只校验形态。

use common::error::{Result, err};
use common::ontology::{OntologyLexicon, ResolvedTerm, TermKind, resolve};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// 游戏操作 term 的形态前缀：本体 `game_action_*` 类。
///
/// 编译期只认这个前缀，**不查具体 term 是否已在本体词表内**——
/// 后者由加载侧比对（见 [`check_ontology_coverage`]），支持本体演进。
const GAME_ACTION_PREFIX: &str = "game_action_";

// ==================== IDL 数据形态 ====================

/// 游戏输入目标前缀：真实交付走平台工具体系（HTTP / CLI / MCP 都是工具）。
///
/// `target = "tool:<tool_name>"` 表示该步骤是一次工具调用，执行器按全局唯一 name 取工具，
/// 入参取 [`GameInput::args`]。不带该前缀的 target 仍是按键/手柄等 opaque 语义，
/// 留给未来直连执行器（如流式 WS 后端），本层不解释。
const TOOL_TARGET_PREFIX: &str = "tool:";

/// 单个输入步骤：执行一次按键/按钮动作，或调用一个平台工具。
///
/// `target` 是协议层的**不透明字符串**（如 `ArrowUp` / `btn_south` / `tool:game_move`），
/// 本模块不解释它——由持有会话的执行器按游戏约定解释。这样才能覆盖键盘、
/// 手柄、平台工具等不同输入后端，而协议层保持纯数据。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GameInput {
    /// 输入目标（协议约定，本层不解释）
    pub target: String,
    /// 按住时长（毫秒）；0 = 点按
    #[serde(default)]
    pub hold_ms: u64,
    /// 工具调用入参（仅 `tool:` 前缀时有意义；按键步骤留空）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<serde_json::Value>,
}

impl GameInput {
    /// 构造一次工具调用步骤。`name` 是平台工具全局唯一 name，`args` 是工具入参。
    pub fn tool(name: impl Into<String>, args: serde_json::Value) -> Self {
        Self {
            target: format!("{TOOL_TARGET_PREFIX}{}", name.into()),
            hold_ms: 0,
            args: Some(args),
        }
    }

    /// 该步骤是否是工具调用，并取出工具 name。
    pub fn tool_name(&self) -> Option<&str> {
        self.target
            .strip_prefix(TOOL_TARGET_PREFIX)
            .filter(|id| !id.trim().is_empty())
    }

    pub fn is_tool_call(&self) -> bool {
        self.tool_name().is_some()
    }
}

/// 声明式游戏输入协议（IDL 源数据，可直接落为 JSON 文件）。
///
/// `bindings` 的 key 是 [`crate::pkg::policy::rule_set::game::GameAction::action_key`]
/// 产出的协议键（`game_action_move.up` / `game_action_interact` 等）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GameProtocol {
    /// 游戏标识（注册键）
    pub game_id: String,
    /// 协议版本（随技能/规则集升级递增，便于审计与缓存失效）
    #[serde(default)]
    pub version: u32,
    /// 动作键 → 输入步骤序列（空序列表示「有意不输入」，与未声明不同）
    #[serde(default)]
    pub bindings: HashMap<String, Vec<GameInput>>,
}

impl GameProtocol {
    /// 从 JSON 文本解析协议（统一错误口径，避免上层各写 serde_json 细节）。
    pub fn from_json(json: &str) -> Result<Self> {
        serde_json::from_str(json)
            .map_err(|e| err!(InvalidRequest, "游戏协议 JSON 解析失败: {}", e))
    }
}

// ==================== 编译后的静态查表 ====================

/// 编译后的协议：不可变查表，运行期零解析、零 I/O。
#[derive(Clone, Debug)]
pub struct CompiledGameProtocol {
    game_id: String,
    version: u32,
    bindings: HashMap<String, Arc<[GameInput]>>,
}

impl CompiledGameProtocol {
    /// 启动期编译：校验协议形态合法后构建静态查表。
    ///
    /// 校验项：game_id 非空、动作键形如本体 term_key（`game_action_*` 可带 `.param`）、
    /// 输入目标非空、无重复动作键（HashMap 反序列化天然去重）。
    /// 非法**形态** fail fast；但 term 是否已在本体词表内**不在这里拦**——
    /// 那是新认知输入，应提示而非拒绝（见 [`check_ontology_coverage`]）。
    pub fn compile(protocol: GameProtocol) -> Result<Self> {
        if protocol.game_id.trim().is_empty() {
            return Err(err!(InvalidRequest, "游戏协议 game_id 不能为空"));
        }
        let mut bindings = HashMap::with_capacity(protocol.bindings.len());
        for (key, steps) in protocol.bindings {
            validate_action_key(&key)?;
            for step in &steps {
                if step.target.trim().is_empty() {
                    return Err(err!(
                        InvalidRequest,
                        "游戏协议 {} 的动作 {} 存在空输入目标",
                        protocol.game_id,
                        key
                    ));
                }
                // `tool:` 前缀是工具调用：ID 不能空；args 允许缺省（工具无入参）。
                if step.target.starts_with(TOOL_TARGET_PREFIX) && step.tool_name().is_none() {
                    return Err(err!(
                        InvalidRequest,
                        "游戏协议 {} 的动作 {} 声明了空工具 name",
                        protocol.game_id,
                        key
                    ));
                }
            }
            bindings.insert(key, Arc::from(steps.into_boxed_slice()));
        }
        Ok(Self {
            game_id: protocol.game_id,
            version: protocol.version,
            bindings,
        })
    }

    pub fn game_id(&self) -> &str {
        &self.game_id
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    /// 查表翻译：动作键 → 输入步骤序列。
    ///
    /// 未声明的动作返回 `None`——调用方应显式报错（让「规则集用了该游戏
    /// 不支持的动作」可观测），不要静默降级为空操作。
    pub fn translate(&self, action_key: &str) -> Option<&[GameInput]> {
        self.bindings.get(action_key).map(|v| v.as_ref())
    }

    /// 协议声明的动作键（用于校验规则集引用、看板展示）
    pub fn action_keys(&self) -> impl Iterator<Item = &str> {
        self.bindings.keys().map(String::as_str)
    }
}

/// 校验协议键**形态**：本体 term 前缀（`game_action_<term>`）可带一个参数。
///
/// ⚠️ 只校验形态，不查本体词表是否收录该 term——本体是可演进的认知骨架，
/// 未收录的操作是「新认知输入」，应在加载侧提示而不是编译期拒绝（固步自封）。
fn validate_action_key(key: &str) -> Result<()> {
    let mut parts = key.split('.');
    let term = parts.next().unwrap_or_default();
    let term_ok = term.starts_with(GAME_ACTION_PREFIX)
        && term.len() > GAME_ACTION_PREFIX.len()
        && term.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !term_ok {
        return Err(err!(
            InvalidRequest,
            "游戏协议动作键 {} 的 term 必须以 {} 开头且形态合法",
            key,
            GAME_ACTION_PREFIX
        ));
    }
    let mut param_count = 0;
    for part in parts {
        if part.is_empty() || part.chars().any(|c| !c.is_ascii_alphanumeric() && c != '_') {
            return Err(err!(InvalidRequest, "游戏协议动作键 {} 参数形态非法", key));
        }
        param_count += 1;
    }
    if param_count > 1 {
        return Err(err!(
            InvalidRequest,
            "游戏协议动作键 {} 最多只能带一个参数",
            key
        ));
    }
    Ok(())
}

// ==================== 本体覆盖（新认知输入提示） ====================

/// 协议相对本体词表的覆盖报告。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OntologyCoverage {
    /// 本体已收录的操作 term（`Canonical` / `ViaSynonym`）
    pub covered_terms: Vec<String>,
    /// 本体尚未收录的操作 term = 新认知输入（提示但不阻断注册）
    pub uncovered_terms: Vec<String>,
}

impl OntologyCoverage {
    pub fn is_fully_covered(&self) -> bool {
        self.uncovered_terms.is_empty()
    }
}

/// 纯函数：用本体词表把协议声明的动作 term 分成「已覆盖 / 新认知输入」。
///
/// 每个动作键取 `.` 前的 term（本体 class key），走既有 `resolve` 三分支：
/// Canonical / ViaSynonym 视为已覆盖，Drift 视为新认知输入。结果按 term 去重、
/// 保持首次出现顺序（报告可直接展示、断言稳定）。
pub fn check_ontology_coverage(
    protocol: &CompiledGameProtocol,
    lexicon: &OntologyLexicon,
) -> OntologyCoverage {
    let mut covered = Vec::new();
    let mut uncovered = Vec::new();
    for key in protocol.action_keys() {
        let term = key.split('.').next().unwrap_or_default();
        let known = match resolve(lexicon, TermKind::Class, term) {
            ResolvedTerm::Canonical { .. } | ResolvedTerm::ViaSynonym { .. } => true,
            ResolvedTerm::Drift { .. } => false,
        };
        let bucket = if known { &mut covered } else { &mut uncovered };
        if !bucket.iter().any(|t: &String| t == term) {
            bucket.push(term.to_string());
        }
    }
    OntologyCoverage {
        covered_terms: covered,
        uncovered_terms: uncovered,
    }
}

// ==================== 注册中心 ====================

/// 协议注册中心：按 game_id 存放编译后的静态查表。
///
/// ⚠️ 只放无状态映射数据，不放输入执行器（会话句柄属于运行时实例）。
#[derive(Default)]
pub struct GameProtocolRegistry {
    protocols: RwLock<HashMap<String, Arc<CompiledGameProtocol>>>,
}

impl GameProtocolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册编译后的协议；同一 game_id 重复注册返回 Conflict。
    pub fn register(&self, protocol: CompiledGameProtocol) -> Result<()> {
        let id = protocol.game_id().to_string();
        let mut map = self
            .protocols
            .write()
            .map_err(|e| err!(Internal, "game protocol registry lock poisoned: {}", e))?;
        if map.contains_key(&id) {
            return Err(err!(Conflict, "游戏协议 {} 已注册", id));
        }
        map.insert(id, Arc::new(protocol));
        Ok(())
    }

    /// 注册或替换（**加载语义**）：存在则覆盖，不存在则插入。
    ///
    /// 技能更新协议是 upsert 而非首次注册，用 `register` 会因重复而失败。
    pub fn upsert(&self, protocol: CompiledGameProtocol) -> Result<()> {
        let id = protocol.game_id().to_string();
        let mut map = self
            .protocols
            .write()
            .map_err(|e| err!(Internal, "game protocol registry lock poisoned: {}", e))?;
        map.insert(id, Arc::new(protocol));
        Ok(())
    }

    /// 替换协议（升级版本用）；不存在时返回 NotFound。
    pub fn replace(&self, protocol: CompiledGameProtocol) -> Result<()> {
        let id = protocol.game_id().to_string();
        let mut map = self
            .protocols
            .write()
            .map_err(|e| err!(Internal, "game protocol registry lock poisoned: {}", e))?;
        if !map.contains_key(&id) {
            return Err(err!(NotFound, "游戏协议 {} 未注册", id));
        }
        map.insert(id, Arc::new(protocol));
        Ok(())
    }

    pub fn get(&self, game_id: &str) -> Option<Arc<CompiledGameProtocol>> {
        self.protocols.read().ok()?.get(game_id).cloned()
    }

    pub fn len(&self) -> usize {
        self.protocols.read().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

static REGISTRY: Lazy<GameProtocolRegistry> = Lazy::new(GameProtocolRegistry::new);

/// 全局协议注册中心（只存无状态编译产物，合规于「禁全局会话总线」红线）。
pub fn registry() -> &'static GameProtocolRegistry {
    &REGISTRY
}

/// 便捷入口：把源协议编译后注册到全局中心。
pub fn register_protocol(protocol: GameProtocol) -> Result<Arc<CompiledGameProtocol>> {
    let compiled = CompiledGameProtocol::compile(protocol)?;
    registry().register(compiled.clone())?;
    Ok(Arc::new(compiled))
}

/// 便捷入口：按 game_id 与 action_key 翻译为输入序列。
///
/// 未注册游戏 / 未声明动作都返回 `None`，调用方据此显式报错。
pub fn translate(game_id: &str, action_key: &str) -> Option<Vec<GameInput>> {
    registry()
        .get(game_id)?
        .translate(action_key)
        .map(<[GameInput]>::to_vec)
}

// ==================== 测试 ====================

#[cfg(test)]
mod tests {
    use super::*;

    fn protocol() -> GameProtocol {
        GameProtocol {
            game_id: "bomberman".to_string(),
            version: 1,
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
}
