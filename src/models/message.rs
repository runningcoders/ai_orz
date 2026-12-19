//! Message 实体
//!
//! 对应 SQL 建表语句：`migrations/20260420000000_initial.sql`
//!
//! 存储设计：
//! - Text 消息：content 直接存储文本内容，file_meta 为默认值
//! - Image/File/Audio/Video 附件：content 存储文件相对路径，file_meta 存储元数据（路径、大小、MIME类型）

use crate::models::file::FileMeta;
use crate::models::tool::ToolCallTraceRef;
use common::constants::utils;
use common::enums::{FileType, MessageRole, MessageStatus, MessageType};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use sqlx::types::Json;

/// Message 业务实体
///
/// 组合 MessagePo，作为业务层核心对象
#[derive(Debug, Clone)]
pub struct Message {
    /// 底层持久化对象
    pub po: MessagePo,
    /// 搜索匹配元信息（搜索时填充，普通查询为 None）
    pub search_match: Option<crate::models::vector::SearchMatchInfo>,
}

impl Message {
    /// 从 Po 创建 Message
    pub fn from_po(po: MessagePo) -> Self {
        Self {
            po,
            search_match: None,
        }
    }

    /// 转换为 Po
    pub fn into_po(self) -> MessagePo {
        self.po
    }

    /// 获取消息 ID
    pub fn id(&self) -> &str {
        self.po.id.as_str()
    }

    /// 获取项目 ID（如果有）
    pub fn project_id(&self) -> Option<&str> {
        self.po.project_id.as_deref()
    }

    /// 获取任务 ID（如果有）
    pub fn task_id(&self) -> Option<&str> {
        self.po.task_id.as_deref()
    }

    /// 获取消息类型
    pub fn message_type(&self) -> MessageType {
        self.po.message_type
    }

    pub fn from_role(&self) -> MessageRole {
        self.po.from_role
    }

    pub fn to_role(&self) -> MessageRole {
        self.po.to_role
    }

    /// 获取来源 ID
    pub fn from_id(&self) -> &str {
        &self.po.from_id
    }

    /// 获取目标 ID
    pub fn to_id(&self) -> &str {
        &self.po.to_id
    }

    /// 获取消息内容
    pub fn content(&self) -> &str {
        &self.po.content
    }

    /// 获取创建时间（毫秒时间戳）
    pub fn created_at(&self) -> i64 {
        self.po.created_at
    }

    /// 获取根消息 ID（消息链标识）
    pub fn root_id(&self) -> Option<&str> {
        self.po.root_id.as_deref()
    }

    /// 获取消息状态
    pub fn status(&self) -> MessageStatus {
        self.po.status
    }

    /// 获取回复的消息 ID
    pub fn reply_to_id(&self) -> Option<&str> {
        self.po.reply_to_id.as_deref()
    }

    /// 获取文件类型（附件消息才有值）
    pub fn file_type(&self) -> Option<common::enums::FileType> {
        self.po.file_type
    }

    /// 获取文件元数据（附件消息才有值）
    /// 只有当 file_type 有值时才返回 Some
    pub fn file_meta(&self) -> Option<&crate::models::file::FileMeta> {
        // file_type 存在时才视为附件消息
        if self.po.file_type.is_some() {
            Some(&self.po.file_meta.0)
        } else {
            None
        }
    }

    /// 正文中的资源引用 id，按 scheme 分桶：`(attachment_ids, artifact_ids)`，去重保序
    ///
    /// 「这条消息引了哪些资源」是消息自身的属性，故与 [`Self::attachment_ref_ids`]
    /// 同留在 models：runtime 的唤醒装配与消息域的投递断言都要用，放进任一域都会
    /// 形成域间引用。
    pub fn resource_ref_ids(&self) -> (Vec<String>, Vec<String>) {
        classify_resource_ref_ids(self.content())
    }

