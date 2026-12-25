//! 飞书 DAL 实现（LarkDalImpl）
//!
//! 实现 [`LarkCredentialDal`] 与 [`LarkListenerDal`] 全部子 trait
//! （由 mod.rs 的总 trait [`LarkDal`] 组合），承载飞书私信接入场景的
//! 数据访问、消息转换、以及入站监听生命周期管理。
//!
//! - `adapt_lark`：飞书事件 → 内部 `AdaptedMessage` 转换（不含 Agent 路由）
//! - 监听生命周期：`ensure_listener_for` / `release_listener_if_unused`
//!
//! 作为 `pkg/adapter` 注册中心的适配者，由 consumer 层获取并调用
//! `adapt_lark`，转换结果交由 message domain 发送。
//!
//! # 分层职责
//!
//! - **LarkDalImpl（本模块）**：纯数据访问 + 事件转换 + 监听编排
//!   - 仅依赖 `MessageChannelDao`（渠道查询）与 `LarkDao`（外部调用）
//!   - `adapt_lark` 只做"事件 → AdaptedMessage"转换，**不负责 Agent 路由**
//!   - 转换结果中的 `to_agent_id` 为 `None`，由 consumer 层填充
//!
//! - **consumer/adapter 层**：业务编排
//!   - 调用 `adapt_lark` 获取适配结果
//!   - 通过 `HrDomain::AgentManage::query` 查询 Agent 路由
//!   - 通过 `MessageDomain::send_to_agent` 发送消息
//!
//! 这样设计遵循 DAL 层不跨 DAL 依赖的约束，业务编排由上层 consumer 完成。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use common::enums::{ChannelStatus, ChannelType};
use common::error::{Result, err};
use common::mention::{ExternalMention, MentionKind};
use common::models::CredentialKind;

use crate::models::events::LarkMessageEvent;
use crate::models::events::lark::LarkMention;
use crate::models::message_channel::MessageChannel;
use crate::models::user_credential::UserCredentialPo;
use crate::pkg::RequestContext;
use crate::pkg::adapter::message::{MessageAdapterCallback, MessageInboundAdapter};
use crate::pkg::adapter::{AdaptedAttachment, AdaptedMessage};
use crate::service::dal::message_channel::{
    CrossChannelProject, MessageChannelDal, pick_cross_channel_project,
};
use crate::service::dao::lark::{LarkAppCredentials, LarkDao};
use crate::service::dao::message_channel::MessageChannelQuery;
use crate::service::dao::user_credential::UserCredentialDao;

use super::LarkCredentialDal;
use super::LarkListenerDal;

// ==================== 实现 ====================

/// 飞书 DAL 实现
///
/// 组合基础 MessageChannelDal + LarkDao，提供飞书私信接入所需的
/// 数据访问、消息转换、以及入站监听生命周期管理。
///
/// 实现 `MessageInboundAdapter` trait，向中台注册后由 consumer 统一启停。
pub struct LarkDalImpl {
    /// 基础消息渠道 DAL（渠道配置 + 消息分发）
    message_channel_dal: Arc<dyn MessageChannelDal>,
    /// 飞书 DAO（HTTP API + WebSocket 长连接池）
    lark_dao: Arc<dyn LarkDao>,
    /// 用户凭证 DAO（凭证引用解析：渠道 lark_credential_id → user_credentials 行）
    credential_dao: Arc<dyn UserCredentialDao>,
    /// 消息 DAO（入站消息链解析：飞书 parent_id/root_id → 内部消息 ID）
    message_dao: Arc<dyn crate::service::dao::message::MessageDao>,
    /// 外部会话绑定 DAO（app_id + tenant + chat_id → 内部渠道，入站路由主键）
    conversation_dao:
        Arc<dyn crate::service::dao::message_channel_conversation::MessageChannelConversationDao>,
    /// 监听运行状态标记
    running: RwLock<bool>,
}

/// 判断渠道是否开启入站监听（缺省视为开启）
fn listens_inbound(channel: &MessageChannel) -> bool {
    channel.config().lark_listen_inbound.unwrap_or(true)
}

/// 渠道身份模式归一化（auto/bot/user，缺省 auto）
fn identity_mode_of(channel: &MessageChannel) -> String {
    channel
        .config()
        .lark_identity_mode
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_string()
}

