//! Runtime Domain 模块
//!
//! 【定位】运行时执行层 - 只负责动态执行逻辑，不负责任何静态配置管理
//!
//! 包含子模块：
//! - memory: 运行时记忆管理（读取历史、写入思考 Trace）
//! - awakening: Agent 唤醒主流程
//! - cancel: 取消思考编排（Domain 单点：存在性校验 + 投递 cancel_flag 信号）
//! - tool_execution: 工具实际执行（单次/批量）
//! - context_assembly: Prompt 上下文组装（纯函数，无 async）

use async_trait::async_trait;
use std::fmt::Debug;
use std::sync::Arc;

use crate::models::agent::Agent;
use crate::models::cortex_types::ChatMessage;
use crate::models::memory::{
    KnowledgePropertyPo, Memory, MemoryCreateParams, MemoryTrace, MemoryTracePosition,
};
use crate::models::message::Message;
use crate::models::prompt_builder::PromptBuilder;
use crate::pkg::request_context::RequestContext;
use crate::pkg::tool_tracing::logger::ToolCallLogger;
use crate::service::dal::agent::{A2aAgentDal, AgentDal, CodexAgentDal};
use crate::service::dal::brain::BrainDal;
use crate::service::dal::lark::LarkCredentialDal;
use crate::service::dal::mcp_tool::McpToolDal;
use crate::service::dal::memory::{MemoryDal, TraversalStrategy};
use crate::service::dal::ontology::OntologyDal;
use crate::service::dal::tool::ToolDal;
use crate::service::dal::user::UserDal;
use crate::service::dao::memory::{MemoryQuery, MemorySearch};
use common::enums::AgentRuntimeMode;
use common::enums::AgentRuntimeState;
use common::enums::ontology::PropertyTargetType;
use common::error::Result;
use common::ontology_property::{PropertyEntry, PropertyFilter, PropertySaveReport};

// ==================== traits 定义 ===================

/// 单个 Agent 运行时状态快照
///
/// 解构顺序：(state, mode, current_message_id, task_id, project_id, state_started_at, think_snapshot)
/// 抽成别名仅为满足 clippy type_complexity，字段语义见 `AgentRuntimeInfo`。
pub type RuntimeStatusSnapshot = (
    AgentRuntimeState,
    AgentRuntimeMode,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    Option<crate::pkg::agent_runtime_state::ThinkRuntimeSnapshot>,
);

/// Runtime Domain 总 trait
///
/// 聚合运行时领域所有子功能 trait
#[async_trait]
pub trait RuntimeDomain: Send + Sync + Debug {
    /// 记忆管理能力
    fn memory(&self) -> &dyn RuntimeMemory;
    /// 唤醒能力
    fn awakening(&self) -> &dyn RuntimeAwakening;
    /// 工具执行能力
    fn tool_execution(&self) -> &dyn RuntimeToolExecution;

    /// 查询 Agent 运行时状态
    fn agent_runtime_state(&self, agent_id: &str) -> AgentRuntimeState;

    /// Agent 是否处于不可用状态（忙碌或休息）
    fn is_agent_unavailable(&self, agent_id: &str) -> bool;

    /// 取消 Agent 思考（Domain 单点：存在性校验 + 信号投递）
    ///
    /// 返回 `Cancelled` 表示取消信号已投递（在**当前轮次边界**生效，不抢占进行中的
    /// LLM 调用）；`NotThinking` 表示目标存在但当前未在思考（幂等 no-op，**不是错误**）；
    /// 目标 Agent 不存在时返回 `NotFound`。
    ///
    /// ⚠️ 校验必须在这一层做，而不是散在 handler / 工具适配层：REST 入口与神经工具
    /// `cancel_thinking` 共用同一个实现，判据只写一遍。
    async fn cancel_thinking(&self, ctx: RequestContext, agent_id: &str) -> Result<CancelOutcome>;

    /// 进入反射模式（翻正交状态位 + 确保会话启动；不抢占 Busy）
    ///
    /// 幂等：已是 Reflex 且未显式换任务时返回 `Unchanged(Reflex)`；目标不存在返回 `NotFound`。
    ///
    /// `project_id`/`task_id` 可选：成对传入时未在 Reflex 则复用该任务上下文（不新建
    /// 宿主任务）；**已在 Reflex 且目标不同时返回 `SwitchRequired`，不做任何重绑**——
    /// 切换流程是「先退出旧会话、再带上下文重进」，静默重绑会丢旧会话的关键帧与产物快照。
    /// 不传时保持原语义（首次新建、重复进入幂等不重绑）。
    async fn enter_reflex(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        project_id: Option<&str>,
        task_id: Option<&str>,
        task_title: Option<&str>,
    ) -> Result<mode::RuntimeModeOutcome>;