    /// 当前消息携带的附件 id：纯附件消息（正文即 id）+ 正文里的 `attachment:` 引用
    ///
    /// 去重保序，纯附件形态排在首位。
    pub fn attachment_ref_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        // 附件消息的正文就是附件 id（file_meta 有值才算）
        if self.file_meta().is_some() {
            ids.push(self.content().to_string());
        }
        for id in self.resource_ref_ids().0 {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    /// 将消息格式化为 Prompt 可读的字符串
    ///
    /// 委托给 MessagePo::to_prompt()
    pub fn to_prompt(&self) -> String {
        self.po.to_prompt()
    }

    /// 轻量上下文行（委托给 MessagePo::to_context_line）
    pub fn to_context_line(&self) -> String {
        self.po.to_context_line()
    }

    /// 创建新 Message（完整参数，指定 project_id 和 task_id）
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_context(
        id: String,
        project_id: Option<String>,
        task_id: Option<String>,
        from_id: String,
        to_id: String,
        from_role: MessageRole,
        to_role: MessageRole,
        message_type: MessageType,
        content: String,
        file_type: Option<FileType>,
        file_meta: FileMeta,
        reply_to_id: Option<String>,
        root_id: Option<String>,
        organization_id: Option<String>,
        created_by: String,
    ) -> Self {
        let po = MessagePo::new(
            id,
            project_id,
            task_id,
            from_id,
            to_id,
            from_role,
            to_role,
            message_type,
            content,
            file_type,
            file_meta,
            reply_to_id,
            root_id,
            organization_id,
            created_by,
        );
        Self::from_po(po)
    }

    /// 创建新 Message（兼容旧接口，向后兼容）
    #[deprecated = "Use new_with_context instead to support project context"]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        task_id: String,
        from_id: String,
        to_id: String,
        from_role: MessageRole,
        to_role: MessageRole,
        message_type: MessageType,
        content: String,
        file_type: Option<FileType>,
        file_meta: FileMeta,
        created_by: String,
    ) -> Self {
        Self::new_with_context(
            id,
            None,
            Some(task_id),
            from_id,
            to_id,
            from_role,
            to_role,
            message_type,
            content,
            file_type,
            file_meta,
            None,
            None,
            None,
            created_by,
        )
    }
}

/// MessagePo 持久化对象
#[derive(Debug, Clone, Serialize, Deserialize, FromRow, Default, derive_builder::Builder)]
#[builder(setter(into), default)]
pub struct MessagePo {
    /// 消息 ID
    pub id: String,
    /// 关联项目 ID（可为空，没有项目时为 None）
    pub project_id: Option<String>,
    /// 关联任务 ID（可为空，没有任务时为 None）
    pub task_id: Option<String>,
    /// 来源 ID（如果是用户发送则为用户 ID，如果是 Agent 发送则为 Agent ID）
    pub from_id: String,
    /// 目标 ID（如果是发给用户则为用户 ID，如果是发给 Agent 则为 Agent ID）
    pub to_id: String,
    /// 发送者角色
    pub from_role: MessageRole,
    /// 接收者角色
    pub to_role: MessageRole,
    /// 消息类型
    pub message_type: MessageType,
    /// 文件类型（附件消息才有值，None 表示纯文本消息）
    pub file_type: Option<FileType>,
    /// 消息处理状态（事件总线跟踪用）
    pub status: MessageStatus,
    /// 消息内容
    /// - Text / Mixed: 存储完整正文（资源引用以 `[名称](attachment:id)` 混排）
    /// - Audio（语音消息）: 新形态存音频附件引用（+ 可选附言；渠道自带转写时前置
    ///   `[语音转写]`，转写同步写入音频附件 `description`；其余由 `listen_audio` 按需写回）；
    ///   历史存量存附件 id
    /// - 其他附件: 存储文件相对路径（相对于附件存储根目录）
    pub content: String,
    /// 文件元数据 JSON
    /// - Text / Mixed / 新形态 Audio: 默认空结构（附件由正文引用定位）
    /// - 历史存量附件（含旧 Audio）: 存储文件路径、大小、MIME 类型等元信息
    pub file_meta: Json<FileMeta>,
    /// 引用/回复的父消息 ID（支持消息链）
    /// - 用户回复某条消息时使用
    /// - 工具调用结果关联请求消息时使用
    /// - Agent 思考过程关联上下文时使用
    pub reply_to_id: Option<String>,
    /// 消息链根消息 ID（方便按链拉取）
    /// - 新消息链的首条消息 root_id = 自身 id
    /// - 后续消息继承父消息的 root_id
    pub root_id: Option<String>,
    /// 外部渠道消息键（形如 `"lark:om_xxx"`，渠道前缀防跨渠道撞键）
    /// - 入站：渠道消息落库时随消息写入
    /// - 出站：推送成功后按内部消息 ID 回写
    /// - 入站适配按渠道 parent_id/root_id 反查此字段，解析消息链父消息
    pub external_key: Option<String>,
    /// 外部渠道话题键（形如 `"omt_xxx"`，飞书「话题」唯一标识）
    /// - 入站：话题消息落库时随消息写入（同话题内所有消息共享）
    /// - 出站：按是否存在话题选择普通回复 / 话题回复
    /// - 普通私信与非话题回复为 `None`
    pub thread_id: Option<String>,
    /// 外部渠道会话键（形如飞书 `"oc_xxx"`，私聊 / 群聊均有）
    /// - 入站：随消息写入，作为入站路由与会话绑定键
    /// - 出站：无引用回复目标时可按会话直发
    pub chat_id: Option<String>,
    /// 外部渠道 @ 提及原始信息（平台侧存档，JSON 数组）
    ///
    /// 命中本系统 Agent 的提及已在正文替换为内部协议 `[@name](agent:<id>)`；
    /// 未命中的保留 `@name` 展示。两种情况下平台原始 ID 都在此完整保留。
    pub external_mentions: Json<Vec<common::mention::ExternalMention>>,
    /// 所属用户 ID（消息三身份之一，空串 = 无归属）
    ///
    /// 与 `from_id` / `to_id` 正交：那两个回答「谁发给谁」，本字段回答
    /// 「这条消息为谁而发」。消费侧 `rebuild_context` 用它填 `ctx.user_id`，
    /// 而 `ctx.user_id` 是工具凭据解析、用户画像注入、`AI_ORZ_USER_ID`
    /// 环境变量的唯一来源。
    ///
    /// 写入规则（见 `service::domain::message::delivery`）：
    /// - 用户发来的消息 → 发送者本人
    /// - Agent 发给用户 → 收件用户
    /// - Agent 发给 Agent → 交付链的归属用户（派单 / 协作 / 通知）
    ///
    /// ⚠️ 历史实现把归属用户塞进 `from_id`（用户身份中继），以便被唤醒的
    /// Agent 拿到用户上下文；那会抹掉真实派发者并让 Final 路由需要特例改道。
    /// 本字段落地后 `from_id` 只表示真实发送者。
    pub root_user_id: String,
    /// 组织 ID（用于异步消费时重建上下文）
    pub organization_id: Option<String>,
    /// 创建人 ID
    pub created_by: String,
    /// 最后修改人 ID
    pub modified_by: String,
    /// 创建时间戳（毫秒）
    pub created_at: i64,
    /// 更新时间戳（毫秒）
    pub updated_at: i64,
}

