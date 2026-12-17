use super::HttpToolConfig;
use crate::models::tool::ToolPo;
use crate::pkg::tool_registry::ToolRegistry;
use common::enums::tool::ControlMode;
use common::enums::{ToolProtocol, ToolStatus};
use serde_json::json;
use sqlx::sqlite::SqlitePoolOptions;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

/// 壳级共享字段（不进子命令，且不可被子命令覆盖）
const SHELL_LEVEL_KEYS: [&str; 9] = [
    "hints",
    "timeout_ms",
    "response_max_bytes",
    "allowed_status_codes",
    "allowed_domains",
    "blocked_domains",
    "allow_local_network",
    "credential_requirements",
    "header_injections",
];

/// 子命令参数 schema：原单 endpoint 形态的 ToolPo 入参约束，现为 `run` 子命令自己的 schema
fn http_action_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string" },
            "limit": { "type": "integer" }
        },
        "required": ["query"]
    })
}

/// 把「单 endpoint 形态」的 JSON 包成壳配置：壳内只有一个名为 `run` 的子命令。
///
/// 请求侧字段（method / url / headers / query / body / response_json_pointer）
/// 落进子命令，共享项（超时/上限/状态码/SSRF 边界/凭据声明）留在壳层。
fn shell_config(config: serde_json::Value) -> serde_json::Value {
    let source = config
        .as_object()
        .cloned()
        .expect("http test config must be a JSON object");
    let mut shell = serde_json::Map::new();
    let mut action = serde_json::Map::new();
    for (key, value) in source {
        if SHELL_LEVEL_KEYS.contains(&key.as_str()) {
            shell.insert(key, value);
        } else {
            action.insert(key, value);
        }
    }
    action.insert("action".to_string(), json!("run"));
    action.insert("description".to_string(), json!(""));
    action
        .entry("parameters_schema".to_string())
        .or_insert_with(http_action_schema);
    shell.insert(
        "actions".to_string(),
        json!([serde_json::Value::Object(action)]),
    );
    serde_json::Value::Object(shell)
}

/// 壳调用参数：`{action, arguments}`
fn shell_args(arguments: serde_json::Value) -> serde_json::Value {
    json!({ "action": "run", "arguments": arguments })
}

fn http_tool_po(config: serde_json::Value) -> ToolPo {
    let mut po = ToolPo::new(
        "github_search_repositories".to_string(),
        "github_search_repositories".to_string(),
        "Search GitHub repositories by query".to_string(),
        ToolProtocol::Http,
        shell_config(config),
        Some(json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["run"] },
                "arguments": { "type": "object" }
            },
            "required": ["action"]
        })),
        vec!["github".to_string(), "search".to_string()],
        Some("test".to_string()),
    );
    po.status = ToolStatus::Enabled;
    po
}

/// 系统 `help` 子命令：完全本地渲染，不发起网络请求（即使目标 URL 不可达也必须可用）
#[tokio::test]
async fn http_shell_help_is_rendered_locally() {
    let tool = super::create_tool(http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search"
    })))
    .expect("valid http shell should create a tool");

    let directory = tool
        .call(
            test_ctx().await,
            json!({ "action": common::models::HELP_ACTION }),
        )
        .await
        .expect("help must not require network");
    assert_eq!(directory["action_count"], 1);
    assert_eq!(directory["actions"][0]["action"], "run");
    assert_eq!(directory["truncated"], false);

    let detail = tool
        .call(
            test_ctx().await,
            json!({
                "action": common::models::HELP_ACTION,
                "arguments": { "action": "run" }
            }),
        )
        .await
        .expect("help with action should return the full schema");
    assert_eq!(detail["action"], "run");
    assert_eq!(
        detail["parameters_schema"]["properties"]["query"]["type"],
        "string"
    );

    let missing = tool
        .call(
            test_ctx().await,
            json!({
                "action": common::models::HELP_ACTION,
                "arguments": { "action": "nope" }
            }),
        )
        .await;
    assert!(missing.is_err(), "unknown help target should be rejected");
}

async fn test_ctx() -> crate::pkg::request_context::RequestContext {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
}

#[test]
fn http_tool_po_defaults_to_manual_control_mode() {
    let po = ToolPo::new(
        String::new(),
        "default-manual-http-tool".to_string(),
        "HTTP tool should default to manual control mode".to_string(),
        ToolProtocol::Http,
        json!({
            "method": "GET",
            "url": "https://api.example.com/search"
        }),
        None,
        Vec::new(),
        Some("test".to_string()),
    );

    assert_eq!(po.control_mode, ControlMode::Manual);
}

