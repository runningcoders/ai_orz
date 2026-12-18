//! Runtime API 请求/响应 DTO
//!
//! Agent 运行时状态查询、取消思考、运行中 Agent 列表。

use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::voice::SpeechTimeline;
use super::{PagedResult, PaginationParams};
use crate::enums::ThinkingIntensity;

/// GET /agents/{id}/runtime-status 请求（path 参数：id）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct RuntimeStatusRequest {
    /// Agent ID
    #[param(source = "path")]
    pub id: String,
}

/// GET /agents/{id}/runtime-status 响应
///
/// 顶层字段（`state` / `current_message_id` / `task_id` / `project_id` / `think_runtime`）
/// 一律是**焦点通路（主路）**的快照——展示"以谁为准"由注意力焦点决定；
/// `lanes` 则把每条通路（主路 + 旁路）各自正在干什么都完整带出来。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeStatusResponse {
    /// Agent ID
    pub agent_id: String,
    /// 焦点通路（主路）的运行时状态："idle" / "busy" / "resting"
    pub state: String,
    /// 注意力焦点（主路）："standard" / "reflex"（原 mode 字段，语义升级为焦点）
    pub mode: String,
    /// 焦点通路当前处理的消息 ID（仅 Busy 时有值）
    pub current_message_id: Option<String>,
    /// 焦点通路关联的任务 ID
    pub task_id: Option<String>,
    /// 焦点通路关联的项目 ID
    pub project_id: Option<String>,
    /// 焦点通路状态开始时间戳（毫秒）
    pub state_started_at: i64,
    /// 焦点通路思考运行时快照（仅 Busy 时有值）
    pub think_runtime: Option<ThinkRuntimeInfo>,
    /// 全部通路（standard / reflex）的运行快照，含主路与旁路
    ///
    /// 前端按「注意力视角」展示：`primary == true` 的主路放主位，其余旁路并排/次要展示。
    #[serde(default)]
    pub lanes: Vec<LaneRuntimeInfo>,
}

/// 单条信息通路（lane）的运行快照
///
/// 每条通路有自己的上下文槽（state / message / task+project / think_runtime），
/// 道内串行、道间并行；`primary` 标记它此刻是不是注意力焦点（主路）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LaneRuntimeInfo {
    /// 通路："standard" / "reflex"
    pub lane: String,
    /// 是否为主路（注意力焦点所在通路）
    pub primary: bool,
    /// 该通路状态："idle" / "busy" / "resting"
    pub state: String,
    /// 该通路当前处理的消息 ID（仅 Busy 时有值）
    pub current_message_id: Option<String>,
    /// 该通路关联的任务 ID
    pub task_id: Option<String>,
    /// 该通路关联的项目 ID
    pub project_id: Option<String>,
    /// 该通路状态开始时间戳（毫秒）
    pub state_started_at: i64,
    /// 该通路最近一次 LLM 调用的上下文长度（prompt token 数）
    #[serde(default)]
    pub context_length: u64,
    /// 该通路上下文压缩阈值（0 = 未配置）
    #[serde(default)]
    pub context_length_threshold: u64,
    /// 该通路思考运行时快照（仅 Busy 时有值）
    pub think_runtime: Option<ThinkRuntimeInfo>,
}

/// 思考运行时信息（前端展示用）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkRuntimeInfo {
    /// 当前 trace_id（日志检索用）
    pub trace_id: String,
    /// 场景："awaken" / "settle" / "summary" / "intent-analyze"
    pub scene: String,
    /// 当前轮次
    pub round: usize,
    /// 最大轮次
    pub max_rounds: usize,
    /// 累计输入 token
    pub tokens_input: u64,
    /// 累计输出 token
    pub tokens_output: u64,
    /// 累计总 token
    pub total_tokens: u64,
    /// 工具调用次数
    pub tool_call_count: usize,
    /// 思考状态："thinking" / "cancelled" / "finished"
    pub status: String,
    /// 思考开始时间戳（毫秒）
    pub started_at: i64,
    /// 最后更新时间戳（毫秒）
    pub last_updated_at: i64,
}

