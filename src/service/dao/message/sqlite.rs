//! Message DAO SQLite 实现

use crate::models::file::FileMeta;
use crate::models::message::MessagePo;
use crate::pkg::RequestContext;
use crate::service::dao::message::{MessageDao, MessageQuery, MessageSearch};
use chrono::Utc;
use common::enums::{FileType, MessageRole, MessageStatus, MessageType};
use common::error::Result;
use sqlx::FromRow;
use sqlx::types::Json;
use std::sync::{Arc, OnceLock};

// ==================== FTS5 辅助 ====================

use crate::pkg::storage::{build_fts5_search_plan, merge_fts5_results, push_fts5_like_conditions};

/// 消息搜索行（PO + fts_rank）
#[derive(FromRow)]
struct MessageSearchRow {
    id: String,
    project_id: Option<String>,
    task_id: Option<String>,
    from_id: String,
    to_id: String,
    from_role: MessageRole,
    to_role: MessageRole,
    message_type: MessageType,
    file_type: Option<FileType>,
    status: MessageStatus,
    content: String,
    file_meta: Json<FileMeta>,
    reply_to_id: Option<String>,
    root_id: Option<String>,
    root_user_id: String,
    organization_id: Option<String>,
    created_by: String,
    modified_by: String,
    created_at: i64,
    updated_at: i64,
    fts_rank: Option<f32>,
}
// ==================== 工厂方法 + 单例管理 ====================

static MESSAGE_DAO: OnceLock<Arc<dyn MessageDao>> = OnceLock::new();

/// 创建一个全新的 Message DAO 实例（用于测试）
pub fn new() -> Arc<dyn MessageDao> {
    Arc::new(MessageDaoSqliteImpl::new())
}

/// 获取 Message DAO 单例
pub fn dao() -> Arc<dyn MessageDao> {
    MESSAGE_DAO.get().cloned().unwrap()
}

/// 初始化单例
pub fn init() {
    let _ = MESSAGE_DAO.set(new());
}

// ==================== 实现 ====================

struct MessageDaoSqliteImpl;