#[test]
fn http_tool_config_roundtrips_from_tool_po_config() {
    let config_json = json!({
        "method": "GET",
        "url": "https://api.github.com/search/repositories",
        "headers": {
            "Accept": "application/vnd.github+json"
        },
        "query": {
            "q": "{{args.query}}",
            "per_page": "{{args.limit}}"
        },
        "body": null,
        "timeout_ms": 10_000,
        "response_max_bytes": 65_536,
        "allowed_status_codes": [200],
        "response_json_pointer": "/items",
        "allowed_domains": ["api.github.com"],
        "blocked_domains": ["localhost", "127.0.0.1"],
        "allow_local_network": false
    });

    let po = http_tool_po(config_json);
    let config: HttpToolConfig = serde_json::from_value(po.config.clone())
        .expect("ToolPo.config should deserialize into HttpToolConfig");

    let action = config
        .actions
        .first()
        .expect("shell config should carry the wrapped subcommand");
    assert_eq!(action.action, "run");
    assert_eq!(action.method, "GET");
    assert_eq!(action.url, "https://api.github.com/search/repositories");
    assert_eq!(config.timeout_ms, Some(10_000));
    assert_eq!(config.response_max_bytes, Some(65_536));
    assert_eq!(config.allowed_status_codes, Some(vec![200]));
    assert_eq!(action.response_json_pointer.as_deref(), Some("/items"));
    assert_eq!(
        config.allowed_domains,
        Some(vec!["api.github.com".to_string()])
    );
    assert_eq!(
        config.blocked_domains,
        Some(vec!["localhost".to_string(), "127.0.0.1".to_string()])
    );
    assert_eq!(config.allow_local_network, Some(false));
    assert_eq!(
        action.query.as_ref().expect("query template should exist")["q"],
        "{{args.query}}"
    );
}

#[test]
fn registry_creates_manual_http_core_tool_from_tool_po_config() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.github.com/search/repositories",
        "query": { "q": "{{args.query}}" },
        "timeout_ms": 5_000,
        "response_max_bytes": 16_384,
        "allowed_domains": ["api.github.com"]
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    assert_eq!(tool.po().protocol, ToolProtocol::Http);
    assert_eq!(tool.po().control_mode, ControlMode::Manual);
    assert_eq!(tool.po().name, "github_search_repositories");
}

#[test]
fn registry_uses_injected_http_protocol_factory() {
    use crate::models::tool::CoreTool;
    use crate::pkg::tool_registry::HttpToolFactory;
    use async_trait::async_trait;
    use common::error::Result;
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct DummyHttpTool {
        po: ToolPo,
    }

    #[async_trait]
    impl CoreTool for DummyHttpTool {
        async fn call(&self, _ctx: crate::pkg::RequestContext, _args: Value) -> Result<Value> {
            Ok(json!({ "ok": true }))
        }

        fn po(&self) -> &ToolPo {
            &self.po
        }
    }

    struct RecordingHttpFactory {
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl HttpToolFactory for RecordingHttpFactory {
        fn create(&self, po: ToolPo) -> Result<Box<dyn CoreTool>> {
            self.calls.lock().unwrap().push(po.id.clone());
            Ok(Box::new(DummyHttpTool { po }))
        }
    }

    let calls = Arc::new(Mutex::new(Vec::new()));
    let registry = ToolRegistry::with_http_factory(Arc::new(RecordingHttpFactory {
        calls: calls.clone(),
    }));
    let po = http_tool_po(json!({
        "method": "GET"
    }));

    let tool = registry
        .create_tool(po)
        .expect("registry should delegate HTTP construction to injected factory");

    assert_eq!(tool.po().protocol, ToolProtocol::Http);
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &["github_search_repositories".to_string()]
    );
}

#[test]
fn registry_rejects_invalid_http_tool_config() {
    let po = http_tool_po(json!({
        "method": "GET"
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "missing required http url should not create an executable tool"
    );
}

#[test]
fn registry_rejects_unsupported_http_method() {
    let po = http_tool_po(json!({
        "method": "DELETE",
        "url": "https://api.github.com/repos/owner/repo",
        "allowed_domains": ["api.github.com"]
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP runtime should only support explicitly reviewed GET/POST methods for now"
    );
}

#[test]
fn registry_rejects_unsupported_http_url_scheme_at_config_time() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "ftp://api.example.com/search"
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP config validation should reject non-http(s) URL schemes before persistence/runtime"
    );
}

#[test]
fn registry_rejects_http_url_userinfo_at_config_time() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://user:placeholder-value@api.example.com/search"
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP config validation should reject URL userinfo because it can contain credentials"
    );
}

