use super::*;
use crate::models::agent::{Agent, AgentPo};
use crate::models::message::Message;
use crate::models::project::Project;
use crate::models::prompt_builder::PromptBuilder;
use crate::models::skill::SkillPo;
use crate::models::task::Task;
use crate::models::user::UserPo;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::soma::SomaRun;
use crate::service::domain::runtime::soma_business::test_support::{message, test_ctx};
use async_trait::async_trait;
use common::error::{Result, err};
use std::sync::{Arc, Mutex};

struct RecordingBuilder {
    log: Arc<Mutex<Vec<String>>>,
    current: Option<String>,
}

impl PromptBuilder for RecordingBuilder {
    fn current_trace_id(&mut self, trace_id: &str) {
        self.log.lock().unwrap().push(format!("trace:{trace_id}"));
    }

    fn system_prompt(&mut self, agent: &Agent) {
        self.log
            .lock()
            .unwrap()
            .push(format!("system:{}", agent.po.id));
    }

    fn current_message(&mut self, message: &Message) {
        self.log
            .lock()
            .unwrap()
            .push(format!("current:{}", message.id()));
        self.current = Some(message.content().to_string());
    }

    fn memory_recall(&mut self, items: &[String]) {
        self.log
            .lock()
            .unwrap()
            .push(format!("recall:{}", items.join(",")));
    }

    fn set_turn_guidance_lines(&mut self, lines: Vec<String>) {
        self.log
            .lock()
            .unwrap()
            .push(format!("guidance:{}", lines.join(",")));
    }

    fn skills(&mut self, skills: &[SkillPo]) {
        self.log
            .lock()
            .unwrap()
            .push(format!("skills:{}", skills.len()));
    }

    fn tool_failures(&mut self, _failures: &[(String, u64)]) {}

    fn user_profile(&mut self, _user: &UserPo) {}

    fn project_context(&mut self, _project: &Project) {}

    fn task_context(&mut self, _task: &Task) {}

    fn build(&self) -> String {
        String::new()
    }

    fn build_initial_messages(&self) -> Vec<ChatMessage> {
        vec![
            ChatMessage::system("sys"),
            ChatMessage::user(self.current.clone().unwrap_or_default()),
        ]
    }
}

