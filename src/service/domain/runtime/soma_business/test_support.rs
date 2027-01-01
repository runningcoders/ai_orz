//! soma_business 测试共用替身（仅测试编译）

use crate::models::cortex_types::{
    ChatMessage, ReasoningItem, ThinkResult, TokenUsage, ToolCallRequest, ToolDescriptor,
};
use crate::models::message::{Message, MessagePo};
use crate::pkg::RequestContext;
use crate::pkg::storage::test_support::init_for_test;
use crate::service::domain::runtime::soma::{CancelToken, Effector, SomaRun, ToolPort};
use crate::service::domain::runtime::soma_business::{
    CompactedTurn, OrganismAction, OrganismSignal, ThinkBrain, ThinkContext, ThinkDelta,
    ThinkError, ThinkRequest, ThinkStreamEvent,
};
use async_trait::async_trait;
use common::error::Result;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// 初始化测试存储并给出系统请求上下文
pub async fn test_ctx() -> RequestContext {
    init_for_test().await;
    RequestContext::new_system()
}

/// 构造一条发给 `agent-1` 的用户消息
pub fn message(id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        from_id: "user-1".to_string(),
        to_id: "agent-1".to_string(),
        from_role: common::enums::MessageRole::User,
        content: format!("content-{id}"),
        ..Default::default()
    })
}

/// 轮询等待条件成立（超时 2s 判失败）
pub async fn wait_until(mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if cond() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("等待条件超时");
}

/// 大脑脚本步骤
pub enum Step {
    /// 推两条增量后返回最终回答
    Final(String),
    /// 不推任何增量、只回终态（模拟「只发终态」的通道：Responses 旧行为 /
    /// non_stream / 降级聚合——终态正文兜底用例用）
    FinalSilent(String),
    /// 返回工具调用请求（可带助手文本）
    ToolCall(Vec<ToolCallRequest>, Option<String>),
    /// 返回带指定 token 用量的工具调用请求（上下文溢出判定用）
    ToolCallWithUsage(Vec<ToolCallRequest>, Option<String>, TokenUsage),
    /// 返回带推理项的工具调用请求（Responses 协议回传）
    ToolCallWithReasoning(Vec<ToolCallRequest>, Option<String>, Vec<ReasoningItem>),
    /// 通知 `entered` 后等取消翻位，返回 `Cancelled`
    WaitCancel,
    /// 直接失败（不可重试类：`ThinkError::Failed`）
    Fail(String),
    /// 瞬时失败（可重试类：`ThinkError::Transient`），不吐任何增量
    TransientFail(String),
    /// 先吐一条正文增量再瞬时失败（已产生可见输出 ⇒ 不得重试）
    TransientAfterDelta(String),
    /// 先吐一条推理摘要增量再瞬时失败（不进用户可见面 ⇒ 仍应重试）
    TransientAfterReasoningDelta(String),
}

/// 按脚本回放的大脑替身（记录每次请求）
pub struct ScriptBrain {
    steps: Mutex<VecDeque<Step>>,
    requests: Arc<Mutex<Vec<ThinkRequest>>>,
    entered: Arc<Notify>,
}

impl ScriptBrain {
    /// 创建脚本大脑
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            requests: Arc::new(Mutex::new(Vec::new())),
            entered: Arc::new(Notify::new()),
        }
    }

    /// 取出共享的请求记录
    pub fn requests(&self) -> Arc<Mutex<Vec<ThinkRequest>>> {
        self.requests.clone()
    }

    /// 取出进入取消等待时的通知口
    pub fn entered(&self) -> Arc<Notify> {
        self.entered.clone()
    }
}

#[async_trait]
impl ThinkBrain for ScriptBrain {
    async fn stream(
        &self,
        _run: &SomaRun,
        request: ThinkRequest,
        on_event: &(dyn Fn(ThinkStreamEvent) + Send + Sync),
        cancel: CancelToken,
    ) -> std::result::Result<ThinkResult, ThinkError> {
        self.requests.lock().unwrap().push(request);
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Step::Fail("脚本步骤用尽".to_string()));
        match step {
            Step::Final(content) => {
                on_event(ThinkStreamEvent::Delta(ThinkDelta {
                    content: "do".into(),
                    reasoning: "think".into(),
                }));
                on_event(ThinkStreamEvent::Delta(ThinkDelta {
                    content: "ne".into(),
                    reasoning: String::new(),
                }));
                Ok(ThinkResult::Final {
                    content,
                    usage: TokenUsage::default(),
                    reasoning_items: Vec::new(),
                })
            }
            Step::FinalSilent(content) => Ok(ThinkResult::Final {
                content,
                usage: TokenUsage::default(),
                reasoning_items: Vec::new(),
            }),
            Step::ToolCall(tool_calls, content) => Ok(ThinkResult::ToolCall {
                content,
                tool_calls,
                usage: TokenUsage::default(),
                reasoning_items: Vec::new(),
            }),
            Step::ToolCallWithUsage(tool_calls, content, usage) => Ok(ThinkResult::ToolCall {
                content,
                tool_calls,
                usage,
                reasoning_items: Vec::new(),
            }),
            Step::ToolCallWithReasoning(tool_calls, content, reasoning_items) => {
                Ok(ThinkResult::ToolCall {
                    content,
                    tool_calls,
                    usage: TokenUsage::default(),
                    reasoning_items,
                })
            }
            Step::WaitCancel => {
                self.entered.notify_one();
                cancel.cancelled().await;
                Err(ThinkError::Cancelled)
            }
            Step::Fail(reason) => Err(ThinkError::Failed(reason)),
            Step::TransientFail(reason) => Err(ThinkError::Transient(reason)),
            Step::TransientAfterDelta(reason) => {
                on_event(ThinkStreamEvent::Delta(ThinkDelta {
                    content: "partial".into(),
                    reasoning: String::new(),
                }));
                Err(ThinkError::Transient(reason))
            }
            Step::TransientAfterReasoningDelta(reason) => {
                on_event(ThinkStreamEvent::Delta(ThinkDelta {
                    content: String::new(),
                    reasoning: "let me think".into(),
                }));
                Err(ThinkError::Transient(reason))
            }
        }
    }
}