#[test]
fn registry_rejects_invalid_http_timeout_bounds() {
    let registry = ToolRegistry::default();

    let zero_timeout = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "timeout_ms": 0
    }));
    assert!(
        registry.create_tool(zero_timeout).is_none(),
        "HTTP config validation should reject zero timeout"
    );

    let huge_timeout = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "timeout_ms": 600_001
    }));
    assert!(
        registry.create_tool(huge_timeout).is_none(),
        "HTTP config validation should reject timeout above hard limit"
    );
}

#[test]
fn registry_rejects_malformed_fixed_url_and_invalid_header_names() {
    let registry = ToolRegistry::default();

    let malformed_url = http_tool_po(json!({
        "method": "GET",
        "url": "https://api example.com/search"
    }));
    assert!(
        registry.create_tool(malformed_url).is_none(),
        "HTTP config validation should reject malformed fixed URLs before persistence/runtime"
    );

    let invalid_header_name = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": {
            "bad header": "value"
        }
    }));
    assert!(
        registry.create_tool(invalid_header_name).is_none(),
        "HTTP config validation should reject invalid fixed header names before persistence/runtime"
    );
}

#[test]
fn registry_rejects_local_blocked_and_disallowed_fixed_targets_at_config_time() {
    let registry = ToolRegistry::default();

    let localhost = http_tool_po(json!({
        "method": "GET",
        "url": "http://localhost:1/search"
    }));
    assert!(
        registry.create_tool(localhost).is_none(),
        "HTTP config validation should reject localhost targets before persistence/runtime unless explicitly allowed"
    );

    let loopback_ip = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search"
    }));
    assert!(
        registry.create_tool(loopback_ip).is_none(),
        "HTTP config validation should reject loopback IP targets before persistence/runtime unless explicitly allowed"
    );

    let blocked_host = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "blocked_domains": ["example.com"]
    }));
    assert!(
        registry.create_tool(blocked_host).is_none(),
        "HTTP config validation should reject fixed hosts matched by blocked_domains"
    );

    let disallowed_host = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "allowed_domains": ["api.allowed.example"]
    }));
    assert!(
        registry.create_tool(disallowed_host).is_none(),
        "HTTP config validation should reject fixed hosts outside allowed_domains"
    );

    let malformed_authority_with_path_placeholder = http_tool_po(json!({
        "method": "GET",
        "url": "https://api example.com/search/{{args.query}}"
    }));
    assert!(
        registry
            .create_tool(malformed_authority_with_path_placeholder)
            .is_none(),
        "HTTP config validation should parse fixed scheme/authority even when path/query placeholders exist"
    );
}

#[test]
fn registry_rejects_whitespace_template_placeholder_form() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search/{{ args.query }}"
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP config validation should reject placeholder forms that runtime will not render"
    );
}

#[test]
fn registry_rejects_invalid_http_body_status_and_pointer_config() {
    let registry = ToolRegistry::default();

    let unsupported_body_placeholder = http_tool_po(json!({
        "method": "POST",
        "url": "https://api.example.com/search",
        "body": {
            "value": "{{runtime.value}}"
        }
    }));
    assert!(
        registry.create_tool(unsupported_body_placeholder).is_none(),
        "HTTP config validation should reject unsupported body placeholders before persistence/runtime"
    );

    let empty_status_codes = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "allowed_status_codes": []
    }));
    assert!(
        registry.create_tool(empty_status_codes).is_none(),
        "HTTP config validation should reject empty allowed_status_codes"
    );

    let invalid_status_code = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "allowed_status_codes": [99]
    }));
    assert!(
        registry.create_tool(invalid_status_code).is_none(),
        "HTTP config validation should reject invalid HTTP status codes"
    );

    let invalid_json_pointer = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "response_json_pointer": "items/0"
    }));
    assert!(
        registry.create_tool(invalid_json_pointer).is_none(),
        "HTTP config validation should reject invalid response_json_pointer"
    );
}

#[test]
fn registry_rejects_invalid_http_header_and_query_template_shapes() {
    let registry = ToolRegistry::default();

    let non_object_headers = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": "not-an-object"
    }));
    assert!(
        registry.create_tool(non_object_headers).is_none(),
        "HTTP config validation should reject non-object headers"
    );

    let non_scalar_query = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "query": {
            "filter": { "token": "placeholder-value" }
        }
    }));
    assert!(
        registry.create_tool(non_scalar_query).is_none(),
        "HTTP config validation should reject non-scalar query values before runtime"
    );

    let templated_header_name = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": {
            "X-{{args.query}}": "value"
        }
    }));
    assert!(
        registry.create_tool(templated_header_name).is_none(),
        "HTTP config validation should reject template placeholders in header/query keys"
    );
}