    /// 退出反射模式（只清状态位，不取消正在跑的慢通道思考）
    async fn exit_reflex(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<mode::RuntimeModeOutcome>;

    /// 为一次语音通话在 Reflex 项目下开一个新任务（通话宿主），返回其 project/task。
    ///
    /// ⚠️ **只建任务、不翻状态位**：把任务绑进反射会话由调用方紧接着调
    /// [`RuntimeDomain::enter_reflex`] 完成 —— 那是「已在别的会话 → SwitchRequired」
    /// 的唯一判据点。两件事不能塞进同一个方法：否则撞冲突时任务已经建出来了，
    /// 调用方没有任何机会补偿。
    async fn start_voice_call(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        title: &str,
    ) -> Result<crate::pkg::reflex::ReflexContext>;

    /// 重新编译发布反射产物（工作区暂存 → 任务产物 → 刷新宿主快照）。
    ///
    /// 旁路思考中修复技能 `game.protocol.json` 后调用：重算 `protocol.json` 并落
    /// 任务产物，保证下一步可用的操作集合与执行注册表一致。发布失败只告警，
    /// 不阻断技能写入链路。
    async fn republish_reflex_artifacts(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        project_id: &str,
        task_id: &str,
    );

    /// 查询 Agent 运行时状态 + 思考运行时快照
    ///
    /// 返回 (state, current_message_id, task_id, project_id, state_started_at, think_runtime_snapshot)
    fn get_runtime_status(&self, agent_id: &str) -> RuntimeStatusSnapshot;

    /// 查询运行中 Agent 列表（带过滤参数）
    fn list_runtime_agents(
        &self,
        state_filter: Option<&str>,
        task_id_filter: Option<&str>,
        project_id_filter: Option<&str>,
    ) -> Vec<(String, crate::pkg::agent_runtime_state::AgentRuntimeInfo)>;

    /// 分页查询轮级思考轨迹（Agent 维度可观测性）
    ///
    /// `agent_id` 缺省时跨 Agent 聚合（对话页多 Agent 列表）；作用域收窄在
    /// Domain 层统一完成，REST 与神经工具共用（见 `think_trace_query`）。
    async fn query_think_traces(
        &self,
        ctx: RequestContext,
        query: think_trace::ThinkTraceQuery,
    ) -> Result<common::api::PagedResult<think_trace::ThinkTraceEntry>>;

    /// 分页查询记忆轨迹（原始思考闭环的 input/output）
    ///
    /// 记忆轨迹不带鉴权信息，作用域收窄同样在 Domain 层统一完成
    /// （见 `memory_trace_query`）：Agent / System 必须由上下文提供 agent 或 task
    /// 作用域，普通成员必须显式指定其一。
    async fn query_memory_traces(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::memory::MemoryTraceQuery,
    ) -> Result<common::api::PagedResult<MemoryTrace>>;

    /// 按 trace ID 读取单条记忆轨迹详情（完整 input/output）
    async fn get_memory_trace(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        trace_id: &str,
    ) -> Result<Option<MemoryTrace>>;
}

/// 记忆管理 trait
///
/// 定义记忆读取、思考 Trace 写入等接口
#[async_trait]
pub trait RuntimeMemory: Send + Sync {
    // === 内部使用方法（保持不变） ===

    /// 读取最近短期记忆（返回**时间正序**：旧 → 新）
    ///
    /// 供 Prompt 的【历史对话】装配使用：正序渲染让新增记忆落在尾部追加，
    /// 窗口未满时可保住整块前缀缓存（倒序会把新记忆插到最前面，整块失配）。
    async fn get_recent_context(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<Memory>>;

    /// 写入思考 Trace
    ///
    /// 直接接收 MemoryTrace 结构体，内部可做统一信息补充
    async fn write_thinking_trace(&self, ctx: RequestContext, trace: MemoryTrace)
    -> Result<Memory>;

    // === 公开方法（供 Handler/神经工具调用） ===

    /// 混合搜索记忆（关键词 + 向量语义）
    async fn search(&self, ctx: RequestContext, search: MemorySearch) -> Result<Vec<Memory>>;

    /// 通用关系型查询
    async fn query(&self, ctx: RequestContext, query: MemoryQuery) -> Result<Vec<Memory>>;

    /// 按 trace ID 集合批量解析落盘物理位置（`date_path` + `line_number`）
    ///
    /// 服务于「知识节点 → 短期记忆 → trace → 原始记录」引用链：
    /// `KnowledgeReferencePo` 有了物理坐标才能回读当时的原始记录。
    /// 未命中的 trace_id 缺席于结果（不报错）。
    async fn resolve_trace_positions(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        trace_ids: &[String],
    ) -> Result<std::collections::HashMap<String, MemoryTracePosition>>;

    /// 批量把短期记忆标记为「已沉淀」（`Active` → `Settled`）
    ///
    /// 沉淀流程的状态闭环由框架负责，不依赖 LLM 自觉调用 `update_memory`
    /// （沉淀 prompt 已明确告知 Agent 无需改状态）。
    /// 只翻转当前仍为 Active 的记录，Agent 已处理过的不覆盖。
    ///
    /// # 返回
    /// 实际被置为 Settled 的条数
    async fn mark_short_term_settled(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        memory_ids: &[String],
    ) -> Result<usize>;

    /// 推荐知识图谱起点节点（主题 / Agent 相关优先，度数兜底）
    async fn recommend_seed_nodes(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
        topic: Option<String>,
        limit: usize,
    ) -> Result<crate::models::memory::SeedNodeRecommendationResult>;

    /// 获取知识图谱全量数据（全局点线视图：R1 仅知识节点+关系边 / R2 双端活跃 / R4 度数仅计生效边）
    async fn get_knowledge_graph(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
    ) -> Result<crate::models::memory::KnowledgeGraphData>;

    /// 创建记忆
    async fn create(&self, ctx: RequestContext, params: MemoryCreateParams) -> Result<Vec<Memory>>;

    /// 更新记忆
    async fn update(&self, ctx: RequestContext, memory: Memory) -> Result<Memory>;

    /// 删除记忆
    async fn delete(&self, ctx: RequestContext, memory: Memory) -> Result<()>;

    /// 知识图谱遍历
    ///
    /// 蜂巢语义：知识与关系是全体 Agent 共享资产，遍历不施加归属门槛；
    /// 种子节点（调用方点名的中心节点）**恒出现在结果里**。
    ///
    /// # 参数 `include_retired`
    /// 退役节点（status=0）的受控出口：`false`（默认）沿用既有行为（排除退役），
    /// `true` 时放开状态谓词，让上层能观测到退役节点。唤醒链路固定传 `false`
    /// （检索是增强而非决定条件，不引入行为变更）。
    async fn traverse_graph(
        &self,
        ctx: RequestContext,
        seed_node_ids: &[String],
        max_depth: i32,
        max_breadth: i32,
        strategy: TraversalStrategy,
        include_retired: bool,
    ) -> Result<Vec<Memory>>;

    // ========== 实体属性（ABox 图谱域通用挂载） ==========

    /// ✍️ 写入一个载体的属性（本体门闩在 DAL，本层只做编排）
    ///
    /// ⚠️ `Ok(report)` **不代表全部写入成功**：被拒条目在 `report.issues` 里。
    /// 调用方（工具 / Handler）负责把 issues 翻成模型可见的反馈——
    /// 属性写错若静默吞掉，模型会以为写成功了，下次不再补。
    async fn save_entity_properties(
        &self,
        ctx: RequestContext,
        target_type: PropertyTargetType,
        target_id: &str,
        entries: Vec<PropertyEntry>,
    ) -> Result<PropertySaveReport>;

    /// 📖 取一个载体的全部生效属性
    async fn list_entity_properties(
        &self,
        ctx: RequestContext,
        target_type: PropertyTargetType,
        target_id: &str,
    ) -> Result<Vec<KnowledgePropertyPo>>;

    /// 📖 批量取多个载体的生效属性（防 N+1；结果回显一趟查完）
    ///
    /// # 返回
    /// - key 为 `(target_type.as_str(), target_id)`；**没有任何属性的载体不出现在 map 里**
    async fn list_entity_properties_batch(
        &self,
        ctx: RequestContext,
        targets: &[(PropertyTargetType, String)],
    ) -> Result<std::collections::HashMap<(String, String), Vec<KnowledgePropertyPo>>>;

    /// 📖 批量取多个载体的属性含历史版本（`status != 2`，受控历史出口）
    ///
    /// # 返回
    /// - key 为 `(target_type.as_str(), target_id)`
    /// - 含 `status = 0` 被取代的历史行（由 `KnowledgePropertyItem.is_current`
    ///   区分），`status = 2` 显式软删的行永不返回
    async fn list_entity_properties_batch_with_history(
        &self,
        ctx: RequestContext,
        targets: &[(PropertyTargetType, String)],
    ) -> Result<std::collections::HashMap<(String, String), Vec<KnowledgePropertyPo>>>;

    /// 🔍 按属性条件精确召回载体 id（结构化过滤入口，与语义召回互补）
    async fn query_entities_by_properties(
        &self,
        ctx: RequestContext,
        filters: &[PropertyFilter],
    ) -> Result<Vec<String>>;
}

/// 唤醒能力 trait
///
/// 定义 Agent 唤醒相关的核心业务接口
#[async_trait]
pub trait RuntimeAwakening: Send + Sync {
    /// 装配 Agent 的 Brain（构造 Cortex + ModelProvider）。
    /// 工具不再在此层过滤——awaken/sleep_and_settle 各自按场景过滤 ToolDescriptor。
    ///
    /// 对于 Local agent：加载 tools，通过 BrainDal.wake_brain 构造带 Cortex 的 Brain
    /// 对于 External agent（Cli/Remote）：构造不带 Cortex 的虚拟 Brain
    ///
    /// 调用时机：consumer 处理消息前，如果 agent.brain 为 None 则调用此方法装配。
    /// 幂等：如果 agent.brain 已存在则直接返回。
    ///
    /// 返回 enriched ctx：wake_brain 内部查询 ModelProvider 后会补充
    /// `model_provider_id` / `model_name`，调用方应使用返回的 ctx 替换原 ctx，
    /// 保证后续 awaken/think 链路的 ctx 字段完整（避免监控日志缺 model_name）。
    async fn wake_agent_brain(
        &self,
        ctx: RequestContext,
        agent: &mut Agent,
    ) -> Result<RequestContext>;

