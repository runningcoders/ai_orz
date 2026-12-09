//! Prompt Builder trait 定义
//!
//! 【定位】纯抽象层，定义 Prompt 组装的统一接口。
//! 不同类型的 Agent（Local、Cli、Remote）可以有各自的实现。
//!
//! 设计：使用 `&mut self` 风格的方法，支持 trait object（`Box<dyn PromptBuilder>`）。
//! 调用方式：
//! ```rust, ignore
//! let mut builder = agent_dal.prompt_builder();
//! builder.current_trace_id(&trace_id);
//! builder.system_prompt(&agent);
//! builder.skills(&skills);
//! builder.history(&memories);
//! builder.current_message(&message);
//! let prompt = builder.build();
//! ```
//!
//! 【分块拼装】skills 统一注入，build() 时按 tag 自动分块：
//! - neural tag 的技能 → 【神经技能】区块（置前，构成稳定前缀；不可卸载）
//! - 其余 → 【已安装技能】区块
//!
//! 两者的判据**都只是「Agent 是否已安装该副本」**（`skills()` 传入的已是 Agent 私有
//! 副本池）。装了就进，没有 tag 匹配兜底——技能包 tag / roles 不再决定可见性。

use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ImagePart};
use crate::models::intent_analysis::IntentAnalysis;
use crate::models::memory::{Memory, MemoryIndexPlan};
use crate::models::message::Message;
use crate::models::skill::SkillPo;
use crate::models::user::UserPo;

/// Reflex 旁路大脑初始消息的装配入参。
///
/// Reflex 场景词分叉：过程中指导 vs 退出复盘是两套不同的任务，不只是同一段词的开关。
/// 过程中=即时贴补丁；复盘=先固化产物再总结沉淀（及时反思的延伸）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReflexPromptScene {
    #[default]
    Guidance,
    Review,
}

/// 前序消息的取数口径（决定提示词里如何引导 Agent 继续翻找）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum PriorMessageScope {
    /// 当前消息属于一条消息链：首条是链头，其余是链内最近消息
    #[default]
    Chain,
    /// 无消息链：同会话最近 N 条前序消息
    Conversation,
}

/// 把同一次场景编排的所有上下文收在一个值对象里，既避免 trait 方法参数膨胀，
/// 也让新增上下文块时调用方与实现方的改动集中在一处。字段均为借用，不拥有数据。
#[derive(Debug, Clone, Default)]
pub struct ReflexPromptInput<'a> {
    /// 场景词分叉（默认过程中指导）
    pub scene: ReflexPromptScene,
    /// 本次用户指导正文（由 base 的【当前消息】区块渲染）
    pub guidance: &'a str,
    /// 产物写入 Agent 工作区的相对路径
    pub fs_path: &'a str,
    /// 注册任务产物时的 source_path
    pub source_path: &'a str,
    /// 当前任务上下文（消息自带或会话绑定兜底）
    pub project_id: &'a str,
    /// 当前任务上下文
    pub task_id: &'a str,
    /// 编译产物索引（build 号 + game/skills + 四份路径），不含产物正文
    pub artifact_index: &'a str,
    /// Agent 已装 Reflex 技能 name/id 索引（复盘写回用），不含正文/规则树
    pub skill_index: &'a str,
    /// 同上下文最近消息 + 相关记忆的渲染行
    pub context_lines: &'a str,
}

/// Prompt 构建器 trait
///
/// 统一的 Prompt 组装接口，不同 Agent 类型可提供不同实现。
pub trait PromptBuilder: Send + Sync {
    /// 设置本次思考的 Trace ID
    fn current_trace_id(&mut self, trace_id: &str);

    /// 设置 Agent 人设 / System Prompt
    ///
    /// 同时缓存 agent 的 roles + installed_tags 作为后续技能分块的匹配键。
    fn system_prompt(&mut self, agent: &Agent);

    /// 设置历史对话记忆
    fn history(&mut self, memories: &[Memory]);

