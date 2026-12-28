//! 慢通路思考会话：大脑 ↔ 工具回路的轮次状态机
//!
//! 会话只负责编排：等输入 → 调大脑（流式）→ 派发工具调用 → 等回执 → 再调大脑，
//! 最终答复经 [`OrganismAction::Reply`] 交效应器。上下文拼装、模型协议、工具执行
//! 全部在端口之外；外部新消息与工具回执在收件箱汇合，由会话在轮次边界自决吸收。

use crate::models::cortex_types::{ChatMessage, ModelCallOptions, ThinkResult};
use crate::models::message::Message;
use crate::service::domain::runtime::soma::{CancelToken, Processor, RunContext, Session, SomaRun};
use crate::service::domain::runtime::soma_business::{
    OrganismAction, OrganismSignal, ThinkBrain, ThinkContext, ThinkDelta, ThinkError, ThinkRequest,
};
use async_trait::async_trait;
use common::error::{Result, err};
use std::collections::HashSet;
use std::sync::Arc;

/// 慢通路处理器：每次 Run 打开一个独立的 [`ThinkSession`]
pub struct ThinkProcessor {
    context: Arc<dyn ThinkContext>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
}

impl ThinkProcessor {
    /// 装配处理器（上下文端口 + 大脑端口 + 模型调用参数）
    pub fn new(
        context: Arc<dyn ThinkContext>,
        brain: Arc<dyn ThinkBrain>,
        options: ModelCallOptions,
    ) -> Self {
        Self {
            context,
            brain,
            options,
        }
    }
}

impl Processor<OrganismSignal, OrganismAction> for ThinkProcessor {
    fn name(&self) -> &str {
        "think-processor"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        Ok(Box::new(ThinkSession {
            context: self.context.clone(),
            brain: self.brain.clone(),
            options: self.options.clone(),
            messages: Vec::new(),
            opened: false,
            reply_target: None,
            awaiting: HashSet::new(),
            pending: Vec::new(),
        }))
    }
}

/// 一轮模型调用的走向
enum RoundOutcome {
    /// 已产出最终答复（或空内容收尾），等轮后检查点决定是否继续
    Final,
    /// 已派出工具调用，等回执补齐
    ToolCalls,
    /// 被取消，会话安静退出
    Cancelled,
    /// 模型调用失败
    Failed(String),
}

struct ThinkSession {
    context: Arc<dyn ThinkContext>,
    brain: Arc<dyn ThinkBrain>,
    options: ModelCallOptions,
    /// 当前对话（随工具往返与补充消息增长）
    messages: Vec<ChatMessage>,
    /// 是否已按首条消息装配过首轮对话
    opened: bool,
    /// 最近一条接收到的消息（最终答复的交付对象）
    reply_target: Option<Arc<Message>>,
    /// 已发出 `ToolCall`、尚待回执的 call_id
    awaiting: HashSet<String>,
    /// 等待工具回执期间到达的补充消息：待回执补齐后再并入对话，
    /// 保证 `assistant(tool_calls)` 后紧跟对应的 `tool` 消息
    pending: Vec<ChatMessage>,
}

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for ThinkSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let cancel = cx.cancel_token();
        let run = cx.run().clone();
        let mut ready = false;
        loop {
            // 收集阶段：攒够「有输入且没有未决工具调用」才进入下一轮模型调用
            while !ready {
                let Some(signal) = recv(&cx, &cancel).await else {
                    return Ok(());
                };
                ready = self.accept(&run, signal).await?;
            }
            // 轮前检查点：非阻塞吸收箱内已到达的输入（连发消息一次带走）
            while let Some(signal) = cx.inbox().try_recv() {
                let _ = self.accept(&run, signal).await?;
            }
            match self.think_round(&cx, &run, &cancel).await? {
                RoundOutcome::Cancelled => return Ok(()),
                RoundOutcome::Failed(reason) => {
                    return Err(err!(Internal, "思考失败: {reason}"));
                }
                RoundOutcome::ToolCalls => ready = false,
                RoundOutcome::Final => {
                    // 轮后检查点：有补充输入就继续下一轮，否则会话结束
                    let mut more = false;
                    while let Some(signal) = cx.inbox().try_recv() {
                        if self.accept(&run, signal).await? {
                            more = true;
                        }
                    }
                    if !more {
                        return Ok(());
                    }
                    ready = true;
                }
            }
        }
    }
}