    /// 唤醒 Agent 并执行一次思考
    ///
    /// 【分层原则】
    /// - 外部传入：Agent、Message、ThinkingOptions（由上层 Domain 加载好传入）
    /// - 内部获取：Memory、工具、技能（Runtime Domain 内部直接访问）
    ///
    /// 【流程】
    /// 1. 读取最近短期记忆
    /// 2. 收集关联的 Trace ID 列表
    /// 3. 拼装 Prompt（含 options 中的 project/task 上下文）
    /// 4. 记录输入 Trace
    /// 5. 调用模型推理
    /// 6. 记录输出 Trace
    /// 7. 返回结果
    async fn awaken(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &crate::service::domain::runtime::awakening::ThinkingOptions,
    ) -> Result<AwakeningResult>;

    /// 扫描全部未沉淀短期记忆，按上下文预算分批沉淀（与 awaken 对称）
    ///
    /// awaken 是醒来响应外部消息，本方法是沉睡整理内部记忆。
    /// 主体在 [`legacy_settle`](crate::service::domain::runtime::legacy_settle) 图编排里：
    /// `prepare`（取一批 + 装配 Prompt）→ `settle`（思考 + 写 Trace）→ 回环，
    /// 直到没有未沉淀记忆才进 `finalize`。
    ///
    /// # 参数
    /// - ctx: 请求上下文（需含 agent_id）
    /// - agent: 已加载的 Agent（含 tools + skills，Brain 已装配）
    /// - options: 沉睡场景选项（scene=Settle，决定工具/技能过滤）
    /// - settle_limit: 单批条数上限提示（默认 [`PENDING_MAX_ITEMS`]），
    ///   **实际批量由上下文预算决定**，不按条数切片
    ///
    /// # 返回
    /// 本次真正沉淀的条数（仅 `Final` 终态的批次才计入，并被标记为 Settled）
    ///
    /// 注意：本方法**只服务真正的睡觉**（定时任务/神经工具触发的知识图谱沉淀）。
    /// 主循环上下文压缩请走 `compact_context()`——它复用主循环上下文且不触碰
    /// Agent 运行时状态，与本方法的语义和成本模型都不同。
    ///
    /// [`PENDING_MAX_ITEMS`]: crate::service::domain::runtime::legacy_settle::pending::PENDING_MAX_ITEMS
    async fn settle_pending(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        options: &crate::service::domain::runtime::awakening::ThinkingOptions,
        settle_limit: usize,
    ) -> Result<usize>;

    /// 专用输入分析函数：跑一轮 IntentAnalyze 小循环，
    /// 产出结构化意图理解结果，**不执行任何业务动作**
    ///
    /// 典型调用方：awaken 的前置阶段（两阶段唤醒流程）
    /// 也可复用在：外部消息入站、澄清追问、Agent 间协作消息路由前的理解等
    async fn analyze_input_intent(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &crate::service::domain::runtime::awakening::ThinkingOptions,
    ) -> Result<crate::models::intent_analysis::IntentAnalysis>;
}

/// 工具执行 trait
///
/// 定义工具实际执行的接口
#[async_trait]
pub trait RuntimeToolExecution: Send + Sync {
    /// Execute one tool by standard Tool ID.
    ///
    /// Runtime Domain owns protocol routing:
    /// - MCP tools go through `McpToolDal`;
    /// - Builtin/HTTP tools go through generic `ToolDal`.
    async fn call_tool_by_id(
        &self,
        ctx: RequestContext,
        tool_id: String,
        args: serde_json::Value,
    ) -> std::result::Result<crate::models::tool::ToolExecutionResult, common::error::Error>;