    /// 注入由 domain 层算好的**记忆索引计划**（字符预算倒序累加的档位 + T0 锚点）。
    ///
    /// 必须在 [`Self::history`] 之前调用：builder 自己只有 `&[Memory]`，拿不到
    /// Agent 的上下文压缩阈值、入站消息时间 T0，也不能分页查库，所以档位不能
    /// 在这里算。未注入时 `DefaultPromptBuilder` 按名义预算兜底（无锚点、不标
    /// 相对时间），保证旧调用方与单测不丢行，但生产路径必须显式注入。
    ///
    /// 默认空实现只适用于「不渲染索引块」的实现；任何包装
    /// `DefaultPromptBuilder` 的实现（如 `FlatPromptBuilder` / A2A / Codex）
    /// **必须显式转发**，否则会静默退回兜底计划，预算分层与相对时间标注整体失效。
    fn set_memory_index_plan(&mut self, plan: MemoryIndexPlan) {
        let _ = plan;
    }

    /// 注入 provider 的**上下文容量**（token），供按占比派生的区块预算使用
    /// （本体词表注入预算 / 意图分析区块的单条与摘要上限 / discover 轨迹行）。
    ///
    /// 容量未配（`None`）⇒ 各区块**不裁**（不猜兜底值），与全仓「未配不猜不裁」
    /// 同一口径。默认空实现只适用于「不渲染这些区块」的实现；任何包装
    /// `DefaultPromptBuilder` 的实现（如 `FlatPromptBuilder`）**必须显式转发**，
    /// 否则该 Agent 类型的区块预算会静默退化成「不裁」。
    ///
    /// 注入点只有一处：`RuntimeDomainImpl::prompt_builder()` 工厂——所有场景
    /// （intent / awaken / C 路径 / settle）都从那里拿 builder。
    fn set_context_capacity_tokens(&mut self, capacity: Option<u64>) {
        let _ = capacity;
    }

    /// 设置「更早的记忆」参考条目（仅 awaken 场景，压缩后的轮次）
    ///
    /// 压缩后下一轮以【上一轮工作压缩结果】为主，这里再补少量**更早之前**的记忆，
    /// 让模型能快速接上连续性。必须明确标注这是「过去的记忆」，
    /// 避免模型把它们误当成当前待办。
    ///
    /// 默认实现为空（不影响 sleep / summary 等场景）。
    fn past_memories_reference(&mut self, items: &[String]) {
        let _ = items;
    }

    /// 设置「上一轮工作压缩结果」（仅 awaken 场景）
    ///
    /// 上下文压缩（ContextOverflow）的产物由框架直接注入下一轮，而不是让下一轮
    /// 重新查询历史记忆 —— 摘要里已经有了继续工作所需的全部内容，再查一遍
    /// 既浪费预算又会与摘要重复。需要更早期的记忆时，Agent 用 `search_memory` 检索。
    ///
    /// 默认实现为空（不影响 sleep / summary 等场景）。
    fn compacted_context(&mut self, summary: &str) {
        let _ = summary;
    }

    /// 设置「近期已沉淀记忆」参考条目（仅沉淀场景）
    ///
    /// 与 `history` 的区别：这些条目**已完成沉淀**，只作为延续/补充关系的参考，
    /// 不是待处理对象。沉淀场景不放【历史对话】全量——那会与【待沉淀的短期记忆】
    /// 大面积重复（Active ≤ 20 时完全重复），白白吃掉上下文预算。
    ///
    /// 图谱里已有什么、曾经沉淀过什么，技能已要求 Agent 用 `search_memory`
    /// 按需检索，这里只给少量「顺手可见」的线索，用于衔接上次被截断的沉淀。
    ///
    /// 默认实现为空（不影响 awaken / summary 等场景）。
    fn settled_reference(&mut self, items: &[String]) {
        let _ = items;
    }

    /// 设置当前用户消息
    fn current_message(&mut self, message: &Message);

