//! 微信 DAL 实现（WechatDalImpl）
//!
//! 实现 [`WechatCredentialDal`] 与 [`WechatListenerDal`] 全部子 trait
//! （由 mod.rs 的总 trait [`WechatDal`] 组合），承载微信 iLink 私信接入场景的
//! 数据访问、消息转换、以及入站长轮询生命周期管理。
//!
//! - `adapt_wechat`：iLink 消息 → 内部 `AdaptedMessage` 转换（不含 Agent 路由）
//! - 监听生命周期：`sync_listener_for_channel` / `rebuild_listeners_for_credential`
//!
//! 作为 `pkg/adapter` 注册中心的适配者，由 consumer 层获取并调用
//! `adapt_wechat`，转换结果交由 message domain 发送。

use std::sync::{Arc, RwLock};

use common::enums::ChannelType;
use common::error::{Result, err};

use crate::models::events::WechatInboundEvent;
use crate::models::message_channel::MessageChannel;
use crate::models::user_credential::UserCredentialPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::message::{MessageAdapterCallback, MessageInboundAdapter};
use crate::pkg::adapter::{AdaptedAttachment, AdaptedMessage};
use crate::service::dao::message_channel::MessageChannelQuery;
use crate::service::dao::wechat::WechatDao;
use crate::service::dao::wechat::ilink::IlinkChannelCredentials;

use super::WechatCredentialDal;
use super::WechatListenerDal;

// ==================== 实现 ====================

/// 微信 DAL 实现
///
/// 组合基础 MessageChannelDal + WechatDao + UserCredentialDao + MessageDao，提供
/// 微信私信接入所需的数据访问、消息转换、以及入站长轮询生命周期管理。
pub struct WechatDalImpl {
    /// 基础消息渠道 DAL（渠道配置 + 消息分发）
    message_channel_dal: Arc<dyn crate::service::dal::message_channel::MessageChannelDal>,
    /// 微信 DAO（iLink 协议客户端 + 受管长轮询 registry）
    wechat_dao: Arc<dyn WechatDao>,
    /// 用户凭证 DAO（凭证引用解析：渠道 wechat_credential_id → user_credentials 行）
    credential_dao: Arc<dyn crate::service::dao::user_credential::UserCredentialDao>,
    /// 消息 DAO（入站幂等查重：external_key 反查已落库消息）
    message_dao: Arc<dyn crate::service::dao::message::MessageDao>,
    /// 监听运行状态标记
    running: RwLock<bool>,
}

/// 判断渠道是否开启入站监听（缺省视为开启）
fn listens_inbound(channel: &MessageChannel) -> bool {
    channel.config().wechat_listen_inbound.unwrap_or(true)
}

impl WechatDalImpl {
    /// 创建实例（由 mod.rs `new_with_credential_dao` 包装为 Arc 注入依赖）
    pub fn new(
        message_channel_dal: Arc<dyn crate::service::dal::message_channel::MessageChannelDal>,
        wechat_dao: Arc<dyn WechatDao>,
        credential_dao: Arc<dyn crate::service::dao::user_credential::UserCredentialDao>,
        message_dao: Arc<dyn crate::service::dao::message::MessageDao>,
    ) -> Self {
        Self {
            message_channel_dal,
            wechat_dao,
            credential_dao,
            message_dao,
            running: RwLock::new(false),
        }
    }

    /// 按凭证 ID 加载凭证行（凭证不存在/已软删/查询失败返回 None）
    async fn load_credential_row(
        &self,
        ctx: RequestContext,
        credential_id: &str,
    ) -> Option<UserCredentialPo> {
        match self.credential_dao.find_by_id(ctx, credential_id).await {
            Ok(po) => po,
            Err(e) => {
                log_warn!("wechat credential {} 查询失败: {}", credential_id, e);
                None
            }
        }
    }