impl MessagePo {
    /// 替换外部渠道提及存档
    ///
    /// PO 内部封装 JSON 存储细节，避免 Domain 层直接依赖 `sqlx::types::Json`。
    pub fn set_external_mentions(&mut self, mentions: Vec<common::mention::ExternalMention>) {
        self.external_mentions = Json(mentions);
    }

    /// 外部渠道提及存档（只读）
    pub fn external_mentions(&self) -> &[common::mention::ExternalMention] {
        &self.external_mentions.0
    }

    /// 角色在 Prompt 中的统一标签（完整块与轻量行共用，避免两处口径漂移）
    fn prompt_role_label(&self) -> &'static str {
        match self.from_role {
            MessageRole::User => "用户",
            MessageRole::Agent => "Agent",
            MessageRole::System => "系统",
        }
    }

    /// 轻量上下文行：`用户: 内容`
    ///
    /// 与 [`Self::to_prompt`] 的完整结构块区分：不输出消息 ID / 类型 / 关联，
    /// 只保留「谁说的 + 说了什么」，供小脑判定等短上下文场景使用；
    /// 角色标签复用同一口径。正文为空（如无文本的图片 / 文件消息）时返回空串，
    /// 由调用方按空行丢弃，避免产出 `用户:` 这类无信息空壳。
    pub fn to_context_line(&self) -> String {
        let content = self.content.trim();
        if content.is_empty() {
            return String::new();
        }
        format!("{}: {}", self.prompt_role_label(), content)
    }

    /// 将消息格式化为 Prompt 可读的完整结构块
    ///
    /// 包含所有关键字段：消息ID、发送者、消息类型、回复关联、任务/项目关联、内容
    /// 使用统一的【】标识格式，便于大模型识别和提取
    pub fn to_prompt(&self) -> String {
        let role_name = self.prompt_role_label();

        let msg_type_label = match self.message_type {
            MessageType::Text => "文本消息",
            MessageType::Image => "图片消息",
            MessageType::File => "文件消息",
            MessageType::Audio => "音频消息",
            MessageType::Video => "视频消息",
            MessageType::ToolCallRequest => "工具调用请求",
            MessageType::ToolCallResult => "工具执行结果",
            MessageType::ConfirmRequest => "确认请求",
            MessageType::ConfirmResponse => "确认回复",
            MessageType::TaskAssignment => "任务分配通知",
            MessageType::TaskDispatchNotification => "任务调度通知",
            MessageType::ProjectFollowupNotification => "项目跟进通知",
            MessageType::AgentNotify => "Agent 知会通知",
            MessageType::Mixed => "混排消息",
            MessageType::TaskCompleted => "任务完成回执",
            MessageType::TaskPendingReview => "任务待验收知会",
            MessageType::ScheduleTrigger => "日程触发通知",
        };

        let content_label = match self.message_type {
            MessageType::ToolCallResult => "执行结果",
            MessageType::ToolCallRequest => "调用详情",
            _ => "消息内容",
        };

        let mut msg_parts = vec![format!("【消息 ID】{}", self.id)];

        // 外部渠道坐标：群 / 话题 / 原始消息 ID。大脑要调用 lark_cli 等渠道工具
        // 做更深入的信息获取时，这些 ID 是工具入参的唯一来源；内部消息没有这些
        // 字段，自然省略。放在发送者之前，保证模型先看到「这条消息来自哪个会话」。
        if let Some(external_key) = self.external_key.as_deref().filter(|key| !key.is_empty()) {
            msg_parts.push(format!("【外部消息 ID】{external_key}"));
        }
        if let Some(chat_id) = self.chat_id.as_deref().filter(|id| !id.is_empty()) {
            msg_parts.push(format!("【会话 ID】{chat_id}"));
        }
        if let Some(thread_id) = self.thread_id.as_deref().filter(|id| !id.is_empty()) {
            msg_parts.push(format!("【话题 ID】{thread_id}"));
        }

        msg_parts.push(format!("【发送者】{}", role_name));
        msg_parts.push(format!("【消息类型】{}", msg_type_label));

        if let Some(reply_to) = &self.reply_to_id {
            msg_parts.push(format!("【回复消息】{}", reply_to));
        }

        if let Some(root) = &self.root_id {
            msg_parts.push(format!("【消息链】{}", root));
        }

        if let Some(task_id) = &self.task_id {
            msg_parts.push(format!("【关联任务】{}", task_id));
        }

        if let Some(project_id) = &self.project_id {
            msg_parts.push(format!("【关联项目】{}", project_id));
        }

        msg_parts.push(format!("\n【{}】\n{}", content_label, self.content));

        msg_parts.join("\n")
    }

    /// 创建新的 MessagePo
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        project_id: Option<String>,
        task_id: Option<String>,
        from_id: String,
        to_id: String,
        from_role: MessageRole,
        to_role: MessageRole,
        message_type: MessageType,
        content: String,
        file_type: Option<FileType>,
        file_meta: FileMeta,
        reply_to_id: Option<String>,
        root_id: Option<String>,
        organization_id: Option<String>,
        created_by: String,
    ) -> Self {
        let now = utils::current_timestamp_ms();
        Self {
            id,
            project_id,
            task_id,
            from_id,
            to_id,
            from_role,
            to_role,
            message_type,
            file_type,
            status: MessageStatus::default(),
            content,
            file_meta: Json(file_meta),
            reply_to_id,
            root_id,
            external_key: None,
            thread_id: None,
            chat_id: None,
            external_mentions: Json(Vec::new()),
            // 默认无归属：由投递层（delivery）按三身份规则显式赋值。
            // 构造点有几十处，签名保持稳定，避免为「加一个身份列」牵动全仓。
            root_user_id: String::new(),
            organization_id,
            created_by: created_by.clone(),
            modified_by: created_by,
            created_at: now,
            updated_at: now,
        }
    }
}