#[test]
fn registry_rejects_http_response_max_bytes_over_hard_limit() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.github.com/search/repositories",
        "response_max_bytes": 10 * 1024 * 1024 + 1,
        "allowed_domains": ["api.github.com"]
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP runtime should reject response_max_bytes above the global hard limit"
    );
}

#[test]
fn registry_rejects_http_response_max_bytes_zero() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.github.com/search/repositories",
        "response_max_bytes": 0,
        "allowed_domains": ["api.github.com"]
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP runtime should reject zero response_max_bytes"
    );
}

#[test]
fn registry_rejects_url_template_placeholders_in_authority() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://{{args.host}}/search",
        "response_max_bytes": 4_096
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP tool URL authority must stay fixed and must not be controlled by model args"
    );
}

#[test]
fn registry_rejects_blocked_domain_before_network_request() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://localhost:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "blocked_domains": ["localhost"],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "blocked fixed domain should be rejected before persistence/runtime"
    );
}

#[test]
fn registry_rejects_local_network_by_default() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "literal local network targets should require explicit allow_local_network authorization before persistence/runtime"
    );
}

#[test]
fn registry_rejects_ipv4_mapped_ipv6_local_network_by_default() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://[::ffff:127.0.0.1]:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "IPv4-mapped IPv6 localhost should be rejected before persistence/runtime"
    );
}

#[test]
fn registry_rejects_ipv6_transition_addresses_by_default() {
    for url in [
        "http://[64:ff9b::c000:201]:1/search",
        "http://[2002:c000:0201::1]:1/search",
        "http://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]:1/search",
    ] {
        let po = http_tool_po(json!({
            "method": "GET",
            "url": url,
            "timeout_ms": 1_000,
            "response_max_bytes": 4_096
        }));

        let registry = ToolRegistry::default();
        assert!(
            registry.create_tool(po).is_none(),
            "IPv6 transition address {url} should require explicit allow_local_network before persistence/runtime"
        );
    }
}

#[tokio::test]
async fn http_core_tool_rejects_domain_that_resolves_to_local_network_by_default() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://localhost.localdomain:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let error = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect_err("domain resolving to local network should require explicit allow_local_network authorization");

    let message = error.to_string();
    assert!(
        message.contains("resolved local network http target requires allow_local_network=true"),
        "unexpected error message: {message}"
    );
}

#[test]
fn registry_rejects_shared_address_space_by_default() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://100.64.0.1:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "shared address space should be rejected before persistence/runtime"
    );
}

#[test]
fn registry_rejects_blocked_domain_with_trailing_dot() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://localhost.:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "blocked_domains": ["localhost"],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "blocked domain should be canonicalized before matching at config time"
    );
}

#[tokio::test]
async fn http_core_tool_rejects_schema_type_mismatch_before_network_request() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let error = tool
        .call(ctx, shell_args(json!({ "query": "rust", "limit": "3" })))
        .await
        .expect_err("schema type mismatch should be rejected before HTTP request");

    let message = error.to_string();
    assert!(
        message.contains("invalid type for tool argument limit"),
        "unexpected error message: {message}"
    );
}

#[tokio::test]
async fn http_core_tool_rejects_unresolved_template_placeholder() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search/{{args.missing}}",
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let error = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect_err("unresolved template placeholders should be rejected before HTTP request");

    let message = error.to_string();
    assert!(
        message.contains("unresolved or unsupported http template placeholder"),
        "unexpected error message: {message}"
    );
}

#[test]
fn render_value_template_preserves_arg_types_for_single_placeholders() {
    let args = json!({
        "room_id": 12345,
        "ratio": 1.5,
        "flag": true,
        "name": "abc",
        "nested": {"x": 1},
        "nil": null
    });
    let rendered = super::render_value_template(
        &json!({
            "room_id": "{{args.room_id}}",
            "ratio": "{{args.ratio}}",
            "flag": "{{args.flag}}",
            "name": "{{args.name}}",
            "nested": "{{args.nested}}",
            "nil": "{{args.nil}}",
            "label": "room-{{args.room_id}}",
            "multi": "{{args.room_id}}:{{args.flag}}",
            "literal": 7
        }),
        &args,
    )
    .expect("value template should render");

    assert_eq!(
        rendered,
        json!({
            "room_id": 12345,
            "ratio": 1.5,
            "flag": true,
            "name": "abc",
            "nested": {"x": 1},
            "nil": null,
            "label": "room-12345",
            "multi": "12345:true",
            "literal": 7
        }),
        "完整单占位符保留 args 的 JSON 类型；混排文本与字面量保持原语义"
    );
}

