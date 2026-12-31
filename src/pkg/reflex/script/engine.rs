//! Rhai 动态决策脚本：编译、沙箱、宿主函数与输出解析。
//!
//! 契约（朝向我们的这一面，由本文件固定）：
//!
//! ```text
//! fn decide(input) -> Map
//! input = {
//!   signals: [ { source, kind, at_ms, payload }, ... ], // 一拍的全部帧，旧→新
//!   signal:  { ... },                    // 最新一帧（signals[-1]），便捷别名
//!   context: {
//!     game_id, game_name, build, round, session_id,
//!     protocol_actions, poll_interval_ms, batch_size,
//!     protocol: { version, state: { root_pointer, fields: [
//!                   { name, path, label, semantic, volatile } ] },
//!                 batch: { tool, op_template, separator, max_actions } },
//!   },
//!   actions: [ ...协议声明的动作键... ],
//!   brain: (),                           // 首轮；小脑答完后重放为 #{ pick, confidence }
//! }
//! output = {
//!   route: "act" | "cerebellum" | "tactic" | "brain" | "wait",  // 缺省 act
//!   actions: [                         // 动作**列表**：字符串或 { action, args }
//!     "game_action_move.up",
//!     #{ action: "game_action_interact", args: #{ x: 12, y: 7 } },
//!   ],
//!   action:  "game_action_wait",       // actions 的单值简写（不带 args）
//!   reason:  "...",                    // 进 trace
//!   ask:     "...",                    // 问模型的问题 + 关键上下文
//!   options: ["..."],                  // route=cerebellum/tactic 的候选；缺省用协议动作全集
//!   timeout_ms: 1200,                  // 等小脑（800~5000，缺省 3000）；战术脑不受它限制
//!   confidence: 0.8,
//!   brain_reason: "flow" | "strategy",
//!   scene: "...",                      // 小脑计数键 + 大脑去重场景
//!   poll_interval_ms: 150,             // 直接改会话拉取节奏（0 = 暂停）
//!   needs_reflection: false,           // 标记本帧值得复盘
//! }
//! ```
//!
//! **framework ↔ script 是批量**：一拍里积压的帧一次性给 `signals`，只调用一次
//! `decide`；输出 `actions` 是列表，按协议 `batch` 声明决定一次提交还是逐条单发。
//! `signal` 只是最新帧的便捷别名，不代表逐帧调用。
//!
//! 朝向游戏的那一面由脚本自己维护：payload 长什么样、取哪些字段、怎么判，
//! 统统在脚本里；`context.protocol.state` 只提供 `game.protocol.json` 声明的
//! 字段路径与语义，框架不替脚本解析。
//!
//! 宿主函数：
//! - `mem_get / mem_set / mem_exists / mem_incr / mem_push_bounded / mem_clear`：
//!   会话级工作记忆（按 build 自动重置）；
//! - `note(text)`：写一条复盘备注（进 trace，不参与决策）。

use std::sync::{Arc, Mutex};

use rhai::{AST, Array, Dynamic, Engine, ImmutableString, Map, Module, Scope};
use serde_json::Value;

use super::memory::ScriptMemory;

/// 一个共享片段模块：`(命名空间, 已编译模块)`。
///
/// 用于让多个脚本复用同一段函数：片段编译成静态模块后以 `ns::fn()` 调用。
/// 命名空间必须与 `ns` 完全一致（rhai 用 `::` 分隔层级，这里一律单层）。
pub type SharedModule = (String, Arc<Module>);