    /// Execute one tool by its globally unique name.
    ///
    /// 与 `call_tool_by_id` 共用后续编排（凭据注入 / 协议路由 / 轻量档打点），
    /// 只在取工具实例时按 name 解析。产物 / IDL 里写稳定 name 即可，无需回填运行时 id。
    async fn call_tool_by_name(
        &self,
        ctx: RequestContext,
        tool_name: String,
        args: serde_json::Value,
    ) -> std::result::Result<crate::models::tool::ToolExecutionResult, common::error::Error>;

    /// Execute one already-loaded tool.
    ///
    /// Callers that already have a `Tool` should use this method to avoid a
    /// second Tool lookup. Protocol routing is still owned by Runtime Domain.
    async fn call_tool(
        &self,
        ctx: RequestContext,
        tool: &crate::models::tool::Tool,
        args: serde_json::Value,
    ) -> std::result::Result<crate::models::tool::ToolExecutionResult, common::error::Error>;

    /// Dispatch a Manual tool call from the think loop (D26 unified entry).
    ///
    /// Special-tool forwarding: parse `dispatch_mode` to pick the forwarder
    /// (`request_tool_call` sync / `send_tool_call_message` async), create the
    /// forwarder instance via registry, wrap tool_id/tool_name/params/
    /// project_id/task_id args, call it, then return a placeholder trace ref.
    /// The forwarder itself needs no credentials; real execution flows back
    /// through the request_tool_call handler → `call_manual_tool_for_agent`
    /// → `call_tool` where credentials are orchestrated (D26).
    async fn dispatch_manual_tool(
        &self,
        ctx: RequestContext,
        tool: &crate::models::tool::Tool,
        args: serde_json::Value,
    ) -> std::result::Result<crate::models::tool::ToolExecutionResult, common::error::Error>;

    /// Execute a message-mode Manual tool call for one Agent.
    ///
    /// This entry point owns runtime authorization for `ToolCallRequest`:
    /// the tool must be bound to the Agent and must use `ControlMode::Manual`.
    async fn call_manual_tool_for_agent(
        &self,
        ctx: RequestContext,
        agent_id: String,
        tool_id: String,
        args: serde_json::Value,
    ) -> std::result::Result<crate::models::tool::ToolExecutionResult, common::error::Error>;

    /// Query tool call trace entries with access scope enforced by Runtime Domain.
    ///
    /// 返回分页结果：`items` 为当前页，`total` 为命中过滤条件的总条数。
    async fn query_tool_call_entries(
        &self,
        ctx: RequestContext,
        query: crate::pkg::tool_tracing::logger::ToolCallQuery,
    ) -> Result<common::api::PagedResult<crate::pkg::tool_tracing::entry::ToolCallEntry>>;

    /// Get one tool call trace entry by call ID with access scope enforced by Runtime Domain.
    async fn get_tool_call_entry_by_id(
        &self,
        ctx: RequestContext,
        query: crate::pkg::tool_tracing::logger::ToolCallQuery,
    ) -> Result<Option<crate::pkg::tool_tracing::entry::ToolCallEntry>>;

    /// 探测工具运行时就绪状态（数据驱动派生，D28）：
    /// - CLI 型（po.config.command）→ 二进制可寻址判定（NotReady 附安装引导）；
    /// - key 型（credential_requirements 非空）→ 凭据解析命中判定（按当前查看者）；
    /// - 两者皆无 → Ready。
    ///
    /// 带 TTL 缓存（key 型按 tool|user、CLI 型按 tool），列表高频调用无重复开销。
    async fn tool_readiness(
        &self,
        ctx: &RequestContext,
        tool: &crate::models::tool::Tool,
    ) -> common::api::RuntimeReady;
}

/// 记忆上下文 trait
///
/// 在基础记忆读写之上，补齐生命周期内部使用的历史 / 索引 / 沉淀参考查询
/// 与轮次原文记账。继承 `RuntimeMemory`，复用其搜索、图谱、Trace 写入能力。
#[async_trait]
pub(crate) trait RuntimeMemoryContext: RuntimeMemory {
    /// 基础记忆能力句柄（供需要 `&dyn RuntimeMemory` 的 helper 透传）
    fn memory(&self) -> &dyn RuntimeMemory;

    /// 压缩后下一轮补充的「更早记忆」摘要
    async fn query_past_memories(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        exclude_id: Option<&str>,
    ) -> Vec<String>;

    /// 沉淀 Prompt 的「近期已沉淀记忆」参考
    async fn query_settled_reference(&self, ctx: RequestContext, agent_id: &str) -> Vec<String>;

    /// 正常唤醒按当前消息 + 前序消息语义召回的短期记忆摘要
    async fn recall_message_memories(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        message: &crate::models::message::Message,
        prior: &[String],
        top_k: usize,
    ) -> Vec<String>;

