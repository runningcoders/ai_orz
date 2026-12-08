//! 反射会话内的「场景指纹」：供大脑介入去重与场景驻留计数共用。
//!
//! ⚠️ 为什么不用 `signal.kind` 当场景键：`kind` 在一个会话内通常恒定（如 `frame`），
//! 单靠它无法区分「同一类刺激下的不同态势」。结算画面连续几十帧 kind 不变但画面
//! 也没变——这种重复正是要拦的；而玩家位置/棋盘字符阵列变了才算新场景。
//!
//! 指纹 = `kind` + **态势摘要**：
//! - 有游戏协议声明时，摘要 = 协议提取模板（`state.fields` 中非 `volatile`
//!   的字段，键排序拼 `k=v|...`）；框架不猜哪些字段代表态势，也不按名字猜
//!   哪些字段每帧变化——全由游戏协议声明。声明存在但没命中字段时摘要为空，
//!   **不回退通用扫描**（否则同一局里口径会随命中情况漂移）。
//! - 没有声明时，退回 payload 的通用标量摘要：只收 bool / 数字 / 短字符串，
//!   排除易变键（帧号/时间戳/序号/at_ms 等），长文本/图像不进摘要；
//!   ⚠️ 不再尝试解 `stdout`——那是 Shell 信封的结构假定，协议层没声明就不猜。
//!
//! 只做判定，不落盘、不解释业务语义；与 `signal_facts` / 小脑 state 共用同一份
//! 协议投影，避免「规则集看到的态势」「小脑看到的态势」「去重比较的态势」三套口径。

use std::collections::BTreeMap;

use serde_json::Value;

use super::signal::SensorSignal;
use super::state_view::{FINGERPRINT_VALUE_CHARS, ProjectedState};

/// 单个指纹最多纳入的标量键数，防止 payload 字段过多导致指纹膨胀。
const MAX_SCALARS: usize = 32;

/// 这些键每帧都在变（计数器/时钟/序号），不参与态势比较。
/// 按 `_` 分词后**整词**匹配：`frame` / `tick_ms` / `step_no` 命中，
/// `grid` 不被 `id` 的后缀误伤，`discount` 也不被 `count` 误伤。
const VOLATILE_KEYS: &[&str] = &[
    "frame",
    "tick",
    "seq",
    "sequence",
    "at",
    "ms",
    "timestamp",
    "time",
    "elapsed",
    "duration",
    "step",
    "round",
    "turn",
    "counter",
    "count",
    "uptime",
    "clock",
    "id",
];

/// 无协议声明时的通用扫描跳过这些键（工具信封元数据，不代表态势）。
const SKIP_KEYS: &[&str] = &["stdout", "stderr", "exit_code"];

fn is_volatile(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if SKIP_KEYS.contains(&lower.as_str()) {
        return true;
    }
    lower.split('_').any(|token| VOLATILE_KEYS.contains(&token))
}

/// 递归收集标量。对象键用 `.` 连接，数组只收标量元素（键带 `[i]`），
/// 长文本/二进制/深层对象跳过，避免指纹被非态势内容污染。
fn collect_scalars(value: &Value, prefix: &str, out: &mut BTreeMap<String, String>) {
    if out.len() >= MAX_SCALARS {
        return;
    }
    match value {
        Value::Bool(b) => {
            out.insert(prefix.to_string(), b.to_string());
        }
        Value::Number(n) => {
            out.insert(prefix.to_string(), n.to_string());
        }
        Value::String(text) => {
            // 图像 data URL / 长 base64 / 长文本都不适合进指纹。
            if !text.starts_with("data:") && text.len() <= FINGERPRINT_VALUE_CHARS {
                out.insert(prefix.to_string(), text.clone());
            }
        }
        Value::Object(map) => {
            for (key, child) in map {
                if is_volatile(key) {
                    continue;
                }
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                collect_scalars(child, &path, out);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                if out.len() >= MAX_SCALARS {
                    break;
                }
                collect_scalars(item, &format!("{prefix}[{i}]"), out);
            }
        }
        Value::Null => {}
    }
}

/// 计算一条刺激的态势指纹：`<kind>|<k=v>|<k=v>...`。
///
/// 有协议投影时**只按提取模板**算（未声明的噪声、声明为 volatile 的计数器
/// 一律不进指纹）；没有声明时退回通用标量扫描，保持无协议游戏的既有行为。
pub fn scene_fingerprint(signal: &SensorSignal) -> String {
    scene_fingerprint_with(signal, None)
}

/// 按协议投影算指纹：声明字段即场景语义，同态势必得同一串。
///
/// ⚠️ 声明存在即走协议口径——即便本次一个字段都没命中也**不回退**通用扫描；
/// 否则协议配错 / 加载画面字段为空时，指纹会从「协议模板」跳到「通用摘要」，
/// 同一场景在相邻帧被判成两个场景，去重计数被悄悄清零。
pub fn scene_fingerprint_with(signal: &SensorSignal, projected: Option<&ProjectedState>) -> String {
    if let Some(view) = projected
        && view.declared
    {
        let template = view.fingerprint();
        return if template.is_empty() {
            signal.kind.clone()
        } else {
            format!(
                "{}|{}",
                crate::pkg::reflex::state_view::escape_fingerprint_part(&signal.kind),
                template
            )
        };
    }
    scene_fingerprint_scalars(signal)
}

fn scene_fingerprint_scalars(signal: &SensorSignal) -> String {
    let mut scalars = BTreeMap::new();
    collect_scalars(&signal.payload, "", &mut scalars);
    // ⚠️ 不在这里解 stdout：它是工具信封的结构假定。要解析就在游戏协议的
    // state.root_pointer 声明 "/stdout"，由 project_state 按声明取。
    let mut fp = crate::pkg::reflex::state_view::escape_fingerprint_part(&signal.kind);
    for (key, value) in scalars {
        fp.push('|');
        fp.push_str(&crate::pkg::reflex::state_view::escape_fingerprint_part(
            &key,
        ));
        fp.push('=');
        fp.push_str(&crate::pkg::reflex::state_view::escape_fingerprint_part(
            &value,
        ));
    }
    fp
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
