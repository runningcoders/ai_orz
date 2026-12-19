//! 微信渠道 DAO 模块
//!
//! 负责微信渠道（iLink，阶段一）的消息推送与入站长轮询：
//! - 出站 `push`：`sendmessage`（context_token / 对端标识取自渠道，凭证由 DAL 解析传入）
//! - 入站：受管长轮询循环（`ilink.rs` registry，收帧 publish AOP 事件）
//!
//! 对 iLink 协议的封装集中在 `ilink.rs`（协议变更只影响该文件），
//! 详见 docs/design/wechat_channel_integration_design.md §5。

use crate::models::message_channel::MessageChannel;
use crate::pkg::RequestContext;

use self::ilink::IlinkChannelCredentials;

/// iLink 接入域默认值（登录响应 baseurl 优先）
pub use crate::pkg::wechat_ilink::ILINK_DEFAULT_BASE_URL;

/// 入站图片下载结果（CDN 密文解密后的明文字节）
#[derive(Debug, Clone)]
pub struct IlinkDownloadedImage {
    /// 解密后的图片字节
    pub bytes: Vec<u8>,
    /// 按魔数嗅探的 MIME（`image/jpeg` / `image/png` / `image/gif` / `image/webp`）
    pub mime_type: String,
}

/// 微信渠道 DAO 接口
///
/// 分层约束：DAO 不做凭证解析——出站与轮询启动均由 DAL 层按渠道
/// `wechat_credential_id` 引用解析出 [`IlinkChannelCredentials`] 后传入。
/// 入站事件经 AOP 事件总线（`WechatInboundEvent`）二次分发，DAO 不回调任何业务方。
#[async_trait::async_trait]
pub trait WechatDao: Send + Sync {
    /// 推送文本消息到微信对端（iLink `sendmessage`）
    ///
    /// 对端标识：渠道 `wechat_peer_id`，未配置时回落最近活跃会话；
    /// `context_token` 取自 `inbound_state.sessions`（会话令牌滚动刷新）。
    ///
    /// `attachments` 为正文附件引用解析出的字节：图片走 `image_item`，其余走
    /// `file_item`；逐条独立发送，单条失败仅告警不影响文本返回。
    ///
    /// 返回服务端 `SendMessageResp.message_id`（平台侧权威消息 ID，用于回写
    /// `messages.external_key`）；服务端未返回该字段时为 `None`（不伪造）。
    async fn push(
        &self,
        ctx: RequestContext,
        message: &crate::models::message::Message,
        channel: &MessageChannel,
        credentials: &IlinkChannelCredentials,
        attachments: &[crate::models::outbound_media::OutboundAttachment],
    ) -> std::result::Result<Option<String>, common::error::Error>;

    /// 发送一次性「正在输入」状态（iLink `getconfig` + `sendtyping`）
    ///
    /// 对端与会话令牌复用出站口径：`wechat_peer_id` / `inbound_state.sessions`。
    /// 无对端或无 context_token 时静默 no-op（尚未建立会话，不算失败）；
    /// 协议调用失败返回错误，由调用方降级为 WARN。
    async fn send_typing(
        &self,
        ctx: RequestContext,
        channel: &MessageChannel,
        credentials: &IlinkChannelCredentials,
    ) -> std::result::Result<(), common::error::Error>;

    /// 下载入站图片（CDN 拉取 + AES-128-ECB 解密 + MIME 嗅探）
    ///
    /// CDN 为公开读，不需要 bot 令牌；`full_url` 优先，缺失时按
    /// `encrypt_query_param` 拼接。超过单文件上限或解密失败返回错误，
    /// 由 DAL 层决定降级策略。
    async fn download_image(
        &self,
        ctx: RequestContext,
        image: &crate::models::events::wechat::IlinkImageItem,
    ) -> std::result::Result<IlinkDownloadedImage, common::error::Error>;

    /// 下载入站语音（CDN 拉取 + AES-128-ECB 解密；SILK 等容器按协议声明兜底 MIME）
    async fn download_voice(
        &self,
        ctx: RequestContext,
        voice: &crate::models::events::wechat::IlinkVoiceItem,
    ) -> std::result::Result<IlinkDownloadedImage, common::error::Error>;

    /// 测试微信渠道凭证可用性（凭证完整性校验；真实连通性待联调补协议探测）
    async fn test_connection(
        &self,
        ctx: RequestContext,
        credentials: &IlinkChannelCredentials,
    ) -> std::result::Result<(), common::error::Error>;

    /// 确保指定渠道的入站长轮询在运行（幂等；凭证指纹变化时停旧重建）
    async fn start_polling(
        &self,
        channel: &MessageChannel,
        credentials: &IlinkChannelCredentials,
    ) -> std::result::Result<(), common::error::Error>;

    /// 停止指定渠道的入站长轮询（未运行时幂等）
    async fn stop_polling(&self, channel_id: &str)
    -> std::result::Result<(), common::error::Error>;

    /// 停止全部入站长轮询（优雅退出）
    async fn stop_all_polling(&self) -> std::result::Result<(), common::error::Error>;

    /// 指定渠道是否正在轮询
    async fn is_polling(&self, channel_id: &str) -> bool;

    /// 全部渠道的入站长轮询运行态快照（监控聚合用，与飞书 `listener_stats` 同构）
    ///
    /// 无监听时返回空快照（`active_polls=0`），不报错。
    async fn listener_stats(&self) -> common::api::WechatPollMetrics;

    /// 推进入站游标（**消费确认后**调用，修 P2）
    ///
    /// 由 `WechatDalImpl` 的 AOP 生产者回调（`on_consumed`）触发：
    /// 只有消费者确认处理完，游标才前进 —— 消费失败时游标不动，下一轮重拉同一批
    /// （重复由 `message_key` 幂等去重吸收），因此「失败」不再等于「消息丢失」。
    ///
    /// `cursor_value` 为服务端返回的 **opaque** 值（只能原样回传，不可比较大小）；
    /// 空值忽略（服务端未给出新位置 → 保持原位）。
    async fn advance_inbound_cursor(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        cursor_value: &str,
    ) -> std::result::Result<(), common::error::Error>;
}

pub mod http;
pub mod ilink;
pub use self::http::{dao, init, new};
