//! Message DAO 模块

use crate::models::message::{MessagePo, ToolCallMessage};
use crate::models::vector::VectorIndexParams;
use crate::pkg::RequestContext;
use common::enums::{MessageRole, MessageStatus, MessageType};
use common::error::Result;

/// 消息通用查询条件
///
/// 支持组合查询，所有字段都是 Option：
/// - None 表示不限制该条件
/// - Some(value) 表示必须匹配该值
#[derive(Debug, Clone, Default)]
pub struct MessageQuery {
    /// 按消息 ID 查询（通常返回单条）
    pub id: Option<String>,
    /// 按多个消息 ID 批量查询（用于向量搜索结果回填）
    pub ids: Option<Vec<String>>,
    /// 排除指定 ID：收件箱分批拉取时排除本唤醒内已判定的候选，
    /// 避免每批都从同一批头部重扫、永远拉不到新消息。空 vec 不过滤。
    pub exclude_ids: Vec<String>,
    /// 按任务 ID 查询
    ///
    /// `None` 表示**不限制**；要表达「任务为空」必须用
    /// [`task_id_is_null`](Self::task_id_is_null)——两者语义不同。
    pub task_id: Option<String>,
    /// 要求 `task_id IS NULL`（仅当 `task_id` 为 `None` 时有意义）
    ///
    /// 用于「无项目 / 无任务」上下文的精确匹配：`Option` 相等不能用
    /// 「空值跳过过滤」代替，否则会把别的任务下的消息吸进同一轮。
    pub task_id_is_null: bool,
    /// 按项目 ID 查询
    pub project_id: Option<String>,
    /// 按多个项目 ID 批量 IN 查询（批量去重用）
    pub project_ids: Option<Vec<String>>,
    /// 按发送方 ID 查询
    pub from_id: Option<String>,
    /// 按发送方角色查询（与 `from_id` 一起构成「同一发送者」判据）
    pub from_role: Option<MessageRole>,
    /// 按接收方 ID 查询
    pub to_id: Option<String>,
    /// 双向参与者过滤：`from_id IN (...) AND to_id IN (...)`（收发双方都在集合内）
    ///
    /// 用于 1v1 私聊精确收窄成「我↔目标 Agent」的消息流。空 vec 不过滤。
    /// 与 `from_id` / `to_id` 的等值条件可叠加（进一步缩小范围）。
    pub participants: Option<Vec<String>>,
    /// 按回复目标消息 ID 查询（直接回复某条消息的消息）
    pub reply_to_id: Option<String>,
    /// 按外部会话 ID 查询（飞书 `oc_xxx`，私聊 / 群聊统一）
    ///
    /// 用于按会话拉取上下文：群聊判定、会话详情等场景。
    pub chat_id: Option<String>,
    /// 按消息链根 ID 查询（一次拉取整条消息链）
    ///
    /// 语义是 `root_id = ?`（严格等于）。若要一并把「链根消息自身」也拉回来
    /// （它的 `root_id` 往往指向自己或为空），用 [`chain_root`](Self::chain_root)。
    pub root_id: Option<String>,
    /// 按消息链根拉取**整条链**：`AND (root_id = ? OR id = ?)`
    ///
    /// 与 [`root_id`](Self::root_id) 的分工：`root_id` 只匹配 `root_id = ?`，
    /// 而链首消息的 `root_id` 常指向自身（或为 NULL），会被漏掉；本槽把
    /// 「链根消息自身」这一支也带上，一次拉齐整条链。
    ///
    /// 只做粗筛（SQL 更宽），最终判据仍由领域层 `inbox::accepts` 精筛。
    /// 与 `project_id` / `task_id` 等字段是 AND 叠加关系（调用方按需一起填）。
    pub chain_root: Option<String>,
    /// 按接收方角色查询（如 Agent/User/System）
    pub to_role: Option<MessageRole>,
    /// 按消息类型查询
    pub message_type: Option<MessageType>,
    /// 按多个消息类型 IN 查询（inbox 需要 Text + Mixed 一起扫描：
    /// 带协议附件的消息落库为 Mixed，但正文里仍是同一话题的补充输入）
    pub message_type_in: Option<Vec<MessageType>>,
    /// 要求 `file_type IS NULL`（无附件的纯文本消息）
    pub file_type_is_null: bool,
    /// 线程兼容过滤：只返回 `thread_id IS NULL` 或等于该值的消息
    ///
    /// 用于「thread_id 只作否决项」的场景：两端都有且不等才拒绝，
    /// 任一端缺失（NULL）都放行。SQL 侧表达为
    /// `thread_id IS NULL OR thread_id = ?`，避免内存筛把查询配额挤占掉。
    pub thread_id_compatible: Option<String>,
    /// 按状态 IN 查询（支持多选）
    pub status_in: Option<Vec<MessageStatus>>,
    /// 创建时间**下界**（开区间：`created_at > created_after`，毫秒）
    ///
    /// 与 [`created_before`](Self::created_before) 组成时间窗口，用于分页游标：
    /// 翻旧页传 `created_before`、轮询新消息传 `created_after`。
    ///
    /// ⚠️ 这两个条件**必须在 SQL 里过滤**。此前时间过滤只在 handler 层做内存筛，
    /// 于是只能「超量取 `limit + 100` 条再筛」（历史遗留的固定缓冲），既不准
    /// （筛掉超过缓冲量就截断）又让 `LIMIT` 语义失真。
    pub created_after: Option<i64>,
    /// 创建时间**上界**（开区间：`created_at < created_before`，毫秒）
    pub created_before: Option<i64>,
    /// 限制返回条数（分页）
    pub limit: Option<usize>,
    /// 跳过条数（分页）
    pub offset: Option<usize>,
    /// 排序规则，如 "created_at ASC", "created_at DESC"
    pub order_by: Option<String>,
    /// 关键词搜索（用于 FTS5 全文检索，由 search_messages 方法使用）
    pub keyword: Option<String>,
    /// 按组织 ID 查询（多租户隔离）
    pub organization_id: Option<String>,
    /// 按归属用户查询（「与我相关」的消息集合）
    ///
    /// 语义见 [`MessagePo::root_user_id`]：我发的 / 发给我的 / Agent 间但归属我的。
    /// 默认会话（哨兵 `project_id`）用它把同组织其他人的无项目消息挡在外面，
    /// 且下推 SQL 以保证 LIMIT / total 语义准确。
    pub root_user_id: Option<String>,
}