    /// 查询全部启用的微信渠道（系统上下文）
    async fn query_enabled_wechat_channels(&self) -> Result<Vec<MessageChannel>> {
        let ctx = RequestContext::new_system();
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Wechat),
            only_enabled: true,
            ..Default::default()
        };
        let page = self.message_channel_dal.query_channels(ctx, query).await?;
        Ok(page.items)
    }

    /// 将 iLink 入站消息适配为内部 `AdaptedMessage`
    ///
    /// 适配流程：
    /// 1. 事件过滤：仅处理对端用户（USER）完整（FINISH）文本或图片消息，过滤 BOT 回声
    /// 2. 渠道定位：信封自带 channel_id（轮询按 channel 隔离）直查
    /// 3. peer 校验：渠道 `wechat_peer_id` 未配置时自动回填（首次入站），
    ///    已配置但不一致则跳过（一个 channel = 一个对端）
    /// 4. 幂等查重：`external_key` 反查已落库消息，重复投递在下载/落附件前跳过
    /// 5. 图片下载：逐张 CDN 拉取 + AES-128-ECB 解密（上限
    ///    [`crate::pkg::adapter::MAX_INBOUND_IMAGES_PER_MESSAGE`]），失败降级为纯文本
    /// 6. 用户映射：渠道的 user_id 作为 from_id
    ///
    /// **不做 Agent 路由**：返回的 `AdaptedMessage.to_agent_id` 取渠道显式绑定，
    /// 未绑定时为 `None`，由 producer 层档位链路由。
    ///
    /// 返回 `None` 表示事件被过滤（非文本/图片 / 渠道不可用 / peer 不匹配）。
    pub async fn adapt_wechat(
        &self,
        ctx: RequestContext,
        event: &WechatInboundEvent,
    ) -> Result<Option<AdaptedMessage>> {
        // 1. 事件过滤：仅处理对端发来的完整文本消息
        //
        // ⚠️ 这两处丢弃用 **info** 而非 debug：它们是消息链路的「终点站」，
        // 用 debug 等于让「收到帧却无下文」与「消息根本没到 iLink」在日志上完全同形
        // （上一轮误判的直接原因之一）。
        let message = &event.message;
        if !message.is_user() || !message.is_finished() {
            log_info!(
                &ctx,
                "wechat_adapt",
                "skip non-user/unfinished message: channel_id={} msg_type={} msg_state={}",
                event.channel_id,
                message.message_type.value(),
                message.message_state.value()
            );
            return Ok(None);
        }
        let text = message.text();
        let images = message.images();
        let voice = message.voice();
        if text.is_none() && images.is_empty() && voice.is_none() {
            log_info!(
                &ctx,
                "wechat_adapt",
                "skip unsupported message type: channel_id={} message_key={}",
                event.channel_id,
                event.message_key
            );
            return Ok(None);
        }
        // 图片/语音消息无文本：用占位符维持气泡与消息链（语音转写后续由 producer 填）
        let content = text.unwrap_or_else(|| {
            if voice.is_some() {
                common::constants::message::AUDIO_ONLY_PLACEHOLDER.to_string()
            } else {
                common::constants::message::IMAGE_ONLY_PLACEHOLDER.to_string()
            }
        });

        // 平台侧消息 ID（`message_id` 优先，回落 `client_id`）→ 落 `messages.external_key`，
        // 与飞书 `lark:{message_id}`、邮件 `email:<Message-ID>` 口径齐平。
        //
        // 语义边界：iLink 协议没有线程/回复字段，因此微信侧的 `external_key` 是
        // 「渠道消息平台 ID 存档」这一扩展语义，**不承担反查父消息**的职责
        // （见 `AdaptedMessage.external_key` 的字段文档）。
        let external_key = message
            .platform_message_id()
            .map(|id| format!("wechat:{id}"));

        // 2. 渠道定位（信封自带 channel_id，直查）
        let Some(channel) = self
            .message_channel_dal
            .get_channel(ctx.clone(), &event.channel_id)
            .await?
        else {
            log_info!(
                &ctx,
                "wechat_adapt",
                "channel not found: channel_id={} message_key={}",
                event.channel_id,
                event.message_key
            );
            return Ok(None);
        };
        if !channel.is_enabled() {
            log_info!(
                &ctx,
                "wechat_adapt",
                "channel not enabled, skip: channel_id={}",
                event.channel_id
            );
            return Ok(None);
        }

        // 3. peer 校验 + 首次入站自动回填
        let peer = message.from_user_id.clone();
        match channel
            .config()
            .wechat_peer_id
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            Some(bound) if bound != peer => {
                log_warn!(
                    &ctx,
                    "wechat_adapt",
                    "peer mismatch, skip: channel_id={} bound={} peer={}",
                    event.channel_id,
                    bound,
                    peer
                );
                return Ok(None);
            }
            // 未配置：首次入站自动回填（写 config_json；仅首条消息触发，RMW 竞态窗口可接受）
            None => {
                let mut updated = channel.clone();
                updated.po.config_json.0.wechat_peer_id = Some(peer.clone());
                if let Err(e) = self
                    .message_channel_dal
                    .update_channel(ctx.clone(), &updated)
                    .await
                {
                    // 回填失败不阻断入站（下次入站重试）
                    log_warn!(
                        &ctx,
                        "wechat_adapt",
                        "wechat_peer_id 回填失败（忽略）: channel_id={} peer={} err={}",
                        event.channel_id,
                        peer,
                        e
                    );
                } else {
                    log_info!(
                        &ctx,
                        "wechat_adapt",
                        "wechat_peer_id 首次入站自动回填: channel_id={} peer={}",
                        event.channel_id,
                        peer
                    );
                }
            }
            _ => {}
        }

        // 4. 幂等查重：iLink 游标可能回退/同批重拉（见 consumer 的消费确认说明），
        // 重复消息必须在图片下载与附件落库**之前**跳过，否则会重复下载并留下
        // 无人引用的孤儿 Attachment（幂等吸收发生在更下游的 send_to_agent）。
        if let Some(key) = external_key.as_deref() {
            match self
                .message_dao
                .find_id_by_external_key(ctx.clone(), key)
                .await
            {
                Ok(Some(existing_id)) => {
                    log_info!(
                        &ctx,
                        "wechat_adapt",
                        "duplicate inbound message skipped: channel_id={} message_key={} existing_message_id={}",
                        event.channel_id,
                        event.message_key,
                        existing_id
                    );
                    return Ok(None);
                }
                Ok(None) => {}
                Err(e) => {
                    // 反查失败不阻断入站（降级为不去重）：宁可小概率重复，
                    // 不可让一次 DB 抖动吞掉消息。
                    log_warn!(
                        &ctx,
                        "wechat_adapt",
                        "dedup lookup failed (degrade to no-dedup): channel_id={} key={} err={}",
                        event.channel_id,
                        key,
                        e
                    );
                }
            }
        }

        // 5. 图片下载（CDN + AES-128-ECB）：逐张处理，失败只降级该张，不阻断入站
        let mut attachments = Vec::new();
        let image_limit = crate::pkg::adapter::MAX_INBOUND_IMAGES_PER_MESSAGE;
        if images.len() > image_limit {
            log_warn!(
                &ctx,
                "wechat_adapt",
                "too many images, truncate: channel_id={} message_key={} count={} limit={}",
                event.channel_id,
                event.message_key,
                images.len(),
                image_limit
            );
        }
        let base = message
            .platform_message_id()
            .unwrap_or_else(|| event.message_key.clone());
        for (index, image) in images.iter().take(image_limit).enumerate() {
            match self.wechat_dao.download_image(ctx.clone(), image).await {
                Ok(downloaded) => {
                    let extension =
                        crate::pkg::adapter::image_extension_for_mime(&downloaded.mime_type);
                    attachments.push(AdaptedAttachment {
                        file_name: format!("wechat_image_{base}_{index}.{extension}"),
                        mime_type: downloaded.mime_type,
                        bytes: downloaded.bytes,
                    });
                }
                Err(e) => log_warn!(
                    &ctx,
                    "wechat_adapt",
                    "image download failed (degrade to text placeholder): channel_id={} message_key={} index={} err={}",
                    event.channel_id,
                    event.message_key,
                    index,
                    e
                ),
            }
        }

        // 5.5 语音下载（与图片共用 CDN + AES 解密）：失败降级不阻断入站
        let mut audio: Option<crate::pkg::adapter::AdaptedAudio> = None;
        if let Some(voice_item) = voice {
            match self
                .wechat_dao
                .download_voice(ctx.clone(), voice_item)
                .await
            {
                Ok(downloaded) => {
                    let extension =
                        crate::pkg::adapter::audio_extension_for_mime(&downloaded.mime_type);
                    audio = Some(crate::pkg::adapter::AdaptedAudio {
                        file_name: format!("wechat_voice_{base}.{extension}"),
                        mime_type: downloaded.mime_type,
                        bytes: downloaded.bytes,
                        // 平台自带转写优先；为空则由 producer 走耳朵听写
                        platform_transcript: voice_item.transcript().map(|t| t.to_string()),
                    });
                }
                Err(e) => log_warn!(
                    &ctx,
                    "wechat_adapt",
                    "voice download failed (degrade to no-audio): channel_id={} message_key={} err={}",
                    event.channel_id,
                    event.message_key,
                    e
                ),
            }
        }

        // 6. 用户映射 + 渠道绑定 Agent（可选）
        let from_id = channel.user_id().to_string();
        let to_agent_id = channel.agent_id().map(|s| s.to_string());

        log_info!(
            &ctx,
            "wechat_adapt",
            "adapted message_key={} channel_id={} bot_id={} from_user={} bound_agent={:?}",
            event.message_key,
            event.channel_id,
            event.bot_id,
            from_id,
            to_agent_id
        );

        Ok(Some(AdaptedMessage {
            from_id,
            from_role: common::enums::MessageRole::User,
            to_agent_id,
            channel_type: ChannelType::Wechat,
            channel_id: Some(channel.po.id.clone()),
            is_group: false,
            addressed_to_agent: true,
            content,
            // 与飞书一致：项目归属取命中渠道的 scope_project（通用渠道仍为 None）
            project_id: channel.po.scope_project.clone(),
            task_id: None,
            reply_to_id: None,
            external: common::models::ExternalMessageContext {
                external_key,
                ..Default::default()
            },
            attachments,
            audio,
        }))
    }
}