/// POST /agents/{id}/cancel-thinking 请求（path 参数：id，无 body）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct CancelThinkingRequest {
    /// Agent ID
    #[param(source = "path")]
    pub id: String,
}

/// POST /agents/{id}/cancel-thinking 响应
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CancelThinkingResponse {
    /// 是否成功取消（false 表示 Agent 当前未在思考）
    pub success: bool,
    /// 描述信息
    pub message: String,
}

/// POST /agents/{id}/enter-reflex 与 /exit-reflex 请求（path 参数：id）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct RuntimeModeRequest {
    /// Agent ID
    #[param(source = "path")]
    pub id: String,
    /// 进入反射模式时绑定的项目 ID（可选，query 参数）
    ///
    /// 从任务卡片快捷进入时携带，让会话复用已有任务上下文而非新建宿主任务。
    /// 两个上下文字段须成对出现；只给其一按「未指定」处理。exit-reflex 忽略此字段。
    #[param(source = "query")]
    pub project_id: Option<String>,
    /// 进入反射模式时绑定的任务 ID（可选，query 参数）
    ///
    /// 语义同 [`Self::project_id`]，须与之成对出现。
    #[param(source = "query")]
    pub task_id: Option<String>,
    /// 新建宿主任务时的自定义标题（可选，query 参数）
    ///
    /// 仅在未指定 task_id、由后端新建宿主任务时生效；留空则按本地日期时间
    /// （`YYYY-MM-DD HH:MM`）生成默认标题。复用已有任务时被忽略。
    #[param(source = "query")]
    pub task_title: Option<String>,
}

/// Agent 工具面自切运行模式的请求（无参数：目标恒为调用 Agent 自身）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct SelfRuntimeModeRequest {}

/// 已在反射模式、显式请求切换任务时的冲突详情
///
/// 前端据此弹窗展示「旧会话是什么」，让用户选「取消」或「退出」。后端本次不做任何
/// 状态变更——切换流程目前只有「退出 → 重进」一条，静默重绑会丢旧会话的关键帧与产物快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReflexSwitchInfo {
    /// 当前反射会话绑定的项目 ID（无会话 / 未绑定时为 None）
    pub bound_project_id: Option<String>,
    /// 当前反射会话绑定的任务 ID
    pub bound_task_id: Option<String>,
    /// 当前 Agent 运行时状态（idle / busy / resting）
    pub runtime_state: String,
    /// 当前正在处理的消息 ID（仅 Busy 时有值）
    pub current_message_id: Option<String>,
    /// 运行时关联的任务 ID（慢通道上下文，可能与会话绑定不同）
    pub runtime_task_id: Option<String>,
    /// 运行时关联的项目 ID
    pub runtime_project_id: Option<String>,
    /// 请求切换到的目标项目 ID
    pub target_project_id: String,
    /// 请求切换到的目标任务 ID
    pub target_task_id: String,
}

/// 运行模式切换响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeModeResponse {
    /// Agent ID
    pub agent_id: String,
    /// 切换后的实际模式："standard" / "reflex"
    pub mode: String,
    /// 描述信息（幂等重复切换也会明确回显）
    pub message: String,
    /// 切换冲突详情（仅 enter-reflex 遇到「已在 Reflex + 显式不同任务」时有值）
    ///
    /// 有值时 `mode` 仍是 `reflex`，表示本次**没有**切换成功；前端必须先让用户退出
    /// 旧会话，再带原参数重新点击重进。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_required: Option<ReflexSwitchInfo>,
}