    /// 简单轮次原文记账（返回写入的记忆 id）
    async fn persist_turn_memory(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        user_message: &str,
        reply: &str,
        trace_id: &str,
        hard_cap: Option<usize>,
    ) -> Option<String>;
}

/// Prompt 装配 trait
///
/// 按 Agent 类型选择 Local / Cli / Remote 的 PromptBuilder。
pub(crate) trait RuntimePrompt: Send + Sync {
    fn prompt_builder(&self, agent: &Agent) -> Box<dyn PromptBuilder>;
}

/// 轮级思考循环 trait
///
/// 只暴露「跑一次思考循环」这一能力；轮级图与工具执行封装在实现内部。
#[async_trait]
pub(crate) trait RuntimeThink: Send + Sync {
    async fn run_think_loop(
        &self,
        params: types::ThinkLoopParams<'_>,
    ) -> Result<types::ThinkLoopResult>;
}

/// 上下文压缩 trait
#[async_trait]
pub(crate) trait RuntimeCompaction: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn compact_context(
        &self,
        ctx: RequestContext,
        work_messages: &[ChatMessage],
        agent: &Agent,
        parent_trace_id: &str,
        trace_ids: &[String],
        mode: compaction::CompactMode,
        strength_slot: &crate::service::domain::runtime::thinking_strength::StrengthSlot,
    ) -> Result<compaction::CompactOutcome>;
}

/// 意图分析 trait
#[async_trait]
pub(crate) trait RuntimeIntent: Send + Sync {
    async fn analyze_input_intent_inner(
        &self,
        ctx: RequestContext,
        agent: &Agent,
        message: &Message,
        options: &types::ThinkingOptions,
        trace_id: &str,
        extra: intent_analyze::IntentPhaseInput<'_>,
    ) -> Result<types::IntentAnalysis>;
}

/// 中止收尾 trait
#[async_trait]
pub(crate) trait RuntimeAbort: Send + Sync {
    async fn finalize_abort(
        &self,
        params: abort_summary::AbortFinalizeParams<'_>,
    ) -> abort_summary::AbortOutcome;
}

impl RuntimePrompt for RuntimeDomainImpl {
    fn prompt_builder(&self, agent: &Agent) -> Box<dyn PromptBuilder> {
        RuntimeDomainImpl::prompt_builder(self, agent)
    }
}

// ==================== 子模块  ====================
// 注意：子模块必须在 trait 定义之后导入，这样子模块才能看到这些 trait

// abort_summary 需要 pub(crate)：其中的 ABORT_NOTICE_FIELD 由 consumer 侧读取
pub(crate) mod abort_summary;
pub mod awakening;
// busy_guard 需要 pub：消费侧（消息 / 沉淀消费者）在「自己抢占 Agent」后
// 必须挂一个 RAII 兜底释放，否则中途 ? 提早返回会把 Agent 永久留在 Busy/Resting
pub mod busy_guard;
// cancel 需要 pub：`CancelOutcome` 由 Adapter（`handlers/hr/agent/cancel_thinking.rs`）
// 映射为 `CancelThinkingResponse`，暴露方式与消息域 `RecallOutcome` 对齐
pub mod cancel;
// 思考图观测者：pkg 引擎 → AOP 事件的唯一桥接点（供三条 runner 复用）
pub(crate) mod focus_graph;
// ── run 级句柄家族：图前由调用方构造、图内写、图后读（所有权显式，非进程级表）──
//   `ThinkLoopProgress` / `WakeUsage` → `types.rs`（属入参契约，四个场景通用）
//   `InboxState`                      → `inbox.rs`（三挂点 + 独立设计文档）
//   `RoundCollected`                  → 下方 `collected.rs`（业务产出的品类挂载点）
// 分文件与否**不按「是不是同一族」**，按「是否需要独立契约 / 是否会持续长胖」；
// 四者都不提供按 run_id 索引的全局访问，读者一律由创建者显式转交。
// ⚠️ 同目录 `think_trace::TraceSink` **不属于**本族：它写穿落盘、图后不读回，
// 归属判据见 runtime_data_bus_design.md 的四格表。
pub(crate) mod collected;
// 小脑上下文组织器（笔④）：state 分块正文的唯一装配点，`pub(crate)` 供 legacy_awaken 侧接入
pub(crate) mod cerebellum_context;
pub(crate) mod chain_reply;
// token 估算/截断与份额表都是**跨层共用**的纯文本工具（DAL 的 prompt 组装、
// producer 的入站裁剪、本域的压缩分流都用同一份实现），已下沉：
// `pkg::tokens`（estimate_tokens / truncate_to_tokens）、`pkg::text_budget`（份额表）。
// 本模块只保留压缩流程本身（拆分点、分流策略），不再自持算法。
pub(crate) mod compaction;
mod graph_runtime;
mod inbox;
mod inbox_intent_shift;
mod inbox_relevance;
mod intent_analyze;
mod thinking_strength;
// `pub(crate)`：尚未接入调用方，先作为内部可用的**影子链路**存在；
// 影子对比通过后再决定是否抬为对外入口。
pub(crate) mod legacy_awaken;
// 沉淀链路与 awaken 共用同一套图引擎（`pkg::think_path`），单向依赖
pub(crate) mod legacy_settle;
// 思考生命周期协议：`AgentLifecycle` 钩子 + `TurnRunner` 模板，标准唤醒 / 反射旁路
// 作为默认实现接入。上层仍走各自入口，公开签名不变。
mod lifecycle;
mod memory;
mod memory_trace_query;
// 运行模式切换（正交状态位，不在这里装配常驻反射会话）
pub mod mode;
mod relevance_gate;
// 反射链路 bridge 适配薄壳（实现 pkg::reflex::bridge 由 init 注入 ReflexHost）
mod reflex_binding;
mod reflex_brain;
// 反射产物编译发布：工作区暂存 → 任务产物（权威源）
pub(crate) mod reflex_publish;
// 反射上下文装配器：旁路大脑 / 快决策小脑共用的「同上下文」取数口径
mod reflex_context_pack;
// Reflex 增量收件箱：以触发消息为锚点、按游标从 messages 表拉增量指导
mod reflex_decision;
mod reflex_inbox;
// 反射旁路大脑：Reflex 场景的一次唤醒（与 awakening/legacy_settle 平级的编排），
// 复用同一套思考底座，只换场景词与产物落盘。
mod reflex_guidance;
// 语音打断接线（V4）：内容面走消息、控制面走自建入口直连 cancel hook。
// ⚠️ 这一行是**新增模块声明**，不是对既有 runtime 逻辑的改动（W6 回报口径）。
// 取 `pub` 而非 `mod`：入站入口（控制帧解码 + 分发）由 Adapter 层持有调用，
// 与 `awakening` / `cancel` / `mode` 同为对外入口形态。
pub mod reflex_audio_bridge;
mod think_loop;
// think_loop 退出裁决的动态脚本实现（已切生产；旧 policy_set! 仅测试影子对照）
mod think_loop_policy_rules;
// 轮级环图：think → dispatch → evaluate，由 think_loop 驱动（单向依赖）
mod think_round;
// 思考轨迹的格式与落盘（写穿 `TraceSink` + 查询 + 合并）。归 runtime 而非 `pkg`：
// 轨迹 schema（run/round/cerebellum/close）是 Agent 运行时的领域模型，
// `pkg::jsonl` 只提供通用通道；`think_trace_query` 在本域内做查询作用域校验。
pub(crate) mod think_trace;
mod think_trace_query;
mod tool_call_query;
mod tool_execution;
mod types;

#[cfg(test)]
mod cancel_test;
#[cfg(test)]
mod cerebellum_log_tests;
#[cfg(test)]
#[path = "reflex_audio_bridge_tests.rs"]
mod reflex_audio_bridge_tests;
#[cfg(test)]
mod tool_execution_test;

// DefaultPromptBuilder 已迁移到 dal/agent.rs，由 AgentDal.prompt_builder() 提供
pub use crate::service::dal::agent::DefaultPromptBuilder;
pub use cancel::CancelOutcome;
pub use collected::RoundCollected;
pub use relevance_gate::{NoulOutcome, context_capacity, judge_relevance};
pub(crate) use tool_call_query::status_from_dto;
// 就绪判定缓存已下沉 `pkg::tool_registry::readiness_cache`：读方是本域（列表复用判定），
// 失效方是 finance 域（命令自愈写库后作废旧判定）。缓存是基础设施，
// 放在任一域都会形成域间调用，故两侧各自引用 pkg。

// ==================== 实现 ====================

/// Runtime Domain 实现
///
/// 聚合所有运行时子功能实现
/// ⚠️ `pub(crate)` 而非私有：`legacy_awaken` 编排要调用 `impl` 级方法
///（`run_think_loop` / `query_past_memories`），必须能指名具体类型。
/// 对外仍然只有 `RuntimeDomain` trait —— `domain()` 返回的是 trait object。
pub(crate) struct RuntimeDomainImpl {
    brain_dal: Arc<dyn BrainDal>,
    tool_dal: Arc<dyn ToolDal>,
    mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
    agent_dal: Arc<dyn AgentDal>,
    /// CLI 类型外部 Agent Dal（提供 CliPromptBuilder）
    codex_agent_dal: Arc<CodexAgentDal>,
    /// A2A 远程类型外部 Agent Dal（提供 RemotePromptBuilder）
    a2a_agent_dal: Arc<A2aAgentDal>,
    tool_call_logger: Arc<ToolCallLogger>,
    /// 用户 DAL（工具凭据编排取数：find_default_credential 生产路由，D17）
    user_dal: Arc<dyn UserDal + Send + Sync>,
    /// 飞书凭据面子 trait（LarkApp 生产路由：resolve_credentials_for_user）
    lark_credentials: Arc<dyn LarkCredentialDal + Send + Sync>,
    /// 记忆 DAL（记忆读写 / 索引窗口 / 骨架软门禁）
    memory_dal: Arc<dyn MemoryDal>,
    /// 本体 DAL（骨架软门禁加载类型约束）
    ontology_dal: Arc<dyn OntologyDal>,
}

impl std::fmt::Debug for RuntimeDomainImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeDomainImpl")
            .field("brain_dal", &"<BrainDal>")
            .field("tool_dal", &"<ToolDal>")
            .field("mcp_tool_dal", &"<McpToolDal>")
            .field("agent_dal", &"<AgentDal>")
            .field("codex_agent_dal", &"<CodexAgentDal>")
            .field("a2a_agent_dal", &"<A2aAgentDal>")
            .field("tool_call_logger", &"<ToolCallLogger>")
            .field("user_dal", &"<UserDal>")
            .field("lark_credentials", &"<LarkCredentialDal>")
            .field("memory_dal", &"<MemoryDal>")
            .field("ontology_dal", &"<OntologyDal>")
            .finish()
    }
}