    /// 设置「消息链上下文」（话题讨论区，仅 awaken 场景）
    ///
    /// 当前消息属于某条消息链（有 root_id）时，由调用方注入链内消息的渲染条目：
    /// 第一条恒为链头消息（话题起点，信息量最大），其余为链内最近几条（时间正序）。
    /// 默认实现为空（不影响 sleep / summary 等场景）。
    fn message_thread(&mut self, items: &[String]) {
        let _ = items;
    }

    /// 设置【前序消息】参考区块（正常唤醒专用）
    ///
    /// 与 [`Self::message_thread`] 的区别：这里是统一入口，`scope` 决定文案——
    /// 有消息链走链（链头 + 最近 N-1），无链走同会话最近 N 条。
    /// `oldest_ts_ms` 是最早一条前序消息的时间，供提示词引导 Agent 用
    /// `list_messages(before_timestamp=...)` 继续前翻。
    ///
    /// 默认实现为空（reflex / settle / summary 不渲染该区块）。
    fn prior_messages(
        &mut self,
        items: &[String],
        scope: PriorMessageScope,
        oldest_ts_ms: Option<i64>,
    ) {
        let _ = (items, scope, oldest_ts_ms);
    }

    /// 设置【相关记忆（摘要）】区块（正常唤醒专用）
    ///
    /// 当前消息语义召回的少量短期记忆摘要。必须让模型明确：这是摘要不是消息原文，
    /// 更多记忆用 `search_memory` / `query_memory`，原文用 `list_messages` /
    /// `search_messages`。
    ///
    /// 默认实现为空（reflex / settle / summary 不渲染该区块）。
    fn memory_recall(&mut self, items: &[String]) {
        let _ = items;
    }

    /// 设置当前消息的视觉图像 parts（仅 awaken 场景，批4 vision 携带机制）
    ///
    /// 默认实现为空（flat/remote 等实现零波及）：图像 parts 仅由 Local Agent 的
    /// DefaultPromptBuilder 缓存，并在 build_initial_messages 时升级当前 User 消息。
    /// 历史消息零注入（token 裁剪口径：仅当前消息携带图像 part；base64 不进
    /// build() trace raw_input，也不进 RoundDigest）。
    fn set_current_message_vision(&mut self, images: Vec<ImagePart>) {
        let _ = images;
    }

    /// 设置当前消息【资源上下文】文本详情行（仅 awaken 场景，批4 资源上下文）
    ///
    /// 调用方（awakening 预解析双产出）把旁路附件+协议引用的实时详情行
    /// （名称 / mime·大小 / 产物描述≤64 字截断）按行注入；
    /// DefaultPromptBuilder 在 current_message 渲染时追加【资源上下文】区块。
    /// 默认实现为空（flat/remote 零波及）。
    fn set_resource_context_lines(&mut self, lines: Vec<String>) {
        let _ = lines;
    }

    /// 设置本轮动态指引的 append-only 尾部区块（仅 awaken 场景）
    ///
    /// 由 `message_route_policy::ReplyObligation`（本条要不要回、Final 的两种
    /// 合法形态）与 `pkg/collaboration_pressure`（链深 / 疲劳度 / 档位指引 /
    /// 回血规则）产出。这些内容**每次唤醒都可能变化**，因此只允许渲染成 User
    /// 消息末尾的独立区块（当前消息之后、收尾指令之前），禁止并入【资源上下文】
    /// 或插入到【消息链上下文】等稳定区块之前——provider prefix cache 从请求
    /// 第一个字节逐字节匹配，易变内容前移会作废其后全部内容（两阶段唤醒
    /// I1/I2 不变量）。也禁止放进 System：System 是跨唤醒唯一可复用的前缀。
    ///
    /// 默认空实现只适用于「不渲染该区块」的实现；任何包装
    /// `DefaultPromptBuilder` 的实现（如 `FlatPromptBuilder` / A2A / Codex）
    /// **必须显式转发**，否则整段指引会被静默吞掉（Agent 看不到「可以回
    /// NO_REPLY」就只能被迫每轮都答，双向无限往返的起点就在这）。
    fn set_turn_guidance_lines(&mut self, lines: Vec<String>) {
        let _ = lines;
    }