struct FakePromptSource {
    log: Arc<Mutex<Vec<String>>>,
    recall: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl PromptSource for FakePromptSource {
    fn prompt_builder(&self, _agent: &Agent) -> Box<dyn PromptBuilder> {
        Box::new(RecordingBuilder {
            log: self.log.clone(),
            current: None,
        })
    }

    async fn recall_memories(
        &self,
        _ctx: RequestContext,
        _agent_id: &str,
        _message: &Message,
        _prior: &[String],
        _top_k: usize,
    ) -> Vec<String> {
        self.recall.lock().unwrap().clone()
    }
}

struct StaticTurn {
    guidance: Vec<String>,
}

#[async_trait]
impl TurnContextProvider for StaticTurn {
    async fn resolve(&self, _run: &SomaRun, _message: &Message) -> Result<TurnContext> {
        Ok(TurnContext {
            turn_guidance_lines: self.guidance.clone(),
            ..Default::default()
        })
    }
}

struct FailingTurn;

#[async_trait]
impl TurnContextProvider for FailingTurn {
    async fn resolve(&self, _run: &SomaRun, _message: &Message) -> Result<TurnContext> {
        Err(err!(Internal, "上下文取数失败"))
    }
}

fn test_agent() -> Agent {
    Agent::from_po(AgentPo::new(
        "上下文测试 Agent".to_string(),
        vec!["worker".to_string()],
        String::new(),
        Vec::new(),
        String::new(),
        "provider-1".to_string(),
        "admin".to_string(),
    ))
}

#[tokio::test]
async fn open_assembles_prompt_base_with_guidance_and_memory() {
    let ctx = test_ctx().await;
    let _ = crate::config::init();
    crate::service::dao::init_all();
    crate::service::dal::init_all();
    let agent = test_agent();
    let agent_id = agent.po.id.clone();
    let log = Arc::new(Mutex::new(Vec::new()));
    let prompt = Arc::new(FakePromptSource {
        log: log.clone(),
        recall: Arc::new(Mutex::new(vec!["mem-1".to_string()])),
    });
    let context = RuntimeThinkContext::with_turn_context(
        prompt,
        agent,
        Arc::new(StaticTurn {
            guidance: vec!["可以输出 NO_REPLY".to_string()],
        }),
    );
    let run = SomaRun::new(agent_id.clone(), "awaken", ctx.clone()).with_run_id("run-ctx-1");

    let messages = context
        .open(&run, &message("m1"), None)
        .await
        .expect("上下文装配应成功");
    assert_eq!(messages.len(), 2);
    let log = log.lock().unwrap().clone();
    assert!(log.contains(&"trace:run-ctx-1".to_string()), "{log:?}");
    assert!(log.contains(&format!("system:{agent_id}")), "{log:?}");
    assert!(log.contains(&"skills:0".to_string()), "{log:?}");
    assert!(log.contains(&"recall:mem-1".to_string()), "{log:?}");
    assert!(
        log.contains(&"guidance:可以输出 NO_REPLY".to_string()),
        "{log:?}"
    );
    assert!(log.contains(&"current:m1".to_string()), "{log:?}");
}

#[tokio::test]
async fn turn_context_failure_degrades_instead_of_blocking_think() {
    let ctx = test_ctx().await;
    let _ = crate::config::init();
    crate::service::dao::init_all();
    crate::service::dal::init_all();
    let agent = test_agent();
    let agent_id = agent.po.id.clone();
    let log = Arc::new(Mutex::new(Vec::new()));
    let prompt = Arc::new(FakePromptSource {
        log: log.clone(),
        recall: Arc::new(Mutex::new(Vec::new())),
    });
    let context = RuntimeThinkContext::with_turn_context(prompt, agent, Arc::new(FailingTurn));
    let run = SomaRun::new(agent_id, "awaken", ctx.clone()).with_run_id("run-ctx-fail");

    let messages = context
        .open(&run, &message("m3"), None)
        .await
        .expect("业务上下文解析失败不应阻断思考");
    assert_eq!(messages.len(), 2);
    let log = log.lock().unwrap().clone();
    assert!(
        log.iter().any(|entry| entry.starts_with("system:")),
        "{log:?}"
    );
    assert!(
        !log.iter().any(|entry| entry.starts_with("guidance:")),
        "解析失败时不应注入任何动态指引: {log:?}"
    );
}

#[tokio::test]
async fn render_returns_user_message_and_empty_agent_has_no_tools() {
    let ctx = test_ctx().await;
    let prompt = Arc::new(FakePromptSource {
        log: Arc::new(Mutex::new(Vec::new())),
        recall: Arc::new(Mutex::new(Vec::new())),
    });
    let context = RuntimeThinkContext::new(prompt, test_agent());
    assert!(context.tools().is_empty());
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());
    match context.render(&run, &message("m2")).await {
        ChatMessage::User { content } => assert_eq!(content, "content-m2"),
        other => panic!("补充消息应为 User 消息: {other:?}"),
    }
    let _ = ctx;
}

/// 正例：会话中途补发的带图消息 → render 解析附件视觉并升级为 UserMultimodal
///
/// 这是旧链 `legacy_awaken/poll_node` + `append_injected_images_to_last_user`
/// 的等价落点：`ThinkSession::accept` 对已 opened 的补充消息调本函数渲染。
#[sqlx::test]
async fn render_resolves_images_and_upgrades_user_attachment_message_to_multimodal(
    pool: sqlx::SqlitePool,
) {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-mmd", pool);
    let att = crate::service::dal::attachment::dal()
        .create_from_upload(
            ctx.clone(),
            crate::models::attachment::AttachmentUpload {
                original_name: "shot.png".to_string(),
                mime_type: "image/png".to_string(),
                purpose: "message".to_string(),
                bytes: b"fake-image-bytes".to_vec(),
            },
        )
        .await
        .expect("应能落一张测试图");
    let msg = Message::from_po(crate::models::message::MessagePo {
        id: "m-mmd".to_string(),
        from_id: "user-mmd".to_string(),
        to_id: "agent-1".to_string(),
        from_role: common::enums::MessageRole::User,
        content: format!("看这张图 [shot.png](attachment:{})", att.po.id),
        ..Default::default()
    });
    let prompt = Arc::new(FakePromptSource {
        log: Arc::new(Mutex::new(Vec::new())),
        recall: Arc::new(Mutex::new(Vec::new())),
    });
    let context = RuntimeThinkContext::new(prompt, test_agent());
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());

    match context.render(&run, &msg).await {
        ChatMessage::UserMultimodal { text, images } => {
            assert_eq!(images.len(), 1, "带图补充消息应解析出 1 张图");
            assert_eq!(images[0].mime_type, "image/png");
            assert!(text.contains("看这张图"), "{text}");
            assert!(text.contains("shot.png"), "资源行应带附件名: {text}");
        }
        other => panic!("带图 User 补充消息应升级为 UserMultimodal: {other:?}"),
    }
}