impl ThinkSession {
    /// 吸收一条收件箱信号；返回「是否可以进入下一轮模型调用」
    async fn accept(&mut self, run: &SomaRun, signal: OrganismSignal) -> Result<bool> {
        match signal {
            OrganismSignal::Message { message } => {
                if self.opened {
                    let rendered = self.context.render(&message);
                    if self.awaiting.is_empty() {
                        self.messages.push(rendered);
                    } else {
                        self.pending.push(rendered);
                    }
                } else {
                    self.messages = self.context.open(run, &message).await?;
                    self.opened = true;
                }
                self.reply_target = Some(message);
                Ok(self.awaiting.is_empty())
            }
            OrganismSignal::ToolResult {
                call_id, content, ..
            } => {
                if !self.awaiting.remove(&call_id) {
                    crate::log_warn!(
                        &run.ctx,
                        "soma.think",
                        agent_id = %run.agent_id,
                        run_id = %run.run_id,
                        call_id = %call_id,
                        "收到未在等待中的工具结果，已忽略"
                    );
                    return Ok(false);
                }
                self.messages.push(ChatMessage::tool(call_id, content));
                if !self.awaiting.is_empty() {
                    return Ok(false);
                }
                self.messages.append(&mut self.pending);
                Ok(true)
            }
            // 路由错投的其它信号：不进入思考对话
            OrganismSignal::ReflexFrame { .. } | OrganismSignal::ToolCall { .. } => Ok(false),
        }
    }

    /// 发起一轮流式思考并按终态更新对话状态
    async fn think_round(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        run: &SomaRun,
        cancel: &CancelToken,
    ) -> Result<RoundOutcome> {
        if cancel.is_cancelled() {
            return Ok(RoundOutcome::Cancelled);
        }
        let request = ThinkRequest {
            messages: self.messages.clone(),
            tools: self.context.tools(),
            options: self.options.clone(),
        };
        let on_delta = |delta: ThinkDelta| {
            let action = OrganismAction::ThinkDelta {
                content: delta.content,
                reasoning: delta.reasoning,
            };
            if let Err(e) = cx.emit_action(action) {
                crate::log_warn!(&run.ctx, "soma.think", error = %e, "思考增量投递失败");
            }
        };
        let result = self
            .brain
            .stream(run, request, &on_delta, cancel.clone())
            .await;
        if cancel.is_cancelled() {
            return Ok(RoundOutcome::Cancelled);
        }
        match result {
            Err(ThinkError::Cancelled) => Ok(RoundOutcome::Cancelled),
            Err(ThinkError::Failed(reason)) => Ok(RoundOutcome::Failed(reason)),
            Ok(ThinkResult::Final { content, .. }) => {
                self.finish_with_reply(cx, &content)?;
                Ok(RoundOutcome::Final)
            }
            Ok(ThinkResult::ToolCall {
                content,
                tool_calls,
                ..
            }) => {
                if tool_calls.is_empty() {
                    let content = content.unwrap_or_default();
                    self.finish_with_reply(cx, &content)?;
                    return Ok(RoundOutcome::Final);
                }
                self.messages.push(ChatMessage::Assistant {
                    content: content.filter(|c| !c.trim().is_empty()),
                    tool_calls: Some(tool_calls.clone()),
                });
                self.awaiting.clear();
                for call in tool_calls {
                    self.awaiting.insert(call.id.clone());
                    cx.emit_signal(OrganismSignal::tool_call(
                        call.id,
                        call.name,
                        call.arguments,
                    ))?;
                }
                Ok(RoundOutcome::ToolCalls)
            }
        }
    }

    /// 非空答复交给效应器，并把助手文本记入对话历史
    fn finish_with_reply(
        &mut self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        content: &str,
    ) -> Result<()> {
        if content.trim().is_empty() {
            return Ok(());
        }
        if let Some(to) = self.reply_target.clone() {
            cx.emit_action(OrganismAction::Reply {
                to,
                content: content.to_string(),
            })?;
        }
        self.messages.push(ChatMessage::assistant(content));
        Ok(())
    }
}

/// 等一条收件箱信号；取消优先于入队信号
async fn recv(
    cx: &RunContext<OrganismSignal, OrganismAction>,
    cancel: &CancelToken,
) -> Option<OrganismSignal> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        signal = cx.inbox().recv() => signal,
    }
}

#[cfg(test)]
#[path = "think_tests.rs"]
mod tests;
