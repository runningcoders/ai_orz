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
    match context.render(&message("m2")) {
        ChatMessage::User { content } => assert_eq!(content, "content-m2"),
        other => panic!("补充消息应为 User 消息: {other:?}"),
    }
    let _ = ctx;
}
