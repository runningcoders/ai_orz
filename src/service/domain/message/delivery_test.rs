//! Message Delivery 单元测试

use crate::models::cortex_types::{ThinkResult, ToolDescriptor};
use crate::models::message::{Message, MessagePo, TaskAssignmentMessage, ToolCallMessage};
use crate::models::model_provider::ModelProviderPo;
use crate::pkg::RequestContext;
use crate::service::dao::cortex::CortexDao;
use crate::service::dao::model_provider::{ModelProviderDao, ModelProviderQuery};
use crate::service::domain::message::{
    DeliverMessageCommand, DeliveryOptions, MessageDomain, SendTaskAssignmentCommand,
    SendToAgentCommand, SendToUserCommand, SendToolCallRequestCommand, SendToolCallResultCommand,
    ToolCallExecutionOutcome, ToolCallTraceRef,
};
use crate::service::domain::message::{
    DeliveryResult, MessageChannelDal, ReceiptKind, ReceiptTarget, ReplyTarget,
};
use common::enums::{MessageRole, MessageStatus, MessageType};
use common::error::Result;
use serde_json::json;
use sqlx::SqlitePool;
use std::sync::Arc;
use uuid::Uuid;

// ========== Mock 实现（跳过向量依赖）==========

/// Mock ModelProviderDao（返回 None，跳过向量搜索）
struct MockModelProviderDao;

#[async_trait::async_trait]
impl ModelProviderDao for MockModelProviderDao {
    async fn insert(&self, _ctx: RequestContext, _provider: &ModelProviderPo) -> Result<()> {
        Ok(())
    }
    async fn find_by_id(&self, _ctx: RequestContext, _id: &str) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }
    async fn query(
        &self,
        _ctx: RequestContext,
        _query: ModelProviderQuery,
    ) -> Result<common::api::PagedResult<ModelProviderPo>> {
        Ok(common::api::PagedResult {
            items: Vec::new(),
            total: 0,
        })
    }
    async fn find_all(&self, _ctx: RequestContext) -> Result<Vec<ModelProviderPo>> {
        Ok(Vec::new())
    }
    async fn update(&self, _ctx: RequestContext, _provider: &ModelProviderPo) -> Result<()> {
        Ok(())
    }
    async fn delete(&self, _ctx: RequestContext, _provider: &ModelProviderPo) -> Result<()> {
        Ok(())
    }

    async fn get_default_embedding_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }

    async fn find_enabled_embedding_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }

    async fn get_default_cerebellum_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }

    async fn find_enabled_decision_provider(
        &self,
        _ctx: RequestContext,
    ) -> Result<Option<ModelProviderPo>> {
        Ok(None)
    }
}

/// Mock CortexDao（跳过向量搜索）
struct MockCortexDao;

#[async_trait::async_trait]
impl CortexDao for MockCortexDao {
    async fn think(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProviderPo,
        _messages: &[crate::models::cortex_types::ChatMessage],
        _tools: &[ToolDescriptor],
        _options: &crate::models::cortex_types::ModelCallOptions,
    ) -> Result<ThinkResult> {
        Ok(ThinkResult::Final {
            content: "".to_string(),
            usage: crate::models::cortex_types::TokenUsage::default(),
            reasoning_items: Vec::new(),
        })
    }

    async fn embed(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProviderPo,
        _texts: &[String],
    ) -> Result<Vec<Vec<f32>>> {
        Ok(Vec::new())
    }
}

fn new_ctx(user_id: &str, pool: sqlx::SqlitePool) -> RequestContext {
    crate::pkg::request_context_test_support::new_test_ctx(user_id, pool)
}

/// 初始化测试环境（每个测试新建独立实例，保证测试隔离）
fn init_test_env(pool: SqlitePool) -> (Arc<dyn MessageDomain>, RequestContext) {
    // 幂等初始化：必须先于 channels dal 构造（new() 内会取 lark::dao() 等 OnceLock 单例）
    crate::pkg::request_context_test_support::init_service_for_test();
    let message_channel_dal =
        crate::service::dal::message_channel::new(crate::service::dao::message_channel::new());
    init_test_env_with_channel_dal(pool, message_channel_dal)
}

/// 同 `init_test_env`，但渠道 DAL 由调用方注入（S5 出站定向观测桩用）
fn init_test_env_with_channel_dal(
    pool: SqlitePool,
    message_channel_dal: Arc<dyn MessageChannelDal>,
) -> (Arc<dyn MessageDomain>, RequestContext) {
    // 统一业务层初始化（幂等）：config + ToolCallLogger + dao/dal/domain init_all，
    // 覆盖 message_channel DAL 依赖链（渠道/a2a_callback/user/user_credential/project/message）
    crate::pkg::request_context_test_support::init_service_for_test();

    let message_dao = crate::service::dao::message::new();
    let message_vector_dao = crate::service::dao::message::vector::new();
    // 初始化 Attachment DAO/DAL（每个测试独立临时目录）
    let tmp_dir = std::env::temp_dir().join(format!("ai_orz_test_{}", uuid::Uuid::now_v7()));
    let attachment_dao = crate::service::dao::attachment::new_with_attachments_dir(tmp_dir);
    let attachment_dal = crate::service::dal::attachment::new(attachment_dao);
    crate::service::dal::attachment::set_for_test(attachment_dal.clone());
    let cortex_dao: Arc<dyn CortexDao> = Arc::new(MockCortexDao);
    let model_provider_dao: Arc<dyn ModelProviderDao> = Arc::new(MockModelProviderDao);
    let message_dal = crate::service::dal::message::new(
        message_dao,
        message_vector_dao,
        cortex_dao,
        model_provider_dao,
        crate::service::dao::organization::dao(),
    );
    let message_push_dal = crate::service::dal::message_push::dal();
    // 注入 Attachment DAL（测试中如果用不到附件，可保持真实 DAL 即可，因为它只会在 attachment_ids 非空时调用）
    let attachment_dal = crate::service::dal::attachment::dal();
    let artifact_dal = crate::service::dal::artifact::dal();
    // 入站适配门面依赖的渠道 DAL（构造独立实例，不依赖单例 init 顺序）
    let lark_dal = crate::service::dal::lark::new_with_credential_dao(
        message_channel_dal.clone(),
        crate::service::dao::lark::dao(),
        crate::service::dao::user_credential::dao(),
        crate::service::dao::message::dao(),
    );
    let wechat_dal = crate::service::dal::wechat::new_with_credential_dao(
        message_channel_dal.clone(),
        crate::service::dao::wechat::dao(),
        crate::service::dao::user_credential::dao(),
        crate::service::dao::message::dao(),
    );
    // 邮件入站适配 DAL（构造独立实例，不依赖单例 init 顺序）
    let email_dal = crate::service::dal::email::new_with_dao(
        message_channel_dal.clone(),
        crate::service::dao::email::dao(),
        crate::service::dao::user_credential::dao(),
        crate::service::dao::message::dao(),
    );
    let domain = crate::service::domain::message::new(
        message_dal,
        message_channel_dal,
        message_push_dal,
        attachment_dal,
        artifact_dal,
        lark_dal,
        wechat_dal,
        email_dal,
        // 收件人「角色 ⟷ ID」门闩依赖 user/agent DAL
        crate::service::dal::user::dal(),
        crate::service::dal::agent::dal(),
        // 撤回权限 gate（归属用户 / Owner Agent 判据）依赖 project DAL
        crate::service::dal::project::dal(),
    );
    let ctx = new_ctx("admin", pool);
    (domain, ctx)
}

#[sqlx::test]
async fn test_send_to_agent_and_send_to_user(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let project_id = Uuid::now_v7().to_string();
    let task_id = Uuid::now_v7().to_string();

    // 用户发送给 Agent
    let sent_to_agent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "user-1",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "User message to agent",
                project_id: Some(&project_id),
                task_id: Some(&task_id),
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent_to_agent.po.from_id, "user-1");
    assert_eq!(sent_to_agent.po.to_id, "agent-1");
    assert_eq!(sent_to_agent.po.from_role, MessageRole::User);
    assert_eq!(sent_to_agent.po.to_role, MessageRole::Agent);
    assert_eq!(sent_to_agent.po.message_type, MessageType::Text);
    assert_eq!(sent_to_agent.po.content, "User message to agent");
    assert_eq!(sent_to_agent.po.project_id, Some(project_id.clone()));
    assert_eq!(sent_to_agent.po.task_id, Some(task_id.clone()));
    assert_eq!(sent_to_agent.po.status, MessageStatus::Pending);
    // 三身份：用户发来的消息，所属用户就是发送者本人
    assert_eq!(sent_to_agent.po.root_user_id, "user-1");

    // Agent 发送给用户
    let sent_to_user = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "agent-1",
                to_user_id: "user-1",
                content: "Agent reply to user",
                project_id: Some(&project_id),
                task_id: Some(&task_id),
                reply_to_id: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent_to_user.po.from_id, "agent-1");
    assert_eq!(sent_to_user.po.to_id, "user-1");
    assert_eq!(sent_to_user.po.from_role, MessageRole::Agent);
    assert_eq!(sent_to_user.po.to_role, MessageRole::User);
    assert_eq!(sent_to_user.po.content, "Agent reply to user");
    assert_eq!(sent_to_user.po.status, MessageStatus::Pending);
    // 三身份：Agent 发给用户时，所属用户是收件人（不是 from 的 Agent）
    assert_eq!(sent_to_user.po.root_user_id, "user-1");
}

#[sqlx::test]
async fn test_send_without_project_and_task(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    // 不关联项目和任务
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "user-1",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "Direct message without context",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.project_id, None);
    assert_eq!(sent.po.task_id, None);
    assert_eq!(sent.po.content, "Direct message without context");

    // 可以查询到
    let found = domain
        .management()
        .get_by_id(ctx.clone(), &sent.po.id)
        .await
        .unwrap();
    assert!(found.is_some());
}

/// 上下文继承判据：显式优先；缺侧只在同源一致时继承 ctx，不拼跨项目/任务组合。
#[sqlx::test]
async fn resolve_message_context_inherits_only_coherent_missing_side(pool: SqlitePool) {
    let ctx = new_ctx("user-1", pool.clone())
        .to_builder()
        .project_id("p1")
        .task_id("t1")
        .build();
    let pair =
        |p: Option<&str>, t: Option<&str>| super::delivery::resolve_message_context(p, t, &ctx);

    // 两侧都没填 → 整对继承 ctx
    assert_eq!(pair(None, None), (Some("p1".into()), Some("t1".into())));
    // 空串 / 空白等同未填，不阻断继承
    assert_eq!(
        pair(Some(""), Some("  ")),
        (Some("p1".into()), Some("t1".into()))
    );
    // 同一项目缺 task → 继承 ctx.task
    assert_eq!(
        pair(Some("p1"), None),
        (Some("p1".into()), Some("t1".into()))
    );
    // 换了项目缺 task → 不继承 ctx.task（避免 p2 挂到 t1）
    assert_eq!(pair(Some("p2"), None), (Some("p2".into()), None));
    // 同一任务缺 project → 继承 ctx.project
    assert_eq!(
        pair(None, Some("t1")),
        (Some("p1".into()), Some("t1".into()))
    );
    // 换了任务缺 project → 不继承 ctx.project
    assert_eq!(pair(None, Some("t2")), (None, Some("t2".into())));
    // 两侧显式 → 原样保留，不被 ctx 覆盖
    assert_eq!(
        pair(Some("p2"), Some("t2")),
        (Some("p2".into()), Some("t2".into()))
    );
    // 查询哨兵不落库：显式/ctx 的 `__default__` 都折叠回未填
    let default_ctx = new_ctx("user-1", pool)
        .to_builder()
        .project_id(common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID)
        .build();
    assert_eq!(
        pair(Some("__default__"), None),
        (Some("p1".into()), Some("t1".into())),
        "显式哨兵折叠为未填，仍继承 ctx 上下文"
    );
    assert_eq!(
        super::delivery::resolve_message_context(None, None, &default_ctx),
        (None, None),
        "ctx 里的哨兵绝不落库"
    );
}

/// 发送工具参数未填上下文（None / 空串）→ 投递时继承当前调用 ctx 的上下文。
#[sqlx::test]
async fn test_send_tools_inherit_context_from_ctx_when_params_omitted(pool: SqlitePool) {
    let (domain, base_ctx) = init_test_env(pool);
    let ctx = base_ctx
        .clone()
        .to_builder()
        .project_id("proj-ctx")
        .task_id("task-ctx")
        .build();

    let to_agent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "user-1",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "省略上下文",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();
    assert_eq!(to_agent.po.project_id.as_deref(), Some("proj-ctx"));
    assert_eq!(to_agent.po.task_id.as_deref(), Some("task-ctx"));

    let to_user = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "agent-1",
                to_user_id: "user-1",
                content: "省略上下文回复",
                project_id: None,
                task_id: None,
                reply_to_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(to_user.po.project_id.as_deref(), Some("proj-ctx"));
    assert_eq!(to_user.po.task_id.as_deref(), Some("task-ctx"));

    let assignment = domain
        .delivery()
        .send_task_assignment(
            ctx,
            SendTaskAssignmentCommand {
                task_id: "task-assigned",
                task_title: "派单",
                task_description: None,
                from_id: "agent-1",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-2",
                root_user_id: "user-1",
                project_id: None,
                reply_to_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(assignment.po.project_id.as_deref(), Some("proj-ctx"));
    let payload: TaskAssignmentMessage = serde_json::from_str(&assignment.po.content).unwrap();
    assert_eq!(payload.project_id.as_deref(), Some("proj-ctx"));
}

#[sqlx::test]
async fn test_send_to_agent_with_attachments_composes_refs_into_one_message(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    // 先创建两个附件（属于当前用户 admin）
    let att_dal = crate::service::dal::attachment::dal();
    let att1 = att_dal
        .create_from_text(
            ctx.clone(),
            crate::models::attachment::TextAttachmentCreate {
                file_name: "document.txt".to_string(),
                content: "test text content".to_string(),
                mime_type: None,
                purpose: Some("test".to_string()),
            },
        )
        .await
        .unwrap();
    let att2 = att_dal
        .create_from_upload(
            ctx.clone(),
            crate::models::attachment::AttachmentUpload {
                original_name: "image.png".to_string(),
                mime_type: "image/png".to_string(),
                purpose: "test".to_string(),
                bytes: b"fake-image-bytes".to_vec(),
            },
        )
        .await
        .unwrap();

    // 发送带附件的消息
    let att_ids = vec![att1.po.id.clone(), att2.po.id.clone()];
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "看这两份资料",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    // 单条消息：附件以正文引用并入，类型升级为 Mixed
    assert_eq!(sent.po.message_type, MessageType::Mixed);
    assert!(sent.po.content.starts_with("看这两份资料"));
    // 展示名取原始文件名（模型据此判断附件内容，前端非图片附件也据此出链接）
    assert!(
        sent.po
            .content
            .contains(&format!("[document.txt](attachment:{})", att1.po.id)),
        "正文缺文档引用：{}",
        sent.po.content
    );
    assert!(
        sent.po
            .content
            .contains(&format!("[image.png](attachment:{})", att2.po.id)),
        "正文缺图片引用：{}",
        sent.po.content
    );
    // 一条图文发送 = 一条消息：不再生成旁路附件消息（否则各自唤醒一次 Agent，
    // 且唤醒侧只看当前消息 ⇒ 文本那一轮拿不到附件内容）
    let msgs = domain
        .management()
        .query(
            ctx.clone(),
            crate::service::dao::message::MessageQuery {
                from_id: Some("admin".to_string()),
                to_id: Some("agent-1".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1, "应只有 1 条混排消息，实际 {}", msgs.len());
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m.po.message_type, MessageType::Image | MessageType::File)),
        "不应再有独立附件消息"
    );
}

/// 附件引用必须能被唤醒侧解析：`Message::attachment_ref_ids` 是「附件有没有进模型」
/// 的唯一入口（解析逻辑在 models，唤醒与投递共用），正文拼装改口径时这里必须继续命中。
#[sqlx::test]
async fn test_composed_attachment_refs_are_visible_to_awakening(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let att = crate::service::dal::attachment::dal()
        .create_from_text(
            ctx.clone(),
            crate::models::attachment::TextAttachmentCreate {
                file_name: "note.txt".to_string(),
                content: "hello".to_string(),
                mime_type: None,
                purpose: Some("test".to_string()),
            },
        )
        .await
        .unwrap();

    let att_ids = vec![att.po.id.clone()];
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    // 纯附件（无正文）也要拼出引用而不是空正文
    assert!(!sent.po.content.trim().is_empty());
    assert_eq!(sent.po.message_type, MessageType::Mixed);

    let collected = sent.attachment_ref_ids();
    assert_eq!(collected, att_ids, "唤醒侧必须能从正文引用里收集到附件");
}

/// 主路径：请求侧（前端 / 渠道适配层）已经把引用写进正文，投递域必须逐字节
/// 保留，不能重复拼装、不能拿服务端原文件名覆盖用户写的展示名。
#[sqlx::test]
async fn test_request_side_content_is_preserved_verbatim(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let att = crate::service::dal::attachment::dal()
        .create_from_upload(
            ctx.clone(),
            crate::models::attachment::AttachmentUpload {
                original_name: "wx-image.png".to_string(),
                mime_type: "image/png".to_string(),
                purpose: "message".to_string(),
                bytes: b"fake-image-bytes".to_vec(),
            },
        )
        .await
        .unwrap();
    let att_ids = vec![att.po.id.clone()];
    let content = format!("看这张\n\n[自定义名](attachment:{})", att.po.id);

    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: &content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.content, content, "正文不得被二次拼装或改名");
    assert_eq!(sent.po.message_type, MessageType::Mixed);
}

