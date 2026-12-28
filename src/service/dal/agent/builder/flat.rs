//! FlatPromptBuilder——外部 Agent（Cli/Remote）扁平化 Prompt 构建器
//!
//! 拆分自原 agent.rs（本次文件重构）：把角色分离的消息合成为单条纯文本提示词。
//!
//! # 为什么需要
//!
//! `DefaultPromptBuilder` 产出 OpenAI Chat 协议的 `[System, User]` 角色分离结构，
//! 用于配合 function calling。但外部 Agent 走的是「一段纯文本」协议：
//! - Cli：prompt 通过 stdin 传给子进程（`dao/agent_runtime/codex.rs`）
//! - Remote：prompt 作为 A2A `message.parts[].text` 发送
//!
//! 二者都不解析 Chat role，而 `BrainDal::think` 对 Cli/Remote 分支只取最后一条
//! `ChatMessage::User`（`extract_last_user_prompt`）。若直接复用 `DefaultPromptBuilder`，
//! System 区块（人设 + 技能 + 回复规则）会被整块丢弃——外部 Agent 等于裸跑。
//!
//! # 设计
//!
//! 内层复用 [`super::default::DefaultPromptBuilder`] 的全部区块拼装逻辑，
//! 仅在「初始消息」阶段把多条消息合成为单条，保证 brain 层按角色提取时不丢内容，
//! 且与 Local Agent 输入对齐。用不上的区块拼装方法走
//! [`crate::models::prompt_builder::PromptBuilder`] trait 默认空实现。
//!
//! 每类 Agent Dal 可重写 `prompt_builder()` 换成自己的 Builder 实现，
//! 以适配具体 CLI 的推荐格式（不同 CLI 对 system/user 的摆放要求不同）。

use crate::models::agent::Agent;
use crate::models::cortex_types::ChatMessage;
use crate::models::message::Message;
use crate::models::skill::SkillPo;
use crate::models::user::UserPo;

use super::default::DefaultPromptBuilder;
// ==================== 外部 Agent（Cli/Remote）扁平化 Builder ====================

/// 模板占位符：System 部分（人设 + 技能 + 场景规则）
const PH_SYSTEM: &str = "{system}";
/// 模板占位符：User 部分（上下文 + 历史 + 当前消息）
const PH_USER: &str = "{user}";
/// 模板占位符：完整提示词（System + User，缺省拼接结果）
const PH_PROMPT: &str = "{prompt}";

/// 外部 Agent 提示词构建器：把角色分离的消息合成为单条纯文本提示词
///
/// # 为什么需要
///
/// `DefaultPromptBuilder` 产出 OpenAI Chat 协议的 `[System, User]` 角色分离结构，
/// 用于配合 function calling。但外部 Agent 走的是「一段纯文本」协议：
/// - Cli：prompt 通过 stdin 传给子进程（`dao/agent_runtime/codex.rs`）
/// - Remote：prompt 作为 A2A `message.parts[].text` 发送
///
/// 二者都不解析 Chat role，而 `BrainDal::think` 对 Cli/Remote 分支只取最后一条
/// `ChatMessage::User`（`extract_last_user_prompt`）。若直接复用 `DefaultPromptBuilder`，
/// System 区块（人设 + 技能 + 回复规则）会被整块丢弃——外部 Agent 等于裸跑。
///
/// # 设计
///
/// 内层复用 `DefaultPromptBuilder` 的全部区块拼装逻辑，仅在「初始消息」阶段把多条
/// 消息合成为单条，保证 brain 层按角色提取时不丢内容，且与 Local Agent 输入对齐。
///
/// 每类 Agent Dal 可重写 `prompt_builder()` 换成自己的 Builder 实现，
/// 以适配具体 CLI 的推荐格式（不同 CLI 对 system/user 的摆放要求不同）。
pub struct FlatPromptBuilder {
    inner: DefaultPromptBuilder,
    /// prompt 模板（来自 `ExternalAgentConfig::Cli.prompt_template`）
    pub(crate) prompt_template: Option<String>,
}