#[test]
fn registry_rejects_unsupported_template_placeholder_at_config_time() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search",
        "allow_local_network": true,
        "headers": {
            "X-Template": "{{runtime.value}}"
        },
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HTTP config validation should reject unsupported template placeholders before persistence/runtime"
    );
}

#[tokio::test]
async fn http_core_tool_does_not_follow_redirects_by_default() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/metadata\r\nContent-Length: 0\r\n\r\n",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/redirect", base_url),
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let error = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect_err("redirect response should not be followed by default");

    let message = error.to_string();
    assert!(
        message.contains("unexpected http status code: 302"),
        "unexpected error message: {message}"
    );

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    assert!(
        request.starts_with("GET /redirect "),
        "unexpected request line: {request:?}"
    );
}

#[tokio::test]
async fn http_core_tool_executes_get_request_against_registered_endpoint() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 29\r\n\r\n{\"items\":[{\"name\":\"ai_orz\"}]}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search", base_url),
        "query": {
            "q": "{{args.query}}",
            "per_page": "{{args.limit}}"
        },
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let result = tool
        .call(ctx, shell_args(json!({ "query": "rust", "limit": 3 })))
        .await
        .expect("HTTP core tool should execute GET request successfully");

    assert_eq!(result["status"], 200);
    assert_eq!(result["body"]["items"][0]["name"], "ai_orz");

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    assert!(
        request.starts_with("GET /search?q=rust&per_page=3 ")
            || request.starts_with("GET /search?per_page=3&q=rust "),
        "unexpected request line: {request:?}"
    );
}

#[tokio::test]
async fn http_core_tool_renders_url_template_and_validates_required_args() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/repos/{{{{args.owner}}}}/{{{{args.repo}}}}", base_url),
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let missing_arg_error = tool
        .call(ctx.clone(), shell_args(json!({ "owner": "openai" })))
        .await
        .expect_err("missing required schema args should be rejected before HTTP request");
    assert!(
        missing_arg_error
            .msg
            .contains("unknown tool argument: query"),
        "unexpected error message: {missing_arg_error}"
    );

    let result = tool
        .call(
            ctx,
            shell_args(json!({ "query": "unused", "owner": "openai", "repo": "codex" })),
        )
        .await
        .expect("HTTP core tool should render URL template successfully");

    assert_eq!(result["status"], 200);
    assert_eq!(result["body"]["ok"], true);
    assert_eq!(result["content_length"], 11);
    assert!(result["headers"].is_object());

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    assert!(
        request.starts_with("GET /repos/openai/codex "),
        "unexpected request line: {request:?}"
    );
}

#[tokio::test]
async fn http_core_tool_stops_reading_response_when_size_limit_is_exceeded() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 12\r\n\r\nhello world!",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/large", base_url),
        "timeout_ms": 5_000,
        "response_max_bytes": 5,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let error = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect_err("response larger than configured limit should be rejected");

    assert!(
        error.to_string().contains("http response too large"),
        "unexpected error message: {error}"
    );

    server_handle
        .join()
        .expect("test HTTP server thread should finish");
}

#[tokio::test]
async fn http_core_tool_redacts_rendered_url_from_request_errors() {
    let sensitive_value = "placeholder-value";
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search/{{args.token}}",
        "query": {
            "filter": "{{args.token}}"
        },
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let error = tool
        .call(
            ctx,
            shell_args(json!({ "query": "rust", "token": sensitive_value })),
        )
        .await
        .expect_err("connection failure should not expose rendered URL or secret args");

    let message = error.to_string();
    assert!(
        message.contains("http request failed"),
        "unexpected error message: {message}"
    );
    assert!(
        !message.contains(sensitive_value),
        "request error leaked rendered secret: {message}"
    );
    assert!(
        !message.contains("filter"),
        "request error leaked query key: {message}"
    );
    assert!(
        !message.contains("127.0.0.1"),
        "request error leaked target URL: {message}"
    );
}

#[tokio::test]
async fn http_core_tool_redacts_injected_header_value_from_errors() {
    let sensitive_value = "placeholder-value\n";
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "http://127.0.0.1:1/search",
        "header_injections": {
            "X-Test": "{{match.token}}"
        },
        "timeout_ms": 1_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool)
        .to_builder()
        .match_vars(std::collections::BTreeMap::from([(
            "token".to_string(),
            sensitive_value.to_string(),
        )]))
        .build();

    let error = tool
        .call(ctx, shell_args(json!({ "query": "x" })))
        .await
        .expect_err("invalid rendered header value should fail before network request");

    let message = error.to_string();
    assert!(
        message.contains("invalid http header value"),
        "unexpected error message: {message}"
    );
    assert!(
        !message.contains("placeholder-value"),
        "header error leaked rendered secret: {message}"
    );
}