/// 正文引用是唯一事实源：调用方只写正文、不带声明清单，也应归一为 Mixed 并原样落库。
/// 这是「以后所有消息都通过 mention 传入、不落专用字段」的关键契约。
#[sqlx::test]
async fn test_content_refs_without_declaration_become_mixed(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let content = "看 [报告](artifact:art_1) 与 [图](attachment:att_1)";
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.content, content);
    assert_eq!(sent.po.message_type, MessageType::Mixed);
}

/// 语音消息类型回归：`Audio` 提交后原样落库，不因正文带音频引用被升级成 `Mixed`
///
/// 语音消息是一等类型（播放交互与普通混排正文不同），正文里的（平台自带）转写文案与音频
/// 附件引用只是它的存储形态（转写全文写入音频附件 description，与图片摘要同字段）；反过来，
/// 普通文本 + 资源引用仍按既有口径归一为 `Mixed`。
#[sqlx::test]
async fn test_voice_audio_stays_audio_while_text_with_refs_becomes_mixed(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let att = upload_voice_attachment(ctx.clone(), "voice.webm").await;
    let voice_att_ids = vec![att.po.id.clone()];
    let voice_content = format!(
        "[语音转写] 你好，世界\n\n[voice.webm](attachment:{})",
        att.po.id
    );
    let voice = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: &voice_content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&voice_att_ids),
                message_type: MessageType::Audio,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        voice.po.message_type,
        MessageType::Audio,
        "语音消息必须保持 Audio，不得被归一为 Mixed"
    );
    assert_eq!(
        voice.po.content, voice_content,
        "转写文案副本与音频附件引用都原样存进正文"
    );

    let mixed_content =
        "看这两张图\n\n[a.png](attachment:att_img_1)\n\n[b.png](attachment:att_img_2)";
    let mixed = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: mixed_content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        mixed.po.message_type,
        MessageType::Mixed,
        "普通文本 + 资源引用仍归一为 Mixed（真混排）"
    );
}

/// 兼容路径：只传数组的 LLM 工具调用 / 老客户端，漏写的引用要按原文件名补进正文，
/// 且已在正文里的不能重复补。
#[sqlx::test]
async fn test_declaration_backfills_only_missing_refs(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let dal = crate::service::dal::attachment::dal();
    let att1 = dal
        .create_from_text(
            ctx.clone(),
            crate::models::attachment::TextAttachmentCreate {
                file_name: "a.txt".to_string(),
                content: "a".to_string(),
                mime_type: None,
                purpose: Some("test".to_string()),
            },
        )
        .await
        .unwrap();
    let att2 = dal
        .create_from_text(
            ctx.clone(),
            crate::models::attachment::TextAttachmentCreate {
                file_name: "b.txt".to_string(),
                content: "b".to_string(),
                mime_type: None,
                purpose: Some("test".to_string()),
            },
        )
        .await
        .unwrap();
    // att2 故意重复声明：兜底不能补出两条相同引用（前端会重复渲染）
    let att_ids = vec![att1.po.id.clone(), att2.po.id.clone(), att2.po.id.clone()];
    let content = format!("已有 [手写名](attachment:{})", att1.po.id);

    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: &content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert!(sent.po.content.starts_with(&content));
    assert!(sent.po.content.contains("[手写名](attachment:"));
    assert!(
        sent.po
            .content
            .contains(&format!("[b.txt](attachment:{})", att2.po.id))
    );
    // att1 不能被补第二遍，重复声明的 att2 也只能补一次
    assert_eq!(sent.po.content.matches(att1.po.id.as_str()).count(), 1);
    assert_eq!(sent.po.content.matches(att2.po.id.as_str()).count(), 1);
    assert_eq!(sent.po.message_type, MessageType::Mixed);
}

/// 占位清洗已上移到入站适配层（`producer::compose_inbound_content`）。投递域收到
/// 带附件的 `[图片]` 只可能是用户手打的字面量，必须原样保留而不是清空。
#[sqlx::test]
async fn test_typed_image_placeholder_is_preserved_with_attachments(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let att = crate::service::dal::attachment::dal()
        .create_from_upload(
            ctx.clone(),
            crate::models::attachment::AttachmentUpload {
                original_name: "wx-image.png".to_string(),
                mime_type: "image/png".to_string(),
                purpose: "message".to_string(),
                bytes: b"fake-image-bytes".to_vec(),
            },
        )
        .await
        .unwrap();
    let att_ids = vec![att.po.id.clone()];
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: common::constants::message::IMAGE_ONLY_PLACEHOLDER,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert!(
        sent.po
            .content
            .starts_with(common::constants::message::IMAGE_ONLY_PLACEHOLDER)
    );
    assert!(
        sent.po
            .content
            .contains(&format!("[wx-image.png](attachment:{})", att.po.id))
    );
    assert_eq!(sent.po.message_type, MessageType::Mixed);
}

/// 声明清单是可信边界：不存在的附件 id 必须报错，不能悄悄落库成悬空引用。
#[sqlx::test]
async fn test_unknown_declared_attachment_is_rejected(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let bogus = vec!["att_missing".to_string()];
    let result = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "看图",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&bogus),
                message_type: MessageType::Text,
            },
        )
        .await;
    assert!(result.is_err(), "不存在的附件必须被拒绝");
}

/// 知会语义优先：正文含资源引用也不能把 AgentNotify 升级成 Mixed，
/// 否则防协作乒乓机制会失效。
#[sqlx::test]
async fn test_agent_notify_is_not_upgraded_by_content_refs(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let content = "同步一下 [报告](artifact:art_1)";
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::AgentNotify,
            },
        )
        .await
        .unwrap();
    assert_eq!(sent.po.message_type, MessageType::AgentNotify);
}

/// 反面：用户手打「[图片]」且**没有**附件时，占位替换不能触发，否则整条正文
/// 会被清空（占位替换是「渠道纯图片消息」专属，不是通用文本清洗）。
#[sqlx::test]
async fn test_image_only_placeholder_without_attachments_is_preserved(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: common::constants::message::IMAGE_ONLY_PLACEHOLDER,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        sent.po.content,
        common::constants::message::IMAGE_ONLY_PLACEHOLDER
    );
    assert_eq!(sent.po.message_type, MessageType::Text);
}

#[sqlx::test]
async fn test_send_tool_call_request_creates_pending_system_message(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let request_message = domain
        .delivery()
        .send_tool_call_request(
            ctx.clone(),
            SendToolCallRequestCommand {
                request_id: "tool-request-003",
                tool_id: "tool-mcp-weather",
                tool_name: "weather_lookup",
                from_agent_id: "agent-003",
                to_executor_id: "tool-executor",
                project_id: Some("project-003"),
                task_id: Some("task-003"),
                reply_to_id: Some("parent-message-003"),
                args: json!({ "city": "Beijing" }),
            },
        )
        .await
        .unwrap();

    assert_eq!(
        request_message.po.message_type,
        MessageType::ToolCallRequest
    );
    assert_eq!(request_message.po.from_id, "agent-003");
    assert_eq!(request_message.po.to_id, "tool-executor");
    assert_eq!(request_message.po.from_role, MessageRole::Agent);
    assert_eq!(request_message.po.to_role, MessageRole::System);
    assert_eq!(
        request_message.po.project_id.as_deref(),
        Some("project-003")
    );
    assert_eq!(request_message.po.task_id.as_deref(), Some("task-003"));
    assert_eq!(
        request_message.po.reply_to_id.as_deref(),
        Some("parent-message-003")
    );
    assert_eq!(request_message.po.status, MessageStatus::Pending);

    let payload: ToolCallMessage = serde_json::from_str(&request_message.po.content).unwrap();
    assert_eq!(payload.request_id, "tool-request-003");
    assert_eq!(payload.tool_id, "tool-mcp-weather");
    assert_eq!(payload.tool_name, "weather_lookup");
    assert_eq!(payload.from_id, "agent-003");
    assert_eq!(payload.to_id, "tool-executor");
    assert_eq!(payload.project_id.as_deref(), Some("project-003"));
    assert_eq!(payload.task_id.as_deref(), Some("task-003"));
    assert_eq!(payload.reply_to_id.as_deref(), Some("parent-message-003"));
    assert_eq!(payload.args, Some(json!({ "city": "Beijing" })));
    assert!(payload.result.is_none());
    assert!(payload.is_success.is_none());
    assert!(payload.error_message.is_none());

    let found = domain
        .management()
        .get_by_id(ctx.clone(), request_message.id())
        .await
        .unwrap();
    assert!(found.is_some());
}

#[sqlx::test]
async fn test_send_tool_call_result_success_reuses_request_context(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let request = ToolCallMessage::new_request(
        "tool-request-001".to_string(),
        "tool-mcp-weather".to_string(),
        "weather_lookup".to_string(),
        Some("project-001".to_string()),
        Some("task-001".to_string()),
        "agent-001".to_string(),
        "tool-executor".to_string(),
        Some("parent-message-001".to_string()),
        json!({ "city": "Shanghai" }),
    );

    let request_content = serde_json::to_string(&request).unwrap();
    let request_message = Message::new_with_context(
        "message-tool-request-001".to_string(),
        request.project_id.clone(),
        request.task_id.clone(),
        request.from_id.clone(),
        request.to_id.clone(),
        MessageRole::Agent,
        MessageRole::System,
        MessageType::ToolCallRequest,
        request_content,
        None,
        Default::default(),
        request.reply_to_id.clone(),
        None, // root_id
        None, // organization_id
        request.from_id.clone(),
    );

    let result_message = domain
        .delivery()
        .send_tool_call_result(
            ctx.clone(),
            SendToolCallResultCommand {
                request_message: &request_message,
                outcome: ToolCallExecutionOutcome::Success {
                    result: json!({ "temperature": 23, "unit": "celsius" }),
                    result_file_meta: None,
                    trace_ref: Some(ToolCallTraceRef {
                        tool_id: "tool-mcp-weather".to_string(),
                        call_id: "trace-call-001".to_string(),
                    }),
                },
            },
        )
        .await
        .unwrap();

    assert_eq!(result_message.po.message_type, MessageType::ToolCallResult);
    assert_eq!(result_message.po.from_id, "tool-executor");
    assert_eq!(result_message.po.to_id, "agent-001");
    assert_eq!(result_message.po.from_role, MessageRole::System);
    assert_eq!(result_message.po.to_role, MessageRole::Agent);
    assert_eq!(result_message.po.project_id.as_deref(), Some("project-001"));
    assert_eq!(result_message.po.task_id.as_deref(), Some("task-001"));
    assert_eq!(
        result_message.po.reply_to_id.as_deref(),
        Some(request_message.id())
    );

    let payload: ToolCallMessage = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(payload.request_id, "tool-request-001");
    assert_eq!(payload.tool_id, "tool-mcp-weather");
    assert_eq!(payload.tool_name, "weather_lookup");
    assert_eq!(payload.from_id, "tool-executor");
    assert_eq!(payload.to_id, "agent-001");
    assert_eq!(payload.is_success, Some(true));
    assert_eq!(
        payload.result,
        Some(json!({ "temperature": 23, "unit": "celsius" }))
    );
    assert!(payload.error_message.is_none());

    assert_eq!(
        payload.trace_ref,
        Some(ToolCallTraceRef {
            tool_id: "tool-mcp-weather".to_string(),
            call_id: "trace-call-001".to_string(),
        })
    );

    let raw_payload: serde_json::Value = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(
        raw_payload.get("trace_ref"),
        Some(&json!({
            "tool_id": "tool-mcp-weather",
            "call_id": "trace-call-001"
        }))
    );
}

#[sqlx::test]
async fn test_send_tool_call_result_failure_reuses_request_context(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let request = ToolCallMessage::new_request(
        "tool-request-002".to_string(),
        "tool-mcp-failing".to_string(),
        "failing_tool".to_string(),
        Some("project-002".to_string()),
        Some("task-002".to_string()),
        "agent-002".to_string(),
        "tool-executor".to_string(),
        None,
        json!({ "input": "safe-placeholder" }),
    );

    let request_content = serde_json::to_string(&request).unwrap();
    let request_message = Message::new_with_context(
        "message-tool-request-002".to_string(),
        request.project_id.clone(),
        request.task_id.clone(),
        request.from_id.clone(),
        request.to_id.clone(),
        MessageRole::Agent,
        MessageRole::System,
        MessageType::ToolCallRequest,
        request_content,
        None,
        Default::default(),
        request.reply_to_id.clone(),
        None, // root_id
        None, // organization_id
        request.from_id.clone(),
    );

    let result_message = domain
        .delivery()
        .send_tool_call_result(
            ctx.clone(),
            SendToolCallResultCommand {
                request_message: &request_message,
                outcome: ToolCallExecutionOutcome::Failure {
                    error_message: "tool execution failed".to_string(),
                    trace_ref: None,
                },
            },
        )
        .await
        .unwrap();

    assert_eq!(result_message.po.message_type, MessageType::ToolCallResult);
    assert_eq!(result_message.po.from_id, "tool-executor");
    assert_eq!(result_message.po.to_id, "agent-002");
    assert_eq!(result_message.po.from_role, MessageRole::System);
    assert_eq!(result_message.po.to_role, MessageRole::Agent);
    assert_eq!(result_message.po.project_id.as_deref(), Some("project-002"));
    assert_eq!(result_message.po.task_id.as_deref(), Some("task-002"));
    assert_eq!(
        result_message.po.reply_to_id.as_deref(),
        Some(request_message.id())
    );

    let payload: ToolCallMessage = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(payload.request_id, "tool-request-002");
    assert_eq!(payload.from_id, "tool-executor");
    assert_eq!(payload.to_id, "agent-002");
    assert_eq!(payload.is_success, Some(false));
    assert_eq!(
        payload.error_message.as_deref(),
        Some("tool execution failed")
    );
    assert!(payload.result.is_none());
    assert!(payload.trace_ref.is_none());
}

