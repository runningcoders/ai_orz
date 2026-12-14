//! 工具壳（Tool Shell）+ 子命令（action）公共契约
//!
//! 把一个下游的一组接口收敛为「一个 LLM function + 壳内一组子命令」，降低出站
//! tools 数组的描述符数量。壳对模型暴露的参数固定为两字段 `{action, arguments}`。
//!
//! # 硬约束：子命令参数不得摊成 oneOf
//!
//! `oneOf` / 可折叠 `anyOf` 会被 [`crate::llm_schema::to_llm_schema`] 压平，实测该形状
//! 让模型把枚举值写成裸标识符（证据见 `llm_schema` 模块头）。因此子命令的参数约束
//! 一律写在 `action` 字段的 description（逐子命令一行摘要）里，`arguments` 保持宽松
//! object，真实校验由运行时按被选中子命令自己的 schema 执行。
//!
//! 本模块是前后端共享单点：前端做 schema 预览、后端写入口派生 `parameters_schema`、
//! 运行时解析分派，三处都走这里，禁止各自复刻一套。

use serde_json::{Map, Value, json};

/// 壳参数：子命令名
pub const ACTION_KEY: &str = "action";
/// 壳参数：子命令参数载体
pub const ARGUMENTS_KEY: &str = "arguments";
/// 系统保留子命令：协议填入的基础指令，用于按需查看子命令完整参数
///
/// 业务子命令不得占用该名字（校验期直接拒绝，让业务侧改名）。它不落库在
/// `actions[]` 里，而是由壳在分派前拦截并现场渲染——所以不计入子命令数量。
pub const HELP_ACTION: &str = "help";
/// `help` 目录单次返回的子命令上限（避免 help 自己变成巨大的 token 消耗）
pub const HELP_DIRECTORY_LIMIT: usize = 50;
/// 子命令名最大长度（进入 enum 与错误提示，保持可读）
pub const ACTION_NAME_MAX_LEN: usize = 64;
/// 单个子命令摘要的最大字符数（description 预算，超出截断）
pub const ACTION_DIGEST_MAX_CHARS: usize = 200;

/// 子命令元信息视图（协议无关，供 schema 组装与摘要渲染）
#[derive(Debug, Clone, Copy)]
pub struct ShellActionSpec<'a> {
    /// 子命令名
    pub name: &'a str,
    /// 子命令用途说明
    pub description: &'a str,
    /// 子命令自己的参数 schema（None = 无参）
    pub parameters_schema: Option<&'a Value>,
}

/// 校验单个子命令名：非空、长度上限、`[A-Za-z0-9_-]` 字符集
pub fn validate_action_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("子命令名不能为空".to_string());
    }
    if trimmed.len() > ACTION_NAME_MAX_LEN {
        return Err(format!(
            "子命令名 {} 超过 {} 个字符",
            trimmed, ACTION_NAME_MAX_LEN
        ));
    }
    if trimmed.eq_ignore_ascii_case(HELP_ACTION) {
        return Err(format!(
            "{} 是系统保留子命令，请为业务子命令改名",
            HELP_ACTION
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "子命令名 {} 只允许字母、数字、下划线和短横线",
            trimmed
        ));
    }
    Ok(())
}

/// 远端工具名 → 可用的本地子命令名建议（同步冲突弹窗的预填值）
///
/// 只保证「单独看合法」：非法字符替换为 `_`、无字母数字时兜底 `action`、
/// 与系统保留 [`HELP_ACTION`] 同名（大小写不敏感）时追加 `_tool`、超长截断到
/// [`ACTION_NAME_MAX_LEN`]。组内唯一由调用方结合已用名去重（本函数不接收全量上下文）。
pub fn suggest_action_alias(remote: &str) -> String {
    let sanitized: String = remote
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // 远端名可能是 `evernote.search` 这类带点的写法，也可能是纯符号：前者留形，
    // 后者退化成可读的兜底名（`_` / `__` 本身合法但没有语义）
    let base = if sanitized.chars().any(|c| c.is_ascii_alphanumeric()) {
        sanitized
    } else {
        "action".to_string()
    };
    let base = if base.eq_ignore_ascii_case(HELP_ACTION) {
        format!("{}_tool", base)
    } else {
        base
    };
    base.chars().take(ACTION_NAME_MAX_LEN).collect()
}