    /// 设置 Agent 可用技能（全量注入，build 时按 tag 分块）
    fn skills(&mut self, skills: &[SkillPo]);

    /// 设置工具失败统计
    fn tool_failures(&mut self, failures: &[(String, u64)]);

    /// 设置用户画像
    fn user_profile(&mut self, user: &UserPo);

    /// 设置项目上下文（消息关联的项目实体摘要）
    fn project_context(&mut self, project: &crate::models::project::Project);

    /// 设置任务上下文（消息关联的任务实体摘要）
    fn task_context(&mut self, task: &crate::models::task::Task);

    /// 设置工作空间上下文（各目录绝对路径 + 语义说明）
    ///
    /// 调用方负责通过 `pkg::paths` 模块提前计算好路径字符串再注入，
    /// trait 保持纯抽象（不依赖 `config` / `paths` / `RequestContext`）。
    ///
    /// # 参数语义
    /// - `default_workspace`：shell_exec / fs_read / fs_write 不传 working_dir 时的默认目录
    /// - `user_home`：用户 HOME 目录（lark-cli/gh-cli/.gitconfig 等自动读写处）
    /// - `user_shared_workspace`：用户级共享区（跨 Agent 协作文件、项目根目录放这里）
    /// - `user_agent_workspace`：有 user+agent 上下文时，Agent 的默认落盘目录（临时工作副本）
    /// - `agent_workspace`：无用户上下文时，Agent 自身工作区（定时任务、记忆沉淀等）
    /// - `project_workspace`：可选，当前 project_id 对应的项目协作工作区（逻辑型 Project 可传 None）
    fn workspace_context(
        &mut self,
        default_workspace: String,
        user_home: String,
        user_shared_workspace: String,
        user_agent_workspace: Option<String>,
        agent_workspace: Option<String>,
        project_workspace: Option<String>,
    ) {
        let _ = (
            default_workspace,
            user_home,
            user_shared_workspace,
            user_agent_workspace,
            agent_workspace,
            project_workspace,
        );
    }

    /// 设置【本体词表】注入视图（design §5.4：词表进 prompt builder 引导图谱规范用词）
    ///
    /// 数据由调用方经 `OntologyDal::load_lexicon_summary` 取得后注入；本 trait
    /// 保持纯抽象（不感知 DAL / RequestContext），本体子系统未初始化时调用方
    /// 直接不调用即可（可选增强，优雅降级不阻断主流程）。
    ///
    /// 默认实现为空（不影响未接词表的 Builder 实现）。
    fn ontology_lexicon(&mut self, lexicon: &common::ontology::OntologyLexiconSummary) {
        let _ = lexicon;
    }

    // ==================== 区块拼装（生命周期定义在 trait，实现按需覆盖） ====================
    //
    // 以下方法定义 Prompt 各区块的拼装能力。`DefaultPromptBuilder`（Local Agent）
    // 提供完整实现；其他 Builder（如 FlatPromptBuilder 走扁平化协议）用不上的
    // 方法继承默认空实现即可，无需逐一声明。

    /// 构建技能区块字符串（神经技能 + 已安装技能）
    ///
    /// 技能按「是否已安装」分块展示在 Prompt 中（技能是方法论，无 API 对应）；
    /// neural 只负责分块置前 + 不可卸载，不负责可见性。
    /// DefaultPromptBuilder 完整实现；外部 Agent 走工具协议层，默认空。
    fn build_skills_sections(&self) -> String {
        String::new()
    }

    /// 构建通用上下文区块：用户画像 + 项目上下文 + 任务上下文 + 工作空间
    ///
    /// 这些字段都是"有值即拼装"，唤醒和沉睡场景逻辑一致。
    /// DefaultPromptBuilder 完整实现；其他 Builder 默认空。
    fn build_common_context_sections(&self) -> String {
        String::new()
    }