impl LarkDalImpl {
    /// 创建实例（由 mod.rs `new_with_credential_dao` 包装为 Arc 注入依赖）
    pub fn new(
        message_channel_dal: Arc<dyn MessageChannelDal>,
        lark_dao: Arc<dyn LarkDao>,
        credential_dao: Arc<dyn UserCredentialDao>,
        message_dao: Arc<dyn crate::service::dao::message::MessageDao>,
        conversation_dao: Arc<
            dyn crate::service::dao::message_channel_conversation::MessageChannelConversationDao,
        >,
    ) -> Self {
        Self {
            message_channel_dal,
            lark_dao,
            credential_dao,
            message_dao,
            conversation_dao,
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
                log_warn!("lark credential {} 查询失败: {}", credential_id, e);
                None
            }
        }
    }

    /// 带缓存的凭证行加载（同一批渠道扫描中同凭证只查一次，消除 N+1）
    async fn cached_credential(
        &self,
        cache: &mut HashMap<String, Option<UserCredentialPo>>,
        ctx: RequestContext,
        credential_id: &str,
    ) -> Option<UserCredentialPo> {
        if let Some(po) = cache.get(credential_id) {
            return po.clone();
        }
        let loaded = self.load_credential_row(ctx, credential_id).await;
        cache.insert(credential_id.to_string(), loaded.clone());
        loaded
    }

    /// 基于已加载凭证行解析渠道凭证（纯查找，不查库）
    fn resolve_credentials_from_row(
        row: &UserCredentialPo,
        channel: &MessageChannel,
    ) -> Option<LarkAppCredentials> {
        match crate::service::dao::lark::resolve_lark_credentials(row, channel) {
            Ok(c) => Some(c),
            Err(e) => {
                log_warn!("lark channel {} 凭证引用解析失败: {}", channel.po.id, e);
                None
            }
        }
    }

    /// 解析渠道引用的飞书应用凭证（引用 ID → 凭证行，缺失/失败返回 None）
    ///
    /// 凭证查询复用调用方上下文的连接池（测试隔离友好）。
    async fn resolve_channel_credentials(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
    ) -> Option<LarkAppCredentials> {
        let credential_id = channel
            .config()
            .lark_credential_id
            .as_deref()
            .filter(|s| !s.is_empty())?;
        let row = self.load_credential_row(ctx, credential_id).await?;
        Self::resolve_credentials_from_row(&row, channel)
    }

    /// 查询全部启用的飞书渠道（系统上下文）
    async fn query_enabled_lark_channels(&self) -> Result<Vec<MessageChannel>> {
        let ctx = RequestContext::new_system();
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Lark),
            only_enabled: true,
            ..Default::default()
        };
        let page = self.message_channel_dal.query_channels(ctx, query).await?;
        Ok(page.items)
    }

    /// 将飞书消息事件适配为内部 `AdaptedMessage`
    ///
    /// 适配流程：
    /// 1. 事件过滤：仅处理 P2P / 群聊的文本、图片或富文本消息
    /// 2. 解析消息内容：文本取 content JSON；图片取 `image_key` 并置 `[图片]` 占位；
    ///    富文本（`post`，图文混排）取标题 + 正文 + 全部 `image_key`
    /// 3. 身份与路由（from_id 三级，优先级从高到低）：① 会话绑定行的 user_id
    ///    （p2p 会话 ↔ 用户，「会话优先（覆盖）」）→ ② 按 app_id + sender open_id
    ///    命中的发送者专属渠道 user_id → ③ 路由渠道的归属者（同 app 通用渠道兜底）；
    ///    路由按会话绑定 / 专属渠道 / 同 app 兜底渠道（`resolve_inbound_from_id`）
    /// 4. 图片下载：按渠道凭证逐张下载资源字节，失败只丢该图、不阻断入站
    ///
    /// **不做 Agent 路由**：返回的 `AdaptedMessage.to_agent_id` 为 `None`，
    /// consumer 层根据渠道绑定 agent_id 或 feishu_reception 角色策略自行决定。
    ///
    /// 返回 `None` 表示事件被过滤（非 P2P/群聊、非文本/图片、无任何可用渠道、内容为空），
    /// consumer 可据此决定是否推送"未绑定/不可用"提示。
    pub async fn adapt_lark(
        &self,
        ctx: RequestContext,
        app_id: &str,
        event: &LarkMessageEvent,
    ) -> Result<Option<AdaptedMessage>> {
        // 1. 事件过滤：仅处理 P2P / 群聊的文本或图片消息
        //
        // 群聊消息同样放行：未绑定发送者在下方第 3 步回退到会话 / 应用兜底渠道，
        // 以渠道归属者身份入站（通用渠道语义），群内成员均可触发。
        let is_image = event.is_image();
        let is_post = event.is_post();
        let is_audio = event.is_audio();
        if !(event.is_p2p() || event.is_group())
            || !(event.is_text() || is_image || is_post || is_audio)
        {
            // info 而非 debug：默认级别下「群里 @ 机器人 / 发文件」必须留痕，
            // 否则症状（没反应）与「上游没数据」完全同形（微信侧同规）
            log_info!(
                &ctx,
                "lark_adapt",
                "skip unsupported event: event_id={} chat_type={} msg_type={}",
                event.header.event_id,
                event.event.message.chat_type,
                event.event.message.message_type
            );
            return Ok(None);
        }

        // 2. 解析消息内容：纯图片 / 语音可能无文本，用占位符维持气泡与消息链
        let mut audio_key: Option<String> = None;
        let (mut content, mut image_keys): (String, Vec<String>) = if is_post {
            match event.parse_post() {
                Some(post) => {
                    let text = post.text.trim().to_string();
                    if text.is_empty() && post.image_keys.is_empty() {
                        log_info!(
                            &ctx,
                            "lark_adapt",
                            "skip empty post event: event_id={}",
                            event.header.event_id
                        );
                        return Ok(None);
                    }
                    let content = if text.is_empty() {
                        common::constants::message::IMAGE_ONLY_PLACEHOLDER.to_string()
                    } else {
                        text
                    };
                    (content, post.image_keys)
                }
                None => {
                    log_info!(
                        &ctx,
                        "lark_adapt",
                        "skip post event with unparseable content: event_id={}",
                        event.header.event_id
                    );
                    return Ok(None);
                }
            }
        } else if is_audio {
            match event.parse_audio_key() {
                Some(key) => {
                    audio_key = Some(key);
                    (
                        common::constants::message::AUDIO_ONLY_PLACEHOLDER.to_string(),
                        Vec::new(),
                    )
                }
                None => {
                    log_info!(
                        &ctx,
                        "lark_adapt",
                        "skip audio event with missing file_key: event_id={}",
                        event.header.event_id
                    );
                    return Ok(None);
                }
            }
        } else if is_image {
            match event.parse_image_key() {
                Some(key) => (
                    common::constants::message::IMAGE_ONLY_PLACEHOLDER.to_string(),
                    vec![key],
                ),
                None => {
                    log_info!(
                        &ctx,
                        "lark_adapt",
                        "skip image event with missing image_key: event_id={}",
                        event.header.event_id
                    );
                    return Ok(None);
                }
            }
        } else {
            match event.parse_text() {
                Some(t) => (t, Vec::new()),
                None => {
                    log_info!(
                        &ctx,
                        "lark_adapt",
                        "skip event with unparseable text content: event_id={}",
                        event.header.event_id
                    );
                    return Ok(None);
                }
            }
        };
        if image_keys.len() > crate::pkg::adapter::MAX_INBOUND_IMAGES_PER_MESSAGE {
            log_warn!(
                &ctx,
                "lark_adapt",
                "post event has too many images, keep first {}: event_id={} total={}",
                crate::pkg::adapter::MAX_INBOUND_IMAGES_PER_MESSAGE,
                event.header.event_id,
                image_keys.len()
            );
            image_keys.truncate(crate::pkg::adapter::MAX_INBOUND_IMAGES_PER_MESSAGE);
        }

        if content.trim().is_empty() {
            // 空内容此前完全无日志——「发了空消息没反应」查无此事
            log_info!(
                &ctx,
                "lark_adapt",
                "skip empty-content event: event_id={}",
                event.header.event_id
            );
            return Ok(None);
        }

        // 3. 身份解析 + 会话路由（三级归属）
        //
        // 身份（三级，优先级从高到低）：① 会话绑定行的 user_id（p2p 会话 ↔ 用户，
        // 「会话优先（覆盖）」）→ ② sender open_id 在 (app_id, open_id) 维度命中的
        // 专属渠道 user_id → ③ 路由渠道的归属者（渠道创建者 / 所使用的飞书身份）。
        // `from_id` 决定消息 root_user_id，也就是 Agent 后续调用工具凭据所用的用户身份。
        //
        // 路由：会话绑定优先（应用 + 租户 + 会话）；未绑定时优先用发送者专属渠道，
        // 否则取同 app 的通用渠道（未配 lark_open_id），成功后落库会话绑定。
        // 未配置 lark_open_id 的渠道即「通用渠道」，任何绑定发送者都可触发；
        // 配置了的即「个人专属」，下方门禁只允许该 open_id 的发送者通过。
        let open_id = event.sender_open_id().trim();
        let tenant_key = event.header.tenant_key.as_str();
        let chat_id = event.event.message.chat_id.trim();

        let sender_channel = self
            .find_channel_by_lark_identity(ctx.clone(), app_id, open_id)
            .await?;

        let channel = match self
            .find_channel_by_conversation(ctx.clone(), app_id, tenant_key, chat_id)
            .await?
        {
            Some(channel) => channel,
            None => {
                let fallback = match sender_channel.as_ref() {
                    Some(c) => Some(c.clone()),
                    None => self.find_channel_by_app_id(ctx.clone(), app_id).await?,
                };
                let Some(fallback) = fallback else {
                    log_info!(
                        &ctx,
                        "lark_adapt",
                        "no bound channel for app: app_id={} open_id={} chat_id={} event_id={}",
                        app_id,
                        open_id,
                        chat_id,
                        event.header.event_id
                    );
                    return Ok(None);
                };
                if !chat_id.is_empty() {
                    self.bind_conversation(
                        ctx.clone(),
                        app_id,
                        tenant_key,
                        chat_id,
                        &fallback,
                        &event.event.message.chat_type,
                    )
                    .await;
                }
                fallback
            }
        };

        // 专属渠道门禁：配了 lark_open_id 的渠道只服务该飞书用户。会话绑定或兜底
        // 落到专属渠道、但发送者不是绑定者时直接丢弃，否则 open_id 配置形同虚设，
        // 群内其他人会借用该渠道的归属者身份与 Agent。未配置 lark_open_id 的即
        // 通用渠道，不限制发送者（身份再按 sender open_id 匹配 / 渠道归属者兜底）。
        if let Some(owner_open_id) = channel
            .config()
            .lark_open_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && owner_open_id != open_id
        {
            log_info!(
                &ctx,
                "lark_adapt",
                "sender rejected by exclusive channel: channel_id={} bound_open_id={} sender_open_id={} chat_id={} event_id={}",
                channel.id(),
                owner_open_id,
                open_id,
                chat_id,
                event.header.event_id
            );
            return Ok(None);
        }

        // 会话绑定前置查询：一份 binding 两用 —— from_id 的三级优先取会话绑定行的
        // user_id（见 resolve_inbound_from_id），下方项目归属继续取它的 project_id。
        // 首次入站时 bind_conversation 已在路由 fallback 分支付落库（user_id 为 NULL），
        // 此处查得 user_id=NULL 的绑定行 → 与改造前等价；查不到 / 查询失败 → log_warn
        // + 当无绑定（与现状一致）。
        let binding = match self
            .conversation_dao
            .find_binding(ctx.clone(), ChannelType::Lark, app_id, tenant_key, chat_id)
            .await
        {
            Ok(binding) => binding,
            Err(e) => {
                log_warn!(
                    "lark conversation binding lookup failed (fallback to channel defaults): chat_id={} err={}",
                    chat_id,
                    e
                );
                None
            }
        };
        // from_id 三级（优先级从高到低）：会话绑 user → 专属渠道 → 渠道归属者。
        let from_id = resolve_inbound_from_id(
            binding.as_ref().and_then(|b| b.user_id.as_deref()),
            sender_channel.as_ref().map(|c| c.user_id()),
            channel.user_id(),
        )
        .to_string();

        // 3.05 幂等查重（F20）：官方 3s 未 ACK 会重推、集群模式非广播（多实例随机
        // 分发），同一 message 可能到达两次。外部消息按接收者各落一份副本
        // （external_key 相同、to_id 不同），查重必须带接收者维度：渠道已绑定
        // Agent 时按 (external_key, agent_id) 反查，命中即跳过；渠道未绑定（走
        // 接待角色兜底）时接收者要到消费层才确定，留给投递层按最终 to_agent_id
        // 去重（重复推送会多下载一次附件，属极少数降级路径）。
        let dedup_key = format!("lark:{}", event.event.message.message_id);
        if let Some(bound_agent_id) = channel.agent_id() {
            match self
                .message_dao
                .find_id_by_external_key_for_recipient(ctx.clone(), &dedup_key, bound_agent_id)
                .await
            {
                Ok(Some(existing_id)) => {
                    log_info!(
                        &ctx,
                        "lark_adapt",
                        "duplicate inbound event skipped: event_id={} message_id={} agent_id={} existing_message_id={}",
                        event.header.event_id,
                        event.event.message.message_id,
                        bound_agent_id,
                        existing_id
                    );
                    return Ok(None);
                }
                Ok(None) => {}
                Err(e) => {
                    // 反查失败不阻断入站（降级为不去重）：宁可小概率重复，
                    // 不可让一次 DB 抖动吞掉消息。留痕便于事后核对。
                    log_warn!(
                        &ctx,
                        "lark_adapt",
                        "dedup lookup failed (degrade to no-dedup): event_id={} key={} agent_id={} err={}",
                        event.header.event_id,
                        dedup_key,
                        bound_agent_id,
                        e
                    );
                }
            }
        }

        // 3.1 协议转换完成：是否处理交给上层统一入站过滤（producer），
        // 适配层只负责把平台语义翻译成渠道无关信号（是否群聊 / 是否指向机器人）。

        // 3.2 提及处理：文本消息正文以 `key`（如 `@_user_1`）占位，
        // 按能否映射到内部 Agent 替换为内部提及协议 `[@name](agent:<id>)`；
        // 未命中保留 `@name` 展示。富文本的 `at` 标签已在解析阶段渲染为 `@name`，
        // 正文不再改写。无论是否命中，平台原始提及信息都完整存档（前缀防撞键）。
        //
        // 映射优先级：当前渠道的机器人 open_id → 当前渠道 agent（O(1)，覆盖绝大多数
        // 场景）；其余 open_id 才回退到跨渠道唯一映射（多 Agent 共享同一 bot 时不替换）。
        let external_mentions = if event.event.message.mentions.is_empty() {
            Vec::new()
        } else {
            let current_bot_open_id = channel
                .config()
                .lark_bot_open_id
                .as_deref()
                .filter(|s| !s.is_empty());
            let needs_fallback = event.event.message.mentions.iter().any(|mention| {
                let (raw_id, _) = mention_raw_id(mention);
                Some(raw_id) != current_bot_open_id
            });
            let fallback_map = if needs_fallback {
                match self.collect_bot_agent_map(ctx.clone(), app_id).await {
                    Ok(map) => map,
                    Err(e) => {
                        // 反查失败不阻断入站：全部按未命中处理，原文展示并留痕
                        log_warn!(
                            &ctx,
                            "lark_adapt",
                            "bot agent map lookup failed (degrade to plain mentions): event_id={} err={}",
                            event.header.event_id,
                            e
                        );
                        HashMap::new()
                    }
                }
            } else {
                HashMap::new()
            };

            let mut external_mentions = Vec::with_capacity(event.event.message.mentions.len());
            for mention in &event.event.message.mentions {
                let (raw_id, _) = mention_raw_id(mention);
                let matched_agent = if Some(raw_id) == current_bot_open_id {
                    channel.agent_id()
                } else {
                    fallback_map.get(raw_id).map(String::as_str)
                };
                let (external, display) =
                    build_mention_display(mention, matched_agent, ChannelType::Lark.as_str());
                if event.is_text() && !mention.key.is_empty() {
                    content = content.replace(&mention.key, &display);
                }
                external_mentions.push(external);
            }
            external_mentions
        };

        // 3.5 图片资源下载（需渠道凭证）：失败只丢该张图片，不阻断入站
        // 一个 post 富文本可含多张图片，凭证只解析一次，逐个下载。
        let mut attachments: Vec<AdaptedAttachment> = Vec::new();
        if !image_keys.is_empty() {
            let message_id = event.event.message.message_id.as_str();
            match self
                .resolve_channel_credentials(ctx.clone(), &channel)
                .await
            {
                Some(credentials) => {
                    for (index, image_key) in image_keys.iter().enumerate() {
                        match self
                            .lark_dao
                            .download_image_resource(
                                ctx.clone(),
                                &credentials,
                                message_id,
                                image_key,
                            )
                            .await
                        {
                            Ok(resource) => {
                                let extension = crate::pkg::adapter::image_extension_for_mime(
                                    &resource.mime_type,
                                );
                                attachments.push(AdaptedAttachment {
                                    file_name: format!(
                                        "lark_image_{message_id}_{index}.{extension}"
                                    ),
                                    mime_type: resource.mime_type,
                                    bytes: resource.bytes,
                                });
                            }
                            Err(e) => log_warn!(
                                &ctx,
                                "lark_adapt",
                                "image download failed (skip this image): event_id={} message_id={} image_key={} err={}",
                                event.header.event_id,
                                message_id,
                                image_key,
                                e
                            ),
                        }
                    }
                }
                None => log_warn!(
                    &ctx,
                    "lark_adapt",
                    "image download skipped: channel credential unresolved channel_id={} event_id={}",
                    channel.po.id,
                    event.header.event_id
                ),
            }
        }

        // 3.6 语音资源下载（Ogg Opus；失败只丢语音，不阻断入站）
        let mut audio: Option<crate::pkg::adapter::AdaptedAudio> = None;
        if let Some(audio_key) = audio_key.as_deref() {
            let message_id = event.event.message.message_id.as_str();
            match self
                .resolve_channel_credentials(ctx.clone(), &channel)
                .await
            {
                Some(credentials) => match self
                    .lark_dao
                    .download_audio_resource(ctx.clone(), &credentials, message_id, audio_key)
                    .await
                {
                    Ok(resource) => {
                        let extension =
                            crate::pkg::adapter::audio_extension_for_mime(&resource.mime_type);
                        audio = Some(crate::pkg::adapter::AdaptedAudio {
                            file_name: format!("lark_voice_{message_id}.{extension}"),
                            mime_type: resource.mime_type,
                            bytes: resource.bytes,
                            // 飞书语音无平台转写，始终走耳朵听写
                            platform_transcript: None,
                        });
                    }
                    Err(e) => log_warn!(
                        &ctx,
                        "lark_adapt",
                        "audio download failed (degrade to no-audio): event_id={} message_id={} file_key={} err={}",
                        event.header.event_id,
                        message_id,
                        audio_key,
                        e
                    ),
                },
                None => log_warn!(
                    &ctx,
                    "lark_adapt",
                    "audio download skipped: channel credential unresolved channel_id={} event_id={}",
                    channel.po.id,
                    event.header.event_id
                ),
            }
        }

        // 4. 渠道绑定的 agent_id（可选，未绑定时 consumer 层做路由）
        let to_agent_id = channel.agent_id().map(|s| s.to_string());

        // 5. 消息链解析：飞书 parent_id（回复）优先、root_id（话题根）兜底，
        // 反查本系统留痕的外部键映射（"lark:{om_id}"）。查不到（父消息未留痕，
        // 如历史消息）则不挂链，该消息自身成为新链根，不做启发式猜测。
        let thread_source = event
            .event
            .message
            .parent_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                event
                    .event
                    .message
                    .root_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
            });
        let reply_to_id = match thread_source {
            Some(om_id) => {
                let key = format!("lark:{}", om_id);
                // 同一外部消息按接收者各有副本（external_key 相同、to_id 不同）：
                // 优先命中所属 Agent 的副本；本接收者无副本时回退全局外部键反查。
                // 回退的两种合法来源：机器人出站消息（to_id 是用户，只能全局命中）；
                // 「回复 A 的消息但 @ 了 B」——同一飞书话题链跨 Agent 共享上文（群
                // 消息本身公开），链不因 B 没有 M1 副本而断开。
                let lookup = match to_agent_id.as_deref() {
                    Some(agent_id) => match self
                        .message_dao
                        .find_id_by_external_key_for_recipient(ctx.clone(), &key, agent_id)
                        .await
                    {
                        Ok(Some(id)) => Ok(Some(id)),
                        Ok(None) => {
                            self.message_dao
                                .find_id_by_external_key(ctx.clone(), &key)
                                .await
                        }
                        Err(e) => Err(e),
                    },
                    None => {
                        self.message_dao
                            .find_id_by_external_key(ctx.clone(), &key)
                            .await
                    }
                };
                match lookup {
                    Ok(internal_id) => internal_id,
                    Err(e) => {
                        // 反查失败不阻断入站，仅降级为不挂链
                        log_warn!(
                            &ctx,
                            "lark_adapt",
                            "thread parent lookup failed (degrade to no-link): event_id={} key={} err={}",
                            event.header.event_id,
                            key,
                            e
                        );
                        None
                    }
                }
            }
            None => None,
        };

        // 5.5 task_id 继承：命中消息链时，取直接父消息的 task_id 作为本条消息的
        //     任务归属（同一消息链大概率属同一任务）。父消息可能是共享话题链上
        //     另一 Agent 的副本（见第 5 步回退），按「同一话题属同一任务」照常继承。
        //     reply_to_id 已是反查到的父消息内部 ID，直接 find_by_id 取任务字段；
        //     查不到 / 查询失败均降级为「不继承」，不阻断入站（与消息链反查的降级
        //     口径一致）。
        let inherited_task_id = match reply_to_id.as_deref() {
            Some(parent_id) => match self.message_dao.find_by_id(ctx.clone(), parent_id).await {
                Ok(parent) => resolve_inherited_task_id(
                    parent.is_some(),
                    parent.and_then(|p| p.task_id).as_deref(),
                ),
                Err(e) => {
                    log_warn!(
                        &ctx,
                        "lark_adapt",
                        "parent task_id lookup failed (degrade to no-inherit): parent={} err={}",
                        parent_id,
                        e
                    );
                    None
                }
            },
            None => None,
        };

        log_info!(
            &ctx,
            "lark_adapt",
            "adapted event_id={} app_id={} from_user={} bound_agent={:?} reply_to={:?} thread_id={:?} chat_id={:?} mentions={}",
            event.header.event_id,
            app_id,
            from_id,
            to_agent_id,
            reply_to_id,
            event.event.message.thread_id,
            event.event.message.chat_id,
            external_mentions.len()
        );

        // 项目归属：会话绑定（项目↔群）优先，为空才回退渠道 scope_project。
        // 群会话一旦在配置里绑了项目，同群后续所有入站消息都归该项目；
        // 未绑项目的群/私聊仍走渠道原语义，行为与改造前一致。
        // （binding 已在 from_id 计算前查得，此处直接复用，一份 binding 两用）
        // 存量会话自愈：chat_type 列引入前绑定的会话类型为空串，靠本条入站事件的
        // 平台真实类型回填（不靠 chat_id 前缀猜——飞书 p2p 也是 oc_ 开头）。
        // 条件更新只在空值时写入，不覆盖已配置值；失败不影响消息处理。
        if let Some(b) = binding.as_ref()
            && b.chat_type.is_empty()
            && !chat_id.is_empty()
        {
            let real_type = event.event.message.chat_type.as_str();
            if let Err(e) = self
                .conversation_dao
                .set_chat_type_if_empty(ctx.clone(), &b.id, real_type)
                .await
            {
                log_warn!(
                    "lark conversation chat_type heal failed: id={} err={}",
                    b.id,
                    e
                );
            }
        }
        let binding_project = binding.and_then(|b| b.project_id);
        let mut project_id = resolve_project_id(binding_project, channel.po.scope_project.clone());
        // 跨渠道项目派生（L3）：本渠道（L1 会话绑定 / L2 渠道 scope_project）都没有
        // 归属时，才看「同群其它渠道」的绑定——该 chat 的全部绑定行里非空 project_id
        // 去重后恰好 1 个才采信；≥2 个不同 / 0 个 / 查询失败 → 不填（不阻断入站）。
        // 维度：同 channel_type + 同租户 + 同组织（ctx 是 system 上下文没有组织，
        // 用已解析渠道自带的 org_id）。只读派生、不回写 project_id。
        if project_id.is_none() {
            match self
                .conversation_dao
                .query_by_chat_id(
                    ctx.clone(),
                    chat_id,
                    Some(ChannelType::Lark),
                    Some(tenant_key),
                    Some(&channel.po.org_id),
                )
                .await
            {
                Ok(bindings) => match pick_cross_channel_project(
                    bindings.iter().map(|b| b.project_id.as_deref()),
                ) {
                    CrossChannelProject::Unique(id) => {
                        log_info!(
                            &ctx,
                            "lark_adapt",
                            "cross-channel project fallback adopted: chat_id={} project_id={}",
                            chat_id,
                            id
                        );
                        project_id = Some(id);
                    }
                    CrossChannelProject::Ambiguous(candidates) => {
                        log_warn!(
                            &ctx,
                            "lark_adapt",
                            "cross-channel project fallback skipped (ambiguous): chat_id={} candidates={:?}",
                            chat_id,
                            candidates
                        );
                    }
                    CrossChannelProject::None => {}
                },
                Err(e) => {
                    log_warn!(
                        &ctx,
                        "lark_adapt",
                        "cross-channel project lookup failed (not filled): chat_id={} err={}",
                        chat_id,
                        e
                    );
                }
            }
        }

        Ok(Some(AdaptedMessage {
            from_id,
            from_role: common::enums::MessageRole::User,
            to_agent_id,
            channel_type: ChannelType::Lark,
            channel_id: Some(channel.po.id.clone()),
            is_group: event.is_group(),
            addressed_to_agent: matches_bot_mention(event, &channel.config().lark_bot_open_id),
            content,
            project_id,
            // 命中消息链时继承直接父消息的 task_id；无链 / 查不到则 None。
            task_id: inherited_task_id,
            reply_to_id,
            external: common::models::ExternalMessageContext {
                // 本消息的平台侧 ID 也落库留痕，供后续回复反查
                external_key: Some(format!(
                    "{}:{}",
                    ChannelType::Lark.as_str(),
                    event.event.message.message_id
                )),
                // 话题消息携带 thread_id（同话题内所有消息共享）；普通消息为 None
                thread_id: event
                    .event
                    .message
                    .thread_id
                    .clone()
                    .filter(|s| !s.is_empty()),
                // 私聊 / 群聊都有会话 ID：统一落库，作为入站路由与会话绑定键
                chat_id: Some(chat_id.to_string()).filter(|s| !s.is_empty()),
                external_mentions,
            },
            attachments,
            audio,
        }))
    }

    /// 构建「机器人 open_id → 内部 Agent ID」映射（限同一飞书应用）
    ///
    /// 渠道配置 `lark_bot_open_id` 记录机器人自身 open_id；群消息 `mentions` 里
    /// 被 @ 的机器人按此映射到本系统 Agent，正文即可替换为内部提及协议。
    /// 多应用隔离：同一 open_id 可能存在于不同应用，按渠道引用凭证的 app_id 过滤。
    ///
    /// **歧义安全**：一个 bot 可能被多个渠道 / Agent 复用，此时无法确定指向哪个
    /// Agent——该 open_id 不参与替换（保留 `@name` 展示），避免随机路由。
    async fn collect_bot_agent_map(
        &self,
        ctx: RequestContext,
        app_id: &str,
    ) -> Result<HashMap<String, String>> {
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Lark),
            only_enabled: true,
            ..Default::default()
        };
        let page = self
            .message_channel_dal
            .query_channels(ctx.clone(), query)
            .await?;
        let mut cache: HashMap<String, Option<UserCredentialPo>> = HashMap::new();
        // None 表示「同一 bot 映射到多个 Agent」的歧义态
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        for channel in page.items {
            let Some(bot_open_id) = channel
                .config()
                .lark_bot_open_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(agent_id) = channel.agent_id() else {
                continue;
            };
            let Some(credential_id) = channel
                .config()
                .lark_credential_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(row) = self
                .cached_credential(&mut cache, ctx.clone(), credential_id)
                .await
            else {
                continue;
            };
            if Self::resolve_credentials_from_row(&row, &channel)
                .map(|c| c.app_id)
                .as_deref()
                == Some(app_id)
            {
                merge_bot_agent_binding(&mut seen, bot_open_id, agent_id);
            }
        }
        Ok(seen
            .into_iter()
            .filter_map(|(bot_open_id, agent_id)| agent_id.map(|agent| (bot_open_id, agent)))
            .collect())
    }

    /// 按外部会话查询已绑定的渠道（会话为空 / 渠道停用或已删除视为未绑定）
    async fn find_channel_by_conversation(
        &self,
        ctx: RequestContext,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
    ) -> Result<Option<MessageChannel>> {
        if chat_id.is_empty() {
            return Ok(None);
        }
        let Some(channel_id) = self
            .conversation_dao
            .find_channel_id(ctx.clone(), ChannelType::Lark, app_id, tenant_key, chat_id)
            .await?
        else {
            return Ok(None);
        };
        let channel = self
            .message_channel_dal
            .get_channel(ctx, &channel_id)
            .await?;
        Ok(channel.filter(|c| c.po.status == ChannelStatus::Active))
    }

    /// 写入 / 刷新「会话 → 渠道」绑定（失败只告警，不阻断入站）
    async fn bind_conversation(
        &self,
        ctx: RequestContext,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
        channel: &MessageChannel,
        chat_type: &str,
    ) {
        let channel_id = channel.po.id.as_str();
        if chat_id.is_empty() || channel_id.is_empty() {
            return;
        }
        // 群会话 best-effort 同步群名（只在首次绑定发生；无权限/失败留空，不阻断入站）
        let display_name = if chat_type == "group" {
            match self.resolve_channel_credentials(ctx.clone(), channel).await {
                Some(credentials) => {
                    match self.lark_dao.get_chat_name(&credentials, chat_id).await {
                        Ok(name) => name,
                        Err(e) => {
                            log_warn!(
                                "lark chat name lookup failed (leave empty): chat_id={} err={}",
                                chat_id,
                                e
                            );
                            None
                        }
                    }
                }
                None => None,
            }
        } else {
            None
        };
        let now = chrono::Utc::now().timestamp_millis();
        let binding = crate::models::message_channel_conversation::MessageChannelConversationPo {
            id: common::new_id!(MessageChannelConversation),
            channel_type: ChannelType::Lark,
            external_app_id: app_id.to_string(),
            external_tenant_key: tenant_key.to_string(),
            external_chat_id: chat_id.to_string(),
            channel_id: channel_id.to_string(),
            project_id: None,
            chat_type: chat_type.to_string(),
            display_name,
            user_id: None,
            created_at: now,
            updated_at: now,
        };
        if let Err(e) = self.conversation_dao.upsert(ctx, &binding).await {
            log_warn!(
                "lark conversation bind failed: app_id={} tenant={} chat_id={} channel_id={} err={}",
                app_id,
                tenant_key,
                chat_id,
                channel_id,
                e
            );
        }
    }

    /// 机器人进群事件建档：机器人被拉进群即落一条群会话记录（`chat_type = "group"`）
    ///
    /// 与入站消息共用 bind_conversation 的 upsert（零新增 SQL），但**只新建、
    /// 不覆盖**：已有活绑定（含专属渠道绑定）一律原样保留 —— 入群事件不是用户
    /// 绑定动作，不能把会话改绑到通用渠道。
    ///
    /// 返回 `true` = 本次新落一条绑定；`false` = 入参为空 / 已有活绑定 /
    /// 找不到可用渠道（含 lark_listen_inbound = false 与只有专属渠道的情形）。
    pub async fn bind_bot_added_conversation(
        &self,
        ctx: RequestContext,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
    ) -> Result<bool> {
        let chat_id = chat_id.trim();
        if chat_id.is_empty() || app_id.is_empty() {
            log_info!(
                "lark bot added conversation skipped: empty chat_id or app_id (app_id={})",
                app_id
            );
            return Ok(false);
        }
        // 已有活绑定不覆盖：防入群事件把已绑定的会话（含专属渠道绑定）改绑到通用渠道
        if self
            .find_channel_by_conversation(ctx.clone(), app_id, tenant_key, chat_id)
            .await?
            .is_some()
        {
            log_info!(
                "lark bot added conversation skipped: already bound (app_id={} tenant={} chat_id={})",
                app_id,
                tenant_key,
                chat_id
            );
            return Ok(false);
        }
        let Some(channel) = self.find_channel_by_app_id(ctx.clone(), app_id).await? else {
            log_info!(
                "lark bot added conversation skipped: no available channel (app_id={} chat_id={})",
                app_id,
                chat_id
            );
            return Ok(false);
        };
        self.bind_conversation(ctx, app_id, tenant_key, chat_id, &channel, "group")
            .await;
        log_info!(
            "lark bot added conversation bound: app_id={} tenant={} chat_id={} channel_id={}",
            app_id,
            tenant_key,
            chat_id,
            channel.po.id
        );
        Ok(true)
    }
}

