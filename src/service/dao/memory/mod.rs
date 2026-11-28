//! Memory DAO - 记忆系统数据访问
//!\n//! 负责：\n//! - 短期记忆索引的增删查改（SQLite）\n//! - 长期知识图谱节点的增删查改（SQLite）\n//! - 记忆追踪文件的写入（每日文件追加）\n//! - 原始记忆不可修改不可删除，只能追加，符合设计原则\n\nuse async_trait::async_trait;
use crate::models::memory::{
    KnowledgeNodeRelationPo, KnowledgePropertyPo, KnowledgeReferencePo, LongTermKnowledgeNodePo,
    MemoryTrace, MemoryTracePosition, ShortTermMemoryIndexPo,
};
use crate::models::vector::{VectorIndexParams, VectorSearchHit};
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::api::{PagedResult, PaginationParams};
use common::enums::ontology::PropertyTargetType;
use common::enums::{MemoryStatus, MemoryType};
use common::error::Result;
use common::ontology_property::PropertyFilter;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ==================== 查询参数结构体 ====================

/// 记忆查询的排序方向
///
/// 同一个「取 N 条」在不同场景下语义相反：
/// - 取对话上下文要**最近**的（【历史对话】）
/// - 取待沉淀队列要**最早**的（否则老记忆会被新记忆持续挤出窗口，永远轮不到沉淀）
///
/// # 作用域
/// 目前仅作用于**短期记忆**查询（`query_short_term`）。长期知识节点查询固定按
/// `updated_at DESC`（最近修改优先，便于捞回刚更新的节点），不受此字段影响。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MemorySortOrder {
    /// 最近优先：`ORDER BY created_at DESC, rowid DESC`
    ///
    /// 适用于「给我最近 N 条」的上下文类查询。
    ///
    /// 次序键用 `rowid` 而不是 `id`：历史短期记忆 ID 是内容哈希（`st_{sha256}`），
    /// 新数据已统一为 UUIDv7；但 `created_at` 是秒级，同秒写入很常见，只有 `rowid`
    /// （插入顺序）对**新旧两种 ID 格式**都能保证同秒内后写入的排在前面。
    #[default]
    RecentFirst,
    /// 最早优先：`ORDER BY created_at ASC, rowid ASC`
    ///
    /// 适用于「给我最早未处理的 N 条」的队列类查询（如沉淀队列、待整理队列），
    /// 保证先进先出，不会饿死老数据。
    OldestFirst,
}

impl MemorySortOrder {
    /// 渲染为 SQL 的 ORDER BY 子句（含前导空格）
    ///
    /// `rowid` 是 SQLite 的插入顺序，方向必须与主序一致：最近优先取 `DESC`，
    /// 最早优先取 `ASC`。分页（OFFSET）依赖这个确定的次序键，否则同秒行
    /// 在不同页之间的相对次序可能变化，导致漏行或重复。
    pub fn to_sql(&self) -> &'static str {
        match self {
            MemorySortOrder::RecentFirst => " ORDER BY created_at DESC, rowid DESC",
            MemorySortOrder::OldestFirst => " ORDER BY created_at ASC, rowid ASC",
        }
    }
}

/// ✅ 记忆通用查询参数（用于业务过滤）
#[derive(Debug, Clone, Default)]
pub struct MemoryQuery {
    /// 按 ID 批量查询（向量搜索的核心过滤）
    pub ids: Option<Vec<String>>,
    /// 按 Agent ID 过滤（**显式归属筛选**：只看该 Agent 沉淀的记忆）
    ///
    /// ⚠️ 这是「筛什么」，不是「能看到什么」：知识节点是**蜂巢共享**的，任何 Agent 都
    /// 能看到全部知识节点。`None` **或空串**都表示不过滤（空串是历史调用方表达
    /// 「全局」的方式，必须与 `None` 同义，否则 `agent_id = ''` 会恒空）。
    pub agent_id: Option<String>,
    /// 按状态过滤
    pub status: Option<MemoryStatus>,
    /// 排除特定状态（软删除专用）
    pub exclude_status: Option<MemoryStatus>,
    /// 关键词搜索（用于传统 LIKE/MATCH 匹配）
    pub keyword: Option<String>,
    /// 最大返回条数
    pub limit: Option<usize>,
    /// 分页偏移（None = 从 0 开始）
    ///
    /// 与 `limit` 配合用于分批处理（如全量向量重建逐页取出），
    /// 单独设置 offset 而不设 limit 表示「跳过前 offset 条，不限上限」。
    pub offset: Option<usize>,
    /// ✅ 按记忆类型过滤
    pub memory_type: Option<MemoryType>,
    /// 按 tags 过滤（OR 语义，命中任一 tag 即可，JSON 数组列）
    pub tags: Option<Vec<String>>,
    /// 按 task_id 过滤（聚焦到特定任务的记忆，注意力机制）
    /// None = 不过滤（默认，取所有任务的最近记忆）
    /// Some(id) = 只取该 task 的记忆
    pub task_id: Option<String>,
    /// 新增：按知识节点类型过滤（summary/concept/fact/procedure）
    /// 注意：与 memory_type 不同——memory_type 是记忆大类型，node_type 是知识节点的子类型
    pub node_type: Option<String>,
    /// 是否把**退役**（`MemoryStatus::Forgotten`，即 status=0）的知识节点也纳入召回
    ///
    /// 默认 `false` = 沿用既有行为（查询默认排除软删除 / 遗忘的记忆）。
    ///
    /// # 优先级
    /// `status` 显式指定 > `exclude_status`（明确排除）> `include_retired`（可选包含）>
    /// 默认排除。顺序不是随意的：「明确排除」的语义强度**高于**「可选包含」，
    /// 调用方显式投了排除就不该被一个布尔开关放开。
    pub include_retired: bool,
    /// 排序方向，默认 [`MemorySortOrder::RecentFirst`]（保持历史行为）
    ///
    /// 队列类查询（如待沉淀短期记忆）应显式指定 [`MemorySortOrder::OldestFirst`]。
    pub order: MemorySortOrder,
}

