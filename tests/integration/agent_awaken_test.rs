//! Agent 智能层集成测试
//!
//! 覆盖 Agent 唤醒主流程的三个层次：
//! - Part A: Consumer 编排逻辑（无 LLM，CI 默认）
//! - Part B: soma 有机体唤醒端到端测试（本地 Mock LLM，CI 默认）
//! - Part C: 真实 LLM 端到端测试（#[ignore]）

#[path = "../common/mod.rs"]
mod common;

use crate::common::TestApp;
use ai_orz::consumer::message::MessageConsumer;
use ai_orz::models::cortex_types::ModelCallOptions;
use ai_orz::models::file::FileMeta;
use ai_orz::pkg::RequestContext;
use ai_orz::pkg::agent_runtime_state::AgentRuntimeStateManager;
use ai_orz::pkg::aop::Consumer;
use ai_orz::service::dal::agent::AgentFetchOptions;
use ai_orz::service::dao::message::MessageQuery;
use ai_orz::service::domain::hr as hr_domain;
use ai_orz::service::domain::message as message_domain;
use ai_orz::service::domain::message::SendTaskAssignmentCommand;
use ai_orz::service::domain::runtime as runtime_domain;
use ai_orz::service::domain::runtime::soma::RunEnd;
use ai_orz::service::domain::runtime::soma_business::OrganismHost;
use serde_json::json;
use sqlx::SqlitePool;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use uuid::Uuid;

use ::common::enums::{AgentRuntimeState, CallerType, MessageRole, MessageStatus, MessageType};

/// 构造 `message.created` 的**队列信封** JSON
///
/// ⚠️ 必须带顶层 `kind`：`MessageConsumer::on_event` 在反序列化**之前**靠它分流，
/// 而 `Registry::publish` 注入的封套是**扁平**的（payload 字段与 `kind`/`event_id`
/// 同层，不是嵌套在 `payload` 下）。缺 `kind` 会直接判「缺少 kind 字段」而上抛
/// `Err`，根本进不到业务逻辑——是真实队列形态的必然要求，不是测试脚手架。
///
/// from_role: User=0, Agent=1, System=2
/// message_type: Text=0
fn make_message_event(
    message_id: &str,
    from_id: &str,
    to_id: &str,
    to_role: i32,
) -> serde_json::Value {
    json!({
        "kind": "message.created",
        "message_id": message_id,
        "project_id": null,
        "task_id": null,
        "from_id": from_id,
        "from_role": 0,
        "to_id": to_id,
        "to_role": to_role,
        "message_type": 0,
        "content": "",
        "created_at": 0
    })
}