/// 入站项目归属：会话绑定优先，为空才回退渠道 scope_project（纯函数便于测试）
fn resolve_project_id(
    binding_project: Option<String>,
    channel_scope: Option<String>,
) -> Option<String> {
    binding_project
        .filter(|id| !id.is_empty())
        .or_else(|| channel_scope.filter(|id| !id.is_empty()))
}

/// 入站发送者身份（from_id）三级选择：会话绑 user → 专属渠道 → 渠道归属者。
/// 空串视为无值。纯函数便于测试。
fn resolve_inbound_from_id<'a>(
    bound_user: Option<&'a str>,
    exclusive_user: Option<&'a str>,
    channel_owner: &'a str,
) -> &'a str {
    bound_user
        .filter(|id| !id.is_empty())
        .or_else(|| exclusive_user.filter(|id| !id.is_empty()))
        .unwrap_or(channel_owner)
}

/// 群消息是否 @ 了本应用机器人（未配置 bot_open_id 时无法判定，放行）
fn matches_bot_mention(event: &LarkMessageEvent, bot_open_id: &Option<String>) -> bool {
    let Some(bot_open_id) = bot_open_id.as_deref().filter(|s| !s.is_empty()) else {
        return true;
    };
    event
        .event
        .message
        .mentions
        .iter()
        .any(|mention| mention_raw_id(mention).0 == bot_open_id)
}