/// 统一工具调用消息内容
///
/// 不管是请求还是结果，都用这个结构存储在 message.content 中
/// 对应 MessageType::ToolCallRequest 或 MessageType::ToolCallResult
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallMessage {
    /// 工具调用请求 ID（每个请求唯一，结果中需要对应）
    pub request_id: String,
    /// 工具 ID
    pub tool_id: String,
    /// 工具名称（便于日志查看）
    pub tool_name: String,
    /// 关联项目 ID
    pub project_id: Option<String>,
    /// 关联任务 ID
    pub task_id: Option<String>,
    /// 发起方 ID（谁发起的这次调用）
    pub from_id: String,
    /// 目标执行方 ID（谁来执行这个调用）
    pub to_id: String,
    /// 引用的父消息 ID（支持消息链）
    pub reply_to_id: Option<String>,
    /// 调用参数（请求时有效）JSON 格式
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<serde_json::Value>,
    /// 调用结果（完成后有效）JSON 格式
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// 是否执行成功（结果时有效）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_success: Option<bool>,
    /// 错误信息（执行失败时有值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// 大结果附件元数据（当结果太大放不下 content 时使用）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_file_meta: Option<FileMeta>,
    /// 轻量工具调用追踪引用（结果消息有效），最小包含真实 `{ tool_id, call_id }`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_ref: Option<ToolCallTraceRef>,
    /// 发起方的 log_id（用于异步路径重建 ctx）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_log_id: Option<String>,
    /// 发起方的 user_id（用于异步路径重建 ctx）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_user_id: Option<String>,
    /// 发起方的 model_provider_id（用于异步路径重建 ctx）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_model_provider_id: Option<String>,
    /// 发起方的 model_name（用于异步路径重建 ctx）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_model_name: Option<String>,
}