/// 反例 A：非 User 来源的补充消息（Agent 发来的附件引用）不注入视觉（历史/系统零图像 part）
#[sqlx::test]
async fn render_keeps_non_user_attachment_message_as_plain_text(pool: sqlx::SqlitePool) {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-mmd2", pool);
    let att = crate::service::dal::attachment::dal()
        .create_from_upload(
            ctx.clone(),
            crate::models::attachment::AttachmentUpload {
                original_name: "shot2.png".to_string(),
                mime_type: "image/png".to_string(),
                purpose: "message".to_string(),
                bytes: b"fake-image-bytes".to_vec(),
            },
        )
        .await
        .expect("应能落一张测试图");
    let msg = Message::from_po(crate::models::message::MessagePo {
        id: "m-agent".to_string(),
        from_id: "agent-2".to_string(),
        to_id: "agent-1".to_string(),
        from_role: common::enums::MessageRole::Agent,
        content: format!("[shot2.png](attachment:{})", att.po.id),
        ..Default::default()
    });
    let prompt = Arc::new(FakePromptSource {
        log: Arc::new(Mutex::new(Vec::new())),
        recall: Arc::new(Mutex::new(Vec::new())),
    });
    let context = RuntimeThinkContext::new(prompt, test_agent());
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());

    match context.render(&run, &msg).await {
        ChatMessage::User { content } => {
            assert!(content.contains("shot2.png"), "{content}");
        }
        other => panic!("非 User 来源不应注入视觉 part: {other:?}"),
    }
}

/// 反例 B：User 来源但附件非图片（PDF / 文本）→ 纯文本 + 资源行，不静默丢说明
#[sqlx::test]
async fn render_keeps_non_image_attachment_as_text_with_resource_line(pool: sqlx::SqlitePool) {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("user-mmd3", pool);
    let att = crate::service::dal::attachment::dal()
        .create_from_text(
            ctx.clone(),
            crate::models::attachment::TextAttachmentCreate {
                file_name: "notes.txt".to_string(),
                content: "plain text".to_string(),
                mime_type: None,
                purpose: Some("message".to_string()),
            },
        )
        .await
        .expect("应能落一个文本附件");
    let msg = Message::from_po(crate::models::message::MessagePo {
        id: "m-txt".to_string(),
        from_id: "user-mmd3".to_string(),
        to_id: "agent-1".to_string(),
        from_role: common::enums::MessageRole::User,
        content: format!("看 [notes.txt](attachment:{})", att.po.id),
        ..Default::default()
    });
    let prompt = Arc::new(FakePromptSource {
        log: Arc::new(Mutex::new(Vec::new())),
        recall: Arc::new(Mutex::new(Vec::new())),
    });
    let context = RuntimeThinkContext::new(prompt, test_agent());
    let run = SomaRun::new("agent-1", "awaken", ctx.clone());

    match context.render(&run, &msg).await {
        ChatMessage::User { content } => {
            assert!(content.contains("notes.txt"), "正文应保留: {content}");
            assert!(
                content.contains("notes.txt") && content.contains("text/plain"),
                "非图片附件应降级为资源行 `{content}`"
            );
        }
        other => panic!("非图片附件不应生成 UserMultimodal: {other:?}"),
    }
}