#[sqlx::test]
async fn test_send_tool_call_result_failure_can_include_trace_ref(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let request = ToolCallMessage::new_request(
        "tool-request-failed-traced".to_string(),
        "tool-mcp-failing".to_string(),
        "failing_tool".to_string(),
        Some("project-failed-traced".to_string()),
        Some("task-failed-traced".to_string()),
        "agent-failed-traced".to_string(),
        "tool-executor".to_string(),
        None,
        json!({ "input": "safe-placeholder" }),
    );

    let request_message = Message::new_with_context(
        "message-tool-request-failed-traced".to_string(),
        request.project_id.clone(),
        request.task_id.clone(),
        request.from_id.clone(),
        request.to_id.clone(),
        MessageRole::Agent,
        MessageRole::System,
        MessageType::ToolCallRequest,
        serde_json::to_string(&request).unwrap(),
        None,
        Default::default(),
        request.reply_to_id.clone(),
        None, // root_id
        None, // organization_id
        request.from_id.clone(),
    );

    let result_message = domain
        .delivery()
        .send_tool_call_result(
            ctx.clone(),
            SendToolCallResultCommand {
                request_message: &request_message,
                outcome: ToolCallExecutionOutcome::Failure {
                    error_message: "tool execution failed after start".to_string(),
                    trace_ref: Some(ToolCallTraceRef {
                        tool_id: "tool-mcp-failing".to_string(),
                        call_id: "trace-call-failed-001".to_string(),
                    }),
                },
            },
        )
        .await
        .unwrap();

    let payload: ToolCallMessage = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(payload.is_success, Some(false));
    assert_eq!(
        payload.error_message.as_deref(),
        Some("tool execution failed after start")
    );

    assert_eq!(
        payload.trace_ref,
        Some(ToolCallTraceRef {
            tool_id: "tool-mcp-failing".to_string(),
            call_id: "trace-call-failed-001".to_string(),
        })
    );

    let raw_payload: serde_json::Value = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(
        raw_payload.get("trace_ref"),
        Some(&json!({
            "tool_id": "tool-mcp-failing",
            "call_id": "trace-call-failed-001"
        }))
    );
}

#[sqlx::test]
async fn test_send_tool_call_result_failure_does_not_leak_request_args(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let request = ToolCallMessage::new_request(
        "tool-request-sensitive".to_string(),
        "tool-mcp-sensitive".to_string(),
        "sensitive_tool".to_string(),
        Some("project-sensitive".to_string()),
        Some("task-sensitive".to_string()),
        "agent-sensitive".to_string(),
        "tool-executor".to_string(),
        None,
        json!({
            "credential": "placeholder-value",
            "path": "/tmp/placeholder-input"
        }),
    );

    let request_message = Message::new_with_context(
        "message-tool-request-sensitive".to_string(),
        request.project_id.clone(),
        request.task_id.clone(),
        request.from_id.clone(),
        request.to_id.clone(),
        MessageRole::Agent,
        MessageRole::System,
        MessageType::ToolCallRequest,
        serde_json::to_string(&request).unwrap(),
        None,
        Default::default(),
        request.reply_to_id.clone(),
        None, // root_id
        None, // organization_id
        request.from_id.clone(),
    );

    let result_message = domain
        .delivery()
        .send_tool_call_result(
            ctx.clone(),
            SendToolCallResultCommand {
                request_message: &request_message,
                outcome: ToolCallExecutionOutcome::Failure {
                    error_message: "tool execution failed".to_string(),
                    trace_ref: None,
                },
            },
        )
        .await
        .unwrap();

    assert!(!result_message.po.content.contains("placeholder-value"));
    assert!(!result_message.po.content.contains("/tmp/placeholder-input"));

    let payload: ToolCallMessage = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(payload.is_success, Some(false));
    assert!(payload.args.is_none());
    assert_eq!(
        payload.error_message.as_deref(),
        Some("tool execution failed")
    );
}

#[sqlx::test]
async fn test_send_tool_call_result_large_success_uses_safe_inline_marker(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let request = ToolCallMessage::new_request(
        "tool-request-large".to_string(),
        "tool-mcp-large".to_string(),
        "large_tool".to_string(),
        Some("project-large".to_string()),
        Some("task-large".to_string()),
        "agent-large".to_string(),
        "tool-executor".to_string(),
        None,
        json!({ "input": "safe-placeholder" }),
    );

    let request_message = Message::new_with_context(
        "message-tool-request-large".to_string(),
        request.project_id.clone(),
        request.task_id.clone(),
        request.from_id.clone(),
        request.to_id.clone(),
        MessageRole::Agent,
        MessageRole::System,
        MessageType::ToolCallRequest,
        serde_json::to_string(&request).unwrap(),
        None,
        Default::default(),
        request.reply_to_id.clone(),
        None, // root_id
        None, // organization_id
        request.from_id.clone(),
    );

    let huge_output = "x".repeat(70_000);
    let result_message = domain
        .delivery()
        .send_tool_call_result(
            ctx.clone(),
            SendToolCallResultCommand {
                request_message: &request_message,
                outcome: ToolCallExecutionOutcome::Success {
                    result: json!({ "output": huge_output }),
                    result_file_meta: None,
                    trace_ref: None,
                },
            },
        )
        .await
        .unwrap();

    assert!(result_message.po.content.len() < 8_000);
    let payload: ToolCallMessage = serde_json::from_str(&result_message.po.content).unwrap();
    assert_eq!(payload.is_success, Some(true));
    assert!(payload.args.is_none());
    assert_eq!(
        payload.result.as_ref().and_then(|v| v.get("truncated")),
        Some(&json!(true))
    );
    assert_eq!(
        payload.result.as_ref().and_then(|v| v.get("message")),
        Some(&json!("tool result exceeded inline message limit"))
    );
}

#[sqlx::test]
async fn test_deliver_message_to_channels(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let user_id = "test-delivery-user";
    let org_id = "test-org-delivery";

    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use common::enums::message_channel::ChannelType;
    use common::enums::{MessageRole, MessageType};

    // 创建两个启用的渠道
    for i in 0..2 {
        let po = MessageChannelPo::new(
            format!("delivery-channel-{}", i),
            org_id.to_string(),
            user_id.to_string(),
            None,
            ChannelType::Webhook,
            format!("Delivery Channel {}", i),
            Some(format!("https://example.com/webhook/{}", i)),
            None,
            None,
            ChannelConfig::default(),
            user_id.to_string(),
        );
        let channel = MessageChannel::from_po(po);
        // 直接使用 DAL 创建渠道（MessageManagement 已经不包含渠道管理功能）
        crate::service::dal::message_channel::dal()
            .create_channel(ctx.clone(), &channel)
            .await
            .unwrap();
    }

    // 创建一条测试消息
    let message_id = "test-message-001";
    use crate::models::file::FileMeta;
    let message = Message::new_with_context(
        message_id.to_string(),
        None,                 // project_id
        Some("".to_string()), // task_id
        "agent-1".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "这是一条测试消息内容".to_string(),
        None,                // file_type
        FileMeta::default(), // file_meta
        None,                // reply_to_id
        None,                // root_id
        None,                // organization_id
        user_id.to_string(), // created_by
    );

    // 多渠道投递
    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();

    // 验证投递结果
    assert_eq!(result.total, 2);
    // 因为渠道没有实际配置（webhook_url 等为空），所以会投递失败
    // 这是预期行为：渠道存在但配置无效会导致 failed
    assert_eq!(result.success, 0);
    assert_eq!(result.failed, 2);
}

#[sqlx::test]
async fn test_send_task_assignment(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let task_message = domain
        .delivery()
        .send_task_assignment(
            ctx.clone(),
            SendTaskAssignmentCommand {
                task_id: "task-001",
                task_title: "完成项目文档",
                task_description: Some("编写项目技术文档和 API 文档"),
                from_id: "agent-manager",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-worker",
                root_user_id: "user-owner",
                project_id: Some("project-001"),
                reply_to_id: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(task_message.po.message_type, MessageType::TaskAssignment);
    assert_eq!(task_message.po.from_id, "agent-manager");
    assert_eq!(task_message.po.to_id, "agent-worker");
    assert_eq!(task_message.po.from_role, MessageRole::Agent);
    assert_eq!(task_message.po.to_role, MessageRole::Agent);
    assert_eq!(task_message.po.project_id.as_deref(), Some("project-001"));
    assert_eq!(task_message.po.task_id.as_deref(), Some("task-001"));
    assert_eq!(task_message.po.status, MessageStatus::Pending);
    // 三身份：派发者是 Agent，所属用户独立落列（工具凭据 / 交付终点都读它）
    assert_eq!(task_message.po.root_user_id, "user-owner");

    let payload: TaskAssignmentMessage = serde_json::from_str(&task_message.po.content).unwrap();
    assert_eq!(payload.task_id, "task-001");
    assert_eq!(payload.task_title, "完成项目文档");
    assert_eq!(
        payload.task_description.as_deref(),
        Some("编写项目技术文档和 API 文档")
    );
    assert_eq!(payload.project_id.as_deref(), Some("project-001"));
    assert_eq!(payload.from_id, "agent-manager");
    assert_eq!(payload.to_agent_id, "agent-worker");

    let found = domain
        .management()
        .get_by_id(ctx, task_message.id())
        .await
        .unwrap();
    assert!(found.is_some());
}

#[sqlx::test]
async fn test_send_task_assignment_from_user(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let task_message = domain
        .delivery()
        .send_task_assignment(
            ctx.clone(),
            SendTaskAssignmentCommand {
                task_id: "task-user-assign",
                task_title: "用户分配的任务",
                task_description: None,
                from_id: "user-admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-worker",
                root_user_id: "user-admin",
                project_id: None,
                reply_to_id: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(task_message.po.message_type, MessageType::TaskAssignment);
    assert_eq!(task_message.po.from_id, "user-admin");
    assert_eq!(task_message.po.to_id, "agent-worker");
    assert_eq!(task_message.po.from_role, MessageRole::User);
    assert_eq!(task_message.po.to_role, MessageRole::Agent);
    assert_eq!(task_message.po.project_id, None);
    assert_eq!(task_message.po.task_id.as_deref(), Some("task-user-assign"));

    let payload: TaskAssignmentMessage = serde_json::from_str(&task_message.po.content).unwrap();
    assert_eq!(payload.task_id, "task-user-assign");
    assert_eq!(payload.task_title, "用户分配的任务");
    assert_eq!(payload.task_description, None);
    assert_eq!(payload.project_id, None);
    assert_eq!(payload.from_id, "user-admin");
    assert_eq!(payload.to_agent_id, "agent-worker");
}

// ==================== 收件人「角色 ⟷ ID」门闩 ====================

/// 建一条真实的 agents 行（门闩只判定「该 ID 能否在 agents 表命中」）
async fn seed_agent(ctx: &RequestContext, name: &str) -> String {
    let po = crate::models::agent::AgentPo::new(
        name.to_string(),
        vec!["worker".to_string()],
        String::new(),
        Vec::new(),
        String::new(),
        "provider-test".to_string(),
        "admin".to_string(),
    );
    let agent = crate::models::agent::Agent::from_po(po);
    let id = agent.po.id.clone();
    crate::service::dal::agent::dal()
        .create(ctx.clone(), &agent)
        .await
        .expect("seed agent");
    id
}

/// 建一条真实的 users 行
async fn seed_user(ctx: &RequestContext, id: &str, display_name: &str) {
    let po = crate::models::user::UserPo::new(
        id.to_string(),
        "org-test".to_string(),
        format!("u_{id}"),
        display_name.to_string(),
        format!("{id}@example.com"),
        "hash".to_string(),
        common::enums::UserRole::Member,
        "admin".to_string(),
    );
    crate::service::dal::user::dal()
        .create(ctx.clone(), &po)
        .await
        .expect("seed user");
}

/// 门闩①：Agent ID 当 `to_user_id` → 直接报错，且文案点名正确工具。
///
/// 2026-09-23「不回复消息」事故的直接回归用例：`send_to_user` 把 `to_role` 硬编码为
/// User，Agent ID 落进去就是一条投递必失败的死信（重试 8 次后 DISCARDED），而工具调用
/// 本身返回 Completed —— 静默丢失。门闩必须在这里就把它变成模型看得见的错误。
#[sqlx::test]
async fn test_send_to_user_rejects_agent_id(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let agent_id = seed_agent(&ctx, "被误当用户的Agent").await;

    let err = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "agent-sender",
                to_user_id: &agent_id,
                content: "任务完成汇报",
                project_id: None,
                task_id: None,
                reply_to_id: None,
            },
        )
        .await
        .expect_err("Agent ID 传给 to_user_id 必须报错");

    let msg = err.msg.clone();
    assert!(msg.contains(&agent_id), "文案应含收件人 ID，实际: {msg}");
    assert!(
        msg.contains("被误当用户的Agent"),
        "文案应含 Agent 名以便模型识别，实际: {msg}"
    );
    assert!(
        msg.contains("send_message_to_agent"),
        "文案应直接指点正确工具，实际: {msg}"
    );
}

/// 门闩②：未知用户 ID 不过度触发。
///
/// 调用方遍布框架内部（渠道入站 / 任务调度 / A2A 回传）与测试夹具，存在 `system`
/// 之类合成 ID 与未落库的外部实体 —— 门闩只拦「跨类型碰撞」，不做存在性校验。
#[sqlx::test]
async fn test_send_to_user_allows_unknown_user_id(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let sent = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "agent-sender",
                to_user_id: "user-not-in-db",
                content: "hello",
                project_id: None,
                task_id: None,
                reply_to_id: None,
            },
        )
        .await
        .expect("未知用户 ID 应放行（存在性判定不归本门闩）");

    assert_eq!(sent.po.to_id, "user-not-in-db");
    assert_eq!(sent.po.to_role, MessageRole::User);
}

/// 发送者身份按 ID 推导：`system` 哨兵 → `from_role=System`。
///
/// 回归「Agent/system」错位：`send_to_user` 曾把 `from_role` 硬编码为 Agent，
/// 日程提醒在无负责 Agent 时用 `system` 发送，落库就是角色与 ID 互斥的记录。
#[sqlx::test]
async fn test_send_to_user_resolves_system_sender_role(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let sent = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: common::constants::message::SYSTEM_SENDER_ID,
                to_user_id: "user-any",
                content: "日程提醒",
                project_id: None,
                task_id: None,
                reply_to_id: None,
            },
        )
        .await
        .expect("系统哨兵发送者应放行");

    assert_eq!(
        sent.po.from_id,
        common::constants::message::SYSTEM_SENDER_ID
    );
    assert_eq!(sent.po.from_role, MessageRole::System);
}

/// 发送者 ID 命中 users 表 → `from_role=User`（兼容未来的「用户代发」场景）。
#[sqlx::test]
async fn test_send_to_user_resolves_user_sender_role(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    seed_user(&ctx, "user-proxy", "代发用户").await;

    let sent = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "user-proxy",
                to_user_id: "user-target",
                content: "代发消息",
                project_id: None,
                task_id: None,
                reply_to_id: None,
            },
        )
        .await
        .expect("用户身份发送者应放行");

    assert_eq!(sent.po.from_role, MessageRole::User);
}

/// 门闩③：用户 ID 当 `to_agent_id` → 报错（反向误用同样产生死信）
#[sqlx::test]
async fn test_send_to_agent_rejects_user_id(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    seed_user(&ctx, "user-bkl52klbu3kzj", "AMan").await;

    let err = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "agent-sender",
                from_role: MessageRole::Agent,
                to_agent_id: "user-bkl52klbu3kzj",
                content: "hi",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .expect_err("用户 ID 传给 to_agent_id 必须报错");

    let msg = err.msg.clone();
    assert!(msg.contains("AMan"), "文案应含用户名，实际: {msg}");
    assert!(
        msg.contains("send_message"),
        "文案应指点改用 send_message，实际: {msg}"
    );
}

/// 门闩④：任务分配同样只认 Agent
#[sqlx::test]
async fn test_send_task_assignment_rejects_user_id(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    seed_user(&ctx, "user-assignee", "AMan").await;

    let err = domain
        .delivery()
        .send_task_assignment(
            ctx.clone(),
            SendTaskAssignmentCommand {
                task_id: "task-x",
                task_title: "t",
                task_description: None,
                from_id: "agent-sender",
                from_role: MessageRole::Agent,
                to_agent_id: "user-assignee",
                root_user_id: "user-assignee",
                project_id: None,
                reply_to_id: None,
            },
        )
        .await
        .expect_err("用户 ID 不能被分配任务");

    assert!(err.msg.contains("不是 Agent"), "实际: {}", err.msg);
}