    /// 生成【回复规则指引】段落——直接拼入 System 消息末尾
    ///
    /// 明确告诉 Agent 何时用 Final 文本直接回复，何时才用 send_message 工具，
    /// 是解决"简单消息 → 强制检索 → 空结果 → 重试检索 → 365 轮死循环"的核心修复。
    fn build_final_response_guidance(&self) -> String {
        String::new()
    }

    /// 渲染【近期已沉淀记忆】参考区块（沉淀场景专用）
    ///
    /// 这些条目**已完成沉淀**，只作为延续/补充关系的参考线索，不是待处理对象。
    /// 默认实现为空（不影响 awaken / summary 等场景）。
    fn push_settled_reference(&self, _out: &mut String) {}

    /// 渲染【消息链上下文】参考区块（awaken 场景专用）
    ///
    /// 消息链（话题讨论区）的头消息 + 最近几条消息，放在【当前消息】之前。
    /// 默认实现为空（其他 Builder 不渲染此区块）。
    fn push_message_thread(&self, _out: &mut String) {}

    /// 正常唤醒【前序消息】区块渲染（默认空：reflex / settle / summary 不渲染）
    fn push_prior_messages(&self, _out: &mut String) {}

    /// 正常唤醒【相关记忆（摘要）】区块渲染（默认空）
    fn push_memory_recall(&self, _out: &mut String) {}

    /// Awaken 场景的 System 部分：人设 + 技能方法论 + 回复规则指引
    ///
    /// 默认实现为空；由 `build_initial_messages` 等角色分离实现消费。
    fn awaken_system_part(&self) -> String {
        String::new()
    }

    /// Awaken 场景的 User 部分：会话上下文 + 历史 + 当前消息
    ///
    /// 默认实现为空；由 `build_initial_messages` 等角色分离实现消费。
    fn awaken_user_part(&self) -> String {
        String::new()
    }

    /// Phase 2 执行段：追加在 Phase 1 初始消息（seed）之后
    ///
    /// 仅在「复用意图 initial_messages 作为请求前缀」时使用；压缩回环 /
    /// 无 seed 的路径仍走 `build_initial_messages` 重建。默认实现为空。
    fn build_execution_segment(&self) -> String {
        String::new()
    }

    /// 渲染【输入理解结果】参考区块（IntentAnalyze 阶段产出）
    ///
    /// 姿态：反复强调"仅供参考，以你当下判断为准"，避免 Agent 被前置结论带偏。
    /// 若 intent_analysis 为 None → 不渲染任何区块，返回 ""。
    /// 默认实现为空（其他 Builder 不渲染此区块）。
    fn render_intent_analysis_section(&self) -> String {
        String::new()
    }

    /// 渲染【相关知识】区块（思考图 retrieve 节点命中的知识摘要行）
    ///
    /// 重点前置（design §3.2）：检索命中的知识紧随意图区块注入本轮 Prompt。
    /// 命中行为空 → 不渲染任何区块，返回 ""。
    /// 默认实现为空（其他 Builder 不渲染此区块）。
    fn render_retrieved_knowledge_section(&self) -> String {
        String::new()
    }

    /// 渲染【上一轮思考摘要】区块（思考图 discover 回环产出）
    ///
    /// 检索回环的衔接线索：告诉模型上一轮已尝试与已知的结论。
    /// 未注入或空串 → 不渲染任何区块，返回 ""。
    /// 默认实现为空（其他 Builder 不渲染此区块）。
    fn render_prior_thinking_summary_section(&self) -> String {
        String::new()
    }

    /// 构建最终的 Prompt 字符串
    ///
    /// 使用 `&self` 而非 `self`，支持重复构建和 trait object 使用。
    fn build(&self) -> String;