impl FlatPromptBuilder {
    /// 创建空的 Builder
    pub fn new() -> Self {
        Self {
            inner: DefaultPromptBuilder::new(),
            prompt_template: None,
        }
    }

    /// 按模板装配提示词
    ///
    /// 支持的占位符（与 `dao/agent_runtime/codex.rs` 的 `{prompt}` 约定兼容）：
    /// - `{system}`：System 部分（人设 + 技能 + 场景规则）
    /// - `{user}`：User 部分（上下文 + 历史 + 当前消息）
    /// - `{prompt}`：完整提示词，即未配置模板时的缺省拼接结果
    ///
    /// 未配置模板时按 `{system}\n\n{user}` 拼接，与 Local Agent 的输入词保持一致。
    fn apply_template(&self, system: &str, user: &str) -> String {
        let full = match (system.is_empty(), user.is_empty()) {
            (true, true) => String::new(),
            (true, false) => user.to_string(),
            (false, true) => system.to_string(),
            (false, false) => format!("{system}\n\n{user}"),
        };
        match &self.prompt_template {
            None => full.clone(),
            Some(template) => template
                .replace(PH_SYSTEM, system)
                .replace(PH_USER, user)
                .replace(PH_PROMPT, &full),
        }
    }

    /// 把角色分离的多条消息合成为单条 User 消息
    ///
    /// Assistant / Tool 消息在初始消息阶段不会出现（它们由 think loop 追加），
    /// 这里一并忽略，避免出现非预期的拼接。
    fn flatten(&self, messages: &[ChatMessage]) -> Vec<ChatMessage> {
        let mut system = String::new();
        let mut user = String::new();
        for m in messages {
            match m {
                ChatMessage::System { content } => {
                    if !system.is_empty() {
                        system.push_str("\n\n");
                    }
                    system.push_str(content);
                }
                ChatMessage::User { content } => {
                    if !user.is_empty() {
                        user.push_str("\n\n");
                    }
                    user.push_str(content);
                }
                // 多模态消息文本化：text part 拼接 + 图像计数占位（Cli/Remote 天然纯文本链路）
                ChatMessage::UserMultimodal { text, images } => {
                    if !user.is_empty() {
                        user.push_str("\n\n");
                    }
                    user.push_str(text);
                    if !images.is_empty() {
                        user.push_str(&format!("\n\n[图片 x{}]", images.len()));
                    }
                }
                _ => {}
            }
        }
        vec![ChatMessage::user(self.apply_template(&system, &user))]
    }

