//! 反射决策脚本：脚本是「胶水层」，一面朝我们的固定协议，一面朝游戏。
//!
//! - 朝我们：输入是 [`build_input`] 生成的固定形状，输出是 [`ScriptOutput`]；
//! - 朝游戏：`signal.payload` 原样交给脚本，怎么解析、取哪些字段由脚本自己决定；
//! - 运行时不再做协议投影 / 「取针」/ 帧数缓存，这些责任都转移到脚本与它的
//!   `mem_*` 工作记忆；
//! - 决策逻辑只有脚本这一条路径，不再提供规则集退化原语。

pub mod engine;
pub mod memory;

pub use engine::{
    DEFAULT_ASK_TIMEOUT_MS, MAX_ASK_TIMEOUT_MS, MIN_ASK_TIMEOUT_MS, ScriptError, ScriptOutput,
    ScriptProgram, ScriptRoute, SharedModule, compile_module, memory_snapshot, restore_memory,
};
pub use memory::{ScriptMemory, clear_session, memory_handle};

use serde_json::{Value, json};

use crate::models::reflex_artifact::ReflexArtifact;
use crate::pkg::reflex::signal::SensorSignal;

/// 组装脚本输入。
///
/// ⚠️ `payload` 不解析、不投影、不截断：这是脚本与游戏之间的数据，
/// 框架只在外面套一层信封，绝不替脚本认字段。
///
/// `brain` 是小脑的回答：首轮为 `Null`，脚本据此决定「要不要问」；重放时带上
/// `#{ pick, confidence, note }`，脚本据此走「拿到结论」的分支。
pub fn build_input(
    signal: &SensorSignal,
    artifact: &ReflexArtifact,
    session_id: &str,
    round: usize,
    brain: Option<&Value>,
) -> Value {
    json!({
        "signal": {
            "source": signal.source,
            "kind": signal.kind,
            "at_ms": signal.at_ms,
            "payload": signal.payload,
        },
        "context": {
            "game_id": artifact.game_id,
            "game_name": artifact.game_name,
            "build": artifact.build,
            "round": round,
            "session_id": session_id,
            "protocol_actions": artifact.protocol_actions,
            "poll_interval_ms": artifact.poll.as_ref().map(|poll| poll.interval_ms),
        },
        "actions": artifact.protocol_actions,
        "brain": brain.cloned().unwrap_or(Value::Null),
    })
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