impl Clone for RuntimeDomainImpl {
    fn clone(&self) -> Self {
        Self {
            brain_dal: self.brain_dal.clone(),
            tool_dal: self.tool_dal.clone(),
            mcp_tool_dal: self.mcp_tool_dal.clone(),
            agent_dal: self.agent_dal.clone(),
            codex_agent_dal: self.codex_agent_dal.clone(),
            a2a_agent_dal: self.a2a_agent_dal.clone(),
            tool_call_logger: self.tool_call_logger.clone(),
            user_dal: self.user_dal.clone(),
            lark_credentials: self.lark_credentials.clone(),
            memory_dal: self.memory_dal.clone(),
            ontology_dal: self.ontology_dal.clone(),
        }
    }
}

impl RuntimeDomainImpl {
    fn new(brain_dal: Arc<dyn BrainDal>) -> Self {
        let agent_dal = crate::service::dal::agent::dal();
        let codex_agent_dal = Arc::new(CodexAgentDal::new(agent_dal.clone()));
        let a2a_agent_dal = Arc::new(A2aAgentDal::new(agent_dal.clone()));
        Self {
            brain_dal,
            tool_dal: crate::service::dal::tool::dal(),
            mcp_tool_dal: crate::service::dal::mcp_tool::dal(),
            agent_dal,
            codex_agent_dal,
            a2a_agent_dal,
            tool_call_logger: Arc::new(ToolCallLogger::get().clone()),
            user_dal: crate::service::dal::user::dal(),
            lark_credentials: crate::service::dal::lark::dal(),
            memory_dal: crate::service::dal::memory::dal(),
            ontology_dal: crate::service::dal::ontology::dal(),
        }
    }

    /// 创建带显式 Tool DAL 依赖的 Domain 实例。
    ///
    /// 仅用于测试 Runtime 协议路由，避免依赖全局单例与真实外部 runtime。
    #[cfg(test)]
    fn new_with_tool_dals(
        brain_dal: Arc<dyn BrainDal>,
        tool_dal: Arc<dyn ToolDal>,
        mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
        agent_dal: Arc<dyn AgentDal>,
        user_dal: Arc<dyn UserDal + Send + Sync>,
        lark_credentials: Arc<dyn LarkCredentialDal + Send + Sync>,
    ) -> Self {
        let codex_agent_dal = Arc::new(CodexAgentDal::new(agent_dal.clone()));
        let a2a_agent_dal = Arc::new(A2aAgentDal::new(agent_dal.clone()));
        Self {
            brain_dal,
            tool_dal,
            mcp_tool_dal,
            agent_dal,
            codex_agent_dal,
            a2a_agent_dal,
            tool_call_logger: Arc::new(ToolCallLogger::get().clone()),
            user_dal,
            lark_credentials,
            memory_dal: crate::service::dal::memory::dal(),
            ontology_dal: crate::service::dal::ontology::dal(),
        }
    }