#[tokio::test]
async fn http_core_tool_redacts_body_read_errors() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK
Content-Type: text/plain
Content-Length: 20

short",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search/{{{{args.query}}}}", base_url),
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http protocol ToolPo should create an executable HttpCoreTool");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    let sensitive_value = "placeholder-value";

    let error = tool
        .call(ctx, shell_args(json!({ "query": sensitive_value })))
        .await
        .expect_err("truncated body should fail with a redacted read error");

    let message = error.to_string();
    assert!(
        message.contains("http response read failed"),
        "unexpected error message: {message}"
    );
    assert!(
        !message.contains(sensitive_value),
        "body read error leaked rendered URL value: {message}"
    );
    assert!(
        !message.contains("127.0.0.1"),
        "body read error leaked target URL: {message}"
    );

    server_handle
        .join()
        .expect("test HTTP server thread should finish");
}

// ==================== Task 4.1：凭据需求配置期校验 ====================

#[test]
fn validate_rejects_sensitive_static_header() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": {
            "authorization": "Bearer x"
        }
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "static sensitive header names should be rejected: they must go through credential_requirements injection"
    );
}

#[test]
fn validate_accepts_match_header_injections() {
    // Headers 静态模板不再支持 {{args.*}}；动态敏感头改走 header_injections，
    // 支持 {{match.<key>}}（对局变量）与 {{args.<key>}}（本次调用入参，大脑直接调用用）。
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "header_injections": {
            "x-api-key": "{{match.k}}",
            "Cookie": "sid={{match.sid}}; X-CSRF-TOKEN={{match.csrf}}",
            "X-Suda-CSRF-Token": "{{match.csrf}}",
            "Authorization": "Bearer {{match.token}}",
            "X-Dynamic": "{{args.trace_id}}"
        }
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_some(),
        "match/args-variable header injections with purely dynamic values must be accepted"
    );

    let po_args = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "header_injections": {
            "Authorization": "Bearer {{args.token}}",
            "X-Mixed": "{{match.match_id}}-{{args.trace_id}}"
        }
    }));
    assert!(
        registry.create_tool(po_args).is_some(),
        "args-based dynamic headers must be accepted"
    );

    // 不支持的命名空间仍拒绝
    let po_unknown = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "header_injections": { "X-Token": "{{env.token}}" }
    }));
    assert!(
        registry.create_tool(po_unknown).is_none(),
        "unknown placeholder namespace must be rejected"
    );
}

#[test]
fn validate_rejects_http_header_name_collisions_between_sources() {
    let registry = ToolRegistry::default();

    // header_injections 与 credential_requirements 的 Header 绑定重名（大小写不同也拦截）
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "credential_requirements": [
            {
                "kind": "github_token",
                "binding": { "type": "header", "name": "authorization" }
            }
        ],
        "header_injections": {
            "Authorization": "Bearer {{match.token}}"
        }
    }));
    assert!(
        registry.create_tool(po).is_none(),
        "credential header and match injection must not target the same header"
    );

    // 静态 headers 与 header_injections 重名（大小写不同）
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": { "X-Test": "1" },
        "header_injections": { "x-test": "{{match.id}}" }
    }));
    assert!(
        registry.create_tool(po).is_none(),
        "static header and match injection must not target the same header"
    );

    // header_injections 内部仅大小写不同的重复键
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "header_injections": {
            "X-Test": "{{match.id}}",
            "x-test": "{{match.id}}"
        }
    }));
    assert!(
        registry.create_tool(po).is_none(),
        "case variants of the same injected header must be rejected"
    );

    // 不同 action 复用同名静态头是合法的，不应被误伤
    let config: common::config::HttpToolConfig = serde_json::from_value(json!({
        "actions": [
            {
                "action": "a",
                "method": "GET",
                "url": "https://api.example.com/a",
                "headers": { "Content-Type": "application/json" }
            },
            {
                "action": "b",
                "method": "GET",
                "url": "https://api.example.com/b",
                "headers": { "Content-Type": "application/json" }
            }
        ]
    }))
    .expect("valid multi-action config");
    assert!(
        common::config::validate_http_header_collisions(&config).is_ok(),
        "same static header across different actions must stay allowed"
    );
}

