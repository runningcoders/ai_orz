//! 按游戏协议声明投影状态：把开放 JSON 转成「重点字段 + 语义」。
//!
//! ⚠️ 框架不认识任何游戏字段。字段路径与含义都在 `game.protocol.json` 的
//! `state` 段声明，这里只做三件事：按 `root_pointer` 找状态根、按 `path`
//! 取 JSON pointer、原样保留值类型并渲染成可读行。没有声明就返回空视图，
//! 由调用方退回原始载荷文本——不猜结构、不假定字段存在。
//!
//! 同一份投影同时供大脑介入时的现场说明与场景指纹使用，避免
//! 「框架看到铺平字段、脚本看到转义 JSON」的口径分裂。
//!
//! ## 指纹提取模板
//!
//! 协议 `state.fields` 就是提取模板：`volatile` 之外的声明字段按 key 排序
//! 拼成 `k=v|...`。[`state_fingerprint`] 把这套规则暴露成纯函数——**给一套
//! 规则（协议）和一个 JSON，直接输出指纹**，不依赖 SensorSignal，可在工具、
//! 脚本或引导阶段复用。哪些字段是关键、哪些每帧都在变，全由游戏协议声明。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::pkg::adapter::game::GameProtocol;

/// 单个声明字段进 Prompt 的 token 上限：声明字段是完整语义单元，但协议作者
/// 可能把整个棋盘 / 日志塞进来；单字段先兜底截断，防止一条字段撑爆上下文。
const MAX_PROJECTED_FIELD_TOKENS: usize = 512;

/// 指纹片段的最大字符数：长文本 / 容器按字符截断，避免指纹膨胀。
pub(crate) const FINGERPRINT_VALUE_CHARS: usize = 64;

/// 一次状态投影的产物。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectedState {
    /// 协议声明存在（即便取不到任何字段也为 true，供调用方区分「没声明」与「声明了但没命中」）
    pub declared: bool,
    /// 可读行：`- 标签(name): 值 — 语义`，按协议声明序
    pub lines: Vec<String>,
    /// 协议声明字段的原始值（键取 `name`）：旧事实出口保留，当前主要用下面的指纹子集
    pub facts: BTreeMap<String, Value>,
    /// 指纹模板：协议声明里**非易变**字段的子集。框架不按名字猜哪些字段
    /// 每帧变化，完全由 `GameStateField.volatile` 声明决定。
    pub fingerprint_facts: BTreeMap<String, Value>,
}

impl ProjectedState {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// 按 token 预算渲染声明字段：整行保留，超预算的行丢弃并明确标注数量。
    /// 小脑 state / 大脑介入现场都用它，避免协议里的大字段无限占上下文。
    pub fn render_within(&self, budget: usize) -> String {
        let mut out = String::new();
        let mut used = 0usize;
        let mut dropped = 0usize;
        for line in &self.lines {
            let cost = crate::pkg::tokens::estimate_tokens(line).saturating_add(1);
            if !out.is_empty() && used.saturating_add(cost) > budget {
                dropped += 1;
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
            used = used.saturating_add(cost);
        }
        if dropped > 0 {
            out.push_str(&format!("\n…另有 {dropped} 个声明字段未展示（超出预算）"));
        }
        out
    }

    /// 指纹模板输出：`k=v|k=v`，键排序保证同一态势逐字节稳定。
    /// 无声明 / 全部字段易变 ⇒ 空串，由调用方决定是否回退自己的口径。
    pub fn fingerprint(&self) -> String {
        self.fingerprint_facts
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    escape_fingerprint_part(key),
                    escape_fingerprint_part(&fingerprint_value(value))
                )
            })
            .collect::<Vec<_>>()
            .join("|")
    }
}

/// 指纹片段转义：值里可能出现 `|` / `=`，不转义会让 `a=x|b=y` 与 `a=x` + `b=y`
/// 产生同样的键，去重/重复判定会串场景。
pub(crate) fn escape_fingerprint_part(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('=', "\\=")
}

/// 协议配套的指纹提取器：给一套规则（`GameProtocol.state`）和一个 JSON，
/// 直接输出稳定指纹（`k=v|k=v`，不含 `signal.kind`——那是刺激类型，不是游戏态势）。
///
/// 无 `state` 声明 ⇒ 返回空串，调用方决定是否回退（反射运行时回退到通用标量摘要）。
pub fn state_fingerprint(payload: &Value, protocol: &GameProtocol) -> String {
    project_state(payload, Some(protocol)).fingerprint()
}

/// 协议投影：按声明取重点字段。
///
/// - `root_pointer` 未命中 ⇒ 视作无状态根，整条投影为空（不退回整个信封，
///   那会把 Shell 元数据当成游戏状态）；
/// - 字段路径未命中 / 值为 `null` ⇒ 跳过，不产出占位行；
/// - 字符串保持原文（不加引号），对象 / 数组用紧凑 JSON，数字与布尔原样；
/// - `volatile` 字段进 `facts` / `lines`，但**不进** `fingerprint_facts`。
pub fn project_state(payload: &Value, protocol: Option<&GameProtocol>) -> ProjectedState {
    let Some(spec) = protocol.and_then(|p| p.state.as_ref()) else {
        return ProjectedState::default();
    };
    let mut out = ProjectedState {
        declared: true,
        ..Default::default()
    };
    // root_pointer 指向的值可能是 JSON 文本（Shell 的 stdout 就是这种形状），
    // 按声明尝试解一层；不是 JSON 就按字符串原样用，不猜别的格式。
    let root_value = match spec.root_pointer.as_deref() {
        Some(pointer) => payload.pointer(pointer).cloned().unwrap_or(Value::Null),
        None => payload.clone(),
    };
    let parsed = match &root_value {
        Value::String(text) => serde_json::from_str::<Value>(text).ok(),
        _ => None,
    };
    let root = parsed.as_ref().unwrap_or(&root_value);
    if root.is_null() {
        return out;
    }
    for field in &spec.fields {
        if field.name.trim().is_empty() || !field.path.starts_with('/') {
            continue;
        }
        let Some(value) = root.pointer(&field.path) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let shown = render_value(value);
        let label = field.label.trim();
        let mut line = if label.is_empty() || label == field.name {
            format!("- {}: {shown}", field.name)
        } else {
            format!("- {label}({}): {shown}", field.name)
        };
        if !field.semantic.trim().is_empty() {
            line.push_str(" — ");
            line.push_str(field.semantic.trim());
        }
        out.lines.push(line);
        out.facts.insert(field.name.clone(), value.clone());
        if !field.volatile {
            out.fingerprint_facts
                .insert(field.name.clone(), value.clone());
        }
    }
    out
}

/// 值的可读形态：字符串原样，其余紧凑 JSON（数字 / 布尔即字面量）。
fn render_value(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    crate::pkg::tokens::truncate_to_tokens(&text, MAX_PROJECTED_FIELD_TOKENS, "…（字段过长已截断）")
}

/// 指纹片段：短标量原样，长文本 / 容器按字符截断。
pub(crate) fn fingerprint_value(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.chars().count() <= FINGERPRINT_VALUE_CHARS {
        text
    } else {
        format!(
            "{}…",
            text.chars()
                .take(FINGERPRINT_VALUE_CHARS)
                .collect::<String>()
        )
    }
}

#[cfg(test)]
#[path = "state_view_tests.rs"]
mod tests;
