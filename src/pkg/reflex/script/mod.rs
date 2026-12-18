//! 反射决策脚本：脚本是「胶水层」，一面朝我们的固定协议，一面朝游戏。
//!
//! - 朝我们：**批量**输入由 [`build_input`] 生成，输出是 [`ScriptOutput`]；
//!   一拍里积压的全部帧一次性交给脚本，不做逐帧调用；
//! - 朝游戏：`signals[].payload` 原样交给脚本，怎么解析、取哪些字段由脚本自己决定；
//!   游戏输出格式在 `context.protocol.state` 里由 `game.protocol.json` 声明，
//!   脚本按声明取字段，不靠猜 `stdout` 这类信封结构；
//! - 运行时不再做协议投影 / 「取针」/ 帧数缓存，这些责任都转移到脚本与它的
//!   `mem_*` 工作记忆；批量帧本身就是最近一段态势，不必再攒历史帧；
//! - 决策逻辑只有脚本这一条路径，不再提供规则集退化原语。

pub mod engine;
pub mod memory;

pub use engine::{
    DEFAULT_ASK_TIMEOUT_MS, MAX_ASK_TIMEOUT_MS, MIN_ASK_TIMEOUT_MS, ScriptAction, ScriptError,
    ScriptOutput, ScriptProgram, ScriptRoute, SharedModule, compile_module, memory_snapshot,
    restore_memory,
};
pub use memory::{ScriptMemory, clear_session, memory_handle};

use serde_json::{Value, json};

use crate::models::reflex_artifact::ReflexArtifact;
use crate::pkg::reflex::signal::SensorSignal;

/// 组装脚本的**批量**输入。
///
/// ⚠️ `payload` 不解析、不投影、不截断：这是脚本与游戏之间的数据，框架只在外面
/// 套一层信封，绝不替脚本认字段。字段路径与语义由 `game.protocol.json` 的 `state`
/// 段声明，随 `context.protocol.state` 一起给脚本，方便按约定解析。
///
/// `signals` 按到达顺序（旧→新）整批给脚本，一拍只调用一次 `decide`；
/// `signal` 是最新一帧的便捷别名（等价于 `signals[-1]`），不是逐帧入口。
///
/// `brain` 是小脑的回答：首轮为 `Null`，脚本据此决定「要不要问」；重放时带上
/// `#{ pick, confidence, note }`，脚本据此走「拿到结论」的分支。
/// 重放针对**同一批帧**，不是只重放最新一帧。
pub fn build_input(
    signals: &[SensorSignal],
    artifact: &ReflexArtifact,
    session_id: &str,
    round: usize,
    brain: Option<&Value>,
) -> Value {
    let frames: Vec<Value> = signals
        .iter()
        .map(|signal| {
            json!({
                "source": signal.source,
                "kind": signal.kind,
                "at_ms": signal.at_ms,
                "payload": signal.payload,
            })
        })
        .collect();
    let newest = frames.last().cloned().unwrap_or(Value::Null);
    json!({
        "signals": frames,
        "signal": newest,
        "context": {
            "game_id": artifact.game_id,
            "game_name": artifact.game_name,
            "build": artifact.build,
            "round": round,
            "session_id": session_id,
            "protocol_actions": artifact.protocol_actions,
            "poll_interval_ms": artifact.poll.as_ref().map(|poll| poll.interval_ms),
            "batch_size": signals.len(),
            "protocol": protocol_contract(artifact),
            "match": &artifact.match_vars,
        },
        "actions": artifact.protocol_actions,
        "brain": brain.cloned().unwrap_or(Value::Null),
    })
}

/// 游戏协议里「脚本要参考的部分」：数据格式声明 + 动作批量提交约定。
///
/// 只暴露声明，不替脚本投影 payload：`root_pointer` / `fields[].path` 是相对
/// `payload` 的 JSON pointer，脚本自己决定怎么取；`volatile` 字段仍需进
/// `mem_*` 计数，但不该拿来做场景键。没有协议时给 `null`，脚本按原始载荷自行处理。
fn protocol_contract(artifact: &ReflexArtifact) -> Value {
    let Some(protocol) = artifact.protocol.as_ref() else {
        return Value::Null;
    };
    let state = protocol.state.as_ref().map(|state| {
        json!({
            "root_pointer": state.root_pointer,
            "fields": state.fields.iter().map(|field| json!({
                "name": field.name,
                "path": field.path,
                "label": field.label,
                "semantic": field.semantic,
                "volatile": field.volatile,
            })).collect::<Vec<_>>(),
        })
    });
    let batch = protocol.batch.as_ref().map(|batch| {
        json!({
            "tool": batch.tool,
            "op_template": batch.op_template,
            "separator": batch.separator,
            "max_actions": batch.max_actions,
        })
    });
    json!({
        "version": protocol.version,
        "state": state,
        "batch": batch,
    })
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