impl ToolCallMessage {
    /// 创建新的工具调用请求
    #[allow(clippy::too_many_arguments)]
    pub fn new_request(
        request_id: String,
        tool_id: String,
        tool_name: String,
        project_id: Option<String>,
        task_id: Option<String>,
        from_id: String,
        to_id: String,
        reply_to_id: Option<String>,
        args: serde_json::Value,
    ) -> Self {
        Self {
            request_id,
            tool_id,
            tool_name,
            project_id,
            task_id,
            from_id,
            to_id,
            reply_to_id,
            args: Some(args),
            result: None,
            is_success: None,
            error_message: None,
            result_file_meta: None,
            trace_ref: None,
            from_log_id: None,
            from_user_id: None,
            from_model_provider_id: None,
            from_model_name: None,
        }
    }

    /// 创建工具调用完成响应（成功）
    pub fn new_success_result(
        &self,
        result: serde_json::Value,
        result_file_meta: Option<FileMeta>,
    ) -> Self {
        Self {
            request_id: self.request_id.clone(),
            tool_id: self.tool_id.clone(),
            tool_name: self.tool_name.clone(),
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            from_id: self.to_id.clone(), // 执行方反过来返回给原发起方
            to_id: self.from_id.clone(),
            reply_to_id: self.reply_to_id.clone(),
            args: None,
            result: Some(result),
            is_success: Some(true),
            error_message: None,
            result_file_meta,
            trace_ref: None,
            from_log_id: self.from_log_id.clone(),
            from_user_id: self.from_user_id.clone(),
            from_model_provider_id: self.from_model_provider_id.clone(),
            from_model_name: self.from_model_name.clone(),
        }
    }

    /// 创建工具调用完成响应（失败）
    pub fn new_error_result(&self, error_message: String) -> Self {
        Self {
            request_id: self.request_id.clone(),
            tool_id: self.tool_id.clone(),
            tool_name: self.tool_name.clone(),
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            from_id: self.to_id.clone(), // 执行方反过来返回给原发起方
            to_id: self.from_id.clone(),
            reply_to_id: self.reply_to_id.clone(),
            args: None,
            result: None,
            is_success: Some(false),
            error_message: Some(error_message),
            result_file_meta: None,
            trace_ref: None,
            from_log_id: self.from_log_id.clone(),
            from_user_id: self.from_user_id.clone(),
            from_model_provider_id: self.from_model_provider_id.clone(),
            from_model_name: self.from_model_name.clone(),
        }
    }

    /// 创建工具调用完成响应（失败，带有错误结果数据）
    pub fn new_error_result_with_data(
        &self,
        result: serde_json::Value,
        error_message: String,
    ) -> Self {
        Self {
            request_id: self.request_id.clone(),
            tool_id: self.tool_id.clone(),
            tool_name: self.tool_name.clone(),
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            from_id: self.to_id.clone(), // 执行方反过来返回给原发起方
            to_id: self.from_id.clone(),
            reply_to_id: self.reply_to_id.clone(),
            args: None,
            result: Some(result),
            is_success: Some(false),
            error_message: Some(error_message),
            result_file_meta: None,
            trace_ref: None,
            from_log_id: self.from_log_id.clone(),
            from_user_id: self.from_user_id.clone(),
            from_model_provider_id: self.from_model_provider_id.clone(),
            from_model_name: self.from_model_name.clone(),
        }
    }
}