#[test]
fn validate_rejects_args_placeholder_in_headers() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": {
            "X-Test": "{{args.query}}"
        }
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "headers template no longer supports args placeholders"
    );
}

#[test]
fn validate_rejects_sensitive_injection_with_partial_literal() {
    // 只要残留字面量（这里是 `abc123`），就仍按静态密钥拒绝
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "header_injections": {
            "Cookie": "sid=abc123; csrf={{match.csrf}}"
        }
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "literal fragments in a sensitive value must stay rejected"
    );
}

#[test]
fn validate_rejects_sensitive_query() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "query": {
            "token": "v"
        }
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "is_sensitive_header applies to query keys as well"
    );
}

#[test]
fn validate_accepts_normal_headers() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": {
            "Content-Type": "application/json",
            "Accept": "application/json"
        }
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_some(),
        "non-sensitive header/query template keys should stay accepted"
    );
}

#[test]
fn validate_rejects_env_binding_for_http_tool() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "credential_requirements": [
            {
                "kind": "generic_token",
                "platform": "linear",
                "binding": { "type": "env", "name": "LINEAR_TOKEN" }
            }
        ]
    }));

    let registry = ToolRegistry::default();
    assert!(
        registry.create_tool(po).is_none(),
        "HttpTool scope only allows header/query bindings"
    );
}

// ==================== Task 4.1：凭据注入运行时 ====================

#[tokio::test]
async fn http_tool_injects_basic_auth_header() {
    use base64::Engine;

    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search", base_url),
        "query": {
            "q": "{{args.query}}"
        },
        "credential_requirements": [
            {
                "kind": "user_password",
                "platform": "test-service",
                "enhancer": "basic_auth",
                "binding": { "type": "header", "name": "Authorization" }
            },
            {
                "kind": "generic_token",
                "platform": "test-service",
                "binding": { "type": "query", "name": "api_key" }
            }
        ],
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let mut tool = registry
        .create_tool(po)
        .expect("Http tool with credential requirements should create an executable tool");

    let requirements = tool.credential_requirements();
    assert_eq!(requirements.len(), 2);

    let fetched = vec![
        crate::pkg::credential::FetchedCredential {
            credential_id: "cred-http-1".to_string(),
            detail: common::models::CredentialDetail::UserPassword {
                username: "alice".to_string(),
                password: "pw".to_string(),
            },
            attributes: Default::default(),
            already_decrypted: false,
        },
        crate::pkg::credential::FetchedCredential {
            credential_id: "cred-http-2".to_string(),
            detail: common::models::CredentialDetail::GenericToken {
                token: "ntn_secret".to_string(),
            },
            attributes: Default::default(),
            already_decrypted: false,
        },
    ];
    let resolved = crate::pkg::credential::resolve_requirements(&requirements, &fetched)
        .await
        .expect("resolve_requirements should derive injection values through the enhancer chain");
    tool.check(&resolved)
        .expect("check should store header/query injections");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let result = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect("HTTP core tool should execute with credential injection");

    assert_eq!(result["status"], 200);

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    let expected_basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("alice:pw")
    );
    assert!(
        request.contains(&format!("authorization: {expected_basic}")),
        "request should carry the Basic-auth injected header: {request:?}"
    );
    assert!(
        request.starts_with("GET /search?q=rust&api_key=ntn_secret ")
            || request.starts_with("GET /search?api_key=ntn_secret&q=rust "),
        "request line should append the injected query param after template rendering: {request:?}"
    );
}

#[tokio::test]
async fn http_tool_missing_credential_returns_guidance() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search", base_url),
        "credential_requirements": [
            {
                "kind": "generic_token",
                "platform": "test-service",
                "binding": { "type": "header", "name": "X-Api-Key" }
            }
        ],
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let mut tool = registry
        .create_tool(po)
        .expect("Http tool with credential requirements should create an executable tool");

    // 编排层缺凭据时在 domain 层直接返回引导（不进实例）；实例层空 resolved 软路径：
    // check 通过、实例注入为空，call 正常执行且不带注入头。
    tool.check(&[])
        .expect("empty resolved should pass the soft path");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("test sqlite pool should be created");
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);

    let result = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect("empty resolved should still execute the request without injections");

    assert_eq!(result["status"], 200);
    assert_eq!(result["body"]["ok"], true);

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    assert!(
        !request.to_ascii_lowercase().contains("x-api-key"),
        "no credential header should be injected on the empty-resolved soft path: {request:?}"
    );
}