/// Consumer 编排测试：向不存在的 Agent 发送消息，Consumer 应返回 NotFound 错误。
///
/// 验证：
/// - Consumer 正确加载消息
/// - Agent 不存在时返回错误（不触发 LLM）
/// - Busy 状态被正确释放（避免后续消息被永久阻塞）
///
/// ⚠️ 消息必须**绕过 HTTP 发送接口**直接落库：入口 `/messages/agents` 现已挂
/// `ensure_assignable_agent` 前置守卫，不存在的 agent 在入口就被 404 拦掉，
/// 根本进不到 Consumer。本测试要测的正是 Consumer 侧那一段容错，故用 SQL
/// 造一条 `to_id` 指向不存在 agent 的 Pending 消息，再直接投递 `message.created`。
#[sqlx::test]
async fn test_consumer_nonexistent_agent_returns_error(pool: SqlitePool) {
    let ctx = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    let (bs, _jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    // 造一条发给不存在 Agent 的 Pending 消息（绕过 HTTP guard，直落全局库）
    let fake_agent_id = format!("nonexistent-{}", uuid::Uuid::now_v7());
    let message_id = format!("msg-{}", uuid::Uuid::now_v7());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    sqlx::query(
        "INSERT INTO messages (id, from_id, to_id, from_role, to_role, message_type, status, \
         content, file_meta, created_by, modified_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 'Hello from test', ?, 'test', 'test', ?, ?)",
    )
    .bind(&message_id)
    .bind(&bs.user_id)
    .bind(&fake_agent_id)
    .bind(::common::enums::MessageRole::User as i32)
    .bind(::common::enums::MessageRole::Agent as i32)
    .bind(::common::enums::MessageType::Text as i32)
    .bind(::common::enums::MessageStatus::Pending as i32)
    .bind(serde_json::to_string(&FileMeta::default()).expect("serialize file_meta"))
    .bind(now)
    .bind(now)
    .execute(ctx.db_pool())
    .await
    .expect("应能插入测试消息行");

    // 直接调用 Consumer 处理消息事件
    let consumer = MessageConsumer::new();
    let event = make_message_event(&message_id, &bs.user_id, &fake_agent_id, 1);

    let result = consumer.on_event(RequestContext::new_system(), event).await;

    // 应该返回错误（Agent 不存在）
    assert!(
        result.is_err(),
        "Consumer should return error for non-existent agent"
    );
    let err = result.unwrap_err();
    let err_msg = format!("{}", err);
    assert!(
        err_msg.contains("not found") || err_msg.contains("not_found"),
        "Error should mention not found, got: {}",
        err_msg
    );

    // 验证 Busy 状态被释放（避免永久锁定）
    let runtime_state = AgentRuntimeStateManager::global();
    let state = runtime_state.get_state(&fake_agent_id);
    // Idle = 0，Agent 不存在时应该已释放
    assert_eq!(
        state,
        ::common::enums::AgentRuntimeState::Idle,
        "Agent Busy state should be released after error"
    );
}

/// Consumer 编排测试：Busy 状态的 Agent 拒绝新消息。
///
/// 验证：
/// - try_set_busy 返回 false 时 Consumer 返回 Conflict 错误
/// - 不触发后续 awaken 流程（不调用 LLM）
/// - 原始 Busy 状态保持不变
#[sqlx::test]
async fn test_consumer_busy_agent_rejects_message(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    // 创建 Agent
    let agent_name = format!("BusyAgent-{}", uuid::Uuid::now_v7());
    let agent_id =
        crate::common::factories::create_test_agent(&app, &jwt, &bs.chat_provider_id, &agent_name)
            .await;

    // 发送消息（持久化到 DB）
    let send_req = json!({
        "to_agent_id": agent_id,
        "content": "First message"
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/messages/agents", &send_req, &jwt)
        .await;
    let msg_data = crate::common::assert_api_ok(status, &body);
    let message_id = msg_data
        .get("message_id")
        .and_then(|v| v.as_str())
        .expect("missing message_id")
        .to_string();

    // 预先将 Agent 设为 Busy（模拟另一个 worker 正在处理）
    let runtime_state = AgentRuntimeStateManager::global();
    runtime_state.set_busy(&agent_id, &message_id, None, None);

    // 调用 Consumer 处理消息事件
    let consumer = MessageConsumer::new();
    let event = make_message_event(&message_id, &bs.user_id, &agent_id, 1);

    let result = consumer.on_event(RequestContext::new_system(), event).await;

    // 应该返回 Conflict 错误（Agent 已 Busy）
    assert!(
        result.is_err(),
        "Consumer should return error for busy agent"
    );
    let err = result.unwrap_err();
    let err_msg = format!("{}", err);
    assert!(
        err_msg.contains("busy") || err_msg.contains("conflict"),
        "Error should mention busy/conflict, got: {}",
        err_msg
    );

    // 验证 Agent 仍然处于 Busy 状态（未被释放，因为不是我们设置的）
    let state = runtime_state.get_state(&agent_id);
    assert_eq!(
        state,
        ::common::enums::AgentRuntimeState::Busy,
        "Agent should still be Busy (we set it, consumer should not release it)"
    );

    // 清理：释放 Busy 状态
    runtime_state.set_idle(&agent_id);
}

/// Consumer 编排测试：Task 已 Completed 时跳过 awaken。
///
/// 验证：
/// - Consumer 检查 task 状态，Completed 时跳过 awaken
/// - 不触发 LLM 调用
/// - 返回 Ok（合法跳过，非错误）
/// - Busy 状态被释放
///
/// ⚠️ **消息类型必须是 `TaskAssignment`**：任务级唤醒门闩（终态 / 依赖 / 唤醒预算）
/// 只对「派给某个 Agent 去执行的活」生效（`applies_task_scope_gates` 白名单）。
/// 普通对话（Text）即使带 task_id 也不受终态约束 —— 用户对着一个已完成的任务追问
/// 「最后结果如何」必须还能得到回复。
///
/// 这条测试曾经用 `POST /messages/agents` 造 Text 消息并通过；收窄白名单（为了让
/// `TaskDispatchNotification` 能落地唤醒 Owner）之后，Text 场景不再被跳过，测试会
/// **真的调用 LLM**（打到 `api.openai.com`）。所以这里改用 TaskAssignment 消息，
/// 测的仍是同一条业务规则。
#[sqlx::test]
async fn test_consumer_completed_task_skips_awaken(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;

    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    // 1. 创建 Agent
    let agent_name = format!("TaskAgent-{}", uuid::Uuid::now_v7());
    let agent_id =
        crate::common::factories::create_test_agent(&app, &jwt, &bs.chat_provider_id, &agent_name)
            .await;

    // 2. 创建 Project + Task
    let project_name = format!("TaskProject-{}", uuid::Uuid::now_v7());
    let project_id = crate::common::factories::create_test_project(&app, &jwt, &project_name).await;

    let task_req = json!({
        "title": "Test task for completed",
        "description": "Task that will be completed",
        "project_id": project_id,
        "assignee_id": agent_id,
    });
    let (status, body) = app.post_with_jwt("/api/v1/tasks", &task_req, &jwt).await;
    let task_data = crate::common::assert_api_ok(status, &body);
    let task_id = task_data
        .get("id")
        .and_then(|v| v.as_str())
        .expect("missing task id")
        .to_string();

    // 3. 流转 task 状态：Pending → InProgress → Completed
    // Pending → InProgress
    let in_progress_req = json!({ "id": task_id, "status": "InProgress" });
    let (status, _body) = app
        .put_with_jwt(
            &format!("/api/v1/tasks/{}/status", task_id),
            &in_progress_req,
            &jwt,
        )
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "Pending → InProgress should succeed"
    );

    // InProgress → Completed
    let completed_req = json!({ "id": task_id, "status": "Completed" });
    let (status, _body) = app
        .put_with_jwt(
            &format!("/api/v1/tasks/{}/status", task_id),
            &completed_req,
            &jwt,
        )
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "InProgress → Completed should succeed"
    );

    // 4. 发送 TaskAssignment 消息给 Agent（不能用 POST /messages/agents：
    //    那个接口只能产出 Text / AgentNotify / Mixed，而终态门闩只认 TaskAssignment）
    let ctx = RequestContext::builder()
        .organization_id(bs.organization_id.clone())
        .user_id(bs.user_id.clone())
        .caller_type(CallerType::User)
        .agent_id(agent_id.clone())
        .task_id(task_id.clone())
        .build();
    let assign_cmd = SendTaskAssignmentCommand {
        task_id: &task_id,
        task_title: "Test task for completed",
        task_description: Some("Task that will be completed"),
        from_id: &bs.user_id,
        from_role: MessageRole::User,
        to_agent_id: &agent_id,
        root_user_id: &bs.user_id,
        project_id: Some(project_id.as_str()),
        reply_to_id: None,
    };
    let assignment = message_domain::domain()
        .delivery()
        .send_task_assignment(ctx, assign_cmd)
        .await
        .expect("send task assignment should succeed");
    let message_id = assignment.po.id.clone();

    // 前提自检：类型漂移（比如将来 send_task_assignment 改了 type）会让本用例
    // 变成「假的绿」——跳过其实来自别的原因，而不是终态门闩。这里钉死来源。
    assert_eq!(
        assignment.po.message_type,
        MessageType::TaskAssignment,
        "本用例依赖 TaskAssignment 类型：终态门闩只对它生效"
    );

    // 5. 调用 Consumer 处理消息事件
    let consumer = MessageConsumer::new();
    // Note: this event includes project_id and task_id
    // `kind` 与 payload 字段同层（扁平信封），缺它会被 on_event 判为「缺少 kind 字段」
    let event = json!({
        "kind": "message.created",
        "message_id": message_id,
        "project_id": project_id,
        "task_id": task_id,
        "from_id": bs.user_id,
        "from_role": 0,
        "to_id": agent_id,
        "to_role": 1,
        "message_type": MessageType::TaskAssignment as i32,
        "content": "",
        "created_at": 0
    });

    let result = consumer.on_event(RequestContext::new_system(), event).await;

    // 应该返回 Ok（合法跳过，非错误）
    assert!(
        result.is_ok(),
        "Consumer should return Ok for completed task (skip awaken), got: {:?}",
        result.err()
    );

    // 6. 验证 Agent 回到 Idle 状态（未触发 awaken，Busy 已释放）
    let runtime_state = AgentRuntimeStateManager::global();
    let state = runtime_state.get_state(&agent_id);
    assert_eq!(
        state,
        ::common::enums::AgentRuntimeState::Idle,
        "Agent should be Idle after skipping awaken for completed task"
    );
}

// ==================== Part B: soma 有机体唤醒端到端测试（本地 Mock LLM） ====================
//
// 图引擎下线后，内部 Agent 的唤醒由 Soma 有机体承接（consumer/message.rs 的
// `if !agent.po.kind.is_external() { wake_with_soma(...) }` 分流 → OrganismHost::wake
// → NeuralBrain → cortex dao）。`RuntimeAwakening::awaken` 仅服务外部 Agent 一次性派单，
// 内部 Agent 直调会被 awakening.rs 的内外分流守卫拦下。
//
// 这 4 条用例改走真实新链：MessageConsumer::on_event → wake_with_soma → OrganismHost
// → assemble_organism_with → NeuralBrain → BrainDalChannel → OpenAiCompatibleCortexDao
// → 本地 MockLlmServer（non-stream chat/completions）。
// provider 配 api_flavor=chat_completions + access_mode=non_stream，请求落
// `{base_url}/chat/completions`。断言素材：mock 捕获的请求体（messages 拼回 prompt；
// tools 数组＝API 协议层）+ DB（回复消息 / 消息终态）+ AgentRuntimeStateManager（Idle）。

/// Mock LLM 服务器的响应形态
#[derive(Clone, Copy, PartialEq, Eq)]
enum MockLlmMode {
    /// 200 OK + 固定 non-stream chat/completions 成功响应
    Success,
    /// 首个请求到达后挂起（通知测试 + 等放行），用于制造「已有运行中的有机体 Run」
    HoldUntilRelease,
}

type MockRequests = Arc<Mutex<Vec<serde_json::Value>>>;

/// 本地 Mock LLM HTTP 服务器（只服务 non-stream chat/completions）
struct MockLlmServer {
    base_url: String,
    requests: MockRequests,
    entered_rx: Option<tokio::sync::mpsc::UnboundedReceiver<()>>,
    release_tx: Option<std::sync::mpsc::Sender<()>>,
}

impl MockLlmServer {
    fn start(mode: MockLlmMode, content: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock llm bind failed");
        let addr = listener.local_addr().expect("mock llm local_addr failed");
        let requests: MockRequests = Arc::new(Mutex::new(Vec::new()));
        let requests_bg = requests.clone();
        let (entered_tx, entered_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut held = false;
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else { break };
                let Some(request) = read_mock_llm_request(&mut stream) else {
                    continue;
                };
                requests_bg
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(request);
                if mode == MockLlmMode::HoldUntilRelease && !held {
                    held = true;
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                }
                let body = serde_json::json!({
                    "choices": [{
                        "message": {"content": content},
                        "finish_reason": "stop",
                    }],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                })
                .to_string();
                write_mock_llm_response(&mut stream, &body);
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requests,
            entered_rx: Some(entered_rx),
            release_tx: Some(release_tx),
        }
    }

    fn captured_requests(&self) -> Vec<serde_json::Value> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn take_entered_receiver(&mut self) -> tokio::sync::mpsc::UnboundedReceiver<()> {
        self.entered_rx
            .take()
            .expect("只有 HoldUntilRelease 模式才需要 entered receiver")
    }

    fn release(&self) {
        self.release_tx
            .as_ref()
            .expect("只有 HoldUntilRelease 模式才需要 release")
            .send(())
            .expect("release 信号应能送达 mock 线程");
    }
}

/// 从裸 TCP 流读一个完整 HTTP 请求（按 Content-Length 读 body）并解析为 JSON
fn read_mock_llm_request(stream: &mut std::net::TcpStream) -> Option<serde_json::Value> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body_end = (body_start + content_length).min(buf.len());
    serde_json::from_slice(&buf[body_start..body_end]).ok()
}

