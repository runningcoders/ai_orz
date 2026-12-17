//! HTTP 工具子表单（由 `create_tool` 容器按协议渲染）
//!
//! 对齐后端 `HttpToolConfig` 结构：HTTP 配置（method/url/模板/超时/SSRF 白名单）、
//! 凭据需求动态列表（HttpTool scope：Header/Query binding）。
//! 跨协议共享字段（name/description/tags/参数 Schema）由容器持有，见 `ToolBasicsState`。
//!
//! 方法白名单委托 common 单点 `is_supported_http_method`（仅 GET/POST，与后端
//! `parse_supported_method` 共用）；headers/query 模板敏感名与后端
//! `validate_no_sensitive_template_keys` 同判（只能经凭据需求注入，D15）。

use dioxus::prelude::*;
use std::collections::BTreeMap;

use crate::components::create_tool::{ToolBasicsState, validate_basics};
use crate::components::credential_form::{
    available_enhancers, binding_name, enhancer_display, enhancer_from_value, enhancer_to_value,
    has_any_enhancer_support, injection_value_preview, kind_from_value, normalize_requirements,
    recommended_binding_name, validate_requirements_scoped,
};
use common::api::CreateToolRequest;
use common::enums::ToolProtocol;
use common::models::{
    CredentialBinding, CredentialKind, CredentialRequirement, CredentialRequirementScope,
    enhancer_supports,
};

/// HTTP 壳的单个子命令表单状态（全部为文本输入，提交时统一解析校验）
#[derive(Debug, Clone, PartialEq)]
pub struct HttpActionFormState {
    pub action: String,
    pub description: String,
    pub method: String,
    pub url: String,
    pub headers: String,
    pub query: String,
    pub body: String,
    pub parameters_schema: String,
    pub response_json_pointer: String,
}

impl Default for HttpActionFormState {
    fn default() -> Self {
        Self {
            action: String::new(),
            description: String::new(),
            method: "GET".to_string(),
            url: String::new(),
            headers: String::new(),
            query: String::new(),
            body: String::new(),
            parameters_schema: String::new(),
            response_json_pointer: String::new(),
        }
    }
}

/// HTTP 工具壳表单状态：壳级共享项 + 子命令列表
///
/// 形态对齐后端的「一个工具 = 一个壳 + 壳内一组 action」；共享项（超时/响应上限/
/// 状态码/SSRF 边界/凭据）留在壳层，子命令各自持请求模板与参数 Schema。
#[derive(Debug, Clone, PartialEq)]
pub struct HttpToolFormState {
    pub actions: Vec<HttpActionFormState>,
    pub hints: String,
    pub timeout_ms: String,
    pub response_max_bytes: String,
    pub allowed_status_codes: String,
    pub allowed_domains: String,
    pub blocked_domains: String,
    pub allow_local_network: bool,
    pub credential_requirements: Vec<CredentialRequirement>,
    /// 对局变量请求头注入（JSON：header 名 → `{{match.<key>}}` 模板）
    pub header_injections: String,
}

impl Default for HttpToolFormState {
    fn default() -> Self {
        Self {
            // 默认给一个空子命令，避免空表单无输入入口
            actions: vec![HttpActionFormState::default()],
            hints: String::new(),
            timeout_ms: String::new(),
            response_max_bytes: String::new(),
            allowed_status_codes: String::new(),
            allowed_domains: String::new(),
            blocked_domains: String::new(),
            allow_local_network: false,
            credential_requirements: Vec::new(),
            header_injections: String::new(),
        }
    }
}

/// 解析对局变量注入 JSON 文本域（header_injections / env_injections 共用）
///
/// 空白 → 空 map；必须为「目标名 → 模板字符串」的 JSON 对象，并通过 common 单点校验。
pub fn parse_match_injections(text: &str, field: &str) -> Result<BTreeMap<String, String>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("{} 不是合法 JSON: {}", field, e))?;
    let map: BTreeMap<String, String> = serde_json::from_value(value).map_err(|_| {
        format!(
            "{} 必须是「目标名 → 模板字符串」的 JSON 对象（如 {{\"X-Token\": \"{{{{match.token}}}}\"}} 或 {{\"Authorization\": \"Bearer {{{{args.token}}}}\"}}）",
            field
        )
    })?;
    common::config::validate_injection_templates(field, &map)?;
    Ok(map)
}

/// 把注入 map 反填为 JSON 文本域（空 map → 空串）
pub fn match_injections_to_text(value: Option<&serde_json::Value>) -> String {
    value
        .filter(|value| !value.is_null())
        .map(|value| serde_json::to_string(value).unwrap_or_default())
        .unwrap_or_default()
}

/// 解析可选 JSON 文本域：空白返回 None，非法 JSON 返回错误信息
pub fn parse_optional_json(text: &str, field: &str) -> Result<Option<serde_json::Value>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(trimmed).map_err(|e| format!("{} 不是合法 JSON: {}", field, e))
}

/// 解析逗号分隔列表（忽略空白项）
pub fn parse_comma_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 解析并校验工具的参数 Schema（`parameters`）
///
/// 校验规则单点在 common `validate_tool_parameters_schema`（与后端 create_tool /
/// update_tool 写入口共用）：不合法的 schema 会让持有该工具的 Agent **每一轮**
/// 模型调用都被整包拒绝，且报错指不出是哪个工具 —— 所以在提交前就挡住。
pub fn parse_parameters_schema(text: &str) -> Result<Option<serde_json::Value>, String> {
    let parsed = parse_optional_json(text, "参数 Schema")?;
    if let Some(schema) = parsed.as_ref() {
        common::models::validate_tool_parameters_schema(schema)?;
    }
    Ok(parsed)
}

/// 解析可选 u64 数字输入
pub fn parse_optional_u64(text: &str, field: &str) -> Result<Option<u64>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| format!("{} 必须是正整数", field))
}

/// 解析逗号分隔的状态码列表
pub fn parse_status_codes(text: &str) -> Result<Option<Vec<u16>>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut codes = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let code: u16 = part
            .parse()
            .map_err(|_| format!("状态码 {} 不是合法数字", part))?;
        codes.push(code);
    }
    Ok(Some(codes))
}

/// query 模板文本中「敏感名且值不是纯动态」的 key 列表
/// （None = 无法判定：空白/非法 JSON/非对象）
///
/// 与后端 `validate_no_sensitive_template_keys` 同源：名字可以敏感，值必须全部
/// 来自调用参数占位符（`{{args.x}}` / `Bearer {{args.x}}` / `name={{args.x}}`）。
pub fn find_static_secret_keys(text: &str) -> Option<Vec<String>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let serde_json::Value::Object(object) = value else {
        return None;
    };
    Some(
        object
            .iter()
            .filter(|(k, v)| common::models::validate_sensitive_template_key(k, v).is_err())
            .map(|(k, _)| k.clone())
            .collect(),
    )
}

