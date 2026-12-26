//! 消息渠道 DAL 模块
//!
//! 统一整合：
//! 1. 渠道配置管理（CRUD）
//! 2. 消息分发推送（纯 match 分发到各渠道 DAO）
//!
//! 严格分层：所有 DAO 都是私有字段，不对外暴露。

use std::sync::{Arc, OnceLock};

use common::enums::{ChannelStatus, ChannelType, MessageRole};
use common::error::{Result, err};
use serde::Serialize;

use crate::enrich_ctx;
use crate::models::message::Message;
use crate::models::message_channel::{MessageChannel, ReceiptMode};
use crate::models::message_channel_conversation::MessageChannelConversation;
use crate::pkg::RequestContext;
use crate::service::dao::a2a_callback::A2aCallbackDao;
use crate::service::dao::email::EmailDao;
use crate::service::dao::email::smtp::{EmailSmtpCredentials, resolve_email_credentials};
use crate::service::dao::lark::{LarkAppCredentials, LarkDao, LarkReply, resolve_lark_credentials};
use crate::service::dao::message::MessageDao;
use crate::service::dao::message_channel::{MessageChannelDao, MessageChannelQuery};
use crate::service::dao::message_channel_conversation::MessageChannelConversationDao;
use crate::service::dao::project::ProjectDao;
use crate::service::dao::slack::SlackDao;
use crate::service::dao::user_credential::UserCredentialDao;
use crate::service::dao::webhook::WebhookDao;
use crate::service::dao::wechat::WechatDao;
use crate::service::dao::wechat::ilink::{IlinkChannelCredentials, resolve_ilink_credentials};

// ==================== 单例管理 ====================

static MESSAGE_CHANNEL_DAL: OnceLock<Arc<dyn MessageChannelDal>> = OnceLock::new();

/// 获取 MessageChannel DAL 单例
pub fn dal() -> Arc<dyn MessageChannelDal> {
    MESSAGE_CHANNEL_DAL.get().cloned().unwrap()
}

/// 初始化 MessageChannel DAL
pub fn init() {
    use crate::service::dao::message_channel;

    let _ = MESSAGE_CHANNEL_DAL.set(new(message_channel::dao()));
}

/// 创建 MessageChannel DAL（返回 trait 对象，用于测试）
pub fn new(
    message_channel_dao: Arc<dyn MessageChannelDao + Send + Sync>,
) -> Arc<dyn MessageChannelDal> {
    use crate::service::dao::{
        a2a_callback, email, lark, message as message_dao_mod, project as project_dao_mod, slack,
        webhook, wechat,
    };

    Arc::new(MessageChannelDalImpl {
        message_channel_dao,
        lark_dao: lark::dao(),
        wechat_dao: wechat::dao(),
        slack_dao: slack::dao(),
        email_dao: email::dao(),
        webhook_dao: webhook::dao(),
        a2a_callback_dao: a2a_callback::dao(),
        credential_dao: crate::service::dao::user_credential::dao(),
        project_dao: project_dao_mod::dao(),
        message_dao: message_dao_mod::dao(),
        // 会话绑定 DAO 无状态、按调用方 ctx 的 pool 执行；用 new() 免去全局 init，
        // 测试注入 ctx 即天然隔离
        conversation_dao: crate::service::dao::message_channel_conversation::new(),
    })
}

// ==================== DAL 接口 ====================

use crate::models::outbound_media::OutboundAttachment;

/// 消息渠道 DAL 接口
#[async_trait::async_trait]
pub trait MessageChannelDal: Send + Sync {
    // ---------- 配置管理 ----------

    /// 创建渠道
    async fn create_channel(&self, ctx: RequestContext, channel: &MessageChannel) -> Result<()>;

    /// 更新渠道
    async fn update_channel(&self, ctx: RequestContext, channel: &MessageChannel) -> Result<()>;

    /// 删除渠道（软删除）
    async fn delete_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<()>;

    /// 获取单个渠道
    async fn get_channel(
        &self,
        ctx: RequestContext,
        channel_id: &str,
    ) -> Result<Option<MessageChannel>>;

    /// 列出用户的所有渠道
    async fn list_user_channels(
        &self,
        ctx: RequestContext,
        user_id: &str,
        only_enabled: bool,
    ) -> Result<Vec<MessageChannel>>;

    /// 通用查询渠道
    async fn query_channels(
        &self,
        ctx: RequestContext,
        query: MessageChannelQuery,
    ) -> Result<common::api::PagedResult<MessageChannel>>;

    /// 分页查询渠道绑定的外部会话（按绑定时间倒序）
    async fn list_channel_conversations(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        pagination: common::api::PaginationParams,
    ) -> Result<common::api::PagedResult<MessageChannelConversation>>;

