//! 飞书渠道 DAO 模块
//!
//! 负责飞书渠道的消息推送和事件接收，对飞书开放平台 API 的完整封装：
//! - HTTP API：tenant_access_token 获取、消息发送、连接测试
//! - WebSocket 长连接：订阅 `im.message.receive_v1` 事件
//!
//! 飞书 SDK 全部封装在本模块（DAO 层），符合"封装为 dao 即可"的架构决策。
//! 参考 `SsePushDao` 有状态 DAO 先例，本 DAO 管理 WebSocket 长连接状态。
//!
//! # 多应用模型
//!
//! 凭证不再来自全局配置，而是按调用传入（渠道配置）：
//! - token 缓存按 app_id 键控（per-app）
//! - WS 长连接按 app_id 键控，一个自建应用一条连接

use crate::models::message::Message;
use crate::models::message_channel::MessageChannel;
use crate::models::user_credential::UserCredentialPo;
use crate::pkg::RequestContext;
use common::api::LarkWsMetrics;
use common::error::{Result, err};
use common::models::{CredentialDetail, CredentialKind};

pub mod error;
pub mod http;
pub mod outbound_render;
pub mod pbbp2;
pub mod token;
pub mod ws;

pub use error::{LarkResponse, LarkWsError};
pub use token::SharedTokenCache;

/// 飞书自建应用凭证（轻量结构，由渠道配置构造）
#[derive(Clone)]
pub struct LarkAppCredentials {
    /// 飞书 App ID
    pub app_id: String,
    /// 飞书 App Secret
    pub app_secret: String,
}

impl std::fmt::Debug for LarkAppCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 脱敏：绝不输出 app_secret 明文
        f.debug_struct("LarkAppCredentials")
            .field("app_id", &self.app_id)
            .field("app_secret", &"***")
            .finish()
    }
}

/// 从凭证行解析飞书应用凭证（纯函数，可测）
///
/// 解析规则：凭证行（已由调用方经 `UserCredentialDao::find_by_id` 按
/// 渠道 `lark_credential_id` 查得）→ 校验 kind=LarkApp → 解密 secret；
/// 任一环节失败返回引导性错误（前端提示去飞书集成页绑定/补全凭证）。
pub fn resolve_lark_credentials(
    credential: &UserCredentialPo,
    channel: &MessageChannel,
) -> Result<LarkAppCredentials> {
    let credential_id = credential.id.as_str();
    if credential.kind != CredentialKind::LarkApp {
        return Err(err!(
            InvalidRequest,
            "飞书渠道引用的凭证类型不匹配 channel_id={} credential_id={}",
            channel.po.id,
            credential_id
        ));
    }
    let CredentialDetail::LarkApp {
        app_id, app_secret, ..
    } = &credential.detail.0
    else {
        return Err(err!(
            InvalidRequest,
            "飞书渠道引用的凭证类型不匹配 channel_id={} credential_id={}",
            channel.po.id,
            credential_id
        ));
    };
    let app_secret = crate::pkg::crypto::decrypt_channel_secret(app_secret).map_err(|e| {
        err!(
            Internal,
            "飞书凭证 app_secret 解密失败 channel_id={} credential_id={}: {}",
            channel.po.id,
            credential_id,
            e
        )
    })?;
    Ok(LarkAppCredentials {
        app_id: app_id.clone(),
        app_secret,
    })
}

/// 飞书「引用回复」参数（DAL 已把渠道无关的回复目标解析为飞书原生语义）
///
/// DAL 层负责读取父消息外部键并剥离渠道前缀；DAO 只接收可直接用于
/// `POST /open-apis/im/v1/messages/:message_id/reply` 的原生参数。
#[derive(Debug, Clone)]
pub struct LarkReply {
    /// 待回复消息的飞书 message_id（`om_xxx`）
    pub message_id: String,
    /// 是否以话题形式回复（父消息属于话题时置 true）
    pub in_thread: bool,
    /// 父消息所属会话 ID（飞书 `oc_xxx`；私聊 / 群聊均有）
    ///
    /// 回复端点按父消息定位会话，本字段仅用于日志与后续兜底判断。
    pub chat_id: Option<String>,
}

/// 飞书消息资源（图片等）下载结果
#[derive(Debug, Clone)]
pub struct LarkImageResource {
    /// 资源字节
    pub bytes: Vec<u8>,
    /// MIME 类型（取自响应 `Content-Type`，缺省按 `image/jpeg`）
    pub mime_type: String,
}