/// 单次脚本执行的最大操作数：防止死循环把 tick 拖死。
const MAX_OPERATIONS: u64 = 200_000;
/// 最大调用层级（防无限递归）。
const MAX_CALL_LEVELS: usize = 32;
/// 表达式 / 函数体最大深度。
const MAX_EXPR_DEPTH: usize = 64;
const MAX_FUNCTION_EXPR_DEPTH: usize = 32;
/// 字符串 / 数组 / map 上限：脚本处理的是游戏状态，不是通用计算。
///
/// `MAX_MAP_SIZE` 从 512 提到 2048：部分游戏用 map 记录态势数据（格子 / 实体表），
/// 512 键容易撞线导致策略静默降级。CPU 硬顶仍由 `MAX_OPERATIONS` 把持，这里放大
/// 只影响内存与 `check_data_size` 的递归遍历量，量级仍在 KB / 微秒级。
const MAX_STRING_SIZE: usize = 256 * 1024;
const MAX_ARRAY_SIZE: usize = 4_096;
const MAX_MAP_SIZE: usize = 2_048;
/// `note()` 的保留键与条数上限。
const NOTES_KEY: &str = "__notes";
const MAX_NOTES: usize = 32;

/// 脚本错误：编译期 / 运行期 / 契约不合法分开，便于 trace 归因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptError {
    Compile(String),
    Runtime(String),
    Contract(String),
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Compile(e) => write!(f, "脚本编译失败: {e}"),
            Self::Runtime(e) => write!(f, "脚本运行失败: {e}"),
            Self::Contract(e) => write!(f, "脚本输出不合法: {e}"),
        }
    }
}

impl std::error::Error for ScriptError {}

/// 脚本请求小脑时的默认等待上限（毫秒）。
///
/// 实时性优先：等太久不如直接执行脚本给的兜底动作，所以缺省比硬顶短。
pub const DEFAULT_ASK_TIMEOUT_MS: u64 = 3_000;
/// 等待下限（毫秒）：低于小脑一次正常判定的耗时，请求会大面积超时作废，
/// 既白花调用费又拿不到结论。
pub const MIN_ASK_TIMEOUT_MS: u64 = 800;
/// 等待硬顶（毫秒）：再长就不如让大脑改脚本，而不是在一帧里堵着。
pub const MAX_ASK_TIMEOUT_MS: u64 = 5_000;

/// 决策去向：脚本通过 `route` 决定这一帧交给谁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptRoute {
    /// 直接下发动作组（快通道）。
    Act,
    /// 请小脑回答脚本提出的问题；结论回灌脚本后重跑本帧。
    Cerebellum,
    /// 请战术大脑（Agent 自己的大脑模型，同步单次、零工具）裁决本回合动作；
    /// 结论回灌脚本后重跑本帧。失败强制退回小脑，不异步升级战略脑。
    Tactic,
    /// 交大脑（流程操作 / 策略失效）。
    Brain,
    /// 原地等待。
    Wait,
}

impl ScriptRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Act => "act",
            Self::Cerebellum => "cerebellum",
            Self::Tactic => "tactic",
            Self::Brain => "brain",
            Self::Wait => "wait",
        }
    }

    fn parse(raw: &str) -> Result<Self, ScriptError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "act" | "action" => Ok(Self::Act),
            "cerebellum" | "ask_cerebellum" | "small_brain" => Ok(Self::Cerebellum),
            "tactic" | "ask_tactic" | "tactic_brain" => Ok(Self::Tactic),
            "brain" | "ask_brain" => Ok(Self::Brain),
            "wait" | "none" | "noop" => Ok(Self::Wait),
            other => Err(ScriptError::Contract(format!(
                "未知 route `{other}`（只支持 act / cerebellum / tactic / brain / wait）"
            ))),
        }
    }
}

/// 脚本输出的单个动作：协议动作键 + 可选工具参数。
///
/// 参数由策略在运行时根据 `input.context`（含 `context.match`）构造，类型保持
/// Rhai → JSON 原样（数字 / 布尔 / 对象 / 数组），执行时覆盖协议 binding 的基础 args。
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptAction {
    pub action_key: String,
    /// 显式传给工具的 args（必须是 JSON 对象）；`None` = 完全使用协议 binding 的 args
    pub args: Option<Value>,
}