/// 最小思考上下文替身（system + 触发消息）
pub struct TestContext {
    tools: Vec<ToolDescriptor>,
}

impl TestContext {
    /// 默认带一个 `echo` 工具描述符
    pub fn new() -> Self {
        Self {
            tools: vec![ToolDescriptor {
                name: "echo".into(),
                description: "echo tool".into(),
                parameters: serde_json::json!({"type": "object"}),
            }],
        }
    }
}

#[async_trait]
impl ThinkContext for TestContext {
    fn tools(&self) -> Vec<ToolDescriptor> {
        self.tools.clone()
    }

    async fn open(
        &self,
        _run: &SomaRun,
        message: &Message,
        compacted: Option<&CompactedTurn>,
    ) -> Result<Vec<ChatMessage>> {
        let mut messages = vec![
            ChatMessage::system("sys"),
            ChatMessage::user(format!("open:{}", message.content())),
        ];
        if let Some(compacted) = compacted {
            messages.insert(
                1,
                ChatMessage::system(format!("compacted:{}", compacted.summary)),
            );
        }
        Ok(messages)
    }

    async fn render(&self, _run: &SomaRun, message: &Message) -> ChatMessage {
        ChatMessage::user(format!("more:{}", message.content()))
    }
}

/// 记录全部动作的效应器替身
pub struct RecordingEffector {
    actions: Arc<Mutex<Vec<OrganismAction>>>,
}

impl RecordingEffector {
    /// 创建效应器及共享动作记录
    pub fn new() -> (Self, Arc<Mutex<Vec<OrganismAction>>>) {
        let actions = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                actions: actions.clone(),
            },
            actions,
        )
    }
}

#[async_trait]
impl Effector<OrganismAction> for RecordingEffector {
    fn supports(&self, _action: &OrganismAction) -> bool {
        true
    }

    async fn execute(&self, _run: &SomaRun, action: OrganismAction) -> Result<()> {
        self.actions.lock().unwrap().push(action);
        Ok(())
    }
}

/// 记录动作摘要（便于断言）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedAction {
    /// 思考增量
    Delta { content: String, reasoning: String },
    /// 轮次级思考输出
    Round {
        round: usize,
        reasoning: String,
        content: String,
    },
    /// 最终答复
    Reply { to: String, content: String },
    /// 语音 turn 提交（一次发言 = 一条消息）
    VoiceTurn {
        voice_id: String,
        transcript: String,
        reply: String,
    },
    /// 语音思考流结束（收尾边界，无正文）
    VoiceSpeechEnd { voice_id: String },
    /// 反射输出事件
    ReflexOutput { output_kind: String },
}

/// 把动作列表压成可比较摘要
pub fn summarize(actions: &Arc<Mutex<Vec<OrganismAction>>>) -> Vec<RecordedAction> {
    actions
        .lock()
        .unwrap()
        .iter()
        .map(|action| match action {
            OrganismAction::ThinkDelta { content, reasoning } => RecordedAction::Delta {
                content: content.clone(),
                reasoning: reasoning.clone(),
            },
            OrganismAction::ThinkRound {
                round,
                reasoning,
                content,
                ..
            } => RecordedAction::Round {
                round: *round,
                reasoning: reasoning.clone(),
                content: content.clone(),
            },
            OrganismAction::Reply { to, content, .. } => RecordedAction::Reply {
                to: to.id().to_string(),
                content: content.clone(),
            },
            OrganismAction::VoiceTurn {
                voice_id,
                transcript,
                reply,
                ..
            } => RecordedAction::VoiceTurn {
                voice_id: voice_id.clone(),
                transcript: transcript.clone(),
                reply: reply.clone(),
            },
            OrganismAction::VoiceSpeechEnd { voice_id } => RecordedAction::VoiceSpeechEnd {
                voice_id: voice_id.clone(),
            },
            OrganismAction::ReflexOutput { event } => RecordedAction::ReflexOutput {
                output_kind: event.output_kind.clone(),
            },
        })
        .collect()
}

/// 工具调用记录（call_id, tool_name）
pub type ToolCallLog = Arc<Mutex<Vec<(String, String)>>>;

/// 立即回显 `echo:<tool_name>` 的工具端口替身
pub struct EchoToolPort {
    calls: ToolCallLog,
}

impl EchoToolPort {
    /// 创建替身及共享调用记录（call_id, tool_name）
    pub fn new() -> (Self, ToolCallLog) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                calls: calls.clone(),
            },
            calls,
        )
    }
}

#[async_trait]
impl ToolPort<OrganismSignal> for EchoToolPort {
    fn name(&self) -> &str {
        "echo-tool-port"
    }

    fn supports(&self, call: &OrganismSignal) -> bool {
        matches!(call, OrganismSignal::ToolCall { .. })
    }

    async fn execute(
        &self,
        _run: &SomaRun,
        call: OrganismSignal,
    ) -> Result<Option<OrganismSignal>> {
        let OrganismSignal::ToolCall {
            call_id, tool_name, ..
        } = call
        else {
            return Ok(None);
        };
        self.calls
            .lock()
            .unwrap()
            .push((call_id.clone(), tool_name.clone()));
        Ok(Some(OrganismSignal::tool_result(
            call_id,
            format!("echo:{tool_name}"),
            false,
        )))
    }
}