/// 任务分配消息内容
///
/// 存储在 message.content 中，对应 MessageType::TaskAssignment
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskAssignmentMessage {
    /// 任务 ID
    pub task_id: String,
    /// 任务标题
    pub task_title: String,
    /// 任务描述（可选）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_description: Option<String>,
    /// 关联项目 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// 分配者 ID
    pub from_id: String,
    /// 接收 Agent ID
    pub to_agent_id: String,
}

impl TaskAssignmentMessage {
    pub fn new(
        task_id: String,
        task_title: String,
        task_description: Option<String>,
        project_id: Option<String>,
        from_id: String,
        to_agent_id: String,
    ) -> Self {
        Self {
            task_id,
            task_title,
            task_description,
            project_id,
            from_id,
            to_agent_id,
        }
    }
}

impl crate::pkg::request_context::EnrichContext for MessagePo {
    fn enrich(
        &self,
        builder: crate::pkg::request_context::RequestContextBuilder,
    ) -> crate::pkg::request_context::RequestContextBuilder {
        let agent_id = match (self.from_role, self.to_role) {
            (MessageRole::Agent, _) => Some(self.from_id.as_str()),
            (_, MessageRole::Agent) => Some(self.to_id.as_str()),
            _ => None,
        };
        builder
            .try_project_id(self.project_id.as_deref())
            .try_task_id(self.task_id.as_deref())
            .try_agent_id(agent_id)
    }
}

impl crate::pkg::request_context::EnrichContext for Message {
    fn enrich(
        &self,
        builder: crate::pkg::request_context::RequestContextBuilder,
    ) -> crate::pkg::request_context::RequestContextBuilder {
        self.po.enrich(builder)
    }
}

/// ✅ MessagePo 实现 Vectorizable trait，支持向量索引
///
/// 向量化文本使用 `content` 字段，对应 FTS5 索引的 content 列。
impl crate::models::vector::Vectorizable for MessagePo {
    fn vectorize_text(&self) -> String {
        self.content.clone()
    }

    fn vector_collection() -> &'static str {
        "messages"
    }

    fn vector_id(&self) -> &str {
        &self.id
    }

    fn vector_payload(&self) -> crate::models::vector::VectorPayload {
        crate::models::vector::VectorPayload {
            org_id: self.organization_id.clone(),
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            from_id: Some(self.from_id.clone()),
            to_id: Some(self.to_id.clone()),
            status: Some(self.status.to_i32().to_string()),
            ..Default::default()
        }
    }
}