impl MessageDaoSqliteImpl {
    fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl MessageDao for MessageDaoSqliteImpl {
    async fn insert(&self, ctx: RequestContext, message: &MessagePo) -> Result<()> {
        let from_role = message.from_role as i32;
        let to_role = message.to_role as i32;
        let message_type = message.message_type as i32;
        let status = message.status as i32;
        let file_type = message.file_type.map(|ft| ft as i32);

        sqlx::query!(
            "INSERT INTO messages (id, project_id, task_id, from_id, to_id, from_role, to_role, message_type, file_type, status, content, file_meta, reply_to_id, root_id, external_key, thread_id, chat_id, external_mentions, root_user_id, organization_id, created_by, modified_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            message.id,
            message.project_id,
            message.task_id,
            message.from_id,
            message.to_id,
            from_role,
            to_role,
            message_type,
            file_type,
            status,
            message.content,
            message.file_meta,
            message.reply_to_id,
            message.root_id,
            message.external_key,
            message.thread_id,
            message.chat_id,
            message.external_mentions,
            message.root_user_id,
            message.organization_id,
            message.created_by,
            message.modified_by,
            message.created_at,
            message.updated_at
        )
            .execute(ctx.db_pool())
            .await?;

        Ok(())
    }

    async fn query(&self, ctx: RequestContext, query: MessageQuery) -> Result<Vec<MessagePo>> {
        // 使用 sqlx::QueryBuilder 动态构建查询
        let mut builder = sqlx::QueryBuilder::new("SELECT * FROM messages WHERE 1=1");
        push_query_filters(&mut builder, &query);

        // 添加排序
        if let Some(order_by) = &query.order_by {
            builder.push(format!(" ORDER BY {}", order_by));
        } else {
            // 默认按创建时间升序
            builder.push(" ORDER BY created_at ASC");
        }

        // 添加分页
        if let Some(limit) = query.limit {
            builder.push(format!(" LIMIT {}", limit));
            if let Some(offset) = query.offset {
                builder.push(format!(" OFFSET {}", offset));
            }
        }

        // 执行查询
        let rows = builder.build_query_as().fetch_all(ctx.db_pool()).await?;

        Ok(rows)
    }

    async fn find_by_id(&self, ctx: RequestContext, id: &str) -> Result<Option<MessagePo>> {
        let message = sqlx::query_as!(
            MessagePo,
            r#"
SELECT id, project_id, task_id, from_id, to_id, from_role as "from_role: MessageRole", to_role as "to_role: MessageRole", message_type as "message_type: MessageType", file_type as "file_type: FileType", "status" as "status: MessageStatus", content, file_meta as "file_meta: Json<FileMeta>", reply_to_id, root_id, external_key, thread_id, chat_id, external_mentions as "external_mentions: Json<Vec<common::mention::ExternalMention>>", root_user_id, organization_id, created_by, modified_by, created_at, updated_at
FROM messages WHERE id = ? AND "status" != 0
            "#,
            id
        )
            .fetch_optional(ctx.db_pool())
            .await?;

        Ok(message)
    }

    async fn set_external_key(
        &self,
        ctx: RequestContext,
        message_id: &str,
        external_key: &str,
    ) -> Result<()> {
        sqlx::query!(
            "UPDATE messages SET external_key = ? WHERE id = ?",
            external_key,
            message_id
        )
        .execute(ctx.db_pool())
        .await?;
        Ok(())
    }

    async fn find_id_by_external_key(
        &self,
        ctx: RequestContext,
        external_key: &str,
    ) -> Result<Option<String>> {
        let row = sqlx::query!(
            "SELECT id FROM messages WHERE external_key = ? LIMIT 1",
            external_key
        )
        .fetch_optional(ctx.db_pool())
        .await?;
        Ok(row.map(|r| r.id))
    }

    async fn find_id_by_external_key_for_recipient(
        &self,
        ctx: RequestContext,
        external_key: &str,
        to_id: &str,
    ) -> Result<Option<String>> {
        let row = sqlx::query!(
            "SELECT id FROM messages WHERE external_key = ? AND to_id = ? LIMIT 1",
            external_key,
            to_id
        )
        .fetch_optional(ctx.db_pool())
        .await?;
        Ok(row.map(|r| r.id))
    }

    async fn list_by_task_id(
        &self,
        ctx: RequestContext,
        task_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>> {
        // 语法糖：调用通用查询
        self.query(
            ctx,
            MessageQuery {
                task_id: Some(task_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_project_id(
        &self,
        ctx: RequestContext,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>> {
        // 语法糖：调用通用查询
        self.query(
            ctx,
            MessageQuery {
                project_id: Some(project_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_from_id(
        &self,
        ctx: RequestContext,
        from_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>> {
        // 语法糖：调用通用查询
        self.query(
            ctx,
            MessageQuery {
                from_id: Some(from_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn list_by_to_id(
        &self,
        ctx: RequestContext,
        to_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>> {
        // 语法糖：调用通用查询
        self.query(
            ctx,
            MessageQuery {
                to_id: Some(to_id.to_string()),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn delete(&self, ctx: RequestContext, id: &str) -> Result<()> {
        // 软删除：更新状态为 Recalled (0)，保留数据用于审计
        let current_timestamp = Utc::now().timestamp_millis();
        let uid = ctx.caller_id_or_system();
        sqlx::query!(
            r#"
UPDATE messages SET "status" = 0, updated_at = ?, modified_by = ? WHERE id = ?
            "#,
            current_timestamp,
            uid,
            id
        )
        .execute(ctx.db_pool())
        .await?;

        Ok(())
    }

    async fn count_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<u64> {
        // 语法糖：调用通用 count
        self.count(
            ctx,
            MessageQuery {
                task_id: Some(task_id.to_string()),
                ..Default::default()
            },
        )
        .await
    }

    async fn count(&self, ctx: RequestContext, query: MessageQuery) -> Result<u64> {
        let mut builder = sqlx::QueryBuilder::new("SELECT COUNT(*) FROM messages WHERE 1=1");
        push_query_filters(&mut builder, &query);
        let total: i64 = builder
            .build_query_scalar()
            .fetch_one(ctx.db_pool())
            .await?;
        Ok(total as u64)
    }

    async fn delete_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<()> {
        // 软删除：批量更新任务下所有消息状态为 Recalled (0)，保留数据用于审计
        let current_timestamp = Utc::now().timestamp_millis();
        let uid = ctx.caller_id_or_system();
        sqlx::query!(
            r#"
UPDATE messages SET "status" = 0, updated_at = ?, modified_by = ? WHERE task_id = ?
            "#,
            current_timestamp,
            uid,
            task_id
        )
        .execute(ctx.db_pool())
        .await?;

        Ok(())
    }

    async fn update_status(
        &self,
        ctx: RequestContext,
        id: &str,
        status: MessageStatus,
    ) -> Result<()> {
        let current_timestamp = Utc::now().timestamp_millis();
        let uid = ctx.caller_id_or_system();
        let status_i32 = status as i32;
        sqlx::query!(
            r#"
UPDATE messages SET "status" = ?, updated_at = ?, modified_by = ? WHERE id = ?
            "#,
            status_i32,
            current_timestamp,
            uid,
            id
        )
        .execute(ctx.db_pool())
        .await?;

        Ok(())
    }

    async fn update_status_batch(
        &self,
        ctx: RequestContext,
        message_ids: &[String],
        status: MessageStatus,
    ) -> Result<u64> {
        if message_ids.is_empty() {
            return Ok(0);
        }
        let current_timestamp = Utc::now().timestamp_millis();
        let uid = ctx.caller_id_or_system();
        // 单条 SQL：一条 UPDATE 覆盖全部 ID，失败即整批回滚（SQLite 语句原子性）
        let mut builder: sqlx::QueryBuilder<'_, sqlx::Sqlite> =
            sqlx::QueryBuilder::new("UPDATE messages SET \"status\" = ");
        builder.push_bind(status as i32);
        builder.push(", updated_at = ").push_bind(current_timestamp);
        builder.push(", modified_by = ").push_bind(uid);
        builder.push(" WHERE id IN (");
        let mut separated = builder.separated(", ");
        for id in message_ids {
            separated.push_bind(id.clone());
        }
        separated.push_unseparated(")");
        let result = builder.build().execute(ctx.db_pool()).await?;
        Ok(result.rows_affected())
    }

    async fn list_by_status(
        &self,
        ctx: RequestContext,
        status: Vec<MessageStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>> {
        // 语法糖：调用通用查询
        // 注意：显式传入 status_in 会覆盖默认的 "status != 0" 过滤
        self.query(
            ctx,
            MessageQuery {
                status_in: Some(status),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    async fn create_tool_call_request(
        &self,
        ctx: RequestContext,
        req: crate::models::message::ToolCallMessage,
    ) -> Result<MessagePo> {
        use common::enums::{MessageRole, MessageType};

        let message_id = common::new_id!(Message);
        // 序列化整个 ToolCallMessage 为 JSON 存储在 content
        let content = serde_json::to_string(&req)?;

        // 如果有大附件，取出来用 message.file_meta 存储
        let file_meta = req.result_file_meta.unwrap_or_default();

        // 创建 MessagePo
        let message = MessagePo::new(
            message_id,
            req.project_id,
            req.task_id,
            req.from_id,
            req.to_id,
            MessageRole::Agent, // from_role
            MessageRole::Agent, // to_role (工具调用是 Agent → Agent)
            MessageType::ToolCallRequest,
            content,
            None, // file_type 保持 None，这是结构化消息不是文件附件
            file_meta,
            req.reply_to_id.clone(),
            None, // root_id
            ctx.organization_id().cloned(),
            ctx.caller_id_or_system(),
        );

        // 插入数据库
        self.insert(ctx, &message).await?;

        Ok(message)
    }

    async fn create_tool_call_result(
        &self,
        ctx: RequestContext,
        res: crate::models::message::ToolCallMessage,
    ) -> Result<MessagePo> {
        use common::enums::{MessageRole, MessageType};

        let message_id = common::new_id!(Message);
        // 序列化整个 ToolCallMessage 为 JSON 存储在 content
        let content = serde_json::to_string(&res)?;

        // 如果有大结果附件，取出来用 message.file_meta 存储
        let file_meta = res.result_file_meta.unwrap_or_default();

        // 创建 MessagePo
        let message = MessagePo::new(
            message_id,
            res.project_id,
            res.task_id,
            res.from_id,
            res.to_id,
            MessageRole::System, // from_role (结果来自系统工具执行)
            MessageRole::Agent,  // to_role (结果返回给 Agent)
            MessageType::ToolCallResult,
            content,
            None, // file_type 保持 None，大结果通过 file_meta 附件机制存储
            file_meta,
            res.reply_to_id.clone(),
            None, // root_id
            ctx.organization_id().cloned(),
            ctx.caller_id_or_system(),
        );

        // 插入数据库
        self.insert(ctx, &message).await?;

        Ok(message)
    }

    async fn search_messages(
        &self,
        ctx: RequestContext,
        search: MessageSearch,
    ) -> Result<Vec<(MessagePo, Option<f32>)>> {
        use sqlx::QueryBuilder;

        let pool = ctx.db_pool().clone();
        let keyword = search.keyword.unwrap_or_default();
        let filters = search.filters;
        let limit_i64 = filters.limit.unwrap_or(50) as i64;

        // 搜索计划：词元按长度路由（>=3 字符走 MATCH 短语 OR 组合，短词元走 LIKE 兜底）
        let Some(plan) = build_fts5_search_plan(&keyword) else {
            return Ok(Vec::new());
        };

        // 业务过滤条件拼装（MATCH / LIKE 两条路径共用）
        // 注意：闭包对 QueryBuilder 生命周期高阶量化（HRTB），push_bind 的绑定值必须是
        // 所有权（'static），因此 String 过滤值在绑定点 clone
        let apply_filters = |builder: &mut sqlx::QueryBuilder<'_, sqlx::Sqlite>| {
            builder.push(r#" AND m."status" != 0"#);

            // 动态添加业务过滤条件
            if let Some(task_id) = &filters.task_id {
                builder.push(" AND m.task_id = ");
                builder.push_bind(task_id.clone());
            }
            if let Some(project_id) = &filters.project_id {
                push_project_filter(builder, "m.project_id", project_id);
            }
            if let Some(from_id) = &filters.from_id {
                builder.push(" AND m.from_id = ");
                builder.push_bind(from_id.clone());
            }
            if let Some(to_id) = &filters.to_id {
                builder.push(" AND m.to_id = ");
                builder.push_bind(to_id.clone());
            }
            if let Some(id) = &filters.id {
                builder.push(" AND m.id = ");
                builder.push_bind(id.clone());
            }
            // 多租户隔离：FTS5 分支同样必须下推 organization_id（与 push_query_filters 口径一致），
            // 否则关键词命中的消息会跨组织泄漏。向量分支此前也存在同样缺口，已一并修复。
            if let Some(org_id) = &filters.organization_id {
                builder.push(" AND m.organization_id = ");
                builder.push_bind(org_id.clone());
            }
            if let Some(status_in) = &filters.status_in
                && !status_in.is_empty()
            {
                builder.push(" AND m.\"status\" IN (");
                let mut separated = builder.separated(", ");
                for s in status_in {
                    separated.push_bind(*s as i32);
                }
                separated.push_unseparated(")");
            }
            // 时间窗口：与 `push_query_filters` 口径一致（FTS5 两条路径走 JOIN，列必须带 `m.` 前缀）
            if let Some(after) = filters.created_after {
                builder.push(" AND m.created_at > ");
                builder.push_bind(after);
            }
            if let Some(before) = filters.created_before {
                builder.push(" AND m.created_at < ");
                builder.push_bind(before);
            }
        };

        // 行 → 结果元组映射（两条路径共用）
        let to_result = |row: MessageSearchRow| {
            let po = MessagePo {
                id: row.id,
                project_id: row.project_id,
                task_id: row.task_id,
                from_id: row.from_id,
                to_id: row.to_id,
                from_role: row.from_role,
                to_role: row.to_role,
                message_type: row.message_type,
                file_type: row.file_type,
                status: row.status,
                content: row.content,
                file_meta: row.file_meta,
                reply_to_id: row.reply_to_id,
                root_id: row.root_id,
                external_key: None,
                thread_id: None,
                chat_id: None,
                external_mentions: sqlx::types::Json(Vec::new()),
                root_user_id: row.root_user_id,
                organization_id: row.organization_id,
                created_by: row.created_by,
                modified_by: row.modified_by,
                created_at: row.created_at,
                updated_at: row.updated_at,
            };
            (po, row.fts_rank)
        };

        let mut primary: Vec<(MessagePo, Option<f32>)> = Vec::new();
        let mut secondary: Vec<(MessagePo, Option<f32>)> = Vec::new();

        // 路径一：MATCH 短语 OR 组合（多关键词任一命中即可），BM25 rank 排序
        // 注意：MATCH 左侧必须使用完整表名（非别名），否则 SQLite 会将别名解释为列名
        if let Some(match_expr) = &plan.match_expr {
            let mut builder = QueryBuilder::new(
                r#"SELECT m.id, m.project_id, m.task_id, m.from_id, m.to_id, m.from_role, m.to_role, m.message_type, m.file_type, m."status", m.content, m.file_meta, m.reply_to_id, m.root_id, m.root_user_id, m.organization_id, m.created_by, m.modified_by, m.created_at, m.updated_at, messages_fts.rank as fts_rank
FROM messages_fts
JOIN messages m ON messages_fts.rowid = m.rowid
WHERE messages_fts MATCH "#,
            );
            builder.push_bind(match_expr);
            apply_filters(&mut builder);

            builder.push(" ORDER BY messages_fts.rank LIMIT ");
            builder.push_bind(limit_i64);

            let rows: Vec<MessageSearchRow> = builder.build_query_as().fetch_all(&pool).await?;
            primary.extend(rows.into_iter().map(to_result));
        }

        // 路径二：短词元（<3 字符，trigram 无法形成 token）LIKE 兜底，
        // 直接查主表列，BM25 不可用，改按 updated_at 排序
        if !plan.like_patterns.is_empty() {
            let mut builder = QueryBuilder::new(
                r#"SELECT m.id, m.project_id, m.task_id, m.from_id, m.to_id, m.from_role, m.to_role, m.message_type, m.file_type, m."status", m.content, m.file_meta, m.reply_to_id, m.root_id, m.root_user_id, m.organization_id, m.created_by, m.modified_by, m.created_at, m.updated_at, NULL as fts_rank
FROM messages m
WHERE "#,
            );
            // 条件与绑定值交错推送：QueryBuilder 里 push 文本中的 ? 不由 push_bind 消费
            builder.push("(");
            push_fts5_like_conditions(&mut builder, "m", &["content"], &plan.like_patterns);
            builder.push(")");
            apply_filters(&mut builder);

            builder.push(" ORDER BY m.updated_at DESC, m.id DESC LIMIT ");
            builder.push_bind(limit_i64);

            let rows: Vec<MessageSearchRow> = builder.build_query_as().fetch_all(&pool).await?;
            secondary.extend(rows.into_iter().map(to_result));
        }

        // 合并去重：MATCH 结果（BM25 序）在前，LIKE 结果仅补位
        Ok(merge_fts5_results(
            primary,
            secondary,
            |po| po.id.clone(),
            limit_i64.max(0) as usize,
        ))
    }
}

/// 推送 project_id 过滤条件
///
/// 「默认会话」在读侧用哨兵值
/// [`DEFAULT_CONVERSATION_PROJECT_ID`](common::constants::message::DEFAULT_CONVERSATION_PROJECT_ID)
/// 表达，这里把它翻译成 `IS NULL` —— 这正是消除「`None` 既表示不过滤、又只能靠前端
/// 过滤默认会话」这一语义重载的落点（见该常量文档）。
///
/// - 哨兵 → `col IS NULL`（只有默认会话）
/// - 其它 → `col = ?`（某个真实项目）
/// - `None`（调用方直接跳过本条件）→ 不过滤
///
/// `column` 由调用方给出，因为 `query` / `count` 走裸表列名，而 `search_messages`
/// 走 JOIN 后的 `m.project_id`。
fn push_project_filter<'args>(
    builder: &mut sqlx::QueryBuilder<'args, sqlx::Sqlite>,
    column: &str,
    project_id: &str,
) {
    if common::constants::message::is_default_conversation(Some(project_id)) {
        builder.push(format!(" AND {} IS NULL", column));
    } else {
        builder.push(format!(" AND {} = ", column));
        builder.push_bind(project_id.to_string());
    }
}

/// 推送查询过滤条件到 QueryBuilder（COUNT 和 LIST 查询复用）
///
/// 默认软删除过滤：当未显式指定 status_in 时，排除 Recalled (0) 状态的消息
fn push_query_filters<'args>(
    builder: &mut sqlx::QueryBuilder<'args, sqlx::Sqlite>,
    query: &MessageQuery,
) {
    // 默认软删除过滤：排除 Recalled (0) 状态的消息
    // 如果用户显式指定了 status_in，则使用用户指定的状态（可能包含 0）
    if query.status_in.is_none() {
        builder.push(" AND \"status\" != 0");
    }

    // 逐个添加查询条件
    if let Some(id) = &query.id {
        builder.push(" AND id = ").push_bind(id.clone());
    }
    if let Some(ids) = &query.ids
        && !ids.is_empty()
    {
        builder.push(" AND id IN (");
        let mut separated = builder.separated(", ");
        for id in ids {
            separated.push_bind(id.clone());
        }
        separated.push_unseparated(")");
    }
    if !query.exclude_ids.is_empty() {
        builder.push(" AND id NOT IN (");
        let mut separated = builder.separated(", ");
        for id in &query.exclude_ids {
            separated.push_bind(id.clone());
        }
        separated.push_unseparated(")");
    }
    if query.task_id_is_null {
        builder.push(" AND task_id IS NULL");
    } else if let Some(task_id) = &query.task_id {
        builder.push(" AND task_id = ").push_bind(task_id.clone());
    }
    if let Some(project_id) = &query.project_id {
        push_project_filter(builder, "project_id", project_id);
    }
    // 消息链根槽：`AND (root_id = ? OR id = ?)`（链根消息自身 root_id 常指向自己或为空）
    if let Some(chain_root) = &query.chain_root {
        builder
            .push(" AND (root_id = ")
            .push_bind(chain_root.clone())
            .push(" OR id = ")
            .push_bind(chain_root.clone())
            .push(")");
    }
    // 批量项目去重：一次 IN 查询替代逐项目查询（N+1 → 1）。
    // 空 vec 与现有 IN 语义一致：跳过该条件（视为不过滤）。
    if let Some(project_ids) = &query.project_ids
        && !project_ids.is_empty()
    {
        builder.push(" AND project_id IN (");
        let mut separated = builder.separated(", ");
        for pid in project_ids {
            separated.push_bind(pid.clone());
        }
        separated.push_unseparated(")");
    }
    if let Some(from_id) = &query.from_id {
        builder.push(" AND from_id = ").push_bind(from_id.clone());
    }
    if let Some(from_role) = query.from_role {
        builder
            .push(" AND from_role = ")
            .push_bind(from_role as i32);
    }
    if let Some(to_id) = &query.to_id {
        builder.push(" AND to_id = ").push_bind(to_id.clone());
    }
    // 双向参与者：收发双方都必须落在集合内 —— 1v1 私聊的 SQL 层收窄。
    // 空 vec 不过滤（与 ids / project_ids 的 IN 语义一致）。
    if let Some(participants) = &query.participants
        && !participants.is_empty()
    {
        builder.push(" AND from_id IN (");
        let mut separated = builder.separated(", ");
        for id in participants {
            separated.push_bind(id.clone());
        }
        separated.push_unseparated(") AND to_id IN (");
        let mut separated = builder.separated(", ");
        for id in participants {
            separated.push_bind(id.clone());
        }
        separated.push_unseparated(")");
    }
    if let Some(reply_to_id) = &query.reply_to_id {
        builder
            .push(" AND reply_to_id = ")
            .push_bind(reply_to_id.clone());
    }
    if let Some(chat_id) = &query.chat_id {
        builder.push(" AND chat_id = ").push_bind(chat_id.clone());
    }
    if let Some(root_id) = &query.root_id {
        builder.push(" AND root_id = ").push_bind(root_id.clone());
    }
    if let Some(to_role) = query.to_role {
        builder.push(" AND to_role = ").push_bind(to_role as i32);
    }
    if let Some(message_type) = query.message_type {
        builder
            .push(" AND message_type = ")
            .push_bind(message_type as i32);
    }
    if let Some(types) = &query.message_type_in
        && !types.is_empty()
    {
        builder.push(" AND message_type IN (");
        let mut separated = builder.separated(", ");
        for t in types {
            separated.push_bind(*t as i32);
        }
        separated.push_unseparated(")");
    }
    if query.file_type_is_null {
        builder.push(" AND file_type IS NULL");
    }
    if let Some(thread_id) = &query.thread_id_compatible {
        builder
            .push(" AND (thread_id IS NULL OR thread_id = ")
            .push_bind(thread_id.clone())
            .push(")");
    }
    if let Some(status_in) = &query.status_in
        && !status_in.is_empty()
    {
        builder.push(" AND status IN (");
        let mut separated = builder.separated(", ");
        for s in status_in {
            separated.push_bind(*s as i32);
        }
        separated.push_unseparated(")");
    }
    // 时间窗口（开区间）：下推到 SQL。见 `MessageQuery::created_after` 的说明 ——
    // 过滤留在 handler 会迫使调用方超量取数，这里过滤才能让 LIMIT 语义准确。
    if let Some(after) = query.created_after {
        builder.push(" AND created_at > ").push_bind(after);
    }
    if let Some(before) = query.created_before {
        builder.push(" AND created_at < ").push_bind(before);
    }
    if let Some(org_id) = &query.organization_id {
        builder
            .push(" AND organization_id = ")
            .push_bind(org_id.clone());
    }
    if let Some(root_user_id) = &query.root_user_id {
        builder
            .push(" AND root_user_id = ")
            .push_bind(root_user_id.clone());
    }
}