// ==================== WechatCredentialDal 实现 ====================

#[async_trait::async_trait]
impl WechatCredentialDal for WechatDalImpl {
    async fn resolve_channel_credentials(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
    ) -> Option<IlinkChannelCredentials> {
        let credential_id = channel
            .config()
            .wechat_credential_id
            .as_deref()
            .filter(|s| !s.is_empty())?;
        let row = self.load_credential_row(ctx, credential_id).await?;
        match crate::service::dao::wechat::ilink::resolve_ilink_credentials(&row, channel) {
            Ok(c) => Some(c),
            Err(e) => {
                log_warn!("wechat channel {} 凭证引用解析失败: {}", channel.po.id, e);
                None
            }
        }
    }

    async fn find_channels_by_credential_id(
        &self,
        credential_id: &str,
    ) -> Result<Vec<MessageChannel>> {
        let ctx = RequestContext::new_system();
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Wechat),
            ..Default::default()
        };
        let page = self.message_channel_dal.query_channels(ctx, query).await?;
        Ok(page
            .items
            .into_iter()
            // 已删除渠道不再计入引用（软删除：status=Deleted）
            .filter(|c| !matches!(c.po.status, common::enums::ChannelStatus::Deleted))
            .filter(|c| c.config().wechat_credential_id.as_deref() == Some(credential_id))
            .collect())
    }
}

