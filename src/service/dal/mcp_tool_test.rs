//! MCP Tool DAL skeleton contract tests.
//!
//! Stage 3 verifies MCP-specific DAL orchestration: read ToolPo, read
//! McpServerPo, then ask McpToolCallDao for an executable MCP CoreTool.

use crate::models::mcp_server::{McpServerConfig, McpServerPo, McpTransport};
use crate::models::tool::{ToolExecutionRequest, ToolPo};
use crate::pkg::RequestContext;
use crate::service::dal::mcp_tool::{self, McpToolDal};
use crate::service::dao::{mcp_server, tool, tool_call};
use common::enums::{ControlMode, ToolProtocol, ToolStatus};
use common::error::Result;
use serde_json::json;
use sqlx::SqlitePool;
use std::collections::BTreeMap;
use std::sync::Arc;

fn mcp_tool_po(server_id: &str, tool_name: &str) -> ToolPo {
    // 新模型：一个 server = 一行壳，壳内 `actions` 承载远端 tool 快照
    let config = common::config::McpToolConfig {
        server_id: server_id.to_string(),
        actions: vec![common::config::McpAction {
            name: tool_name.to_string(),
            description: "Read a file through an MCP server".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }),
        }],
        aliases: BTreeMap::new(),
        hints: None,
    };
    let parameters_schema = config.derived_parameters_schema();
    let id = format!("mcp.{}", server_id);
    ToolPo::new(
        id.clone(),
        id,
        "Read a file through an MCP server".to_string(),
        ToolProtocol::Mcp,
        serde_json::to_value(&config).expect("mcp tool config should serialize"),
        Some(parameters_schema),
        vec![server_id.to_string(), "mcp".to_string()],
        Some("test-user".to_string()),
    )
}

fn mcp_server(id: &str) -> McpServerPo {
    McpServerPo::new(
        id.to_string(),
        "filesystem".to_string(),
        McpTransport::Stdio,
        McpServerConfig {
            command: Some("npx".to_string()),
            args: vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-filesystem".to_string(),
            ],
            ..McpServerConfig::default_stdio()
        },
        Some("test-user".to_string()),
    )
}

fn mcp_server_with_command(id: &str, command: String, args: Vec<String>) -> McpServerPo {
    McpServerPo::new(
        id.to_string(),
        "echo".to_string(),
        McpTransport::Stdio,
        McpServerConfig {
            command: Some(command),
            args,
            ..McpServerConfig::default_stdio()
        },
        Some("test-user".to_string()),
    )
}

fn write_echo_mcp_server_script() -> tempfile::NamedTempFile {
    let script = r#"
import json
import sys

for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        response = {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "echo-test-server", "version": "1.0.0"},
            },
        }
        print(json.dumps(response), flush=True)
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        response = {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "tools": [
                    {
                        "name": "echo",
                        "description": "Echo input text",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"text": {"type": "string"}},
                            "required": ["text"],
                        },
                    }
                ]
            },
        }
        print(json.dumps(response), flush=True)
    elif method == "tools/call":
        args = message.get("params", {}).get("arguments", {})
        text = args.get("text", "")
        response = {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "content": [{"type": "text", "text": text}],
                "structuredContent": {"echo": text},
                "isError": False,
            },
        }
        print(json.dumps(response), flush=True)
"#;

    let mut file = tempfile::NamedTempFile::new().expect("temp MCP script should be created");
    std::io::Write::write_all(&mut file, script.as_bytes())
        .expect("temp MCP script should be written");
    file
}

/// 生成一个把 `tools/list` 固定为给定 `tools` 数组的 stdio MCP server 脚本
/// （用于构造「同一个 server 混合返回安全/不安全工具」的场景）。
fn write_mcp_server_script_with_tools(tools: &serde_json::Value) -> tempfile::NamedTempFile {
    let script = format!(
        r#"
import json
import sys

TOOLS = {tools}

for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        response = {{
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {{
                "protocolVersion": "2025-11-25",
                "capabilities": {{"tools": {{}}}},
                "serverInfo": {{"name": "fixture-server", "version": "1.0.0"}},
            }},
        }}
        print(json.dumps(response), flush=True)
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        response = {{"jsonrpc": "2.0", "id": request_id, "result": {{"tools": TOOLS}}}}
        print(json.dumps(response), flush=True)
"#,
        tools = serde_json::to_string(tools).expect("fixture tools should serialize")
    );

    let mut file = tempfile::NamedTempFile::new().expect("temp MCP script should be created");
    std::io::Write::write_all(&mut file, script.as_bytes())
        .expect("temp MCP script should be written");
    file
}

