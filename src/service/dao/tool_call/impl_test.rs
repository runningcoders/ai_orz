//! ToolCallDao::execute 单元测试
//!
//! 覆盖 call_id 单一事实源机制：
//! - 自动生成 call_id 注入 ctx，日志文件名/进程条目/返回 JSON 全链路同值
//! - 业务指定 call_id 的幂等防重（Completed 直接返回 / Failed 允许重试）

use crate::models::tool::Tool;
use crate::pkg::request_context::RequestContext;
use crate::pkg::request_context_test_support::{
    ensure_test_base_data_path, ensure_test_tool_call_logger, new_test_ctx,
};
use crate::pkg::tool_registry::BuiltinToolFactory;
use crate::pkg::tool_registry::shell_exec::ShellExecToolFactory;
use crate::pkg::tool_tracing::entry::{ToolCallEntry, ToolCallStatus};
use crate::pkg::tool_tracing::logger::ToolCallLogger;
use crate::service::dao::tool_call::new;

fn make_shell_tool() -> Tool {
    let factory = ShellExecToolFactory;
    let po = factory.create_po();
    let our_tool = factory.create(po.clone());
    Tool {
        po,
        our_tool,
        search_match: None,
        stats: None,
    }
}

fn base_ctx() -> RequestContext {
    let pool = sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap();
    new_test_ctx("test-user", pool)
}

fn setup() {
    ensure_test_base_data_path();
    // shell_exec 内部依赖 config::get().base_data_path()
    let _ = crate::config::init();
    ensure_test_tool_call_logger();
}

#[cfg(unix)]
#[tokio::test]
async fn test_execute_injects_call_id_and_links_full_chain() {
    setup();
    let dao = new();
    let tool = make_shell_tool();
    let args = serde_json::json!({"command": "echo call-id-chain"});

    let (output, entry) = dao.execute(base_ctx(), &tool, args).await.unwrap();

    // 返回 JSON 的 call_id 与 entry 一致
    assert_eq!(
        output.get("call_id").and_then(|v| v.as_str()),
        Some(entry.call_id.as_str())
    );

    // 日志文件名主干 == call_id（按天分区目录 YYYYMMDD 下）
    let day_dir = chrono::Local::now().format("%Y%m%d").to_string();
    let log_path = ensure_test_base_data_path()
        .join("tools")
        .join("shell_exec")
        .join("logs")
        .join(&day_dir)
        .join(format!("{}.log", entry.call_id));
    assert!(log_path.exists(), "log file should be named by call_id");

    // 进程注册中心条目的 call_id 与 pid 关联一致
    let pid = output.get("pid").and_then(|v| v.as_u64()).unwrap() as u32;
    let proc_entry = crate::pkg::process::registry()
        .get(pid)
        .expect("process should be registered");
    assert_eq!(proc_entry.call_id, entry.call_id);

    crate::pkg::process::registry().remove(pid);
}

