//! HTTP Tool Runtime.
//!
//! HTTP tools are database-registered tools. `ToolPo.config` stores a JSON
//! serialized `HttpToolConfig` — a **tool shell** carrying a list of subcommands
//! (`actions`): the model sees one function (`{action, arguments}`) and the shell
//! dispatches to the matching action after validating `arguments` against that
//! action's own schema. Shared settings (timeout / response cap / status codes /
//! SSRF boundary / credentials) stay at shell level and cannot be overridden per
//! action.

use crate::models::tool::{CoreTool, ToolPo};
use crate::pkg::http::presets;
use crate::pkg::request_context::RequestContext;
use crate::pkg::tool_registry::tool_security::*;
use anyhow::anyhow;
use async_trait::async_trait;
use common::err;
use common::error::Result;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Method, Url};
use serde_json::{Map, Value, json};
use std::str::FromStr;
use std::time::Duration;

/// Protocol-level HTTP tool factory.
///
/// HTTP tools are database-registered and config-driven, so they do not need
/// one factory per tool id. A protocol-level factory keeps dependency injection
/// explicit while still constructing each executable tool from its `ToolPo`.
pub trait HttpToolFactory: Send + Sync {
    fn create(&self, po: ToolPo) -> Result<Box<dyn CoreTool>>;
}

#[derive(Debug, Clone, Default)]
pub struct DefaultHttpToolFactory;

impl HttpToolFactory for DefaultHttpToolFactory {
    fn create(&self, po: ToolPo) -> Result<Box<dyn CoreTool>> {
        create_tool(po)
    }
}

/// `HttpToolConfig` 已下沉至 [`common::config::HttpToolConfig`]（前后端共享 SSOT），此处仅转发兼容。
pub use common::config::{HttpAction, HttpToolConfig};

/// Executable HTTP core tool created from `ToolPo + HttpToolConfig`.
#[derive(Debug, Clone)]
pub struct HttpCoreTool {
    po: ToolPo,
    config: HttpToolConfig,
    /// check 写入的 Header 注入值（D22：凭据是实例状态，实例单次使用不复用）
    header_injections: Vec<(String, String)>,
    /// check 写入的 Query 注入值
    query_injections: Vec<(String, String)>,
}

impl HttpCoreTool {
    /// Build an HTTP core tool from a persistent ToolPo.
    pub fn from_po(po: ToolPo) -> Result<Self> {
        let config: HttpToolConfig = serde_json::from_value(po.config.clone())
            .map_err(|e| anyhow!("invalid http tool config for {}: {}", po.id, e))?;

        validate_config(&config)?;

        Ok(Self {
            po,
            config,
            header_injections: Vec::new(),
            query_injections: Vec::new(),
        })
    }

    pub fn config(&self) -> &HttpToolConfig {
        &self.config
    }
}

#[async_trait]
impl CoreTool for HttpCoreTool {
    async fn call(&self, ctx: RequestContext, args: Value) -> Result<Value> {
        // 壳内分派：模型只传 {action, arguments}，参数校验按被选中子命令自己的 schema
        let (action_name, arguments) = common::models::parse_shell_args(&args)
            .map_err(|msg| err!(InvalidRequest, "{}", msg))?;

        // 系统基础指令：本地渲染，不发请求、不注入凭据
        if action_name == common::models::HELP_ACTION {
            let target = arguments
                .get(common::models::ACTION_KEY)
                .and_then(Value::as_str);
            return common::models::render_shell_help(&self.config.action_specs(), target)
                .map_err(|msg| err!(InvalidRequest, "{}", msg));
        }

        let available: Vec<&str> = self
            .config
            .actions
            .iter()
            .map(|action| action.action.as_str())
            .collect();
        let action = self
            .config
            .actions
            .iter()
            .find(|action| action.action == action_name)
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "{}",
                    common::models::unknown_action_message(&action_name, &available)
                )
            })?;

        execute_http_call(
            &ctx,
            &self.config,
            action,
            &arguments,
            &self.header_injections,
            &self.query_injections,
        )
        .await
        .map_err(|e| err!(ToolExecutionFailed, e.to_string()))
    }

    fn po(&self) -> &ToolPo {
        &self.po
    }

    fn credential_requirements(&self) -> Vec<common::models::CredentialRequirement> {
        self.config.credential_requirements.clone()
    }

    fn check(&mut self, resolved: &[crate::pkg::credential::ResolvedRequirement]) -> Result<()> {
        let mut header_injections = Vec::with_capacity(resolved.len());
        let mut query_injections = Vec::with_capacity(resolved.len());
        for item in resolved {
            match &item.requirement.binding {
                // HttpTool 唯二合法注入点（配置期 validate_requirements 已限定，此处防御兜底）
                common::models::CredentialBinding::Header { name } => {
                    header_injections.push((name.clone(), item.value.clone()));
                }
                common::models::CredentialBinding::Query { name } => {
                    query_injections.push((name.clone(), item.value.clone()));
                }
                _ => {
                    return Err(err!(
                        InvalidRequest,
                        "HTTP 工具仅支持 header/query 凭据注入点"
                    ));
                }
            }
        }
        self.header_injections = header_injections;
        self.query_injections = query_injections;
        Ok(())
    }
}