    /// 按 ID 查询单条会话（hander 归属校验用，避免分页遍历上限）
    async fn find_conversation_by_id(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<crate::models::message_channel_conversation::MessageChannelConversation>>;

    /// 更新会话绑定（项目归属 / 用户归属 / 群备注）；归属校验由调用方 handler 保证
    async fn update_conversation_binding(
        &self,
        ctx: RequestContext,
        conversation_id: &str,
        project_id: Option<&str>,
        user_id: Option<&str>,
        display_name: Option<&str>,
    ) -> Result<()>;

    /// 按项目反查已绑定的群会话（出站投影定位目标群）
    async fn list_project_group_conversations(
        &self,
        ctx: RequestContext,
        project_id: &str,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>>;

    /// 按外部会话键反查所有绑定渠道（来源群出站定位本 Agent 的 bot 渠道 / 跨渠道项目派生）
    ///
    /// 维度参数与 DAO `query_by_chat_id` 同口径：`channel_type` / `tenant_key` /
    /// `org_id` 均可选（`None` = 不过滤该维度）；DAO 内 JOIN 渠道表恒滤
    /// `status = Active`。
    async fn list_conversations_by_chat_id(
        &self,
        ctx: RequestContext,
        chat_id: &str,
        channel_type: Option<ChannelType>,
        tenant_key: Option<&str>,
        org_id: Option<&str>,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>>;

    /// 按绑定用户反查其 p2p 会话绑定（出站定向：sender ↔ user 私聊直发）
    ///
    /// 与 `list_conversations_by_chat_id` 同口径：DAO 内 JOIN 渠道表恒滤
    /// `status = Active`；只取 `chat_type = 'p2p'` 的会话行。`org_id` 可选
    /// （`None` = 不过滤该维度）。按 `updated_at DESC, id DESC` 排序。
    async fn list_p2p_conversations_by_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        org_id: Option<&str>,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>>;

    /// 设置渠道状态
    async fn set_channel_status(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        status: ChannelStatus,
    ) -> Result<()>;

    /// 测试渠道连接
    async fn test_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<()>;

    // ---------- 消息分发 ----------

    /// 分发消息到用户所有可用渠道
    ///
    /// # 参数
    /// - `ctx`: 请求上下文
    /// - `message`: 消息实体
    /// - `user_id`: 用户 ID
    /// - `reply_target`: 引用回复目标（Domain 层反查父消息得出）；`None` 时各渠道
    ///   按普通发送处理
    ///
    /// # 返回
    /// 分发结果详情，包含各渠道的推送状态
    async fn deliver_message(
        &self,
        ctx: RequestContext,
        message: &Message,
        user_id: &str,
        reply_target: Option<ReplyTarget>,
        attachments: &[OutboundAttachment],
    ) -> Result<DeliveryResult>;

    /// 投递到指定的一组渠道（项目群投影专用）
    ///
    /// 与 [`Self::deliver_message`] 的区别：不走「按 user_id 全量查渠道 + 双维过滤」，
    /// 而是直接用调用方传入、已按项目/发送方筛选好的渠道 ID 列表逐个推送。用于
    /// Agent↔Agent 站内消息向项目群的只读投影——这类消息收件人是 Agent 而非 user，
    /// 无法走通知人的 user_id 路径。空列表直接返回空结果，不推 SSE。
    async fn deliver_to_channels(
        &self,
        ctx: RequestContext,
        message: &Message,
        channel_ids: &[String],
        reply_target: Option<ReplyTarget>,
        attachments: &[OutboundAttachment],
    ) -> Result<DeliveryResult>;

    /// 发送入站回执（一次性副作用，不落库、不进消息链、不推 SSE）
    ///
    /// 渠道表达由各 DAO 决定：飞书加表情、微信发 typing；其他渠道 no-op。
    /// `receipt_mode` 与表情轮换在 DAL 内按渠道配置统一处理。
    async fn send_receipt(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        kind: ReceiptKind,
        target: ReceiptTarget,
    ) -> Result<()>;
}

// ==================== DAL 实现 ====================

/// 消息渠道 DAL 实现
struct MessageChannelDalImpl {
    /// 渠道配置 DAO（私有）
    message_channel_dao: Arc<dyn MessageChannelDao + Send + Sync>,

    /// 各渠道推送 DAO（私有，不对外暴露）
    lark_dao: Arc<dyn LarkDao + Send + Sync>,
    wechat_dao: Arc<dyn WechatDao + Send + Sync>,
    slack_dao: Arc<dyn SlackDao + Send + Sync>,
    email_dao: Arc<dyn EmailDao + Send + Sync>,
    webhook_dao: Arc<dyn WebhookDao + Send + Sync>,
    a2a_callback_dao: Arc<dyn A2aCallbackDao + Send + Sync>,

    /// 用户凭证 DAO（飞书凭证引用解析：渠道仅存 credential_id，凭证行在 user_credentials 表）
    credential_dao: Arc<dyn UserCredentialDao + Send + Sync>,

    /// A2A callback 业务组装数据源：项目状态 + 消息历史（快照载荷要求全量）
    project_dao: Arc<dyn ProjectDao + Send + Sync>,
    message_dao: Arc<dyn MessageDao + Send + Sync>,

    /// 外部会话绑定 DAO（渠道 → 会话列表展示）
    conversation_dao: Arc<dyn MessageChannelConversationDao + Send + Sync>,
}

#[async_trait::async_trait]
impl MessageChannelDal for MessageChannelDalImpl {
    // ---------- 配置管理 ----------

    async fn create_channel(&self, ctx: RequestContext, channel: &MessageChannel) -> Result<()> {
        self.message_channel_dao.insert(ctx, &channel.po).await
    }

    async fn update_channel(&self, ctx: RequestContext, channel: &MessageChannel) -> Result<()> {
        self.message_channel_dao.update(ctx, &channel.po).await
    }

    async fn delete_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<()> {
        self.message_channel_dao.delete(ctx, channel_id).await
    }

    async fn get_channel(
        &self,
        ctx: RequestContext,
        channel_id: &str,
    ) -> Result<Option<MessageChannel>> {
        let po = self.message_channel_dao.find_by_id(ctx, channel_id).await?;
        Ok(po.map(MessageChannel::from_po))
    }

    async fn list_user_channels(
        &self,
        ctx: RequestContext,
        user_id: &str,
        only_enabled: bool,
    ) -> Result<Vec<MessageChannel>> {
        let pos = self
            .message_channel_dao
            .list_by_user_id(ctx, user_id, only_enabled)
            .await?;
        Ok(pos.into_iter().map(MessageChannel::from_po).collect())
    }

    async fn query_channels(
        &self,
        ctx: RequestContext,
        query: MessageChannelQuery,
    ) -> Result<common::api::PagedResult<MessageChannel>> {
        let page = self.message_channel_dao.query(ctx, query).await?;
        Ok(page.map(MessageChannel::from_po))
    }

    async fn list_channel_conversations(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        pagination: common::api::PaginationParams,
    ) -> Result<common::api::PagedResult<MessageChannelConversation>> {
        // 单页上限 100，避免前端一次拉爆；默认 20
        let limit = pagination.limit.unwrap_or(20).clamp(1, 100);
        let offset = pagination.offset.unwrap_or(0);
        let items = self
            .conversation_dao
            .query_by_channel(ctx.clone(), channel_id, limit, offset)
            .await?;
        let total = self
            .conversation_dao
            .count_by_channel(ctx, channel_id)
            .await?;
        Ok(common::api::PagedResult {
            items: items
                .into_iter()
                .map(MessageChannelConversation::from_po)
                .collect(),
            total,
        })
    }

    async fn find_conversation_by_id(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<crate::models::message_channel_conversation::MessageChannelConversation>>
    {
        Ok(self
            .conversation_dao
            .find_by_id(ctx, id)
            .await?
            .map(crate::models::message_channel_conversation::MessageChannelConversation::from_po))
    }

    async fn update_conversation_binding(
        &self,
        ctx: RequestContext,
        conversation_id: &str,
        project_id: Option<&str>,
        user_id: Option<&str>,
        display_name: Option<&str>,
    ) -> Result<()> {
        // project_id / user_id: Some = 绑定 / None = 不动（解绑由调用方传 Some("") 归一化）；
        // display_name: Some = 写入（含空串清空）/ None = 不动。
        if let Some(pid) = project_id {
            self.conversation_dao
                .set_project(ctx.clone(), conversation_id, Some(pid))
                .await?;
        }
        if let Some(uid) = user_id {
            self.conversation_dao
                .set_user(ctx.clone(), conversation_id, Some(uid))
                .await?;
        }
        if let Some(name) = display_name {
            self.conversation_dao
                .set_display_name(ctx.clone(), conversation_id, name)
                .await?;
        }
        Ok(())
    }

    async fn list_project_group_conversations(
        &self,
        ctx: RequestContext,
        project_id: &str,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>> {
        let pos = self
            .conversation_dao
            .query_by_project(ctx, project_id)
            .await?;
        Ok(pos
            .into_iter()
            .map(crate::models::message_channel_conversation::MessageChannelConversation::from_po)
            .collect())
    }

    async fn list_conversations_by_chat_id(
        &self,
        ctx: RequestContext,
        chat_id: &str,
        channel_type: Option<ChannelType>,
        tenant_key: Option<&str>,
        org_id: Option<&str>,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>> {
        let pos = self
            .conversation_dao
            .query_by_chat_id(ctx, chat_id, channel_type, tenant_key, org_id)
            .await?;
        Ok(pos
            .into_iter()
            .map(crate::models::message_channel_conversation::MessageChannelConversation::from_po)
            .collect())
    }

    async fn list_p2p_conversations_by_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        org_id: Option<&str>,
    ) -> Result<Vec<crate::models::message_channel_conversation::MessageChannelConversation>> {
        let pos = self
            .conversation_dao
            .query_p2p_by_user(ctx, user_id, org_id)
            .await?;
        Ok(pos
            .into_iter()
            .map(crate::models::message_channel_conversation::MessageChannelConversation::from_po)
            .collect())
    }

    async fn set_channel_status(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        status: ChannelStatus,
    ) -> Result<()> {
        self.message_channel_dao
            .set_status(ctx, channel_id, status)
            .await
    }

    async fn test_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<()> {
        let channel = self
            .get_channel(ctx.clone(), channel_id)
            .await?
            .ok_or_else(|| err!(ResourceNotFound, "渠道不存在: {}", channel_id))?;

        // 🎯 核心：纯 match 分发！无 trait！无工厂！
        match channel.channel_type() {
            ChannelType::Lark => {
                let credentials = self
                    .resolve_lark_credentials(ctx.clone(), &channel)
                    .await
                    .map_err(|e| err!(ChannelPushFailed, "push failed: {e}"))?;
                self.lark_dao.test_connection(ctx, &credentials).await
            }
            ChannelType::Wechat => {
                let credentials = self
                    .resolve_wechat_credentials(ctx.clone(), &channel)
                    .await
                    .map_err(|e| err!(ChannelPushFailed, "push failed: {e}"))?;
                self.wechat_dao.test_connection(ctx, &credentials).await
            }
            ChannelType::Slack => self.slack_dao.test_connection(ctx, &channel).await,
            ChannelType::Email => {
                let credentials = self
                    .resolve_email_credentials(ctx.clone(), &channel)
                    .await
                    .map_err(|e| err!(ChannelPushFailed, "push failed: {e}"))?;
                self.email_dao
                    .test_connection(ctx, &channel, &credentials)
                    .await
            }
            ChannelType::Webhook => self.webhook_dao.test_connection(ctx, &channel).await,
            ChannelType::A2aCallback => {
                // 探活走与正式推送相同的组装链路（空触发消息，项目取自渠道 scope）
                let message = crate::models::message::Message::from_po(
                    crate::models::message::MessagePo::default(),
                );
                let task = self.build_a2a_task(ctx.clone(), &message, &channel).await?;
                let webhook_url = a2a_callback_webhook_url(&channel)?;
                self.a2a_callback_dao
                    .push_task(ctx, webhook_url, &task)
                    .await
            }
        }
        .map_err(|e| err!(ChannelPushFailed, "push failed: {e}"))
    }

    // ---------- 消息分发 ----------

    async fn deliver_message(
        &self,
        ctx: RequestContext,
        message: &Message,
        user_id: &str,
        reply_target: Option<ReplyTarget>,
        attachments: &[OutboundAttachment],
    ) -> Result<DeliveryResult> {
        let ctx = enrich_ctx!(&ctx, message);
        // 1. 查询用户的所有活跃渠道
        let channels = self
            .message_channel_dao
            .list_by_user_id(ctx.clone(), user_id, true)
            .await?;

        if channels.is_empty() {
            return Ok(DeliveryResult::empty());
        }

        // 2. 渠道放行过滤（两个维度 AND 叠加，单闭包完成）：
        //    2.1 项目范围 scope_project（原有逻辑，不变）：
        //        - NULL：全局渠道，接收所有消息
        //        - 非空：项目级渠道，仅接收该项目的消息
        //    2.2 Agent 绑定（出站按渠道绑定过滤，口径=v2 方案 artifact 01a0c19c）：
        //        - agent_id 为 NULL：用户通用渠道，恒放行——所有发给用户的消息
        //          （含全部 Agent 消息）照常广播，行为与改造前完全一致（不变量 I1/I2）
        //        - agent_id 绑定 Agent X：专属渠道仅放行「发送方==X」的消息，其他消息
        //          一律跳过（不变量 I3，对绑定渠道的单侧收窄，Agent 出站行为零变化）。
        //          from_role 非 Agent（User 通知类/System，from_agent=None）不进专属渠道
        //          （D2：默认严格排除；如需放开仅调整本分支，不引入新链路/配置项，不变量 I4。
        //          已知代价 R3：用户仅建专属渠道、无通用渠道的极端场景下通知类漏达，
        //          该类通知仅经通用渠道与网页 SSE 触达，交付已如实披露）。
        let from_agent =
            (message.po.from_role == MessageRole::Agent).then(|| message.po.from_id.clone());
        let project_id = message.po.project_id.as_deref();
        let filtered_channels: Vec<_> = channels
            .into_iter()
            .filter(|po| {
                let scope_ok = match &po.scope_project {
                    Some(scope_proj) => project_id == Some(scope_proj.as_str()),
                    None => true,
                };
                let agent_ok = match &po.agent_id {
                    Some(bound_agent) => from_agent.as_deref() == Some(bound_agent.as_str()),
                    None => true,
                };
                scope_ok && agent_ok
            })
            .collect();

        // 3. 逐个渠道推送
        self.push_channel_pos(
            &ctx,
            message,
            filtered_channels,
            reply_target.as_ref(),
            attachments,
        )
        .await
    }

    async fn deliver_to_channels(
        &self,
        ctx: RequestContext,
        message: &Message,
        channel_ids: &[String],
        reply_target: Option<ReplyTarget>,
        attachments: &[OutboundAttachment],
    ) -> Result<DeliveryResult> {
        if channel_ids.is_empty() {
            return Ok(DeliveryResult::empty());
        }
        let ctx = enrich_ctx!(&ctx, message);
        let mut channels = Vec::with_capacity(channel_ids.len());
        for id in channel_ids {
            if let Some(po) = self.message_channel_dao.find_by_id(ctx.clone(), id).await? {
                // 只投活跃渠道；停用/删除的渠道跳过（与 deliver_message 的 only_enabled 一致）
                if po.status == ChannelStatus::Active {
                    channels.push(po);
                }
            }
        }
        self.push_channel_pos(&ctx, message, channels, reply_target.as_ref(), attachments)
            .await
    }

    async fn send_receipt(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        kind: ReceiptKind,
        target: ReceiptTarget,
    ) -> Result<()> {
        let Some(channel) = self.get_channel(ctx.clone(), channel_id).await? else {
            return Ok(());
        };
        let config = channel.config();

        // 「看到了但不处理」两类受渠道策略控制；Processing 是「已接下」的强语义，渠道支持即发送
        if kind != ReceiptKind::Processing && config.receipt_mode() == ReceiptMode::Off {
            return Ok(());
        }

        match channel.channel_type() {
            ChannelType::Lark => {
                let emojis = match kind {
                    ReceiptKind::Seen => config.skipped_receipt_emojis(),
                    ReceiptKind::Undetermined => config.undetermined_receipt_emojis(),
                    ReceiptKind::Processing => config.processing_receipt_emojis(),
                };
                let Some(emoji) = pick_receipt_emoji(&emojis, &target.external_key) else {
                    return Ok(());
                };
                let message_id = target
                    .external_key
                    .strip_prefix("lark:")
                    .unwrap_or(&target.external_key)
                    .trim();
                if message_id.is_empty() {
                    return Ok(());
                }
                let credentials = self.resolve_lark_credentials(ctx.clone(), &channel).await?;
                self.lark_dao
                    .add_reaction(ctx, &credentials, message_id, &emoji)
                    .await
            }
            ChannelType::Wechat => {
                // 微信只有「确定处理」这一种回执；用户明确要求一次性 typing，不做刷新/停止
                if kind != ReceiptKind::Processing || !config.wechat_typing_enabled() {
                    return Ok(());
                }
                let credentials = self
                    .resolve_wechat_credentials(ctx.clone(), &channel)
                    .await?;
                self.wechat_dao
                    .send_typing(ctx, &channel, &credentials)
                    .await
            }
            // 其他渠道暂不支持轻量回执：静默 no-op，不影响主链路
            _ => Ok(()),
        }
    }
}

// ==================== 私有内部方法 ====================

impl MessageChannelDalImpl {
    /// 对给定的渠道 PO 列表逐个推送并回写推送状态（deliver_message / deliver_to_channels 共用）
    async fn push_channel_pos(
        &self,
        ctx: &RequestContext,
        message: &Message,
        channels: Vec<crate::models::message_channel::MessageChannelPo>,
        reply_target: Option<&ReplyTarget>,
        attachments: &[OutboundAttachment],
    ) -> Result<DeliveryResult> {
        if channels.is_empty() {
            return Ok(DeliveryResult::empty());
        }
        let mut details = Vec::with_capacity(channels.len());
        for po in channels {
            let channel = MessageChannel::from_po(po);
            let result = self
                .push_to_channel(ctx.clone(), message, &channel, reply_target, attachments)
                .await;
            let _ = self
                .update_channel_push_status(ctx.clone(), &channel, &result)
                .await;
            details.push(ChannelDeliveryDetail {
                channel_id: channel.id().to_string(),
                channel_type: channel.channel_type(),
                channel_name: channel.po.channel_name.clone(),
                success: result.is_ok(),
                error: result.err().map(|e| e.to_string()),
            });
        }
        Ok(DeliveryResult::from_details(details))
    }

    /// 解析渠道引用的飞书应用凭证（凭证行主键查询，轻量直查）
    ///
    /// 渠道 `lark_credential_id` → `UserCredentialDao::find_by_id` 凭证行 →
    /// 纯函数校验 kind + 解密 secret；凭证缺失返回引导性错误。
    async fn resolve_lark_credentials(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
    ) -> Result<LarkAppCredentials> {
        let credential_id = channel
            .config()
            .lark_credential_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "飞书渠道缺少凭证引用 lark_credential_id channel_id={}，请先在飞书集成中绑定应用",
                    channel.po.id
                )
            })?;
        let credential = self
            .credential_dao
            .find_by_id(ctx, credential_id)
            .await?
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "飞书渠道引用的凭证不存在 channel_id={} credential_id={}，请在飞书集成中重新绑定",
                    channel.po.id,
                    credential_id
                )
            })?;
        resolve_lark_credentials(&credential, channel)
    }

    /// 解析渠道引用的微信 iLink 凭证（凭证行主键查询，轻量直查）
    ///
    /// 渠道 `wechat_credential_id` → `UserCredentialDao::find_by_id` 凭证行 →
    /// 纯函数校验 kind + 解密 bot_token；凭证缺失返回引导性错误。
    async fn resolve_wechat_credentials(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
    ) -> Result<IlinkChannelCredentials> {
        let credential_id = channel
            .config()
            .wechat_credential_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "微信渠道缺少凭证引用 wechat_credential_id channel_id={}，请先在凭据页完成扫码授权并绑定",
                    channel.po.id
                )
            })?;
        let credential = self
            .credential_dao
            .find_by_id(ctx, credential_id)
            .await?
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "微信渠道引用的凭证不存在 channel_id={} credential_id={}，请重新扫码授权",
                    channel.po.id,
                    credential_id
                )
            })?;
        resolve_ilink_credentials(&credential, channel)
    }

    /// 解析渠道引用的邮箱机器人凭证（凭证行主键查询，轻量直查）
    ///
    /// 渠道 `email_credential_id` → `UserCredentialDao::find_by_id` 凭证行 →
    /// 纯函数校验 kind + 解密授权码；凭证缺失返回引导性错误。
    async fn resolve_email_credentials(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
    ) -> Result<EmailSmtpCredentials> {
        let credential_id = channel
            .config()
            .email_credential_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "邮件渠道缺少凭证引用 email_credential_id channel_id={}，请先在身份凭证页添加邮箱机器人凭证并绑定",
                    channel.po.id
                )
            })?;
        let credential = self
            .credential_dao
            .find_by_id(ctx, credential_id)
            .await?
            .ok_or_else(|| {
                err!(
                    InvalidRequest,
                    "邮件渠道引用的凭证不存在 channel_id={} credential_id={}，请重新绑定邮箱机器人凭证",
                    channel.po.id,
                    credential_id
                )
            })?;
        resolve_email_credentials(&credential, channel)
    }

    /// 🎯 核心分发逻辑（内部私有，不对外暴露）
    ///
    /// 纯 match 分发到各渠道 DAO，无 trait，无工厂，无注册表。
    /// 新增渠道只需要：
    /// 1. 创建新的 DAO 文件
    /// 2. 在 MessageChannelDalImpl 结构体中添加字段
    /// 3. 在这个 match 中加一行
    ///
    /// 漏加了？编译直接报错！✅
    async fn push_to_channel(
        &self,
        ctx: RequestContext,
        message: &Message,
        channel: &MessageChannel,
        reply_target: Option<&ReplyTarget>,
        attachments: &[OutboundAttachment],
    ) -> std::result::Result<(), common::error::Error> {
        match channel.channel_type() {
            ChannelType::Lark => {
                // 凭证解析在 DAL 层完成（按凭证 ID 查 user_credentials 行），
                // DAO 只接收已解析凭证执行出站调用
                let credentials = self.resolve_lark_credentials(ctx.clone(), channel).await?;
                // 渠道无关的回复目标 → 飞书原生回复参数；解析失败（无目标/前缀不符）
                // 返回 None，DAO 退回普通发送端点（静默降级，不影响投递）
                let lark_reply = resolve_lark_reply(reply_target);
                match self
                    .lark_dao
                    .push(
                        ctx.clone(),
                        message,
                        channel,
                        &credentials,
                        lark_reply.as_ref(),
                        attachments,
                    )
                    .await
                {
                    // 推送成功：回写外部键映射（"lark:om_xxx"），供入站回复
                    // 按平台 parent_id/root_id 反查父消息、贯通消息链。
                    // 回写失败仅告警不阻断（下次推送重试，链路可容忍缺失）。
                    Ok(Some(lark_message_id)) => {
                        let external_key = format!("lark:{}", lark_message_id);
                        if let Err(e) = self
                            .message_dao
                            .set_external_key(ctx.clone(), &message.po.id, &external_key)
                            .await
                        {
                            log_warn!(
                                &ctx,
                                "message_channel_push",
                                "外部键回写失败（忽略）: message_id={} key={} err={}",
                                message.po.id,
                                external_key,
                                e
                            );
                        }
                        Ok(())
                    }
                    other => other.map(|_| ()),
                }
            }
            ChannelType::Wechat => {
                // 凭证解析在 DAL 层完成（同飞书引用模式），DAO 只接收已解析凭证
                let credentials = self
                    .resolve_wechat_credentials(ctx.clone(), channel)
                    .await?;
                match self
                    .wechat_dao
                    .push(ctx.clone(), message, channel, &credentials, attachments)
                    .await
                {
                    // 推送成功：回写外部键映射（"wechat:{message_id}"），口径与飞书一致。
                    // 语义边界：iLink 没有 `parent_id`/`root_id` 字段，此处承载的是
                    // 「渠道消息平台 ID 存档」这一扩展语义，**不承担反查父消息**职责
                    // （见 `AdaptedMessage.external_key` 的字段文档）。
                    // 回写失败仅告警不阻断（下次推送重试，链路可容忍缺失）。
                    Ok(Some(server_message_id)) => {
                        let external_key = format!("wechat:{}", server_message_id);
                        if let Err(e) = self
                            .message_dao
                            .set_external_key(ctx.clone(), &message.po.id, &external_key)
                            .await
                        {
                            log_warn!(
                                &ctx,
                                "message_channel_push",
                                "外部键回写失败（忽略）: message_id={} key={} err={}",
                                message.po.id,
                                external_key,
                                e
                            );
                        }
                        Ok(())
                    }
                    other => other.map(|_| ()),
                }
            }
            ChannelType::Slack => self.slack_dao.push(ctx, message, channel).await,
            ChannelType::Email => {
                // 凭证解析在 DAL 层完成（同飞书/微信引用模式），DAO 只接收已解析凭证
                let credentials = self.resolve_email_credentials(ctx.clone(), channel).await?;
                self.email_dao
                    .push(ctx, message, channel, &credentials)
                    .await
            }
            ChannelType::Webhook => self.webhook_dao.push(ctx, message, channel).await,
            ChannelType::A2aCallback => {
                // A2A 协议要求 webhook 载荷为全量任务快照（状态 + 消息历史），
                // 业务组装在 DAL 层完成，DAO 只做纯 HTTP 出站
                let task = self.build_a2a_task(ctx.clone(), message, channel).await?;
                let webhook_url = a2a_callback_webhook_url(channel)?;
                self.a2a_callback_dao
                    .push_task(ctx, webhook_url, &task)
                    .await
            }
        }
    }

    /// 组装 A2A 协议要求的全量任务快照（项目状态 + 消息历史）
    ///
    /// A2A PushNotifications 回调载荷语义：客户端据此同步任务进度，
    /// 因此每次推送都带全量而非增量。
    async fn build_a2a_task(
        &self,
        ctx: RequestContext,
        message: &Message,
        channel: &MessageChannel,
    ) -> Result<common::api::a2a::A2aTask> {
        let project_id = channel
            .po
            .scope_project
            .as_deref()
            .or(message.po.project_id.as_deref())
            .ok_or_else(|| err!(InvalidRequest, "A2A callback 渠道缺少 scope_project"))?;

        let project_po = self
            .project_dao
            .find_by_id(ctx.clone(), project_id)
            .await?
            .ok_or_else(|| err!(ResourceNotFound, "项目不存在: {}", project_id))?;

        let message_pos = self
            .message_dao
            .list_by_project_id(ctx, project_id, None)
            .await?;

        let context_id = crate::models::events::extract_a2a_context_id(&project_po.get_tags());
        let a2a_history = message_pos
            .into_iter()
            .map(|po| {
                let role = match po.from_role {
                    common::enums::MessageRole::User => common::api::a2a::A2aMessageRole::User,
                    common::enums::MessageRole::Agent | common::enums::MessageRole::System => {
                        common::api::a2a::A2aMessageRole::Agent
                    }
                };
                common::api::a2a::A2aMessage {
                    message_id: po.id.clone(),
                    role,
                    parts: vec![common::api::a2a::A2aPart::text(po.content.clone())],
                    context_id: context_id.clone(),
                    task_id: Some(project_id.to_string()),
                    metadata: None,
                    extensions: vec![],
                    reference_task_ids: vec![],
                }
            })
            .collect::<Vec<_>>();

        Ok(common::api::a2a::A2aTask {
            id: project_id.to_string(),
            context_id,
            status: common::api::a2a::A2aTaskStatus {
                state: map_project_status_to_a2a(project_po.status),
                timestamp: Some(
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                ),
                message: None,
            },
            artifacts: vec![],
            history: a2a_history,
            metadata: None,
        })
    }

    /// 更新渠道推送状态（内部私有）
    async fn update_channel_push_status(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
        result: &std::result::Result<(), common::error::Error>,
    ) -> Result<()> {
        match result {
            Ok(_) => {
                self.message_channel_dao
                    .mark_push_success(ctx.clone(), channel.id())
                    .await
            }
            Err(e) => {
                let err_msg = e.to_string();
                self.message_channel_dao
                    .mark_push_failed(ctx.clone(), channel.id(), &err_msg)
                    .await
            }
        }
    }
}