#[cfg(unix)]
#[tokio::test]
async fn test_execute_dedup_returns_history_for_completed() {
    setup();
    let dao = new();
    let tool = make_shell_tool();
    let args = serde_json::json!({"command": "echo dedup-ok"});
    let call_id = format!("dedup-{}", uuid::Uuid::now_v7());

    // 首次执行（业务指定 call_id）
    let ctx = base_ctx()
        .to_builder()
        .tool_call_id(call_id.clone())
        .build();
    let (output1, entry1) = dao.execute(ctx, &tool, args.clone()).await.unwrap();
    assert_eq!(entry1.call_id, call_id);
    let registered_count = crate::pkg::process::registry()
        .list()
        .iter()
        .filter(|e| e.call_id == call_id)
        .count();
    assert_eq!(registered_count, 1);

    // 模拟消费者落盘 JSONL
    ToolCallLogger::get().log_call(entry1.clone()).unwrap();

    // 同 call_id 再次调用 → 直接返回历史结果，不重复执行
    let ctx2 = base_ctx()
        .to_builder()
        .tool_call_id(call_id.clone())
        .build();
    let (output2, entry2) = dao.execute(ctx2, &tool, args).await.unwrap();
    assert_eq!(entry2.call_id, call_id);
    assert_eq!(
        entry2.metadata.get("deduplicated"),
        Some(&serde_json::Value::Bool(true))
    );
    assert_eq!(output2, output1);

    // 未重复执行：注册中心仍只有一条该 call_id 的进程记录
    let registered_count = crate::pkg::process::registry()
        .list()
        .iter()
        .filter(|e| e.call_id == call_id)
        .count();
    assert_eq!(registered_count, 1);

    if let Some(pid) = output1.get("pid").and_then(|v| v.as_u64()) {
        crate::pkg::process::registry().remove(pid as u32);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_execute_dedup_allows_retry_after_failed() {
    setup();
    let dao = new();
    let tool = make_shell_tool();
    let call_id = format!("retry-{}", uuid::Uuid::now_v7());

    // 手工写入一条 Failed 历史
    let failed_entry = ToolCallEntry {
        call_id: call_id.clone(),
        tool_id: "shell_exec".to_string(),
        tool_name: "shell_exec".to_string(),
        agent_id: None,
        task_id: None,
        project_id: None,
        started_at: 0,
        finished_at: 0,
        duration_ms: 0,
        input: serde_json::json!({}),
        output: None,
        error: Some("previous failure".to_string()),
        status: ToolCallStatus::Failed,
        metadata: serde_json::json!({}),
    };
    ToolCallLogger::get().log_call(failed_entry).unwrap();

    // 同 call_id 调用 → 失败历史不阻止重试，正常执行
    let ctx = base_ctx()
        .to_builder()
        .tool_call_id(call_id.clone())
        .build();
    let args = serde_json::json!({"command": "echo retry-ok"});
    let (output, entry) = dao.execute(ctx, &tool, args).await.unwrap();
    assert_eq!(entry.call_id, call_id);
    assert_eq!(entry.status, ToolCallStatus::Completed);
    assert!(entry.metadata.get("deduplicated").is_none());
    assert!(
        output
            .get("output")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains("retry-ok"))
    );

    if let Some(pid) = output.get("pid").and_then(|v| v.as_u64()) {
        crate::pkg::process::registry().remove(pid as u32);
    }
}

/// 出站 schema 必须显式声明 `internal_intent`：12 个内置工具带 `additionalProperties: false`，
/// 未声明的字段模型不敢填（填了也会被校验器拒），只靠提示词无法稳定生效。
#[test]
fn test_descriptor_declares_call_intent_property() {
    let tool = make_shell_tool();
    let descriptor = crate::models::cortex_types::ToolDescriptor::from(&tool);
    let props = descriptor.parameters["properties"]
        .as_object()
        .expect("parameters 必须是带 properties 的对象");
    assert!(
        props.contains_key(common::llm_schema::CALL_INTENT_KEY),
        "每个工具的描述符都要能承载调用附注"
    );
    assert_eq!(
        descriptor.parameters["additionalProperties"],
        serde_json::json!(false),
        "注入不得放宽原有约束"
    );
    // 业务参数不受影响
    assert!(props.contains_key("command"));
}

/// 附注必须在调用工具前被摘除：工具只能看到业务参数。
///
/// shell_exec 的 schema 是 `additionalProperties: false` 且执行前先按 schema 校验，
/// 所以「能跑通」本身就是「附注没漏给工具」的证明（漏了会报 unknown tool argument）。
#[cfg(unix)]
#[tokio::test]
async fn test_execute_strips_call_intent_before_calling_tool() {
    setup();
    let dao = new();
    let tool = make_shell_tool();
    let args = serde_json::json!({
        "command": "echo intent-stripped",
        common::llm_schema::CALL_INTENT_KEY: "  验证附注不进入业务参数  "
    });

    let (_output, entry) = dao.execute(base_ctx(), &tool, args).await.unwrap();

    assert_eq!(
        entry.metadata.get("intent").and_then(|v| v.as_str()),
        Some("验证附注不进入业务参数"),
        "附注（去空白）要落到 metadata.intent"
    );
    assert!(
        entry
            .input
            .get(common::llm_schema::CALL_INTENT_KEY)
            .is_none(),
        "记录里的入参只能是业务参数"
    );
    // caller_location 仍在：附注是同层追加，不能挤掉既有键
    assert!(entry.metadata.get("caller_location").is_some());
}

/// 模型没写附注时不得产生任何痕迹（不能为了这个字段改变既有行为）
#[cfg(unix)]
#[tokio::test]
async fn test_execute_without_intent_leaves_metadata_untouched() {
    setup();
    let dao = new();
    let tool = make_shell_tool();
    let args = serde_json::json!({"command": "echo no-intent"});

    let (_output, entry) = dao.execute(base_ctx(), &tool, args).await.unwrap();
    assert!(entry.metadata.get("intent").is_none());
}

/// 轻量链路（Reflex 每 tick 调工具）：结果/entry 正常返回，但不落 ToolCallLogger。
#[cfg(unix)]
#[tokio::test]
async fn test_lightweight_profile_returns_entry_without_persisting() {
    use crate::pkg::request_context::CallProfile;

    setup();
    let dao = new();
    let tool = make_shell_tool();
    let args = serde_json::json!({"command": "echo lightweight"});
    let ctx = base_ctx()
        .to_builder()
        .call_profile(CallProfile::Lightweight)
        .build();

    let (output, entry) = dao.execute(ctx, &tool, args).await.unwrap();
    assert_eq!(entry.status, ToolCallStatus::Completed);
    assert!(!entry.call_id.is_empty(), "entry 仍构造，call_id 不可省");
    assert!(
        output
            .get("output")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains("lightweight")),
        "轻量档不影响执行结果"
    );
    // ⚠️ 不在此断言 AOP 是否发布：单测环境未注册落盘消费者，Standard 档同样不落盘，
    // 「不落盘」无法区分档位。档位分支的正确性由 to_builder 透传测试 +
    // 失败 trace_ref 测试覆盖（见 request_context_test / 下方 lightweight_failure 测试）。
}

/// 轻量档失败时不挂 trace_ref：没落盘却给悬空引用比多打点更糟。
#[cfg(unix)]
#[tokio::test]
async fn test_lightweight_failure_has_no_trace_ref() {
    use crate::pkg::request_context::CallProfile;

    setup();
    let dao = new();
    // 用一个必定 Err 的 CoreTool：未知 tool protocol 由 registry 工厂不可用时 assemble 失败，
    // 这里改用 shell_exec 的非法参数（缺 command）触发参数校验 Err。
    let tool = make_shell_tool();
    let args = serde_json::json!({});
    let ctx = base_ctx()
        .to_builder()
        .call_profile(CallProfile::Lightweight)
        .build();

    let err = dao.execute(ctx, &tool, args).await.unwrap_err();
    let typed = err
        .downcast_ref::<common::error::Error>()
        .expect("execute 失败必须是 typed Error");
    assert!(
        typed.field().is_none_or(|f| f.trace_ref.is_none()),
        "轻量档失败不得携带 trace_ref"
    );
}