/// Create an executable HTTP tool from ToolPo.
pub fn create_tool(po: ToolPo) -> Result<Box<dyn CoreTool>> {
    Ok(Box::new(HttpCoreTool::from_po(po)?))
}

/// Validate an HTTP ToolPo without constructing the executable runtime.
///
/// Management APIs call this before persisting HTTP tool configs so invalid or
/// unsafe definitions are rejected at configuration time, not only at runtime.
pub fn validate_tool_po_config(po: &ToolPo) -> Result<()> {
    let config: HttpToolConfig = serde_json::from_value(po.config.clone())
        .map_err(|e| anyhow!("invalid http tool config for {}: {}", po.id, e))?;
    validate_config(&config)
}

async fn execute_http_call(
    ctx: &RequestContext,
    config: &HttpToolConfig,
    action: &HttpAction,
    args: &Value,
    header_injections: &[(String, String)],
    query_injections: &[(String, String)],
) -> Result<Value> {
    validate_args_schema(action.parameters_schema.as_ref(), args)?;

    let method = parse_supported_method(&action.method)?;
    let rendered_url = render_string_template(&action.url, args)?;
    let url = Url::parse(&rendered_url).map_err(|e| anyhow!("invalid rendered http url: {}", e))?;
    let pinned_addresses = validate_target_url(
        config.allow_local_network,
        config.allowed_domains.as_ref(),
        config.blocked_domains.as_ref(),
        &url,
    )
    .await?;

    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("http url host is required"))
        .map_err(Into::<common::error::Error>::into)
        .map(|s| s.to_string())?;
    let client = presets::ssrf_guarded(host, pinned_addresses, timeout(config)?)
        .build()
        .map_err(|e| {
            common::error::Error::new(common::error::ErrorCode::NetworkError, e.to_string())
        })?;

    let mut request = client.request(method.clone(), url);

    if let Some(query) = render_object_template(action.query.as_ref(), args)? {
        request = request.query(&query);
    }

    // Credential injection happens after template rendering: injected values
    // are placed verbatim without any template resolution (D15).
    if !query_injections.is_empty() {
        request = request.query(query_injections);
    }

    // headers 是纯静态字面量（配置期已禁止占位符）；动态头只走 header_injections。
    if let Some(headers) = action.headers.as_ref().and_then(Value::as_object) {
        for (name, value) in headers {
            let value = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                Value::Bool(value) => value.to_string(),
                Value::Null => String::new(),
                _ => return Err(anyhow!("http header template must render to scalar").into()),
            };
            request = request.header(
                HeaderName::from_str(name).map_err(|_| anyhow!("invalid http header name"))?,
                HeaderValue::from_str(&value).map_err(|_| anyhow!("invalid http header value"))?,
            );
        }
    }

    // 动态头注入：{{match.<key>}} 取 RequestContext::match_vars（对局变量），
    // {{args.<key>}} 取本次调用入参（大脑直接调用时传动态值）。
    // 工具内不同子命令不一定都需要完整头集合：变量缺失 / 为空时忽略该头继续请求，
    // 让下游真实报错暴露出来，而不是被本地注入失败遮蔽。
    // 值不落日志 / trace；渲染错误只报变量键名，不泄露取值。
    for (name, template) in &config.header_injections {
        let Some(value) =
            common::config::render_optional_injection_template(template, ctx.match_vars(), args)
                .map_err(|msg| anyhow!("header injection {name}: {msg}"))?
        else {
            continue;
        };
        request = request.header(
            HeaderName::from_str(name).map_err(|_| anyhow!("invalid http header name"))?,
            HeaderValue::from_str(&value).map_err(|_| anyhow!("invalid http header value"))?,
        );
    }

    for (name, value) in header_injections {
        request = request.header(
            HeaderName::from_str(name).map_err(|_| anyhow!("invalid http header name"))?,
            HeaderValue::from_str(value).map_err(|_| anyhow!("invalid http header value"))?,
        );
    }

    if method == Method::POST
        && let Some(body) = &action.body
    {
        request = request.json(&render_value_template(body, args)?);
    }

    let mut response = request
        .send()
        .await
        .map_err(|_| anyhow!("http request failed"))?;
    let status = response.status().as_u16();
    let headers = sanitize_response_headers(response.headers());
    let allowed = config
        .allowed_status_codes
        .clone()
        .unwrap_or_else(|| vec![200, 201, 202, 204]);
    if !allowed.contains(&status) {
        return Err(anyhow!("unexpected http status code: {}", status)).map_err(Into::into);
    }

    let max_bytes = response_max_bytes(config)?;
    let bytes = read_limited_response_body(&mut response, max_bytes).await?;
    let content_length = bytes.len();

    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
    };

    let body = if let Some(pointer) = &action.response_json_pointer {
        body.pointer(pointer)
            .cloned()
            .ok_or_else(|| anyhow!("response json pointer not found"))
            .map_err(Into::<common::error::Error>::into)?
    } else {
        body
    };

    Ok(json!({
        "status": status,
        "headers": headers,
        "content_length": content_length,
        "body": body,
    }))
}