/// 词频聚合行（本体漂移看板的 SQL 聚合结果）
///
/// 一个词一行：`term` 是**归一化后的原文**（`LOWER(TRIM(col))`，与
/// `common::ontology::normalize` 同口径——大小写/首尾空白变体在聚合侧合并为一词），
/// `count` 是该词的行数，`agent_count` 是独立产出该词的 Agent 数（决策清单
/// "是否多源"信号）。是否属于词表外（漂移）由上层 `common::ontology::resolve`
/// 用内存词表判定——聚合 SQL 只计数，不 JOIN 本体表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct TermFrequencyRow {
    /// 归一化后的词（`relation_type` / `node_type` 经 `LOWER(TRIM())` 归一）
    pub term: String,
    /// 出现次数
    pub count: i64,
    /// 独立产出该词的 Agent 数（关系侧按**源节点归属**去重）
    pub agent_count: i64,
}

/// 属性域覆盖率聚合投影行（看板专用瘦投影，非 PO）
///
/// 一个 `(term_key, node_type)` 组合一行：`count` 是该组合上的**生效属性值**条数。
/// 是否域外由上层用 TBox 属性定义的 `domain_classes` 判定——聚合 SQL 只按
/// `target_type = 'node'` 与双方 status 过滤计数，不 JOIN 词表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct PropertyDomainFreqRow {
    /// 属性语义锚点（`knowledge_property.term_key`）
    pub term_key: String,
    /// 挂载节点的实体类（`long_term_knowledge_node.node_type`）
    pub node_type: String,
    /// 该组合的生效属性值条数
    pub count: i64,
}

/// 属性取值频次聚合投影行（属性有效性统计专用瘦投影，非 PO）
///
/// 一个 `(term_key, node_type, value)` 三元组一行：`value_text` 是**统一序列化后**
/// 的取值文本表示（泛化表四选一值列 → 同一把尺子），`count` 是该取值在该组合上
/// 的生效条数。众数 / 占比 / 标黄由 DAL 纯函数计算——SQL 只负责计数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct PropertyValueFreqRow {
    /// 属性语义锚点（`knowledge_property.term_key`）
    pub term_key: String,
    /// 挂载节点的实体类（`long_term_knowledge_node.node_type`）
    pub node_type: String,
    /// 取值文本表示（value_text / value_num / value_bool / value_ref 统一序列化）
    pub value_text: String,
    /// 该取值的生效条数
    pub count: i64,
}

/// 漂移关系（边）明细投影行（看板下钻专用瘦投影，非 PO）
///
/// 不携带权重/状态等关系本体字段，只回明细卡片所需最小列集；`agent_id` 取
/// **源节点归属**（关系表无 agent 列），`source_name` / `target_name` 由 JOIN
/// 两端节点表取得。DAO 层投影 → DAL 层转 `common::api` DTO。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DriftRelationDetailRow {
    /// 边 ID
    pub id: String,
    /// 产出该边的 Agent（源节点归属）
    pub agent_id: String,
    /// 源节点名称
    pub source_name: String,
    /// 目标节点名称
    pub target_name: String,
    /// 创建时间戳（秒）
    pub created_at: i64,
}

/// 漂移节点明细投影行（看板下钻专用瘦投影，非 PO）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DriftClassDetailRow {
    /// 节点 ID
    pub id: String,
    /// 产出该节点的 Agent
    pub agent_id: String,
    /// 节点名称
    pub name: String,
    /// 创建时间戳（秒）
    pub created_at: i64,
}

/// 记忆轨迹分页查询上限（与思考轨迹同口径，避免单次全量扫描返回过多明细）
pub const MAX_MEMORY_TRACE_QUERY_LIMIT: usize = 100;

/// 记忆轨迹默认分页大小
pub const DEFAULT_MEMORY_TRACE_QUERY_LIMIT: usize = 20;