    /// 创建带显式所有依赖的 Domain 实例（测试用）。
    fn new_with_all(
        brain_dal: Arc<dyn BrainDal>,
        tool_dal: Arc<dyn ToolDal>,
        mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
        agent_dal: Arc<dyn AgentDal>,
        tool_call_logger: Arc<ToolCallLogger>,
        user_dal: Arc<dyn UserDal + Send + Sync>,
        lark_credentials: Arc<dyn LarkCredentialDal + Send + Sync>,
    ) -> Self {
        let codex_agent_dal = Arc::new(CodexAgentDal::new(agent_dal.clone()));
        let a2a_agent_dal = Arc::new(A2aAgentDal::new(agent_dal.clone()));
        Self {
            brain_dal,
            tool_dal,
            mcp_tool_dal,
            agent_dal,
            codex_agent_dal,
            a2a_agent_dal,
            tool_call_logger,
            user_dal,
            lark_credentials,
            memory_dal: crate::service::dal::memory::dal(),
            ontology_dal: crate::service::dal::ontology::dal(),
        }
    }

    /// 获取 Brain DAL 引用
    fn brain_dal(&self) -> &dyn BrainDal {
        &*self.brain_dal
    }

    /// 获取 Brain DAL 的共享句柄
    ///
    /// 生命周期 / 思考循环在装配期把数据源显式注入到图与轮级循环，
    /// 图内节点因此不必再取 `brain::dal()` 全局单例。
    pub(crate) fn brain_dal_handle(&self) -> Arc<dyn BrainDal> {
        Arc::clone(&self.brain_dal)
    }

    /// 根据 agent.kind 返回对应的 PromptBuilder
    ///
    /// 工厂方法：awakening 组装 prompt 时调用此方法获取 builder。
    /// 三种 Agent 类型都通过各自 Dal 的 prompt_builder() 方法获取，保持对齐：
    /// Local → AgentDal.prompt_builder() → DefaultPromptBuilder
    /// Cli   → CodexAgentDal.prompt_builder() → CliPromptBuilder（未来实现）
    /// Remote → A2aAgentDal.prompt_builder() → RemotePromptBuilder（未来实现）
    fn prompt_builder(
        &self,
        agent: &Agent,
    ) -> Box<dyn crate::models::prompt_builder::PromptBuilder> {
        use common::enums::AgentKind;
        let mut builder: Box<dyn crate::models::prompt_builder::PromptBuilder> = match agent.po.kind
        {
            AgentKind::Local => self.agent_dal.prompt_builder(),
            AgentKind::Cli => self.codex_agent_dal.prompt_builder(),
            AgentKind::Remote => self.a2a_agent_dal.prompt_builder(),
        };
        // 上下文容量在**唯一 builder 生产点**注入：所有场景（intent / awaken /
        // C 路径 / settle）都从这里拿 builder，装配点无需各自记得注入 —— 漏一处
        // 就会静默退化成「不裁」，这类缺口不该靠人工枚举装配点来防。
        builder.set_context_capacity_tokens(compaction::context_capacity_of(agent));
        builder
    }
}

#[async_trait]
impl RuntimeDomain for RuntimeDomainImpl {
    fn memory(&self) -> &dyn RuntimeMemory {
        self
    }
    fn awakening(&self) -> &dyn RuntimeAwakening {
        self
    }
    fn tool_execution(&self) -> &dyn RuntimeToolExecution {
        self
    }

    fn agent_runtime_state(&self, agent_id: &str) -> AgentRuntimeState {
        crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().get_state(agent_id)
    }

    fn is_agent_unavailable(&self, agent_id: &str) -> bool {
        crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().is_unavailable(agent_id)
    }

    async fn cancel_thinking(&self, ctx: RequestContext, agent_id: &str) -> Result<CancelOutcome> {
        self.cancel_thinking_impl(ctx, agent_id).await
    }

    async fn enter_reflex(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        project_id: Option<&str>,
        task_id: Option<&str>,
        task_title: Option<&str>,
    ) -> Result<mode::RuntimeModeOutcome> {
        self.enter_reflex_impl(ctx, agent_id, project_id, task_id, task_title)
            .await
    }