/// ✅ 消息搜索统一入参（关键词搜索 + 向量语义搜索共用）
#[derive(Debug, Clone, Default)]
pub struct MessageSearch {
    /// 关键词搜索查询（用于 FTS5 全文检索）
    pub keyword: Option<String>,
    /// 查询向量（用于向量语义搜索，DAL 层填充）
    pub query_vector: Option<Vec<f32>>,
    /// 返回 Top K 结果（向量搜索专用）
    pub top_k: Option<i32>,
    /// ✅ 业务过滤条件（直接复用 MessageQuery）
    pub filters: MessageQuery,
}

// ==================== 接口 ====================

/// Message DAO 接口
#[async_trait::async_trait]
pub trait MessageDao: Send + Sync {
    /// 插入一条新消息
    async fn insert(&self, ctx: RequestContext, message: &MessagePo) -> Result<()>;

    /// 通用查询方法
    ///
    /// 支持组合查询条件，所有字段都是 Option
    /// 示例：
    /// ```ignore
    /// let messages = dao.query(ctx, MessageQuery {
    ///     task_id: Some("task-123".to_string()),
    ///     status_in: Some(vec![MessageStatus::Pending, MessageStatus::Processing]),
    ///     limit: Some(10),
    ///     ..Default::default()
    /// }).await?;
    /// ```
    async fn query(&self, ctx: RequestContext, query: MessageQuery) -> Result<Vec<MessagePo>>;

    /// 根据 ID 查找消息
    async fn find_by_id(&self, ctx: RequestContext, id: &str) -> Result<Option<MessagePo>>;

    /// 回写消息的外部渠道键（`messages.external_key`）
    ///
    /// 出站推送成功后调用：`external_key` 形如 `"lark:om_xxx"`（渠道前缀防撞键），
    /// `message_id` 为内部消息 ID。同一消息重复推送以后写为准。
    async fn set_external_key(
        &self,
        ctx: RequestContext,
        message_id: &str,
        external_key: &str,
    ) -> Result<()>;

    /// 按外部渠道键反查内部消息 ID（未留痕返回 None）
    ///
    /// 入站适配用：飞书回复/话题消息的 parent_id/root_id 是外部 ID（om_xxx），
    /// 需经此映射解析为内部消息 ID 才能挂 reply_to_id。
    async fn find_id_by_external_key(
        &self,
        ctx: RequestContext,
        external_key: &str,
    ) -> Result<Option<String>>;

    /// 按外部渠道键 + 接收者（`to_id`）反查内部消息 ID（未留痕返回 None）
    ///
    /// 多渠道多接收者场景：同一条外部消息会按接收者各落一份副本（`external_key` 相同、
    /// `to_id` 不同，如飞书群里同时 @ 多个 Agent），幂等去重必须带接收者维度，
    /// 否则第二个接收者会被误判为重复消息而吞掉。
    async fn find_id_by_external_key_for_recipient(
        &self,
        ctx: RequestContext,
        external_key: &str,
        to_id: &str,
    ) -> Result<Option<String>>;