    /// 构建沉淀场景的 Prompt（与 build() 对称）
    ///
    /// 复用已挂载的 system_prompt/skills/user_profile/project_context/task_context/history，
    /// 加上沉淀约束章节（不发消息、只用记忆工具）和待沉淀短期记忆摘要，生成最终模板。
    ///
    /// **只服务「真正的睡觉」**：整理近期未沉淀的短期记忆 → 知识图谱。
    /// 沉淀场景不使用 `current_message`（睡觉没有触发消息），
    /// 主循环上下文压缩走 `compact_context()`，不经过这里。
    ///
    /// `trace_ids` 为本次沉淀所依赖的 trace 列表，写入 prompt 要求 Agent 调用
    /// save_short_term_memory 时填入 trace_ids 字段，保证记忆可追溯。
    ///
    /// 默认实现回退到 build()，仅 DefaultPromptBuilder 真正实现沉淀语义
    /// （Cli/Remote Agent 不参与沉淀，不会走到此分支）。
    fn build_sleep_prompt(&self, pending_memories_summary: &str, trace_ids: &[String]) -> String {
        let _ = (pending_memories_summary, trace_ids);
        self.build()
    }

    /// 构建总结退出场景的 Prompt
    ///
    /// 当思考轮次耗尽时，或正常完成时，用此 prompt 让 Agent 总结当前工作进展、遇到的问题，
    /// 并通过消息工具（send_message 等）或任务工具（update_task_progress 等）
    /// 将总结发送给消息源或记录到 task 中。
    ///
    /// 注：当前 awaken 的轮次耗尽与正常完成两条路径均已改走 `compact_context()`
    /// （压缩本身即一次总结），本方法暂保留以支撑其它总结需求。
    ///
    /// `work_summary` 为当前工作对话的摘要文本。
    /// `total_rounds` 为累计消耗的思考轮次。
    /// `trace_ids` 为本次总结所依赖的 trace 列表，写入 prompt 要求 Agent 调用
    /// save_short_term_memory 时填入 trace_ids 字段，保证记忆可追溯。
    ///
    /// 默认实现回退到 build()，仅 DefaultPromptBuilder 真正实现总结语义。
    fn build_summary_prompt(
        &self,
        work_summary: &str,
        total_rounds: usize,
        trace_ids: &[String],
    ) -> String {
        let _ = (work_summary, total_rounds, trace_ids);
        self.build()
    }

    /// 构建意图分析场景的 Prompt（与 build_sleep_prompt / build 对称）
    ///
    /// 复用已挂载的 system_prompt/tools/skills/history/上下文，
    /// 再拼「意图识别 SOP 五步走 + 执行禁令 + JSON schema 输出约束」专属指令块。
    /// 默认实现回退到 build()，仅 DefaultPromptBuilder 真正实现意图分析语义
    /// （Cli/Remote Agent 不跑此场景，不会走到此分支）。
    fn build_intent_analyze_prompt(&self) -> String {
        self.build()
    }

    /// 注入【输入理解结果】（IntentAnalyze 阶段的产出）
    ///
    /// build() 时会渲染成结构化的"供你参考"区块，放在【当前消息】之前。
    /// 仅 DefaultPromptBuilder 有完整渲染；其他 builder 默认忽略此注入（空函数体）。
    fn intent_analysis(&mut self, _analysis: &IntentAnalysis) {}

    /// 注入意图增量修订入参（上次结论 + 新增输入）
    ///
    /// 仅 DefaultPromptBuilder 在意图分析 Prompt 的**尾部区块**渲染；
    /// System 段与公共上下文段保持不变，保证前缀缓存命中。
    /// 默认实现为空（其他场景不产生修订）。
    fn intent_revision(&mut self, _previous: &IntentAnalysis, _inputs: &[String]) {}

    /// 注入「对话过程中追加的输入」（尾部转向消息）
    ///
    /// 用于意图修订失败 / 预算耗尽时的降级：把新输入尾插到 Prompt 末尾，
    /// 严禁插到 System 前缀之前（会破坏跨唤醒缓存）。
    /// 默认实现为空。
    fn injected_inputs(&mut self, inputs: &[String]) {
        let _ = inputs;
    }

    /// 注入【相关知识】检索命中摘要行（仅 awaken 场景，思考图 retrieve 节点产出）
    ///
    /// 每条一行已截断的摘要，build 时渲染成【相关知识】区块放在意图区块之后。
    /// 空切片不渲染区块。
    /// 默认实现为空（不影响 sleep / summary 等场景）。
    fn retrieved_knowledge(&mut self, hits: &[String]) {
        let _ = hits;
    }