/// 出站消息（Agent → 用户）应继承父消息话题 ID，且链根指向父消息。
/// 阶段一已让入站话题消息落库 thread_id；本例验证出站回复复用同一次父消息查询
/// 顺带继承，从而后续话题内回复可继续走话题端点。
#[sqlx::test]
async fn test_send_to_user_inherits_parent_thread_id(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    // 1. 入站话题消息：用户 → Agent，携带 thread_id
    let parent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "user-1",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "话题内的用户消息",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: common::models::ExternalMessageContext {
                    external_key: Some("lark:om_demo_001".to_string()),
                    thread_id: Some("omt_demo_001".to_string()),
                    chat_id: Some("oc_demo_001".to_string()),
                    ..Default::default()
                },
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();
    assert_eq!(parent.po.thread_id.as_deref(), Some("omt_demo_001"));

    // 2. Agent 回复该消息 → 出站消息应继承话题 ID、链根指向父消息
    let reply = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "agent-1",
                to_user_id: "user-1",
                content: "话题内的 Agent 回复",
                project_id: None,
                task_id: None,
                reply_to_id: Some(&parent.po.id),
            },
        )
        .await
        .unwrap();

    assert_eq!(reply.po.thread_id.as_deref(), Some("omt_demo_001"));
    assert_eq!(reply.po.root_id.as_deref(), Some(parent.po.id.as_str()));
    assert_eq!(reply.po.reply_to_id.as_deref(), Some(parent.po.id.as_str()));
}

/// 同一外部消息按接收者去重（飞书群里同时 @ 多个 Agent）：
/// 同一 external_key 发给不同 Agent 各落一份副本；同一 Agent 重复投递仍被幂等吸收。
#[sqlx::test]
async fn test_send_to_agent_external_key_dedup_is_per_recipient(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    fn make_cmd(to_agent_id: &'static str) -> SendToAgentCommand<'static> {
        SendToAgentCommand {
            from_id: "user-1",
            from_role: MessageRole::User,
            to_agent_id,
            content: "群里同时 @ 两个 Agent",
            project_id: None,
            task_id: None,
            reply_to_id: None,
            external: common::models::ExternalMessageContext {
                external_key: Some("lark:om_multi_recipient".to_string()),
                chat_id: Some("oc_group_1".to_string()),
                ..Default::default()
            },
            attachment_ids: None,
            message_type: MessageType::Text,
        }
    }

    let a1 = domain
        .delivery()
        .send_to_agent(ctx.clone(), make_cmd("agent-1"))
        .await
        .unwrap();
    let b1 = domain
        .delivery()
        .send_to_agent(ctx.clone(), make_cmd("agent-2"))
        .await
        .unwrap();

    // 不同接收者各落一份副本，external_key 保持同一条外部消息的键
    assert_ne!(a1.po.id, b1.po.id, "不同接收者应各落一份副本");
    assert_eq!(a1.po.to_id, "agent-1");
    assert_eq!(b1.po.to_id, "agent-2");
    assert_eq!(
        a1.po.external_key.as_deref(),
        Some("lark:om_multi_recipient")
    );
    assert_eq!(
        b1.po.external_key.as_deref(),
        Some("lark:om_multi_recipient")
    );

    // 同一接收者重复投递 → 幂等返回既有消息，不重复落库
    let a2 = domain
        .delivery()
        .send_to_agent(ctx.clone(), make_cmd("agent-1"))
        .await
        .unwrap();
    assert_eq!(a2.po.id, a1.po.id);
}

/// 群消息落库：chat_id 与平台提及原始信息随入站消息存档；
/// 出站回复继承父消息群会话键，供后续按群直发。
#[sqlx::test]
async fn test_chat_id_and_external_mentions_persisted_and_inherited(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let mentions = vec![common::mention::ExternalMention {
        key: "@_user_1".to_string(),
        id: "lark:ou_bot_1".to_string(),
        id_type: "open_id".to_string(),
        name: "小助手".to_string(),
        tenant_key: None,
        union_id: None,
        user_id: None,
    }];

    let parent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "user-1",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "[@小助手](agent:agent-1) 帮忙看下",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: common::models::ExternalMessageContext {
                    external_key: Some("lark:om_group_1".to_string()),
                    chat_id: Some("oc_group_1".to_string()),
                    external_mentions: mentions.clone(),
                    ..Default::default()
                },
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(parent.po.chat_id.as_deref(), Some("oc_group_1"));
    assert_eq!(parent.po.external_mentions(), mentions.as_slice());

    // 出站回复继承群会话键
    let reply = domain
        .delivery()
        .send_to_user(
            ctx.clone(),
            SendToUserCommand {
                from_agent_id: "agent-1",
                to_user_id: "user-1",
                content: "收到",
                project_id: None,
                task_id: None,
                reply_to_id: Some(&parent.po.id),
            },
        )
        .await
        .unwrap();
    assert_eq!(reply.po.chat_id.as_deref(), Some("oc_group_1"));
}

// ========== 受众推送（SSE 扇出）==========

/// 构造一条待推送的消息（不落库，只用于推送判定）
fn audience_test_message(to_role: MessageRole, to_id: &str, root_user_id: &str) -> Message {
    let mut po = MessagePo::new(
        Uuid::now_v7().to_string(),
        Some("proj-1".to_string()),
        None,
        "agent-1".to_string(),
        to_id.to_string(),
        MessageRole::Agent,
        to_role,
        MessageType::Text,
        "hi".to_string(),
        None,
        Default::default(),
        None,
        None,
        None,
        "agent-1".to_string(),
    );
    po.root_user_id = root_user_id.to_string();
    Message::from_po(po)
}

/// 用户自己发出的消息（`from_role = User`）——用于「不回推给发件人自己」的守卫
fn audience_user_sent_message(to_id: &str, root_user_id: &str) -> Message {
    let mut msg = audience_test_message(MessageRole::Agent, to_id, root_user_id);
    msg.po.from_role = MessageRole::User;
    msg.po.from_id = root_user_id.to_string();
    msg
}

#[tokio::test]
async fn audience_push_goes_to_root_user_not_recipient() {
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();
    let sse = crate::service::dao::message_push::dao();
    let user = format!("audience-user-{}", Uuid::now_v7());
    let conn = format!("audience-conn-{}", Uuid::now_v7());
    let mut rx = sse.register(ctx.clone(), &user, &conn).await;

    let msg = audience_test_message(MessageRole::Agent, "agent-1", &user);
    let delivered = super::delivery::push_message_to_audience(&ctx, &msg).await;
    assert_eq!(delivered, 1, "Agent 收件人的消息必须推给归属用户");

    let raw = rx.try_recv().expect("应收到一条 SSE 事件");
    let parsed: crate::service::dal::message_push::SsePushPayload =
        serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.message_id, msg.po.id);
    assert_eq!(
        parsed.to_id, "agent-1",
        "事件体保留原始收件人，前端据此渲染旁观样式"
    );

    sse.unregister(ctx, &conn).await;
}

#[tokio::test]
async fn audience_push_skips_user_recipient_and_unowned_messages() {
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();
    let sse = crate::service::dao::message_push::dao();
    let user = format!("audience-user-{}", Uuid::now_v7());
    let conn = format!("audience-conn-{}", Uuid::now_v7());
    let mut rx = sse.register(ctx.clone(), &user, &conn).await;

    // 收件人就是用户：由 handle_user_message → deliver_message 推，不能重复推
    let to_user = audience_test_message(MessageRole::User, &user, &user);
    assert_eq!(
        super::delivery::push_message_to_audience(&ctx, &to_user).await,
        0
    );

    // 无归属用户（A2A / 系统内部）：没有可推送的目标
    let unowned = audience_test_message(MessageRole::Agent, "agent-1", "");
    assert_eq!(
        super::delivery::push_message_to_audience(&ctx, &unowned).await,
        0
    );

    // 发件人是用户：用户自己的动作 —— 前端有乐观气泡，渠道入站另由
    // `producer::message_channel` 立即推一次，这里再推就是同一事件送两遍
    // （前端按 id 去重看不出来，但未读角标是按条计数的）
    let from_user = audience_user_sent_message("agent-1", &user);
    assert_eq!(
        super::delivery::push_message_to_audience(&ctx, &from_user).await,
        0
    );

    assert!(rx.try_recv().is_err(), "以上三条都不应产生 SSE 事件");
    sse.unregister(ctx, &conn).await;
}

/// 语音消息上传音频附件（显式 audio MIME → `FileType::Audio`）
async fn upload_voice_attachment(
    ctx: RequestContext,
    name: &str,
) -> crate::models::attachment::Attachment {
    crate::service::dal::attachment::dal()
        .create_from_upload(
            ctx,
            crate::models::attachment::AttachmentUpload {
                original_name: name.to_string(),
                mime_type: "audio/webm;codecs=opus".to_string(),
                purpose: "message".to_string(),
                bytes: b"fake-webm-opus-bytes".to_vec(),
            },
        )
        .await
        .unwrap()
}

/// 语音消息特化（Audio）：单个音频附件按 Audio 落库，不被归一为 Mixed。
/// 正文可以是纯音频引用，也可以带文案（无引用时由投递域兜底补唯一引用）。
#[sqlx::test]
async fn test_audio_message_with_single_audio_attachment_stays_audio(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let att = upload_voice_attachment(ctx.clone(), "voice-1.webm").await;
    let att_ids = vec![att.po.id.clone()];

    // 请求侧已写引用（前端输入框语音的形态）
    let content = format!("[voice-1.webm](attachment:{})", att.po.id);
    let sent = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: &content,
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Audio,
            },
        )
        .await
        .unwrap();
    assert_eq!(sent.po.message_type, MessageType::Audio);
    assert_eq!(sent.po.content, content, "语音正文引用不得被重排或改写");
    assert_eq!(sent.attachment_ref_ids(), att_ids);

    // 只声明、没写进正文：兜底补出唯一音频引用，仍是 Audio
    let sent_fallback = domain
        .delivery()
        .send_to_agent(
            ctx.clone(),
            SendToAgentCommand {
                from_id: "admin",
                from_role: MessageRole::User,
                to_agent_id: "agent-1",
                content: "",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: Some(&att_ids),
                message_type: MessageType::Audio,
            },
        )
        .await
        .unwrap();
    assert_eq!(sent_fallback.po.message_type, MessageType::Audio);
    assert_eq!(
        sent_fallback.po.content,
        format!("[voice-1.webm](attachment:{})", att.po.id)
    );
}

/// 语音消息只能有一个语音附件：多附件 / 零附件 / 非音频附件 / 正文多引用一律拒绝。
#[sqlx::test]
async fn test_audio_message_enforces_single_audio_attachment(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    let audio_a = upload_voice_attachment(ctx.clone(), "voice-a.webm").await;
    let audio_b = upload_voice_attachment(ctx.clone(), "voice-b.webm").await;
    let image = crate::service::dal::attachment::dal()
        .create_from_upload(
            ctx.clone(),
            crate::models::attachment::AttachmentUpload {
                original_name: "pic.png".to_string(),
                mime_type: "image/png".to_string(),
                purpose: "message".to_string(),
                bytes: b"fake-image".to_vec(),
            },
        )
        .await
        .unwrap();

    let send = |content: &str, ids: Option<Vec<String>>| {
        let domain = domain.clone();
        let ctx = ctx.clone();
        let content = content.to_string();
        async move {
            domain
                .delivery()
                .send_to_agent(
                    ctx,
                    SendToAgentCommand {
                        from_id: "admin",
                        from_role: MessageRole::User,
                        to_agent_id: "agent-1",
                        content: &content,
                        project_id: None,
                        task_id: None,
                        reply_to_id: None,
                        external: Default::default(),
                        attachment_ids: ids.as_deref(),
                        message_type: MessageType::Audio,
                    },
                )
                .await
        }
    };

    let two = vec![audio_a.po.id.clone(), audio_b.po.id.clone()];
    let err = send("", Some(two)).await.expect_err("多附件必须被拒");
    assert!(err.to_string().contains("只能包含一个语音附件"), "{err}");

    let none: Option<Vec<String>> = None;
    let err = send("", none).await.expect_err("零附件必须被拒");
    assert!(
        err.to_string().contains("必须且只能包含一个语音附件"),
        "{err}"
    );

    let non_audio = vec![image.po.id.clone()];
    let err = send("", Some(non_audio))
        .await
        .expect_err("非音频附件必须被拒");
    assert!(err.to_string().contains("必须是音频文件"), "{err}");

    let extra_ref = format!(
        "[voice](attachment:{})\n[txt](attachment:att_other)",
        audio_a.po.id
    );
    let err = send(&extra_ref, Some(vec![audio_a.po.id.clone()]))
        .await
        .expect_err("正文夹带其它附件引用必须被拒");
    assert!(
        err.to_string().contains("正文只能包含一个音频附件引用"),
        "{err}"
    );
}

/// 消息增量更新事件走同一条 per-user SSE 通道，前端可按 envelope 判别解析
#[tokio::test]
async fn message_update_event_reaches_sse_and_carries_discriminator() {
    use common::api::{MessageUpdateEvent, SSE_KIND_MESSAGE_UPDATE};

    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();
    let dal = crate::service::dal::message_push::dal();
    let user = format!("update-user-{}", Uuid::now_v7());
    let conn = format!("update-conn-{}", Uuid::now_v7());
    let mut rx = dal.subscribe_sse(ctx.clone(), &user, &conn).await;

    let event = MessageUpdateEvent::attachment_description("att-transcript-1");
    let payload = serde_json::to_string(&event).unwrap();
    let result = dal
        .push_json_to_sse(ctx.clone(), &user, &payload)
        .await
        .unwrap();
    assert_eq!(result.delivered_count, 1);

    let raw = rx.try_recv().expect("应收到一条 SSE 更新事件");
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        value.get("sse_kind").and_then(|v| v.as_str()),
        Some(SSE_KIND_MESSAGE_UPDATE)
    );
    let parsed: MessageUpdateEvent = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.target_id, "att-transcript-1");
    assert!(
        parsed.message_id.is_none(),
        "附件更新不带 message_id，payload 保持轻量"
    );

    dal.unsubscribe_sse(ctx, &conn).await;
}

// ========== 项目群投影：无渠道 Agent 跳过（边界） ==========

/// 边界：发送方 Agent 没配置任何项目群渠道时，投影应静默跳过（返回空、不抛错）。
#[sqlx::test]
async fn test_deliver_projection_skips_agent_without_project_channel(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    let message = Message::new_with_context(
        "proj-msg-no-channel".to_string(),
        Some("proj-a".to_string()),
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "A 给 B 的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "system".to_string(),
    );

    // 项目未绑定任何群会话 → 投影无目标群 → 空结果、不报错
    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "agent-A", Some("proj-a"))
        .await
        .unwrap();
    assert_eq!(result.total, 0, "没绑群的项目不应投影");
    assert_eq!(result.success, 0);
}

/// 项目绑定群后，投影只投「绑定会话记录的 channel_id」，不按 agent / scope_project 广播。
#[sqlx::test]
async fn test_deliver_projection_targets_bound_group_channel(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    // 两个渠道：一个是项目绑定群所属的 bot 渠道，一个是无关的干扰渠道。
    // 都用 Webhook（投递会失败），但 details 会记录实际选中的 channel_id。
    for channel_id in ["bound-channel", "other-channel"] {
        let po = MessageChannelPo::new(
            channel_id.to_string(),
            "org-projection".to_string(),
            "owner-user".to_string(),
            None,
            ChannelType::Webhook,
            channel_id.to_string(),
            Some("https://example.com/webhook".to_string()),
            None,
            None,
            ChannelConfig::default(),
            "owner-user".to_string(),
        );
        crate::service::dal::message_channel::dal()
            .create_channel(ctx.clone(), &MessageChannel::from_po(po))
            .await
            .unwrap();
    }

    // 绑定一条 group 会话到 proj-a，channel_id 指向 bound-channel。
    let binding = MessageChannelConversationPo {
        id: "conv-proj-a".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "oc_group_proj_a".to_string(),
        channel_id: "bound-channel".to_string(),
        project_id: Some("proj-a".to_string()),
        chat_type: "group".to_string(),
        display_name: Some("项目A群".to_string()),
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "proj-msg-agent-a".to_string(),
        Some("proj-a".to_string()),
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "A 给 B 的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "system".to_string(),
    );

    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "agent-A", Some("proj-a"))
        .await
        .unwrap();
    // 只投绑定群所属的一个渠道（Webhook 配置无效 → 失败，但被选中即证明定向生效）
    assert_eq!(result.total, 1, "投影应只投绑定群的一个渠道");
    assert_eq!(result.details.len(), 1);
    assert_eq!(
        result.details[0].channel_id, "bound-channel",
        "必须投绑定渠道"
    );
}