/// GET /agents/runtime-list 请求参数（全部 query 参数）
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct RuntimeListRequest {
    /// 按状态过滤："busy" / "resting" / "idle"（不传则返回全部）
    #[param(source = "query")]
    #[serde(default)]
    pub state: Option<String>,
    /// 按任务 ID 过滤
    #[param(source = "query")]
    #[serde(default)]
    pub task_id: Option<String>,
    /// 按项目 ID 过滤
    #[param(source = "query")]
    #[serde(default)]
    pub project_id: Option<String>,
}

/// GET /agents/runtime-list 响应
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeListResponse {
    /// 运行中 Agent 列表
    pub items: Vec<RuntimeStatusResponse>,
    /// 总数
    pub total: usize,
}

/// GET /agents/think-traces 请求
///
/// `agent_id` 省略时跨 Agent 聚合（对话页多 Agent 思考流）；`agent_ids`
/// 用逗号分隔的集合进一步圈定范围（默认对话按当前任务出现过的 Agent 过滤）；
/// `project_id` / `task_id` 按轨迹条目字段过滤。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct QueryThinkTracesRequest {
    /// 按 Agent 过滤；省略则遍历全部 Agent
    #[param(source = "query")]
    #[serde(default)]
    pub agent_id: Option<String>,
    /// 按 Agent 集合过滤（逗号分隔的 Agent ID，如 `a,b,c`）
    ///
    /// 用于对话页「当前任务出现过的 Agent」聚合视角。GET query 不支持重复键，
    /// 故用单键逗号拼接；与 `agent_id` 同时出现时两者都生效（交集）。
    #[param(source = "query")]
    #[serde(default)]
    pub agent_ids: Option<String>,
    /// 按项目过滤（仅 2026-10-22 之后写入的轨迹带该字段）
    #[param(source = "query")]
    #[serde(default)]
    pub project_id: Option<String>,
    /// 仅返回未归属项目的轨迹（`project_id` 为空）
    ///
    /// 默认对话没有项目维度，右侧「思考」Tab 用它聚合全部游离轨迹
    /// （与 `project_id` 同时给出时结果必为空，前端不会这样传）。
    #[param(source = "query")]
    #[serde(default)]
    pub without_project: Option<bool>,
    /// 按任务过滤（仅 2026-10-22 之后写入的轨迹带该字段）
    #[param(source = "query")]
    #[serde(default)]
    pub task_id: Option<String>,
    /// 按 run 精确查询（awaken / settle / compact 下即 MemoryTrace.id）
    #[param(source = "query")]
    #[serde(default)]
    pub run_id: Option<String>,
    /// 思考场景（awaken / settle / summary / compact / intent-analyze）
    #[param(source = "query")]
    #[serde(default)]
    pub scene: Option<String>,
    /// created_at 下界（毫秒，含）
    #[param(source = "query")]
    #[serde(default)]
    pub started_after: Option<u64>,
    /// created_at 上界（毫秒，含）
    #[param(source = "query")]
    #[serde(default)]
    pub started_before: Option<u64>,
    /// 分页参数（limit + offset）
    #[serde(flatten)]
    #[param(source = "query")]
    pub pagination: PaginationParams,
}

/// 思考轨迹分页响应
pub type QueryThinkTracesResponse = PagedResult<ThinkTraceListItem>;