    async fn exit_reflex(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<mode::RuntimeModeOutcome> {
        self.exit_reflex_impl(ctx, agent_id).await
    }

    async fn start_voice_call(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        title: &str,
    ) -> Result<crate::pkg::reflex::ReflexContext> {
        self.start_voice_call_task(&ctx, agent_id, title).await
    }

    async fn republish_reflex_artifacts(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        project_id: &str,
        task_id: &str,
    ) {
        // 首次配置还没写索引时没有可发布的产物；部分失败时任务产物可能半更新。
        // 两种情况都不刷新——刷新失败会给 Agent 发无关的内部提示，半更新内容也不该
        // 覆盖上一版可用快照。
        if matches!(
            reflex_publish::publish_workspace(&ctx, agent_id, project_id, task_id).await,
            reflex_publish::PublishOutcome::Published
        ) {
            let scope = crate::models::reflex_artifact::ReflexArtifactScope {
                project_id: project_id.to_string(),
                task_id: task_id.to_string(),
            };
            crate::pkg::reflex::ReflexHost::global()
                .refresh_artifact_scoped(&ctx, agent_id, &scope)
                .await;
        }
    }

    fn get_runtime_status(&self, agent_id: &str) -> RuntimeStatusSnapshot {
        let mgr = crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global();
        let info = mgr.get(agent_id);
        match info {
            Some(info) => (
                info.state,
                info.mode,
                info.current_message_id,
                info.task_id,
                info.project_id,
                info.state_started_at,
                info.think_runtime.as_ref().map(|tr| tr.snapshot()),
            ),
            None => (
                AgentRuntimeState::Idle,
                AgentRuntimeMode::Standard,
                None,
                None,
                None,
                0,
                None,
            ),
        }
    }

    fn list_runtime_agents(
        &self,
        state_filter: Option<&str>,
        task_id_filter: Option<&str>,
        project_id_filter: Option<&str>,
    ) -> Vec<(String, crate::pkg::agent_runtime_state::AgentRuntimeInfo)> {
        crate::pkg::agent_runtime_state::AgentRuntimeStateManager::global().list_runtime_agents(
            state_filter,
            task_id_filter,
            project_id_filter,
        )
    }

    async fn query_think_traces(
        &self,
        ctx: RequestContext,
        query: think_trace::ThinkTraceQuery,
    ) -> Result<common::api::PagedResult<think_trace::ThinkTraceEntry>> {
        let query = think_trace_query::with_context_scope(ctx, query)?;
        Ok(think_trace::query(query)?)
    }

    async fn query_memory_traces(
        &self,
        ctx: RequestContext,
        query: crate::service::dao::memory::MemoryTraceQuery,
    ) -> Result<common::api::PagedResult<MemoryTrace>> {
        let query = memory_trace_query::with_context_scope(ctx.clone(), query)?;
        self.memory_dal.query_traces(ctx, query).await
    }

    async fn get_memory_trace(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        trace_id: &str,
    ) -> Result<Option<MemoryTrace>> {
        let query = memory_trace_query::with_context_scope(
            ctx.clone(),
            crate::service::dao::memory::MemoryTraceQuery {
                agent_id: Some(agent_id.to_string()),
                trace_id: Some(trace_id.to_string()),
                pagination: common::api::PaginationParams {
                    limit: Some(1),
                    offset: None,
                },
                ..Default::default()
            },
        )?;
        let agent_id = query.agent_id.as_deref().unwrap_or(agent_id);
        self.memory_dal.get_trace(ctx, agent_id, trace_id).await
    }
}

// ==================== 单例 ====================

use std::sync::OnceLock;

static RUNTIME_DOMAIN: OnceLock<Arc<RuntimeDomainImpl>> = OnceLock::new();

/// 获取 Runtime Domain 单例
pub fn domain() -> Arc<dyn RuntimeDomain> {
    RUNTIME_DOMAIN.get().cloned().unwrap()
}

/// 创建新的 Runtime Domain 实例（用于测试，每次测试创建独立实例保证隔离）
pub fn new(brain_dal: Arc<dyn BrainDal>) -> Arc<dyn RuntimeDomain> {
    let domain = RuntimeDomainImpl::new(brain_dal);
    Arc::new(domain)
}

/// 创建新的 Runtime Domain 实例并显式注入 Tool DAL（用于测试）。
#[cfg(test)]
pub fn new_with_tool_dals(
    brain_dal: Arc<dyn BrainDal>,
    tool_dal: Arc<dyn ToolDal>,
    mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
    agent_dal: Arc<dyn AgentDal>,
    user_dal: Arc<dyn UserDal + Send + Sync>,
    lark_credentials: Arc<dyn LarkCredentialDal + Send + Sync>,
) -> Arc<dyn RuntimeDomain> {
    let domain = RuntimeDomainImpl::new_with_tool_dals(
        brain_dal,
        tool_dal,
        mcp_tool_dal,
        agent_dal,
        user_dal,
        lark_credentials,
    );
    Arc::new(domain)
}

/// 创建新的 Runtime Domain 实例并注入所有依赖（用于测试）。
pub fn new_with_all(
    brain_dal: Arc<dyn BrainDal>,
    tool_dal: Arc<dyn ToolDal>,
    mcp_tool_dal: Arc<dyn McpToolDal + Send + Sync>,
    agent_dal: Arc<dyn AgentDal>,
    tool_call_logger: Arc<ToolCallLogger>,
    user_dal: Arc<dyn UserDal + Send + Sync>,
    lark_credentials: Arc<dyn LarkCredentialDal + Send + Sync>,
) -> Arc<dyn RuntimeDomain> {
    let domain = RuntimeDomainImpl::new_with_all(
        brain_dal,
        tool_dal,
        mcp_tool_dal,
        agent_dal,
        tool_call_logger,
        user_dal,
        lark_credentials,
    );
    Arc::new(domain)
}

/// 初始化 Runtime Domain（使用全局单例 DAO）
pub fn init() {
    let runtime_domain = Arc::new(RuntimeDomainImpl::new(crate::service::dal::brain::dal()));
    let _ = RUNTIME_DOMAIN.set(runtime_domain.clone());
    // 把反射旁路大脑 / 产物仓储经依赖倒置注入 ReflexHost（pkg 不反向依赖 domain）。
    // 构造时注入具体 impl，bridge 直连 reflex_guidance 实现，不经 RuntimeAwakening 门面。
    let bridge = Arc::new(reflex_brain::ReflexBridgeImpl::new(runtime_domain.clone()));
    let decision = Arc::new(reflex_decision::ReflexDecisionImpl::new(runtime_domain));
    let host = crate::pkg::reflex::ReflexHost::global();
    host.bind_brain_hook(bridge.clone());
    host.bind_artifact_store(bridge);
    host.bind_decision_hook(decision.clone());
    host.bind_poll_hook(decision);
    // 思考轨迹落盘基址（未显式初始化时写穿静默 no-op，测试不受影响）。
    // 从 `pkg::init_all` 迁来：pkg 是底层，不该反向依赖 domain。
    if let Some(config) = crate::config::try_get() {
        think_trace::init(config.base_data_path());
    }
}

// ==================== 结果结构体 ====================

/// 唤醒结果
#[derive(Debug, Clone)]
pub struct AwakeningResult {
    /// Agent ID
    pub agent_id: String,
    /// 本次产生的 Trace ID 列表（输入 + 输出）
    pub trace_ids: Vec<String>,
    /// 原始输入（完整 Prompt）
    pub raw_input: String,
    /// 原始输出（模型返回）
    pub raw_output: String,
    /// 本轮唤醒吸收的其他消息 ID（成功后由消费者批量置 `Processed`）
    pub injected_ids: Vec<String>,
    /// run 级业务产出（附件 / 产物）
    ///
    /// 来源是图级运行时（`GraphRuntime::take_collected`），随结果交给消费侧做 final 正文
    /// 查漏补缺。**不再按 trace_id 反查进程内表**：收集器的所有权从图上下文
    /// 一路显式交接到这里，图结束即回收。
    pub collected: RoundCollected,
    /// 是否因用户取消而结束
    ///
    /// 取消语义下，本轮吸收的补充消息**不算被处理过**：消费者不提交
    /// `Processed`，让它们各自触发后续唤醒，避免用户的补充被静默吞掉。
    pub cancelled: bool,
}