/// query 模板文本域的敏感名即时提示文案（None = 不提示）
pub fn sensitive_keys_hint(text: &str) -> Option<String> {
    let keys = find_static_secret_keys(text)?;
    if keys.is_empty() {
        return None;
    }
    Some(format!(
        "⚠ 敏感名 {} 的值必须全部来自调用参数（如 {{{{args.value}}}}），不能写死字面量；长期密钥请用凭据需求注入",
        keys.join("、")
    ))
}

/// headers 静态模板即时提示：敏感名写死 / 出现占位符（已改为纯静态，动态值走 Header 注入）
pub fn header_template_hint(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let serde_json::Value::Object(object) = value else {
        return None;
    };
    let mut sensitive = Vec::new();
    let mut placeholders = Vec::new();
    for (key, value) in &object {
        if common::models::is_sensitive_credential_name(key) {
            sensitive.push(key.clone());
        }
        if let serde_json::Value::String(text) = value
            && (text.contains("{{") || text.contains("}}"))
        {
            placeholders.push(key.clone());
        }
    }
    let mut parts = Vec::new();
    if !sensitive.is_empty() {
        parts.push(format!(
            "敏感名 {} 禁止写死字面量，请改用 Header 注入或凭据需求",
            sensitive.join("、")
        ));
    }
    if !placeholders.is_empty() {
        parts.push(format!(
            "{} 使用了模板占位符；Headers 已不支持占位符，动态值请改用 Header 注入",
            placeholders.join("、")
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("⚠ {}", parts.join("；")))
    }
}

/// 提交期敏感名拦截（对齐后端 `validate_no_sensitive_template_keys`，仅 query 模板）
fn validate_no_sensitive_keys(
    field_name: &str,
    template: &Option<serde_json::Value>,
) -> Result<(), String> {
    let Some(serde_json::Value::Object(object)) = template else {
        return Ok(());
    };
    for (key, value) in object {
        common::models::validate_sensitive_template_key(key, value)
            .map_err(|msg| format!("{} 中的 {}", field_name, msg))?;
    }
    Ok(())
}

/// 校验并构造 common SSOT 结构体 `HttpToolConfig`（创建页与详情页更新共用同一构造点）
///
/// 校验规则与后端同源：方法白名单走 common `is_supported_http_method`，模板敏感名
/// 拦截对齐后端 `validate_no_sensitive_template_keys`。
pub fn http_config_from_form(
    form: &HttpToolFormState,
) -> Result<common::config::HttpToolConfig, String> {
    if form.actions.is_empty() {
        return Err("至少需要一个子命令".to_string());
    }

    let mut actions = Vec::with_capacity(form.actions.len());
    let mut seen: Vec<String> = Vec::with_capacity(form.actions.len());
    for (idx, action) in form.actions.iter().enumerate() {
        let position = idx + 1;
        let name = action.action.trim().to_string();
        common::models::validate_action_name(&name)
            .map_err(|msg| format!("子命令 #{}：{}", position, msg))?;
        if seen.contains(&name) {
            return Err(format!("子命令名 {} 重复", name));
        }
        seen.push(name.clone());

        if action.url.trim().is_empty() {
            return Err(format!("子命令 {} 的 URL 模板不能为空", name));
        }
        // 白名单单点在 common `is_supported_http_method`（与后端 parse_supported_method 共用）
        if !common::models::is_supported_http_method(&action.method) {
            return Err(format!("子命令 {} 的方法仅支持 GET/POST", name));
        }

        let headers = parse_optional_json(&action.headers, "headers")?;
        let query = parse_optional_json(&action.query, "query")?;
        // headers 改为纯静态模板（禁止占位符 / 敏感名写死），与后端同源单点
        if let Some(headers) = headers.as_ref() {
            common::config::validate_static_header_templates(headers)?;
        }
        // query 敏感名二次拦截（输入期已有即时提示，此处兜底）
        validate_no_sensitive_keys("query", &query)?;
        let body = parse_optional_json(&action.body, "body")?;
        let parameters_schema = parse_parameters_schema(&action.parameters_schema)?;
        let response_json_pointer = {
            let pointer = action.response_json_pointer.trim();
            if pointer.is_empty() {
                None
            } else {
                Some(pointer.to_string())
            }
        };

        actions.push(common::config::HttpAction {
            action: name,
            description: action.description.trim().to_string(),
            method: action.method.clone(),
            url: action.url.trim().to_string(),
            headers,
            query,
            body,
            parameters_schema,
            response_json_pointer,
        });
    }

    let timeout_ms = parse_optional_u64(&form.timeout_ms, "超时时间")?;
    // common::config::HttpToolConfig.response_max_bytes 为 usize：显式转换，越界报错（不静默截断）
    let response_max_bytes = parse_optional_u64(&form.response_max_bytes, "响应上限字节数")?
        .map(|v| usize::try_from(v).map_err(|_| "响应上限字节数超出范围".to_string()))
        .transpose()?;
    let allowed_status_codes = parse_status_codes(&form.allowed_status_codes)?;

    // 凭据需求预校验（规范化后执行；HTTP 工具恒 HttpTool scope：仅 Header/Query）
    let requirements = normalize_requirements(form.credential_requirements.clone());
    validate_requirements_scoped(&requirements, CredentialRequirementScope::HttpTool)?;
    let header_injections = parse_match_injections(&form.header_injections, "header_injections")?;

    let allowed_domains = parse_comma_list(&form.allowed_domains);
    let blocked_domains = parse_comma_list(&form.blocked_domains);
    let hints = {
        let text = form.hints.trim();
        if text.is_empty() {
            None
        } else {
            Some(text.to_string())
        }
    };

    let config = common::config::HttpToolConfig {
        actions,
        hints,
        timeout_ms,
        response_max_bytes,
        allowed_status_codes,
        allowed_domains: if allowed_domains.is_empty() {
            None
        } else {
            Some(allowed_domains)
        },
        blocked_domains: if blocked_domains.is_empty() {
            None
        } else {
            Some(blocked_domains)
        },
        allow_local_network: Some(form.allow_local_network),
        credential_requirements: requirements,
        header_injections,
    };
    common::config::validate_http_header_collisions(&config)?;
    Ok(config)
}

/// 由已有 config 反填 HTTP 表单（详情页编辑入口；缺失字段 → 空串，由占位符提示缺省值）
///
/// 与 [`http_config_from_form`] 互逆：`HttpToolConfig` 增删 / 改名字段时两处都要同步。
pub fn http_form_from_config(config: Option<&serde_json::Value>) -> HttpToolFormState {
    let object = config.and_then(|config| config.as_object());
    let actions = object
        .and_then(|object| object.get("actions"))
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .map(action_form_from_value)
                .collect::<Vec<HttpActionFormState>>()
        })
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| vec![HttpActionFormState::default()]);

    let text = |key: &str| {
        object
            .and_then(|object| object.get(key))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let number = |key: &str| {
        object
            .and_then(|object| object.get(key))
            .and_then(|value| value.as_u64())
            .map(|value| value.to_string())
            .unwrap_or_default()
    };
    // 列表类字段：`200,201` / `api.example.com` 形态（与 parse_comma_list / parse_status_codes 互逆）
    let list_text = |key: &str| {
        object
            .and_then(|object| object.get(key))
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| match item {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default()
    };

    HttpToolFormState {
        actions,
        hints: text("hints"),
        timeout_ms: number("timeout_ms"),
        response_max_bytes: number("response_max_bytes"),
        allowed_status_codes: list_text("allowed_status_codes"),
        allowed_domains: list_text("allowed_domains"),
        blocked_domains: list_text("blocked_domains"),
        allow_local_network: object
            .and_then(|object| object.get("allow_local_network"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
        credential_requirements: object
            .and_then(|object| object.get("credential_requirements"))
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default(),
        header_injections: match_injections_to_text(
            object.and_then(|object| object.get("header_injections")),
        ),
    }
}

/// 单个子命令的 config 值 → 表单状态（`http_form_from_config` 的子步骤）
fn action_form_from_value(value: &serde_json::Value) -> HttpActionFormState {
    let object = value.as_object();
    let text = |key: &str| {
        object
            .and_then(|object| object.get(key))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let json_text = |key: &str| {
        object
            .and_then(|object| object.get(key))
            .filter(|value| !value.is_null())
            .map(|value| serde_json::to_string_pretty(value).unwrap_or_default())
            .unwrap_or_default()
    };
    let method = {
        let method = text("method").to_ascii_uppercase();
        if method.is_empty() {
            "GET".to_string()
        } else {
            method
        }
    };

    HttpActionFormState {
        action: text("action"),
        description: text("description"),
        method,
        url: text("url"),
        headers: json_text("headers"),
        query: json_text("query"),
        body: json_text("body"),
        parameters_schema: json_text("parameters_schema"),
        response_json_pointer: text("response_json_pointer"),
    }
}

/// 校验并构造 CreateToolRequest（纯函数，便于单测）
pub fn build_http_create_request(
    basics: &ToolBasicsState,
    form: &HttpToolFormState,
) -> Result<CreateToolRequest, String> {
    validate_basics(basics)?;

    // 构造 common SSOT 结构体 `HttpToolConfig`（前后端共享同一类型定义，杜绝键名漂移）；
    // 空 credential_requirements 经 `skip_serializing_if` 自动省略（对齐后端）。
    let config_struct = http_config_from_form(form)?;
    // 壳的参数 schema 是派生字段：由 actions 现算，忽略基础表单里的手填值
    // （后端写入口会做同一件事，这里同步做是为了让提交前的预览与落库一致）
    let parameters_schema = Some(common::models::compose_shell_schema(
        &config_struct.action_specs(),
    ));
    let config =
        serde_json::to_value(&config_struct).map_err(|e| format!("HTTP 配置序列化失败: {}", e))?;
    let tags = parse_comma_list(&basics.tags);

    Ok(CreateToolRequest {
        name: basics.name.trim().to_string(),
        description: basics.description.trim().to_string(),
        protocol: ToolProtocol::Http,
        config: Some(config),
        parameters_schema,
        tags: if tags.is_empty() { None } else { Some(tags) },
        control_mode: None,
        enabled: None,
        // HTTP 工具保持既有 config 内声明通道（顶层契约对它也生效，旧表单无需迁移）
        credential_requirements: None,
    })
}

/// HTTP 工具子表单（协议特定字段渲染，状态由容器持有）
#[component]
pub fn HttpToolSubForm(mut form: Signal<HttpToolFormState>) -> Element {
    // 敏感名即时提示（输入期预检）
    let actions_snapshot = form.read().actions.clone();
    let requirements_list = form.read().credential_requirements.clone();

    // 派生 schema 预览：与提交、后端写入口同源（common::models::compose_shell_schema）。
    // 让用户在配置期就能看到模型实际的 {action, arguments} 契约与子命令顺序。
    let derived_preview = match http_config_from_form(&form.read()) {
        Ok(config) => serde_json::to_string_pretty(&common::models::compose_shell_schema(
            &config.action_specs(),
        ))
        .unwrap_or_default(),
        Err(err) => format!("// 尚未生成：{}", err),
    };

    let on_add_action = move |_| {
        form.write().actions.push(HttpActionFormState::default());
    };

    let on_add_requirement = move |_| {
        form.write()
            .credential_requirements
            .push(CredentialRequirement {
                kind: CredentialKind::GithubToken,
                platform: None,
                field: None,
                enhancer: None,
                binding: CredentialBinding::Header {
                    name: String::new(),
                },
            });
    };

    rsx! {
        // ===== 子命令列表（一个壳 + 壳内一组 action）=====
        div { class: "form-control",
            div { class: "flex justify-between items-center",
                span { class: "label-text font-medium", "子命令（action）*" }
                button { class: "btn hud-btn btn-ghost btn-xs", onclick: on_add_action, "＋ 添加子命令" }
            }
            p { class: "text-xs text-base-content/60 mt-1",
                "一个工具承载一组同源接口：LLM 只看到一个 function，调用时用 action 选择子命令。每个子命令持有自己的请求模板与参数 Schema。" }
            if actions_snapshot.is_empty() {
                p { class: "text-xs text-error mt-2", "至少需要一个子命令" }
            }
            div { class: "mt-2 space-y-3",
                for (idx, action) in actions_snapshot.iter().enumerate() {
                    {
                        let headers_hint = header_template_hint(&action.headers);
                        let query_hint = sensitive_keys_hint(&action.query);
                        let action_label = if action.action.trim().is_empty() {
                            format!("子命令 #{}", idx + 1)
                        } else {
                            action.action.clone()
                        };

                        rsx! {
                            div { class: "border border-base-300 rounded-box p-3 space-y-2", key: "{idx}",
                                div { class: "flex justify-between items-center",
                                    span { class: "text-xs font-semibold text-base-content/60", "{action_label}" }
                                    div { class: "flex items-center gap-1",
                                        button {
                                            class: "btn hud-btn btn-ghost btn-xs",
                                            disabled: idx == 0,
                                            onclick: move |_| {
                                                form.write().actions.swap(idx, idx - 1);
                                            },
                                            "↑ 上移"
                                        }
                                        button {
                                            class: "btn hud-btn btn-ghost btn-xs",
                                            disabled: idx + 1 >= actions_snapshot.len(),
                                            onclick: move |_| {
                                                form.write().actions.swap(idx, idx + 1);
                                            },
                                            "↓ 下移"
                                        }
                                        button {
                                            class: "btn hud-btn btn-ghost btn-xs",
                                            onclick: move |_| {
                                                let copy = form.read().actions[idx].clone();
                                                form.write().actions.insert(idx + 1, copy);
                                            },
                                            "复制"
                                        }
                                        button {
                                            class: "btn hud-btn btn-ghost btn-xs text-error",
                                            onclick: move |_| { form.write().actions.remove(idx); },
                                            "✕ 移除"
                                        }
                                    }
                                }
                                div { class: "flex gap-3",
                                    div { class: "form-control w-48",
                                        label { class: "form-label", "子命令名 *" }
                                        input {
                                            class: "input input-bordered hud-input input-sm w-full",
                                            placeholder: "例如：weather_now",
                                            value: "{action.action}",
                                            oninput: move |e| form.write().actions[idx].action = e.value(),
                                        }
                                    }
                                    div { class: "form-control flex-1",
                                        label { class: "form-label", "说明（模型据此选择子命令）" }
                                        input {
                                            class: "input input-bordered hud-input input-sm w-full",
                                            placeholder: "按城市名查询当前天气",
                                            value: "{action.description}",
                                            oninput: move |e| form.write().actions[idx].description = e.value(),
                                        }
                                    }
                                }
                                div { class: "flex gap-3",
                                    div { class: "form-control w-32",
                                        label { class: "form-label", "方法 *" }
                                        select {
                                            class: "select select-bordered hud-input select-sm w-full",
                                            value: "{action.method}",
                                            onchange: move |e| form.write().actions[idx].method = e.value(),
                                            option { value: "GET", selected: action.method == "GET", "GET" }
                                            option { value: "POST", selected: action.method == "POST", "POST" }
                                        }
                                    }
                                    div { class: "form-control flex-1",
                                        label { class: "form-label", "URL 模板 *" }
                                        input {
                                            class: "input input-bordered hud-input input-sm w-full",
                                            placeholder: "https://api.example.com/v1/weather?city={{args.city}}",
                                            value: "{action.url}",
                                            oninput: move |e| form.write().actions[idx].url = e.value(),
                                        }
                                    }
                                }
                                div { class: "form-control",
                                    label { class: "form-label", "Headers（JSON，可选，纯静态字面量）" }
                                    textarea {
                                        class: "textarea textarea-bordered hud-input w-full font-mono text-xs",
                                        rows: 2,
                                        placeholder: r#"{{"Content-Type": "application/json"}}"#,
                                        value: "{action.headers}",
                                        oninput: move |e| form.write().actions[idx].headers = e.value(),
                                    }
                                    if let Some(hint) = headers_hint {
                                        p { class: "text-xs text-error mt-1", "{hint}" }
                                    }
                                }
                                div { class: "form-control",
                                    label { class: "form-label", "Query 模板（JSON，可选）" }
                                    textarea {
                                        class: "textarea textarea-bordered hud-input w-full font-mono text-xs",
                                        rows: 2,
                                        placeholder: r#"{{"city": "{{args.city}}"}}"#,
                                        value: "{action.query}",
                                        oninput: move |e| form.write().actions[idx].query = e.value(),
                                    }
                                    if let Some(hint) = query_hint {
                                        p { class: "text-xs text-error mt-1", "{hint}" }
                                    }
                                }
                                div { class: "form-control",
                                    label { class: "form-label", "Body 模板（JSON，可选，POST 用）" }
                                    textarea {
                                        class: "textarea textarea-bordered hud-input w-full font-mono text-xs",
                                        rows: 2,
                                        placeholder: r#"{{"query": "{{args.q}}"}}"#,
                                        value: "{action.body}",
                                        oninput: move |e| form.write().actions[idx].body = e.value(),
                                    }
                                }
                                div { class: "flex gap-4",
                                    div { class: "form-control flex-1",
                                        label { class: "form-label", "参数 Schema（JSON，可选）" }
                                        textarea {
                                            class: "textarea textarea-bordered hud-input w-full font-mono text-xs",
                                            rows: 3,
                                            placeholder: r#"{{"type":"object","properties":{{"city":{{"type":"string"}}}},"required":["city"]}}"#,
                                            value: "{action.parameters_schema}",
                                            oninput: move |e| form.write().actions[idx].parameters_schema = e.value(),
                                        }
                                    }
                                    div { class: "form-control w-48",
                                        label { class: "form-label", "响应 JSON Pointer（可选）" }
                                        input {
                                            class: "input input-bordered hud-input input-sm w-full",
                                            placeholder: "/data",
                                            value: "{action.response_json_pointer}",
                                            oninput: move |e| form.write().actions[idx].response_json_pointer = e.value(),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // ===== 模型可见参数 Schema（派生，只读）=====
        div { class: "form-control",
            label { class: "form-label", "模型可见参数 Schema（自动生成，只读）" }
            pre { class: "text-xs font-mono bg-base-200/50 rounded-box p-3 max-h-64 overflow-auto whitespace-pre-wrap",
                "{derived_preview}"
            }
            p { class: "text-xs text-base-content/60 mt-1",
                "子命令顺序即枚举顺序；说明与参数摘要都会进入模型可见描述。" }
        }

        // ===== 壳级共享配置（子命令不可覆盖：安全边界与预算归工具）=====
        div { class: "flex gap-3",
            div { class: "form-control flex-1",
                label { class: "form-label", "超时（ms，可选）" }
                input {
                    class: "input input-bordered hud-input w-full",
                    placeholder: "30000",
                    value: "{form.read().timeout_ms}",
                    oninput: move |e| form.write().timeout_ms = e.value(),
                }
            }
            div { class: "form-control flex-1",
                label { class: "form-label", "响应上限（字节，可选）" }
                input {
                    class: "input input-bordered hud-input w-full",
                    placeholder: "1048576",
                    value: "{form.read().response_max_bytes}",
                    oninput: move |e| form.write().response_max_bytes = e.value(),
                }
            }
        }
        div { class: "form-control",
            label { class: "form-label", "允许状态码（逗号分隔，可选）" }
            input {
                class: "input input-bordered hud-input w-full",
                placeholder: "200,201",
                value: "{form.read().allowed_status_codes}",
                oninput: move |e| form.write().allowed_status_codes = e.value(),
            }
        }
        div { class: "flex gap-3",
            div { class: "form-control flex-1",
                label { class: "form-label", "域名白名单（逗号分隔，可选）" }
                input {
                    class: "input input-bordered hud-input w-full",
                    placeholder: "api.example.com",
                    value: "{form.read().allowed_domains}",
                    oninput: move |e| form.write().allowed_domains = e.value(),
                }
            }
            div { class: "form-control flex-1",
                label { class: "form-label", "域名黑名单（逗号分隔，可选）" }
                input {
                    class: "input input-bordered hud-input w-full",
                    placeholder: "internal.example.com",
                    value: "{form.read().blocked_domains}",
                    oninput: move |e| form.write().blocked_domains = e.value(),
                }
            }
        }
        label { class: "label cursor-pointer justify-start gap-3",
            input {
                "type": "checkbox",
                class: "checkbox checkbox-sm",
                checked: form.read().allow_local_network,
                onchange: move |_| {
                    let v = !form.read().allow_local_network;
                    form.write().allow_local_network = v;
                },
            }
            span { class: "label-text", "允许访问本机/内网地址（SSRF 风险确认）" }
        }
        div { class: "form-control",
            label { class: "form-label", "补充提示（可选，合入工具描述）" }
            textarea {
                class: "textarea textarea-bordered hud-input w-full",
                rows: 2,
                placeholder: "例如：查询类子命令可并行调用；下单前先调 query_order 确认状态",
                value: "{form.read().hints}",
                oninput: move |e| form.write().hints = e.value(),
            }
        }
        div { class: "form-control",
            label { class: "form-label", "动态请求头注入（JSON，可选）" }
            textarea {
                class: "textarea textarea-bordered hud-input w-full font-mono text-xs",
                rows: 2,
                placeholder: r#"{{"X-Match-Token": "{{match.token}}"}}"#,
                value: "{form.read().header_injections}",
                oninput: move |e| form.write().header_injections = e.value(),
            }
            div { class: "text-xs opacity-60 mt-1",
                "值模板支持 {{{{match.<key>}}}}（对局变量 artifact.match）与 {{{{args.<key>}}}}（本次工具调用入参，大脑直接调用时传动态值）；变量缺失或为空时忽略该请求头继续调用（不遮蔽真实报错）。敏感头只能在此注入或走凭据需求。" }
        }

        // ===== 凭据需求动态列表（HttpTool scope：Header/Query binding） =====
        div { class: "form-control",
            div { class: "flex justify-between items-center",
                span { class: "label-text font-medium", "凭据需求（可选）" }
                button { class: "btn hud-btn btn-ghost btn-xs", onclick: on_add_requirement, "＋ 添加" }
            }
            p { class: "text-xs text-base-content/60 mt-1",
                "声明该工具所需凭据类型与注入点（请求头/查询参数）；调用时以调用者身份自动注入（类型级声明，不绑定具体凭据实例）。" }
            if requirements_list.is_empty() {
                p { class: "text-xs text-base-content/40 mt-2", "暂未声明凭据需求" }
            } else {
                div { class: "mt-2 space-y-2",
                    for (idx, req) in requirements_list.iter().enumerate() {
                        {
                            let kind_value = req.kind.as_str();
                            let platform_value = req.platform.clone().unwrap_or_default();
                            let field_value = req.field.clone().unwrap_or_default();
                            let enhancer_value = req.enhancer.map_or("none", enhancer_to_value);
                            let enhancer_opts = available_enhancers(req.kind);
                            let enhancer_disabled = req.field.is_some() || enhancer_opts.is_empty();
                            let field_disabled = req.enhancer.is_some();
                            let requires_platform = req.kind.requires_platform();
                            let is_query_binding = matches!(req.binding, CredentialBinding::Query { .. });
                            let binding_kind_value = if is_query_binding { "query" } else { "header" };
                            let binding_name_value = binding_name(&req.binding).to_string();
                            let binding_name_label = if is_query_binding {
                                "注入查询参数名（Query）*"
                            } else {
                                "注入请求头名（Header）*"
                            };
                            let binding_name_placeholder = if is_query_binding {
                                "如 api_key"
                            } else {
                                "如 authorization"
                            };
                            let preview = injection_value_preview(req);
                            let name_recommendation = if binding_name_value.is_empty() {
                                recommended_binding_name(req)
                            } else {
                                None
                            };
                            let idx_remove = idx;
                            let idx_kind = idx;
                            let idx_platform = idx;
                            let idx_field = idx;
                            let idx_enhancer = idx;
                            let idx_binding_kind = idx;
                            let idx_binding_name = idx;

                            rsx! {
                                div { class: "border border-base-300 rounded-box p-3 space-y-2", key: "{idx}",
                                    div { class: "flex justify-between items-center",
                                        span { class: "text-xs font-semibold text-base-content/60", "需求 #{idx + 1}" }
                                        button { class: "btn hud-btn btn-ghost btn-xs text-error",
                                            onclick: move |_| {
                                                form.write().credential_requirements.remove(idx_remove);
                                            }, "✕ 移除" }
                                    }
                                    div { class: "flex gap-2 flex-wrap",
                                        div { class: "form-control flex-1 min-w-[10rem]",
                                            label { class: "label",
                                                span { class: "label-text text-xs", "凭据类型 *" }
                                            }
                                            select { class: "select select-bordered hud-input select-sm w-full", value: "{kind_value}",
                                                onchange: move |e| {
                                                    let kind = kind_from_value(&e.value()).unwrap_or(CredentialKind::GithubToken);
                                                    let mut f = form.write();
                                                    let r = &mut f.credential_requirements[idx_kind];
                                                    r.kind = kind;
                                                    // 联动重置：专用类清空 platform；不支持当前增强器时清空
                                                    if !kind.requires_platform() {
                                                        r.platform = None;
                                                    }
                                                    if r.enhancer.is_some_and(|en| !enhancer_supports(kind, en)) {
                                                        r.enhancer = None;
                                                    }
                                                },
                                                option { value: "lark_app", selected: kind_value == "lark_app", "lark_app（飞书应用）" }
                                                option { value: "github_token", selected: kind_value == "github_token", "github_token（GitHub 令牌）" }
                                                option { value: "tavily_key", selected: kind_value == "tavily_key", "tavily_key（Tavily Key）" }
                                                option { value: "generic_token", selected: kind_value == "generic_token", "generic_token（通用平台令牌）" }
                                                option { value: "oauth", selected: kind_value == "oauth", "oauth（OAuth 刷新凭据）" }
                                                option { value: "user_password", selected: kind_value == "user_password", "user_password（用户名密码）" }
                                            }
                                        }
                                        if requires_platform {
                                            div { class: "form-control flex-1 min-w-[8rem]",
                                                label { class: "label",
                                                    span { class: "label-text text-xs", "平台标识 *" }
                                                }
                                                input { class: "input input-bordered hud-input input-sm w-full", value: "{platform_value}",
                                                    oninput: move |e| {
                                                        let v = e.value();
                                                        let mut f = form.write();
                                                        f.credential_requirements[idx_platform].platform =
                                                            if v.is_empty() { None } else { Some(v) };
                                                    },
                                                    placeholder: "如 linear / notion" }
                                            }
                                        }
                                    }
                                    div { class: "flex gap-2 flex-wrap",
                                        div { class: "form-control flex-1 min-w-[8rem]",
                                            label { class: "label",
                                                span { class: "label-text text-xs", "提取字段（可选）" }
                                            }
                                            input { class: "input input-bordered hud-input input-sm w-full", value: "{field_value}",
                                                disabled: field_disabled,
                                                oninput: move |e| {
                                                    let v = e.value();
                                                    let mut f = form.write();
                                                    let r = &mut f.credential_requirements[idx_field];
                                                    if v.is_empty() {
                                                        r.field = None;
                                                    } else {
                                                        // 互斥防御：填写字段时清空增强器
                                                        r.field = Some(v);
                                                        r.enhancer = None;
                                                    }
                                                },
                                                placeholder: "如 token / api_key" }
                                        }
                                        div { class: "form-control flex-1 min-w-[8rem]",
                                            label { class: "label",
                                                span { class: "label-text text-xs", "增强器（可选）" }
                                            }
                                            select { class: "select select-bordered hud-input select-sm w-full", value: "{enhancer_value}",
                                                disabled: enhancer_disabled,
                                                onchange: move |e| {
                                                    let enhancer = enhancer_from_value(&e.value());
                                                    let mut f = form.write();
                                                    let r = &mut f.credential_requirements[idx_enhancer];
                                                    r.enhancer = enhancer;
                                                    // 互斥防御：选择增强器时清空提取字段
                                                    if enhancer.is_some() {
                                                        r.field = None;
                                                    }
                                                },
                                                option { value: "none", selected: enhancer_value == "none", "不使用增强器" }
                                                for e in enhancer_opts.iter() {
                                                    option { value: "{enhancer_to_value(*e)}", selected: enhancer_to_value(*e) == enhancer_value, "{enhancer_display(*e)}" }
                                                }
                                            }
                                            if enhancer_disabled {
                                                span { class: "text-xs text-base-content/50",
                                                    { if req.field.is_some() {
                                                        "已指定提取字段，二选一".to_string()
                                                    } else if has_any_enhancer_support(req.kind) {
                                                        "默认增强器自动生效，无需选择".to_string()
                                                    } else {
                                                        "该凭据类型不适用增强器".to_string()
                                                    } }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex gap-2 flex-wrap",
                                        div { class: "form-control w-40",
                                            label { class: "label",
                                                span { class: "label-text text-xs", "注入点类型 *" }
                                            }
                                            select { class: "select select-bordered hud-input select-sm w-full", value: "{binding_kind_value}",
                                                onchange: move |e| {
                                                    // 变体切换：保留已填注入名
                                                    let name = {
                                                        let f = form.read();
                                                        binding_name(&f.credential_requirements[idx_binding_kind].binding).to_string()
                                                    };
                                                    let binding = if e.value() == "query" {
                                                        CredentialBinding::Query { name }
                                                    } else {
                                                        CredentialBinding::Header { name }
                                                    };
                                                    form.write().credential_requirements[idx_binding_kind].binding = binding;
                                                },
                                                option { value: "header", selected: binding_kind_value == "header", "Header（请求头）" }
                                                option { value: "query", selected: binding_kind_value == "query", "Query（查询参数）" }
                                            }
                                        }
                                        div { class: "form-control flex-1 min-w-[8rem]",
                                            label { class: "label",
                                                span { class: "label-text text-xs", "{binding_name_label}" }
                                            }
                                            input { class: "input input-bordered hud-input input-sm w-full", value: "{binding_name_value}",
                                                oninput: move |e| {
                                                    let v = e.value();
                                                    let mut f = form.write();
                                                    match &mut f.credential_requirements[idx_binding_name].binding {
                                                        CredentialBinding::Env { name }
                                                        | CredentialBinding::Header { name }
                                                        | CredentialBinding::Query { name } => *name = v,
                                                        CredentialBinding::Internal { field } => *field = v,
                                                    }
                                                },
                                                placeholder: "{binding_name_placeholder}" }
                                        }
                                    }
                                    // ===== 注入值预览 + 惯用名建议（只读示意） =====
                                    div { class: "flex gap-2 flex-wrap items-center text-xs text-base-content/50",
                                        span {
                                            code { class: "bg-base-200 rounded px-1", "{preview}" }
                                            " ← 注入值形态"
                                        }
                                        if let Some(rec) = name_recommendation {
                                            span { class: "text-info",
                                                "建议注入名：{rec}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::create_tool::ToolBasicsState;
    use common::models::CredentialEnhancerKind;

    fn base_basics() -> ToolBasicsState {
        ToolBasicsState {
            name: "weather_query".to_string(),
            ..Default::default()
        }
    }

    fn base_http() -> HttpToolFormState {
        let mut form = HttpToolFormState::default();
        form.actions[0].action = "run".to_string();
        form.actions[0].url = "https://api.example.com/weather".to_string();
        form.actions[0].method = "GET".to_string();
        form
    }

    fn header_req() -> CredentialRequirement {
        CredentialRequirement {
            kind: CredentialKind::GithubToken,
            platform: None,
            field: None,
            enhancer: None,
            binding: CredentialBinding::Header {
                name: "authorization".to_string(),
            },
        }
    }

    #[test]
    fn build_request_requires_name_and_url() {
        let mut basics = base_basics();
        basics.name = String::new();
        assert!(build_http_create_request(&basics, &base_http()).is_err());

        let mut form = base_http();
        form.actions[0].url = String::new();
        assert!(build_http_create_request(&base_basics(), &form).is_err());
    }

    #[test]
    fn build_request_rejects_unsupported_method() {
        let mut form = base_http();
        form.actions[0].method = "DELETE".to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("GET/POST"));
    }

    #[test]
    fn build_request_rejects_reserved_help_action_name() {
        // help 是协议填入的系统基础指令，业务子命令必须改名
        let mut form = base_http();
        form.actions[0].action = "help".to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("保留"), "unexpected: {err}");
    }

    #[test]
    fn build_request_requires_at_least_one_action() {
        let mut form = base_http();
        form.actions.clear();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("至少需要一个子命令"), "unexpected: {err}");
    }

    #[test]
    fn build_request_rejects_duplicate_and_bad_action_names() {
        let mut form = base_http();
        let mut second = form.actions[0].clone();
        second.url = "https://api.example.com/other".to_string();
        form.actions.push(second);
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("重复"), "unexpected: {err}");

        let mut form = base_http();
        form.actions[0].action = "has space".to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("子命令"), "unexpected: {err}");
    }

    #[test]
    fn build_request_parses_full_config() {
        let mut basics = base_basics();
        basics.tags = "weather, query".to_string();
        basics.parameters_schema = r#"{"type":"object"}"#.to_string();
        let mut form = base_http();
        form.actions[0].headers = r#"{"X-Api": "k"}"#.to_string();
        form.timeout_ms = "30000".to_string();
        form.allowed_status_codes = "200,201".to_string();
        form.allowed_domains = "api.example.com, ".to_string();

        let req = build_http_create_request(&basics, &form).expect("valid form should build");
        assert_eq!(req.name, "weather_query");
        assert_eq!(
            req.tags,
            Some(vec!["weather".to_string(), "query".to_string()])
        );
        // 派生 schema：固定 action / arguments 两字段，与基础表单手填值无关
        let schema = req.parameters_schema.expect("derived schema should exist");
        assert_eq!(schema.get("required"), Some(&serde_json::json!(["action"])));
        assert!(
            schema
                .pointer("/properties/action/enum")
                .and_then(|v| v.as_array())
                .is_some_and(|items| {
                    items.len() == 2
                        && items.iter().any(|item| item == "run")
                        && items.iter().any(|item| item == common::models::HELP_ACTION)
                }),
            "enum 应包含业务子命令与系统 help"
        );

        let config = req.config.expect("config should be present");
        assert_eq!(config.get("method"), None, "壳层不再有 method");
        assert_eq!(
            config.pointer("/actions/0/method").and_then(|v| v.as_str()),
            Some("GET")
        );
        assert_eq!(
            config.pointer("/actions/0/action").and_then(|v| v.as_str()),
            Some("run")
        );
        assert_eq!(
            config.get("timeout_ms").and_then(|v| v.as_u64()),
            Some(30000)
        );
        let codes = config
            .get("allowed_status_codes")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(codes.len(), 2);
        let domains = config
            .get("allowed_domains")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(domains.len(), 1);
        // 空凭据需求不输出 key（对齐后端 skip_serializing_if）
        assert!(config.get("credential_requirements").is_none());
    }

    #[test]
    fn invalid_json_field_reports_error() {
        let mut form = base_http();
        form.actions[0].headers = "{invalid".to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("headers"));
    }

    #[test]
    fn invalid_number_field_reports_error() {
        let mut form = base_http();
        form.timeout_ms = "abc".to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("超时时间"));
    }

    #[test]
    fn parse_comma_list_trims_and_filters_empty() {
        assert_eq!(
            parse_comma_list(" a , b ,,c "),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert!(parse_comma_list(" , ").is_empty());
    }

    // ===== 敏感名预检 =====

    #[test]
    fn build_request_rejects_sensitive_header_key() {
        let mut form = base_http();
        form.actions[0].headers = r#"{"Authorization": "Bearer xxx"}"#.to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("敏感"), "unexpected: {err}");
        assert!(err.contains("Authorization"), "unexpected: {err}");
    }

    /// Headers 已改为纯静态：不再支持 `{{args.x}}` 占位符
    #[test]
    fn build_request_rejects_args_placeholder_in_headers() {
        let mut form = base_http();
        form.actions[0].headers = r#"{"X-Api": "{{args.k}}"}"#.to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("header_injections"), "unexpected: {err}");
    }

    /// 动态敏感头改走 header_injections（`{{match.<key>}}` / `{{args.<key>}}` 注入）
    #[test]
    fn build_request_accepts_match_header_injections() {
        let mut form = base_http();
        form.actions[0].headers = r#"{"Content-Type": "application/json"}"#.to_string();
        form.header_injections = r#"{"Authorization": "Bearer {{match.token}}", "Cookie": "sid={{match.sid}}; csrf={{match.csrf}}"}"#.to_string();
        let req = build_http_create_request(&base_basics(), &form).expect("对局变量注入应放行");
        let config = req.config.unwrap();
        assert_eq!(
            config["header_injections"]["Authorization"],
            "Bearer {{match.token}}"
        );

        // 大脑直接调用：动态值经工具入参传入，header_injections 用 {{args.<key>}}
        let mut args_form = base_http();
        args_form.header_injections =
            r#"{"Authorization": "Bearer {{args.token}}", "X-Trace": "{{match.match_id}}-{{args.trace}}"}"#.to_string();
        let req = build_http_create_request(&base_basics(), &args_form).expect("入参动态头应放行");
        assert_eq!(
            req.config.unwrap()["header_injections"]["Authorization"],
            "Bearer {{args.token}}"
        );

        // 敏感注入值混入字面量密钥仍拒绝
        let mut bad = base_http();
        bad.header_injections = r#"{"Cookie": "sid=abc123; csrf={{match.csrf}}"}"#.to_string();
        assert!(build_http_create_request(&base_basics(), &bad).is_err());
        // 其它命名空间占位符拒绝
        let mut wrong_ns = base_http();
        wrong_ns.header_injections = r#"{"X-Token": "{{env.token}}"}"#.to_string();
        assert!(build_http_create_request(&base_basics(), &wrong_ns).is_err());

        // 与静态 headers / 凭据 Header 重名（大小写不敏感）拒绝
        let mut static_collision = base_http();
        static_collision.actions[0].headers = r#"{"X-Test":"1"}"#.to_string();
        static_collision.header_injections = r#"{"x-test":"{{match.id}}"}"#.to_string();
        assert!(build_http_create_request(&base_basics(), &static_collision).is_err());

        let mut credential_collision = base_http();
        credential_collision.credential_requirements = vec![header_req()];
        credential_collision.header_injections =
            r#"{"Authorization":"Bearer {{match.token}}"}"#.to_string();
        assert!(build_http_create_request(&base_basics(), &credential_collision).is_err());
    }

    /// 敏感名 + 字面量值仍然拒绝（长期密钥只能走凭据需求 / Header 注入）
    #[test]
    fn build_request_rejects_cookie_with_literal_value() {
        let mut form = base_http();
        form.actions[0].headers = r#"{"Cookie": "sid=abc123"}"#.to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("Cookie"), "unexpected: {err}");
        assert!(err.contains("禁止写死字面量"), "unexpected: {err}");
    }

    #[test]
    fn build_request_rejects_sensitive_query_key() {
        let mut form = base_http();
        form.actions[0].query = r#"{"token": "{{token}}" }"#.to_string();
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("token"), "unexpected: {err}");
    }

    #[test]
    fn sensitive_keys_hint_reports_live() {
        // 命中：敏感名 + 字面量值
        let hint = sensitive_keys_hint(r#"{"X-Token": "v", "Accept": "json"}"#).unwrap();
        assert!(hint.contains("X-Token"), "unexpected: {hint}");
        assert!(hint.contains("必须全部来自调用参数"), "unexpected: {hint}");
        // 纯动态的敏感名不提示（cookie 拼接 / csrf / bearer 三形态）
        assert!(sensitive_keys_hint(
            r#"{"Cookie": "sid={{args.sid}}; csrf={{args.csrf}}", "X-Suda-CSRF-Token": "{{args.csrf}}", "Authorization": "Bearer {{args.token}}"}"#
        )
        .is_none());
        // 合法 JSON 无敏感 key → 不提示
        assert!(sensitive_keys_hint(r#"{"Content-Type": "application/json"}"#).is_none());
        // headers 静态模板提示：敏感名写死 / 出现占位符都会提示
        assert!(
            header_template_hint(r#"{"X-Token": "v"}"#)
                .unwrap()
                .contains("X-Token")
        );
        assert!(
            header_template_hint(r#"{"X-Test": "{{args.x}}"}"#)
                .unwrap()
                .contains("header_injections")
                || header_template_hint(r#"{"X-Test": "{{args.x}}"}"#)
                    .unwrap()
                    .contains("Header 注入")
        );
        assert!(header_template_hint(r#"{"Content-Type": "application/json"}"#).is_none());
        // 空白 / 非法 JSON / 非对象 → 不提示（合法性由既有 JSON 校验负责）
        assert!(sensitive_keys_hint("   ").is_none());
        assert!(sensitive_keys_hint("{invalid").is_none());
        assert!(sensitive_keys_hint(r#""scalar""#).is_none());
        // find_static_secret_keys：None 表示无法判定
        assert!(find_static_secret_keys("{invalid").is_none());
        assert_eq!(
            find_static_secret_keys(r#"{"token": "v"}"#),
            Some(vec!["token".to_string()])
        );
        assert_eq!(
            find_static_secret_keys(r#"{"token": "{{args.token}}"}"#),
            Some(Vec::new())
        );
    }

    // ===== 凭据需求构造与预校验 =====

    #[test]
    fn build_request_includes_credential_requirements() {
        let mut form = base_http();
        form.credential_requirements = vec![
            header_req(),
            CredentialRequirement {
                kind: CredentialKind::GenericToken,
                platform: Some("  linear ".to_string()),
                field: None,
                enhancer: Some(CredentialEnhancerKind::BearerToken),
                binding: CredentialBinding::Query {
                    name: " api_key ".to_string(),
                },
            },
        ];
        let req = build_http_create_request(&base_basics(), &form)
            .expect("valid requirements should build");
        let config = req.config.unwrap();
        let reqs = config
            .get("credential_requirements")
            .and_then(|v| v.as_array())
            .expect("credential_requirements should be present");
        assert_eq!(reqs.len(), 2);
        // Header 变体（internally tagged：{"type": "header", "name": ...}）
        assert_eq!(
            reqs[0].get("binding"),
            Some(&serde_json::json!({ "type": "header", "name": "authorization" }))
        );
        // normalize 生效：platform/api_key 已 trim
        assert_eq!(
            reqs[1].get("platform").and_then(|p| p.as_str()),
            Some("linear")
        );
        assert_eq!(
            reqs[1].get("binding"),
            Some(&serde_json::json!({ "type": "query", "name": "api_key" }))
        );
    }

    #[test]
    fn build_request_rejects_env_binding_for_http_tool() {
        let mut form = base_http();
        form.credential_requirements = vec![CredentialRequirement {
            kind: CredentialKind::GithubToken,
            platform: None,
            field: None,
            enhancer: None,
            binding: CredentialBinding::Env {
                name: "GITHUB_TOKEN".to_string(),
            },
        }];
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("仅支持请求头或查询参数"), "unexpected: {err}");
    }

    #[test]
    fn build_request_rejects_empty_binding_name() {
        let mut form = base_http();
        form.credential_requirements = vec![CredentialRequirement {
            binding: CredentialBinding::Header {
                name: "  ".to_string(),
            },
            ..header_req()
        }];
        let err = build_http_create_request(&base_basics(), &form).unwrap_err();
        assert!(err.contains("注入点名"), "unexpected: {err}");
    }

    // ===== 详情页复用：config ⇄ 表单 往返（新增字段必须两处同步，否则此组测试失败）=====

    #[test]
    fn form_from_none_config_is_default() {
        assert_eq!(http_form_from_config(None), HttpToolFormState::default());
        assert_eq!(
            http_form_from_config(Some(&serde_json::Value::Null)),
            HttpToolFormState::default()
        );
    }

    #[test]
    fn http_form_from_config_fills_all_fields() {
        let config = serde_json::json!({
            "actions": [{
                "action": "query_weather",
                "description": "按城市查询天气",
                "method": "post",
                "url": "https://api.example.com/v1/weather",
                "headers": { "Content-Type": "application/json" },
                "query": { "city": "{{args.city}}" },
                "body": { "q": "{{args.q}}" },
                "response_json_pointer": "/data",
                "parameters_schema": { "type": "object", "properties": { "city": { "type": "string" } } }
            }],
            "hints": "查询类可并行",
            "timeout_ms": 30000,
            "response_max_bytes": 1048576,
            "allowed_status_codes": [200, 201],
            "allowed_domains": ["api.example.com"],
            "blocked_domains": ["internal.example.com"],
            "allow_local_network": true,
            "credential_requirements": [
                { "kind": "github_token", "binding": { "type": "header", "name": "authorization" } }
            ],
            "header_injections": { "X-Match-Token": "{{match.token}}" }
        });
        let form = http_form_from_config(Some(&config));
        assert_eq!(form.actions.len(), 1);
        let action = &form.actions[0];
        assert_eq!(action.action, "query_weather");
        assert_eq!(action.description, "按城市查询天气");
        // 方法归一化为大写（选择框只有 GET/POST 两个选项，小写会显示空）
        assert_eq!(action.method, "POST");
        assert_eq!(action.url, "https://api.example.com/v1/weather");
        assert!(
            action.headers.contains("Content-Type"),
            "{}",
            action.headers
        );
        assert!(action.query.contains("{{args.city}}"), "{}", action.query);
        assert!(action.body.contains("{{args.q}}"), "{}", action.body);
        assert_eq!(action.response_json_pointer, "/data");
        assert!(action.parameters_schema.contains("city"));
        assert_eq!(form.hints, "查询类可并行");
        assert_eq!(form.timeout_ms, "30000");
        assert_eq!(form.response_max_bytes, "1048576");
        assert_eq!(form.allowed_status_codes, "200,201");
        assert_eq!(form.allowed_domains, "api.example.com");
        assert_eq!(form.blocked_domains, "internal.example.com");
        assert!(form.allow_local_network);
        assert_eq!(form.credential_requirements, vec![header_req()]);
        assert!(
            form.header_injections.contains("X-Match-Token")
                && form.header_injections.contains("{{match.token}}"),
            "{}",
            form.header_injections
        );
    }

    #[test]
    fn http_config_round_trip_preserves_fields() {
        // 创建页 → config → 详情页表单 → config：字段集必须等价（否则详情页保存会丢字段）
        let mut form = base_http();
        form.hints = "先查再改".to_string();
        form.timeout_ms = "30000".to_string();
        form.allowed_status_codes = "200,201".to_string();
        form.allowed_domains = "api.example.com".to_string();
        form.blocked_domains = "internal.example.com".to_string();
        form.response_max_bytes = "1048576".to_string();
        form.actions[0].response_json_pointer = "/data".to_string();
        form.actions[0].parameters_schema = serde_json::to_string_pretty(&serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string" } }
        }))
        .unwrap();
        form.allow_local_network = true;
        form.credential_requirements = vec![header_req()];
        form.header_injections = r#"{"X-Match-Token":"{{match.token}}"}"#.to_string();

        let json = serde_json::to_value(http_config_from_form(&form).unwrap()).unwrap();
        let back = http_form_from_config(Some(&json));
        assert_eq!(back, form, "config ⇄ 表单 往返应等价");

        // 反填结果再构造一次仍稳定（幂等：normalize / trim 只作用于首轮）
        let json_again = serde_json::to_value(http_config_from_form(&back).unwrap()).unwrap();
        assert_eq!(json, json_again);
    }
}