/// 思考轨迹条目（含节点 occurrence 与选路记录，展开即用，不再二次请求）
///
/// 注意：**不实现 `Eq`** —— `cerebellum` 里的 `confidence` 是 `f32`（小脑返回的
/// 概率），浮点不满足 `Eq`。`PartialEq` 足够测试断言与前端比较。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkTraceListItem {
    /// 本次 run 的唯一 ID（awaken / settle / compact 下同时是 MemoryTrace.id）
    pub run_id: String,
    /// 发起思考的 Agent
    pub agent_id: String,
    /// 思考场景
    pub scene: String,
    /// 轨迹蓝图 ID
    pub path: String,
    /// 图执行步数
    pub steps: usize,
    /// advisor 介入次数
    pub advisor_calls: usize,
    /// 轨迹指纹
    pub fingerprint: String,
    /// 落盘时间戳（毫秒）
    pub created_at: u64,
    /// 该 run 是否已收尾（对外只回答「这条轨迹还在跑吗」）
    ///
    /// 与落盘契约的 `partial` 是同一个事实的两面：`partial` 标记「逐轮增量行 vs
    /// 收尾全量行」这个内部粒度，对外不暴露该二分语义，只给一个布尔。
    ///
    /// `finished=false`（进行中）时 `rounds` 只到已完成的最新一轮，且 `steps` /
    /// `occurrences` / `routes` 可能为空 —— 这些只有收尾行才带。前端据此显示
    /// 「进行中」，不必再靠最后一条 `decision` 反推是否还在跑。
    pub finished: bool,
    /// 收尾原因：异常中断带 `reflex_session_interrupted` 前缀与具体原因
    ///
    /// `None` = 未收尾或历史数据；正常收尾的原因只对排障有意义，前端默认不展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
    /// reflex 会话实际决策总次数；普通帧抽样后 `rounds.len()` 只是样本数，
    /// 前端显示「判了几次」必须读这里（历史数据为 None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflex_total_decisions: Option<usize>,
    /// reflex 规则命中聚合（会话收尾 fact 落盘；未抽中普通帧也计入）
    ///
    /// 历史数据或普通场景为 None。`hits` key 为 `action_key`（协议 binding key），
    /// value 为命中帧数；`avg_qps = decisions / (elapsed_ms / 1000)`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflex_hit_stats: Option<ReflexHitStatsDto>,
    /// 关联项目 ID
    pub project_id: Option<String>,
    /// 关联任务 ID
    pub task_id: Option<String>,
    /// run 级小脑决策留痕（可能来自多段：收尾行 + chain_reply 补丁行）
    ///
    /// 空数组 = 本 run 没有小脑留痕。**前端不要把「空」解读成「未装配」**：
    /// 装配缺失由 `scene = bootstrap` / `decision = not_assembled` 的那一条显式
    /// 表达（第 0 案），空数组只说明「没有任何记录」。
    #[serde(default)]
    pub cerebellum: Vec<ThinkTraceCerebellumDto>,
    /// 轮级明细（思考文本 / 推理摘要 / 工具调用 / 裁决）
    pub rounds: Vec<ThinkTraceRoundDto>,
    /// 节点 occurrence 序列
    pub occurrences: Vec<ThinkTraceOccurrenceDto>,
    /// 选路记录
    pub routes: Vec<ThinkTraceRouteDto>,
}

/// reflex 会话规则命中聚合（对应 `ThinkTraceEntry::reflex_hit_stats`）
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReflexHitStatsDto {
    /// 反射会话 ID
    pub session_id: String,
    /// 参与统计的决策帧数（含未抽中的普通帧）
    pub decisions: usize,
    /// 会话耗时（毫秒）
    pub elapsed_ms: u64,
    /// 会话平均 QPS（可能为 None：耗时 0 或历史数据）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_qps: Option<f64>,
    /// action_key -> 命中帧数（同帧去重）
    #[serde(default)]
    pub hits: std::collections::BTreeMap<String, usize>,
}

/// 轨迹条目的展示 / 合并标识：`(agent_id, run_id, scene)`
///
/// `run_id` 只在同一个图 run 内唯一：Phase1 意图分析与 Phase2 唤醒**共享**
/// 主 `run_id`。因此单用 `run_id` 做合并键会把两个场景并成一条，做前端 DOM
/// key / 展开态又会把两张卡片一起展开。后端查询合并与前端列表都走这里，
/// 保证「合并键 = 展示标识」同源。
pub fn think_trace_entry_key(agent_id: &str, run_id: &str, scene: &str) -> String {
    format!("{agent_id}|{run_id}|{scene}")
}