    /// 根据任务 ID 查询所有消息，按创建时间升序排列
    /// 如果传入 limit 则限制返回数量
    async fn list_by_task_id(
        &self,
        ctx: RequestContext,
        task_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>>;

    /// 根据项目 ID 查询所有消息，按创建时间升序排列
    /// 如果传入 limit 则限制返回数量
    async fn list_by_project_id(
        &self,
        ctx: RequestContext,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>>;

    /// 根据来源 ID 查询所有消息
    async fn list_by_from_id(
        &self,
        ctx: RequestContext,
        from_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>>;

    /// 根据目标 ID 查询所有消息
    async fn list_by_to_id(
        &self,
        ctx: RequestContext,
        to_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>>;

    /// 删除消息（软删除可以用 status，但消息一般不删除，这里留作审计，所以接口只做物理删除保留）
    async fn delete(&self, ctx: RequestContext, id: &str) -> Result<()>;

    /// 统计指定任务的消息数量
    async fn count_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<u64>;

    /// 统计符合查询条件的消息数量（复用 query 的 filter 逻辑，只跑 COUNT 不跑 LIST）
    async fn count(&self, ctx: RequestContext, query: MessageQuery) -> Result<u64>;

    /// 删除任务下所有消息（清空任务对话）
    async fn delete_by_task_id(&self, ctx: RequestContext, task_id: &str) -> Result<()>;

    /// 更新消息处理状态
    async fn update_status(
        &self,
        ctx: RequestContext,
        id: &str,
        status: MessageStatus,
    ) -> Result<()>;

    /// 按 ID 集合批量更新状态（单条 SQL，返回实际影响行数）
    ///
    /// 空集合直接返回 0，不产生一次空 `IN ()` 查询。
    async fn update_status_batch(
        &self,
        ctx: RequestContext,
        message_ids: &[String],
        status: MessageStatus,
    ) -> Result<u64>;

    /// 根据多个状态查询消息（用于启动恢复未处理消息）
    async fn list_by_status(
        &self,
        ctx: RequestContext,
        status: Vec<MessageStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<MessagePo>>;

    /// 创建工具调用请求消息（便捷方法）
    /// 工具调用请求由 Agent 发起，请求执行某个工具
    async fn create_tool_call_request(
        &self,
        ctx: RequestContext,
        req: ToolCallMessage,
    ) -> Result<MessagePo>;

    /// 创建工具调用结果消息（便捷方法）
    /// 工具调用结果由执行器返回，包含执行结果
    async fn create_tool_call_result(
        &self,
        ctx: RequestContext,
        res: ToolCallMessage,
    ) -> Result<MessagePo>;

    /// 全文检索消息
    ///
    /// 使用 FTS5 MATCH + BM25 排序，返回匹配的消息及 FTS 相关性评分。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - search: 统一搜索参数（关键词 + 业务过滤）
    /// # 返回
    /// - 匹配的消息列表（按 BM25 相关性排序），每条携带 `fts_rank`（越小越相关）
    async fn search_messages(
        &self,
        ctx: RequestContext,
        search: MessageSearch,
    ) -> Result<Vec<(MessagePo, Option<f32>)>>;
}

// ==================== MessageVectorDao Trait ====================

/// ✅ Message Vector DAO trait - 仅负责消息向量索引的 CRUD，与基础消息数据完全解耦
#[async_trait::async_trait]
pub trait MessageVectorDao: Send + Sync {
    /// 插入或更新消息的向量索引
    async fn upsert_vector(
        &self,
        ctx: RequestContext,
        message_id: &str,
        vector_params: &VectorIndexParams,
    ) -> Result<()>;

    /// 纯向量语义搜索，返回完整的向量行数据 + 相似度距离（业务过滤在 DAO 内转译为向量谓词下推）
    async fn search_vector(
        &self,
        ctx: RequestContext,
        query_vector: &[f32],
        top_k: i32,
        filters: &MessageQuery,
    ) -> Result<Vec<crate::models::vector::VectorSearchHit>>;

    /// 获取指定消息的完整向量行数据（包含元信息）
    async fn get_vector_row(
        &self,
        ctx: RequestContext,
        message_id: &str,
    ) -> Result<Option<crate::models::vector::VectorRow>>;

    /// 删除消息的向量索引
    async fn delete_vector(&self, ctx: RequestContext, message_id: &str) -> Result<()>;

    /// 清空所有向量索引
    async fn clear_collection(&self, ctx: RequestContext) -> Result<()>;
}

pub mod sqlite;
pub mod vector;

pub use self::sqlite::{dao, init as init_base, new};
pub use self::vector::{dao as vector_dao, init as init_vector, new as new_message_vector_dao};

/// 统一初始化所有 Message DAO 单例
pub fn init() {
    init_base();
    init_vector();
}

#[cfg(test)]
mod sqlite_test;
#[cfg(test)]
mod vector_test;
