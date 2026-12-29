use super::*;
use crate::models::tool::{CoreTool, Tool, ToolExecutionResult, ToolPo};
use crate::pkg::RequestContext;
use crate::service::domain::runtime::soma::SomaRun;
use crate::service::domain::runtime::soma_business::test_support::test_ctx;
use serde_json::json;
use std::sync::Mutex;

#[derive(Clone)]
struct FakeCoreTool {
    po: ToolPo,
}

#[async_trait]
impl CoreTool for FakeCoreTool {
    async fn call(&self, _ctx: RequestContext, _args: Value) -> common::error::Result<Value> {
        Ok(json!({}))
    }

    fn po(&self) -> &ToolPo {
        &self.po
    }
}

fn tool(id: &str) -> Tool {
    let po = ToolPo {
        id: id.to_string(),
        name: format!("Display {id}"),
        ..Default::default()
    };
    Tool {
        our_tool: Box::new(FakeCoreTool { po: po.clone() }),
        po,
        search_match: None,
        stats: None,
    }
}

struct FakeRunner {
    calls: Mutex<Vec<(String, Value)>>,
    fail: bool,
    result: Value,
}

#[async_trait]
impl ToolRunner for FakeRunner {
    async fn run(
        &self,
        _ctx: RequestContext,
        tool: &Tool,
        args: Value,
    ) -> Result<ToolExecutionResult> {
        self.calls.lock().unwrap().push((tool.po.id.clone(), args));
        if self.fail {
            return Err(common::error::Error::tool_call_failed("boom"));
        }
        Ok(ToolExecutionResult::new(
            self.result.clone(),
            tool.po.id.clone(),
            "trace-1".into(),
        ))
    }
}

fn assert_result(
    signal: OrganismSignal,
    expected_id: &str,
    expected_content: &str,
    expected_error: bool,
) {
    match signal {
        OrganismSignal::ToolResult {
            call_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(call_id, expected_id);
            assert_eq!(content, expected_content);
            assert_eq!(is_error, expected_error);
        }
        other => panic!("期望 ToolResult，实际: {other:?}"),
    }
}

#[tokio::test]
async fn execute_resolves_wire_name_and_maps_result_to_signal() {
    let tools = Arc::new(AgentTools::new(vec![tool("echo_tool")]));
    let descriptors = tools.descriptors();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].name, "echo_tool");
    assert!(tools.resolve("echo_tool").is_some());
    assert!(tools.resolve("echo tool").is_none());

    let runner = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        fail: false,
        result: json!({"ok": true}),
    });
    let port = RuntimeToolPort::new(tools, runner.clone());
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let call = OrganismSignal::tool_call("c1", "echo_tool", json!({"q": "x"}));
    assert!(port.supports(&call));

    let result = port
        .execute(&run, call)
        .await
        .expect("执行不应报错")
        .expect("应返回结果信号");
    assert_result(result, "c1", &format!("{}", json!({"ok": true})), false);
    assert_eq!(
        runner.calls.lock().unwrap().as_slice(),
        &[("echo_tool".to_string(), json!({"q": "x"}))]
    );
}

#[tokio::test]
async fn unknown_tool_returns_error_result_without_running() {
    let runner = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        fail: false,
        result: json!({"ok": true}),
    });
    let port = RuntimeToolPort::new(
        Arc::new(AgentTools::new(vec![tool("echo_tool")])),
        runner.clone(),
    );
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let result = port
        .execute(&run, OrganismSignal::tool_call("c2", "missing", json!({})))
        .await
        .expect("执行不应报错")
        .expect("应返回结果信号");
    assert_result(result, "c2", "Error: tool missing not found", true);
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn runner_failure_is_reported_as_error_result() {
    let runner = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        fail: true,
        result: json!({"ok": true}),
    });
    let port = RuntimeToolPort::new(
        Arc::new(AgentTools::new(vec![tool("echo_tool")])),
        runner.clone(),
    );
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let result = port
        .execute(
            &run,
            OrganismSignal::tool_call("c3", "echo_tool", json!({})),
        )
        .await
        .expect("执行不应报错")
        .expect("应返回结果信号");
    match result {
        OrganismSignal::ToolResult {
            call_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(call_id, "c3");
            assert!(
                content.starts_with("Error: "),
                "内容应带 Error 前缀: {content}"
            );
            assert!(is_error);
        }
        other => panic!("期望 ToolResult，实际: {other:?}"),
    }
}

/// 产出型工具（建产物 / 建附件）成功返回 → ToolResult 带 produced（final 正文查漏补缺的原料）
#[tokio::test]
async fn producer_tool_result_carries_produced_resource() {
    let runner = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        fail: false,
        result: json!({"id": "art_1", "name": "报告"}),
    });
    let port = RuntimeToolPort::new(
        Arc::new(AgentTools::new(vec![tool("create_text_artifact")])),
        runner.clone(),
    );
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let result = port
        .execute(
            &run,
            OrganismSignal::tool_call("c4", "create_text_artifact", json!({})),
        )
        .await
        .expect("执行不应报错")
        .expect("应返回结果信号");
    match result {
        OrganismSignal::ToolResult {
            call_id, produced, ..
        } => {
            assert_eq!(call_id, "c4");
            assert_eq!(
                produced.len(),
                1,
                "产出型工具应带一条 produced: {produced:?}"
            );
            assert_eq!(produced[0].scheme, "artifact");
            assert_eq!(produced[0].id, "art_1");
            assert_eq!(produced[0].name, "报告");
        }
        other => panic!("期望 ToolResult，实际: {other:?}"),
    }
}

/// 反例：非产出型工具即便返回里带 id/name 也不产 produced；失败结果同样不产
#[tokio::test]
async fn non_producer_tool_and_failure_carry_no_produced_resource() {
    let runner = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        fail: false,
        result: json!({"id": "art_1", "name": "报告"}),
    });
    let port = RuntimeToolPort::new(
        Arc::new(AgentTools::new(vec![tool("echo_tool")])),
        runner.clone(),
    );
    let run = SomaRun::new("agent-1", "awaken", test_ctx().await);
    let result = port
        .execute(
            &run,
            OrganismSignal::tool_call("c5", "echo_tool", json!({})),
        )
        .await
        .expect("执行不应报错")
        .expect("应返回结果信号");
    match result {
        OrganismSignal::ToolResult { produced, .. } => {
            assert!(
                produced.is_empty(),
                "非产出型工具不应产 produced: {produced:?}"
            );
        }
        other => panic!("期望 ToolResult，实际: {other:?}"),
    }

    let failing = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        fail: true,
        result: json!({"id": "art_1", "name": "报告"}),
    });
    let port = RuntimeToolPort::new(
        Arc::new(AgentTools::new(vec![tool("create_text_artifact")])),
        failing,
    );
    let result = port
        .execute(
            &run,
            OrganismSignal::tool_call("c6", "create_text_artifact", json!({})),
        )
        .await
        .expect("执行不应报错")
        .expect("应返回结果信号");
    match result {
        OrganismSignal::ToolResult {
            is_error, produced, ..
        } => {
            assert!(is_error);
            assert!(produced.is_empty(), "失败结果不应产 produced: {produced:?}");
        }
        other => panic!("期望 ToolResult，实际: {other:?}"),
    }
}