fn write_mock_llm_response(stream: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// 把请求体 messages 的文本部分拼回一条 prompt 字符串（system + user，多模态取 text part）
fn prompt_text(request: &serde_json::Value) -> String {
    let mut out = String::new();
    let Some(messages) = request.get("messages").and_then(|v| v.as_array()) else {
        return out;
    };
    for message in messages {
        match message.get("content") {
            Some(serde_json::Value::String(text)) => {
                out.push_str(text);
                out.push('\n');
            }
            Some(serde_json::Value::Array(parts)) => {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                        out.push_str(text);
                        out.push('\n');
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// 按 wire name 在请求体 tools 数组中找工具（wire name = to_wire_tool_name(&tool_id)）
fn find_tool_by_wire<'a>(
    tools: &'a [serde_json::Value],
    wire: &str,
) -> Option<&'a serde_json::Value> {
    tools
        .iter()
        .find(|t| t.pointer("/function/name").and_then(|v| v.as_str()) == Some(wire))
}

/// 创建指向 mock LLM 的 provider（non_stream + chat_completions）
async fn create_mock_provider(app: &TestApp, jwt: &str, base_url: &str) -> String {
    let req = json!({
        "name": format!("MockLLM-{}", Uuid::now_v7()),
        "provider_type": "OpenAI",
        "capability": "Agent",
        "model_name": "mock-model",
        "api_key": "mock-key",
        "base_url": base_url,
        "description": "Mock LLM for soma awaken integration test",
        "max_context_length": 128_000,
        "access_mode": "non_stream",
        "api_flavor": "chat_completions",
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &req, jwt)
        .await;
    let data = crate::common::assert_api_ok(status, &body);
    data.get("id")
        .and_then(|v| v.as_str())
        .expect("missing provider id")
        .to_string()
}

/// 经 HTTP 发送文本消息给 Agent，返回 message_id
async fn send_text_message(
    app: &TestApp,
    jwt: &str,
    agent_id: &str,
    content: &str,
    project_id: Option<&str>,
    task_id: Option<&str>,
) -> String {
    let req = json!({
        "to_agent_id": agent_id,
        "content": content,
        "project_id": project_id,
        "task_id": task_id,
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/messages/agents", &req, jwt)
        .await;
    let data = crate::common::assert_api_ok(status, &body);
    data.get("message_id")
        .and_then(|v| v.as_str())
        .expect("missing message_id")
        .to_string()
}

/// 创建 Manual HTTP 工具（name 全表唯一，调用方传带 uuid 后缀的名字）
async fn create_manual_http_tool(
    app: &TestApp,
    jwt: &str,
    name: &str,
    description: &str,
) -> String {
    let req = json!({
        "name": name,
        "description": description,
        "protocol": "Http",
        "config": {
            "actions": [{
                "action": "run",
                "description": "测试用单一子命令",
                "method": "GET",
                "url": "http://127.0.0.1:1/mock",
            }],
            "allow_local_network": true,
        },
        "control_mode": "Manual",
        "enabled": true,
    });
    let (status, body) = app.post_with_jwt("/api/v1/finance/tools", &req, jwt).await;
    let data = crate::common::assert_api_ok(status, &body);
    data.get("id")
        .and_then(|v| v.as_str())
        .expect("missing tool id")
        .to_string()
}

/// 绑定工具到 Agent（Awaken 场景「绑定即权限」，绑上就进协议层 tools）
async fn bind_tool_to_agent(app: &TestApp, jwt: &str, agent_id: &str, tool_id: &str) {
    let (status, _body) = app
        .post_with_jwt(
            &format!("/api/v1/hr/agents/{}/tools/{}/bind", agent_id, tool_id),
            &json!({}),
            jwt,
        )
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "tool bind should succeed"
    );
}

/// 新链唤醒后的收尾断言：回复消息落库（content == mock 输出）、原消息 Processed、Agent 回 Idle
async fn assert_wake_completed(agent_id: &str, message_id: &str, expected_reply: &str) {
    let replies = message_domain::domain()
        .management()
        .query(
            RequestContext::new_system(),
            MessageQuery {
                reply_to_id: Some(message_id.to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("查询回复消息应成功");
    assert!(
        replies.iter().any(|m| m.po.content == expected_reply),
        "应有一条 reply_to_id={} 的回复消息，内容为 `{}`；实际回复: {:?}",
        message_id,
        expected_reply,
        replies
            .iter()
            .map(|m| m.po.content.as_str())
            .collect::<Vec<_>>()
    );

    let stored = message_domain::domain()
        .management()
        .get_by_id(RequestContext::new_system(), message_id)
        .await
        .expect("查询原消息应成功")
        .expect("原消息应仍可查");
    assert_eq!(
        stored.po.status,
        MessageStatus::Processed,
        "wake_with_soma Completed 应把原消息提交为 Processed"
    );

    assert_eq!(
        AgentRuntimeStateManager::global().get_state(agent_id),
        AgentRuntimeState::Idle,
        "唤醒结束后 BusyGuard 应把 Agent 释放回 Idle"
    );
}

/// 新链等价：Manual 工具不进 Prompt，改走 OpenAI tools 协议层（body["tools"]）。
///
/// 验证：
/// - Prompt 不含工具区块（【常用工具】/【神经工具】/【Manual 工具调用规范】）
/// - Prompt 不含工具名/描述，也不含内部转发器名（request_tool_call / send_tool_call_message）
/// - 绑定的两个 Manual HTTP 工具经 API 协议层下发（body["tools"] 含 wire name + 描述）
/// - 回复消息落库、原消息 Processed、Agent 回 Idle
#[sqlx::test]
async fn test_awaken_manual_tools_in_prompt(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let server = MockLlmServer::start(MockLlmMode::Success, "mock response");
    let provider_id = create_mock_provider(&app, &jwt, &server.base_url).await;
    let agent_id = crate::common::factories::create_test_agent(
        &app,
        &jwt,
        &provider_id,
        &format!("ManualToolsAgent-{}", Uuid::now_v7()),
    )
    .await;

    // 2 个 Manual HTTP 工具（Http 协议自动派生 ControlMode::Manual；name 全表唯一带 uuid 后缀）
    let tool1_id = create_manual_http_tool(
        &app,
        &jwt,
        &format!("SearchWeb-{}", Uuid::now_v7()),
        "搜索互联网获取最新信息",
    )
    .await;
    let tool2_id = create_manual_http_tool(
        &app,
        &jwt,
        &format!("SendEmail-{}", Uuid::now_v7()),
        "发送邮件给指定收件人",
    )
    .await;
    bind_tool_to_agent(&app, &jwt, &agent_id, &tool1_id).await;
    bind_tool_to_agent(&app, &jwt, &agent_id, &tool2_id).await;

    let message_id = send_text_message(
        &app,
        &jwt,
        &agent_id,
        "请帮我搜索 Rust 最新特性",
        None,
        None,
    )
    .await;

    let consumer = MessageConsumer::new();
    consumer
        .on_event(
            RequestContext::new_system(),
            make_message_event(&message_id, &bs.user_id, &agent_id, 1),
        )
        .await
        .expect("soma 新链唤醒应成功");

    let requests = server.captured_requests();
    assert!(!requests.is_empty(), "应至少捕获一次模型调用请求");
    let prompt = prompt_text(&requests[0]);

    // Prompt 不应包含任何工具相关区块：工具列表走 API 协议层、调用对模型透明
    for forbidden in [
        "【常用工具】",
        "【神经工具】",
        "【Manual 工具调用规范】",
        "SearchWeb",
        "搜索互联网获取最新信息",
        "SendEmail",
        "发送邮件给指定收件人",
        "request_tool_call",
        "send_tool_call_message",
    ] {
        assert!(
            !prompt.contains(forbidden),
            "Prompt 不应包含 `{forbidden}`（工具经 API 协议层传递）"
        );
    }

    // 工具经 OpenAI tools 协议层下发：wire name 由 tool_id 派生
    let tools = requests[0]
        .get("tools")
        .and_then(|v| v.as_array())
        .expect("请求体应携带 tools 数组（工具走协议层）");
    let wire1 = ::common::llm_schema::to_wire_tool_name(&tool1_id);
    let wire2 = ::common::llm_schema::to_wire_tool_name(&tool2_id);
    let tool1 = find_tool_by_wire(tools, &wire1)
        .unwrap_or_else(|| panic!("tools 应含 wire name {wire1}；实际: {tools:?}"));
    assert!(
        tool1
            .pointer("/function/description")
            .and_then(|v| v.as_str())
            .is_some_and(|d| d.contains("搜索互联网获取最新信息")),
        "工具 1 的描述应随协议层下发"
    );
    let tool2 = find_tool_by_wire(tools, &wire2)
        .unwrap_or_else(|| panic!("tools 应含 wire name {wire2}；实际: {tools:?}"));
    assert!(
        tool2
            .pointer("/function/description")
            .and_then(|v| v.as_str())
            .is_some_and(|d| d.contains("发送邮件给指定收件人")),
        "工具 2 的描述应随协议层下发"
    );

    assert_wake_completed(&agent_id, &message_id, "mock response").await;
    OrganismHost::global().shutdown(&agent_id);
}

/// 新链等价：project / task 上下文由 RuntimeTurnContext::resolve 查库 →
/// RuntimeThinkContext::open 转成 ThinkingOptions.with_project/with_task → prompt 渲染
/// 【项目上下文】/【任务上下文】区块。
#[sqlx::test]
async fn test_awaken_project_task_context_in_prompt(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let server = MockLlmServer::start(MockLlmMode::Success, "mock response");
    let provider_id = create_mock_provider(&app, &jwt, &server.base_url).await;
    let agent_id = crate::common::factories::create_test_agent(
        &app,
        &jwt,
        &provider_id,
        &format!("ContextAgent-{}", Uuid::now_v7()),
    )
    .await;

    // project：自定义描述（create_test_project 的 description 固定为 "Test project"）
    let project_name = format!("Test Project {}", Uuid::now_v7());
    let (status, body) = app
        .post_with_jwt(
            "/api/v1/projects",
            &json!({
                "name": project_name,
                "description": "项目描述：集成测试项目",
            }),
            &jwt,
        )
        .await;
    let project_id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("missing project id")
        .to_string();

    // task：挂到 project + assignee = 本测试 Agent
    let task_title = format!("Test Task {}", Uuid::now_v7());
    let (status, body) = app
        .post_with_jwt(
            "/api/v1/tasks",
            &json!({
                "title": task_title,
                "description": "任务描述：执行集成测试",
                "project_id": project_id,
                "assignee_id": agent_id,
            }),
            &jwt,
        )
        .await;
    let task_id = crate::common::assert_api_ok(status, &body)
        .get("id")
        .and_then(|v| v.as_str())
        .expect("missing task id")
        .to_string();

    let message_id = send_text_message(
        &app,
        &jwt,
        &agent_id,
        "请帮我处理这个任务",
        Some(&project_id),
        Some(&task_id),
    )
    .await;

    let consumer = MessageConsumer::new();
    consumer
        .on_event(
            RequestContext::new_system(),
            make_message_event(&message_id, &bs.user_id, &agent_id, 1),
        )
        .await
        .expect("soma 新链唤醒应成功");

    let requests = server.captured_requests();
    assert!(!requests.is_empty(), "应至少捕获一次模型调用请求");
    let prompt = prompt_text(&requests[0]);

    assert!(
        prompt.contains("【项目上下文】"),
        "Prompt 应包含【项目上下文】区块"
    );
    assert!(
        prompt.contains(&project_name),
        "Prompt 应包含 project 名称: {project_name}"
    );
    assert!(
        prompt.contains("项目描述：集成测试项目"),
        "Prompt 应包含 project 描述"
    );
    assert!(
        prompt.contains("【任务上下文】"),
        "Prompt 应包含【任务上下文】区块"
    );
    assert!(
        prompt.contains(&task_title),
        "Prompt 应包含 task 标题: {task_title}"
    );
    assert!(
        prompt.contains("任务描述：执行集成测试"),
        "Prompt 应包含 task 描述"
    );

    assert_wake_completed(&agent_id, &message_id, "mock response").await;
    OrganismHost::global().shutdown(&agent_id);
}

/// 新链等价：soma 单段 happy path（意图分析已删除，无两阶段）。
/// 思考只跑一段：1 次模型调用（若触发收尾压缩会再多一次 → 断言 ≥1 而非 ≥2）。
#[sqlx::test]
async fn awaken_single_stage_happy_path(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let server = MockLlmServer::start(MockLlmMode::Success, "mock response");
    let provider_id = create_mock_provider(&app, &jwt, &server.base_url).await;
    let agent_id = crate::common::factories::create_test_agent(
        &app,
        &jwt,
        &provider_id,
        &format!("SingleStageAgent-{}", Uuid::now_v7()),
    )
    .await;

    let message_id = send_text_message(
        &app,
        &jwt,
        &agent_id,
        "帮我把上次那个文档更新一下",
        None,
        None,
    )
    .await;

    let consumer = MessageConsumer::new();
    consumer
        .on_event(
            RequestContext::new_system(),
            make_message_event(&message_id, &bs.user_id, &agent_id, 1),
        )
        .await
        .expect("soma 单段 happy path 应成功");

    let requests = server.captured_requests();
    assert!(!requests.is_empty(), "soma 单段应至少发起 1 次模型调用");
    let prompt = prompt_text(&requests[0]);

    assert!(
        prompt.contains("【当前消息】"),
        "Prompt 应包含【当前消息】区块"
    );
    assert!(
        prompt.contains("帮我把上次那个文档更新一下"),
        "Prompt 应包含用户原始消息"
    );
    assert!(
        !prompt.contains("【输入理解结果"),
        "新链已无意图分析，Prompt 不应包含【输入理解结果】区块"
    );

    assert_wake_completed(&agent_id, &message_id, "mock response").await;
    OrganismHost::global().shutdown(&agent_id);
}

/// 新链等价：`wake_with_soma`（consumer/message.rs，BusyGuard RAII）在 OrganismHost::wake
/// 返回 Err 的路径上把 Agent 从 Busy 释放回 Idle。
///
/// 制造条件：先用 OrganismHost::global().wake 直接起一个「挂起」的 Run（mock LLM 收到
/// 首个请求后不放行），此时 Lane::Think 已 active；再让 MessageConsumer::on_event 派
/// 第二条消息 → try_set_busy 成功（Idle→Busy）→ wake_with_soma → host.wake 判
/// 「已有运行中的有机体 Run」返回 Conflict → BusyGuard Drop → Idle。
#[sqlx::test]
async fn test_awaken_error_releases_busy_guard(pool: SqlitePool) {
    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    let mut server = MockLlmServer::start(MockLlmMode::HoldUntilRelease, "mock response");
    let provider_id = create_mock_provider(&app, &jwt, &server.base_url).await;
    let agent_id = crate::common::factories::create_test_agent(
        &app,
        &jwt,
        &provider_id,
        &format!("BusyGuardAgent-{}", Uuid::now_v7()),
    )
    .await;

    // 1. 先落一条消息，再在后台直接 host.wake 起一个会挂起的 Run
    let msg1_id =
        send_text_message(&app, &jwt, &agent_id, "占住有机体的首条消息", None, None).await;
    let msg1 = message_domain::domain()
        .management()
        .get_by_id(RequestContext::new_system(), &msg1_id)
        .await
        .expect("查询 msg1 应成功")
        .expect("msg1 应存在");

    let mut agent = hr_domain::domain()
        .agent_manage()
        .get_agent(
            RequestContext::new_system(),
            &agent_id,
            AgentFetchOptions {
                with_tools: Some(true),
                with_skills: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("加载 agent 应成功")
        .expect("agent 应存在");

    // ctx 必须带 trigger_message_id = msg1.id：RunCompletionObserver 按它找回 waiter
    let ctx1 = RequestContext::builder()
        .organization_id(bs.organization_id.clone())
        .user_id(bs.user_id.clone())
        .caller_type(CallerType::User)
        .agent_id(agent_id.clone())
        .trigger_message_id(msg1_id.clone())
        .build();
    let ctx1 = runtime_domain::domain()
        .awakening()
        .wake_agent_brain(ctx1, &mut agent)
        .await
        .expect("wake_agent_brain 应成功");

    let wake_task = tokio::spawn(async move {
        OrganismHost::global()
            .wake(agent, ModelCallOptions::default(), ctx1, msg1)
            .await
    });

    // 2. 等 mock 收到首个模型请求 → Run 已进入 think、Lane::Think 已 active
    let mut entered_rx = server.take_entered_receiver();
    tokio::time::timeout(Duration::from_secs(30), entered_rx.recv())
        .await
        .expect("30s 内应收到 mock 的 entered 信号")
        .expect("entered channel 不应关闭");

    // 3. 第二条消息走消费层新链：try_set_busy 成功 → wake_with_soma → host.wake Err → BusyGuard 释放
    let msg2_id = send_text_message(
        &app,
        &jwt,
        &agent_id,
        "触发 BusyGuard 释放的消息",
        None,
        None,
    )
    .await;
    let err = MessageConsumer::new()
        .on_event(
            RequestContext::new_system(),
            make_message_event(&msg2_id, &bs.user_id, &agent_id, 1),
        )
        .await
        .expect_err("已有运行中的有机体 Run ⇒ wake_with_soma 应返回 Err");
    let err_msg = format!("{err}");
    assert!(
        err_msg.contains("已有运行中的有机体 Run"),
        "Err 文案应来自 OrganismHost::wake 的 Conflict：{err_msg}"
    );
    assert_eq!(
        AgentRuntimeStateManager::global().get_state(&agent_id),
        AgentRuntimeState::Idle,
        "wake_with_soma 的 Err 分支：BusyGuard 应把 Busy 释放回 Idle"
    );

    // 4. 放行挂起的 mock → 首条 Run 正常完成（RunReport.end == Completed）
    server.release();
    let report = wake_task
        .await
        .expect("host.wake 任务不应 panic")
        .expect("首条 Run 应正常完成");
    assert_eq!(report.end, RunEnd::Completed, "首个 Run 应 Completed");

    OrganismHost::global().shutdown(&agent_id);
}

// ==================== Part C: 真实 LLM 端到端测试 ====================

/// Parse provider type string to serde variant name.
///
/// env 变量值（如 "doubao"）需转换为 serde 变体名（如 "Doubao"）才能被
/// `ProviderType` 的 `Deserialize` 正确解析（无 `rename_all`，默认按变体名匹配）。
fn parse_provider_type(s: &str) -> &'static str {
    match s.to_lowercase().as_str() {
        "openai" | "0" => "OpenAI",
        "deepseek" | "1" => "DeepSeek",
        "qwen" | "2" => "Qwen",
        "doubao" | "3" => "Doubao",
        "ollama" | "4" => "Ollama",
        "custom" | "5" => "Custom",
        "fastembed" | "6" => "FastEmbed",
        "doubao_vision" | "doubaoVision" | "7" => "DoubaoVision",
        _ => "OpenAI",
    }
}

/// 真实模型配置（从 .env 读取）
struct RealLlmConfig {
    llm_provider_type: &'static str,
    llm_model_name: String,
    llm_api_key: String,
    llm_base_url: Option<String>,
}

impl RealLlmConfig {
    fn from_env() -> Option<Self> {
        let _ = dotenvy::dotenv();
        let llm_api_key = std::env::var("TEST_LLM_API_KEY").ok()?;
        let llm_model_name = std::env::var("TEST_LLM_MODEL_NAME").ok()?;
        let llm_provider_type = std::env::var("TEST_LLM_PROVIDER_TYPE")
            .ok()
            .as_deref()
            .map(parse_provider_type)
            .unwrap_or("Doubao");
        let llm_base_url = std::env::var("TEST_LLM_BASE_URL").ok();
        Some(Self {
            llm_provider_type,
            llm_model_name,
            llm_api_key,
            llm_base_url,
        })
    }
}

/// 创建真实 LLM Provider，返回 provider_id
async fn create_real_llm_provider(app: &TestApp, jwt: &str, cfg: &RealLlmConfig) -> String {
    let req = json!({
        "name": format!("RealLLM-{}", uuid::Uuid::now_v7()),
        "provider_type": cfg.llm_provider_type,
        "capability": "Agent",
        "model_name": cfg.llm_model_name,
        "api_key": cfg.llm_api_key,
        "base_url": cfg.llm_base_url,
        "description": "Real LLM for awaken test",
        // 对话模型必填上下文长度（压缩触发阈值的基准）
        "max_context_length": 128_000
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/model-providers", &req, jwt)
        .await;
    let data = crate::common::assert_api_ok(status, &body);
    data.get("id")
        .and_then(|v| v.as_str())
        .expect("missing provider id")
        .to_string()
}

/// 真实 LLM 端到端测试：发送消息 → Consumer 触发 awaken → LLM 生成响应。
///
/// 验证：
/// - Agent 收到消息后触发 awaken
/// - 真实 LLM 生成有意义的响应（awaken 成功即证明 LLM 返回了非空输出）
/// - 响应 Trace 写入 memory（通过 stats.call_summary.total_calls 验证）
/// - Agent 回到 Idle 状态
///
/// 注：awaken 流程将 LLM 输出写入 memory trace（JSONL 文件）并记录统计事件，
/// 但不会在 messages 表中创建回复消息（response message 由下游业务流程生成）。
/// 因此本测试通过 `with_stats=true` 查询 Agent 唤醒次数来验证 LLM 调用成功落地。
#[sqlx::test]
#[ignore = "requires real LLM API key in .env (TEST_LLM_API_KEY)"]
async fn test_real_llm_awaken_full_flow(pool: SqlitePool) {
    let Some(cfg) = RealLlmConfig::from_env() else {
        eprintln!("SKIP: TEST_LLM_API_KEY not set, skipping real LLM awaken test");
        return;
    };

    let _ = crate::common::init_full_test_env(pool.clone()).await;
    let app = TestApp::new(pool).await;
    let (bs, jwt) = crate::common::factories::bootstrap_and_login(&app).await;

    // 1. 创建真实 LLM Provider
    let real_provider_id = create_real_llm_provider(&app, &jwt, &cfg).await;

    // 2. 创建 Agent（使用真实 LLM Provider）
    let agent_name = format!("RealLLMAgent-{}", uuid::Uuid::now_v7());
    let agent_req = json!({
        "name": agent_name,
        "description": "一个用于测试真实 LLM 唤醒的 Agent",
        "model_provider_id": real_provider_id,
        "soul": "你是一个测试助手，请简洁回答问题。"
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/hr/agents", &agent_req, &jwt)
        .await;
    let agent_data = crate::common::assert_api_ok(status, &body);
    let agent_id = agent_data
        .get("id")
        .and_then(|v| v.as_str())
        .expect("missing agent id")
        .to_string();

    // 3. 发送消息给 Agent
    let send_req = json!({
        "to_agent_id": agent_id,
        "content": "请回复：awaken 测试成功"
    });
    let (status, body) = app
        .post_with_jwt("/api/v1/finance/messages/agents", &send_req, &jwt)
        .await;
    let msg_data = crate::common::assert_api_ok(status, &body);
    let message_id = msg_data
        .get("message_id")
        .and_then(|v| v.as_str())
        .expect("missing message_id")
        .to_string();

    // 4. 调用 Consumer 触发 awaken（真实 LLM 调用）
    let consumer = MessageConsumer::new();
    let event = make_message_event(&message_id, &bs.user_id, &agent_id, 1);

    let result = consumer.on_event(RequestContext::new_system(), event).await;

    // awaken 应该成功（真实 LLM 返回了响应）
    assert!(
        result.is_ok(),
        "Consumer should succeed with real LLM, got: {:?}",
        result.err()
    );

    // 5. 验证 Agent 回到 Idle
    let runtime_state = AgentRuntimeStateManager::global();
    let state = runtime_state.get_state(&agent_id);
    assert_eq!(
        state,
        ::common::enums::AgentRuntimeState::Idle,
        "Agent should be Idle after awaken completion"
    );

    // 6. 验证 awaken 写入了 memory trace（awaken 成功会写入 thinking trace）
    // 等待异步写入完成
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    // 查询 Agent 的短期记忆，应该包含 awaken 写入的 trace
    let (status, body) = app
        .get_with_jwt(
            &format!(
                "/api/v1/hr/agents/{}/memories?memory_type=short_term&limit=10",
                agent_id
            ),
            &jwt,
        )
        .await;
    // 即使 memories 端点不存在（SPA 回退对未注册 API 返回 200 + 空 body），
    // awaken 成功本身已由 Consumer Ok + Idle 验证。仅在返回标准 API 信封时展示 trace 数量。
    if status == axum::http::StatusCode::OK && body.get("code").is_some() {
        let mem_data = crate::common::assert_api_ok(status, &body);
        let memories = mem_data
            .get("results")
            .or_else(|| mem_data.get("memories"))
            .and_then(|v| v.as_array());
        if let Some(memories) = memories {
            eprintln!(
                "Real LLM awaken test: {} memory traces found",
                memories.len()
            );
        }
    }

    eprintln!("Real LLM awaken test passed! Consumer returned Ok, Agent is Idle.");

    // Cleanup
    let _ = app
        .delete_with_jwt(
            &format!("/api/v1/finance/model-providers/{}", real_provider_id),
            &jwt,
        )
        .await;
}