fn parse_supported_method(method: &str) -> Result<Method> {
    // 白名单单点在 common `is_supported_http_method`（与前端表单预校验共用）
    if !common::models::is_supported_http_method(method) {
        return Err(anyhow!("unsupported http method: {}", method).into());
    }
    Ok(if method.eq_ignore_ascii_case("GET") {
        Method::GET
    } else {
        Method::POST
    })
}

pub(crate) fn validate_args_schema(parameters_schema: Option<&Value>, args: &Value) -> Result<()> {
    let Some(schema) = parameters_schema else {
        return Ok(());
    };

    let args_object = args.as_object().ok_or_else(|| -> common::error::Error {
        anyhow!("http tool args must be a JSON object").into()
    })?;

    if let Some(Value::Array(required)) = schema.get("required") {
        for name in required.iter().filter_map(Value::as_str) {
            if !args_object.contains_key(name) {
                return Err(anyhow!("unknown tool argument: {}", name).into());
            }
        }
    }

    if let Some(Value::Bool(false)) = schema.get("additionalProperties")
        && let Some(Value::Object(properties)) = schema.get("properties")
    {
        for name in args_object.keys() {
            if !properties.contains_key(name) {
                return Err(anyhow!("unknown tool argument: {}", name).into());
            }
        }
    }

    if let Some(Value::Object(properties)) = schema.get("properties") {
        for (name, value) in args_object {
            let Some(property_schema) = properties.get(name) else {
                continue;
            };

            validate_arg_value(name, value, property_schema)?;
        }
    }

    Ok(())
}