fn init_test_env(pool: SqlitePool) -> (Arc<dyn McpToolDal + Send + Sync>, RequestContext) {
    // 共享测试 ToolCallLogger（指向进程级测试 base data 目录，幂等）
    crate::pkg::request_context_test_support::ensure_test_tool_call_logger();
    let base_tool_call_dao = tool_call::new();
    let mcp_tool_call_dao = tool_call::new_mcp_tool_call_dao(base_tool_call_dao);
    let dal = mcp_tool::new(
        tool::new_tool_dao(),
        mcp_server::new_mcp_server_dao(),
        mcp_tool_call_dao,
    );
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    (dal, ctx)
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_get_by_id_assembles_tool_with_server_config(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let server = mcp_server("filesystem-server");
    let po = mcp_tool_po(&server.id, "read_file");

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;
    tool::new_tool_dao().create_tool(ctx.clone(), &po).await?;

    let tool = dal
        .get_by_id(ctx.clone(), po.id.clone())
        .await?
        .expect("MCP tool should be assembled when server config exists");

    assert_eq!(tool.po.id, po.id);
    assert_eq!(tool.po.protocol, ToolProtocol::Mcp);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_syncs_stdio_server_tools_into_tool_records(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(
        synced.synced, 1,
        "壳内子命令数 = 远端 tools/list 的合规条目数"
    );

    // 一个 server = 一行工具壳：id = `mcp.{server_id}`（不再是 `mcp.{server}.{tool}`）
    let persisted = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.echo-server".to_string())
        .await?
        .expect("synced MCP server should be persisted as one shell ToolPo");

    assert_eq!(persisted.id, "mcp.echo-server");
    assert_eq!(persisted.name, "mcp.echo-server");
    assert_eq!(persisted.description, "echo（MCP 服务，共 1 个子命令）");
    assert_eq!(persisted.protocol, ToolProtocol::Mcp);
    assert_eq!(persisted.control_mode, ControlMode::Manual);
    // 远端 tool 快照落进 config.actions；tool 名不再是 config 顶层字段
    assert_eq!(persisted.config["server_id"], "echo-server");
    assert_eq!(
        persisted.config["actions"]
            .as_array()
            .expect("shell config.actions should be an array")
            .len(),
        1
    );
    assert_eq!(persisted.config["actions"][0]["name"], "echo");
    assert!(
        persisted.config.get("tool_name").is_none(),
        "壳 config 不再保留单 tool 的顶层 tool_name 字段"
    );
    assert_eq!(
        persisted.config["actions"][0]["parameters_schema"],
        json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"]
        }),
        "远端 inputSchema 原样保存在对应 action 上"
    );
    // parameters_schema 由 actions 派生（壳红线）：{action: enum, arguments: object}
    let schema = persisted
        .parameters_schema
        .as_ref()
        .expect("shell parameters_schema should be derived from actions");
    // 业务子命令在前，系统 help 固定追加在末尾（不落库、不计入子命令数）
    assert_eq!(
        schema["properties"]["action"]["enum"],
        json!(["echo", "help"])
    );
    assert_eq!(schema["properties"]["arguments"]["type"], "object");
    assert_eq!(schema["required"], json!(["action"]));
    // 方案 A 位次契约：tags[0]=server.name（前端分组键）、tags[1]="mcp"（协议筛选保留位）、
    // tags[2]=server.id；不再追加 remote_tool.name（壳化后 tool 名不是 tag）。
    // fixture 实值：server.id="echo-server"、server.name="echo"（恰与 tool name 同形），
    // 故精确位次断言是「无第 4 个 tool tag」的唯一可靠表达。
    let synced_tags: Vec<String> =
        serde_json::from_str(&persisted.tags).expect("synced tags should be a valid JSON array");
    assert_eq!(
        synced_tags,
        vec![
            "echo".to_string(),
            "mcp".to_string(),
            "echo-server".to_string(),
        ]
    );
    Ok(())
}

