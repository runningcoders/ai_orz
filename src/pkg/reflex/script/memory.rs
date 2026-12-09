//! 会话级脚本工作记忆：`mem_*` 宿主函数的唯一存储。
//!
//! 记忆按 `session_id` 隔离，避免两个 Agent / 两次进入 reflex 的脚本互相污染；
//! 产物 `build` 变化即整份清空——新策略不继承旧策略留下的计数 / 观察。
//!
//! ⚠️ 这里只保内存，不落盘：脚本要跨会话保存的东西应写回产物 / 技能，而不是记忆。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

/// 一次 reflex 会话的脚本记忆。
#[derive(Debug, Clone, Default)]
pub struct ScriptMemory {
    /// 记忆所属的产物 build；变化即清空。
    build: String,
    values: BTreeMap<String, Value>,
}

impl ScriptMemory {
    pub fn new(build: &str) -> Self {
        Self {
            build: build.to_string(),
            values: BTreeMap::new(),
        }
    }

    /// build 不一致时整份重置，保证「新策略从零开始」。
    pub fn reset_if_build(&mut self, build: &str) {
        if self.build != build {
            self.build = build.to_string();
            self.values.clear();
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.values.insert(key.to_string(), value);
    }

    pub fn exists(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    /// 数值自增；非数值按 0 起算。返回自增后的值。
    pub fn incr(&mut self, key: &str, delta: i64) -> i64 {
        let next = self
            .values
            .get(key)
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .saturating_add(delta);
        self.values.insert(key.to_string(), Value::from(next));
        next
    }

    /// 有界数组追加：`max <= 0` 视为 1；超过上限时丢弃最旧的元素。
    /// 返回追加后数组长度。
    pub fn push_bounded(&mut self, key: &str, value: Value, max: usize) -> usize {
        let max = max.max(1);
        let entry = self
            .values
            .entry(key.to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !entry.is_array() {
            *entry = Value::Array(vec![entry.clone()]);
        }
        let Some(items) = entry.as_array_mut() else {
            return 0;
        };
        items.push(value);
        if items.len() > max {
            let overflow = items.len() - max;
            items.drain(0..overflow);
        }
        items.len()
    }

    pub fn clear(&mut self, key: &str) {
        self.values.remove(key);
    }

    /// 记忆快照（进 trace，供复盘回答「脚本当时凭什么这么判」）。
    pub fn snapshot(&self) -> Value {
        serde_json::to_value(&self.values).unwrap_or(Value::Null)
    }

    /// 回滚到快照：`decide` 同帧重放前用它撤销第一次执行留下的副作用。
    ///
    /// 只认对象形态（[`Self::snapshot`] 的产物）；其它形态按**空记忆**处理——
    /// 宁可少状态，也不要把脏形态灌进脚本。
    pub fn restore(&mut self, snapshot: &Value) {
        self.values = snapshot
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default();
    }
}

type SessionMemories = Mutex<BTreeMap<String, Arc<Mutex<ScriptMemory>>>>;

fn store() -> &'static SessionMemories {
    static STORE: OnceLock<SessionMemories> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 取会话记忆句柄；build 变化时先重置。
///
/// 句柄在脚本运行期间被宿主函数反复加锁——每次只做一次很小的 map 读写，
/// 不跨脚本调用持有锁，避免脚本内长时间占用。
pub fn memory_handle(session_id: &str, build: &str) -> Arc<Mutex<ScriptMemory>> {
    let mut sessions = store().lock().unwrap_or_else(|e| e.into_inner());
    let entry = sessions
        .entry(session_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(ScriptMemory::new(build))));
    entry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset_if_build(build);
    Arc::clone(entry)
}

/// 会话结束时清掉记忆，避免按会话累积。
pub fn clear_session(session_id: &str) {
    store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_change_resets_memory() {
        let mut memory = ScriptMemory::new("b1");
        memory.incr("n", 1);
        memory.reset_if_build("b1");
        assert_eq!(memory.get("n").and_then(Value::as_i64), Some(1));
        memory.reset_if_build("b2");
        assert!(memory.get("n").is_none());
    }

    #[test]
    fn push_bounded_drops_oldest_and_keeps_array_shape() {
        let mut memory = ScriptMemory::new("b1");
        memory.push_bounded("log", Value::from(1), 2);
        memory.push_bounded("log", Value::from(2), 2);
        memory.push_bounded("log", Value::from(3), 2);
        assert_eq!(memory.get("log"), Some(&serde_json::json!([2, 3])));
    }

    #[test]
    fn incr_non_numeric_starts_from_zero() {
        let mut memory = ScriptMemory::new("b1");
        memory.set("n", Value::String("x".into()));
        assert_eq!(memory.incr("n", 2), 2);
    }
}