/// 脚本输出的结构化决策。
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptOutput {
    pub route: ScriptRoute,
    /// 动作组。
    ///
    /// - `route=act`：必填，直接下发；
    /// - `route=cerebellum` / `tactic` / `brain`：可选，作为等待期的**兜底动作**——
    ///   超时 / 模型不可用 / 超场景上限时照常下发，不留空帧，也不因此升级大脑。
    pub actions: Vec<ScriptAction>,
    pub reason: String,
    /// 脚本提出的请求：要模型回答的问题 + 回答它所需的**关键上下文**。
    ///
    /// 内容与长度都由脚本控制（脚本已经解析过游戏输出），框架只在前面拼接
    /// 通用信息（玩法手册 / game_id），不再猜该带多少历史帧。
    pub ask: String,
    /// `route=cerebellum` 的答案约束；空 = 用协议动作全集。
    pub options: Vec<String>,
    pub confidence: Option<f32>,
    /// `route=brain` 的理由：true = 策略失效，false = 流程操作。
    pub strategy_stuck: bool,
    /// `route=brain` 的去重场景；空 = 由宿主按刺激类型兜底。
    pub scene: String,
    /// 等待小脑回答的上限；`None` = [`DEFAULT_ASK_TIMEOUT_MS`]。
    ///
    /// ⚠️ 只约束 `route=cerebellum` 的小脑。战术脑 / 战略脑是大模型推理，本就耗时
    /// 几十秒，不设调用级短超时——只靠底层 LLM 超时兜底（空闲 120s / 总时长 MAX_TIMEOUT），
    /// 在本回合内返回即可，等待窗口由上层回合节奏负责。
    /// 实时游戏的小脑应压低（等不如直接执行兜底动作）；低于 [`MIN_ASK_TIMEOUT_MS`] 的请求
    /// 会大面积作废，故钳到 [`MIN_ASK_TIMEOUT_MS`]..[`MAX_ASK_TIMEOUT_MS`]。
    pub timeout_ms: Option<u64>,
    /// 直接改会话拉取节奏；`Some(0)` = 暂停。
    pub poll_interval_ms: Option<u64>,
    pub needs_reflection: bool,
}

impl ScriptOutput {
    /// 动作键列表（不含参数），供校验 / 摘要 / 展示复用。
    pub fn action_keys(&self) -> Vec<String> {
        self.actions
            .iter()
            .map(|action| action.action_key.clone())
            .collect()
    }

    fn from_value(value: Value) -> Result<Self, ScriptError> {
        let Value::Object(map) = value else {
            return Err(ScriptError::Contract(
                "decide 必须返回 map（route / actions 等字段）".into(),
            ));
        };
        let route = ScriptRoute::parse(string_field(&map, "route").unwrap_or_default().as_str())?;
        let actions = parse_script_actions(&map)?;
        if route == ScriptRoute::Act && actions.is_empty() {
            return Err(ScriptError::Contract(
                "route=act 时必须返回非空 actions".into(),
            ));
        }
        let confidence = map
            .get("confidence")
            .and_then(Value::as_f64)
            .map(|value| value.clamp(0.0, 1.0) as f32);
        let poll_interval_ms = map
            .get("poll_interval_ms")
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .map(|value| value as u64);
        let strategy_stuck = matches!(
            string_field(&map, "brain_reason")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "strategy" | "stuck" | "strategy_stuck"
        );
        // `ask` 是唯一请求字段；`hint` 是它的历史名字，保留兼容但不新写。
        let ask = string_field(&map, "ask")
            .filter(|value| !value.trim().is_empty())
            .or_else(|| string_field(&map, "hint"))
            .unwrap_or_default();
        // 超时按脚本意愿钳制：低于下限的请求多半作废，高于硬顶不如让大脑改脚本。
        let timeout_ms = map
            .get("timeout_ms")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .map(|value| (value as u64).clamp(MIN_ASK_TIMEOUT_MS, MAX_ASK_TIMEOUT_MS));
        let mut output = Self {
            route,
            actions,
            reason: string_field(&map, "reason").unwrap_or_default(),
            ask,
            options: string_array(&map, "options"),
            confidence,
            strategy_stuck,
            scene: string_field(&map, "scene").unwrap_or_default(),
            timeout_ms,
            poll_interval_ms,
            needs_reflection: map
                .get("needs_reflection")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        output.options.retain(|key| !key.trim().is_empty());
        Ok(output)
    }
}

/// 编译后的脚本。`source` 保留原文用于 build/相等性；`ast` 跨帧复用。
#[derive(Clone)]
pub struct ScriptProgram {
    source: String,
    ast: AST,
    /// 编译期解析过的共享片段模块；运行期必须重新注册，否则 `ns::fn()` 找不到。
    shared: Vec<SharedModule>,
}

impl std::fmt::Debug for ScriptProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptProgram")
            .field("source_chars", &self.source.chars().count())
            .finish()
    }
}