/// 出站引用回复目标（渠道无关）
///
/// 由 Domain 层按出站消息的 `reply_to_id` 反查父消息得出，透传给渠道 DAL。
/// DAL 各渠道分支按自身语义解释：飞书剥离 `lark:` 前缀得到 `om_xxx` 并据此走
/// 回复端点；其它渠道忽略。
#[derive(Debug, Clone)]
pub struct ReplyTarget {
    /// 父消息在外部渠道的键（形如 `lark:om_xxx`）
    pub external_key: String,
    /// 父消息所属话题 ID（`omt_` 前缀）；`None` 表示非话题消息
    pub thread_id: Option<String>,
    /// 父消息所属会话 ID（飞书 `oc_xxx`；私聊 / 群聊均有）
    pub chat_id: Option<String>,
}

/// 入站回执语义（渠道无关）
///
/// 回执是消息处理的**一次性副作用**，不落 `messages` 表、不进消息链、不推 SSE：
/// - `Processing`：已接下并开始处理（飞书表情 / 微信 typing）
/// - `Seen`：看到了，明确判定不需要回复（仅飞书表情）
/// - `Undetermined`：看到了，但判定失败、默认不处理（仅飞书表情，传达疑惑）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptKind {
    /// 看到了但不处理
    Seen,
    /// 确认处理中
    Processing,
    /// 无法判定、默认不处理
    Undetermined,
}