/// 提取 mention 的稳定 ID 与类型（优先 open_id，其次 user_id / union_id）
fn mention_raw_id(mention: &LarkMention) -> (&str, &'static str) {
    if !mention.id.open_id().is_empty() {
        (mention.id.open_id(), "open_id")
    } else if let Some(user_id) = mention.id.user_id() {
        (user_id, "user_id")
    } else if let Some(union_id) = mention.id.union_id() {
        (union_id, "union_id")
    } else {
        ("", "open_id")
    }
}

/// 合并一条「bot open_id → agent」候选
///
/// 同一 bot 指向多个 Agent 时无法确定映射目标，标记为歧义（`None`）——
/// 调用方据此保留 `@name` 展示，避免随机路由。
fn merge_bot_agent_binding(
    seen: &mut HashMap<String, Option<String>>,
    bot_open_id: &str,
    agent_id: &str,
) {
    match seen.entry(bot_open_id.to_string()) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(Some(agent_id.to_string()));
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            if slot.get().as_deref() != Some(agent_id) {
                slot.insert(None);
            }
        }
    }
}

/// 生成平台原始提及存档 + 正文展示文本
///
/// `matched_agent` 有值（命中内部 Agent）→ 内部提及协议 `[@name](agent:<id>)`；
/// 否则 → `@name` 原样展示。平台原始 ID 始终以 `platform:` 前缀存档。
fn build_mention_display(
    mention: &LarkMention,
    matched_agent: Option<&str>,
    platform: &str,
) -> (ExternalMention, String) {
    let (raw_id, id_type) = mention_raw_id(mention);
    let name = mention.name.trim();
    let display_name = if name.is_empty() { raw_id } else { name };
    let display = match matched_agent {
        Some(agent_id) => {
            common::mention::format_mention(MentionKind::Agent, agent_id, display_name)
        }
        None => format!("@{}", display_name),
    };
    let external = ExternalMention {
        key: mention.key.clone(),
        id: format!("{}:{}", platform, raw_id),
        id_type: id_type.to_string(),
        name: mention.name.clone(),
        tenant_key: Some(mention.tenant_key.clone()).filter(|s| !s.is_empty()),
        union_id: mention.id.union_id().map(str::to_string),
        user_id: mention.id.user_id().map(str::to_string),
    };
    (external, display)
}