impl PartialEq for ScriptProgram {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl ScriptProgram {
    /// 编译脚本；语法错误直接返回，由加载侧拒绝替换产物（保留上一版）。
    pub fn compile(source: &str) -> Result<Self, ScriptError> {
        Self::compile_with_shared(source, &[])
    }

    /// 带共享片段编译：片段先在引擎上注册为静态模块，脚本可写 `ns::fn(...)`。
    ///
    /// ⚠️ 注册 ≠ 编译期解析：rhai 不在编译期检查命名空间，引用未注册 / 已停用的
    /// 片段能编译通过，运行期才报 `Module not found`（见 `unknown_namespace_fails_at_runtime`）。
    /// 运行期 [`Self::call_json`] 会重新注册同一批模块，两侧必须一致。
    pub fn compile_with_shared(source: &str, shared: &[SharedModule]) -> Result<Self, ScriptError> {
        let mut engine = base_engine();
        register_shared(&mut engine, shared);
        let ast = engine
            .compile(source)
            .map_err(|e| ScriptError::Compile(e.to_string()))?;
        Ok(Self {
            source: source.to_string(),
            ast,
            shared: shared.to_vec(),
        })
    }

    /// 执行一次 `decide(input)`。
    ///
    /// 脚本同步执行，不跨 await；`memory` 由调用方按会话注入。
    pub fn run(
        &self,
        input: Value,
        memory: Arc<Mutex<ScriptMemory>>,
    ) -> Result<ScriptOutput, ScriptError> {
        let value = self.call_json("decide", input, memory)?;
        if value.is_null() {
            return Err(ScriptError::Contract(
                "decide 返回空值，必须返回包含 route/actions 的 map".into(),
            ));
        }
        ScriptOutput::from_value(value)
    }

