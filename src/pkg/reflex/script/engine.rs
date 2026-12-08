//! Rhai 动态决策脚本：编译、沙箱、宿主函数与输出解析。
//!
//! 契约（朝向我们的这一面，由本文件固定）：
//!
//! ```text
//! fn decide(input) -> Map
//! input = {
//!   signal:  { source, kind, at_ms, payload },   // payload 是游戏原始输出，运行时不解析
//!   context: { game_id, game_name, build, round, session_id, protocol_actions },
//!   actions: [ ...协议声明的动作键... ],
//! }
//! output = {
//!   route: "act" | "cerebellum" | "brain" | "wait",  // 缺省 act
//!   actions: ["game_action_move.up"],
//!   action:  "game_action_wait",       // actions 的单值简写
//!   reason:  "...",                    // 进 trace
//!   hint:    "...",                    // route=cerebellum 时给小脑的关键信息
//!   options: ["..."],                  // route=cerebellum 的候选；缺省用协议动作全集
//!   confidence: 0.8,
//!   brain_reason: "flow" | "strategy",
//!   scene: "...",                      // route=brain 的去重场景
//!   poll_interval_ms: 150,             // 直接改会话拉取节奏（0 = 暂停）
//!   needs_reflection: false,
//! }
//! ```
//!
//! 朝向游戏的那一面由脚本自己维护：payload 长什么样、取哪些字段、怎么判，
//! 统统在脚本里；框架只负责把原始输入递进去、把结构化输出拿回来。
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
const MAX_STRING_SIZE: usize = 256 * 1024;
const MAX_ARRAY_SIZE: usize = 4_096;
const MAX_MAP_SIZE: usize = 512;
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

/// 决策去向：脚本通过 `route` 决定这一帧交给谁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptRoute {
    /// 直接下发动作组（快通道）。
    Act,
    /// 请小脑在脚本给的候选里裁决。
    Cerebellum,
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
            Self::Brain => "brain",
            Self::Wait => "wait",
        }
    }

    fn parse(raw: &str) -> Result<Self, ScriptError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "act" | "action" => Ok(Self::Act),
            "cerebellum" | "ask_cerebellum" | "small_brain" => Ok(Self::Cerebellum),
            "brain" | "ask_brain" => Ok(Self::Brain),
            "wait" | "none" | "noop" => Ok(Self::Wait),
            other => Err(ScriptError::Contract(format!(
                "未知 route `{other}`（只支持 act / cerebellum / brain / wait）"
            ))),
        }
    }
}

/// 脚本输出的结构化决策。
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptOutput {
    pub route: ScriptRoute,
    /// 动作组；`route=act` 时必填。
    pub actions: Vec<String>,
    pub reason: String,
    /// `route=cerebellum` 时给小脑的关键信息（脚本自己解析出来的）。
    pub hint: String,
    /// `route=cerebellum` 的候选动作键；空 = 用协议动作全集。
    pub options: Vec<String>,
    pub confidence: Option<f32>,
    /// `route=brain` 的理由：true = 策略失效，false = 流程操作。
    pub strategy_stuck: bool,
    /// `route=brain` 的去重场景；空 = 由宿主按刺激类型兜底。
    pub scene: String,
    /// 直接改会话拉取节奏；`Some(0)` = 暂停。
    pub poll_interval_ms: Option<u64>,
    pub needs_reflection: bool,
}

impl ScriptOutput {
    fn from_value(value: Value) -> Result<Self, ScriptError> {
        let Value::Object(map) = value else {
            return Err(ScriptError::Contract(
                "decide 必须返回 map（route / actions 等字段）".into(),
            ));
        };
        let route = ScriptRoute::parse(string_field(&map, "route").unwrap_or_default().as_str())?;
        let mut actions = string_array(&map, "actions");
        if actions.is_empty()
            && let Some(action) = string_field(&map, "action")
        {
            actions.push(action);
        }
        actions.retain(|action| !action.trim().is_empty());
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
        let mut output = Self {
            route,
            actions,
            reason: string_field(&map, "reason").unwrap_or_default(),
            hint: string_field(&map, "hint").unwrap_or_default(),
            options: string_array(&map, "options"),
            confidence,
            strategy_stuck,
            scene: string_field(&map, "scene").unwrap_or_default(),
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