/// 入站回执目标（渠道无关）
#[derive(Debug, Clone)]
pub struct ReceiptTarget {
    /// 平台侧消息键（如 `lark:om_xxx`），渠道实现自行取用
    pub external_key: String,
}

/// 把渠道无关的回复目标解析为飞书原生回复参数（纯函数，便于单测）
///
/// - 校验 `external_key` 渠道前缀为 `lark:` 并剥离出飞书 `om_xxx` message_id；
/// - `thread_id` 存在 → 以话题形式回复（`reply_in_thread = true`）。
///
/// 返回 `None` 时调用方降级为普通发送（无目标 / 前缀不符 / 键为空）。
fn resolve_lark_reply(target: Option<&ReplyTarget>) -> Option<LarkReply> {
    let target = target?;
    let message_id = target.external_key.strip_prefix("lark:")?;
    if message_id.is_empty() {
        return None;
    }
    Some(LarkReply {
        message_id: message_id.to_string(),
        in_thread: target.thread_id.is_some(),
        chat_id: target.chat_id.clone(),
    })
}

/// 按消息键确定性轮换回执表情（纯函数，便于单测）
///
/// 用 FNV-1a 而非进程内计数器：同一条消息重复投递 / 多实例部署都命中同一个表情，
/// 不会出现「同一条消息一会 👍 一会 👋」。空列表返回 `None`（= 关闭该类回执）。
fn pick_receipt_emoji(emojis: &[String], key: &str) -> Option<String> {
    if emojis.is_empty() {
        return None;
    }
    let mut hash: u32 = 2_166_136_261;
    for byte in key.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    emojis.get(hash as usize % emojis.len()).cloned()
}