// ==================== LarkCredentialDal 实现 ====================

#[async_trait::async_trait]
impl LarkCredentialDal for LarkDalImpl {
    async fn resolve_credentials_for_user(
        &self,
        ctx: &RequestContext,
    ) -> Result<Option<(LarkAppCredentials, String)>> {
        let Some(user_id) = ctx.user_id.clone() else {
            return Ok(None);
        };
        // 复用调用方上下文的 storage，避免依赖全局单例（测试友好）
        let query_ctx = ctx.to_builder().build();
        // 用户默认 Lark 凭证（可能为 None：未设默认且无活跃凭证）
        let default_id = self
            .credential_dao
            .find_default(query_ctx.clone(), &user_id, CredentialKind::LarkApp, None)
            .await?
            .map(|po| po.id);
        let query = MessageChannelQuery {
            user_id: Some(user_id),
            channel_type: Some(ChannelType::Lark),
            only_enabled: true,
            ..Default::default()
        };
        let page = self
            .message_channel_dal
            .query_channels(query_ctx.clone(), query)
            .await?;
        // 凭证行按 ID 缓存（同凭证被多渠道引用时免重复查库）
        let mut cache: HashMap<String, Option<UserCredentialPo>> = HashMap::new();
        let mut fallback: Option<(LarkAppCredentials, String)> = None;
        for channel in &page.items {
            let Some(credential_id) = channel
                .config()
                .lark_credential_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(row) = self
                .cached_credential(&mut cache, query_ctx.clone(), credential_id)
                .await
            else {
                continue;
            };
            let Some(credentials) = Self::resolve_credentials_from_row(&row, channel) else {
                continue;
            };
            let mode = identity_mode_of(channel);
            let is_default = default_id.as_deref() == Some(credential_id);
            if is_default {
                return Ok(Some((credentials, mode)));
            }
            if fallback.is_none() {
                fallback = Some((credentials, mode));
            }
        }
        Ok(fallback)
    }