/// MemoryTrace 分页查询条件
///
/// 记忆轨迹按日落在 `agents/{agent_id}/memory/YYYYMMDD.jsonl`，本查询只读文件、
/// 不触碰 SQLite 索引。`agent_id` 为 `None` 时遍历全部 Agent 目录（Admin 全量视图）；
/// `trace_id` 为**精确匹配**，详情弹窗用它取完整 input/output。
#[derive(Debug, Clone, Default)]
pub struct MemoryTraceQuery {
    /// 按 Agent 过滤；None = 遍历全部 Agent
    pub agent_id: Option<String>,
    /// 按任务过滤（精确匹配）
    pub task_id: Option<String>,
    /// 按请求日志 ID 过滤（精确匹配）
    pub log_id: Option<String>,
    /// 按 trace ID 精确查询（详情）
    pub trace_id: Option<String>,
    /// 创建时间下界（秒，含）
    pub created_after: Option<i64>,
    /// 创建时间上界（秒，含）
    pub created_before: Option<i64>,
    /// 分页参数
    pub pagination: PaginationParams,
}

/// ✅ 记忆搜索统一入参（关键词搜索 + 向量语义搜索共用）
#[derive(Debug, Clone, Default)]
pub struct MemorySearch {
    /// 关键词搜索查询（用于传统全文检索）
    pub keyword: Option<String>,
    /// 查询向量（用于向量语义搜索，DAL 层填充）
    pub query_vector: Option<Vec<f32>>,
    /// 返回 Top K 结果（向量搜索专用）
    pub top_k: Option<i32>,
    /// 向量距离阈值，超过此值的结果被过滤。None 表示使用默认值 0.8
    pub vector_distance_threshold: Option<f32>,
    /// ✅ 业务过滤条件（直接复用 MemoryQuery）
    pub filters: MemoryQuery,
}

// ==================== DAO 接口 ====================

/// Memory DAO 接口
///
/// 原始记忆不可修改不可删除，只能追加查询
#[async_trait]
pub trait MemoryDao: Send + Sync {
    /// 追加写入单条 MemoryTrace 到每日 JSONL 文件
    ///
    /// 仅负责文件写入，不写入 SQLite 索引。
    /// 上层（DAL）拿到 position 后，可后续构造 `ShortTermMemoryIndexPo` 并调用
    /// `create_short_term_index` 建立索引，或写入 `KnowledgeReferencePo` 建立引用。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - trace: 记忆追踪
    /// # 返回
    /// - 成功返回 `MemoryTracePosition`（trace_id + 文件名 + 行号）
    /// - 失败返回 Err
    async fn append_trace(
        &self,
        ctx: RequestContext,
        trace: &MemoryTrace,
    ) -> Result<MemoryTracePosition>;

    /// 批量追加多条 MemoryTrace 到每日 JSONL 文件
    ///
    /// 仅负责文件写入，不写入 SQLite 索引。
    /// 顺序写入，按入参顺序返回 position 列表。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - traces: 记忆追踪列表
    /// # 返回
    /// - 成功返回 position 列表（顺序与入参一致）
    /// - 失败返回 Err
    async fn batch_append_traces(
        &self,
        ctx: RequestContext,
        traces: &[MemoryTrace],
    ) -> Result<Vec<MemoryTracePosition>>;

    /// 分页查询记忆轨迹（只读每日 JSONL 文件）
    ///
    /// 与 `append_trace` 对称：写入按 Agent 分目录、按日落文件，读取同样按此布局
    /// 扫描。结果按 `created_at` 倒序（同一秒内按 `id` 倒序保证分页顺序稳定）。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - query: 过滤条件 + 分页（limit 不得超过 [`MAX_MEMORY_TRACE_QUERY_LIMIT`]）
    /// # 返回
    /// - 分页结果（`total` 为过滤后的总条数）
    async fn query_traces(
        &self,
        ctx: RequestContext,
        query: MemoryTraceQuery,
    ) -> Result<PagedResult<MemoryTrace>>;

    /// 按 trace ID 精确读取单条记忆轨迹（详情，返回完整 input/output）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - agent_id: 轨迹所属 Agent（定位文件目录，必填）
    /// - trace_id: 轨迹 ID
    /// # 返回
    /// - 找到返回 Some(trace)，未找到返回 None
    async fn get_trace(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        trace_id: &str,
    ) -> Result<Option<MemoryTrace>>;

    /// 按 trace_id 集合**批量解析落盘物理位置**（`date_path` + `line_number`）
    ///
    /// 与 `query_traces` 的分工（**别用 `query_traces` 来做这件事**）：
    /// - `query_traces` 是列表/详情查询，受 `MAX_MEMORY_TRACE_QUERY_LIMIT` 分页上限约束，
    ///   且返回的 trace **不带** `position`（写入侧才回填）⇒ 拿不到行号；
    /// - 本方法是精确定位，不受分页上限约束，服务于「知识节点 → 短期记忆 → trace」引用链。
    ///
    /// # 返回
    /// `trace_id → MemoryTracePosition`。**未命中的 trace_id 缺席于结果**（不报错）：
    /// trace 可能因轮转/清理读不到，但引用关系本身仍成立。
    async fn resolve_trace_positions(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        trace_ids: &[String],
    ) -> Result<HashMap<String, MemoryTracePosition>>;