// ==================== WechatListenerDal 实现 ====================

#[async_trait::async_trait]
impl WechatListenerDal for WechatDalImpl {
    async fn sync_listener_for_channel(&self, ctx: RequestContext, channel: &MessageChannel) {
        let result: Result<()> = async {
            if channel.is_enabled() && listens_inbound(channel) {
                let credentials = self
                    .resolve_channel_credentials(ctx.clone(), channel)
                    .await
                    .ok_or_else(|| {
                        err!(
                            InvalidRequest,
                            "wechat channel {} credential unresolved",
                            channel.po.id
                        )
                    })?;
                self.wechat_dao.start_polling(channel, &credentials).await
            } else {
                self.wechat_dao.stop_polling(channel.id()).await
            }
        }
        .await;
        if let Err(e) = result {
            log_warn!(
                "wechat listener sync failed (ignored): channel_id={} err={}",
                channel.po.id,
                e
            );
        }
    }

    async fn release_listener_for_channel(&self, _ctx: RequestContext, channel: &MessageChannel) {
        if let Err(e) = self.wechat_dao.stop_polling(channel.id()).await {
            log_warn!(
                "wechat listener release failed (ignored): channel_id={} err={}",
                channel.po.id,
                e
            );
        }
    }

    async fn rebuild_listeners_for_credential(&self, ctx: RequestContext, credential_id: &str) {
        let channels = match self.find_channels_by_credential_id(credential_id).await {
            Ok(channels) => channels,
            Err(e) => {
                log_warn!(
                    "wechat credential rebuild skipped (ignored): credential_id={} err={}",
                    credential_id,
                    e
                );
                return;
            }
        };
        for channel in channels {
            if channel.is_enabled() && listens_inbound(&channel) {
                self.sync_listener_for_channel(ctx.clone(), &channel).await;
            }
        }
    }