impl ThinkTraceListItem {
    /// 本条轨迹的展示 / 合并标识，见 [`think_trace_entry_key`]
    pub fn entry_key(&self) -> String {
        think_trace_entry_key(&self.agent_id, &self.run_id, &self.scene)
    }
}

/// 该场景的思考轨迹是否对应一条可回查的记忆条目（input / output）
///
/// 只有这四类场景的 `run_id` 与 `MemoryTrace.id` 同值：唤醒 / 沉淀 / 压缩
/// 由唤醒主流程写记忆，总结退出由收尾路径写记忆；意图识别只落思考轨迹，
/// 没有可回查的条目。
pub fn think_trace_has_memory_entry(scene: &str) -> bool {
    matches!(scene, "awaken" | "settle" | "compact" | "summary")
}

/// run 级小脑决策留痕的一条记录
///
/// 与 `ThinkTraceCerebellum`（后端落盘结构）字段一一对应，不做裁剪：
/// `scene` × `decision` × `degraded` 是三维平表的三个维度，`applied` 区分
/// 「判了但没改变下游」，`latency_ms` 是 p95 时延的唯一回收点。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkTraceCerebellumDto {
    /// 场景（thinking_strength.* / memory_relevance /
    /// skill_relevance / inbox_relevance / chain_reply / bootstrap）
    pub scene: String,
    /// 决策结论（选中的选项 / 分数 / fallback / not_assembled）
    pub decision: String,
    /// 置信度（Pick 的概率；未产出结论时为 None）
    pub confidence: Option<f32>,
    /// 降级原因（None = 正常出结论）
    pub degraded: Option<String>,
    /// 是否真正影响了下游行为（false = 判了但未生效，如 Provider 未启用强度能力）
    pub applied: bool,
    /// 本次判定的真实调用耗时（毫秒）；未发生调用时为 None
    pub latency_ms: Option<u64>,
    /// 场景专属详情（与后端落盘字段一一对应；平表只读前六字段）
    pub detail: Option<serde_json::Value>,
}

/// 单轮思考明细
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkTraceRoundDto {
    /// 轮次编号（1-based）
    pub round: usize,
    /// 本轮模型可见文本
    pub assistant_text: Option<String>,
    /// 本轮推理摘要（仅 provider 返回的可读 summary）
    pub reasoning: Vec<String>,
    /// 本轮工具调用
    pub tool_calls: Vec<ThinkTraceToolCallDto>,
    /// 本轮输入 token
    pub input_tokens: u64,
    /// 本轮输出 token
    pub output_tokens: u64,
    /// 本轮提示缓存命中的输入 token（provider 未上报时为 0）
    #[serde(default)]
    pub cached_tokens: u64,
    /// 本轮思考/推理消耗的输出 token（`output_tokens` 的子集；未上报时为 0）
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// 本轮 LLM 调用耗时（毫秒）
    pub duration_ms: u64,
    /// 裁决结果：final / continue / reflect / exit
    pub decision: Option<String>,
    /// 本轮调用模型时实际下发的思考强度（0–100 分）；None = Provider 未启用该能力
    #[serde(default)]
    pub thinking_intensity: Option<ThinkingIntensity>,
    /// 反射快通道一轮决策的留痕（规则集摘要 / 小脑详情）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflex: Option<serde_json::Value>,
}

/// 单轮内的一次工具调用
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkTraceToolCallDto {
    /// 工具调用 trace ID（可据此查 tool_tracing 的完整入参/出参）
    pub call_id: Option<String>,
    /// 工具 wire name
    pub name: String,
    /// 模型自述的调用意图（`internal_intent` 附注；缺失为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// 入参预览（截断）
    pub arguments: String,
    /// 结果预览（截断）
    pub result: Option<String>,
    /// 执行状态：ok / error / blocked / not_found / pending
    pub status: String,
}