#[tokio::test]
async fn http_tool_injects_match_header() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search", base_url),
        "query": { "q": "{{args.query}}" },
        "header_injections": {
            "Authorization": "Bearer {{match.token}}",
            "X-Match-Id": "{{match.match_id}}"
        },
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http tool with header injections should create");

    let ctx = test_ctx()
        .await
        .to_builder()
        .match_vars(std::collections::BTreeMap::from([
            ("token".to_string(), "t-123".to_string()),
            ("match_id".to_string(), "m-9".to_string()),
        ]))
        .build();
    let result = tool
        .call(ctx, shell_args(json!({ "query": "rust" })))
        .await
        .expect("match vars should render into headers");
    assert_eq!(result["status"], 200);

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("authorization: bearer t-123"), "{request:?}");
    assert!(lower.contains("x-match-id: m-9"), "{request:?}");
}

#[tokio::test]
async fn http_tool_injects_args_header_from_call_arguments() {
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search", base_url),
        "query": { "q": "{{args.query}}" },
        "header_injections": {
            "Authorization": "Bearer {{args.token}}",
            "X-Match-Id": "{{match.match_id}}"
        },
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allowed_status_codes": [200],
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http tool with args header injections should create");

    let ctx = test_ctx()
        .await
        .to_builder()
        .match_vars(std::collections::BTreeMap::from([(
            "match_id".to_string(),
            "m-9".to_string(),
        )]))
        .build();
    let result = tool
        .call(
            ctx,
            shell_args(json!({ "query": "rust", "token": "a-456" })),
        )
        .await
        .expect("args + match vars should render into headers");
    assert_eq!(result["status"], 200);

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("authorization: bearer a-456"), "{request:?}");
    assert!(lower.contains("x-match-id: m-9"), "{request:?}");
}

#[tokio::test]
async fn http_tool_skips_empty_injected_headers_and_surfaces_real_error() {
    // 同一工具内不同子命令不一定都需要完整的 header 集合：缺失 / 为空的注入变量
    // 应忽略该头继续发请求，让下游真实报错暴露出来，而不是被本地注入失败遮蔽。
    let (base_url, server_handle) = start_json_server(
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 25\r\n\r\n{\"error\":\"invalid_token\"}",
    );

    let po = http_tool_po(json!({
        "method": "GET",
        "url": format!("{}/search", base_url),
        "query": { "q": "{{args.query}}" },
        "header_injections": {
            "Authorization": "Bearer {{match.token}}",
            "X-Match-Id": "{{match.match_id}}",
            "X-Call-Token": "{{args.token}}"
        },
        "timeout_ms": 5_000,
        "response_max_bytes": 4_096,
        "allow_local_network": true
    }));

    let registry = ToolRegistry::default();
    let tool = registry
        .create_tool(po)
        .expect("Http tool with header injections should create");

    let ctx = test_ctx()
        .await
        .to_builder()
        .match_vars(std::collections::BTreeMap::from([(
            "match_id".to_string(),
            "m-9".to_string(),
        )]))
        .build();
    let error = tool
        .call(ctx, shell_args(json!({ "query": "rust", "token": "" })))
        .await
        .expect_err("downstream 401 must surface as the real error");
    let message = error.to_string();
    assert!(
        message.contains("401"),
        "real downstream error should surface: {message}"
    );
    assert!(
        !message.contains("match.token") && !message.contains("args.token"),
        "missing/empty injections must not mask the real error: {message}"
    );

    let request = server_handle
        .join()
        .expect("test HTTP server thread should finish");
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("x-match-id: m-9"), "{request:?}");
    assert!(
        !lower.contains("authorization"),
        "missing match variable header must be skipped, not sent as empty/Bearer-only: {request:?}"
    );
    assert!(
        !lower.contains("x-call-token"),
        "empty args header must be skipped: {request:?}"
    );
}

#[test]
fn http_tool_sensitive_header_rejected_at_config_time() {
    let po = http_tool_po(json!({
        "method": "GET",
        "url": "https://api.example.com/search",
        "headers": {
            "X-Api-Key": "static-value"
        }
    }));

    assert!(
        super::validate_tool_po_config(&po).is_err(),
        "management API validation should reject sensitive header names at config time"
    );
}

fn start_json_server(response: &'static str) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("test HTTP server should bind");
    let address = listener
        .local_addr()
        .expect("test HTTP server should expose local address");

    let handle = thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("test HTTP server should accept one request");
        let mut buffer = [0_u8; 1024];
        let size = stream
            .read(&mut buffer)
            .expect("test HTTP server should read request");
        stream
            .write_all(response.as_bytes())
            .expect("test HTTP server should write response");
        String::from_utf8_lossy(&buffer[..size]).to_string()
    });

    (format!("http://{}", address), handle)
}