    async fn listener_stats(&self) -> common::api::WechatPollMetrics {
        self.wechat_dao.listener_stats().await
    }
}

// ==================== 总 trait 空实现 ====================

impl super::WechatDal for WechatDalImpl {}

// ==================== MessageInboundAdapter 实现 ====================
//
// 实现消息入站适配器 trait，向中台注册后由 consumer 统一启停。
// 入站事件链路：DAO 长轮询 publish AOP 事件 → consumer/wechat_inbound 异步消费
// → adapt_wechat 转换 → MessageAdapterCallback 投递上层。

#[async_trait::async_trait]
impl MessageInboundAdapter for WechatDalImpl {
    fn channel_type(&self) -> ChannelType {
        ChannelType::Wechat
    }

    async fn start(&self, _callback: Arc<dyn MessageAdapterCallback>) -> Result<()> {
        // 投递回调统一由中台 start_all 登记持有（消费侧经中台取用），
        // 本实现不再自存回调句柄
        {
            let mut running = self
                .running
                .write()
                .map_err(|e| err!(Internal, "wechat adapter running lock poisoned: {}", e))?;
            if *running {
                return Err(err!(Conflict, "wechat message adapter already running"));
            }
            *running = true;
        }

        // 渠道数据驱动：查询全部启用且开启入站监听的微信渠道，逐个建立长轮询
        let channels = self.query_enabled_wechat_channels().await?;
        let sys_ctx = RequestContext::new_system();
        for channel in channels {
            if !listens_inbound(&channel) {
                continue;
            }
            let Some(credentials) = self
                .resolve_channel_credentials(sys_ctx.clone(), &channel)
                .await
            else {
                log_warn!(
                    "wechat adapter start skipped channel {}: credential reference unresolved",
                    channel.po.id
                );
                continue;
            };
            if let Err(e) = self.wechat_dao.start_polling(&channel, &credentials).await {
                // 单渠道建轮询失败不阻塞其他渠道
                log_error!(
                    "wechat adapter start failed for channel {}: {}",
                    channel.po.id,
                    e
                );
            }
        }
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        {
            let mut running = self
                .running
                .write()
                .map_err(|e| err!(Internal, "wechat adapter running lock poisoned: {}", e))?;
            if !*running {
                return Ok(());
            }
            *running = false;
        }

        self.wechat_dao.stop_all_polling().await?;
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.read().map(|r| *r).unwrap_or(false)
    }
}

// ==================== AOP Producer：入站收尾归属 ====================
//
// 微信侧的「业务收尾」= **推进 opaque 游标**（P2）：改造前这一步在 DAO 轮询循环里
// `publish` 之后无条件执行，消费失败的消息再也没机会重拉 → 确定性丢失。
// 现在游标随事件带出来（`WechatInboundEvent.cursor`），只有消费者确认后才推进。

#[async_trait::async_trait]
impl crate::pkg::aop::Producer for WechatDalImpl {
    fn name(&self) -> &str {
        "wechat_inbound"
    }

    fn topic(&self) -> common::enums::EventTopic {
        common::enums::EventTopic::WechatInboundMessage
    }

    /// 消费成功（**或**事件被放弃）→ 推进游标
    ///
    /// ⚠️ **必须幂等**：回调先于 `queue.ack`，进程崩溃/事件重投时可能重复触发 ——
    /// `CursorStore` 的语义是"后来的覆盖先前的"，同值重复写无副作用（§4.3-1）。
    ///
    /// 封套缺 `channel_id` / `cursor` 时**不是错误**（P2 上线前的在途事件没有该字段）：
    /// 保持原游标不动即可 —— 下一轮重拉同一批，由 `message_key` 幂等去重吸收。
    async fn on_consumed(&self, ctx: &RequestContext, event: &serde_json::Value) -> Result<()> {
        // 只取两个字段：封套里的 `message` 可能很大，没必要整体反序列化
        let Some(channel_id) = event.get("channel_id").and_then(|v| v.as_str()) else {
            log_warn!("[wechat_inbound] on_consumed 封套缺 channel_id（保持原游标）");
            return Ok(());
        };
        let Some(cursor) = event
            .get("cursor")
            .and_then(|v| v.as_str())
            .filter(|c| !c.is_empty())
        else {
            return Ok(());
        };

        self.wechat_dao
            .advance_inbound_cursor(ctx.clone(), channel_id, cursor)
            .await
    }
}