/// 正文资源引用分类（纯函数，便于单测）：attachment / artifact 分桶、去重保序；
/// mention 等其余 scheme 不在资源上下文范围。
///
/// 解析协议（`common::markdown_protocol`）是消息域的语义，执行层只消费结论 ⇒
/// 函数留在 models，唤醒装配与投递断言各自调用，两侧不互相引用。
pub fn classify_resource_ref_ids(content: &str) -> (Vec<String>, Vec<String>) {
    let mut att_ids: Vec<String> = Vec::new();
    let mut art_ids: Vec<String> = Vec::new();
    for (r, _snapshot) in common::markdown_protocol::extract_refs(content) {
        let scheme = r.scheme.as_str();
        let id = r.id;
        match scheme {
            "attachment" if !att_ids.contains(&id) => att_ids.push(id),
            "artifact" if !art_ids.contains(&id) => art_ids.push(id),
            _ => {}
        }
    }
    (att_ids, art_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::enums::{MessageRole, MessageStatus, MessageType};

    #[test]
    fn test_message_po_builder() {
        // 验证 Builder 模式可以正常工作 - 使用 MessagePoBuilder
        let po = MessagePoBuilder::default()
            .id("msg_001".to_string())
            .project_id(Some("proj_001".to_string()))
            .task_id(Some("task_001".to_string()))
            .from_id("user_001".to_string())
            .to_id("agent_001".to_string())
            .from_role(MessageRole::User)
            .to_role(MessageRole::Agent)
            .message_type(MessageType::Text)
            .file_type(None)
            .status(MessageStatus::Pending)
            .content("Hello, Builder!".to_string())
            .file_meta(Json(FileMeta::default()))
            .reply_to_id(None)
            .root_id(Some("msg_001".to_string()))
            .organization_id(Some("org_001".to_string()))
            .created_by("tester".to_string())
            .modified_by("tester".to_string())
            .created_at(1234567890)
            .updated_at(1234567890)
            .build()
            .unwrap();

        assert_eq!(po.id, "msg_001");
        assert_eq!(po.content, "Hello, Builder!");
        assert_eq!(po.project_id, Some("proj_001".to_string()));
        assert!(po.reply_to_id.is_none());
    }

    /// 轻量上下文行：角色标签与完整 Prompt 块同源，正文去空白
    #[test]
    fn context_line_reuses_prompt_role_label() {
        let user_po = MessagePoBuilder::default()
            .id("msg_user".to_string())
            .from_id("user_001".to_string())
            .to_id("agent_001".to_string())
            .from_role(MessageRole::User)
            .to_role(MessageRole::Agent)
            .message_type(MessageType::Text)
            .status(MessageStatus::Pending)
            .content("  你好  ".to_string())
            .file_meta(Json(FileMeta::default()))
            .created_by("tester".to_string())
            .modified_by("tester".to_string())
            .created_at(1234567890)
            .updated_at(1234567890)
            .build()
            .unwrap();
        assert_eq!(user_po.to_context_line(), "用户: 你好");
        assert!(user_po.to_prompt().contains("【发送者】用户"));

        let agent_po = MessagePoBuilder::default()
            .id("msg_agent".to_string())
            .from_id("agent_001".to_string())
            .to_id("user_001".to_string())
            .from_role(MessageRole::Agent)
            .to_role(MessageRole::User)
            .message_type(MessageType::Text)
            .status(MessageStatus::Pending)
            .content("收到".to_string())
            .file_meta(Json(FileMeta::default()))
            .created_by("tester".to_string())
            .modified_by("tester".to_string())
            .created_at(1234567890)
            .updated_at(1234567890)
            .build()
            .unwrap();
        assert_eq!(agent_po.to_context_line(), "Agent: 收到");

        // 无文本内容的消息（纯图片 / 文件）返回空行，由调用方丢弃
        let empty_po = MessagePoBuilder::default()
            .id("msg_empty".to_string())
            .from_id("user_001".to_string())
            .to_id("agent_001".to_string())
            .from_role(MessageRole::User)
            .to_role(MessageRole::Agent)
            .message_type(MessageType::Image)
            .status(MessageStatus::Pending)
            .content("   ".to_string())
            .file_meta(Json(FileMeta::default()))
            .created_by("tester".to_string())
            .modified_by("tester".to_string())
            .created_at(1234567890)
            .updated_at(1234567890)
            .build()
            .unwrap();
        assert_eq!(empty_po.to_context_line(), "");
    }

    /// 外部渠道坐标必须进入完整 Prompt 块（大脑调 lark_cli 等工具的入参来源），
    /// 但轻量上下文行不重复携带，避免历史逐行膨胀
    #[test]
    fn to_prompt_includes_external_chat_coordinates() {
        let po = MessagePoBuilder::default()
            .id("msg_lark".to_string())
            .from_id("ou_user".to_string())
            .to_id("agent_001".to_string())
            .from_role(MessageRole::User)
            .to_role(MessageRole::Agent)
            .message_type(MessageType::Text)
            .status(MessageStatus::Pending)
            .content("帮我查一下群里的历史".to_string())
            .file_meta(Json(FileMeta::default()))
            .external_key(Some("lark:om_123".to_string()))
            .chat_id(Some("oc_group_1".to_string()))
            .thread_id(Some("omt_topic_1".to_string()))
            .created_by("tester".to_string())
            .modified_by("tester".to_string())
            .created_at(1234567890)
            .updated_at(1234567890)
            .build()
            .unwrap();

        let prompt = po.to_prompt();
        assert!(prompt.contains("【外部消息 ID】lark:om_123"));
        assert!(prompt.contains("【会话 ID】oc_group_1"));
        assert!(prompt.contains("【话题 ID】omt_topic_1"));
        assert_eq!(po.to_context_line(), "用户: 帮我查一下群里的历史");
    }
}