    async fn resolve_channel_app_id(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
    ) -> Option<String> {
        self.resolve_channel_credentials(ctx, channel)
            .await
            .map(|c| c.app_id)
    }

    async fn find_channels_by_credential_id(
        &self,
        credential_id: &str,
    ) -> Result<Vec<MessageChannel>> {
        let ctx = RequestContext::new_system();
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Lark),
            ..Default::default()
        };
        let page = self.message_channel_dal.query_channels(ctx, query).await?;
        Ok(page
            .items
            .into_iter()
            // 已删除渠道不再计入引用（软删除：status=Deleted）
            .filter(|c| c.po.status != ChannelStatus::Deleted)
            .filter(|c| c.config().lark_credential_id.as_deref() == Some(credential_id))
            .collect())
    }

    async fn find_channel_by_lark_identity(
        &self,
        ctx: RequestContext,
        app_id: &str,
        open_id: &str,
    ) -> Result<Option<MessageChannel>> {
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Lark),
            only_enabled: true,
            ..Default::default()
        };
        let page = self
            .message_channel_dal
            .query_channels(ctx.clone(), query)
            .await?;

        // 候选渠道可能引用同一凭证——复用 cached_credential 消除逐渠道查库（F10）
        let mut cache: HashMap<String, Option<UserCredentialPo>> = HashMap::new();
        for channel in page.items {
            let config = channel.config();
            if !config.lark_listen_inbound.unwrap_or(true) {
                continue;
            }
            if config.lark_open_id.as_deref().map(str::trim) != Some(open_id.trim()) {
                continue;
            }
            let Some(credential_id) = config
                .lark_credential_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(row) = self
                .cached_credential(&mut cache, ctx.clone(), credential_id)
                .await
            else {
                continue;
            };
            if Self::resolve_credentials_from_row(&row, &channel)
                .map(|c| c.app_id)
                .as_deref()
                == Some(app_id)
            {
                return Ok(Some(channel));
            }
        }
        Ok(None)
    }

    async fn find_channel_by_app_id(
        &self,
        ctx: RequestContext,
        app_id: &str,
    ) -> Result<Option<MessageChannel>> {
        let query = MessageChannelQuery {
            channel_type: Some(ChannelType::Lark),
            only_enabled: true,
            ..Default::default()
        };
        let page = self
            .message_channel_dal
            .query_channels(ctx.clone(), query)
            .await?;

        let mut cache: HashMap<String, Option<UserCredentialPo>> = HashMap::new();
        // 同 app 可能有多个通用渠道：默认凭证优先，其次沿用 query_channels 的
        // created_at DESC（最新优先），保证兜底身份与 Agent 稳定可预期。
        let mut candidates: Vec<(bool, MessageChannel)> = Vec::new();
        for channel in page.items {
            if !channel.config().lark_listen_inbound.unwrap_or(true) {
                continue;
            }
            // 只取通用渠道：配了 lark_open_id 的专属渠道不能作为未绑定发送者的兜底，
            // 否则会绕过专属渠道门禁（见 adapt_lark 第 3 步）。
            if channel
                .config()
                .lark_open_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                continue;
            }
            let Some(credential_id) = channel
                .config()
                .lark_credential_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(row) = self
                .cached_credential(&mut cache, ctx.clone(), credential_id)
                .await
            else {
                continue;
            };
            if Self::resolve_credentials_from_row(&row, &channel)
                .map(|c| c.app_id)
                .as_deref()
                == Some(app_id)
            {
                candidates.push((row.is_default, channel));
            }
        }
        candidates.sort_by_key(|(is_default, _)| std::cmp::Reverse(*is_default));
        Ok(candidates.into_iter().next().map(|(_, c)| c))
    }

    async fn resolve_bot_open_id(
        &self,
        ctx: RequestContext,
        credential_id: &str,
    ) -> Result<Option<String>> {
        let Some(row) = self.load_credential_row(ctx, credential_id).await else {
            return Ok(None);
        };
        let common::models::CredentialDetail::LarkApp {
            app_id, app_secret, ..
        } = &row.detail.0
        else {
            return Ok(None);
        };
        let app_secret = match crate::pkg::crypto::decrypt_channel_secret(app_secret) {
            Ok(secret) => secret,
            Err(e) => {
                log_warn!(
                    "lark bot open_id skipped: credential decrypt failed credential_id={} err={}",
                    credential_id,
                    e
                );
                return Ok(None);
            }
        };
        let credentials = LarkAppCredentials {
            app_id: app_id.clone(),
            app_secret,
        };
        match self.lark_dao.get_bot_open_id(&credentials).await {
            Ok(open_id) => Ok(open_id),
            // 自动回填尽力而为：上游失败不阻断渠道创建/更新
            Err(e) => {
                log_warn!("lark bot open_id query failed: app_id={} err={}", app_id, e);
                Ok(None)
            }
        }
    }
}