    /// 通用脚本调用：用于策略引擎等「不是 decide」的场景。
    ///
    /// 输入输出都是 JSON 值；宿主函数（mem_* / note）同样可用。
    pub fn call_json(
        &self,
        function: &str,
        input: Value,
        memory: Arc<Mutex<ScriptMemory>>,
    ) -> Result<Value, ScriptError> {
        let mut engine = base_engine();
        register_shared(&mut engine, &self.shared);
        register_host_fns(&mut engine, memory);
        let mut scope = Scope::new();
        let result = engine
            .call_fn::<Dynamic>(&mut scope, &self.ast, function, (value_to_dynamic(&input),))
            .map_err(|e| ScriptError::Runtime(e.to_string()))?;
        Ok(dynamic_to_value(&result))
    }
}

/// 沙箱引擎：只保留纯计算能力。
fn base_engine() -> Engine {
    let mut engine = Engine::new();
    // 资源上限：操作数、递归、深度、容器大小。
    engine.set_max_operations(MAX_OPERATIONS);
    engine.set_max_call_levels(MAX_CALL_LEVELS);
    engine.set_max_expr_depths(MAX_EXPR_DEPTH, MAX_FUNCTION_EXPR_DEPTH);
    engine.set_max_string_size(MAX_STRING_SIZE);
    engine.set_max_array_size(MAX_ARRAY_SIZE);
    engine.set_max_map_size(MAX_MAP_SIZE);
    // 关闭输出与危险符号：脚本不能打印、求值、导入模块。
    engine.on_print(|_| {});
    engine.on_debug(|_, _, _| {});
    for symbol in ["eval", "import", "export", "print", "debug", "sleep"] {
        engine.disable_symbol(symbol);
    }
    engine
}

/// 把片段源码编译成可注册的静态模块。
///
/// 片段是**纯函数库**：编译 / 运行都在同一沙箱里，命名空间隔离，同名函数不冲突。
/// 编译只做语法检查——rhai 不在此解析命名空间，引用未注册的片段要等运行期才报错。
pub fn compile_module(source: &str) -> Result<Arc<Module>, ScriptError> {
    let engine = base_engine();
    let ast = engine
        .compile(source)
        .map_err(|e| ScriptError::Compile(e.to_string()))?;
    let module = Module::eval_ast_as_new(Scope::new(), &ast, &engine)
        .map_err(|e| ScriptError::Compile(e.to_string()))?;
    Ok(Arc::new(module))
}

/// 在引擎上注册共享片段模块；编译期与运行期必须调用同一份表。
fn register_shared(engine: &mut Engine, shared: &[SharedModule]) {
    for (name, module) in shared {
        engine.register_static_module(name.as_str(), Arc::clone(module));
    }
}

fn register_host_fns(engine: &mut Engine, memory: Arc<Mutex<ScriptMemory>>) {
    let mem = Arc::clone(&memory);
    engine.register_fn("mem_get", move |key: ImmutableString| -> Dynamic {
        let guard = mem.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(key.as_str())
            .map(value_to_dynamic)
            .unwrap_or(Dynamic::UNIT)
    });

    let mem = Arc::clone(&memory);
    engine.register_fn("mem_set", move |key: ImmutableString, value: Dynamic| {
        let mut guard = mem.lock().unwrap_or_else(|e| e.into_inner());
        guard.set(key.as_str(), dynamic_to_value(&value));
    });

    let mem = Arc::clone(&memory);
    engine.register_fn("mem_exists", move |key: ImmutableString| -> bool {
        mem.lock()
            .unwrap_or_else(|e| e.into_inner())
            .exists(key.as_str())
    });

    let mem = Arc::clone(&memory);
    engine.register_fn("mem_incr", move |key: ImmutableString, delta: i64| -> i64 {
        mem.lock()
            .unwrap_or_else(|e| e.into_inner())
            .incr(key.as_str(), delta)
    });

    let mem = Arc::clone(&memory);
    engine.register_fn(
        "mem_push_bounded",
        move |key: ImmutableString, value: Dynamic, max: i64| -> i64 {
            mem.lock().unwrap_or_else(|e| e.into_inner()).push_bounded(
                key.as_str(),
                dynamic_to_value(&value),
                max.clamp(1, MAX_ARRAY_SIZE as i64) as usize,
            ) as i64
        },
    );

    let mem = Arc::clone(&memory);
    engine.register_fn("mem_clear", move |key: ImmutableString| {
        mem.lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear(key.as_str());
    });

    let mem = Arc::clone(&memory);
    engine.register_fn("note", move |message: ImmutableString| {
        mem.lock().unwrap_or_else(|e| e.into_inner()).push_bounded(
            NOTES_KEY,
            Value::String(message.to_string()),
            MAX_NOTES,
        );
    });
}

// ==================== JSON <-> Rhai Dynamic ====================

fn value_to_dynamic(value: &Value) -> Dynamic {
    match value {
        Value::Null => Dynamic::UNIT,
        Value::Bool(value) => Dynamic::from_bool(*value),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Dynamic::from_int(value)
            } else if let Some(value) = number.as_f64() {
                Dynamic::from_float(value)
            } else {
                Dynamic::UNIT
            }
        }
        Value::String(value) => Dynamic::from(value.clone()),
        Value::Array(items) => {
            Dynamic::from_array(items.iter().map(value_to_dynamic).collect::<Array>())
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                out.insert(key.as_str().into(), value_to_dynamic(value));
            }
            Dynamic::from_map(out)
        }
    }
}