// ==================== 跨渠道「群 ↔ 项目」读时派生 ====================

/// 跨渠道项目派生裁决结果（`pick_cross_channel_project` 的返回值）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossChannelProject {
    /// 去重后恰好一个非空 project_id → 采信
    Unique(String),
    /// ≥2 个不同 project_id → 歧义（调用方 `log_warn!` 后放弃，不填）
    Ambiguous(Vec<String>),
    /// 没有任何非空 project_id → 不填
    None,
}

/// 跨渠道「群 ↔ 项目」读时派生的唯一值裁决（纯函数，入站 / 出站共用同一份）
///
/// 口径（AMan 2026-12-24）：该 chat 的**全部绑定行**（不按 chat_type 过滤）里
/// 非空白 `project_id` 去重——恰好 1 个才采信；≥2 个不同即歧义放弃（候选去重排序后
/// 随 `Ambiguous` 带回，由调用方留痕）；0 个不填。只读派生、不回写。
/// 空串与纯空白同义（= 没有绑定项目，`trim().is_empty()` 即滤）；只滤不 trim 采信，
/// `Unique` 里返回原样字符串。
pub fn pick_cross_channel_project<'a>(
    projects: impl IntoIterator<Item = Option<&'a str>>,
) -> CrossChannelProject {
    let mut distinct: Vec<&str> = Vec::new();
    for project in projects.into_iter().flatten() {
        if project.trim().is_empty() || distinct.contains(&project) {
            continue;
        }
        distinct.push(project);
    }
    match distinct.len() {
        0 => CrossChannelProject::None,
        1 => CrossChannelProject::Unique(distinct[0].to_string()),
        _ => {
            distinct.sort_unstable();
            CrossChannelProject::Ambiguous(distinct.into_iter().map(str::to_string).collect())
        }
    }
}