// ==================== LarkListenerDal 实现 ====================

#[async_trait::async_trait]
impl LarkListenerDal for LarkDalImpl {
    async fn ensure_listener_for(&self, app_id: &str) -> Result<()> {
        if !self.is_running() {
            // 适配中台尚未启动（如服务启动早期），交由 start() 统一拉起
            return Ok(());
        }
        let candidates = self.query_enabled_lark_channels().await?;
        let sys_ctx = RequestContext::new_system();
        let mut cache: HashMap<String, Option<UserCredentialPo>> = HashMap::new();
        let mut found = None;
        for channel in candidates {
            if !listens_inbound(&channel) {
                continue;
            }
            let Some(credential_id) = channel
                .config()
                .lark_credential_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(row) = self
                .cached_credential(&mut cache, sys_ctx.clone(), credential_id)
                .await
            else {
                continue;
            };
            let Some(credentials) = Self::resolve_credentials_from_row(&row, &channel) else {
                continue;
            };
            if credentials.app_id == app_id {
                found = Some(credentials);
                break;
            }
        }
        let credentials = match found {
            Some(c) => c,
            None => return Ok(()),
        };
        self.lark_dao.start_event_listener(credentials).await
    }

    async fn release_listener_if_unused(&self, app_id: &str) -> Result<()> {
        let channels = self.query_enabled_lark_channels().await?;
        let sys_ctx = RequestContext::new_system();
        let mut cache: HashMap<String, Option<UserCredentialPo>> = HashMap::new();
        let mut still_needed = false;
        for channel in channels {
            if !listens_inbound(&channel) {
                continue;
            }
            let Some(credential_id) = channel
                .config()
                .lark_credential_id
                .as_deref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(row) = self
                .cached_credential(&mut cache, sys_ctx.clone(), credential_id)
                .await
            else {
                continue;
            };
            let Some(credentials) = Self::resolve_credentials_from_row(&row, &channel) else {
                continue;
            };
            if credentials.app_id == app_id {
                still_needed = true;
                break;
            }
        }
        if !still_needed {
            self.lark_dao.stop_event_listener(app_id).await?;
        }
        Ok(())
    }

