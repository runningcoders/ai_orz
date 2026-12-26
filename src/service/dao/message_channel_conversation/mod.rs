//! 外部会话 ↔ 内部渠道绑定 DAO（入站路由）
//!
//! 渠道无关的会话路由表：`(channel_type, external_app_id, external_tenant_key,
//! external_chat_id)` 唯一映射到 `channel_id`。入站适配层首次成功解析渠道后
//! upsert，后续同会话消息直接按会话路由，不依赖发送者是否绑定渠道。

use crate::models::message_channel_conversation::MessageChannelConversationPo;
use crate::pkg::RequestContext;
use common::enums::ChannelType;
use common::error::Result;

/// 外部会话绑定 DAO 接口
#[async_trait::async_trait]
pub trait MessageChannelConversationDao: Send + Sync {
    /// 写入或刷新会话绑定（同唯一键覆盖 `channel_id`）
    async fn upsert(
        &self,
        ctx: RequestContext,
        binding: &MessageChannelConversationPo,
    ) -> Result<()>;

    /// 按会话查询绑定的渠道 ID
    async fn find_channel_id(
        &self,
        ctx: RequestContext,
        channel_type: ChannelType,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
    ) -> Result<Option<String>>;

    /// 分页查询某渠道绑定的会话（按绑定时间倒序）
    async fn query_by_channel(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MessageChannelConversationPo>>;

    /// 统计某渠道绑定的会话总数
    async fn count_by_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<usize>;

    /// 按会话记录 ID 查询（绑定项目/改备注前的归属校验）
    async fn find_by_id(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<MessageChannelConversationPo>>;

    /// 按外部会话键查询完整绑定（入站取 project_id：会话优先、渠道兜底）
    async fn find_binding(
        &self,
        ctx: RequestContext,
        channel_type: ChannelType,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
    ) -> Result<Option<MessageChannelConversationPo>>;

    /// 查询指定渠道集合下的群会话（项目绑群下拉；传空集合直接返回空）
    /// `chat_type` 传 `Some("group")` 只取群聊；`None` 不过滤。
    async fn query_groups_by_channels(
        &self,
        ctx: RequestContext,
        channel_ids: &[String],
        chat_type: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MessageChannelConversationPo>>;

    /// 统计指定渠道集合下的群会话总数（与 query_groups_by_channels 同过滤）
    async fn count_groups_by_channels(
        &self,
        ctx: RequestContext,
        channel_ids: &[String],
        chat_type: Option<&str>,
    ) -> Result<usize>;

    /// 按项目反查绑定的群会话（出站投影定位目标群）
    async fn query_by_project(
        &self,
        ctx: RequestContext,
        project_id: &str,
    ) -> Result<Vec<MessageChannelConversationPo>>;

    /// 按外部会话键反查所有绑定渠道（同群多 app / 多 bot 各一条；来源群出站 / 跨渠道项目派生用）
    ///
    /// JOIN `message_channels` 恒滤 `status = Active`（停用 / 删除渠道的绑定不参与）；
    /// `channel_type` / `tenant_key` / `org_id` 三个维度可选：给了才 AND 过滤，
    /// `None` 表示该维度不过滤。绑定表没有 org 列——`org_id` 在渠道表上，靠 JOIN 的
    /// `c.org_id` 显式过滤（同组织才能参与）。
    async fn query_by_chat_id(
        &self,
        ctx: RequestContext,
        chat_id: &str,
        channel_type: Option<ChannelType>,
        tenant_key: Option<&str>,
        org_id: Option<&str>,
    ) -> Result<Vec<MessageChannelConversationPo>>;

    /// 按绑定用户反查其 p2p 会话绑定（出站定向：sender ↔ user 私聊直发）
    ///
    /// JOIN `message_channels` 恒滤 `status = Active`（停用 / 删除渠道的绑定不参与）；
    /// 只取 `chat_type = 'p2p'` 的会话行（群会话不参与私聊定向）。`org_id` 可选：给了
    /// 才 AND 过滤 `c.org_id`（`None` = 不过滤该维度）。按 `updated_at DESC, id DESC` 排序。
    async fn query_p2p_by_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        org_id: Option<&str>,
    ) -> Result<Vec<MessageChannelConversationPo>>;

    /// 设置/解除会话的项目归属（`None` = 解绑）
    async fn set_project(
        &self,
        ctx: RequestContext,
        id: &str,
        project_id: Option<&str>,
    ) -> Result<()>;

    /// 设置/解除会话绑定的用户（`None` 或空串 = 解绑；p2p 会话 ↔ 用户）
    async fn set_user(&self, ctx: RequestContext, id: &str, user_id: Option<&str>) -> Result<()>;

    /// 设置会话展示名（群名/备注；空串=清空，恢复自动同步）
    async fn set_display_name(
        &self,
        ctx: RequestContext,
        id: &str,
        display_name: &str,
    ) -> Result<()>;

    /// 回填存量空类型（仅当 chat_type 为空时写入；幂等，不覆盖已有值）
    ///
    /// 存量会话在 chat_type 列引入前绑定，类型为 ''，靠入站事件的平台真实类型自愈。
    /// ❌ 不从 chat_id 前缀推断——飞书 p2p 单聊的 chat_id 同样以 `oc_` 开头。
    async fn set_chat_type_if_empty(
        &self,
        ctx: RequestContext,
        id: &str,
        chat_type: &str,
    ) -> Result<()>;
}

// ==================== 实现 ====================

mod sqlite;
#[cfg(test)]
mod sqlite_test;

pub use self::sqlite::*;