// ==================== 分发结果结构体 ====================

/// 消息分发结果
#[derive(Debug, Serialize, Clone)]
pub struct DeliveryResult {
    /// 总渠道数
    pub total: usize,
    /// 成功推送的渠道数
    pub success: usize,
    /// 推送失败的渠道数
    pub failed: usize,
    /// 各渠道的推送详情
    pub details: Vec<ChannelDeliveryDetail>,
    /// SSE 成功推送的连接数
    pub sse_delivered: usize,
}

impl DeliveryResult {
    /// 创建空的分发结果
    pub fn empty() -> Self {
        Self {
            total: 0,
            success: 0,
            failed: 0,
            details: vec![],
            sse_delivered: 0,
        }
    }

    /// 从详情列表创建分发结果
    pub fn from_details(details: Vec<ChannelDeliveryDetail>) -> Self {
        let total = details.len();
        let success = details.iter().filter(|d| d.success).count();
        let failed = total - success;

        Self {
            total,
            success,
            failed,
            details,
            sse_delivered: 0,
        }
    }

    /// 是否全部成功
    pub fn all_success(&self) -> bool {
        self.failed == 0
    }

    /// 是否全部失败
    pub fn all_failed(&self) -> bool {
        self.success == 0
    }
}

/// 解析 A2A callback 渠道的 webhook 地址
fn a2a_callback_webhook_url(channel: &MessageChannel) -> Result<&str> {
    channel
        .po
        .webhook_url
        .as_deref()
        .ok_or_else(|| err!(InvalidRequest, "A2A callback 渠道缺少 webhook_url"))
}