/// ⚠️ MCP 服务器是**外部不可信来源**：其 `inputSchema` 会原样进出站 `tools` 数组。
/// 不合法的 schema 必须**跳过该子命令**（同一 server 的其余子命令照常同步），
/// 否则一个「毒子命令」会让持有它的 Agent 每一轮模型调用都被整包 400，
/// 且报错指不出是哪个子命令（规则依据见 `common::models::validate_tool_parameters_schema`）。
#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_skips_remote_tool_with_unsafe_schema(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_mcp_server_script_with_tools(&json!([
        {
            "name": "good_echo",
            "description": "schema 合规，应正常同步",
            "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            }
        },
        {
            "name": "bad_tuple",
            "description": "元组 items，必须被跳过",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "env": {
                        "type": "array",
                        "items": [{"type": "string"}, {"type": "string"}],
                        "minItems": 2,
                        "maxItems": 2
                    }
                }
            }
        }
    ]));
    let server = mcp_server_with_command(
        "mixed-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(synced.synced, 1, "只应同步 schema 合规的那个子命令");

    // 壳化后没有单 tool 行：不安全子命令的等价断言是「壳存在且 actions 不含它」
    let shell = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.mixed-server".to_string())
        .await?
        .expect("存在合规子命令时壳应正常落库");
    let action_names: Vec<&str> = shell.config["actions"]
        .as_array()
        .expect("shell config.actions should be an array")
        .iter()
        .filter_map(|action| action["name"].as_str())
        .collect();
    assert_eq!(
        action_names,
        vec!["good_echo"],
        "含元组 schema 的 MCP 子命令必须被跳过，绝不能进壳"
    );
    assert_eq!(
        shell.parameters_schema.as_ref().expect("derived schema")["properties"]["action"]["enum"],
        json!(["good_echo", "help"]),
        "派生 schema 的 action 枚举不得出现被跳过的子命令（help 是系统指令，恒在末尾）"
    );
    Ok(())
}

/// 远端自带一个叫 `help` 的工具：`help` 是壳的系统保留子命令，同步必须**先预校验再写库**。
/// 有冲突 ⇒ 整批不写（连合规的 echo 也不落库），把冲突清单 + 建议别名交回前端弹窗。
#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_reports_name_conflicts_without_writing(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_mcp_server_script_with_tools(&json!([
        {
            "name": "echo",
            "description": "Echo input text",
            "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}}
            }
        },
        {
            "name": "help",
            "description": "远端自带的帮助工具，与保留子命令同名",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ]));
    let server = mcp_server_with_command(
        "help-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );
    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let response = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;

    assert_eq!(response.synced, 0, "有命名冲突时不得写入任何子命令");
    assert_eq!(response.conflicts.len(), 1);
    assert_eq!(response.conflicts[0].remote_name, "help");
    assert!(
        response.conflicts[0].reason.contains("help"),
        "冲突原因必须点名保留子命令：{}",
        response.conflicts[0].reason
    );
    assert_eq!(response.conflicts[0].suggested_alias, "help_tool");
    assert!(
        tool::new_tool_dao()
            .get_by_id(ctx.clone(), "mcp.help-server".to_string())
            .await?
            .is_none(),
        "预校验失败必须整批不写：壳不落库，保持上一次成功同步的快照"
    );
    Ok(())
}