fn validate_arg_value(name: &str, value: &Value, property_schema: &Value) -> Result<()> {
    if let Some(Value::Array(allowed_values)) = property_schema.get("enum")
        && !allowed_values.iter().any(|allowed| allowed == value)
    {
        return Err(anyhow!("invalid enum value for tool argument {}", name).into());
    }

    let Some(expected_type) = property_schema.get("type").and_then(Value::as_str) else {
        return Ok(());
    };

    let valid = match expected_type {
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    };

    if !valid {
        return Err(anyhow!(
            "invalid type for tool argument {}: expected {}",
            name,
            expected_type
        )
        .into());
    }

    Ok(())
}
fn render_object_template(
    template: Option<&Value>,
    args: &Value,
) -> Result<Option<Vec<(String, String)>>> {
    let Some(Value::Object(object)) = template else {
        return Ok(None);
    };

    let mut rendered = Vec::with_capacity(object.len());
    for (key, value) in object {
        rendered.push((key.clone(), render_scalar_template(value, args)?));
    }

    Ok(Some(rendered))
}

/// 递归渲染 HTTP body 的 JSON 模板。
///
/// ⚠️ JSON body 是有类型的，不能在渲染阶段一律转成字符串：
/// - 字符串值若**正好是一个完整 `{{args.<key>}}` 占位符**，直接返回 args 的原始
///   JSON 值（数字 / 布尔 / 对象 / 数组 / null 均保型）；
/// - 混排文本（如 `"room-{{args.id}}"`）才按字符串模板拼接。
///
/// URL / query / Shell `args_template` 仍走 `render_string_template`（它们本身就是
/// 字符串通道）。
fn render_value_template(value: &Value, args: &Value) -> Result<Value> {
    match value {
        Value::String(s) => {
            if let Some(key) = s
                .strip_prefix("{{args.")
                .and_then(|rest| rest.strip_suffix("}}"))
                && !key.is_empty()
                && let Some(value) = args.as_object().and_then(|object| object.get(key))
            {
                return Ok(value.clone());
            }
            Ok(Value::String(render_string_template(s, args)?))
        }
        Value::Array(items) => items
            .iter()
            .map(|item| render_value_template(item, args))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        Value::Object(object) => object
            .iter()
            .map(|(key, value)| Ok((key.clone(), render_value_template(value, args)?)))
            .collect::<Result<Map<String, Value>>>()
            .map(Value::Object),
        value => Ok(value.clone()),
    }
}

fn render_scalar_template(value: &Value, args: &Value) -> Result<String> {
    match render_value_template(value, args)? {
        Value::String(s) => Ok(s),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err(anyhow!("http query/header template must render to scalar").into()),
    }
}