/// ProjectStatus → A2aTaskState 状态机映射（A2A 回调快照载荷）
fn map_project_status_to_a2a(
    status: common::enums::ProjectStatus,
) -> common::api::a2a::A2aTaskState {
    use common::api::a2a::A2aTaskState;
    use common::enums::ProjectStatus;

    match status {
        ProjectStatus::InProgress => A2aTaskState::Working,
        ProjectStatus::Completed => A2aTaskState::Completed,
        ProjectStatus::Archived => A2aTaskState::Canceled,
        ProjectStatus::Deleted => A2aTaskState::Failed,
    }
}

/// 单个渠道的推送详情
#[derive(Debug, Serialize, Clone)]
pub struct ChannelDeliveryDetail {
    /// 渠道 ID
    pub channel_id: String,
    /// 渠道类型
    pub channel_type: ChannelType,
    /// 渠道名称
    pub channel_name: String,
    /// 是否推送成功
    pub success: bool,
    /// 错误信息（如果失败）
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{
        CrossChannelProject, ReplyTarget, pick_cross_channel_project, pick_receipt_emoji,
        resolve_lark_reply,
    };

    fn target(external_key: &str, thread_id: Option<&str>) -> ReplyTarget {
        ReplyTarget {
            external_key: external_key.to_string(),
            thread_id: thread_id.map(|s| s.to_string()),
            chat_id: None,
        }
    }

