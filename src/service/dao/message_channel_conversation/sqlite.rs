//! 外部会话绑定 DAO SQLite 实现

use crate::models::message_channel_conversation::MessageChannelConversationPo;
use crate::pkg::RequestContext;
use crate::service::dao::message_channel_conversation::MessageChannelConversationDao;
use async_trait::async_trait;
use common::enums::ChannelType;
use common::error::Result;
use std::sync::{Arc, OnceLock};

/// 外部会话绑定 DAO SQLite 实现
#[derive(Debug, Clone, Default)]
pub struct MessageChannelConversationDaoSqliteImpl;

#[async_trait]
impl MessageChannelConversationDao for MessageChannelConversationDaoSqliteImpl {
    async fn upsert(
        &self,
        ctx: RequestContext,
        binding: &MessageChannelConversationPo,
    ) -> Result<()> {
        // 运行时 SQL（无编译期宏）：新增列后无需重刷 sqlx 离线缓存。
        // 冲突时只刷新渠道/会话类型/时间；project_id / user_id 完全由用户配置控制
        // （入站 upsert 永不覆盖），display_name 已有非空值（用户备注或已同步群名）不被入站覆盖。
        sqlx::query(
            r#"
            INSERT INTO message_channel_conversations (
                id, channel_type, external_app_id, external_tenant_key,
                external_chat_id, channel_id, project_id, user_id, chat_type, display_name,
                created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(channel_type, external_app_id, external_tenant_key, external_chat_id)
            DO UPDATE SET
                channel_id = excluded.channel_id,
                chat_type = CASE WHEN excluded.chat_type != '' THEN excluded.chat_type
                                 ELSE message_channel_conversations.chat_type END,
                display_name = CASE
                    WHEN message_channel_conversations.display_name IS NOT NULL
                         AND message_channel_conversations.display_name != ''
                        THEN message_channel_conversations.display_name
                    ELSE excluded.display_name END,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&binding.id)
        .bind(binding.channel_type as i32)
        .bind(&binding.external_app_id)
        .bind(&binding.external_tenant_key)
        .bind(&binding.external_chat_id)
        .bind(&binding.channel_id)
        .bind(&binding.project_id)
        .bind(&binding.user_id)
        .bind(&binding.chat_type)
        .bind(&binding.display_name)
        .bind(binding.created_at)
        .bind(binding.updated_at)
        .execute(ctx.db_pool())
        .await?;
        Ok(())
    }

    async fn find_channel_id(
        &self,
        ctx: RequestContext,
        channel_type: ChannelType,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
    ) -> Result<Option<String>> {
        let channel_type_i32 = channel_type as i32;
        let row = sqlx::query!(
            r#"
            SELECT channel_id
            FROM message_channel_conversations
            WHERE channel_type = ?
              AND external_app_id = ?
              AND external_tenant_key = ?
              AND external_chat_id = ?
            "#,
            channel_type_i32,
            app_id,
            tenant_key,
            chat_id,
        )
        .fetch_optional(ctx.db_pool())
        .await?;
        Ok(row.map(|row| row.channel_id))
    }

    async fn query_by_channel(
        &self,
        ctx: RequestContext,
        channel_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MessageChannelConversationPo>> {
        // 运行时 SQL（无编译期宏）：SELECT 列与 PO 字段一一对应，走 FromRow
        let items = sqlx::query_as::<_, MessageChannelConversationPo>(
            r#"
            SELECT id, channel_type, external_app_id, external_tenant_key,
                   external_chat_id, channel_id, project_id, user_id, chat_type, display_name,
                   created_at, updated_at
            FROM message_channel_conversations
            WHERE channel_id = ?
            ORDER BY created_at DESC, id DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(channel_id)
        .bind(limit as i64)
        .bind(offset as i64)
        .fetch_all(ctx.db_pool())
        .await?;
        Ok(items)
    }

    async fn count_by_channel(&self, ctx: RequestContext, channel_id: &str) -> Result<usize> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_channel_conversations WHERE channel_id = ?",
        )
        .bind(channel_id)
        .fetch_one(ctx.db_pool())
        .await?;
        Ok(total as usize)
    }

    async fn find_by_id(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<MessageChannelConversationPo>> {
        let row = sqlx::query_as::<_, MessageChannelConversationPo>(
            r#"
            SELECT id, channel_type, external_app_id, external_tenant_key,
                   external_chat_id, channel_id, project_id, user_id, chat_type, display_name,
                   created_at, updated_at
            FROM message_channel_conversations WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(ctx.db_pool())
        .await?;
        Ok(row)
    }

    async fn find_binding(
        &self,
        ctx: RequestContext,
        channel_type: ChannelType,
        app_id: &str,
        tenant_key: &str,
        chat_id: &str,
    ) -> Result<Option<MessageChannelConversationPo>> {
        let row = sqlx::query_as::<_, MessageChannelConversationPo>(
            r#"
            SELECT id, channel_type, external_app_id, external_tenant_key,
                   external_chat_id, channel_id, project_id, user_id, chat_type, display_name,
                   created_at, updated_at
            FROM message_channel_conversations
            WHERE channel_type = ? AND external_app_id = ?
              AND external_tenant_key = ? AND external_chat_id = ?
            "#,
        )
        .bind(channel_type as i32)
        .bind(app_id)
        .bind(tenant_key)
        .bind(chat_id)
        .fetch_optional(ctx.db_pool())
        .await?;
        Ok(row)
    }

    async fn query_groups_by_channels(
        &self,
        ctx: RequestContext,
        channel_ids: &[String],
        chat_type: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MessageChannelConversationPo>> {
        if channel_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; channel_ids.len()].join(", ");
        let type_clause = if chat_type.is_some() {
            " AND chat_type = ?"
        } else {
            ""
        };
        let sql = format!(
            r#"SELECT id, channel_type, external_app_id, external_tenant_key,
                      external_chat_id, channel_id, project_id, user_id, chat_type, display_name,
                      created_at, updated_at
               FROM message_channel_conversations
               WHERE channel_id IN ({placeholders}){type_clause}
               ORDER BY updated_at DESC, id DESC LIMIT ? OFFSET ?"#
        );
        let mut query = sqlx::query_as::<_, MessageChannelConversationPo>(&sql);
        for id in channel_ids {
            query = query.bind(id);
        }
        if let Some(t) = chat_type {
            query = query.bind(t);
        }
        let items = query
            .bind(limit as i64)
            .bind(offset as i64)
            .fetch_all(ctx.db_pool())
            .await?;
        Ok(items)
    }

    async fn count_groups_by_channels(
        &self,
        ctx: RequestContext,
        channel_ids: &[String],
        chat_type: Option<&str>,
    ) -> Result<usize> {
        if channel_ids.is_empty() {
            return Ok(0);
        }
        let placeholders = vec!["?"; channel_ids.len()].join(", ");
        let type_clause = if chat_type.is_some() {
            " AND chat_type = ?"
        } else {
            ""
        };
        let sql = format!(
            "SELECT COUNT(*) FROM message_channel_conversations WHERE channel_id IN ({placeholders}){type_clause}"
        );
        let mut query = sqlx::query_scalar::<_, i64>(&sql);
        for id in channel_ids {
            query = query.bind(id);
        }
        if let Some(t) = chat_type {
            query = query.bind(t);
        }
        Ok(query.fetch_one(ctx.db_pool()).await? as usize)
    }

    async fn query_by_project(
        &self,
        ctx: RequestContext,
        project_id: &str,
    ) -> Result<Vec<MessageChannelConversationPo>> {
        let items = sqlx::query_as::<_, MessageChannelConversationPo>(
            r#"
            SELECT id, channel_type, external_app_id, external_tenant_key,
                   external_chat_id, channel_id, project_id, user_id, chat_type, display_name,
                   created_at, updated_at
            FROM message_channel_conversations WHERE project_id = ?
            ORDER BY updated_at DESC, id DESC
            "#,
        )
        .bind(project_id)
        .fetch_all(ctx.db_pool())
        .await?;
        Ok(items)
    }

    async fn query_by_chat_id(
        &self,
        ctx: RequestContext,
        chat_id: &str,
        channel_type: Option<ChannelType>,
        tenant_key: Option<&str>,
        org_id: Option<&str>,
    ) -> Result<Vec<MessageChannelConversationPo>> {
        if chat_id.trim().is_empty() {
            return Ok(Vec::new());
        }
        // JOIN message_channels：绑定表没有 org 列（组织维度在渠道表上），且停用 /
        // 删除渠道的绑定不应再参与路由或跨渠道派生（恒滤 status = 1 = Active）。
        // 维度参数给了才 AND 过滤（None = 该维度不过滤）。
        let mut sql = String::from(
            r#"
            SELECT conv.id, conv.channel_type, conv.external_app_id, conv.external_tenant_key,
                   conv.external_chat_id, conv.channel_id, conv.project_id, conv.user_id, conv.chat_type,
                   conv.display_name, conv.created_at, conv.updated_at
            FROM message_channel_conversations conv
            JOIN message_channels c ON c.id = conv.channel_id
            WHERE conv.external_chat_id = ? AND c.status = 1
            "#,
        );
        if channel_type.is_some() {
            sql.push_str(" AND conv.channel_type = ?");
        }
        if tenant_key.is_some() {
            sql.push_str(" AND conv.external_tenant_key = ?");
        }
        if org_id.is_some() {
            sql.push_str(" AND c.org_id = ?");
        }
        sql.push_str(" ORDER BY conv.updated_at DESC, conv.id DESC");

        let mut query = sqlx::query_as::<_, MessageChannelConversationPo>(&sql);
        query = query.bind(chat_id);
        if let Some(channel_type) = channel_type {
            query = query.bind(channel_type as i32);
        }
        if let Some(tenant_key) = tenant_key {
            query = query.bind(tenant_key);
        }
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let items = query.fetch_all(ctx.db_pool()).await?;
        Ok(items)
    }

    async fn query_p2p_by_user(
        &self,
        ctx: RequestContext,
        user_id: &str,
        org_id: Option<&str>,
    ) -> Result<Vec<MessageChannelConversationPo>> {
        if user_id.trim().is_empty() {
            return Ok(Vec::new());
        }
        // JOIN message_channels：绑定表没有 org 列（组织维度在渠道表上），且停用 /
        // 删除渠道的绑定不应再参与出站定向（恒滤 status = 1 = Active）。
        // 只取 p2p 会话行（群会话不参与「sender ↔ user 私聊直发」）。
        let mut sql = String::from(
            r#"
            SELECT conv.id, conv.channel_type, conv.external_app_id, conv.external_tenant_key,
                   conv.external_chat_id, conv.channel_id, conv.project_id, conv.user_id, conv.chat_type,
                   conv.display_name, conv.created_at, conv.updated_at
            FROM message_channel_conversations conv
            JOIN message_channels c ON c.id = conv.channel_id
            WHERE conv.user_id = ? AND conv.chat_type = 'p2p' AND c.status = 1
            "#,
        );
        if org_id.is_some() {
            sql.push_str(" AND c.org_id = ?");
        }
        sql.push_str(" ORDER BY conv.updated_at DESC, conv.id DESC");

        let mut query = sqlx::query_as::<_, MessageChannelConversationPo>(&sql);
        query = query.bind(user_id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let items = query.fetch_all(ctx.db_pool()).await?;
        Ok(items)
    }

    async fn set_project(
        &self,
        ctx: RequestContext,
        id: &str,
        project_id: Option<&str>,
    ) -> Result<()> {
        // 空串归一化为空值（解绑）
        let normalized = project_id.filter(|pid| !pid.is_empty());
        sqlx::query(
            "UPDATE message_channel_conversations SET project_id = ?, updated_at = ? WHERE id = ?",
        )
        .bind(normalized)
        .bind(chrono::Utc::now().timestamp_millis())
        .bind(id)
        .execute(ctx.db_pool())
        .await?;
        Ok(())
    }

    async fn set_user(&self, ctx: RequestContext, id: &str, user_id: Option<&str>) -> Result<()> {
        // 空串归一化为空值（解绑）
        let normalized = user_id.filter(|uid| !uid.is_empty());
        sqlx::query(
            "UPDATE message_channel_conversations SET user_id = ?, updated_at = ? WHERE id = ?",
        )
        .bind(normalized)
        .bind(chrono::Utc::now().timestamp_millis())
        .bind(id)
        .execute(ctx.db_pool())
        .await?;
        Ok(())
    }

    async fn set_display_name(
        &self,
        ctx: RequestContext,
        id: &str,
        display_name: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE message_channel_conversations SET display_name = ?, updated_at = ? WHERE id = ?")
            .bind(display_name)
            .bind(chrono::Utc::now().timestamp_millis())
            .bind(id)
            .execute(ctx.db_pool())
            .await?;
        Ok(())
    }

    async fn set_chat_type_if_empty(
        &self,
        ctx: RequestContext,
        id: &str,
        chat_type: &str,
    ) -> Result<()> {
        if chat_type.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE message_channel_conversations SET chat_type = ?, updated_at = ? \
             WHERE id = ? AND (chat_type IS NULL OR chat_type = '')",
        )
        .bind(chat_type)
        .bind(chrono::Utc::now().timestamp_millis())
        .bind(id)
        .execute(ctx.db_pool())
        .await?;
        Ok(())
    }
}

// ==================== 工厂方法 + 单例 ====================

static MESSAGE_CHANNEL_CONVERSATION_DAO: OnceLock<
    Arc<dyn MessageChannelConversationDao + Send + Sync>,
> = OnceLock::new();

/// 创建一个全新的会话绑定 DAO 实例（用于测试）
pub fn new() -> Arc<dyn MessageChannelConversationDao + Send + Sync> {
    Arc::new(MessageChannelConversationDaoSqliteImpl)
}

/// 获取全局会话绑定 DAO 单例
pub fn dao() -> Arc<dyn MessageChannelConversationDao + Send + Sync> {
    MESSAGE_CHANNEL_CONVERSATION_DAO.get().cloned().unwrap()
}

/// 初始化全局会话绑定 DAO
pub fn init() {
    MESSAGE_CHANNEL_CONVERSATION_DAO.set(new()).ok();
}