/// 项目绑定的是 p2p 会话时不参与投影（项目语义是「群」）。
#[sqlx::test]
async fn test_deliver_projection_ignores_p2p_binding(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    let binding = MessageChannelConversationPo {
        id: "conv-p2p".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "ou_private".to_string(),
        channel_id: "any-channel".to_string(),
        project_id: Some("proj-p2p".to_string()),
        chat_type: "p2p".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "proj-msg-p2p".to_string(),
        Some("proj-p2p".to_string()),
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "A 给 B 的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "system".to_string(),
    );

    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "agent-A", Some("proj-p2p"))
        .await
        .unwrap();
    assert_eq!(result.total, 0, "p2p 会话不应作为项目群投影目标");
}

/// 主链路：无来源（应用内发的消息，无 reply_to_id）+ 项目绑群 → 只投绑定群渠道。
#[sqlx::test]
async fn test_deliver_message_routes_to_bound_project_group(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    let user_id = "route-user";
    let org_id = "route-org";
    // 用户的两个渠道，Webhook 投递会失败但 details 记录选中渠道。
    for channel_id in ["bound-channel", "other-channel"] {
        let po = MessageChannelPo::new(
            channel_id.to_string(),
            org_id.to_string(),
            user_id.to_string(),
            None,
            ChannelType::Webhook,
            channel_id.to_string(),
            Some("https://example.com/webhook".to_string()),
            None,
            None,
            ChannelConfig::default(),
            user_id.to_string(),
        );
        crate::service::dal::message_channel::dal()
            .create_channel(ctx.clone(), &MessageChannel::from_po(po))
            .await
            .unwrap();
    }
    // proj-route 绑定群 → bound-channel
    let binding = MessageChannelConversationPo {
        id: "conv-route".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "oc_group_route".to_string(),
        channel_id: "bound-channel".to_string(),
        project_id: Some("proj-route".to_string()),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "route-msg".to_string(),
        Some("proj-route".to_string()),
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "应用内发的消息".to_string(),
        None,
        FileMeta::default(),
        None, // reply_to_id = None（无来源）
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1, "应只投绑定群的一个渠道");
    assert_eq!(result.details[0].channel_id, "bound-channel");
}

/// 主链路：无来源 + 项目未绑群 → 维持原有全渠道投放（私聊兜底口径）。
#[sqlx::test]
async fn test_deliver_message_without_binding_uses_all_channels(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use common::enums::message_channel::ChannelType;

    let user_id = "nobind-user";
    let org_id = "nobind-org";
    for i in 0..2 {
        let po = MessageChannelPo::new(
            format!("nobind-channel-{}", i),
            org_id.to_string(),
            user_id.to_string(),
            None,
            ChannelType::Webhook,
            format!("channel-{}", i),
            Some("https://example.com/webhook".to_string()),
            None,
            None,
            ChannelConfig::default(),
            user_id.to_string(),
        );
        crate::service::dal::message_channel::dal()
            .create_channel(ctx.clone(), &MessageChannel::from_po(po))
            .await
            .unwrap();
    }

    let message = Message::new_with_context(
        "nobind-msg".to_string(),
        Some("proj-nobind".to_string()),
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "未绑群项目".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 2, "未绑群维持全渠道投放");
}

/// 回归：绑定群所属渠道绑定了 Agent X（前台接待），但消息由另一个 Agent Y
/// （项目负责人/项目经理）产出 ⇒ 不投影。不能顶着前台接待 bot 的身份在群里发言。
#[sqlx::test]
async fn test_deliver_projection_skips_when_sender_is_not_bound_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    // 绑定群所属渠道 = 前台接待 bot（绑定 reception-agent）
    let po = MessageChannelPo::new(
        "reception-channel".to_string(),
        "org-projection".to_string(),
        "owner-user".to_string(),
        Some("reception-agent".to_string()),
        ChannelType::Webhook,
        "reception-channel".to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        "owner-user".to_string(),
    );
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &MessageChannel::from_po(po))
        .await
        .unwrap();

    let binding = MessageChannelConversationPo {
        id: "conv-proj-mismatch".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "oc_group_proj".to_string(),
        channel_id: "reception-channel".to_string(),
        project_id: Some("proj-mismatch".to_string()),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    // 消息由项目经理 pm-agent 产出，不是渠道绑定的 reception-agent
    let message = Message::new_with_context(
        "proj-msg-pm".to_string(),
        Some("proj-mismatch".to_string()),
        None,
        "pm-agent".to_string(),
        "reception-agent".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "PM 的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "system".to_string(),
    );

    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "pm-agent", Some("proj-mismatch"))
        .await
        .unwrap();
    assert_eq!(result.total, 0, "产出方不是渠道绑定 Agent 时不应投影");
}

/// 回归：主链路同受渠道 Agent 归属门闩约束——项目经理的回复不能借前台接待
/// bot 渠道群直发。门闩拦下后降级私聊，DAL 的 agent 过滤会挡掉该专属渠道 ⇒ total=0。
#[sqlx::test]
async fn test_deliver_message_skips_group_when_sender_is_not_bound_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    let user_id = "mismatch-user";
    let po = MessageChannelPo::new(
        "reception-channel".to_string(),
        "org-mismatch".to_string(),
        user_id.to_string(),
        Some("reception-agent".to_string()),
        ChannelType::Webhook,
        "reception-channel".to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        user_id.to_string(),
    );
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &MessageChannel::from_po(po))
        .await
        .unwrap();

    let binding = MessageChannelConversationPo {
        id: "conv-msg-mismatch".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "oc_group_msg".to_string(),
        channel_id: "reception-channel".to_string(),
        project_id: Some("proj-msg-mismatch".to_string()),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    // Agent→User 回复：from=pm-agent（项目经理），to=user，无来源（reply_to_id=None）
    let message = Message::new_with_context(
        "msg-pm-reply".to_string(),
        Some("proj-msg-mismatch".to_string()),
        None,
        "pm-agent".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "PM 给用户的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 0,
        "产出方不是渠道绑定 Agent 时不应走绑定群渠道"
    );
}

/// 正向锁：绑定群渠道的 Agent 与产出方一致时必须正常投影。防止门闩比较写反
/// （`!=` 误写成 `==`）后现有负向测试仍全绿、却把合法投影全部拦掉。
#[sqlx::test]
async fn test_deliver_projection_allows_when_sender_is_bound_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    let po = MessageChannelPo::new(
        "reception-channel".to_string(),
        "org-projection".to_string(),
        "owner-user".to_string(),
        Some("reception-agent".to_string()),
        ChannelType::Webhook,
        "reception-channel".to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        "owner-user".to_string(),
    );
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &MessageChannel::from_po(po))
        .await
        .unwrap();

    let binding = MessageChannelConversationPo {
        id: "conv-proj-match".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "oc_group_proj_match".to_string(),
        channel_id: "reception-channel".to_string(),
        project_id: Some("proj-match".to_string()),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "proj-msg-reception".to_string(),
        Some("proj-match".to_string()),
        None,
        "reception-agent".to_string(),
        "other-agent".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "前台接待的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "system".to_string(),
    );

    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "reception-agent", Some("proj-match"))
        .await
        .unwrap();
    assert_eq!(result.total, 1, "产出方就是渠道绑定 Agent 时应正常投影");
    assert_eq!(result.details.len(), 1);
    assert_eq!(result.details[0].channel_id, "reception-channel");
}

/// 正向锁（主链路）：产出方是渠道绑定 Agent 时必须走绑定群渠道群直发，
/// 与投影共用同一道门闩——确保门闩没有把合法出站一起拦掉。
#[sqlx::test]
async fn test_deliver_message_routes_group_when_sender_is_bound_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    let user_id = "match-user";
    let po = MessageChannelPo::new(
        "reception-channel".to_string(),
        "org-match".to_string(),
        user_id.to_string(),
        Some("reception-agent".to_string()),
        ChannelType::Webhook,
        "reception-channel".to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        user_id.to_string(),
    );
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &MessageChannel::from_po(po))
        .await
        .unwrap();

    let binding = MessageChannelConversationPo {
        id: "conv-msg-match".to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_test".to_string(),
        external_tenant_key: "tenant_test".to_string(),
        external_chat_id: "oc_group_msg_match".to_string(),
        channel_id: "reception-channel".to_string(),
        project_id: Some("proj-msg-match".to_string()),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at: 1,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "msg-reception-reply".to_string(),
        Some("proj-msg-match".to_string()),
        None,
        "reception-agent".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "前台接待给用户的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1, "产出方就是渠道绑定 Agent 时应走绑定群渠道");
    assert_eq!(result.details[0].channel_id, "reception-channel");
}

/// 群聊触发的协作消息（A→B / B→A 均走 send_to_agent）：无 reply_to_id 时用
/// ctx.trigger_message_id() 继承链根与群上下文；`reply_to_id` 仍不设
/// （链根归属 ≠ 回复关系——「有因就挂在因上」）。
#[sqlx::test]
async fn test_send_to_agent_inherits_group_context_from_trigger(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    let entry = Message::new_with_context(
        "entry-group-msg".to_string(),
        None,
        None,
        "user-1".to_string(),
        "agent-1".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "@A 帮看下".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "user-1".to_string(),
    );
    let mut entry_po = entry.po.clone();
    entry_po.chat_id = Some("oc_source_group".to_string());
    entry_po.thread_id = Some("om_thread_1".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &Message::from_po(entry_po))
        .await
        .unwrap();

    let trigger_ctx = ctx
        .to_builder()
        .trigger_message_id("entry-group-msg")
        .build();
    let sent = domain
        .delivery()
        .send_to_agent(
            trigger_ctx,
            SendToAgentCommand {
                from_id: "agent-2",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-1",
                content: "B 帮补充一下",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.chat_id.as_deref(), Some("oc_source_group"));
    assert_eq!(sent.po.thread_id.as_deref(), Some("om_thread_1"));
    assert_eq!(sent.po.reply_to_id, None, "不制造指向入口消息的回复关系");
    assert_eq!(
        sent.po.root_id.as_deref(),
        Some("entry-group-msg"),
        "无 reply_to 时链根继承 trigger 的 root（入口消息 root_id 为 None → 退到 trigger 自身）"
    );
}

/// 落一条带链根 / 话题 / 群键的入口消息（trigger），供下述继承用例共用。
async fn seed_trigger_message(
    ctx: &RequestContext,
    id: &str,
    root_id: Option<&str>,
    thread_id: Option<&str>,
    chat_id: Option<&str>,
) {
    use crate::models::file::FileMeta;
    use crate::models::message::{Message, MessagePo};
    let mut po = MessagePo::new(
        id.to_string(),
        None,
        None,
        "user-1".to_string(),
        "agent-1".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "入口消息".to_string(),
        None,
        FileMeta::default(),
        None,
        root_id.map(str::to_string),
        None,
        "user-1".to_string(),
    );
    po.thread_id = thread_id.map(str::to_string);
    po.chat_id = chat_id.map(str::to_string);
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &Message::from_po(po))
        .await
        .expect("保存 trigger 消息");
}