/// 校验整组子命令：非空、逐个命名合法、组内唯一、各自 schema 合法
pub fn validate_action_specs(specs: &[ShellActionSpec<'_>]) -> Result<(), String> {
    if specs.is_empty() {
        return Err("工具至少需要一个子命令".to_string());
    }

    let mut seen: Vec<&str> = Vec::with_capacity(specs.len());
    for spec in specs {
        validate_action_name(spec.name)?;
        let name = spec.name.trim();
        if seen.contains(&name) {
            return Err(format!("子命令名 {} 重复", name));
        }
        seen.push(name);
        if let Some(schema) = spec.parameters_schema {
            crate::models::validate_tool_parameters_schema(schema)?;
        }
    }

    Ok(())
}

/// 组装壳的 LLM 可见参数 schema：`{action: enum, arguments: object}`
///
/// 逐子命令的参数摘要写进 `action.description`，不展开成 oneOf。
pub fn compose_shell_schema(specs: &[ShellActionSpec<'_>]) -> Value {
    // 业务子命令在前，系统 `help` 固定追加在末尾（不落库、不计入子命令数）
    let mut names: Vec<&str> = specs.iter().map(|spec| spec.name.trim()).collect();
    names.push(HELP_ACTION);
    let mut action_schema = Map::new();
    action_schema.insert("type".to_string(), json!("string"));
    action_schema.insert("description".to_string(), json!(action_digest(specs)));
    action_schema.insert("enum".to_string(), json!(names));

    json!({
        "type": "object",
        "properties": {
            ACTION_KEY: Value::Object(action_schema),
            ARGUMENTS_KEY: {
                "type": "object",
                "description": "子命令参数；字段与必填见 action 说明中对应子命令，无参子命令可省略该字段"
            }
        },
        "required": [ACTION_KEY]
    })
}

/// 子命令摘要（进 `action.description`）：每个子命令一行，含参数清单
pub fn action_digest(specs: &[ShellActionSpec<'_>]) -> String {
    let mut lines = vec!["子命令取值：".to_string()];
    for spec in specs {
        let description = spec.description.trim();
        let mut line = if description.is_empty() {
            format!("- {}", spec.name.trim())
        } else {
            format!("- {} — {}", spec.name.trim(), description)
        };
        let params = action_parameter_summary(spec.parameters_schema);
        if !params.is_empty() {
            line.push_str(&format!("；参数：{}", params));
        }
        lines.push(truncate_chars(&line, ACTION_DIGEST_MAX_CHARS));
    }
    // 系统基础指令：摘要里必须出现，模型才知道可以按需追问完整参数
    lines.push(format!(
        "- {} — 查看子命令完整参数（arguments.{} 指定子命令；不传返回子命令目录）",
        HELP_ACTION, ACTION_KEY
    ));
    lines.join("\n")
}

/// 单个子命令的参数摘要：`city(string,必填), days(number)`
pub fn action_parameter_summary(schema: Option<&Value>) -> String {
    let Some(Value::Object(properties)) = schema.and_then(|schema| schema.get("properties")) else {
        return String::new();
    };

    let required: Vec<&str> = schema
        .and_then(|schema| schema.get("required"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut parts = Vec::with_capacity(properties.len());
    for (name, property) in properties {
        let type_name = property
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| {
                property
                    .get("type")
                    .and_then(Value::as_array)
                    .and_then(|t| t.iter().filter_map(Value::as_str).find(|v| *v != "null"))
            })
            .unwrap_or("any");
        if required.contains(&name.as_str()) {
            parts.push(format!("{}({type_name},必填)", name));
        } else {
            parts.push(format!("{}({type_name})", name));
        }
    }

    const MAX_SUMMARY_PARAMS: usize = 6;
    if parts.len() > MAX_SUMMARY_PARAMS {
        let extra = parts.len() - MAX_SUMMARY_PARAMS;
        parts.truncate(MAX_SUMMARY_PARAMS);
        parts.push(format!("…另 {} 个", extra));
    }
    parts.join(", ")
}

/// 解析壳调用参数：`{action, arguments}` → `(子命令名, arguments 对象)`
///
/// `arguments` 缺省/为 null 时退化为空对象（无参子命令），非对象直接拒绝。
pub fn parse_shell_args(args: &Value) -> Result<(String, Value), String> {
    let Some(object) = args.as_object() else {
        return Err("工具参数必须是 JSON 对象".to_string());
    };

    let action = object
        .get(ACTION_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("缺少必填参数 {}", ACTION_KEY))?
        .to_string();

    // 模型把子命令参数平铺在顶层时不能静默按无参执行：那会得到「调用成功但参数丢光」
    // 的假成功，对有副作用的子命令比直接报错危险得多。`internal_intent` 是出站注入的
    // 调用附注，不属于业务参数，放行。
    let unexpected: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| {
            *key != ACTION_KEY
                && *key != ARGUMENTS_KEY
                && *key != crate::llm_schema::CALL_INTENT_KEY
        })
        .collect();
    if !unexpected.is_empty() {
        return Err(format!(
            "参数必须放在 {} 内；未识别的顶层字段：{}",
            ARGUMENTS_KEY,
            unexpected.join(", ")
        ));
    }

    let arguments = match object.get(ARGUMENTS_KEY) {
        None | Some(Value::Null) => json!({}),
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(_) => return Err(format!("{} 必须是 JSON 对象", ARGUMENTS_KEY)),
    };

    Ok((action, arguments))
}

/// 工具级描述里的壳引导：简单调用直接成功，复杂参数先查 `help`
///
/// 每个子命令的一行摘要在 `action` 参数的 description 里；这里只放一句结构性说明
/// 与子命令数量，避免与参数描述重复占 token。
pub fn shell_usage_guidance(action_count: usize) -> String {
    format!(
        "通过 action 选择子命令（共 {} 个）；参数简单时直接传 action + arguments，\
参数不确定或字段有嵌套时先调用 {{\"action\":\"{}\"}} 查看完整参数。",
        action_count, HELP_ACTION
    )
}

/// 未命中子命令的错误文案（带当前有效取值，等价于 CLI 的 `--help` 自纠路径）
pub fn unknown_action_message(action: &str, available: &[&str]) -> String {
    if available.is_empty() {
        return format!("工具尚未同步任何子命令，无法执行 {}", action);
    }
    format!(
        "未知子命令 {}；当前有效子命令：{}",
        action,
        available.join(", ")
    )
}

/// 渲染系统 `help` 子命令的返回值（协议无关，HTTP / MCP 共用）
///
/// - `target = None`：返回子命令目录（名称 + 一行说明 + 参数摘要），上限 [`HELP_DIRECTORY_LIMIT`]
/// - `target = Some(name)`：返回该子命令的完整参数 schema 与调用示例；不存在时给出有效取值
///
/// 只读、无副作用：不触发业务审批，也不需要凭据注入。
pub fn render_shell_help(
    specs: &[ShellActionSpec<'_>],
    target: Option<&str>,
) -> Result<Value, String> {
    if let Some(target) = target.map(str::trim).filter(|value| !value.is_empty()) {
        if target.eq_ignore_ascii_case(HELP_ACTION) {
            return Ok(json!({
                "action": HELP_ACTION,
                "description": format!(
                    "查看子命令完整参数；arguments.{} 指定子命令，不传返回目录",
                    ACTION_KEY
                ),
                "usage": {"action": HELP_ACTION, "arguments": {ACTION_KEY: "<子命令名>"}}
            }));
        }

        let spec = specs
            .iter()
            .find(|spec| spec.name.trim() == target)
            .ok_or_else(|| {
                let mut available: Vec<&str> = specs.iter().map(|spec| spec.name.trim()).collect();
                available.push(HELP_ACTION);
                unknown_action_message(target, &available)
            })?;

        let parameters = spec
            .parameters_schema
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        return Ok(json!({
            "action": spec.name.trim(),
            "description": spec.description.trim(),
            "parameters_schema": parameters,
            "usage": {"action": spec.name.trim(), "arguments": {}},
            "note": "arguments 的字段以 parameters_schema 为准"
        }));
    }

    let truncated = specs.len() > HELP_DIRECTORY_LIMIT;
    let mut actions: Vec<Value> = specs
        .iter()
        .take(HELP_DIRECTORY_LIMIT)
        .map(|spec| {
            json!({
                "action": spec.name.trim(),
                "description": spec.description.trim(),
                "parameters": action_parameter_summary(spec.parameters_schema),
            })
        })
        .collect();
    if truncated {
        actions.push(json!({
            "note": format!(
                "仅显示前 {} 个子命令；其余请用 help + arguments.{} 按名称查询",
                HELP_DIRECTORY_LIMIT, ACTION_KEY
            )
        }));
    }

    Ok(json!({
        "usage": {"action": HELP_ACTION, "arguments": {ACTION_KEY: "<子命令名>"}},
        "action_count": specs.len(),
        "actions": actions,
        "truncated": truncated,
    }))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
#[path = "tool_shell_tests.rs"]
mod tool_shell_tests;