/// 单节点执行记录
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkTraceOccurrenceDto {
    /// 节点名
    pub node: String,
    /// 同节点执行序号
    pub seq: usize,
    /// 图步编号
    pub step: usize,
    /// 节点产出信号
    pub signal: Option<String>,
}

/// 单次选路记录
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThinkTraceRouteDto {
    /// 图步编号
    pub step: usize,
    /// 候选节点
    pub candidates: Vec<String>,
    /// 实际选择节点
    pub chosen: String,
    /// 选路来源（unique / deterministic / advisor / fallback）
    pub via: String,
    /// 选择原因
    pub reason: Option<String>,
}

// ==================== 记忆轨迹 ====================

/// GET /agents/memory-traces 请求
///
/// `agent_id` 省略时跨 Agent 聚合（Admin 全量视图）；时间过滤单位为**秒**
/// （与 `MemoryTrace.created_at` 一致），与思考轨迹的毫秒口径刻意区分。
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct QueryMemoryTracesRequest {
    /// 按 Agent 过滤；省略则遍历全部 Agent
    #[param(source = "query")]
    #[serde(default)]
    pub agent_id: Option<String>,
    /// 按任务过滤
    #[param(source = "query")]
    #[serde(default)]
    pub task_id: Option<String>,
    /// 按请求日志 ID 过滤
    #[param(source = "query")]
    #[serde(default)]
    pub log_id: Option<String>,
    /// 按 trace ID 精确查询（详情弹窗之外的列表定位）
    #[param(source = "query")]
    #[serde(default)]
    pub trace_id: Option<String>,
    /// created_at 下界（秒，含）
    #[param(source = "query")]
    #[serde(default)]
    pub created_after: Option<i64>,
    /// created_at 上界（秒，含）
    #[param(source = "query")]
    #[serde(default)]
    pub created_before: Option<i64>,
    /// 分页参数（limit + offset）
    #[serde(flatten)]
    #[param(source = "query")]
    pub pagination: PaginationParams,
}

/// 记忆轨迹分页响应
pub type QueryMemoryTracesResponse = PagedResult<MemoryTraceListItem>;

/// 记忆轨迹列表项（input/output 仅返回预览，完整内容走详情接口）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryTraceListItem {
    /// 轨迹 ID（awaken / settle / compact 下与 think trace 的 run_id 相同）
    pub id: String,
    /// 所属 Agent
    pub agent_id: String,
    /// 关联任务 ID
    pub task_id: Option<String>,
    /// 请求日志 ID
    pub log_id: String,
    /// 创建者用户 ID
    pub user_id: String,
    /// 所属组织 ID
    pub organization_id: String,
    /// 角色（system / user / assistant / summary）
    pub role: String,
    /// 创建时间（秒）
    pub created_at: i64,
    /// 完成时间（秒）
    pub completed_at: Option<i64>,
    /// 输入预览（截断）
    pub input_preview: String,
    /// 输出预览（截断；中断时为空）
    pub output_preview: Option<String>,
    /// 元数据
    pub metadata: std::collections::HashMap<String, String>,
}

/// GET /agents/memory-traces/{trace_id} 请求
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, Params)]
pub struct GetMemoryTraceRequest {
    /// 轨迹 ID
    #[param(source = "path")]
    pub trace_id: String,
    /// 轨迹所属 Agent（定位 `agents/{agent_id}/memory/` 目录）
    #[param(source = "query")]
    pub agent_id: String,
}

/// 记忆轨迹详情（完整输入输出）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryTraceDetail {
    /// 轨迹 ID
    pub id: String,
    /// 所属 Agent
    pub agent_id: String,
    /// 关联任务 ID
    pub task_id: Option<String>,
    /// 请求日志 ID
    pub log_id: String,
    /// 创建者用户 ID
    pub user_id: String,
    /// 所属组织 ID
    pub organization_id: String,
    /// 角色（system / user / assistant / summary）
    pub role: String,
    /// 创建时间（秒）
    pub created_at: i64,
    /// 完成时间（秒）
    pub completed_at: Option<i64>,
    /// 完整输入（Prompt）
    pub input: String,
    /// 完整输出（中断时为空）
    pub output: Option<String>,
    /// 元数据
    pub metadata: std::collections::HashMap<String, String>,
}