pub(crate) fn render_string_template(template: &str, args: &Value) -> Result<String> {
    let mut rendered = template.to_string();
    if let Value::Object(object) = args {
        for (key, value) in object {
            let placeholder = format!("{{{{args.{}}}}}", key);
            let replacement = match value {
                Value::String(s) => s.clone(),
                Value::Number(number) => number.to_string(),
                Value::Bool(value) => value.to_string(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            rendered = rendered.replace(&placeholder, &replacement);
        }
    }

    if rendered.contains("{{") {
        return Err(anyhow!("unresolved or unsupported http template placeholder").into());
    }

    Ok(rendered)
}

fn validate_config(config: &HttpToolConfig) -> Result<()> {
    // 壳级：子命令非空 / 命名合法 / 组内唯一 / 各自 schema 可出站
    common::models::validate_action_specs(&config.action_specs())
        .map_err(|msg| anyhow!("{msg}"))?;

    for action in &config.actions {
        validate_action(config, action)?;
    }

    validate_allowed_status_codes(config.allowed_status_codes.as_ref())?;
    timeout(config)?;
    response_max_bytes(config)?;
    crate::pkg::credential::validate_requirements(
        &config.credential_requirements,
        common::models::CredentialRequirementScope::HttpTool,
    )?;
    common::config::validate_injection_templates("header_injections", &config.header_injections)
        .map_err(|msg| anyhow!("{msg}"))?;
    for name in config.header_injections.keys() {
        HeaderName::from_str(name).map_err(|_| anyhow!("invalid http header name"))?;
    }
    common::config::validate_http_header_collisions(config).map_err(|msg| anyhow!("{msg}"))?;

    Ok(())
}

/// 单个子命令的配置校验（方法白名单 / URL 边界 / 模板 / 敏感名 / JSON Pointer）
fn validate_action(config: &HttpToolConfig, action: &HttpAction) -> Result<()> {
    if action.method.trim().is_empty() {
        return Err(anyhow!("http tool method is required").into());
    }

    parse_supported_method(&action.method)?;

    if action.url.trim().is_empty() {
        return Err(anyhow!("http tool url is required").into());
    }

    validate_url_template_boundary(&action.url)?;
    validate_supported_placeholders(&action.url)?;
    validate_fixed_target_policy(config, &action.url)?;
    validate_header_template_object(action.headers.as_ref())?;
    validate_scalar_template_object("query", action.query.as_ref())?;
    validate_no_sensitive_template_keys("query", action.query.as_ref())?;
    validate_body_template(action.body.as_ref())?;
    validate_response_json_pointer(action.response_json_pointer.as_deref())?;

    Ok(())
}

/// 敏感注入名（`authorization` / `cookie` / `x-...-token` …）的值必须**全部来自
/// 调用参数占位符**；字面量密钥不允许写进工具配置，只能走 `credential_requirements`
/// 注入（D15 收口，2026-12-15 口径：名可以敏感，值不能是字面量）。
fn validate_no_sensitive_template_keys(field_name: &str, template: Option<&Value>) -> Result<()> {
    let Some(Value::Object(object)) = template else {
        return Ok(());
    };

    for (key, value) in object {
        common::models::validate_sensitive_template_key(key, value)
            .map_err(|msg| anyhow!("http {field_name}: {msg}"))?;
    }

    Ok(())
}

fn validate_body_template(template: Option<&Value>) -> Result<()> {
    let Some(template) = template else {
        return Ok(());
    };

    match template {
        Value::String(value) => validate_supported_placeholders(value),
        Value::Array(items) => {
            for item in items {
                validate_body_template(Some(item))?;
            }
            Ok(())
        }
        Value::Object(object) => {
            for (key, value) in object {
                if key.contains("{{") {
                    return Err(
                        anyhow!("http body template keys must not contain placeholders").into(),
                    );
                }
                validate_body_template(Some(value))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_allowed_status_codes(codes: Option<&Vec<u16>>) -> Result<()> {
    let Some(codes) = codes else {
        return Ok(());
    };
    if codes.is_empty() {
        return Err(anyhow!("http allowed_status_codes must not be empty").into());
    }
    if codes.iter().any(|code| !(100..=599).contains(code)) {
        return Err(anyhow!("http allowed_status_codes must be valid HTTP status codes").into());
    }
    Ok(())
}

fn validate_response_json_pointer(pointer: Option<&str>) -> Result<()> {
    let Some(pointer) = pointer else {
        return Ok(());
    };
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(anyhow!("http response_json_pointer must be a valid JSON pointer").into());
    }
    Ok(())
}

fn validate_fixed_target_policy(config: &HttpToolConfig, url_template: &str) -> Result<()> {
    let parseable_url = url_template_with_placeholder_sentinels(url_template)?;
    let parsed = Url::parse(&parseable_url).map_err(|_| anyhow!("invalid http tool url"))?;
    let host = normalize_domain(
        parsed
            .host_str()
            .ok_or_else(|| anyhow!("http url host is required"))?,
    );

    if let Some(blocked_domains) = &config.blocked_domains
        && blocked_domains
            .iter()
            .any(|domain| domain_matches(&host, domain))
    {
        return Err(anyhow!("blocked http domain").into());
    }

    if let Some(allowed_domains) = &config.allowed_domains
        && !allowed_domains
            .iter()
            .any(|domain| domain_matches(&host, domain))
    {
        return Err(anyhow!("http domain is not allowed").into());
    }

    if is_local_network_host(&host) && config.allow_local_network != Some(true) {
        return Err(anyhow!("local network http target requires allow_local_network=true").into());
    }

    Ok(())
}

fn url_template_with_placeholder_sentinels(url_template: &str) -> Result<String> {
    let mut output = String::with_capacity(url_template.len());
    let mut rest = url_template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            return Err(anyhow!("unresolved or unsupported http template placeholder").into());
        };
        output.push_str("placeholder");
        rest = &after_start[end + 2..];
    }
    output.push_str(rest);
    Ok(output)
}

fn validate_scalar_template_object(field_name: &str, template: Option<&Value>) -> Result<()> {
    let Some(template) = template else {
        return Ok(());
    };

    let Value::Object(object) = template else {
        if template.is_null() {
            return Ok(());
        }
        return Err(anyhow!("http {} template must be an object", field_name).into());
    };

    for (key, value) in object {
        if key.contains("{{") {
            return Err(anyhow!(
                "http {} template keys must not contain placeholders",
                field_name
            )
            .into());
        }
        match value {
            Value::String(template) => {
                validate_supported_placeholders(template)?;
            }
            Value::Number(_) | Value::Bool(_) | Value::Null => {}
            _ => {
                return Err(anyhow!("http {} template values must be scalar", field_name).into());
            }
        }
    }

    Ok(())
}

/// HTTP headers 改为纯静态模板：不再支持 `{{args.*}}` 占位符（动态头走 header_injections）。
fn validate_header_template_object(template: Option<&Value>) -> Result<()> {
    let Some(template) = template else {
        return Ok(());
    };
    if template.is_null() {
        return Ok(());
    }
    common::config::validate_static_header_templates(template).map_err(|msg| anyhow!("{msg}"))?;
    let Value::Object(object) = template else {
        return Err(anyhow!("http headers template must be an object").into());
    };
    for (key, value) in object {
        HeaderName::from_str(key).map_err(|_| anyhow!("invalid http header name"))?;
        if let Value::String(text) = value {
            HeaderValue::from_str(text).map_err(|_| anyhow!("invalid http header value"))?;
        }
    }
    Ok(())
}

pub(crate) fn validate_supported_placeholders(template: &str) -> Result<()> {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            return Err(anyhow!("unresolved or unsupported http template placeholder").into());
        };
        let placeholder = &after_start[..end];
        if placeholder.trim() != placeholder
            || !placeholder.starts_with("args.")
            || placeholder.len() <= "args.".len()
        {
            return Err(anyhow!("unresolved or unsupported http template placeholder").into());
        }
        rest = &after_start[end + 2..];
    }

    if rest.contains("}}") {
        return Err(anyhow!("unresolved or unsupported http template placeholder").into());
    }

    Ok(())
}

/// 解析工具配置的请求超时（区间外报错，校验规则由 http 基建统一定义）
fn timeout(config: &HttpToolConfig) -> Result<Duration> {
    let timeout_ms = config.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(anyhow!(
            "invalid http timeout_ms: {} (must be 1..={})",
            timeout_ms,
            MAX_TIMEOUT_MS
        )
        .into());
    }

    Ok(Duration::from_millis(timeout_ms))
}

fn response_max_bytes(config: &HttpToolConfig) -> Result<usize> {
    let max_bytes = config
        .response_max_bytes
        .unwrap_or(DEFAULT_RESPONSE_MAX_BYTES);
    if max_bytes == 0 || max_bytes > HARD_RESPONSE_MAX_BYTES {
        return Err(anyhow!(
            "invalid http response_max_bytes: {} (must be 1..={})",
            max_bytes,
            HARD_RESPONSE_MAX_BYTES
        )
        .into());
    }

    Ok(max_bytes)
}

// Re-export common constants for backward compatibility
pub use crate::pkg::tool_registry::tool_security::{
    DEFAULT_RESPONSE_MAX_BYTES, DEFAULT_TIMEOUT_MS, HARD_RESPONSE_MAX_BYTES, MAX_TIMEOUT_MS,
};

#[cfg(test)]
#[path = "http_tests.rs"]
mod http_tests;