fn dynamic_to_value(value: &Dynamic) -> Value {
    if value.is_unit() {
        Value::Null
    } else if value.is_bool() {
        Value::Bool(value.as_bool().unwrap_or(false))
    } else if value.is_int() {
        value.as_int().map(Value::from).unwrap_or(Value::Null)
    } else if value.is_float() {
        value
            .as_float()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    } else if value.is_string() {
        value
            .clone()
            .into_string()
            .map(Value::String)
            .unwrap_or(Value::Null)
    } else if value.is_array() {
        let array = value.clone().cast::<Array>();
        Value::Array(array.iter().map(dynamic_to_value).collect())
    } else if value.is_map() {
        let map = value.clone().cast::<Map>();
        let mut out = serde_json::Map::new();
        for (key, item) in map.iter() {
            out.insert(key.to_string(), dynamic_to_value(item));
        }
        Value::Object(out)
    } else {
        Value::String(value.to_string())
    }
}

fn string_field(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

/// 解析动作组：`actions` 项支持动作键字符串或 `{ action, args }` 对象。
///
/// - 空字符串 / 空 action 跳过（保持原口径）；
/// - `args` 缺省 / null 等价于无参数；出现则必须是 JSON 对象；
/// - `actions` 为空时回退单值简写 `action: "key"`（不带 args）。
fn parse_script_actions(
    map: &serde_json::Map<String, Value>,
) -> Result<Vec<ScriptAction>, ScriptError> {
    let mut actions = Vec::new();
    match map.get("actions") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(text) => {
                        let key = text.trim();
                        if key.is_empty() {
                            continue;
                        }
                        actions.push(ScriptAction {
                            action_key: key.to_string(),
                            args: None,
                        });
                    }
                    Value::Object(entry) => {
                        let Some(Value::String(action)) = entry.get("action") else {
                            return Err(ScriptError::Contract(
                                "actions 对象项必须包含字符串字段 action".into(),
                            ));
                        };
                        let action = action.trim();
                        if action.is_empty() {
                            continue;
                        }
                        let args = match entry.get("args") {
                            None | Some(Value::Null) => None,
                            Some(Value::Object(args)) => Some(Value::Object(args.clone())),
                            Some(_) => {
                                return Err(ScriptError::Contract(format!(
                                    "动作 `{action}` 的 args 必须是 map 对象"
                                )));
                            }
                        };
                        actions.push(ScriptAction {
                            action_key: action.to_string(),
                            args,
                        });
                    }
                    _ => {
                        return Err(ScriptError::Contract(
                            "actions 项必须是动作键字符串或 { action, args } 对象".into(),
                        ));
                    }
                }
            }
        }
        Some(_) => {
            return Err(ScriptError::Contract("actions 必须是数组".into()));
        }
    }
    if actions.is_empty()
        && let Some(action) = string_field(map, "action")
    {
        actions.push(ScriptAction {
            action_key: action,
            args: None,
        });
    }
    Ok(actions)
}

fn string_array(map: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 记忆快照：脚本运行后进 trace，复盘能看到它当时记了什么。
pub fn memory_snapshot(memory: &Arc<Mutex<ScriptMemory>>) -> Value {
    memory.lock().unwrap_or_else(|e| e.into_inner()).snapshot()
}

/// 把脚本记忆回滚到快照（`decide` 同帧重放用）。
///
/// 重放时脚本会带着小脑结论再执行一遍，第一次执行写入的 `mem_*` 必须撤销，
/// 否则计数类状态（`mem_incr`）会被同一帧记两次。
pub fn restore_memory(memory: &Arc<Mutex<ScriptMemory>>, snapshot: &Value) {
    memory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .restore(snapshot);
}