    /// 合成并返回纯文本（供 trace / stat 记录使用）
    fn flatten_text(&self, messages: &[ChatMessage]) -> String {
        self.flatten(messages)
            .into_iter()
            .filter_map(|m| match m {
                ChatMessage::User { content } => Some(content),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

impl Default for FlatPromptBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::models::prompt_builder::PromptBuilder for FlatPromptBuilder {
    fn current_trace_id(&mut self, trace_id: &str) {
        self.inner.current_trace_id(trace_id);
    }

    /// 挂载人设，并顺带捕获该外部 Agent 的 prompt 模板
    fn system_prompt(&mut self, agent: &Agent) {
        self.prompt_template = agent
            .brain
            .as_ref()
            .and_then(|b| b.runtime_config.external_config.as_ref())
            .and_then(|cfg| match cfg {
                crate::models::agent::ExternalAgentConfig::Cli {
                    prompt_template, ..
                } => prompt_template.clone(),
                // A2A Remote 暂无模板配置，走缺省拼接
                crate::models::agent::ExternalAgentConfig::Remote { .. } => None,
            });
        // 外包模式：外部 Agent 不共享我们的工具面，裁掉指向内部工具的引导
        self.inner.set_contract_mode(true);
        self.inner.system_prompt(agent);
    }

    /// 正常唤醒的前序消息与语义召回必须转发：`build()` 走 `inner.awaken_user_part()`，
    /// 走 trait 默认空实现会让 Cli / Remote Agent 静默丢掉这两个区块。
    fn prior_messages(
        &mut self,
        items: &[String],
        scope: crate::models::prompt_builder::PriorMessageScope,
        oldest_ts_ms: Option<i64>,
    ) {
        self.inner.prior_messages(items, scope, oldest_ts_ms);
    }

    fn memory_recall(&mut self, items: &[String]) {
        self.inner.memory_recall(items);
    }

    /// 上下文容量同样必须转发：`build()` 走 `inner`，默认空实现会让 A2A / Codex
    /// Agent 的区块预算静默退化成「不裁」，与主链路形状不一致。
    fn set_context_capacity_tokens(&mut self, capacity: Option<u64>) {
        self.inner.set_context_capacity_tokens(capacity);
    }

    /// 强度配置基准同样必须转发：Flat 意图 Prompt 走 inner，默认空实现会丢掉基准区块。
    fn set_thinking_intensity_base(&mut self, base: Option<common::enums::ThinkingIntensity>) {
        self.inner.set_thinking_intensity_base(base);
    }

    fn settled_reference(&mut self, items: &[String]) {
        self.inner.settled_reference(items);
    }

    fn compacted_context(&mut self, summary: &str) {
        self.inner.compacted_context(summary);
    }

    fn past_memories_reference(&mut self, items: &[String]) {
        self.inner.past_memories_reference(items);
    }

    fn current_message(&mut self, message: &Message) {
        self.inner.current_message(message);
    }

    /// 本轮指引（回复仲裁 + 协作压力）必须转发给 inner：`build()` 用的是
    /// `inner.awaken_user_part()`，走 trait 默认空实现会让 A2A / Codex Agent
    /// 静默丢掉整段信号（既看不到「可以回 NO_REPLY」，也看不到疲劳度）。
    fn set_turn_guidance_lines(&mut self, lines: Vec<String>) {
        self.inner.set_turn_guidance_lines(lines);
    }

    fn skills(&mut self, skills: &[SkillPo]) {
        self.inner.skills(skills);
    }

    fn tool_failures(&mut self, failures: &[(String, u64)]) {
        self.inner.tool_failures(failures);
    }

    fn user_profile(&mut self, user: &UserPo) {
        self.inner.user_profile(user);
    }

    fn project_context(&mut self, project: &crate::models::project::Project) {
        self.inner.project_context(project);
    }

    fn task_context(&mut self, task: &crate::models::task::Task) {
        self.inner.task_context(task);
    }

    fn workspace_context(
        &mut self,
        default_workspace: String,
        user_home: String,
        user_shared_workspace: String,
        user_agent_workspace: Option<String>,
        agent_workspace: Option<String>,
        project_workspace: Option<String>,
    ) {
        self.inner.workspace_context(
            default_workspace,
            user_home,
            user_shared_workspace,
            user_agent_workspace,
            agent_workspace,
            project_workspace,
        );
    }

    fn build(&self) -> String {
        // 与 build_initial_messages 同源，保证 trace 记录与真实输入一致
        self.apply_template(
            &self.inner.awaken_system_part(),
            &self.inner.awaken_user_part(),
        )
    }

    fn build_sleep_prompt(&self, pending_memories_summary: &str, trace_ids: &[String]) -> String {
        self.flatten_text(
            &self
                .inner
                .build_sleep_initial_messages(pending_memories_summary, trace_ids),
        )
    }

    fn build_summary_prompt(
        &self,
        work_summary: &str,
        total_rounds: usize,
        trace_ids: &[String],
    ) -> String {
        self.flatten_text(&self.inner.build_summary_initial_messages(
            work_summary,
            total_rounds,
            trace_ids,
        ))
    }

    fn build_intent_analyze_prompt(&self) -> String {
        self.flatten_text(&self.inner.build_intent_analyze_initial_messages())
    }

    fn intent_analysis(&mut self, analysis: &crate::models::intent_analysis::IntentAnalysis) {
        self.inner.intent_analysis(analysis);
    }

    /// 转发意图增量修订：Flat 的 `build_intent_analyze_initial_messages` 走内层，
    /// 若这里不转发，Cli/Remote 在 `poll_front` 吸收新输入后的重跑将看不到修订内容。
    fn intent_revision(
        &mut self,
        previous: &crate::models::intent_analysis::IntentAnalysis,
        inputs: &[String],
    ) {
        self.inner.intent_revision(previous, inputs);
    }

    /// 转发「对话中追加的输入」：外部 Agent 的重建路径同样要把批次尾插到当前消息之后。
    fn injected_inputs(&mut self, inputs: &[String]) {
        self.inner.injected_inputs(inputs);
    }

    fn build_initial_messages(&self) -> Vec<ChatMessage> {
        self.flatten(&self.inner.build_initial_messages())
    }

    fn build_sleep_initial_messages(
        &self,
        pending_memories_summary: &str,
        trace_ids: &[String],
    ) -> Vec<ChatMessage> {
        self.flatten(
            &self
                .inner
                .build_sleep_initial_messages(pending_memories_summary, trace_ids),
        )
    }

    fn build_summary_initial_messages(
        &self,
        work_summary: &str,
        total_rounds: usize,
        trace_ids: &[String],
    ) -> Vec<ChatMessage> {
        self.flatten(&self.inner.build_summary_initial_messages(
            work_summary,
            total_rounds,
            trace_ids,
        ))
    }

    fn build_intent_analyze_initial_messages(&self) -> Vec<ChatMessage> {
        self.flatten(&self.inner.build_intent_analyze_initial_messages())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::cortex_types::ImagePart;

    #[test]
    fn flatten_multimodal_becomes_text_with_image_placeholder() {
        let builder = FlatPromptBuilder::new();
        let messages = vec![ChatMessage::user_multimodal(
            "看两张图",
            vec![
                ImagePart {
                    mime_type: "image/png".to_string(),
                    data_base64: "QQ==".to_string(),
                },
                ImagePart {
                    mime_type: "image/jpeg".to_string(),
                    data_base64: "Aw==".to_string(),
                },
            ],
        )];
        let flattened = builder.flatten(&messages);
        assert_eq!(flattened.len(), 1);
        match &flattened[0] {
            ChatMessage::User { content } => {
                assert!(content.contains("看两张图"));
                assert!(content.contains("[图片 x2]"));
                assert!(!content.contains("QQ=="), "base64 不得进入扁平化文本");
            }
            other => panic!("期望单条 User 消息，实际 {:?}", other),
        }
    }

    #[test]
    fn flatten_plain_user_unchanged() {
        let builder = FlatPromptBuilder::new();
        let flattened = builder.flatten(&[ChatMessage::user("hi")]);
        match &flattened[0] {
            ChatMessage::User { content } => assert_eq!(content, "hi"),
            other => panic!("期望 User 消息，实际 {:?}", other),
        }
    }

    /// 外部 Agent（A2A / Codex）也必须看到本轮指引（回复仲裁 + 协作压力）：
    /// FlatPromptBuilder 走 trait 默认空实现会静默吞掉整段信号。
    #[test]
    fn forwards_turn_guidance_lines_into_flat_prompt() {
        use crate::models::message::Message;
        use crate::models::prompt_builder::PromptBuilder;
        use common::enums::{MessageRole, MessageType};

        let mut builder = FlatPromptBuilder::new();
        let message = Message::new_with_context(
            "msg-pressure".to_string(),
            None,
            None,
            "test-user".to_string(),
            "agent-test".to_string(),
            MessageRole::User,
            MessageRole::Agent,
            MessageType::Text,
            "CURRENT".to_string(),
            None,
            crate::models::file::FileMeta::default(),
            None,
            None,
            None,
            "test-user".to_string(),
        );
        builder.current_message(&message);
        builder.set_turn_guidance_lines(vec![
            "【回复仲裁】本条来自另一个 Agent，在等你答复；是否回复由你决定。".to_string(),
            "【协作压力】链深 2，疲劳度 24/100。".to_string(),
            "- 本轮指引：请主动收敛".to_string(),
        ]);
        let prompt = builder.build();
        assert!(prompt.contains("【回复仲裁】"), "{prompt}");
        assert!(prompt.contains("【协作压力】链深 2"), "{prompt}");
        assert!(prompt.contains("- 本轮指引：请主动收敛"), "{prompt}");
    }

    #[test]
    fn forwards_intent_revision_into_flat_prompt() {
        use crate::models::intent_analysis::IntentAnalysis;
        use crate::models::prompt_builder::PromptBuilder;

        let mut builder = FlatPromptBuilder::new();
        builder.intent_revision(&IntentAnalysis::default(), &["新输入：改做 B".to_string()]);
        let intent_text = builder
            .build_intent_analyze_initial_messages()
            .into_iter()
            .filter_map(|m| match m {
                ChatMessage::User { content } => Some(content),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            intent_text.contains("新输入：改做 B"),
            "意图增量修订必须转发进扁平 Prompt"
        );
    }

    #[test]
    fn forwards_injected_inputs_into_flat_prompt() {
        use crate::models::message::{Message, MessagePo};
        use crate::models::prompt_builder::PromptBuilder;
        use common::enums::{MessageRole, MessageStatus, MessageType};

        let message = Message::from_po(MessagePo {
            id: "m1".to_string(),
            from_id: "u1".to_string(),
            to_id: "a1".to_string(),
            from_role: MessageRole::User,
            to_role: MessageRole::Agent,
            message_type: MessageType::Text,
            status: MessageStatus::Pending,
            content: "原始请求".to_string(),
            created_at: 1,
            ..Default::default()
        });

        let mut builder = FlatPromptBuilder::new();
        builder.current_message(&message);
        builder.injected_inputs(&["追加：先给我大纲".to_string()]);
        let prompt = builder.build();
        assert!(prompt.contains("原始请求"), "当前消息应保留");
        assert!(
            prompt.contains("追加：先给我大纲"),
            "追加输入必须转发进扁平 Prompt"
        );
    }

    /// 被取消条目的〔用户已取消〕标记与「已取消消息」引导必须同样透传到扁平 Prompt：
    /// flat 走 `inner.awaken_user_part()` 共用同一渲染出口，不另起一套。
    #[test]
    fn flat_prompt_carries_cancelled_marker_and_hint() {
        use crate::models::prompt_builder::{
            CANCELLED_PRIOR_MARKER, PriorMessageScope, PromptBuilder,
        };

        let marked = format!("{CANCELLED_PRIOR_MARKER}\n【消息 ID】m_cancelled");
        let mut builder = FlatPromptBuilder::new();
        builder.prior_messages(
            std::slice::from_ref(&marked),
            PriorMessageScope::Conversation,
            Some(7),
        );
        let prompt = builder.build();
        assert!(prompt.contains("【已取消的消息】"), "{prompt}");
        assert!(prompt.contains(CANCELLED_PRIOR_MARKER), "{prompt}");
    }

    /// 外部 Agent（Cli / Remote）也必须看到正常链路的前序消息与记忆摘要：
    /// FlatPromptBuilder 走 trait 默认空实现会静默吞掉这两个区块。
    #[test]
    fn forwards_prior_messages_and_memory_recall_into_flat_prompt() {
        use crate::models::prompt_builder::{PriorMessageScope, PromptBuilder};

        let mut builder = FlatPromptBuilder::new();
        builder.prior_messages(
            &["MSG1".to_string()],
            PriorMessageScope::Conversation,
            Some(99),
        );
        builder.memory_recall(&["[m1] 摘要".to_string()]);
        let prompt = builder.build();
        assert!(
            prompt.contains("【前序消息（同会话最近消息）】"),
            "{prompt}"
        );
        assert!(prompt.contains("MSG1"), "{prompt}");
        assert!(prompt.contains("before_timestamp=99"), "{prompt}");
        assert!(prompt.contains("【相关记忆（摘要）】"), "{prompt}");
        assert!(prompt.contains("[m1] 摘要"), "{prompt}");
    }
}