    async fn sync_listener_for_channel(&self, ctx: RequestContext, channel: &MessageChannel) {
        let Some(app_id) = self.resolve_channel_app_id(ctx, channel).await else {
            return;
        };
        let listen = channel.config().lark_listen_inbound.unwrap_or(true);
        let result = if channel.is_enabled() && listen {
            self.ensure_listener_for(&app_id).await
        } else {
            self.release_listener_if_unused(&app_id).await
        };
        if let Err(e) = result {
            log_warn!(
                "lark listener sync failed (ignored): channel_id={} app_id={} err={}",
                channel.po.id,
                app_id,
                e
            );
        }
    }

    async fn release_listener_for_channel(&self, ctx: RequestContext, channel: &MessageChannel) {
        let Some(app_id) = self.resolve_channel_app_id(ctx, channel).await else {
            return;
        };
        if let Err(e) = self.release_listener_if_unused(&app_id).await {
            log_warn!(
                "lark listener release failed (ignored): channel_id={} app_id={} err={}",
                channel.po.id,
                app_id,
                e
            );
        }
    }

    async fn handover_listeners_after_credential_change(
        &self,
        old_app_id: &str,
        new_app_id: &str,
        secret_changed: bool,
    ) {
        let result: Result<()> = async {
            if old_app_id != new_app_id {
                self.release_listener_if_unused(old_app_id).await?;
                self.ensure_listener_for(new_app_id).await
            } else if secret_changed {
                self.lark_dao.stop_event_listener(old_app_id).await?;
                self.ensure_listener_for(old_app_id).await
            } else {
                Ok(())
            }
        }
        .await;
        if let Err(e) = result {
            log_warn!(
                "lark credential change listener handover failed (ignored): old_app_id={} new_app_id={} err={}",
                old_app_id,
                new_app_id,
                e
            );
        }
    }

    async fn listener_stats(&self) -> common::api::LarkWsMetrics {
        self.lark_dao.listener_stats().await
    }

    fn base(&self) -> &dyn MessageChannelDal {
        self.message_channel_dal.as_ref()
    }
}

// ==================== 总 trait 空实现 ====================

impl super::LarkDal for LarkDalImpl {}

// ==================== MessageInboundAdapter 实现 ====================
//
// 实现消息入站适配器 trait，向中台注册后由 consumer 统一启停。
// 入站事件链路：DAO WS adapter publish AOP 事件 → consumer/lark_inbound 异步消费
// → adapt_lark 转换 → MessageAdapterCallback 投递上层。

#[async_trait::async_trait]
impl MessageInboundAdapter for LarkDalImpl {
    fn channel_type(&self) -> ChannelType {
        ChannelType::Lark
    }

    async fn start(&self, _callback: Arc<dyn MessageAdapterCallback>) -> Result<()> {
        // 投递回调统一由中台 start_all 登记持有（消费侧经中台取用），
        // 本实现不再自存回调句柄
        {
            let mut running = self
                .running
                .write()
                .map_err(|e| err!(Internal, "lark adapter running lock poisoned: {}", e))?;
            if *running {
                return Err(err!(Conflict, "lark message adapter already running"));
            }
            *running = true;
        }

        // 渠道数据驱动：查询全部启用且开启入站监听的飞书渠道，按引用凭证 app_id 去重建连
        let channels = self.query_enabled_lark_channels().await?;
        let sys_ctx = RequestContext::new_system();
        let mut by_app: HashMap<String, (MessageChannel, LarkAppCredentials)> = HashMap::new();
        for channel in channels {
            if !listens_inbound(&channel) {
                continue;
            }
            let Some(credentials) = self
                .resolve_channel_credentials(sys_ctx.clone(), &channel)
                .await
            else {
                log_warn!(
                    "lark adapter start skipped channel {}: credential reference unresolved",
                    channel.po.id
                );
                continue;
            };
            by_app
                .entry(credentials.app_id.clone())
                .or_insert((channel, credentials));
        }

        for (app_id, (_channel, credentials)) in by_app {
            if let Err(e) = self.lark_dao.start_event_listener(credentials).await {
                // 单应用建连失败不阻塞其他应用
                log_error!("lark adapter start failed for app_id={}: {}", app_id, e);
            }
        }
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        {
            let mut running = self
                .running
                .write()
                .map_err(|e| err!(Internal, "lark adapter running lock poisoned: {}", e))?;
            if !*running {
                return Ok(());
            }
            *running = false;
        }

        self.lark_dao.stop_all_event_listeners().await?;
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.read().map(|r| *r).unwrap_or(false)
    }
}

// ==================== AOP Producer：入站收尾归属 ====================
//
// 飞书侧**没有游标可推进**（`FrameAction::Continue` 是 WS 读循环控制，
// 不是服务端确认 —— 设计稿 §8 已澄清）→ `on_consumed` 无事可做。
// 但本实现**仍然注册**，因为 P6 需要一个能回答「还要不要重投」的归属方：
// 消费者把适配失败上报 `Err` 后，无生产者时框架只能按 `Err → Nack` 无限重投
// （`finish_consumption` 的 `delivery_of` 分支），一条坏消息就会刷成重投风暴。
//
// 判定由消费者侧的 `Consumer::decide_retry` 默认策略完成（永久错误码 / 累计次数上限），
// 生产者不再参与 —— 它只保留一件事：`on_consumed` 是不可有害的空实现。
// 之所以**仍然注册**：飞书侧「成败与否都由这一个收尾出口表达」，
// 将来加管理员告警或审计时有明确的落点。

#[async_trait::async_trait]
impl crate::pkg::aop::Producer for LarkDalImpl {
    fn name(&self) -> &str {
        "lark_inbound"
    }

    fn topic(&self) -> common::enums::EventTopic {
        common::enums::EventTopic::LarkInboundMessage
    }

    /// 事件生命周期终结（成功消费 **或** 被放弃）时的收尾
    ///
    /// 飞书无游标/无判据可推进 —— 只留一条 debug 便于对账，不做任何写操作。
    /// ⚠️ 本回调**必须幂等**：回调先于 `queue.ack`，进程崩溃/重投时可能重复触发。
    async fn on_consumed(&self, _ctx: &RequestContext, event: &serde_json::Value) -> Result<()> {
        log_debug!(
            "[lark_inbound] event lifecycle ended: event_id={}",
            event
                .get("event_id")
                .and_then(|v| v.as_str())
                .unwrap_or("<none>")
        );
        Ok(())
    }
}
/// 消息链 task_id 继承判定（纯函数，便于单测）：
/// 仅当本条消息命中飞书消息链（`parent_id` / `root_id` 反查到内部父消息）时，
/// 才沿用父消息的 task_id；无链 / 父消息无 task_id ⇒ 不猜，返回 None。
///
/// 语义：同一消息链（回复 / 话题）里的消息大概率属于同一任务，把 task 上下文
/// 沿链传播，避免用户在群里追问时丢失 task 归属。只取**直接父消息**，不递归
/// 向上（父消息若已归 task，其自身 task_id 即继承自更早祖先，一层足够）。
fn resolve_inherited_task_id(has_parent: bool, parent_task_id: Option<&str>) -> Option<String> {
    if !has_parent {
        return None;
    }
    parent_task_id.filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
#[path = "impl_tests.rs"]
mod tests;
