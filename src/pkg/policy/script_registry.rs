//! 进程级策略脚本注册表：按名缓存编译后的 [`ScriptProgram`]。
//!
//! 策略脚本的唯一权威是策略配置中心（`policy_sets.kind='script'`）：
//! - 启动时由 system domain 的 `init_base_data` 从 DB 装载；
//! - 配置写入 / 停用后立即重新装载（改脚本即改行为）；
//! - 运行期引擎只按名取用，**不内置任何静态规则集兜底**。
//!
//! 注册表放在 `pkg` 而不是 `service`：引擎分布在 `pkg`（shell / 协作压力）
//! 与 `consumer`（门闩 / 路由）里，二者都只能依赖 pkg，不能反向依赖 service。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde_json::Value;

use crate::pkg::reflex::script::{ScriptError, ScriptMemory, ScriptProgram};

/// 全局脚本表（进程内唯一）。
fn table() -> &'static RwLock<HashMap<String, Arc<ScriptProgram>>> {
    static SCRIPTS: OnceLock<RwLock<HashMap<String, Arc<ScriptProgram>>>> = OnceLock::new();
    SCRIPTS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 安装（或覆盖）一条已编译脚本。
pub fn install(name: impl Into<String>, program: Arc<ScriptProgram>) {
    table()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(name.into(), program);
}

/// 编译并安装一条脚本源码；语法错误直接返回，不覆盖同名的上一版。
pub fn install_source(name: impl Into<String>, source: &str) -> Result<(), ScriptError> {
    let program = Arc::new(ScriptProgram::compile(source)?);
    install(name, program);
    Ok(())
}

/// 按名取已编译脚本（未装载返回 `None`）。
pub fn get(name: &str) -> Option<Arc<ScriptProgram>> {
    ensure_test_scripts();
    table()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned()
}

/// 整表替换：用于启动装载与配置变更后的全量重载。
///
/// 旧脚本全部丢弃 —— 停用的资产不能继续留在注册表里，否则「停用」不生效。
pub fn replace_all(programs: Vec<(String, Arc<ScriptProgram>)>) {
    let mut guard = table().write().unwrap_or_else(|e| e.into_inner());
    guard.clear();
    guard.extend(programs);
}

/// 批量编译并整表替换；返回编译失败的 `(name, error)`，由调用方记录告警。
pub fn replace_from_sources(
    sources: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let mut programs = Vec::new();
    let mut failures = Vec::new();
    for (name, source) in sources {
        match ScriptProgram::compile(&source) {
            Ok(program) => programs.push((name, Arc::new(program))),
            Err(e) => failures.push((name, e.to_string())),
        }
    }
    replace_all(programs);
    failures
}

/// 执行脚本的 `fn evaluate(input)`，输入输出都是 JSON。
///
/// 脚本未装载或运行出错都返回错误，由各引擎按自己的安全默认处理
/// （shell fail-closed 拒绝；其余放行并告警）。
pub fn evaluate(name: &str, input: Value) -> Result<Value, ScriptError> {
    let program = get(name).ok_or_else(|| {
        ScriptError::Contract(format!(
            "策略脚本 {name} 未装载（策略配置中心未 seed 或已停用）"
        ))
    })?;
    // 策略判断是纯函数，不跨轮保存记忆：每次给一份新的会话记忆。
    let memory = Arc::new(Mutex::new(ScriptMemory::new("policy")));
    program.call_json("evaluate", input, memory)
}

/// 单元测试专用：注册表未装载时补一份内置脚本。
///
/// 生产路径永远来自 DB（`init_base_data`），这里只在 `cfg(test)` 下生效，
/// 让引擎单测无需自建 DB 也能覆盖判定逻辑。集成测试走真实启动流程，
/// 不会命中这条分支。
///
/// ⚠️ 不要在单测里用 `replace_all` 清空全局表来模拟「脚本缺失」：本表是进程级
/// 共享状态，并行用例会互相干扰。缺失 / 非法输出由各引擎的纯翻译层直接覆盖
/// （见 `shell_policy_tests` 的 fail-closed 用例）。
#[cfg(test)]
fn ensure_test_scripts() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use crate::pkg::policy::builtin_scripts as bs;
        for (name, source) in [
            (bs::SHELL_POLICY_SCRIPT_NAME, bs::SHELL_POLICY_SCRIPT),
            (bs::WAKE_GATE_SCRIPT_NAME, bs::WAKE_GATE_SCRIPT),
            (bs::MESSAGE_ROUTE_SCRIPT_NAME, bs::MESSAGE_ROUTE_SCRIPT),
            (bs::COMPACTION_SCRIPT_NAME, bs::COMPACTION_SCRIPT),
            (
                bs::COLLABORATION_PRESSURE_SCRIPT_NAME,
                bs::COLLABORATION_PRESSURE_SCRIPT,
            ),
        ] {
            if let Err(e) = install_source(name, source) {
                panic!("内置策略脚本 {name} 编译失败：{e}");
            }
        }
    });
}

#[cfg(not(test))]
fn ensure_test_scripts() {}