    /// 创建短期记忆索引（仅写 SQLite，不接触文件）
    ///
    /// 由 DAL 层在 trace 落盘后构造完整 `ShortTermMemoryIndexPo`（含 trace_ids、summary、tags 等）
    /// 后调用此方法插入索引表。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - index: 完整短期记忆索引
    /// # 返回
    /// - 成功返回 Ok(())
    /// - 失败返回 Err
    async fn create_short_term_index(
        &self,
        ctx: RequestContext,
        index: ShortTermMemoryIndexPo,
    ) -> Result<()>;

    /// 更新短期记忆索引（按 id 全字段覆盖）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - index: 完整短期记忆索引（id 必须存在）
    /// # 返回
    /// - 成功返回 Ok(())
    /// - 记录不存在返回 Err(common::error::Error::not_found)
    async fn update_short_term_index(
        &self,
        ctx: RequestContext,
        index: ShortTermMemoryIndexPo,
    ) -> Result<()>;

    /// 根据 ID 查询短期记忆索引
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - id: 记忆 ID（hash）
    /// # 返回
    /// - 找到返回 Some(index)
    /// - 没找到返回 None
    async fn get_short_term_index(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<ShortTermMemoryIndexPo>>;

    /// 查询 Agent 的所有短期记忆索引（按时间倒序）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - agent_id: Agent ID
    /// - limit: 最大返回条数
    /// # 返回
    /// - 索引列表
    async fn list_short_term_by_agent(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ShortTermMemoryIndexPo>>;

    /// 通用组合查询短期记忆索引
    async fn query_short_term(
        &self,
        ctx: RequestContext,
        query: MemoryQuery,
    ) -> Result<Vec<ShortTermMemoryIndexPo>>;

    /// 全文检索短期记忆索引
    ///
    /// 使用 FTS5 MATCH + BM25 排序，返回匹配的索引及 FTS 相关性评分。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - search: 统一搜索参数（关键词 + 业务过滤）
    /// # 返回
    /// - 匹配的索引列表（按 BM25 相关性排序），每条携带 `fts_rank`（越小越相关）
    async fn search_short_term(
        &self,
        ctx: RequestContext,
        search: MemorySearch,
    ) -> Result<Vec<(ShortTermMemoryIndexPo, Option<f32>)>>;

    /// 读取记忆追踪完整内容
    ///
    /// 根据索引中的 date_path + byte_start + byte_length 读取内容
    ///
    /// # 参数
    /// - index: 短期索引
    /// # 返回
    /// - 完整内容字符串
    fn read_memory_content(&self, index: &ShortTermMemoryIndexPo) -> Result<String>;

    /// 遗忘短期记忆索引（软删除，标记为已遗忘）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - id: 索引 ID
    /// # 返回
    /// - 成功返回 Ok(())
    async fn forget_short_term_index(&self, ctx: RequestContext, id: &str) -> Result<()>;

    // ========== 长期知识图谱相关 ==========

    /// 创建或更新知识节点（upsert）
    ///
    /// 如果节点 ID 已存在则更新，不存在则创建
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - node: 知识节点
    /// # 返回
    /// - 成功返回 Ok(())
    async fn save_knowledge_node(
        &self,
        ctx: RequestContext,
        node: &LongTermKnowledgeNodePo,
    ) -> Result<()>;

    /// 更新知识节点（按 id 全字段覆盖）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - node: 完整知识节点（id 必须存在）
    /// # 返回
    /// - 成功返回 Ok(())
    /// - 记录不存在返回 Err(common::error::Error::not_found)
    async fn update_knowledge_node(
        &self,
        ctx: RequestContext,
        node: &LongTermKnowledgeNodePo,
    ) -> Result<()>;

    /// 批量创建或更新知识节点（批量 upsert）
    ///
    /// 用于批量更新知识图谱，一次写入多个节点
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - nodes: 节点列表
    /// # 返回
    /// - 成功返回 Ok(())
    async fn batch_save_knowledge_nodes(
        &self,
        ctx: RequestContext,
        nodes: &[LongTermKnowledgeNodePo],
    ) -> Result<()>;

    /// 根据 ID 获取知识节点
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - id: 节点 ID
    /// # 返回
    /// - 找到返回 Some(node), 没找到返回 None
    async fn get_knowledge_node(
        &self,
        ctx: RequestContext,
        id: &str,
    ) -> Result<Option<LongTermKnowledgeNodePo>>;

    /// 查询 Agent 的所有知识节点
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - agent_id: Agent ID
    /// - node_type: 可选过滤节点类型，None 不过滤
    /// - limit: 最大返回条数
    /// # 返回
    /// - 节点列表
    async fn list_knowledge_nodes_by_agent(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        node_type: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LongTermKnowledgeNodePo>>;

    /// 通用组合查询知识节点
    async fn query_knowledge_nodes(
        &self,
        ctx: RequestContext,
        query: MemoryQuery,
    ) -> Result<Vec<LongTermKnowledgeNodePo>>;

    /// 全文检索知识节点
    ///
    /// 使用 FTS5 MATCH + BM25 排序，返回匹配的节点及 FTS 相关性评分。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - search: 统一搜索参数（关键词 + 业务过滤）
    /// # 返回
    /// - 匹配的节点列表（按 BM25 相关性排序），每条携带 `fts_rank`（越小越相关）
    async fn search_knowledge_nodes(
        &self,
        ctx: RequestContext,
        search: MemorySearch,
    ) -> Result<Vec<(LongTermKnowledgeNodePo, Option<f32>)>>;

    /// 删除知识节点
    ///
    /// 同时删除相关的引用
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - id: 节点 ID
    /// # 返回
    /// - 成功返回 Ok(())
    async fn delete_knowledge_node(&self, ctx: RequestContext, id: &str) -> Result<()>;

    /// 添加知识引用
    ///
    /// 记录知识节点引用了哪些原始短期记忆
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - reference: 引用
    /// # 返回
    /// - 成功返回 Ok(())
    async fn add_knowledge_reference(
        &self,
        ctx: RequestContext,
        reference: &KnowledgeReferencePo,
    ) -> Result<()>;

    /// 批量添加知识引用
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - references: 引用列表
    /// # 返回
    /// - 成功返回 Ok(())
    async fn batch_add_knowledge_references(
        &self,
        ctx: RequestContext,
        references: &[KnowledgeReferencePo],
    ) -> Result<()>;

    /// 获取知识节点的所有引用
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - knowledge_id: 知识节点 ID
    /// # 返回
    /// - 引用列表
    async fn list_knowledge_references(
        &self,
        ctx: RequestContext,
        knowledge_id: &str,
    ) -> Result<Vec<KnowledgeReferencePo>>;

    // ========== 知识节点关系相关 ==========

    /// 添加知识节点关系
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - relation: 关系
    /// # 返回
    /// - 成功返回 Ok(())
    async fn add_knowledge_relation(
        &self,
        ctx: RequestContext,
        relation: &KnowledgeNodeRelationPo,
    ) -> Result<()>;

    /// 批量添加知识节点关系
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - relations: 关系列表
    /// # 返回
    /// - 成功返回 Ok(())
    async fn batch_add_knowledge_relations(
        &self,
        ctx: RequestContext,
        relations: &[KnowledgeNodeRelationPo],
    ) -> Result<()>;

    /// Upsert 知识节点关系（按 id 冲突更新 source/target/type/updated_at）
    ///
    /// 用于 DAL 层 `update` 方法 — 给 Relation 提供"补充数据"语义。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - relation: 关系 PO（必带 id）
    /// # 返回
    /// - 成功返回 Ok(())
    async fn upsert_knowledge_relation(
        &self,
        ctx: RequestContext,
        relation: &KnowledgeNodeRelationPo,
    ) -> Result<()>;

    /// 获取节点的所有出边关系（从该节点出发）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - source_id: 源节点 ID
    /// # 返回
    /// - 关系列表
    async fn list_outgoing_relations(
        &self,
        ctx: RequestContext,
        source_id: &str,
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    /// 获取节点的所有入边关系（指向该节点）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - target_id: 目标节点 ID
    /// # 返回
    /// - 关系列表
    async fn list_incoming_relations(
        &self,
        ctx: RequestContext,
        target_id: &str,
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    /// 获取节点的所有关系（出入边都包含）
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - node_id: 节点 ID
    /// # 返回
    /// - 关系列表
    async fn list_all_relations_for_node(
        &self,
        ctx: RequestContext,
        node_id: &str,
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    /// 按关系度数倒序取 Top N 活跃知识节点
    ///
    /// 聚合下推到 SQLite，只返回最终 N 行 `(节点, 入度, 出度)`；
    /// 避免「全量节点 + 全量关系」进内存再排序。
    async fn top_seed_nodes_by_degree(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
        limit: usize,
    ) -> Result<Vec<(LongTermKnowledgeNodePo, usize, usize)>>;

    /// 批量查询指定节点的入/出度（SQL 聚合，不返回边明细）
    ///
    /// 用于主题推荐：命中集通常很小，但可能包含高度数 hub，
    /// 只回传聚合值，避免把 hub 的全部关系拉回内存。
    async fn degrees_for_node_ids(
        &self,
        ctx: RequestContext,
        node_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (usize, usize)>>;

    /// 批量获取多个节点的所有关系（出入边都包含）
    ///
    /// 相当于对每个 node_id 调用 list_all_relations_for_node，然后合并去重。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - node_ids: 节点 ID 列表
    /// # 返回
    /// - 关系列表
    async fn list_relations_batch(
        &self,
        ctx: RequestContext,
        node_ids: &[String],
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    /// 按「每条种子最多 `per_seed` 条边」取一跳邻域（裁剪在 SQL 侧完成）
    async fn top_relations_by_seed_ids(
        &self,
        ctx: RequestContext,
        seed_ids: &[String],
        per_seed: usize,
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    /// 按 ID 批量查询生效关系边（仅 status = Active）
    ///
    /// 供 MemoryQuery.ids 精确取边（如 delete_memory 的前置取数）；关系是依附
    /// 节点的派生视图，不提供无 ids 的全量扫描 —— 全量语义走图谱遍历接口。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - query: 记忆查询条件（仅消费 ids；缺失或为空返回空列表）
    /// # 返回
    /// - 生效关系列表
    async fn query_knowledge_relations(
        &self,
        ctx: RequestContext,
        query: MemoryQuery,
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    /// 软删除指定关系（标记为 Deleted，行保留支持恢复）
    ///
    /// 与 delete_knowledge_node 的遗忘语义同族；生效边查询默认过滤非 Active，
    /// 软删后边即刻从图谱消失。仅作用于生效边（status = 1），历史 Superseded
    /// 边不受影响 —— 版本链语义不可被覆盖。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - relation_id: 关系 ID
    /// # 返回
    /// - 成功返回 Ok(())
    async fn delete_knowledge_relation(&self, ctx: RequestContext, relation_id: &str)
    -> Result<()>;

    /// 删除节点的所有关系
    ///
    /// 当删除节点时调用，清理所有相关关系
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - node_id: 节点 ID
    /// # 返回
    /// - 成功返回 Ok(())
    async fn delete_all_relations_for_node(&self, ctx: RequestContext, node_id: &str)
    -> Result<()>;

    /// 查询指定类型的关系
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - source_id: 源节点 ID
    /// - relation_type: 关系类型**原文**（与 `knowledge_node_relation.relation_type` 逐字比对）
    /// # 返回
    /// - 关系列表
    async fn find_relations_by_type(
        &self,
        ctx: RequestContext,
        source_id: &str,
        relation_type: &str,
    ) -> Result<Vec<KnowledgeNodeRelationPo>>;

    // ========== 属性值（ABox：图谱域内通用，target_type 解释 target_id） ==========

    /// 版本化写入单条属性值
    ///
    /// 「修正 = 旧行降级 Superseded + 插入新行」两步在**同一事务**内完成：
    /// 顺序必须是先降级后插入，否则 `uq_knowledge_property_active`
    /// 部分唯一索引会撞车（同一槽位出现两条 status=1）。
    ///
    /// # 参数
    /// - property: 属性值 PO，`ordinal` 由调用方给出（单值恒 0，多值递增）
    async fn upsert_property(
        &self,
        ctx: RequestContext,
        property: &KnowledgePropertyPo,
    ) -> Result<()>;

    /// 批量版本化写入（整个批次**一个事务**，不是每条一个）
    ///
    /// 对齐 `batch_save_knowledge_nodes` 的既有做法：批量是原子的，中途失败整批回滚，
    /// 不会出现「一半属性是新版、一半是旧版」的中间态。
    async fn batch_upsert_properties(
        &self,
        ctx: RequestContext,
        properties: &[KnowledgePropertyPo],
    ) -> Result<()>;

    /// 取一个载体的全部生效属性（只 `status = 1`，历史版本不返回）
    async fn list_active_properties(
        &self,
        ctx: RequestContext,
        target_type: PropertyTargetType,
        target_id: &str,
    ) -> Result<Vec<KnowledgePropertyPo>>;

    /// 批量取多个载体的生效属性（防 N+1；对齐 `list_relations_batch` 先例）
    ///
    /// # 返回
    /// - key 为 `(target_type, target_id)`；**没有任何属性的载体不出现在 map 里**
    ///   （调用方用 `get` + `unwrap_or_default`，不要假设键一定存在）
    async fn list_active_properties_batch(
        &self,
        ctx: RequestContext,
        targets: &[(PropertyTargetType, String)],
    ) -> Result<std::collections::HashMap<(String, String), Vec<KnowledgePropertyPo>>>;

    /// 批量取多个载体的属性**含历史版本**（`status != 2`：1 生效 + 0 被取代）
    ///
    /// 受控历史出口专用（`include_history = true`）。与
    /// [`Self::list_active_properties_batch`] 共用同一份 OR 链拼接实现，只差
    /// status 谓词：历史口径是 `"status" != 2` 而**不是**「完全不过滤」——
    /// 显式软删的行（`status = 2`）任何读路径都不得默认可见。
    async fn list_properties_batch_with_history(
        &self,
        ctx: RequestContext,
        targets: &[(PropertyTargetType, String)],
    ) -> Result<std::collections::HashMap<(String, String), Vec<KnowledgePropertyPo>>>;

    /// 下线某载体的某属性（全部槽位一起降级 Superseded）
    ///
    /// # 返回
    /// - 被降级的行数
    async fn supersede_properties(
        &self,
        ctx: RequestContext,
        target_type: PropertyTargetType,
        target_id: &str,
        term_key: &str,
    ) -> Result<u64>;

    /// 按属性值反查挂载了它的载体（「查所有 model=xxx 的 agent 节点」入口）
    ///
    /// 值列由 `filter.value` 的变体决定（数值查 `value_num`、文本/日期/枚举查
    /// `value_text`、引用查 `value_ref`），调用方不感知列映射。
    ///
    /// ⚠️ 运算符与值类型不匹配时（如文本用 `Gt`）返回**空结果**而不是报错：
    /// 这条链路的调用方是搜索过滤，静默空集比抛错更符合「过滤无匹配」语义。
    async fn query_properties_by_value(
        &self,
        ctx: RequestContext,
        filter: &PropertyFilter,
    ) -> Result<Vec<KnowledgePropertyPo>>;

    // ========== 本体词频聚合（漂移看板读路径的 SQL 之家，聚合不 JOIN 本体表） ==========

    /// 关系词频聚合：按 **归一化 relation_type**（`LOWER(TRIM(col))`）GROUP BY 计数
    ///
    /// 只统计**生效边**（`status = 1`）：Superseded 是"被替换的旧结论"，计入词频
    /// 会让看板被历史版本污染。是否漂移由上层用内存词表判定，SQL 只负责计数。
    ///
    /// # 返回
    /// - 词频行列表，按 `count` 降序、`term` 升序（Top N 直接取前缀）
    /// - `term` 是归一化后的原文（与 `common::ontology::normalize` 同口径——
    ///   大小写/首尾空白变体在聚合侧合并为一词）
    /// - `agent_count` 按源节点归属去重（关系表无 agent 列，LEFT JOIN 源节点取
    ///   `agent_id`，孤儿边计 0）
    ///
    /// # 参数
    /// - agent_id: 可选 Agent 过滤（None / 空串 = 全组织），同口径取**源节点归属**
    async fn word_freq_relations(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
    ) -> Result<Vec<TermFrequencyRow>>;

    /// 节点类词频聚合：按 **归一化 node_type**（`LOWER(TRIM(col))`）GROUP BY 计数
    ///
    /// 排除已遗忘节点（`status != 0`），与 `query_knowledge_nodes` 的默认过滤同口径。
    /// `node_type` 是开放字段，词表外的类型值（漂移主体）同样参与计数。
    ///
    /// # 返回
    /// - 词频行列表，按 `count` 降序、`term` 升序
    /// - `term` 归一化口径同上；`agent_count` 按节点自带 `agent_id` 去重
    ///
    /// # 参数
    /// - agent_id: 可选 Agent 过滤（None / 空串 = 全组织）
    async fn word_freq_nodes(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
    ) -> Result<Vec<TermFrequencyRow>>;

    /// 属性值域聚合：生效属性值按 `(term_key, node_type)` 分组计数
    ///
    /// 只统计**挂在存活节点上的生效值**（strict 口径）：`p.target_type = 'node'`
    /// （边属性不在本维度）、`p.status = 1`（被取代的历史值不计）、
    /// `n.status = 1`（已遗忘节点上的悬挂值不计）。是否域外由上层用词表判定，
    /// SQL 只负责计数。
    ///
    /// # 返回
    /// - 聚合行列表，按 `count` 降序、`term_key` / `node_type` 升序
    async fn property_domain_freq(&self, ctx: RequestContext)
    -> Result<Vec<PropertyDomainFreqRow>>;

    /// 属性取值分布聚合：生效属性值按 `(term_key, node_type, 取值)` 分组计数
    ///
    /// 与 [`Self::property_domain_freq`] 同一 strict 口径（`p.target_type = 'node'`
    /// + `p.status = 1` + `n.status = 1`），区别是本方法在组合内**再按取值分组**，
    /// 供上层算众数占比（属性有效性）。
    ///
    /// 值载体统一序列化成文本后再分组（`value_text` 原文 / `value_num` 整数化去尾零 /
    /// `value_bool` → `true`/`false` / `value_ref` 原文 / 全 NULL → 空串），
    /// 避免同一语义值因落在不同列被拆成多组。注意 `knowledge_property` **无
    /// `value_date` 列**——date 型落 `value_text`，无需额外分支。
    ///
    /// # 参数
    /// - term_key: 可选属性过滤（None / 空串 = 不过滤；入口经 `normalize` 归一）
    /// - node_type: 可选实体类过滤（同上）
    ///
    /// # 返回
    /// - 聚合行列表，按 `term_key` / `node_type` / `count` 降序 / `value_text` 升序
    async fn property_value_freq(
        &self,
        ctx: RequestContext,
        term_key: Option<String>,
        node_type: Option<String>,
    ) -> Result<Vec<PropertyValueFreqRow>>;

    /// 关系明细下钻：按关系词**归一化**匹配生效边（`LOWER(TRIM(relation_type)) = LOWER(TRIM(?))`）
    ///
    /// 看板 Top N 点击后的明细视图：最近创建优先，返回分页结果（含 total，
    /// 供前端分页控件展示）。归一化匹配与词频聚合侧同口径——词表命中的归一化词
    /// 能下钻到所有大小写/空白变体。返回瘦投影行（DAO 层投影，DAL 层转
    /// `common::api` DTO），`agent_id` 取源节点归属。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - raw_term: 词表命中词（与 `LOWER(TRIM(relation_type))` 比对）
    /// - agent_id: 可选 Agent 过滤（None / 空串 = 不过滤，即全局视图）
    /// - pagination: 分页参数（limit 为 None 时不限条数）
    async fn detail_relations_by_term(
        &self,
        ctx: RequestContext,
        raw_term: &str,
        agent_id: Option<String>,
        pagination: PaginationParams,
    ) -> Result<PagedResult<DriftRelationDetailRow>>;

    /// 节点明细下钻：按节点类**归一化**匹配存活节点（`LOWER(TRIM(node_type)) = LOWER(TRIM(?))`）
    ///
    /// 与 `list_knowledge_nodes_by_agent` 的 `MemoryType::parse` 校验刻意不同：
    /// `node_type` 是开放字段，词表外的类型值必须能查出来（否则看板只能看到
    /// 漂移词名却下钻不到任何明细）。排除已遗忘节点（`status != 0`）。
    /// 返回瘦投影行（同上，DAL 层转 DTO）。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - raw_term: 词表命中词（与 `LOWER(TRIM(node_type))` 比对）
    /// - agent_id: 可选 Agent 过滤（None / 空串 = 不过滤，即全局视图）
    /// - pagination: 分页参数（limit 为 None 时不限条数）
    async fn detail_nodes_by_term(
        &self,
        ctx: RequestContext,
        raw_term: &str,
        agent_id: Option<String>,
        pagination: PaginationParams,
    ) -> Result<PagedResult<DriftClassDetailRow>>;

    /// 按归一化 node_type 批量置位 `is_published`（certify 软门禁写入路径）
    ///
    /// MemoryDao 不携带本体概念——调用方（OntologyDal.certify）先用词表校验
    /// 并归一化，再调用本方法做纯数据置位。幂等：已置位的行不重复计数。
    ///
    /// # 参数
    /// - ctx: 请求上下文
    /// - node_type_normalized: 归一化后的节点类（写入侧已在 DAO 单点归一，此处裸列比对）
    ///
    /// # 返回
    /// - 本次实际置位的行数（幂等重复调用返回 0）
    async fn publish_nodes_by_type(
        &self,
        ctx: RequestContext,
        node_type_normalized: &str,
    ) -> Result<u64>;
}

// ==================== MemoryVectorDao Trait ====================

pub use vector::*;

/// ✅ Memory Vector DAO trait - 仅负责记忆向量索引的 CRUD，与基础记忆数据完全解耦
#[async_trait::async_trait]
pub trait MemoryVectorDao: Send + Sync {
    /// 索引短期记忆向量（summary 字段）
    async fn upsert_short_term_vector(
        &self,
        ctx: RequestContext,
        memory_id: &str,
        vector_params: &VectorIndexParams,
    ) -> Result<()>;

    /// 索引长期知识节点向量（node_description + summary 拼接）
    async fn upsert_knowledge_node_vector(
        &self,
        ctx: RequestContext,
        knowledge_id: &str,
        vector_params: &VectorIndexParams,
    ) -> Result<()>;

    /// 语义搜索短期记忆，返回完整的向量行数据 + 相似度距离（业务过滤在 DAO 内转译为向量谓词下推）
    async fn search_short_term_vector(
        &self,
        ctx: RequestContext,
        query_vector: &[f32],
        top_k: i32,
        filters: &MemoryQuery,
    ) -> Result<Vec<VectorSearchHit>>;

    /// 语义搜索长期知识节点，返回完整的向量行数据 + 相似度距离（业务过滤在 DAO 内转译为向量谓词下推）
    async fn search_knowledge_node_vector(
        &self,
        ctx: RequestContext,
        query_vector: &[f32],
        top_k: i32,
        filters: &MemoryQuery,
    ) -> Result<Vec<VectorSearchHit>>;

    /// 获取指定短期记忆的完整向量行数据（包含元信息）
    async fn get_short_term_vector_row(
        &self,
        ctx: RequestContext,
        memory_id: &str,
    ) -> Result<Option<crate::models::vector::VectorRow>>;

    /// 获取指定知识节点的完整向量行数据（包含元信息）
    async fn get_knowledge_node_vector_row(
        &self,
        ctx: RequestContext,
        knowledge_id: &str,
    ) -> Result<Option<crate::models::vector::VectorRow>>;

    /// 删除短期记忆的向量索引
    async fn delete_short_term_vector(&self, ctx: RequestContext, memory_id: &str) -> Result<()>;

    /// 删除知识节点的向量索引
    async fn delete_knowledge_node_vector(
        &self,
        ctx: RequestContext,
        knowledge_id: &str,
    ) -> Result<()>;

    /// 清空所有记忆向量索引
    async fn clear_collection(&self, ctx: RequestContext) -> Result<()>;
}

// ==================== SQLite 实现 ====================

pub mod sqlite;
pub mod vector;

// 子模块构造函数别名（用于 DAL 层组合）
pub use sqlite::{dao as base_dao, init as init_base, new as new_memory_dao};
pub use vector::{dao as vector_dao, init as init_vector, new as new_memory_vector_dao};

/// 统一初始化所有 Memory DAO 单例
pub fn init() {
    init_base();
    init_vector();
}

// ========== 向后兼容：旧代码继续使用 `memory::new()` / `memory::dao()` ==========
pub fn new() -> std::sync::Arc<dyn MemoryDao> {
    new_memory_dao()
}

pub fn dao() -> std::sync::Arc<dyn MemoryDao> {
    base_dao()
}

#[cfg(test)]
mod vector_test;