// ==================== 语音播报事件 ====================

/// 语音播报事件的动作：一次播报生命周期里「发生了什么」。
///
/// 刻意做成枚举而不是裸字符串：前端据此分派（起播 / 逐段上屏 / 被打断），
/// 拼错一个字母在 `String` 里只会静默走到 `_ => {}` 分支。
/// 只有三个变体，对应「被打断 → 停止说话 → 思考 → 重新说」四拍里
/// **可被观察到**的三个时刻；filler 插补属于同一个 `Planned` 时间轴的内容，
/// 不单独成事件（否则一条消息会抖出十几条事件）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SpeechEventAction {
    /// 时间轴已规划（一次性下发整条时间轴，前端据此排播放队列）
    #[default]
    Planned,
    /// 某一段开始朗读（`segment_index` 指向 `timeline.segments` 的下标）
    SegmentStarted {
        /// 正在朗读的段下标（0 基，对应 `timeline.segments`）
        segment_index: usize,
    },
    /// 播报被打断（用户开口，L0 语音打断；时间轴到此作废）
    Interrupted,
}

/// 语音播报事件（后端 → 前端，runtime 侧运行时事件）。
///
/// 与 [`ThinkRuntimeInfo`] 一类**查询响应**不同，本结构是**事件**形态：
/// 一次播报可能发出多条（`planned` → 若干 `segment_started` → `interrupted`），
/// 共享同一个 `speech_id` 便于前端配对。
///
/// 红线：**本结构不含任何音频字节**。它只说「念什么文本、什么时候念、有没有被打断」，
/// 音频字节走 adapter 出站层，绝不进运行事件。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeechEvent {
    /// 事件 ID（服务端生成，用于去重与排序）
    pub event_id: String,
    /// 播报 ID：同一次播报的所有事件共享此值，前端据此配对与作废
    pub speech_id: String,
    /// 播报所属 Agent
    pub agent_id: String,
    /// 播报所属反射会话（非反射模式播报时为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 本条播报对应的消息 ID（消息是唯一事实源，speech 只是它的口语化投影）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// 本次动作
    #[serde(flatten)]
    pub action: SpeechEventAction,
    /// 规划出的时间轴（`Planned` 必带；后续事件为空，前端按 `speech_id` 复用）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<SpeechTimeline>,
    /// 服务端事件时间戳（毫秒）
    pub created_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(agent_id: &str, run_id: &str, scene: &str) -> ThinkTraceListItem {
        ThinkTraceListItem {
            agent_id: agent_id.to_string(),
            run_id: run_id.to_string(),
            scene: scene.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn entry_key_keeps_shared_run_id_apart_across_scenes() {
        // Phase1 意图与 Phase2 唤醒共享 run_id，展示 / 合并键必须按 scene 区分
        let intent = item("agent-a", "run-1", "intent-analyze");
        let awaken = item("agent-a", "run-1", "awaken");
        assert_ne!(intent.entry_key(), awaken.entry_key());

        // 同一 (agent, run, scene) 的重跑必须落到同一个键，后端才能合并片段
        assert_eq!(
            intent.entry_key(),
            item("agent-a", "run-1", "intent-analyze").entry_key()
        );
    }

    #[test]
    fn memory_entry_scenes_cover_both_compact_and_summary() {
        // 压缩与总结退出都会写记忆条目，轨迹面板两者都要能回查 input / output
        assert!(think_trace_has_memory_entry("compact"));
        assert!(think_trace_has_memory_entry("summary"));
        // 意图识别只落思考轨迹，没有可回查的条目
        assert!(!think_trace_has_memory_entry("intent-analyze"));
    }
}