    /// 无回复目标 → 不解析（调用方降级普通发送）
    #[test]
    fn resolve_lark_reply_none_when_no_target() {
        assert!(resolve_lark_reply(None).is_none());
    }

    /// 群会话键透传：reply 解析结果保留 chat_id（出站日志/兜底判断用）
    #[test]
    fn resolve_lark_reply_keeps_chat_id() {
        let mut t = target("lark:om_abc", None);
        t.chat_id = Some("oc_group_1".to_string());
        let r = resolve_lark_reply(Some(&t)).unwrap();
        assert_eq!(r.chat_id.as_deref(), Some("oc_group_1"));
    }

    /// 飞书键 + 普通消息 → 普通引用回复（非话题）
    #[test]
    fn resolve_lark_reply_plain_message() {
        let r = resolve_lark_reply(Some(&target("lark:om_abc", None))).unwrap();
        assert_eq!(r.message_id, "om_abc");
        assert!(!r.in_thread);
    }

    /// 飞书键 + 话题消息 → 话题内引用回复
    #[test]
    fn resolve_lark_reply_thread_message() {
        let r = resolve_lark_reply(Some(&target("lark:om_abc", Some("omt_1")))).unwrap();
        assert_eq!(r.message_id, "om_abc");
        assert!(r.in_thread);
    }

    /// 非飞书渠道键（微信）→ 不解析（降级普通发送）
    #[test]
    fn resolve_lark_reply_rejects_other_channel() {
        assert!(resolve_lark_reply(Some(&target("wechat:123", None))).is_none());
    }

    /// 空 message_id（脏键 "lark:"）→ 不解析（避免空路径参数）
    #[test]
    fn resolve_lark_reply_rejects_empty_id() {
        assert!(resolve_lark_reply(Some(&target("lark:", None))).is_none());
    }

    /// 同一消息键多次选择 → 同一个表情（重复投递 / 多实例一致）
    #[test]
    fn pick_receipt_emoji_is_deterministic() {
        let emojis = vec!["OnIt".to_string(), "Get".to_string(), "GLANCE".to_string()];
        let first = pick_receipt_emoji(&emojis, "lark:om_abc").unwrap();
        for _ in 0..10 {
            assert_eq!(pick_receipt_emoji(&emojis, "lark:om_abc").unwrap(), first);
        }
    }

    /// 不同消息键应覆盖到集合中的多个值（轮换而非恒定取第一个）
    #[test]
    fn pick_receipt_emoji_distributes_across_list() {
        let emojis = vec![
            "OnIt".to_string(),
            "OneSecond".to_string(),
            "Typing".to_string(),
            "SALUTE".to_string(),
        ];
        let mut seen = std::collections::HashSet::new();
        for i in 0..64 {
            let key = format!("lark:om_{i}");
            seen.insert(pick_receipt_emoji(&emojis, &key).unwrap());
        }
        assert_eq!(seen.len(), emojis.len());
    }

    /// 空列表 = 关闭该类回执
    #[test]
    fn pick_receipt_emoji_returns_none_for_empty_list() {
        assert!(pick_receipt_emoji(&[], "lark:om_abc").is_none());
    }

    /// 跨渠道项目派生：唯一非空 project_id → 采信（None / 空串忽略）
    #[test]
    fn pick_cross_channel_project_unique_is_adopted() {
        let picks = [None, Some("proj-a"), Some(""), Some("proj-a")];
        assert_eq!(
            pick_cross_channel_project(picks.iter().copied()),
            CrossChannelProject::Unique("proj-a".to_string())
        );
    }

    /// 跨渠道项目派生：≥2 个不同 project_id → 歧义（候选去重并排序）
    #[test]
    fn pick_cross_channel_project_ambiguous_lists_distinct_sorted() {
        let picks = [Some("proj-b"), Some("proj-a"), Some("proj-b"), None];
        assert_eq!(
            pick_cross_channel_project(picks.iter().copied()),
            CrossChannelProject::Ambiguous(vec!["proj-a".to_string(), "proj-b".to_string()])
        );
    }

    /// 跨渠道项目派生：没有任何非空 project_id → 不填
    #[test]
    fn pick_cross_channel_project_none_without_project() {
        let picks = [None, Some(""), None];
        assert_eq!(
            pick_cross_channel_project(picks.iter().copied()),
            CrossChannelProject::None
        );
    }

    /// 跨渠道项目派生：纯空白 project_id 视同「没有绑定项目」（trim().is_empty()）→ None
    #[test]
    fn pick_cross_channel_project_whitespace_only_is_none() {
        let picks = [Some(" "), Some("   "), Some("\t"), None];
        assert_eq!(
            pick_cross_channel_project(picks.iter().copied()),
            CrossChannelProject::None
        );
    }

    /// 跨渠道项目派生：["a", "  "] → 纯空白被滤 → Unique("a")（不再误判歧义）
    #[test]
    fn pick_cross_channel_project_whitespace_ignored_unique() {
        let picks = [Some("a"), Some("  ")];
        assert_eq!(
            pick_cross_channel_project(picks.iter().copied()),
            CrossChannelProject::Unique("a".to_string())
        );
    }

    /// 跨渠道项目派生：["a", "  ", "b"] → 纯空白被滤 → Ambiguous[a, b]
    #[test]
    fn pick_cross_channel_project_whitespace_ignored_ambiguous() {
        let picks = [Some("a"), Some("  "), Some("b")];
        assert_eq!(
            pick_cross_channel_project(picks.iter().copied()),
            CrossChannelProject::Ambiguous(vec!["a".to_string(), "b".to_string()])
        );
    }
}