/// 飞书渠道 DAO 接口
///
/// 职责：
/// - `push`：推送消息到飞书用户（出站，凭证由 DAL 解析后传入）
/// - `download_image_resource`：按 message_id + image_key 下载入站图片资源
/// - `test_connection`：测试渠道凭证是否可用
/// - `start_event_listener`：按应用启动 WebSocket 长连接接收事件（入站）
/// - `stop_event_listener` / `stop_all_event_listeners`：停止事件监听
///
/// 分层约束：DAO 不依赖其他 DAO，凭证解析归 DAL 层（见 `dal::message_channel`），
/// 本 DAO 只接收已解析的 `LarkAppCredentials` 执行出站调用。
/// 入站事件经 AOP 事件总线（`LarkInboundEvent`）二次分发，DAO 不回调任何业务方。
#[async_trait::async_trait]
pub trait LarkDao: Send + Sync {
    /// 推送消息到飞书用户
    ///
    /// # 参数
    /// - `ctx`: 请求上下文
    /// - `message`: 消息实体
    /// - `channel`: 消息渠道配置（取 `lark_open_id`）
    /// - `credentials`: 已解析的飞书应用凭证（DAL 层从渠道引用解析）
    /// - `reply`: 引用回复参数；`None` 时走普通发送端点（`POST /messages`），
    ///   `Some` 时走回复端点（`POST /messages/:message_id/reply`）
    /// - `attachments`: 正文中 `attachment:` 引用解析出的附件字节；图片以
    ///   `msg_type:image`、其余以 `msg_type:file` 逐条独立发出，单条失败仅告警
    ///
    /// 返回飞书侧 message_id（om_xxx），DAL 层据此回写消息的外部键映射，
    /// 供后续入站回复反查父消息、贯通跨渠道消息链。图片消息的 ID 不参与回写。
    async fn push(
        &self,
        ctx: RequestContext,
        message: &Message,
        channel: &MessageChannel,
        credentials: &LarkAppCredentials,
        reply: Option<&LarkReply>,
        attachments: &[crate::models::outbound_media::OutboundAttachment],
    ) -> Result<Option<String>>;

    /// 给指定消息添加表情回复（入站「轻回执」）
    ///
    /// 对应 `POST /open-apis/im/v1/messages/{message_id}/reactions`。
    /// `message_id` 为飞书原生 `om_xxx`（DAL 已剥离 `lark:` 前缀）；
    /// `emoji_type` 必须使用官方枚举值（如 `OnIt` / `Get`，大小写敏感）。
    async fn add_reaction(
        &self,
        ctx: RequestContext,
        credentials: &LarkAppCredentials,
        message_id: &str,
        emoji_type: &str,
    ) -> Result<()>;

    /// 查询应用机器人自身 open_id（群聊 @ 识别用）
    ///
    /// 对应 `GET /open-apis/bot/v3/info`。渠道创建/更新时自动回填
    /// `lark_bot_open_id`；群消息 mentions 据此映射到内部 Agent。
    /// 机器人信息缺失时返回 `None`。
    async fn get_bot_open_id(&self, credentials: &LarkAppCredentials) -> Result<Option<String>>;

    /// 查询会话名称（群名 / 会话名），用于项目绑群下拉展示
    ///
    /// 对应 `GET /open-apis/im/v1/chats/{chat_id}` 的 `data.name`。
    /// 无 `im:chat:readonly` 权限 / 私聊 / 查询失败均返回 `None`，由 DAL 降级留空。
    async fn get_chat_name(
        &self,
        credentials: &LarkAppCredentials,
        chat_id: &str,
    ) -> Result<Option<String>>;

    /// 下载入站图片资源
    ///
    /// 对应 `GET /open-apis/im/v1/messages/{message_id}/resources/{file_key}?type=image`。
    /// `credentials` 由 DAL 层解析传入；`file_key` 即图片消息 content 中的 `image_key`。
    /// 返回字节与 MIME；超时 / 超限 / 非 2xx 均返回错误，由调用方决定降级策略。
    async fn download_image_resource(
        &self,
        ctx: RequestContext,
        credentials: &LarkAppCredentials,
        message_id: &str,
        file_key: &str,
    ) -> Result<LarkImageResource>;

    /// 下载入站语音资源（`type=file`；飞书语音为 Ogg Opus）
    async fn download_audio_resource(
        &self,
        ctx: RequestContext,
        credentials: &LarkAppCredentials,
        message_id: &str,
        file_key: &str,
    ) -> Result<LarkImageResource>;

    /// 测试飞书渠道凭证是否可用（获取 tenant_access_token）
    ///
    /// `credentials` 由 DAL 层解析传入，DAO 不做凭证解析。
    async fn test_connection(
        &self,
        ctx: RequestContext,
        credentials: &LarkAppCredentials,
    ) -> Result<()>;

    /// 启动指定应用的飞书事件监听（WebSocket 长连接）
    ///
    /// 入站事件经 AOP 事件总线分发（`LarkInboundEvent`）。
    /// 按 app_id 去重：已连接时幂等返回 Ok。
    async fn start_event_listener(&self, credentials: LarkAppCredentials) -> Result<()>;

    /// 停止指定应用的事件监听
    ///
    /// 关闭 WebSocket 连接并等待任务退出。未启动时返回 Ok(())。
    async fn stop_event_listener(&self, app_id: &str) -> Result<()>;

    /// 停止全部应用的事件监听（优雅退出）
    async fn stop_all_event_listeners(&self) -> Result<()>;

    /// 查询指定应用是否正在监听
    async fn is_listening(&self, app_id: &str) -> bool;

    /// 全量 WS 连接监控快照（挂入 health metrics）
    async fn listener_stats(&self) -> LarkWsMetrics;
}

// ==================== 单例管理 ====================

pub use self::http::{dao, init, new};