/// 无 reply_to_id + 带 trigger：链根继承 trigger 的 root，且不因此造 reply_to_id。
#[sqlx::test]
async fn send_to_agent_no_reply_inherits_root_from_trigger(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    seed_trigger_message(
        &ctx,
        "msg-trigger-chain",
        Some("root-chain-1"),
        Some("omt_chain_1"),
        Some("oc_chain_1"),
    )
    .await;

    let trigger_ctx = ctx
        .to_builder()
        .trigger_message_id("msg-trigger-chain")
        .build();
    let sent = domain
        .delivery()
        .send_to_agent(
            trigger_ctx,
            SendToAgentCommand {
                from_id: "agent-2",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-1",
                content: "B 帮补充一下",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.root_id.as_deref(), Some("root-chain-1"));
    assert_eq!(
        sent.po.reply_to_id, None,
        "链根继承 trigger 不等于建 reply 关系——不设 reply_to_id"
    );
    assert_eq!(sent.po.thread_id.as_deref(), Some("omt_chain_1"));
    assert_eq!(sent.po.chat_id.as_deref(), Some("oc_chain_1"));
    assert_ne!(
        sent.po.root_id.as_deref(),
        Some(sent.po.id.as_str()),
        "链根不是自身（不再另起新链）"
    );
}

/// 无 reply_to_id 且无 trigger：维持原边界，消息自身为链根。
#[sqlx::test]
async fn send_to_agent_no_reply_no_trigger_root_is_self(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let sent = domain
        .delivery()
        .send_to_agent(
            ctx,
            SendToAgentCommand {
                from_id: "agent-2",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-1",
                content: "没有入口消息的协作消息",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.root_id.as_deref(), Some(sent.po.id.as_str()));
    assert_eq!(sent.po.reply_to_id, None);
}

/// reply_to_id 指向父消息但父消息查不到：维持原边界（链根退回自身），
/// 不拿 trigger 顶替。
#[sqlx::test]
async fn send_to_agent_missing_reply_parent_keeps_self_root(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    seed_trigger_message(
        &ctx,
        "msg-trigger-dangling",
        Some("root-dangling"),
        None,
        None,
    )
    .await;

    let trigger_ctx = ctx
        .to_builder()
        .trigger_message_id("msg-trigger-dangling")
        .build();
    let sent = domain
        .delivery()
        .send_to_agent(
            trigger_ctx,
            SendToAgentCommand {
                from_id: "agent-2",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-1",
                content: "回复一条不存在的父消息",
                project_id: None,
                task_id: None,
                reply_to_id: Some("msg-parent-missing"),
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();

    assert_eq!(sent.po.root_id.as_deref(), Some(sent.po.id.as_str()));
    assert_eq!(sent.po.reply_to_id.as_deref(), Some("msg-parent-missing"));
}

/// 派单（send_task_assignment）无 reply_to 时，从 trigger 继承链根 / 话题 / 群。
#[sqlx::test]
async fn send_task_assignment_inherits_thread_from_trigger(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    seed_trigger_message(
        &ctx,
        "msg-trigger-assign",
        Some("root-assign-chain"),
        Some("omt_assign_1"),
        Some("oc_assign_1"),
    )
    .await;

    let trigger_ctx = ctx
        .to_builder()
        .trigger_message_id("msg-trigger-assign")
        .build();
    let assigned = domain
        .delivery()
        .send_task_assignment(
            trigger_ctx,
            SendTaskAssignmentCommand {
                task_id: "task-assign-trigger",
                task_title: "派单测试任务",
                task_description: None,
                from_id: "agent-manager",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-worker",
                root_user_id: "user-owner",
                project_id: Some("project-001"),
                reply_to_id: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(assigned.po.root_id.as_deref(), Some("root-assign-chain"));
    assert_eq!(assigned.po.thread_id.as_deref(), Some("omt_assign_1"));
    assert_eq!(assigned.po.chat_id.as_deref(), Some("oc_assign_1"));
    assert_eq!(assigned.po.reply_to_id, None);
}

/// 派单带 reply_to 且父消息存在：reply_to 优先（trigger 兜底不覆盖已继承的链根）。
#[sqlx::test]
async fn send_task_assignment_reply_to_parent_wins_over_trigger(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    seed_trigger_message(&ctx, "msg-trigger-2", Some("root-trigger-2"), None, None).await;
    seed_trigger_message(&ctx, "msg-parent-2", Some("root-parent-2"), None, None).await;

    let trigger_ctx = ctx.to_builder().trigger_message_id("msg-trigger-2").build();
    let assigned = domain
        .delivery()
        .send_task_assignment(
            trigger_ctx,
            SendTaskAssignmentCommand {
                task_id: "task-assign-parent",
                task_title: "派单 parent 优先",
                task_description: None,
                from_id: "agent-manager",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-worker",
                root_user_id: "user-owner",
                project_id: None,
                reply_to_id: Some("msg-parent-2"),
            },
        )
        .await
        .unwrap();

    assert_eq!(
        assigned.po.root_id.as_deref(),
        Some("root-parent-2"),
        "reply_to 命中父消息时以父消息链根为准"
    );
    assert_eq!(assigned.po.reply_to_id.as_deref(), Some("msg-parent-2"));
}

/// 工具调用请求（Async manual）：无 reply_to 时链根 / 群上下文从 trigger 继承，
/// 不再恒为自身（否则 ToolCallResult 与之后被唤醒的 Agent 的消息全部脱链）。
#[sqlx::test]
async fn send_tool_call_request_inherits_chain_from_trigger(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    seed_trigger_message(
        &ctx,
        "msg-trigger-tool",
        Some("root-tool-chain"),
        Some("omt_tool_1"),
        Some("oc_tool_1"),
    )
    .await;

    let trigger_ctx = ctx
        .to_builder()
        .trigger_message_id("msg-trigger-tool")
        .build();
    let request = domain
        .delivery()
        .send_tool_call_request(
            trigger_ctx,
            SendToolCallRequestCommand {
                request_id: "tool-req-chain",
                tool_id: "tool-mcp-weather",
                tool_name: "weather_lookup",
                from_agent_id: "agent-003",
                to_executor_id: "system",
                project_id: None,
                task_id: None,
                reply_to_id: None,
                args: json!({ "city": "Beijing" }),
            },
        )
        .await
        .unwrap();

    assert_eq!(request.po.root_id.as_deref(), Some("root-tool-chain"));
    assert_eq!(request.po.thread_id.as_deref(), Some("omt_tool_1"));
    assert_eq!(request.po.chat_id.as_deref(), Some("oc_tool_1"));
    assert_eq!(request.po.reply_to_id, None);
}

/// Agent→Agent 群投影：来源群优先于项目绑定群，且遵守渠道 Agent 归属门闩
/// （同群多 bot 时挑出本 Agent 自己的渠道，不借用其他 Agent 的 bot）。
#[sqlx::test]
async fn test_deliver_projection_prefers_source_group_over_project_binding(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;

    for (channel_id, agent_id) in [
        ("src-channel", Some("agent-A")),
        ("proj-channel", Some("agent-A")),
        ("other-agent-channel", Some("agent-other")),
    ] {
        let po = MessageChannelPo::new(
            channel_id.to_string(),
            "org-projection".to_string(),
            "owner-user".to_string(),
            agent_id.map(str::to_string),
            ChannelType::Webhook,
            channel_id.to_string(),
            Some("https://example.com/webhook".to_string()),
            None,
            None,
            ChannelConfig::default(),
            "owner-user".to_string(),
        );
        crate::service::dal::message_channel::dal()
            .create_channel(ctx.clone(), &MessageChannel::from_po(po))
            .await
            .unwrap();
    }

    let dao = crate::service::dao::message_channel_conversation::dao();
    // 来源群：同时有别的 Agent 的绑定（更新时间更晚）和本 Agent 的绑定
    for (id, channel_id, updated_at) in [
        ("conv-src-other", "other-agent-channel", 20),
        ("conv-src-own", "src-channel", 10),
    ] {
        dao.upsert(
            ctx.clone(),
            &MessageChannelConversationPo {
                id: id.to_string(),
                channel_type: ChannelType::Lark,
                external_app_id: "cli_test".to_string(),
                external_tenant_key: "tenant_test".to_string(),
                external_chat_id: "oc_source_group".to_string(),
                channel_id: channel_id.to_string(),
                project_id: None,
                chat_type: "group".to_string(),
                display_name: None,
                user_id: None,
                created_at: 1,
                updated_at,
            },
        )
        .await
        .unwrap();
    }
    // 项目绑定群：来源群缺失时才应命中
    dao.upsert(
        ctx.clone(),
        &MessageChannelConversationPo {
            id: "conv-proj-group".to_string(),
            channel_type: ChannelType::Lark,
            external_app_id: "cli_test".to_string(),
            external_tenant_key: "tenant_test".to_string(),
            external_chat_id: "oc_project_group".to_string(),
            channel_id: "proj-channel".to_string(),
            project_id: Some("proj-a".to_string()),
            chat_type: "group".to_string(),
            display_name: None,
            user_id: None,
            created_at: 1,
            updated_at: 1,
        },
    )
    .await
    .unwrap();

    let mut message = Message::new_with_context(
        "collab-msg".to_string(),
        Some("proj-a".to_string()),
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "A 给 B 的协作消息".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "user-1".to_string(),
    );
    message.po.chat_id = Some("oc_source_group".to_string());

    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "agent-A", Some("proj-a"))
        .await
        .unwrap();
    assert_eq!(result.total, 1, "只投来源群本 Agent 的一个渠道");
    assert_eq!(
        result.details[0].channel_id, "src-channel",
        "来源群优先于项目绑定群，且跳过其他 Agent 的渠道"
    );
}

/// Agent→Agent 消息既无来源群也无项目绑定群时，不投影也不退回私聊（飞书无法 bot 私聊）。
#[sqlx::test]
async fn test_deliver_projection_skips_without_group_context(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    let message = Message::new_with_context(
        "collab-msg-no-group".to_string(),
        None,
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "无群上下文的协作消息".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "user-1".to_string(),
    );

    let result = domain
        .delivery()
        .deliver_projection(ctx.clone(), &message, "agent-A", None)
        .await
        .unwrap();
    assert_eq!(result.total, 0, "无群上下文时协作消息投不出去");
    assert_eq!(result.success, 0);
}

/// Agent→User 回复：消息自带来源群 `chat_id` 时，`deliver_message` 优先定向来源群中
/// 本 Agent 的活跃渠道（跳过停用渠道与其他 Agent 渠道），而不是项目绑定群。
#[sqlx::test]
async fn test_deliver_message_prefers_source_group_for_user_reply(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::{ChannelStatus, message_channel::ChannelType};

    let user_id = "user-reply";
    for (channel_id, agent_id, status) in [
        ("src-disabled", Some("agent-A"), ChannelStatus::Disabled),
        ("src-other", Some("agent-other"), ChannelStatus::Active),
        ("src-own", Some("agent-A"), ChannelStatus::Active),
        ("proj-own", Some("agent-A"), ChannelStatus::Active),
    ] {
        let mut po = MessageChannelPo::new(
            channel_id.to_string(),
            "org-reply".to_string(),
            user_id.to_string(),
            agent_id.map(str::to_string),
            ChannelType::Webhook,
            channel_id.to_string(),
            Some("https://example.com/webhook".to_string()),
            None,
            None,
            ChannelConfig::default(),
            user_id.to_string(),
        );
        po.status = status;
        crate::service::dal::message_channel::dal()
            .create_channel(ctx.clone(), &MessageChannel::from_po(po))
            .await
            .unwrap();
    }

    let dao = crate::service::dao::message_channel_conversation::dao();
    for (id, channel_id, chat_id, project_id, updated_at) in [
        (
            "conv-src-disabled",
            "src-disabled",
            "oc_source_group",
            None,
            40,
        ),
        ("conv-src-other", "src-other", "oc_source_group", None, 30),
        ("conv-src-own", "src-own", "oc_source_group", None, 10),
        (
            "conv-proj-own",
            "proj-own",
            "oc_project_group",
            Some("proj-a"),
            20,
        ),
    ] {
        dao.upsert(
            ctx.clone(),
            &MessageChannelConversationPo {
                id: id.to_string(),
                channel_type: ChannelType::Lark,
                external_app_id: "cli_test".to_string(),
                external_tenant_key: "tenant_test".to_string(),
                external_chat_id: chat_id.to_string(),
                channel_id: channel_id.to_string(),
                project_id: project_id.map(str::to_string),
                chat_type: "group".to_string(),
                display_name: None,
                user_id: None,
                created_at: 1,
                updated_at,
            },
        )
        .await
        .unwrap();
    }

    let mut message = Message::new_with_context(
        "reply-to-user".to_string(),
        Some("proj-a".to_string()),
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "群里触发的回复".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    message.po.chat_id = Some("oc_source_group".to_string());

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1, "只投来源群本 Agent 的一个活跃渠道");
    assert_eq!(result.details[0].channel_id, "src-own");
}

/// Agent→Agent 协作消息（含工具主动发消息、收口知会 AgentNotify）在 send_to_agent
/// 内统一投影到来源群，不再依赖消费层单独调用 deliver_projection。
#[sqlx::test]
async fn test_send_to_agent_auto_projects_source_group(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::{ChannelStatus, message_channel::ChannelType};

    let user_id = "user-auto-proj";
    let channel_id = "src-own-auto";
    let po = MessageChannelPo::new(
        channel_id.to_string(),
        "org-auto-proj".to_string(),
        user_id.to_string(),
        Some("agent-A".to_string()),
        ChannelType::Webhook,
        channel_id.to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        user_id.to_string(),
    );
    let mut channel = MessageChannel::from_po(po);
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &channel)
        .await
        .unwrap();
    crate::service::dao::message_channel_conversation::dao()
        .upsert(
            ctx.clone(),
            &MessageChannelConversationPo {
                id: "conv-auto-proj".to_string(),
                channel_type: ChannelType::Lark,
                external_app_id: "cli_test".to_string(),
                external_tenant_key: "tenant_test".to_string(),
                external_chat_id: "oc_source_group".to_string(),
                channel_id: channel_id.to_string(),
                project_id: None,
                chat_type: "group".to_string(),
                display_name: None,
                user_id: None,
                created_at: 1,
                updated_at: 1,
            },
        )
        .await
        .unwrap();

    let mut entry = Message::new_with_context(
        "entry-auto-proj".to_string(),
        None,
        None,
        user_id.to_string(),
        "agent-A".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "@A 转发给 B".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    entry.po.chat_id = Some("oc_source_group".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &entry)
        .await
        .unwrap();

    let trigger_ctx = ctx
        .to_builder()
        .trigger_message_id("entry-auto-proj")
        .build();
    let sent = domain
        .delivery()
        .send_to_agent(
            trigger_ctx,
            SendToAgentCommand {
                from_id: "agent-A",
                from_role: MessageRole::Agent,
                to_agent_id: "agent-B",
                content: "B，这条协作消息应出现在群里",
                project_id: None,
                task_id: None,
                reply_to_id: Some("entry-auto-proj"),
                external: Default::default(),
                attachment_ids: None,
                message_type: MessageType::Text,
            },
        )
        .await
        .unwrap();
    assert_eq!(sent.po.chat_id.as_deref(), Some("oc_source_group"));

    channel = crate::service::dal::message_channel::dal()
        .get_channel(ctx.clone(), channel_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        channel.po.status,
        ChannelStatus::Active,
        "群投影应触达来源群本 Agent 渠道"
    );
    assert!(
        channel.po.last_pushed_at.is_some(),
        "send_to_agent 应自动投影到来源群（含工具主动发消息路径）"
    );
}

// ========== 跨渠道「群 ↔ 项目」读时派生（出站 L3）+ 项目绑群 for 循环 continue ==========

/// 出站测试脚手架：建一个 Webhook 渠道（投递会失败，但 details 记录选中渠道）
async fn cc_webhook_channel(
    ctx: &RequestContext,
    channel_id: &str,
    org_id: &str,
    user_id: &str,
    agent_id: Option<&str>,
) {
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use common::enums::message_channel::ChannelType;
    let po = MessageChannelPo::new(
        channel_id.to_string(),
        org_id.to_string(),
        user_id.to_string(),
        agent_id.map(str::to_string),
        ChannelType::Webhook,
        channel_id.to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        user_id.to_string(),
    );
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &MessageChannel::from_po(po))
        .await
        .unwrap();
}

/// 出站测试脚手架：落一条群会话绑定
#[allow(clippy::too_many_arguments)]
async fn cc_binding(
    ctx: &RequestContext,
    id: &str,
    app_id: &str,
    tenant_key: &str,
    chat_id: &str,
    channel_id: &str,
    project_id: Option<&str>,
    updated_at: i64,
) {
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;
    let binding = MessageChannelConversationPo {
        id: id.to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: app_id.to_string(),
        external_tenant_key: tenant_key.to_string(),
        external_chat_id: chat_id.to_string(),
        channel_id: channel_id.to_string(),
        project_id: project_id.map(str::to_string),
        chat_type: "group".to_string(),
        display_name: None,
        user_id: None,
        created_at: 1,
        updated_at,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();
}

/// T6 出站 L3：消息没带 project_id，来源 chat_id 的绑定里唯一 project P → 采信 P →
/// 项目绑群命中本 Agent 的群渠道（来源群 layer2 不命中：该群绑定属于别的 Agent）
#[sqlx::test]
async fn test_deliver_message_cross_channel_project_fallback_routes_group(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    let user_id = "cc6-user";
    for (channel_id, agent_id) in [
        ("cc6-foreign", Some("agent-other")),
        ("cc6-own", Some("agent-A")),
        ("cc6-generic", None),
    ] {
        cc_webhook_channel(&ctx, channel_id, "org-cc6", user_id, agent_id).await;
    }

    // 来源群 oc_cc6_source：唯一绑定属于别的 Agent（layer2 不命中），但它带着 project P
    cc_binding(
        &ctx,
        "cc6-conv-source",
        "cli_cc6_a",
        "tenant_cc6",
        "oc_cc6_source",
        "cc6-foreign",
        Some("proj-cc6"),
        20,
    )
    .await;
    // 项目 P 的目标群：绑定本 Agent 的渠道
    cc_binding(
        &ctx,
        "cc6-conv-target",
        "cli_cc6_b",
        "tenant_cc6",
        "oc_cc6_target",
        "cc6-own",
        Some("proj-cc6"),
        10,
    )
    .await;

    let mut message = Message::new_with_context(
        "cc6-msg".to_string(),
        None, // project_id 缺省 → 走跨渠道派生
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "跨渠道派生到项目群".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    message.po.chat_id = Some("oc_cc6_source".to_string());

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 1,
        "跨渠道派生 project 后应只投该项目绑定的本 Agent 群渠道"
    );
    assert_eq!(
        result.details[0].channel_id, "cc6-own",
        "派生 project 命中项目绑群 → 投本 Agent 的群渠道"
    );
}

/// T7 项目绑群：首条候选渠道 Agent 不匹配 → 跳过继续找下一条（不再 first-match 放弃）
#[sqlx::test]
async fn test_deliver_message_project_group_skips_gate_mismatch_and_continues(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    let user_id = "cc7-user";
    for (channel_id, agent_id) in [
        ("cc7-foreign", Some("agent-other")),
        ("cc7-own", Some("agent-A")),
        ("cc7-generic", None),
    ] {
        cc_webhook_channel(&ctx, channel_id, "org-cc7", user_id, agent_id).await;
    }

    // 同 project 两条群绑定：更新的那条属别的 Agent（排在前），匹配的排在后面
    cc_binding(
        &ctx,
        "cc7-conv-foreign",
        "cli_cc7_a",
        "tenant_cc7",
        "oc_cc7_a",
        "cc7-foreign",
        Some("proj-cc7"),
        20,
    )
    .await;
    cc_binding(
        &ctx,
        "cc7-conv-own",
        "cli_cc7_b",
        "tenant_cc7",
        "oc_cc7_b",
        "cc7-own",
        Some("proj-cc7"),
        10,
    )
    .await;

    let message = Message::new_with_context(
        "cc7-msg".to_string(),
        Some("proj-cc7".to_string()),
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "项目绑群跳过不匹配候选".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 1,
        "首条候选 Agent 不匹配时应继续找下一条，不应整层放弃降级私聊"
    );
    assert_eq!(
        result.details[0].channel_id, "cc7-own",
        "应跳过 Agent 不匹配的候选并命中第二条匹配群"
    );
}

/// T8 归属门闩不被跨渠道派生绕过：派生 project 的群渠道绑定别的 Agent → 不投
#[sqlx::test]
async fn test_deliver_message_cross_channel_fallback_never_bypasses_agent_gate(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    // 收件人故意用无任何渠道的用户：主链路降级私聊也投不出（total=0 才是真「不投」）
    let user_id = "cc8-nobody";
    cc_webhook_channel(
        &ctx,
        "cc8-foreign",
        "org-cc8",
        "cc8-owner",
        Some("agent-other"),
    )
    .await;

    // 来源群的唯一绑定：带 project P，但渠道绑的是别的 Agent
    cc_binding(
        &ctx,
        "cc8-conv-source",
        "cli_cc8_a",
        "tenant_cc8",
        "oc_cc8_source",
        "cc8-foreign",
        Some("proj-cc8"),
        10,
    )
    .await;

    let mut message = Message::new_with_context(
        "cc8-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "派生 project 但不绕门闩".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    message.po.chat_id = Some("oc_cc8_source".to_string());

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 0,
        "派生 project 的群渠道绑定别的 Agent → 不得群直发（门闩不被兜底绕过）"
    );
    assert!(result.details.is_empty());
}

/// T9 跨渠道派生歧义（两个不同 project）→ 不填 → 不落到任何群
#[sqlx::test]
async fn test_deliver_message_cross_channel_ambiguous_project_not_filled(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);
    use crate::models::file::FileMeta;
    use crate::models::message::Message;

    let user_id = "cc9-nobody";
    for (channel_id, agent_id) in [
        ("cc9-foreign", Some("agent-other")),
        ("cc9-own-a", Some("agent-A")),
        ("cc9-own-b", Some("agent-A")),
    ] {
        cc_webhook_channel(&ctx, channel_id, "org-cc9", "cc9-owner", agent_id).await;
    }

    // 来源群 oc_cc9_source 两条绑定（不同 app 过唯一索引）：各带不同 project
    cc_binding(
        &ctx,
        "cc9-conv-src-a",
        "cli_cc9_a",
        "tenant_cc9",
        "oc_cc9_source",
        "cc9-foreign",
        Some("proj-cc9-a"),
        20,
    )
    .await;
    cc_binding(
        &ctx,
        "cc9-conv-src-b",
        "cli_cc9_b",
        "tenant_cc9",
        "oc_cc9_source",
        "cc9-foreign",
        Some("proj-cc9-b"),
        10,
    )
    .await;
    // 两个候选 project 各自都绑了本 Agent 的群（若歧义被误采信，就会落到其中一个群）
    cc_binding(
        &ctx,
        "cc9-conv-target-a",
        "cli_cc9_c",
        "tenant_cc9",
        "oc_cc9_target_a",
        "cc9-own-a",
        Some("proj-cc9-a"),
        5,
    )
    .await;
    cc_binding(
        &ctx,
        "cc9-conv-target-b",
        "cli_cc9_d",
        "tenant_cc9",
        "oc_cc9_target_b",
        "cc9-own-b",
        Some("proj-cc9-b"),
        4,
    )
    .await;

    let mut message = Message::new_with_context(
        "cc9-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "派生歧义不填".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    message.po.chat_id = Some("oc_cc9_source".to_string());

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 0,
        "派生歧义（两个不同 project）不应填任何项目 → 不落到任何群"
    );
}

// ========== S5 出站定向：sender ↔ user 的 P2P 会话绑定直发 ==========

/// S5 观测桩记录的一次出站派发
#[derive(Debug, Clone, PartialEq, Eq)]
enum OutboundCall {
    /// 定向直发（群目标 / P2P 定向共用）：(channel_ids, outbound 的 chat_id)
    ToChannels {
        channel_ids: Vec<String>,
        chat_id: Option<String>,
        /// 透传给渠道 DAL 的引用回复目标快照：(external_key, thread_id, chat_id)
        reply_target: SpyReplyTarget,
    },
    /// 私聊兜底：按 user 全量渠道投放（deliver_message）
    ToUser {
        user_id: String,
        chat_id: Option<String>,
        /// 透传给渠道 DAL 的引用回复目标快照：(external_key, thread_id, chat_id)
        reply_target: SpyReplyTarget,
    },
}

/// `ReplyTarget` 的观测快照（`ReplyTarget` 本身不派生 PartialEq，用三元组比对）
type SpyReplyTarget = Option<(String, Option<String>, Option<String>)>;

/// 把 `Option<ReplyTarget>` 拍成可比对的三元组快照
fn spy_reply_target(reply_target: Option<&ReplyTarget>) -> SpyReplyTarget {
    reply_target.map(|t| {
        (
            t.external_key.clone(),
            t.thread_id.clone(),
            t.chat_id.clone(),
        )
    })
}

/// S5 观测桩：包一层真实渠道 DAL，记录 deliver_to_channels / deliver_message 的入参
///
/// 出站定向的关键断言是「outbound 副本的 chat_id 是否回写成绑定会话的 chat_id」——
/// 该副本只在调用入参里可见（库内消息不改），所以必须在这里把入参记下来。
struct SpyChannelDal {
    inner: Arc<dyn MessageChannelDal>,
    calls: Arc<std::sync::Mutex<Vec<OutboundCall>>>,
    /// 进入 p2p 定向层的次数（list_p2p_conversations_by_user 被调用一次 +1）
    p2p_queries: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl MessageChannelDal for SpyChannelDal {
    async fn create_channel(
        &self,
        ctx: RequestContext,
        channel: &crate::models::message_channel::MessageChannel,
    ) -> Result<()> {
        self.inner.create_channel(ctx, channel).await
    }

    async fn update_channel(
        &self,
        ctx: RequestContext,
        channel: &crate::models::message_channel::MessageChannel,
    ) -> Result<()> {
        self.inner.update_channel(ctx, channel).await
    }

    async fn delete_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<()> {
        self.inner.delete_channel(ctx, channel_id).await
    }

    async fn get_channel(
        &self,
        ctx: RequestContext,
        channel_id: &str,
    ) -> Result<Option<crate::models::message_channel::MessageChannel>> {
        self.inner.get_channel(ctx, channel_id).await
    }

    async fn list_user_channels(
        &self,
        ctx: RequestContext,
        user_id: &str,
        only_enabled: bool,
    ) -> Result<Vec<crate::models::message_channel::MessageChannel>> {
        self.inner
            .list_user_channels(ctx, user_id, only_enabled)
            .await
    }

    async fn query_channels(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::message_channel::MessageChannelQuery,
    ) -> Result<common::api::PagedResult<crate::models::message_channel::MessageChannel>> {
        self.inner.query_channels(ctx, query).await
    }

    async fn list_channel_conversations(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        pagination: common::api::PaginationParams,
    ) -> Result<
        common::api::PagedResult<
            crate::models::message_channel_conversation::MessageChannelConversation,
        >,
    > {
        self.inner
            .list_channel_conversations(ctx, channel_id, pagination)
            .await
    }

    async fn find_conversation_by_id(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<crate::models::message_channel_conversation::MessageChannelConversation>>
    {
        self.inner.find_conversation_by_id(ctx, id).await
    }

    async fn update_conversation_binding(
        &self,
        ctx: RequestContext,
        conversation_id: &str,
        project_id: Option<&str>,
        user_id: Option<&str>,
        display_name: Option<&str>,
    ) -> Result<()> {
        self.inner
            .update_conversation_binding(ctx, conversation_id, project_id, user_id, display_name)
            .await
    }

    async fn list_project_group_conversations(
        &self,
        ctx: RequestContext,
        project_id: &str,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>> {
        self.inner
            .list_project_group_conversations(ctx, project_id)
            .await
    }

    async fn list_conversations_by_chat_id(
        &self,
        ctx: RequestContext,
        chat_id: &str,
        channel_type: Option<common::enums::ChannelType>,
        tenant_key: Option<&str>,
        org_id: Option<&str>,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>> {
        self.inner
            .list_conversations_by_chat_id(ctx, chat_id, channel_type, tenant_key, org_id)
            .await
    }

    async fn list_p2p_conversations_by_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        org_id: Option<&str>,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>> {
        self.p2p_queries
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .list_p2p_conversations_by_user(ctx, user_id, org_id)
            .await
    }

    async fn set_channel_status(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        status: common::enums::ChannelStatus,
    ) -> Result<()> {
        self.inner.set_channel_status(ctx, channel_id, status).await
    }

    async fn test_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<()> {
        self.inner.test_channel(ctx, channel_id).await
    }

    async fn deliver_message(
        &self,
        ctx: RequestContext,
        message: &Message,
        user_id: &str,
        reply_target: Option<ReplyTarget>,
        attachments: &[crate::models::outbound_media::OutboundAttachment],
    ) -> Result<DeliveryResult> {
        self.calls.lock().unwrap().push(OutboundCall::ToUser {
            user_id: user_id.to_string(),
            chat_id: message.po.chat_id.clone(),
            reply_target: spy_reply_target(reply_target.as_ref()),
        });
        self.inner
            .deliver_message(ctx, message, user_id, reply_target, attachments)
            .await
    }

    async fn deliver_to_channels(
        &self,
        ctx: RequestContext,
        message: &Message,
        channel_ids: &[String],
        reply_target: Option<ReplyTarget>,
        attachments: &[crate::models::outbound_media::OutboundAttachment],
    ) -> Result<DeliveryResult> {
        self.calls.lock().unwrap().push(OutboundCall::ToChannels {
            channel_ids: channel_ids.to_vec(),
            chat_id: message.po.chat_id.clone(),
            reply_target: spy_reply_target(reply_target.as_ref()),
        });
        self.inner
            .deliver_to_channels(ctx, message, channel_ids, reply_target, attachments)
            .await
    }

    async fn send_receipt(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        kind: ReceiptKind,
        target: ReceiptTarget,
    ) -> Result<()> {
        self.inner.send_receipt(ctx, channel_id, kind, target).await
    }
}

/// S5 观测桩的返回值：出站调用记录（`calls`）+ p2p 定向层查询计数（`p2p_queries`）
type SpyCallLog = Arc<std::sync::Mutex<Vec<OutboundCall>>>;
type SpyP2pQueryCounter = Arc<std::sync::atomic::AtomicUsize>;

/// 初始化测试环境（渠道 DAL 换成 S5 观测桩）：返回 (domain, ctx, 出站调用记录, p2p 查询计数)
fn init_test_env_with_spy(
    pool: SqlitePool,
) -> (
    Arc<dyn MessageDomain>,
    RequestContext,
    SpyCallLog,
    SpyP2pQueryCounter,
) {
    crate::pkg::request_context_test_support::init_service_for_test();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let p2p_queries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner =
        crate::service::dal::message_channel::new(crate::service::dao::message_channel::new());
    let spy: Arc<dyn MessageChannelDal> = Arc::new(SpyChannelDal {
        inner,
        calls: calls.clone(),
        p2p_queries: p2p_queries.clone(),
    });
    let (domain, ctx) = init_test_env_with_channel_dal(pool, spy);
    (domain, ctx, calls, p2p_queries)
}

fn p2p_query_count(counter: &Arc<std::sync::atomic::AtomicUsize>) -> usize {
    counter.load(std::sync::atomic::Ordering::SeqCst)
}

fn take_calls(calls: &Arc<std::sync::Mutex<Vec<OutboundCall>>>) -> Vec<OutboundCall> {
    calls.lock().unwrap().clone()
}

/// S5 出站定向脚手架：落一条 p2p 会话绑定（chat_type = "p2p"，绑到 user）
async fn s5_p2p_binding(
    ctx: &RequestContext,
    id: &str,
    chat_id: &str,
    channel_id: &str,
    user_id: &str,
    updated_at: i64,
) {
    use crate::models::message_channel_conversation::MessageChannelConversationPo;
    use common::enums::message_channel::ChannelType;
    let binding = MessageChannelConversationPo {
        id: id.to_string(),
        channel_type: ChannelType::Lark,
        external_app_id: "cli_s5".to_string(),
        external_tenant_key: "tenant_s5".to_string(),
        external_chat_id: chat_id.to_string(),
        channel_id: channel_id.to_string(),
        project_id: None,
        chat_type: "p2p".to_string(),
        display_name: None,
        user_id: Some(user_id.to_string()),
        created_at: 1,
        updated_at,
    };
    crate::service::dao::message_channel_conversation::dao()
        .upsert(ctx.clone(), &binding)
        .await
        .unwrap();
}

/// S5 出站定向脚手架：建一个可指定 scope_project 的 Webhook 渠道
async fn s5_scoped_webhook_channel(
    ctx: &RequestContext,
    channel_id: &str,
    user_id: &str,
    agent_id: Option<&str>,
    scope_project: Option<&str>,
) {
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use common::enums::message_channel::ChannelType;
    let mut po = MessageChannelPo::new(
        channel_id.to_string(),
        "org-s5".to_string(),
        user_id.to_string(),
        agent_id.map(str::to_string),
        ChannelType::Webhook,
        channel_id.to_string(),
        Some("https://example.com/webhook".to_string()),
        None,
        None,
        ChannelConfig::default(),
        user_id.to_string(),
    );
    po.scope_project = scope_project.map(str::to_string);
    crate::service::dal::message_channel::dal()
        .create_channel(ctx.clone(), &MessageChannel::from_po(po))
        .await
        .unwrap();
}

/// T1：from_role=Agent + 该 sender 渠道下有 user 的 p2p 绑定 → 定向到该 channel/chat_id
#[sqlx::test]
async fn outbound_p2p_target_matches_sender_bound_p2p(pool: SqlitePool) {
    let (domain, ctx, calls, p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5p2p-user";
    cc_webhook_channel(&ctx, "s5p2p-own", "org-s5p2p", user_id, Some("agent-A")).await;
    cc_webhook_channel(&ctx, "s5p2p-generic", "org-s5p2p", user_id, None).await;
    s5_p2p_binding(
        &ctx,
        "s5p2p-conv",
        "oc_s5p2p_chat",
        "s5p2p-own",
        user_id,
        10,
    )
    .await;

    let message = Message::new_with_context(
        "s5p2p-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "p2p 定向直发".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1, "p2p 定向只投绑定会话的那一个渠道");
    assert_eq!(
        p2p_query_count(&p2p_queries),
        1,
        "Agent sender → 进入 p2p 定向层并查询绑定"
    );
    assert_eq!(result.details[0].channel_id, "s5p2p-own");
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1, "只应发生一次渠道派发");
    match &calls[0] {
        OutboundCall::ToChannels {
            channel_ids,
            chat_id,
            ..
        } => {
            assert_eq!(channel_ids.len(), 1);
            assert_eq!(channel_ids[0], "s5p2p-own");
            assert_eq!(
                chat_id.as_deref(),
                Some("oc_s5p2p_chat"),
                "outbound 副本 chat_id 应回写为绑定 p2p 会话的 chat_id"
            );
        }
        other => panic!("应走定向直发（deliver_to_channels），实际: {:?}", other),
    }
}

/// T2：没有 p2p 绑定 → 回落 deliver_message 原兜底（行为同今天）
#[sqlx::test]
async fn outbound_p2p_target_falls_back_when_no_binding(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5fb-user";
    cc_webhook_channel(&ctx, "s5fb-own", "org-s5fb", user_id, Some("agent-A")).await;
    cc_webhook_channel(&ctx, "s5fb-generic", "org-s5fb", user_id, None).await;

    let message = Message::new_with_context(
        "s5fb-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "无 p2p 绑定".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 2, "无绑定 → 回落 deliver_message 全渠道兜底");
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        OutboundCall::ToUser {
            user_id: called_user,
            chat_id,
            ..
        } => {
            assert_eq!(called_user, user_id);
            assert_eq!(chat_id.as_deref(), None, "兜底路径不应改写 chat_id");
        }
        other => panic!("应回落 deliver_message 兜底，实际: {:?}", other),
    }
}

/// T3：from_role=User（sender 不是 Agent）→ 不进定向层，直接走原兜底
#[sqlx::test]
async fn outbound_p2p_target_skipped_without_agent_sender(pool: SqlitePool) {
    let (domain, ctx, calls, p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5na-user";
    cc_webhook_channel(&ctx, "s5na-own", "org-s5na", user_id, Some("agent-A")).await;
    cc_webhook_channel(&ctx, "s5na-generic", "org-s5na", user_id, None).await;
    // p2p 绑定存在（渠道绑 agent-A），但消息不是 Agent 产出的 → 不得进定向层
    s5_p2p_binding(&ctx, "s5na-conv", "oc_s5na_chat", "s5na-own", user_id, 10).await;

    let message = Message::new_with_context(
        "s5na-msg".to_string(),
        None,
        None,
        user_id.to_string(),
        user_id.to_string(),
        MessageRole::User,
        MessageRole::User,
        MessageType::Text,
        "用户发的消息".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 1,
        "from_role=User → 不进定向层，回落兜底（专属渠道被 agent 门闩挡掉）"
    );
    assert_eq!(result.details[0].channel_id, "s5na-generic");
    let calls = take_calls(&calls);
    assert!(
        matches!(calls.as_slice(), [OutboundCall::ToUser { .. }]),
        "无 Agent sender 不应触发 p2p 定向: {:?}",
        calls
    );
    assert_eq!(
        p2p_query_count(&p2p_queries),
        0,
        "from_role=User → 不进 p2p 定向层（不应发起 query_p2p_by_user 查询）"
    );
}

/// T4：p2p 会话渠道绑定的是别的 Agent → 门闩跳过、回落兜底
#[sqlx::test]
async fn outbound_p2p_target_skips_other_agent_channel(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5oa-user";
    cc_webhook_channel(&ctx, "s5oa-other", "org-s5oa", user_id, Some("agent-other")).await;
    cc_webhook_channel(&ctx, "s5oa-generic", "org-s5oa", user_id, None).await;
    s5_p2p_binding(&ctx, "s5oa-conv", "oc_s5oa_chat", "s5oa-other", user_id, 10).await;

    let message = Message::new_with_context(
        "s5oa-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "不能借别人 bot".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 1,
        "别的 Agent 的 p2p 渠道不得被借用 → 回落兜底，只投通用渠道"
    );
    assert_eq!(result.details[0].channel_id, "s5oa-generic");
    let calls = take_calls(&calls);
    assert!(
        matches!(calls.as_slice(), [OutboundCall::ToUser { .. }]),
        "门闩不放行应回落 deliver_message: {:?}",
        calls
    );
}

/// T5：有群目标时不走 p2p 定向（群优先，不抢）
#[sqlx::test]
async fn outbound_p2p_target_group_target_wins(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5gw-user";
    cc_webhook_channel(&ctx, "s5gw-group-ch", "org-s5gw", user_id, Some("agent-A")).await;
    cc_webhook_channel(&ctx, "s5gw-p2p-ch", "org-s5gw", user_id, Some("agent-A")).await;
    // 来源群：本 Agent 的群渠道
    cc_binding(
        &ctx,
        "s5gw-gconv",
        "cli_s5gw",
        "tenant_s5gw",
        "oc_s5gw_group",
        "s5gw-group-ch",
        None,
        10,
    )
    .await;
    // 同用户还有一条更新的 p2p 绑定（有群目标时不得被它抢走）
    s5_p2p_binding(
        &ctx,
        "s5gw-pconv",
        "oc_s5gw_p2p",
        "s5gw-p2p-ch",
        user_id,
        99,
    )
    .await;

    let mut message = Message::new_with_context(
        "s5gw-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "群上下文优先".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    message.po.chat_id = Some("oc_s5gw_group".to_string());

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1, "有群目标时仍走群（不抢）");
    assert_eq!(result.details[0].channel_id, "s5gw-group-ch");
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        OutboundCall::ToChannels {
            channel_ids,
            chat_id,
            ..
        } => {
            assert_eq!(channel_ids.len(), 1);
            assert_eq!(channel_ids[0], "s5gw-group-ch");
            assert_eq!(
                chat_id.as_deref(),
                Some("oc_s5gw_group"),
                "群目标的 chat_id 不得被 p2p 绑定覆盖"
            );
        }
        other => panic!("应走群目标定向，实际: {:?}", other),
    }
}

/// T6：p2p 渠道 scope_project 与消息项目不匹配 → 跳过该候选，不放宽渠道放行
#[sqlx::test]
async fn outbound_p2p_target_skips_scope_project_mismatch(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5sp-user";
    s5_scoped_webhook_channel(
        &ctx,
        "s5sp-scoped",
        user_id,
        Some("agent-A"),
        Some("proj-s5sp-other"),
    )
    .await;
    s5_scoped_webhook_channel(&ctx, "s5sp-generic", user_id, None, None).await;
    s5_p2p_binding(
        &ctx,
        "s5sp-conv",
        "oc_s5sp_chat",
        "s5sp-scoped",
        user_id,
        10,
    )
    .await;

    let message = Message::new_with_context(
        "s5sp-msg".to_string(),
        Some("proj-s5sp".to_string()),
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "scope 不匹配".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 1,
        "scope_project 不匹配的 p2p 渠道不得被定向放行 → 回落兜底"
    );
    assert_eq!(result.details[0].channel_id, "s5sp-generic");
    let calls = take_calls(&calls);
    assert!(
        matches!(calls.as_slice(), [OutboundCall::ToUser { .. }]),
        "scope 不匹配不应走定向直发: {:?}",
        calls
    );
}

/// T7：有引用回复（reply_target 已解析）→ 已定落点，不走 p2p 定向
#[sqlx::test]
async fn outbound_p2p_target_skipped_when_reply_target_present(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "s5rp-user";
    cc_webhook_channel(&ctx, "s5rp-own", "org-s5rp", user_id, Some("agent-A")).await;
    s5_p2p_binding(&ctx, "s5rp-conv", "oc_s5rp_chat", "s5rp-own", user_id, 10).await;

    // 父消息带外部键 → resolve_reply_target 产出 Some
    let mut parent = Message::new_with_context(
        "s5rp-parent".to_string(),
        None,
        None,
        user_id.to_string(),
        "agent-A".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "父消息".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    parent.po.external_key = Some("lark:om_s5rp_parent".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &parent)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "s5rp-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "引用回复".to_string(),
        None,
        FileMeta::default(),
        Some("s5rp-parent".to_string()),
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.total, 1,
        "有 reply_target → 不走 p2p 定向，回落私聊兜底"
    );
    assert_eq!(result.details[0].channel_id, "s5rp-own");
    let calls = take_calls(&calls);
    assert!(
        matches!(calls.as_slice(), [OutboundCall::ToUser { .. }]),
        "有引用回复不应走 p2p 定向: {:?}",
        calls
    );
}

// ========== 引用回复目标链根兜底（resolve_reply_target） ==========

/// 引用回复链根兜底：父消息带 external_key → 仍取父（原路，不回归）
#[sqlx::test]
async fn parent_with_external_key_still_wins(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "cr-parent-wins-user";
    cc_webhook_channel(
        &ctx,
        "cr-parent-wins-own",
        "org-cr",
        user_id,
        Some("agent-A"),
    )
    .await;

    // 链根：带自己的 external_key（用于验证「取父而不是取链根」）
    let mut root = Message::new_with_context(
        "cr-pw-root".to_string(),
        None,
        None,
        user_id.to_string(),
        "agent-A".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "链根".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    root.po.external_key = Some("lark:om_cr_pw_root".to_string());
    root.po.thread_id = Some("omt_cr_pw_root".to_string());
    root.po.chat_id = Some("oc_cr_pw_root".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &root)
        .await
        .unwrap();

    // 父消息：自己也带 external_key → 应取父（即使 root_id 指向链根）
    let mut parent = Message::new_with_context(
        "cr-pw-parent".to_string(),
        None,
        None,
        user_id.to_string(),
        "agent-A".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "父消息".to_string(),
        None,
        FileMeta::default(),
        None,
        Some("cr-pw-root".to_string()),
        None,
        user_id.to_string(),
    );
    parent.po.external_key = Some("lark:om_cr_pw_parent".to_string());
    parent.po.thread_id = Some("omt_cr_pw_parent".to_string());
    parent.po.chat_id = Some("oc_cr_pw_parent".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &parent)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "cr-pw-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "引用回复".to_string(),
        None,
        FileMeta::default(),
        Some("cr-pw-parent".to_string()),
        Some("cr-pw-root".to_string()),
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1);
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        OutboundCall::ToUser { reply_target, .. } => {
            assert_eq!(
                reply_target,
                &Some((
                    "lark:om_cr_pw_parent".to_string(),
                    Some("omt_cr_pw_parent".to_string()),
                    Some("oc_cr_pw_parent".to_string()),
                )),
                "父消息有 external_key → 必须取父，不得改取链根"
            );
        }
        other => panic!("应走 ToUser（私聊兜底），实际: {:?}", other),
    }
}

/// 引用回复链根兜底：父无 external_key + root 带 external_key → 取链根三元组
#[sqlx::test]
async fn reply_target_falls_back_to_chain_root_when_parent_has_no_external_key(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "cr-fallback-user";
    cc_webhook_channel(&ctx, "cr-fallback-own", "org-cr", user_id, Some("agent-A")).await;

    // 链根：带 external_key + thread_id + chat_id
    let mut root = Message::new_with_context(
        "cr-fb-root".to_string(),
        None,
        None,
        user_id.to_string(),
        "agent-A".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "链根".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    root.po.external_key = Some("lark:om_cr_fb_root".to_string());
    root.po.thread_id = Some("omt_cr_fb_root".to_string());
    root.po.chat_id = Some("oc_cr_fb_root".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &root)
        .await
        .unwrap();

    // 父消息：站内消息（external_key 为空），但自带不同的 thread_id / chat_id
    // （用来断言拿到的是链根，而不是父的坐标）
    let mut parent = Message::new_with_context(
        "cr-fb-parent".to_string(),
        None,
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "站内派单".to_string(),
        None,
        FileMeta::default(),
        None,
        Some("cr-fb-root".to_string()),
        None,
        user_id.to_string(),
    );
    parent.po.thread_id = Some("omt_cr_fb_parent".to_string());
    parent.po.chat_id = Some("oc_cr_fb_parent".to_string());
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &parent)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "cr-fb-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "回执".to_string(),
        None,
        FileMeta::default(),
        Some("cr-fb-parent".to_string()),
        Some("cr-fb-root".to_string()),
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1);
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        OutboundCall::ToUser { reply_target, .. } => {
            assert_eq!(
                reply_target,
                &Some((
                    "lark:om_cr_fb_root".to_string(),
                    Some("omt_cr_fb_root".to_string()),
                    Some("oc_cr_fb_root".to_string()),
                )),
                "父无 external_key → 应取链根（链根 external_key + 链根 thread_id/chat_id）"
            );
        }
        other => panic!("应走 ToUser（私聊兜底），实际: {:?}", other),
    }
}

/// 引用回复链根兜底：父无键 + 链根也无键 → None（降级普通发送）
#[sqlx::test]
async fn reply_target_none_when_chain_root_also_has_no_external_key(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "cr-nokey-user";
    cc_webhook_channel(&ctx, "cr-nokey-own", "org-cr", user_id, Some("agent-A")).await;

    // 链根也无 external_key
    let root = Message::new_with_context(
        "cr-nokey-root".to_string(),
        None,
        None,
        user_id.to_string(),
        "agent-A".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        "链根（站内）".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &root)
        .await
        .unwrap();

    let parent = Message::new_with_context(
        "cr-nokey-parent".to_string(),
        None,
        None,
        "agent-A".to_string(),
        "agent-B".to_string(),
        MessageRole::Agent,
        MessageRole::Agent,
        MessageType::Text,
        "站内派单".to_string(),
        None,
        FileMeta::default(),
        None,
        Some("cr-nokey-root".to_string()),
        None,
        user_id.to_string(),
    );
    crate::service::dal::message::dal()
        .save_message(ctx.clone(), &parent)
        .await
        .unwrap();

    let message = Message::new_with_context(
        "cr-nokey-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "回执".to_string(),
        None,
        FileMeta::default(),
        Some("cr-nokey-parent".to_string()),
        Some("cr-nokey-root".to_string()),
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1);
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        OutboundCall::ToUser { reply_target, .. } => {
            assert_eq!(
                reply_target, &None,
                "父无键 + 链根也无键 → reply_target 必须为 None（降级普通发送）"
            );
        }
        other => panic!("应走 ToUser（私聊兜底），实际: {:?}", other),
    }
}

/// 引用回复链根兜底 guard：root == self / root == parent → None（不查、不自引用、不死循环）
#[sqlx::test]
async fn reply_target_none_when_root_is_self_or_parent(pool: SqlitePool) {
    use crate::models::file::FileMeta;

    // 子场景 A：message.root_id == message.id（自引用）
    {
        let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool.clone());
        let user_id = "cr-guard-self-user";
        cc_webhook_channel(
            &ctx,
            "cr-guard-self-own",
            "org-cr",
            user_id,
            Some("agent-A"),
        )
        .await;

        let parent = Message::new_with_context(
            "cr-guard-self-parent".to_string(),
            None,
            None,
            "agent-A".to_string(),
            "agent-B".to_string(),
            MessageRole::Agent,
            MessageRole::Agent,
            MessageType::Text,
            "站内派单".to_string(),
            None,
            FileMeta::default(),
            None,
            None,
            None,
            user_id.to_string(),
        );
        crate::service::dal::message::dal()
            .save_message(ctx.clone(), &parent)
            .await
            .unwrap();

        let message = Message::new_with_context(
            "cr-guard-self-msg".to_string(),
            None,
            None,
            "agent-A".to_string(),
            user_id.to_string(),
            MessageRole::Agent,
            MessageRole::User,
            MessageType::Text,
            "回执".to_string(),
            None,
            FileMeta::default(),
            Some("cr-guard-self-parent".to_string()),
            Some("cr-guard-self-msg".to_string()),
            None,
            user_id.to_string(),
        );

        let result = domain
            .delivery()
            .deliver_message(
                ctx.clone(),
                DeliverMessageCommand {
                    message: &message,
                    user_id,
                    options: DeliveryOptions::default(),
                },
            )
            .await
            .unwrap();
        assert_eq!(result.total, 1);
        let calls = take_calls(&calls);
        assert_eq!(calls.len(), 1);
        match &calls[0] {
            OutboundCall::ToUser { reply_target, .. } => {
                assert_eq!(
                    reply_target, &None,
                    "root_id == message.id（自引用）→ 必须 None"
                );
            }
            other => panic!("应走 ToUser（私聊兜底），实际: {:?}", other),
        }
    }

    // 子场景 B：parent.root_id == parent.id（root 就是刚查过的父）→ None
    {
        let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool.clone());
        let user_id = "cr-guard-parent-user";
        cc_webhook_channel(
            &ctx,
            "cr-guard-parent-own",
            "org-cr",
            user_id,
            Some("agent-A"),
        )
        .await;

        let mut parent = Message::new_with_context(
            "cr-guard-parent-parent".to_string(),
            None,
            None,
            "agent-A".to_string(),
            "agent-B".to_string(),
            MessageRole::Agent,
            MessageRole::Agent,
            MessageType::Text,
            "站内派单（root 指自己）".to_string(),
            None,
            FileMeta::default(),
            None,
            Some("cr-guard-parent-parent".to_string()),
            None,
            user_id.to_string(),
        );
        parent.po.external_key = None;
        crate::service::dal::message::dal()
            .save_message(ctx.clone(), &parent)
            .await
            .unwrap();

        let message = Message::new_with_context(
            "cr-guard-parent-msg".to_string(),
            None,
            None,
            "agent-A".to_string(),
            user_id.to_string(),
            MessageRole::Agent,
            MessageRole::User,
            MessageType::Text,
            "回执".to_string(),
            None,
            FileMeta::default(),
            Some("cr-guard-parent-parent".to_string()),
            Some("cr-guard-parent-parent".to_string()),
            None,
            user_id.to_string(),
        );

        let result = domain
            .delivery()
            .deliver_message(
                ctx.clone(),
                DeliverMessageCommand {
                    message: &message,
                    user_id,
                    options: DeliveryOptions::default(),
                },
            )
            .await
            .unwrap();
        assert_eq!(result.total, 1);
        let calls = take_calls(&calls);
        assert_eq!(calls.len(), 1);
        match &calls[0] {
            OutboundCall::ToUser { reply_target, .. } => {
                assert_eq!(
                    reply_target, &None,
                    "root_id == parent_id（刚查过的父）→ 必须 None，不得重复查同一条"
                );
            }
            other => panic!("应走 ToUser（私聊兜底），实际: {:?}", other),
        }
    }
}

/// 引用回复链根兜底：无 reply_to_id → None（既有语义）
#[sqlx::test]
async fn reply_target_none_without_reply_to(pool: SqlitePool) {
    let (domain, ctx, calls, _p2p_queries) = init_test_env_with_spy(pool);
    use crate::models::file::FileMeta;

    let user_id = "cr-noreply-user";
    cc_webhook_channel(&ctx, "cr-noreply-own", "org-cr", user_id, Some("agent-A")).await;

    let message = Message::new_with_context(
        "cr-noreply-msg".to_string(),
        None,
        None,
        "agent-A".to_string(),
        user_id.to_string(),
        MessageRole::Agent,
        MessageRole::User,
        MessageType::Text,
        "无 reply_to".to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        user_id.to_string(),
    );

    let result = domain
        .delivery()
        .deliver_message(
            ctx.clone(),
            DeliverMessageCommand {
                message: &message,
                user_id,
                options: DeliveryOptions::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.total, 1);
    let calls = take_calls(&calls);
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        OutboundCall::ToUser { reply_target, .. } => {
            assert_eq!(
                reply_target, &None,
                "无 reply_to_id → reply_target 必须为 None"
            );
        }
        other => panic!("应走 ToUser（私聊兜底），实际: {:?}", other),
    }
}