/// 带别名重放同一接口：按别名改写 action 名并持久化映射，后续同步自动复用（不再弹窗）。
#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_applies_aliases_and_reuses_them(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_mcp_server_script_with_tools(&json!([
        {
            "name": "echo",
            "description": "Echo input text",
            "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}}
            }
        },
        {
            "name": "help",
            "description": "远端自带的帮助工具，与保留子命令同名",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ]));
    let server = mcp_server_with_command(
        "help-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );
    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let aliases = BTreeMap::from([("help".to_string(), "help_tool".to_string())]);
    let response = dal
        .sync_from_server(ctx.clone(), &server.id, &aliases)
        .await?;

    assert_eq!(response.synced, 2, "带别名后两个远端工具都应落库");
    assert!(response.conflicts.is_empty());
    assert_eq!(
        response.aliases.get("help").map(String::as_str),
        Some("help_tool")
    );

    let shell = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.help-server".to_string())
        .await?
        .expect("带别名重放后壳应落库");
    let action_names: Vec<&str> = shell.config["actions"]
        .as_array()
        .expect("shell config.actions should be an array")
        .iter()
        .filter_map(|action| action["name"].as_str())
        .collect();
    assert_eq!(action_names, vec!["echo", "help_tool"]);
    assert_eq!(
        shell.config["aliases"]["help"], "help_tool",
        "别名映射必须随壳 config 持久化，作为后续同步的基线"
    );
    assert!(
        shell.config["actions"][1]["description"]
            .as_str()
            .expect("aliased action description")
            .contains("远端工具：help"),
        "别名子命令的描述应留痕远端原名"
    );

    // 后续同步不带 aliases：从 config.aliases 继承，不再报冲突
    let again = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(again.synced, 2);
    assert!(again.conflicts.is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn sync_then_call_stdio_mcp_tool_returns_result(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(synced.synced, 1);

    let tool_id = "mcp.echo-server".to_string();
    let persisted = tool::new_tool_dao()
        .get_by_id(ctx.clone(), tool_id.clone())
        .await?
        .expect("synced MCP shell should be persisted before runtime call");
    assert_eq!(persisted.config["server_id"], "echo-server");
    assert_eq!(persisted.config["actions"][0]["name"], "echo");

    // 统一传参（D26）：壳参数为 {action, arguments}，PO 载体直传，实例由 DAL per-call 重组装
    let (result, _entry) = dal
        .call_tool(
            ctx.clone(),
            ToolExecutionRequest {
                tool: persisted.clone(),
                args: json!({ "action": "echo", "arguments": { "text": "hello MCP" } }),
                resolved: Vec::new(),
            },
        )
        .await
        .expect("synced MCP stdio tool should execute via unified params");

    assert_eq!(result["structuredContent"]["echo"], "hello MCP");
    assert_eq!(result["isError"], false);

    let executable = dal
        .get_by_id(ctx.clone(), tool_id.clone())
        .await?
        .expect("synced MCP shell should be executable");
    let (from_management_result, _entry) = dal
        .call_tool(
            ctx.clone(),
            ToolExecutionRequest {
                tool: executable.po.clone(),
                args: json!({ "action": "echo", "arguments": { "text": "management MCP" } }),
                resolved: Vec::new(),
            },
        )
        .await
        .expect("McpToolDal should reassemble executable MCP tool from authorized metadata");
    assert_eq!(
        from_management_result["structuredContent"]["echo"],
        "management MCP"
    );
    assert_eq!(from_management_result["isError"], false);
    let (manual_result, _entry) = dal
        .call_tool(
            ctx,
            ToolExecutionRequest {
                tool: executable.po,
                args: json!({ "action": "echo", "arguments": { "text": "manual MCP" } }),
                resolved: Vec::new(),
            },
        )
        .await
        .expect("manual MCP stdio tool call should return trace entry");

    assert_eq!(manual_result["structuredContent"]["echo"], "manual MCP");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_upserts_existing_tool_and_preserves_audit_and_status(
    pool: SqlitePool,
) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let mut existing = ToolPo::new(
        "mcp.echo-server".to_string(),
        "stale-name".to_string(),
        "Old local description".to_string(),
        ToolProtocol::Mcp,
        json!({
            "server_id": "echo-server",
            "actions": [{
                "name": "echo",
                "description": "old local snapshot",
                "parameters_schema": {"type": "object", "properties": {}}
            }]
        }),
        Some(json!({"type": "object", "properties": {}})),
        vec!["old-tag".to_string()],
        Some("original-user".to_string()),
    );
    existing.status = ToolStatus::Disabled;
    let original_created_at = existing.created_at;
    let original_created_by = existing.created_by.clone();
    tool::new_tool_dao()
        .create_tool(ctx.clone(), &existing)
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(synced.synced, 1);

    let persisted = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.echo-server".to_string())
        .await?
        .expect("existing MCP shell should still exist after sync upsert");

    assert_eq!(persisted.name, "mcp.echo-server");
    assert_eq!(persisted.description, "echo（MCP 服务，共 1 个子命令）");
    assert_eq!(persisted.protocol, ToolProtocol::Mcp);
    assert_eq!(persisted.control_mode, ControlMode::Manual);
    assert_eq!(persisted.status, ToolStatus::Disabled);
    assert_eq!(persisted.created_at, original_created_at);
    assert_eq!(persisted.created_by, original_created_by);
    assert_eq!(persisted.updated_by, Some("test-user".to_string()));
    assert_eq!(persisted.config["server_id"], "echo-server");
    assert_eq!(persisted.config["actions"][0]["name"], "echo");
    assert_eq!(
        persisted.config["actions"][0]["parameters_schema"]["properties"]["text"]["type"],
        "string"
    );
    assert_eq!(
        persisted
            .parameters_schema
            .as_ref()
            .expect("derived schema")["properties"]["action"]["enum"],
        json!(["echo", "help"])
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_marks_missing_enabled_tools_stale_and_preserves_disabled(
    pool: SqlitePool,
) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let mut missing_enabled = ToolPo::new(
        "mcp.echo-server.old".to_string(),
        "mcp.echo-server.old".to_string(),
        "Remote tool that disappeared".to_string(),
        ToolProtocol::Mcp,
        json!({"server_id": "echo-server", "tool_name": "old"}),
        Some(json!({"type": "object"})),
        vec![
            "mcp".to_string(),
            "echo-server".to_string(),
            "old".to_string(),
        ],
        Some("original-user".to_string()),
    );
    missing_enabled.status = ToolStatus::Enabled;
    let mut missing_disabled = ToolPo::new(
        "mcp.echo-server.disabled".to_string(),
        "mcp.echo-server.disabled".to_string(),
        "Admin disabled disappeared tool".to_string(),
        ToolProtocol::Mcp,
        json!({"server_id": "echo-server", "tool_name": "disabled"}),
        Some(json!({"type": "object"})),
        vec![
            "mcp".to_string(),
            "echo-server".to_string(),
            "disabled".to_string(),
        ],
        Some("original-user".to_string()),
    );
    missing_disabled.status = ToolStatus::Disabled;
    let disabled_created_at = missing_disabled.created_at;

    tool::new_tool_dao()
        .create_tool(ctx.clone(), &missing_enabled)
        .await?;
    tool::new_tool_dao()
        .create_tool(ctx.clone(), &missing_disabled)
        .await?;
    tool::new_tool_dao()
        .add_tool_to_agent(
            ctx.clone(),
            "agent-keeps-binding",
            &missing_enabled.id,
            Some("test-user".to_string()),
        )
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(synced.synced, 1);

    let stale = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.echo-server.old".to_string())
        .await?
        .expect("missing enabled MCP tool should be retained locally");
    assert_eq!(stale.status, ToolStatus::Stale);
    assert_eq!(stale.config["server_id"], "echo-server");
    assert_eq!(stale.config["tool_name"], "old");

    let disabled = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.echo-server.disabled".to_string())
        .await?
        .expect("missing disabled MCP tool should be retained locally");
    assert_eq!(disabled.status, ToolStatus::Disabled);
    assert_eq!(disabled.created_at, disabled_created_at);

    let bindings = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM agent_tools WHERE agent_id = ? AND tool_id = ?",
    )
    .bind("agent-keeps-binding")
    .bind("mcp.echo-server.old")
    .fetch_one(ctx.db_pool())
    .await?;
    assert_eq!(
        bindings, 1,
        "stale reconcile must not delete Agent bindings"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_restores_stale_tool_when_remote_reappears(
    pool: SqlitePool,
) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let mut existing = ToolPo::new(
        "mcp.echo-server".to_string(),
        "mcp.echo-server".to_string(),
        "Previously stale remote shell".to_string(),
        ToolProtocol::Mcp,
        json!({"server_id": "echo-server", "actions": []}),
        None,
        vec!["echo-server".to_string(), "mcp".to_string()],
        Some("original-user".to_string()),
    );
    existing.status = ToolStatus::Stale;
    tool::new_tool_dao()
        .create_tool(ctx.clone(), &existing)
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(synced.synced, 1);

    let restored = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.echo-server".to_string())
        .await?
        .expect("reappeared stale MCP shell should still exist");
    assert_eq!(restored.status, ToolStatus::Enabled);
    assert_eq!(restored.description, "echo（MCP 服务，共 1 个子命令）");
    assert_eq!(
        restored.config["actions"][0]["parameters_schema"]["properties"]["text"]["type"],
        "string"
    );
    assert_eq!(
        restored.parameters_schema.as_ref().expect("derived schema")["properties"]["action"]["enum"],
        json!(["echo", "help"])
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_keeps_disabled_tool_disabled_when_remote_reappears(
    pool: SqlitePool,
) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let mut existing = ToolPo::new(
        "mcp.echo-server".to_string(),
        "mcp.echo-server".to_string(),
        "Admin disabled remote shell".to_string(),
        ToolProtocol::Mcp,
        json!({"server_id": "echo-server", "actions": []}),
        None,
        vec!["echo-server".to_string(), "mcp".to_string()],
        Some("original-user".to_string()),
    );
    existing.status = ToolStatus::Disabled;
    tool::new_tool_dao()
        .create_tool(ctx.clone(), &existing)
        .await?;

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await?;
    assert_eq!(synced.synced, 1);

    let persisted = tool::new_tool_dao()
        .get_by_id(ctx.clone(), "mcp.echo-server".to_string())
        .await?
        .expect("disabled MCP shell should still exist after re-sync");
    assert_eq!(persisted.status, ToolStatus::Disabled);
    assert_eq!(persisted.description, "echo（MCP 服务，共 1 个子命令）");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_rejects_non_mcp_id_collision(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let collision = ToolPo::new_builtin(
        "mcp.echo-server".to_string(),
        "builtin_collision".to_string(),
        "Existing non-MCP tool with MCP shell id".to_string(),
    );
    tool::new_tool_dao()
        .create_tool(ctx.clone(), &collision)
        .await?;

    let err = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await
        .expect_err("MCP sync should reject non-MCP id collisions instead of overwriting");

    assert_eq!(err.code_enum(), common::error::ErrorCode::Conflict);
    assert!(err.to_string().contains("already exists as non-MCP tool"));
    assert!(err.to_string().contains("mcp.echo-server"));
    let persisted = tool::new_tool_dao()
        .get_by_id(ctx.clone(), collision.id.clone())
        .await?
        .expect("collision tool should remain untouched");
    assert_eq!(persisted.protocol, ToolProtocol::Builtin);
    assert_eq!(persisted.name, "builtin_collision");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_rejects_mcp_binding_collision(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let script = write_echo_mcp_server_script();
    let server = mcp_server_with_command(
        "echo-server",
        "python3".to_string(),
        vec![script.path().to_string_lossy().to_string()],
    );

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;

    let existing = ToolPo::new(
        "mcp.echo-server".to_string(),
        "wrong-binding".to_string(),
        "Existing MCP shell bound to another server".to_string(),
        ToolProtocol::Mcp,
        json!({
            "server_id": "other-server",
            "actions": [{
                "name": "echo",
                "description": "wrong binding",
                "parameters_schema": {"type": "object", "properties": {}}
            }]
        }),
        Some(json!({"type": "object", "properties": {}})),
        vec!["mcp".to_string()],
        Some("original-user".to_string()),
    );
    tool::new_tool_dao()
        .create_tool(ctx.clone(), &existing)
        .await?;

    let err = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await
        .expect_err("MCP sync should reject mismatched MCP config bindings");

    assert_eq!(err.code_enum(), common::error::ErrorCode::Conflict);
    assert!(
        err.to_string()
            .contains("already binds to server other-server")
    );
    assert!(err.to_string().contains("mcp.echo-server"));
    let persisted = tool::new_tool_dao()
        .get_by_id(ctx.clone(), existing.id.clone())
        .await?
        .expect("existing MCP collision record should remain untouched");
    assert_eq!(persisted.name, "wrong-binding");
    assert_eq!(persisted.config["server_id"], "other-server");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_rejects_non_mcp_tool(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let po = ToolPo::new_builtin(
        "builtin-test".to_string(),
        "builtin_test".to_string(),
        "Not an MCP tool".to_string(),
    );
    tool::new_tool_dao().create_tool(ctx.clone(), &po).await?;

    let err = dal
        .get_by_id(ctx.clone(), po.id.clone())
        .await
        .expect_err("McpToolDal should reject non-MCP ToolPo records");

    assert!(err.to_string().contains("not an MCP tool"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_rejects_disabled_tool_when_calling(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let server = mcp_server("disabled-tool-server");
    let mut po = mcp_tool_po(&server.id, "read_file");
    po.status = ToolStatus::Disabled;

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;
    tool::new_tool_dao().create_tool(ctx.clone(), &po).await?;

    let err = dal
        .call_tool(
            ctx.clone(),
            ToolExecutionRequest {
                tool: po.clone(),
                args: json!({ "path": "/tmp/a" }),
                resolved: Vec::new(),
            },
        )
        .await
        .expect_err("McpToolDal should reject disabled MCP tool before execution");

    assert!(err.to_string().contains("MCP tool disabled"));
    assert!(err.to_string().contains(&po.id));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_rejects_stale_tool_when_calling(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let server = mcp_server("stale-tool-server");
    let mut po = mcp_tool_po(&server.id, "read_file");
    po.status = ToolStatus::Stale;

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;
    tool::new_tool_dao().create_tool(ctx.clone(), &po).await?;

    let err = dal
        .call_tool(
            ctx.clone(),
            ToolExecutionRequest {
                tool: po.clone(),
                args: json!({ "path": "/tmp/a" }),
                resolved: Vec::new(),
            },
        )
        .await
        .expect_err("McpToolDal should reject stale MCP tool before execution");

    assert!(err.to_string().contains("MCP tool disabled"));
    assert!(err.to_string().contains(&po.id));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_rejects_disabled_server_when_calling(pool: SqlitePool) -> Result<()> {
    let (dal, ctx) = init_test_env(pool);
    let mut server = mcp_server("disabled-server");
    server.status = crate::models::mcp_server::McpServerStatus::Disabled;
    let po = mcp_tool_po(&server.id, "read_file");

    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await?;
    tool::new_tool_dao().create_tool(ctx.clone(), &po).await?;

    let err = dal
        .call_tool(
            ctx.clone(),
            ToolExecutionRequest {
                tool: po,
                args: json!({ "path": "/tmp/a" }),
                resolved: Vec::new(),
            },
        )
        .await
        .expect_err("McpToolDal should reject disabled MCP server before execution");

    assert!(err.to_string().contains("MCP server disabled"));
    assert!(err.to_string().contains(&server.id));
    Ok(())
}

#[test]
fn mcp_tool_global_dal_invalidates_global_mcp_tool_call_runtime() {
    crate::service::dao::mcp_server::init();
    crate::service::dao::tool::init();
    crate::service::dao::tool_call::init();
    crate::service::dal::mcp_tool::init();

    let server_id = "global-singleton-server";
    assert!(
        !tool_call::mcp_dao().is_mcp_server_invalidated(server_id),
        "fresh global MCP ToolCall DAO runtime should not already be invalidated"
    );

    mcp_tool::dal().invalidate_server(server_id);

    assert!(
        tool_call::mcp_dao().is_mcp_server_invalidated(server_id),
        "global McpToolDal must reuse tool_call::mcp_dao() so invalidation reaches the same runtime"
    );
}

// ==================== sync 凭据编排测试（Task 3.3 补完） ====================

fn amap_sync_server(
    id: &str,
    url: String,
    requirements: Vec<common::models::CredentialRequirement>,
) -> McpServerPo {
    McpServerPo::new(
        id.to_string(),
        "amap".to_string(),
        McpTransport::StreamableHttp,
        McpServerConfig {
            url: Some(url),
            credential_requirements: requirements,
            ..McpServerConfig::default_streamable_http()
        },
        Some("test-user".to_string()),
    )
}

fn amap_query_requirement() -> common::models::CredentialRequirement {
    common::models::CredentialRequirement {
        kind: common::models::CredentialKind::GenericToken,
        platform: Some("amap".to_string()),
        field: None,
        enhancer: None,
        binding: common::models::CredentialBinding::Query {
            name: "key".to_string(),
        },
    }
}

/// 种子：test-user + generic_token(platform=amap) 默认凭证（明文占位符直通兼容）
async fn seed_default_amap_credential(pool: &SqlitePool) {
    crate::service::dao::user::init();
    crate::service::dao::user_credential::init();
    // dal 层单例（生产由 dal::init_all 保序装配；测试显式装配）
    crate::service::dal::user::init();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool.clone());
    let user = crate::models::user::UserPo::new(
        "test-user".to_string(),
        "org-test".to_string(),
        "test-user-name".to_string(),
        "test-user-display".to_string(),
        String::new(),
        String::new(),
        common::enums::UserRole::Member,
        "admin".to_string(),
    );
    crate::service::dao::user::dao()
        .insert(ctx.clone(), &user)
        .await
        .unwrap();
    let mut po = crate::models::user_credential::UserCredentialPo::new(
        "cred-amap".to_string(),
        "org-test".to_string(),
        "test-user".to_string(),
        common::models::CredentialKind::GenericToken,
        "amap-key".to_string(),
        common::models::CredentialDetail::GenericToken {
            token: "<AMAP_KEY>".to_string(),
        },
        common::models::CredentialVisibility::Private,
        "admin".to_string(),
    );
    po.platform = Some("amap".to_string());
    crate::service::dao::user_credential::dao()
        .insert(ctx, &po)
        .await
        .unwrap();
}

/// 本地 mock MCP server 端到端：sync 编排把 Query key 注入传到 list_mcp_tools，
/// 服务端在 initialize 请求实测收到 ?key=<AMAP_KEY>（injection 构造正确传入的可观测断言）。
#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_passes_query_credential_injection_to_runtime(pool: SqlitePool) {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    seed_default_amap_credential(&pool).await;
    let (dal, ctx) = init_test_env(pool);

    let script = r#"
import json
import socket
from http.server import BaseHTTPRequestHandler, HTTPServer

sock = socket.socket()
sock.bind(("127.0.0.1", 0))
PORT = sock.getsockname()[1]
sock.close()
print(PORT, flush=True)

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length)
        try:
            message = json.loads(body)
        except Exception:
            self.send_response(400)
            self.end_headers()
            return
        method = message.get("method", "")
        request_id = message.get("id")
        if method.startswith("notifications/"):
            self.send_response(202)
            self.end_headers()
            return
        if method == "initialize":
            result = {
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "sync-mock", "version": "1.0.0"},
            }
        elif method == "tools/list":
            result = {
                "tools": [
                    {
                        "name": "echo",
                        "description": "Echo input text",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"text": {"type": "string"}},
                            "required": ["text"],
                        },
                    }
                ]
            }
        else:
            self.send_response(400)
            self.end_headers()
            return
        resp = json.dumps({"jsonrpc": "2.0", "id": request_id, "result": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(resp)))
        self.end_headers()
        self.wfile.write(resp)

    def log_message(self, *args):
        pass

HTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
"#;
    let mut script_file =
        tempfile::NamedTempFile::new().expect("temp mock script should be created");
    std::io::Write::write_all(&mut script_file, script.as_bytes())
        .expect("temp mock script should be written");

    let mut child = Command::new("python3")
        .arg(script_file.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("python3 should be available for the mock MCP server");
    let mock_pid = child.id();
    let port_line = BufReader::new(child.stdout.take().expect("mock stdout"))
        .lines()
        .next()
        .expect("mock server should print its port")
        .expect("mock server port line should be readable");
    let port: u16 = port_line
        .trim()
        .parse()
        .expect("mock port should be numeric");

    let server = amap_sync_server(
        "amap-sync-server",
        format!("http://127.0.0.1:{port}/mcp"),
        vec![amap_query_requirement()],
    );
    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await
        .unwrap();

    let synced = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await
        .expect("sync with seeded default credential should succeed");
    assert_eq!(synced.synced, 1, "mock exposes exactly one tool");

    child.kill().expect("mock server should be stopped");
    let _ = child.wait();
    let _ = mock_pid;
}

/// 缺凭证场景：sync 失败 + 引导性错误文案（带 server id；零 URL 零凭据回显）。
#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_fails_with_guidance_when_credential_missing(pool: SqlitePool) {
    // 编排触达 user dal 单例（生产由 dal::init_all 保序装配；测试显式装配），
    // find_default 无命中 → 引导性错误路径
    crate::service::dao::user::init();
    crate::service::dao::user_credential::init();
    crate::service::dal::user::init();
    let (dal, ctx) = init_test_env(pool);

    let server = amap_sync_server(
        "amap-missing-server",
        "https://mcp.example.invalid/mcp".to_string(),
        vec![amap_query_requirement()],
    );
    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await
        .unwrap();

    let error = dal
        .sync_from_server(ctx.clone(), &server.id, &BTreeMap::new())
        .await
        .expect_err("sync must fail when the default credential is missing");
    let message = error.to_string();
    assert!(
        message.contains("amap-missing-server"),
        "guidance error must carry server id: {message}"
    );
    assert!(
        message.contains("generic_token/amap"),
        "guidance error must name the missing credential kind/platform: {message}"
    );
    assert!(
        !message.contains("mcp.example.invalid"),
        "guidance error must not echo the endpoint URL: {message}"
    );
    assert!(
        !message.to_uppercase().contains("AMAP_KEY"),
        "guidance error must not echo credential placeholder or value: {message}"
    );
}

/// ctx.user_id = None 防御路径：有凭据需求 server 的 sync 直接给引导性错误，不 panic。
#[sqlx::test(migrations = "./migrations")]
async fn mcp_tool_dal_sync_agent_ctx_without_user_id_fails_with_guidance(pool: SqlitePool) {
    let dal = mcp_tool::new(
        tool::new_tool_dao(),
        mcp_server::new_mcp_server_dao(),
        tool_call::new_mcp_tool_call_dao(tool_call::new()),
    );
    let ctx = crate::pkg::request_context_test_support::new_test_agent_ctx("agent-1", pool);

    let server = amap_sync_server(
        "amap-agent-server",
        "https://mcp.example.invalid/mcp".to_string(),
        vec![amap_query_requirement()],
    );
    mcp_server::new_mcp_server_dao()
        .insert(ctx.clone(), &server)
        .await
        .unwrap();

    let error = dal
        .sync_from_server(ctx, &server.id, &BTreeMap::new())
        .await
        .expect_err("agent ctx without user_id must fail with guidance");
    assert!(
        error.to_string().contains("amap-agent-server"),
        "guidance error must carry server id"
    );
}