    /// 注入【上一轮思考摘要】（仅 awaken 场景，思考图 discover 回环产出）
    ///
    /// 检索回环的衔接线索：discover 节点对上一轮思考的概括，
    /// build 时渲染成【上一轮思考摘要】区块。
    /// 默认实现为空（不影响 sleep / summary 等场景）。
    fn prior_thinking_summary(&mut self, summary: &str) {
        let _ = summary;
    }

    // ==================== 角色分离版初始消息（供 think_loop 使用） ====================
    //
    // 设计说明：
    //   旧版把整段 Prompt 全部塞进一条 `ChatMessage::User`，等价于 legacy completion 用法。
    //   新版按语义拆为 `ChatMessage::System`（人设/技能/回复规则等系统级约束）
    //   + `ChatMessage::User`（用户画像/对话历史/当前消息等会话上下文），从而让
    //   OpenAI Chat Completions 协议的 function calling 真正发挥作用。
    //
    //   默认实现直接回退到扁平 User 消息，保证 Cli/Remote 等场景零改动。
    //   只有 DefaultPromptBuilder（Local Agent）提供真正的角色拆分实现。

    /// 构建 Awaken 场景的初始消息（System + User 分离）。
    ///
    /// 默认实现：将 `build()` 结果扁平放入单条 User 消息，保证向后兼容。
    fn build_initial_messages(&self) -> Vec<ChatMessage> {
        vec![ChatMessage::user(self.build())]
    }

    /// 构建沉淀（Sleep/Settle）场景的初始消息。
    ///
    /// 默认实现：将 `build_sleep_prompt()` 结果扁平放入单条 User 消息。
    fn build_sleep_initial_messages(
        &self,
        pending_memories_summary: &str,
        trace_ids: &[String],
    ) -> Vec<ChatMessage> {
        vec![ChatMessage::user(
            self.build_sleep_prompt(pending_memories_summary, trace_ids),
        )]
    }

    /// 构建总结（Summary）场景的初始消息。
    ///
    /// 默认实现：将 `build_summary_prompt()` 结果扁平放入单条 User 消息。
    fn build_summary_initial_messages(
        &self,
        work_summary: &str,
        total_rounds: usize,
        trace_ids: &[String],
    ) -> Vec<ChatMessage> {
        vec![ChatMessage::user(self.build_summary_prompt(
            work_summary,
            total_rounds,
            trace_ids,
        ))]
    }

    /// 构建意图分析（IntentAnalyze）场景的初始消息。
    ///
    /// 默认实现：将 `build_intent_analyze_prompt()` 结果扁平放入单条 User 消息。
    fn build_intent_analyze_initial_messages(&self) -> Vec<ChatMessage> {
        vec![ChatMessage::user(self.build_intent_analyze_prompt())]
    }

    /// 构建 Reflex 旁路大脑场景的初始消息。
    ///
    /// `guidance` 是触发本次旁路思考的用户指导正文（已由调用方脱敏 / 截断）；
    /// `fs_path` 是 `fs_write.path`（相对 agent workspace），`source_path` 是
    /// `register_artifact_from_path.source_path`（相对用户维度 agent 根
    /// `users/{uid}/agents/{agent_id}`，带 `work/` 前缀）——同一个固定锚点的
    /// 两种相对写法，提示 Agent 用工具写文件并注册为任务产物。
    /// `project_id` / `task_id` 是进入 reflex 时绑定的会话上下文，直接给产物工具用，
    /// 不必让模型自己找项目。与意图分析同构：公共 System 逐字节复用
    /// `awaken_system_part`，场景指令只追加在 User，保证前缀缓存命中。
    /// 默认实现忽略场景入参，只适用于不渲染 Reflex 区块的 Builder。
    fn build_reflex_initial_messages(&self, _input: ReflexPromptInput<'_>) -> Vec<ChatMessage> {
        vec![ChatMessage::user(self.build())]
    }
}
