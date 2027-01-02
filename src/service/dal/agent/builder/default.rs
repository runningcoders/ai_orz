//! DefaultPromptBuilder——Local Agent 默认 Prompt 构建器
//!
//! 拆分自原 agent.rs（本次文件重构）：承载 [`super::super::AgentDal::prompt_builder`]
//! 默认实现使用的 Prompt 拼装逻辑。统一注入 skills，build() 时按 tag 自动分块：
//!
//! 1. 【Agent 人设】        ← 最稳定
//! 2. 【神经技能】          ← 已安装副本中 tags 含 "neural" 者（出生自带 ⇒ 通常人人有）
//! 3. 【已安装技能】        ← 已安装副本中不含 "neural" 的其余全部（装了就进，无 tag 匹配）
//! 4. 【本体词表】          ← 记忆图谱用词约定，跨会话最稳定（置于易变区块前保前缀缓存）
//! 5. 【用户画像】          ← 随用户变化，对话中相对稳定
//! 6. 【项目上下文】+【任务上下文】 ← 业务上下文，随消息变化
//! 7. 【工作空间与路径约定】 ← 静态路径配置（含仓库 AGENTS.md 引导行）
//! 8. 【输入理解结果】+【相关知识】/【思维方法】/【上一轮思考摘要】+【前序消息】
//!    ← 会话内恒定/阶段相关上下文，置于易变区块前保前缀缓存
//! 9. 【工具失败警告】      ← 低频统计快照
//! 10. 【trace_id + 当前消息】← 每次变化
//!
//! 场景专属 Prompt（沉淀 build_sleep_prompt / 总结 build_summary_prompt / 意图分析
//! build_intent_analyze_prompt）同样按「稳定性递减」排布：完全静态的指令块在前，
//! 每轮变化的 Trace/场景数据统一收尾，保证跨次运行时静态块可命中前缀缓存。
//!
//! 所有区块拼装方法（`build_skills_sections` / `build_common_context_sections` /
//! `render_intent_analysis_section` / `build_final_response_guidance` /
//! `push_settled_reference` / `awaken_system_part` / `awaken_user_part`）
//! 均定义在 [`crate::models::prompt_builder::PromptBuilder`] trait 中，
//! 本实现为其完整实现；其他 Builder（如 FlatPromptBuilder）用不上的方法走 trait 默认空实现。

use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ImagePart};
use crate::models::message::Message;
use crate::models::prompt_builder::{CANCELLED_PRIOR_MARKER, PriorMessageScope, ReflexPromptInput};
use crate::models::skill::SkillPo;
use crate::models::user::UserPo;
use crate::pkg::text_budget::{self, tokens_of};
use crate::pkg::tokens::{estimate_tokens, truncate_to_tokens};
// ==================== Prompt Builder（Local Agent 默认实现） ====================

/// neural tag 常量：标记为神经级别的工具/技能。
///
/// ⚠️ 两侧语义不同，别混用同一句话描述：
/// - 工具侧 = 可达性（工具面 = 绑定 ∪ tag(neural ∪ installed_tags)）；
/// - 技能侧 = 出生自带（`BASE_AGENT_PACKS` 装 neural 包 ⇒ 装所有 neural tag 已发布技能）
///   + 区块置前 + 不可卸载；**不再决定可见性**（可见性 = 是否已安装副本）。
const NEURAL_TAG: &str = "neural";

/// 意图分析区块最多渲染的条目数（**条数**上限，不是 token 预算）
const MAX_INTENT_ITEMS: usize = 10;

/// 「人设自检索」引导（System 稳定前缀内，紧跟核心灵魂记忆之后、技能区之前）
///
/// 为什么要有这一段：soul 只是「我是谁」的骨架，关于这个个体的来历、处事旧例、
/// 对某人的看法大多散在知识图谱里。框架**不做**主动检索——检索词与意图相关，
/// 事前不知道搜什么——改由 Agent 在思考时按情境自己想起；本段只把
/// 「什么时候值得搜 / 怎么搜 / 搜到什么程度」说清楚。
///
/// 前缀缓存：全静态常量（无时间、无会话态、无事件数据），且两阶段共用
/// `awaken_system_part` ⇒ System 逐字节一致，不破 I1。只有 system_prompt 在时
/// 才拼（没有 soul 就没有「自检索人设」这件事）。
const PERSONA_RECALL_HINT: &str = "\
【人设自检索 · 可以这样做】
上面是你的身份与【灵魂设定】——那是「我是谁」的骨架，不是全部的你。关于你这个个体的来历、\
处事旧例、对某人某事的看法，常常散在知识图谱里：用到时自己想起来，比每轮全量塞进来更准。
- 什么时候值得搜（**不是每轮都搜**）：这次回应取决于「我是谁 / 我怎么处事 / 我以前怎么处理过这类事 / \
我怎么看这个人」时——要拿主意、要表态、要判断分寸、要延续自己一贯的做法；\
例行事务（查资料、走流程、报进度）不必专门为「人设」再搜。
- 怎么搜：用 `search_memory` 按情境写 query（如「<你的名字> 处事原则」「对 X 的立场」「上次怎么处理 Y」）；\
可用 tags 收窄（如 `user_context` 是你对某个人的认知），想沿关系展开用 seed_node_ids + traversal_depth；\
命中的是摘要行——要全文用 `query_memory(ids=[...])` 按 `[...]` 内 ID 反查。
- 搜到什么程度：**够用即止**——一两条贴得上的就回来干活，不要为了「更了解自己」反复翻；\
搜不到就按【灵魂设定】本身行事，**不要编造**自己没沉淀过的经历或态度；\
搜到的旧认知与【灵魂设定】冲突时，以【灵魂设定】为准（那是你现在的人格）。
";

/// 同一份 prompt 内三个区块的份额上限之和：编译期自校验（≤ 100%）
///
/// 本体词表（system 前缀）、意图条目、意图摘要**同时出现在同一份 awaken prompt**
/// 里，份额和超 100% 说明份额表被改坏 ⇒ 编译期就炸，不让它静默超限。
/// 条目是逐条上限，故按 `MAX_INTENT_ITEMS` 条取上界。
const _: () = assert!(
    text_budget::share::LEXICON_PROMPT_BP
        + text_budget::share::INTENT_ITEM_BP * MAX_INTENT_ITEMS as u32
        + text_budget::share::INTENT_SUMMARY_BP
        <= text_budget::share::BASIS
);

/// 「已取消消息」引导（【前序消息】区块头，**条件追加**）
///
/// 只在本轮前序消息里真的有带 `CANCELLED_PRIOR_MARKER` 标记的条目时才拼：
/// builder 侧按条目前缀自判（等价于一个「含已取消消息」信号——不必给
/// `PriorMessages` 加字段，也不必改 `PromptBuilder::prior_messages` 签名，
/// flat / intent 透传零改动）。无取消消息时区块与改动前逐字节一致，不回归。
///
/// 全静态文案：两阶段共用 base，不破 I1/I2 前缀不变量。
const PRIOR_CANCELLED_HINT: &str = "\
【已取消的消息】前序消息里带〔用户已取消〕标记的条目，是用户中途叫停的那一轮：\
该消息已作废、不需要处理，也不代表你现在要做的事。那一轮若留有取消说明，\
会写明停在哪、当时还有哪些工具或进程在后台运行（PID、命令、日志路径）。\
若你当前的工作与它相关，可按需自行处理：用 shell_status 查看进度、\
用 shell_kill 终止；判断没有影响就照常继续，也可以直接忽略。由你自行按需判断。\n\n";

/// 默认 Prompt 构建器（Local Agent 使用）
///
/// 统一注入 skills，build() 时按 tag 自动分块拼装：
///
/// 1. 【Agent 人设】        ← 最稳定
/// 2. 【神经技能】          ← 已安装副本中 tags 含 "neural" 者（出生自带 ⇒ 通常人人有）
/// 3. 【已安装技能】        ← 已安装副本中不含 "neural" 的其余全部（装了就进，无 tag 匹配）
/// 4. 【本体词表】          ← 记忆图谱用词约定，跨会话最稳定（置于易变区块前保前缀缓存）
/// 5. 【用户画像】          ← 随用户变化，对话中相对稳定
/// 6. 【项目上下文】+【任务上下文】 ← 业务上下文，随消息变化
/// 7. 【工作空间与路径约定】 ← 静态路径配置（含仓库 AGENTS.md 引导行）
/// 8. 【输入理解结果】+【相关知识】/【思维方法】/【上一轮思考摘要】+【前序消息】
///    ← 会话内恒定/阶段相关上下文，置于易变区块前保前缀缓存
/// 9. 【工具失败警告】      ← 低频统计快照
/// 10. 【trace_id + 当前消息】← 每次变化
///
/// 技能区块的判据是「**Agent 是否已安装该副本**」，不是 tag 匹配：
/// `self.skills` 已经是 Agent 私有技能副本池（`resolve_agent_skills`：author_id =
/// agent_id，排除 Expired 与共享库正式发布版根技能），**安装动作本身已完成挑选**，
/// 加载侧不需要再用「tags ∩ (roles ∪ 已装包 tag)」二次兜底——那是早期「没有安装
/// 过程」时的遗留做法，会让「装了包却不进 Prompt」这类静默故障有机可乘。
/// `neural` 只决定**分块置前**（静态块稳定 ⇒ 保前缀缓存）与不可卸载，不决定可见性。
///
/// 工具信息传递路径：
/// - 工具列表（name/description/parameters）→ OpenAI tools API 字段（协议层）
/// - Prompt 文本层不再包含任何工具描述（工具调用对模型透明，由 awakening 层根据 control_mode 分发）
///
/// build_sleep_prompt() 与 build() 对称，复用稳定区块（人设 + 技能 + 词表 + 画像 + 项目/任务 + 工作空间；
/// 不含工具失败警告与当前消息），
/// 加上沉淀约束章节 + 待沉淀记忆摘要，用于 sleep_and_settle 场景。
#[derive(Debug, Clone, Default)]
pub struct DefaultPromptBuilder {
    /// 本次思考的 Trace ID
    current_trace_id: Option<String>,
    /// Agent 人设 / System Prompt
    system_prompt: Option<String>,
    /// 用户画像信息（仅客服类 Agent 使用）
    user_profile: Option<String>,
    /// 项目上下文摘要（消息关联的项目实体，有值即拼装）
    project_context: Option<String>,
    /// 任务上下文摘要（消息关联的任务实体，有值即拼装）
    task_context: Option<String>,
    /// provider 上下文容量（token）：由 domain 工厂在 `prompt_builder()` 里注入，
    /// 供按占比派生的区块预算使用（词表注入 / 意图区块）。None = 未配置 ⇒ 不裁。
    context_capacity_tokens: Option<u64>,
    /// 后续正式执行阶段的思考强度配置基准（仅意图分析 Prompt 尾部区块渲染；
    /// 由 `RuntimeDomainImpl::prompt_builder` 工厂从 `agent.brain` 统一注入）
    thinking_intensity_base: Option<common::enums::ThinkingIntensity>,
    /// 近期已沉淀记忆参考条目（仅沉淀场景，已完成沉淀，不作为待处理对象）
    settled_reference: Vec<String>,
    /// 上一轮工作压缩结果（仅 awaken 场景，压缩后由框架直接注入）
    compacted_context: Option<String>,
    /// 更早的记忆参考条目（仅 awaken 场景，压缩后的轮次补充连续性）
    past_memories: Vec<String>,
    /// 前序消息参考条目（正常唤醒统一入口：链内或同会话最近 N 条）
    prior_messages: Vec<String>,
    /// 前序消息取数口径（决定提示词文案）
    prior_scope: PriorMessageScope,
    /// 最早一条前序消息的时间（毫秒），供 `list_messages(before_timestamp)` 前翻
    prior_oldest_ts_ms: Option<i64>,
    /// 相关记忆（摘要）渲染行（正常唤醒：按当前消息语义召回）
    memory_recall: Vec<String>,
    /// 当前用户消息
    current_message: Option<String>,
    /// 当前消息视觉图像 parts（仅 awaken 场景：awakening 预解析注入，
    /// build_initial_messages 时升级当前 User 消息为 UserMultimodal；历史零注入）
    vision_parts: Vec<ImagePart>,
    /// 当前消息【资源上下文】详情行（仅 awaken 场景：awakening 预解析双产出注入）
    resource_context_lines: Vec<String>,
    /// 本轮动态指引行（回复仲裁 + 协作压力）：渲染为 User 消息末尾的独立尾部区块
    ///
    /// 与 `resource_context_lines` 严格分流——这些内容每轮都可能变化，
    /// 混入稳定区块会作废其后全部 prefix cache 命中（I1/I2）。
    turn_guidance_lines: Vec<String>,
    /// 技能（全量，build 时按 tag 分块）
    skills: Vec<SkillPo>,
    /// 工具失败统计：(工具名称, 失败次数)
    tool_failures: Vec<(String, u64)>,
    /// 意图分析结果（IntentAnalyze 阶段产出），供 build() 时渲染参考区块使用
    pub intent_analysis: Option<crate::models::intent_analysis::IntentAnalysis>,
    /// 检索命中知识摘要行（仅 awaken 场景：思考图 retrieve 节点产出，重点前置）
    retrieved_knowledge_lines: Vec<String>,
    /// 上一轮思考摘要（仅 awaken 场景：思考图 discover 回环产出的衔接线索）
    prior_thinking_summary: Option<String>,
    /// 意图增量修订入参（上次结论 + 新增输入，仅修订 Prompt 尾部区块使用）
    intent_revision: Option<(crate::models::intent_analysis::IntentAnalysis, Vec<String>)>,
    /// 对话过程中追加的输入（尾部转向消息）
    injected_inputs: Vec<String>,
    /// 工作空间上下文：默认工作目录
    workspace_default: Option<String>,
    /// 工作空间上下文：用户 HOME 目录
    workspace_user_home: Option<String>,
    /// 工作空间上下文：用户级共享区
    workspace_user_shared: Option<String>,
    /// 工作空间上下文：Agent 为该用户工作的默认落盘目录
    workspace_user_agent: Option<String>,
    /// 工作空间上下文：Agent 自身工作区
    workspace_agent: Option<String>,
    /// 工作空间上下文：当前项目协作工作区（逻辑型 Project 为 None）
    workspace_project: Option<String>,
    /// 本体词表注入视图（记忆图谱用词约定；None = 本体子系统未初始化，跳过注入）
    ontology_lexicon: Option<common::ontology::OntologyLexiconSummary>,
    /// 外包模式：不注入指向内部工具（get_skill / read_file / shell 等）的操作引导
    contract_mode: bool,
}

impl DefaultPromptBuilder {
    /// 创建空的 Builder
    pub fn new() -> Self {
        Self::default()
    }

    /// 切换外包模式（仅外部 Agent 的 FlatPromptBuilder 开启）
    pub(crate) fn set_contract_mode(&mut self, on: bool) {
        self.contract_mode = on;
    }

    /// 技能是否为神经技能（tags 含 "neural"）
    fn is_neural_skill(skill: &SkillPo) -> bool {
        skill.parse_tags().iter().any(|t| t == NEURAL_TAG)
    }

    /// 构建技能区块字符串（外包模式只给方法论摘要，不提内部工具）
    fn build_skills_section(&self, title: &str, skills: &[&SkillPo]) -> String {
        if skills.is_empty() {
            return String::new();
        }
        let mut s = if self.contract_mode {
            format!("【{}】（以下是技能索引摘要，仅供方法论参考）\n", title)
        } else {
            format!(
                "【{}】（以下是技能索引摘要，需要某技能的完整内容时，用 get_skill 工具传入对应 id 即可读取全文；更新自己的副本用 update_skill。\
                 技能除根 skill.md 外还可能带脚本/模板等附件：用 list_skill_files 取到路径后，\
                 用 read_file 工具按需读、用 shell 工具按路径执行——附件内容不通过接口返回）\n",
                title
            )
        };
        for skill in skills {
            s.push_str(&skill.to_prompt_summary());
            s.push('\n');
        }
        s.push('\n');
        s
    }

    /// 渲染【本体词表】区块（design §5.4：词表进 prompt builder 引导图谱规范用词）
    ///
    /// 裁剪优先级 = [`OntologyLexiconSummary`] 字段顺序：关系词 > 实体类 >
    /// 属性定义 > 同义样例——高优先级段落装入后，剩余预算才轮到低优先级段落；
    /// 同段内逐词条贪心装入，装不下即停。每段享有「段首保底」：只要
    /// header + 首行装得下就一定露脸，装不下才整段让位。
    fn build_lexicon_section(
        lexicon: Option<&common::ontology::OntologyLexiconSummary>,
        budget_tokens: Option<usize>,
    ) -> String {
        let Some(lexicon) = lexicon.filter(|l| !l.is_empty()) else {
            return String::new();
        };
        let mut s = String::from(
            "【本体词表】（记忆图谱用词约定：节点类型从「实体类」取词、关系从「关系词」取词，\
             额外事实优先落成「属性定义」里的属性而不是新建节点；同义说法写入后自动归并到\
             规范词；词表不贴切时可自拟，语义准确 > 用词规范）\n",
        );
        let mut used = estimate_tokens(&s);
        let mut truncated = false;

        // 关系词 > 实体类（行形态同为 LexiconTermSummary）
        for (title, terms) in [
            ("关系词（图谱边类型）", &lexicon.relation_types),
            ("实体类（图谱节点类型）", &lexicon.classes),
        ] {
            if truncated {
                break;
            }
            truncated |= push_budgeted_section(
                &mut s,
                &mut used,
                budget_tokens,
                &format!("{}：\n", title),
                terms.iter().map(|t| {
                    format!(
                        "- {}（{}）：{}\n",
                        t.term_key, t.display_name, t.description
                    )
                }),
            );
        }

        // 属性定义（行形态自带写侧约束：类型 / 基数 / 载体 / 取值）
        if !truncated {
            truncated |= push_budgeted_section(
                &mut s,
                &mut used,
                budget_tokens,
                "属性定义（挂在节点或关系上的键值对，方括号内是写值约束）\n",
                lexicon.properties.iter().map(|p| p.to_prompt_line()),
            );
        }

        // 同义样例（最低优先级：任何段落触发裁剪即整体让位）
        if !truncated {
            truncated |= push_budgeted_section(
                &mut s,
                &mut used,
                budget_tokens,
                "同义映射（以下说法写入后自动归并到规范词）\n",
                lexicon
                    .synonyms
                    .iter()
                    .map(|syn| format!("- 「{}」→ {}\n", syn.raw_term, syn.target_key)),
            );
        }

        if truncated {
            s.push_str("（词表超出注入预算，低优先级词条已裁剪）\n");
        }
        s.push('\n');
        s
    }

    /// 行动前的「读技能」提醒：拼在【当前消息】之后、模型动手之前。
    ///
    /// 为什么单独加这一句：技能正文是**按需加载**的（Prompt 里只有一行摘要、全文要
    /// Agent 自己 `get_skill` 取）。实测全库 trace 里 get_skill / search_skill 等技能类
    /// 工具调用次数为 **0**——「记忆认知」技能明写「写记忆、建图谱或检索记忆前必读全文」，
    /// 而 save_short_term_memory 调了 2800+ 次，一次全文都没读。
    ///
    /// 说明触发条件写得再清楚也没用：模型在行动时刻不会回头扫第 2/3 区块的技能区。
    /// 这句把提醒从**信息区**挪到**决策点**。仅当有技能时拼装——没技能时提醒读技能
    /// 是无意义的噪声，还会让「请回复」的收尾格式分叉。
    fn skill_recall_nudge(&self) -> String {
        if self.contract_mode || self.skills.is_empty() {
            return String::new();
        }
        "\n\n【动手前 · 先看技能】上面技能区每条都标了「⚠️ 读全文的时机」：\
         命中任一条就先用 get_skill(技能 id) 读它的全文再动手——\
         全文里有此刻该用的操作口径，只凭摘要容易按自己的习惯蛮干。\n"
            .to_string()
    }

    /// 渲染本轮动态指引的 append-only 尾部区块
    ///
    /// 行文本由产出方（`ReplyObligation` / `collaboration_pressure`）自带标题
    /// 与话术，这里只补换行、不改文案，保证「行为动作 + 配套提示词」继续由
    /// 各自组件一处维护。位置固定在当前消息 / 尾插输入 / 技能提醒**之后**，
    /// 其后只剩收尾指令——每轮变化的数值不切割任何稳定区块，跨唤醒可复用的
    /// 前缀保持最长。
    fn render_turn_guidance_block(&self) -> String {
        if self.turn_guidance_lines.is_empty() {
            return String::new();
        }
        let mut s = String::from("\n\n");
        for line in &self.turn_guidance_lines {
            s.push_str(line);
            s.push('\n');
        }
        s
    }

    /// 收尾指令：有本轮指引时明确给出「可以不回」，否则维持原有「请回复：」
    ///
    /// 老文案「请回复：」本身就在替 Agent 假设「必须回」，与回复仲裁区块的
    /// NO_REPLY 出口相互矛盾；只在注入指引的跨 Agent 轮替换，用户 ↔ Agent
    /// 主流路径的 Prompt 逐字节不变。
    fn reply_tail(&self) -> &'static str {
        if self.turn_guidance_lines.is_empty() {
            "\n\n请回复："
        } else {
            "\n\n请输出本轮结果（无需回复时只输出 NO_REPLY）："
        }
    }
}

/// 按预算装入一个词表段落：段首（header + 首行）装不下则整段让位
///
/// 返回是否触发裁剪（触发后调用方应停止渲染更低优先级段落）。段首保底的
/// 意义在于：低优先级段落不会被高优先级段落的局部超长静默吞掉——只要还能
/// 挤出 header + 一行的空间，该段至少露脸一行 + 段落标题。
fn push_budgeted_section(
    s: &mut String,
    used: &mut usize,
    budget_tokens: Option<usize>,
    header: &str,
    lines: impl Iterator<Item = String>,
) -> bool {
    let mut lines = lines.peekable();
    let first_tokens = match lines.peek() {
        // 空段：没有首行就没有「段首保底」可言，直接让位
        None => return false,
        Some(first) => estimate_tokens(first),
    };
    let Some(budget) = budget_tokens else {
        // 容量未配 ⇒ 不裁（不猜兜底值），整段照装
        s.push_str(header);
        *used += estimate_tokens(header);
        for line in lines {
            *used += estimate_tokens(&line);
            s.push_str(&line);
        }
        return false;
    };
    // 段首（header + 首行）都装不下 → 本段整体让位
    if *used + estimate_tokens(header) + first_tokens > budget {
        return true;
    }
    s.push_str(header);
    *used += estimate_tokens(header);
    for line in lines {
        let line_tokens = estimate_tokens(&line);
        if *used + line_tokens > budget {
            return true;
        }
        s.push_str(&line);
        *used += line_tokens;
    }
    false
}

/// 按 token 预算截断一行内容（`None` ⇒ 不裁）
fn clip_to_tokens(s: &str, budget: Option<usize>) -> String {
    match budget {
        Some(b) => truncate_to_tokens(s, b, "…"),
        None => s.to_string(),
    }
}

/// 实现 PromptBuilder trait
impl crate::models::prompt_builder::PromptBuilder for DefaultPromptBuilder {
    fn set_context_capacity_tokens(&mut self, capacity: Option<u64>) {
        self.context_capacity_tokens = capacity;
    }

    fn set_thinking_intensity_base(&mut self, base: Option<common::enums::ThinkingIntensity>) {
        self.thinking_intensity_base = base;
    }

    fn current_trace_id(&mut self, trace_id: &str) {
        self.current_trace_id = Some(trace_id.to_string());
    }

    fn system_prompt(&mut self, agent: &Agent) {
        self.system_prompt = Some(agent.to_system_prompt());
    }

    fn settled_reference(&mut self, items: &[String]) {
        self.settled_reference.extend_from_slice(items);
    }

    fn compacted_context(&mut self, summary: &str) {
        self.compacted_context = Some(summary.to_string());
    }

    fn past_memories_reference(&mut self, items: &[String]) {
        self.past_memories.extend_from_slice(items);
    }

    fn prior_messages(
        &mut self,
        items: &[String],
        scope: PriorMessageScope,
        oldest_ts_ms: Option<i64>,
    ) {
        self.prior_messages.clear();
        self.prior_messages.extend_from_slice(items);
        self.prior_scope = scope;
        self.prior_oldest_ts_ms = oldest_ts_ms;
    }

    fn memory_recall(&mut self, items: &[String]) {
        self.memory_recall.clear();
        self.memory_recall.extend_from_slice(items);
    }

    fn current_message(&mut self, message: &Message) {
        let label = match message.po.message_type {
            common::enums::MessageType::ToolCallResult => "【工具执行结果】",
            common::enums::MessageType::ToolCallRequest => "【工具调用请求】",
            common::enums::MessageType::ConfirmRequest => "【确认请求】",
            common::enums::MessageType::ConfirmResponse => "【确认回复】",
            common::enums::MessageType::TaskAssignment => "【任务分配通知】",
            common::enums::MessageType::TaskCompleted => "【任务完成回执】",
            common::enums::MessageType::TaskPendingReview => "【任务待验收知会】",
            common::enums::MessageType::AgentNotify => "【Agent 知会通知】",
            common::enums::MessageType::ScheduleTrigger => "【日程触发通知】",
            _ => "【当前消息】",
        };
        let mut body = format!("{}\n{}", label, message.to_prompt());

        // @ 提及的简单增强：从消息正文解析出 @ 提及的实体，作为当前消息的上下文补充。
        // 仅做纯文本解析（不查 DAL），让被 @ 的 Agent 先看到「提到了谁/什么」，
        // 并提示其在需要详情时自行调用对应查询工具。后续若要注入实时详情再重构。
        let mentions: Vec<common::mention::ResolvedMention> =
            common::mention::extract_mentions_with_text(message.content())
                .into_iter()
                .map(|(m, name)| common::mention::ResolvedMention {
                    kind: m.kind,
                    id: m.id,
                    name,
                    summary: None,
                })
                .collect();
        if !mentions.is_empty() {
            body.push_str("\n\n【提及上下文】\n");
            body.push_str(
                "本条消息通过 @ 提及了以下实体，供你参考（它们是上下文补充、不是待办，\
                 按正文意图处理即可，无需专门回复它们）：\n",
            );
            for m in &mentions {
                body.push_str(&format!("- {}「{}」({})\n", m.kind_label(), m.name, m.id));
            }
            body.push_str(
                "\n如需在回复或执行中引用这些实体的详细资料（如角色、状态、描述），\
                 请调用对应的查询工具获取，不要凭空猜测。",
            );
        }

        // 【资源上下文】（批1 预埋落点 L270-310，批4 实装）：当前消息旁路附件+协议引用
        // 的文本级实时详情，与 vision parts 同一次预解析双产出注入。
        // 仅新增区块：【提及上下文】既有行为零改动。
        if !self.resource_context_lines.is_empty() {
            body.push_str("\n\n【资源上下文】\n");
            body.push_str(
                "本条消息引用了以下资源（详情供参考，需要完整内容时用对应查询工具获取）：\n",
            );
            for line in &self.resource_context_lines {
                body.push_str("- ");
                body.push_str(line);
                body.push('\n');
            }
        }

        self.current_message = Some(body);
    }

    fn set_current_message_vision(&mut self, images: Vec<ImagePart>) {
        self.vision_parts = images;
    }

    fn set_resource_context_lines(&mut self, lines: Vec<String>) {
        self.resource_context_lines = lines;
    }

    fn set_turn_guidance_lines(&mut self, lines: Vec<String>) {
        self.turn_guidance_lines = lines;
    }

    fn skills(&mut self, skills: &[SkillPo]) {
        self.skills.extend_from_slice(skills);
    }

    fn tool_failures(&mut self, failures: &[(String, u64)]) {
        self.tool_failures.extend_from_slice(failures);
    }

    fn user_profile(&mut self, user: &UserPo) {
        self.user_profile = Some(user.to_basic_info_prompt());
    }

    fn project_context(&mut self, project: &crate::models::project::Project) {
        self.project_context = Some(project.to_prompt_summary());
    }

    fn task_context(&mut self, task: &crate::models::task::Task) {
        self.task_context = Some(task.to_prompt_summary());
    }

    fn workspace_context(
        &mut self,
        default_workspace: String,
        user_home: String,
        user_shared_workspace: String,
        user_agent_workspace: Option<String>,
        agent_workspace: Option<String>,
        project_workspace: Option<String>,
    ) {
        self.workspace_default = Some(default_workspace);
        self.workspace_user_home = Some(user_home);
        self.workspace_user_shared = Some(user_shared_workspace);
        self.workspace_user_agent = user_agent_workspace;
        self.workspace_agent = agent_workspace;
        self.workspace_project = project_workspace;
    }

    fn ontology_lexicon(&mut self, lexicon: &common::ontology::OntologyLexiconSummary) {
        self.ontology_lexicon = Some(lexicon.clone());
    }

    // ==================== 区块拼装（DefaultPromptBuilder 完整实现；其他 Builder 走 trait 默认空实现）====================

    /// 构建技能区块（神经技能 + 已安装技能）
    ///
    /// 工具列表和调用规范都不再出现在 Prompt 中：
    /// - 工具列表（name/description/parameters）通过 OpenAI tools API 协议层传递
    /// - Manual 工具调用对模型透明（awakening 层根据 control_mode 分发执行）
    ///
    /// 技能仍进 Prompt（技能是方法论，无 API 对应），**判据只有「是否安装」**：
    /// `self.skills` 已是 Agent 私有副本池，装上即在这里，因此两个区块合起来就是全量，
    /// 不存在「装了却隐藏」的技能。
    fn build_skills_sections(&self) -> String {
        let mut result = String::new();

        // 神经技能（tags 含 "neural"）：分块置前，构成稳定前缀
        //
        // ⚠️ neural 只剩两个特殊语义：**区块置前**（静态块，保前缀缓存）与
        // **不可卸载**（卸载保护见 uninstall_skill_pack）；**不再决定可见性**——
        // 可见性由「是否已安装副本」决定，与其他技能同判据。
        let mut neural_skills: Vec<_> = self
            .skills
            .iter()
            .filter(|s| Self::is_neural_skill(s))
            .collect();
        // 技能区块位于 System 前缀，渲染顺序必须与 DB 的 updated_at 排序解耦：
        // 否则任何一次技能更新（自我进化 / 重装 / 改描述）都会重排整块，
        // 该 Agent 后续所有唤醒的 System 前缀缓存一起作废。按 name + id 排，
        // 兼作同一秒 updated_at 并列时的稳定 tie-break。
        neural_skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        result.push_str(&self.build_skills_section("神经技能", &neural_skills));

        // 已安装技能（其余全部）：**装了就进**，不再用 tags 二次匹配
        //
        // 历史做法（已废弃）：`tags ∩ (roles ∪ installed_tags ∪ installed_skill_packs)`。
        // 那是「没有安装过程」年代的兜底，如今安装链路（install_skill_to_agent /
        // install_skill_pack / 入职预装）已经完成了挑选，再按 tag 过滤只会制造
        // 「装了包却不进 Prompt」的静默故障。
        let mut installed_skills: Vec<_> = self
            .skills
            .iter()
            .filter(|s| !Self::is_neural_skill(s))
            .collect();
        installed_skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        result.push_str(&self.build_skills_section("已安装技能", &installed_skills));

        result
    }

    /// 构建通用上下文区块：本体词表 + 用户画像 + 项目上下文 + 任务上下文
    ///
    /// 这些字段都是"有值即拼装"，唤醒和沉睡场景逻辑一致：
    /// - ontology_lexicon：记忆图谱用词约定（design §5.4，三场景共用一处挂载）。
    ///   置于区块最前：词表跨会话几乎不变，而任务上下文每轮变化，
    ///   前移使其落入稳定前缀，任务进度更新不会作废词表的前缀缓存复用
    /// - user_profile：认知是具身的，Agent 需知道"自己是谁"
    /// - project_context / task_context：场景化上下文，沉淀出的经验自带场景标签
    fn build_common_context_sections(&self) -> String {
        let mut s = String::new();
        // 本体词表（记忆图谱用词约定）：有词表数据即拼装，awaken / settle / intent_analyze 三场景共用；
        // 置于最前以保 Prompt 前缀缓存（任务上下文每轮变动不影响词表命中）
        s.push_str(&Self::build_lexicon_section(
            self.ontology_lexicon.as_ref(),
            tokens_of(
                self.context_capacity_tokens,
                text_budget::share::LEXICON_PROMPT_BP,
            ),
        ));
        if let Some(profile) = &self.user_profile {
            s.push_str("【用户画像】\n");
            s.push_str(profile);
            s.push_str("\n\n");
        }
        if let Some(project) = &self.project_context {
            s.push_str(project);
            s.push('\n');
        }
        if let Some(task) = &self.task_context {
            s.push_str(task);
            s.push('\n');
            // 记忆聚焦提示：当有任务上下文时，提示 Agent 可用 task_id 过滤记忆
            s.push_str("【记忆聚焦提示】\n");
            s.push_str("如需聚焦当前任务的记忆，可用 query_memory / search_memory 的 task_id 参数过滤；默认历史记忆是跨任务全局取最近若干条。\n\n");
        }
        if let Some(workspace_default) = &self.workspace_default {
            s.push_str("【工作空间与路径约定】\n");
            s.push_str("【默认工作目录】\n");
            s.push_str(&format!(
                "- {}（shell_exec / fs_read / fs_write 不传 working_dir 时自动使用此目录）\n\n",
                workspace_default
            ));
            s.push_str("【可用目录（全部为绝对路径）】\n");
            if let Some(user_home) = &self.workspace_user_home {
                s.push_str(&format!("- 用户 HOME 目录：{}（lark-cli/gh-cli/.gitconfig/.ssh 等自动读写处，不要直接写这里的业务文件）\n", user_home));
            }
            if let Some(user_shared) = &self.workspace_user_shared {
                s.push_str(&format!("- 用户共享区：{}（跨 Agent 协作放这里；多 Agent 接力的项目根在 {}/projects/<project_id>/）\n", user_shared, user_shared));
            }
            if let Some(user_agent) = &self.workspace_user_agent {
                s.push_str(&format!("- Agent 默认工作区：{}（无明确项目时的临时工作副本、草稿文件放这里；不要把跨 Agent 共享文件写这里）\n", user_agent));
            }
            if let Some(agent) = &self.workspace_agent {
                s.push_str(&format!("- Agent 自身工作区：{}（无用户上下文的自主行为，如定时任务/记忆沉淀，使用此目录）\n", agent));
            }
            if let Some(project) = &self.workspace_project {
                s.push_str(&format!("- 当前项目协作工作区：{}（克隆仓库、共享编辑文件、多 Agent 同时访问同一项目时优先用这里；逻辑型 Project 可忽略，用 Agent 默认工作区即可）\n", project));
            }
            s.push('\n');
            s.push_str("【fs_read / fs_write / shell_exec 的 path 参数说明】\n");
            s.push_str(&format!("- 相对路径均以 base_data_path（即 {} 的父目录链，结合默认工作目录解释）为锚点解析；建议一律传绝对路径，避免歧义\n", workspace_default));
            if self.workspace_user_agent.is_some() {
                s.push_str("- 传用户的临时请求产物 → 优先写 workspace_user_agent（若有）\n");
            }
            if self.workspace_user_shared.is_some() || self.workspace_project.is_some() {
                s.push_str("- 传跨 Agent 共享/项目级文件 → 写 workspace_user_shared 或 workspace_project（若有）\n");
            }
            s.push_str("- 不要将业务产物写入 workspace_user_home 下的配置子目录（.config/、.ssh/、.lark-cli/ 等）\n");
            // AGENTS.md 引导：静态一行、不读文件、不依赖任务内容（两阶段 base 逐字节一致）
            s.push_str("- 若在代码仓库内工作，动手前先读仓库根的 AGENTS.md（不存在则忽略）。\n");
            s.push('\n');
        }
        s
    }

    /// 意图分析扁平 Prompt（仅供 Trace / 调试；模型实际读的是 initial_messages）
    fn build_intent_analyze_prompt(&self) -> String {
        format!(
            "{}\n\n{}{}",
            self.awaken_system_part(),
            self.awaken_user_part(),
            intent_analyze_tail(self)
        )
    }

    /// 渲染【输入理解结果】参考区块（Task 4：完整实现 + 严格截断规则）
    ///
    /// 姿态：反复强调"仅供参考，以你当下判断为准"，避免 Agent 被前置结论带偏。
    ///
    /// 截断规则（防止 Prompt 过长超 token，CRITICAL）：
    /// - key_terms / resolutions / retrieved_context / related_skills / need_clarification：
    ///   每项最多 150 字符，每个数组最多 10 项，超出 "... 及 N 项已省略"
    /// - summary：最多 800 字符
    ///
    /// 若 intent_analysis 为 None → 不渲染任何区块，返回 ""
    fn render_intent_analysis_section(&self) -> String {
        let ia = match &self.intent_analysis {
            None => return String::new(),
            Some(ia) if ia.intent_type.is_empty() && ia.summary.is_empty() => return String::new(),
            Some(ia) => ia,
        };

        // 逐条 / 摘要的预算都按上下文容量的占比派生（容量未配 ⇒ 不裁）
        let item_budget = tokens_of(
            self.context_capacity_tokens,
            text_budget::share::INTENT_ITEM_BP,
        );
        let summary_budget = tokens_of(
            self.context_capacity_tokens,
            text_budget::share::INTENT_SUMMARY_BP,
        );

        let format_array =
            |items: &[String], prefix_icon: &str, _omit_msg: &str| -> (String, bool) {
                let mut s = String::new();
                let display = items.iter().take(MAX_INTENT_ITEMS);
                let count = items.len();
                for item in display {
                    s.push_str(&format!(
                        "{} {}\n",
                        prefix_icon,
                        clip_to_tokens(item, item_budget)
                    ));
                }
                let omitted = count > MAX_INTENT_ITEMS;
                if omitted {
                    let n = count - MAX_INTENT_ITEMS;
                    s.push_str(&format!("... 及 {} 项已省略\n", n));
                }
                (s, omitted)
            };

        let need_clarify = !ia.need_clarification.is_empty();

        let mut s = String::new();
        if need_clarify {
            s.push_str("## 【输入理解结果 · 仅供参考】 ⚠️\n\n");
        } else {
            s.push_str("## 【输入理解结果 · 仅供参考】\n\n");
        }
        s.push_str("> 说明：以下内容是上一阶段「审题阶段」自动预分析得出的理解摘要，仅供你正式执行时参考。\n");
        s.push_str(
            "> 若你当下重新判断后发现不一致，请**以你当下的理解为准**，不要被以下内容束缚。\n\n",
        );

        if !ia.intent_type.is_empty() {
            s.push_str(&format!(
                "🎯 **意图类型**：{}（置信度 {:.2}%）\n\n",
                ia.intent_type,
                ia.confidence * 100.0
            ));
        }

        if !ia.key_terms.is_empty() {
            s.push_str("🔑 **关键词抽取**：\n");
            let (content, _) = format_array(&ia.key_terms, "-", "关键词");
            s.push_str(&content);
            s.push('\n');
        }

        if !ia.resolutions.is_empty() {
            s.push_str("🧩 **指代消歧结果**：\n");
            let (content, _) = format_array(&ia.resolutions, "-", "消歧结果");
            s.push_str(&content);
            s.push('\n');
        }

        if !ia.retrieved_context.is_empty() {
            s.push_str("📚 **最相关知识集合**（上一阶段按本体检索后精选，直接可用）：\n");
            let (content, _) = format_array(&ia.retrieved_context, "-", "知识");
            s.push_str(&content);
            s.push('\n');
        }

        if !ia.related_skills.is_empty() {
            s.push_str(
                "🛠️ **相关技能集合**（上一阶段精选，Phase 2 可按需 `get_skill` 读全文）：\n",
            );
            let (content, _) = format_array(&ia.related_skills, "-", "技能");
            s.push_str(&content);
            s.push('\n');
        }

        if need_clarify {
            s.push_str("⚠️ **建议向用户澄清的问题**（上一阶段判断存在歧义）：\n");
            let (content, _) = format_array(&ia.need_clarification, "❓", "澄清问题");
            s.push_str(&content);
            s.push('\n');
        }

        if !ia.summary.is_empty() {
            s.push_str(&format!(
                "💡 **一句话理解总结**：{}\n\n",
                clip_to_tokens(&ia.summary, summary_budget)
            ));
        }

        s.push_str("---\n\n");
        s
    }

    /// 渲染【相关知识】区块（思考图 retrieve 节点命中的知识摘要行）
    ///
    /// 重点前置（design §3.2）：检索命中的知识紧随意图区块注入，让模型带着
    /// 相关背景动手。命中行为空 → 不渲染任何区块，返回 ""。
    fn render_retrieved_knowledge_section(&self) -> String {
        if self.retrieved_knowledge_lines.is_empty() {
            return String::new();
        }
        let mut s = String::new();
        s.push_str("【相关知识】\n");
        s.push_str("以下是本轮按你的意图检索命中的知识（仅供参考，以你当下判断为准）：\n");
        s.push_str("带 [索引] 前缀的行只有元信息与摘要：需要完整内容用 query_memory(ids=[...]) 按 id 反查，需要知识节点的关联边用 search_memory(seed_node_ids=[节点id], traversal_depth=1) 沿图展开。\n");
        s.push_str("[关系 id] 行给出两端节点 id（可直接作 seed_node_ids 继续展开），边本身也可用 query_memory(ids=[边id]) 反查；两端都已在本区块时这条关系才是闭环的。\n");
        for line in &self.retrieved_knowledge_lines {
            s.push_str("- ");
            s.push_str(line);
            s.push('\n');
        }
        s.push('\n');
        s
    }

    /// 渲染【上一轮思考摘要】区块（思考图 discover 回环产出的衔接线索）
    ///
    /// 告诉模型上一轮已尝试与已知的结论，避免重复劳动。
    /// 未注入或空串 → 不渲染任何区块，返回 ""。
    fn render_prior_thinking_summary_section(&self) -> String {
        let Some(summary) = self
            .prior_thinking_summary
            .as_deref()
            .filter(|s| !s.is_empty())
        else {
            return String::new();
        };
        let mut s = String::new();
        s.push_str("【上一轮思考摘要】\n");
        s.push_str("以下是上一轮思考已尝试与已知的结论，在此基础上继续，不要重复已做过的事：\n");
        s.push_str(summary.trim());
        s.push_str("\n\n");
        s
    }

    // ==================== P0-a：最终回复指引（注入 System 消息，防止工具调用死循环）====================

    /// 生成【回复规则指引】段落——直接拼入 System 消息末尾，
    /// 明确告诉 Agent 何时用 Final 文本直接回复，何时才用 send_message 工具。
    ///
    /// 这是解决"简单消息 → 强制检索 → 空结果 → 重试检索 → 365 轮死循环"的核心修复。
    fn build_final_response_guidance(&self) -> String {
        let mut s = String::new();
        s.push_str(
            "================================================================================\n",
        );
        s.push_str("【回复规则（必须严格遵守）】\n");
        s.push_str(
            "================================================================================\n\n",
        );

        // ---------------- §0：审题 SOP（原两阶段唤醒的 Phase 1 简化版，3 步压缩进 System）----------------
        // 旧 Phase 1 会独立跑一轮 think_loop 做结构化理解（意图归类/消歧/抽关键词/检索/完备性判断）。
        // 移除 Phase 1 后，把核心 SOP 压缩成 3 步放在回复规则最前面，模型自然会执行。
        s.push_str("§0. 先审题再回答（3 步必走，用时 <1% 注意力）：\n");
        s.push_str("   ① 理解意图 + 消歧：判断用户当前这句话在问什么/想做什么。\n");
        s.push_str(
            "      若出现「这、它、那个、上次、之前」这类代词，去【前序消息】/【相关记忆（摘要）】/【上下文】区块里找对应的具体对象，\n",
        );
        s.push_str(
            "      区块只给最近窗口：更早的消息原文用 `list_messages` / `search_messages` 查，\n\
                 记忆摘要用 `search_memory` / `query_memory`，定位后按 `[...]` 内 ID 展开全文。\n",
        );
        s.push_str("      没找到就问用户澄清，不要猜。\n");
        s.push_str(
            "   ② 判断信息是否充足：结合人设、能力清单、上下文/历史，你自己是否能直接给出正确回答？\n",
        );
        s.push_str(
            "      若还缺资料 → 检索知识图谱，鼓励沿命中节点递进探索（节奏与边界见 §4）。\n",
        );
        s.push_str(
            "      若够了 → 跳到第三步输出回复（闲聊类消息也建议做 1 次联想检索，见 §3）。\n",
        );
        s.push_str("   ③ 输出方式（注意机制差异）：\n");
        s.push_str("      - 信息充足能直接回答 → 直接输出 Final 文本，不要包 JSON、不要用工具\n");
        s.push_str("      - 信息不足需要用户回复（澄清/询问/决策）→ **必须用 Final 文本**，\n");
        s.push_str("        因为输出 Final 会终止本次思考循环并等待用户的下一条消息；\n");
        s.push_str(
            "        如果用 send_message 询问，Agent 不会停下来等回复，会继续空跑工具直到轮次耗尽。\n\n",
        );

        s.push_str("§1. 何时直接输出 Final 文本（需要用户回复的场景必须走这里）：\n");
        s.push_str("   - 当你有足够信息回答当前用户的问题/消息时，**直接输出 Final 文本回复即可，不要调用任何工具**。\n");
        s.push_str(
            "   - 你的 Final 文本会自动送达本次消息的**来源方**（用户 / 协作 Agent），**不需要**调用 send_message 工具；\n",
        );
        s.push_str(
            "     若本次唤醒由系统后台触发（如定时巡检、任务调度通知，没有来源方），投递规则见【当前消息】正文的说明。\n",
        );
        s.push_str(
            "   - 信息不足需要用户提供输入时（指代不明、需求边界不清、需要用户选择/决策、\n",
        );
        s.push_str("     需要用户提供资料/凭证）——**必须用 Final 文本输出完整澄清/询问**，\n");
        s.push_str("     不要用 send_message，否则你不会停下来等用户答复。\n");
        s.push_str(
            "   - 【Agent 间协作】若你判断「本次请求已处理完毕，接下来的工作与来源 Agent 无关、\n",
        );
        s.push_str(
            "     无需它继续跟进」，让 Final 文本**恰好只包含** NO_REPLY（**英文大写**这串字符，\n",
        );
        s.push_str(
            "     独占全文：不要加标点/引号/解释，也不要写成 no_reply、NoReply 或「未回复」「无需回复」\n",
        );
        s.push_str(
            "     「无需跟进」等中文表达——写法不符时 Framework 识别不了，会被当成真实回复转发给\n",
        );
        s.push_str("     来源 Agent，产生无意义的往返。\n");
        s.push_str(
            "     Framework 检测到后将不再把回复转发给来源 Agent，避免两个 Agent 无限互发；\n",
        );
        s.push_str("     仅在处理 Agent 来源的消息时可用，回复用户时永远不要输出 NO_REPLY。\n\n");

        s.push_str("§2. send_message 的正确用途（与协作沟通技能 TEMPLATE_COMMUNICATION 对齐，发完不打断思考）：\n");
        s.push_str("   - ✅ 【当前对话中】用于：关键进展同步（已完成某里程碑、遇到重大阻塞但自己仍在推进、\n");
        s.push_str("     任务完成总结汇报）——用户看到后可以随时追问，你不需要停下来等回复\n");
        s.push_str("   - ✅ 【当前对话外】用于：向不在当前对话中的用户/Agent 发送异步通知（用户主动触发的任务完成提醒等）\n");
        s.push_str("   - ✅ 【跨 Agent】用于：跨 Agent 协作的消息通道（Task Agent → Owner 的完成/阻塞汇报走 send_task_assignment_message）\n");
        s.push_str("   - ✅ 【跨 Agent 知会】单向告知、无需对方回复或跟进时（如进展同步后后续工作与对方无关），\n");
        s.push_str(
            "     用 send_message_to_agent 并置 notify_only=true，对方处理后不会把结果回发给你\n",
        );
        s.push_str("   - ❌ 严禁：用 send_message 询问用户澄清/决策 → 必须走 Final 文本，否则不会等待用户回复\n");
        s.push_str("   - ❌ 有足够信息能直接给出简单答复时，直接 Final 文本——不要为了发一句话而调用 send_message\n");
        s.push_str(
            "   - ⚠️ 上下文兜底补齐：主动发消息时，凡有明确上下文就补齐 project_id / task_id——\n",
        );
        s.push_str("     (a) 正文或参数里显式出现 project_id / task_id / 任务标题 / 项目名；\n");
        s.push_str("     (b) 当前 ctx 已带 task_id / project_id，且这条消息就是对该任务 / 项目的直接指示、答复或追问\n");
        s.push_str("         （承接同一语境，省略即自动继承）；\n");
        s.push_str("     (c) 正文说「这个任务 / 这个项目」，且当前上下文只有一个无歧义候选。\n");
        s.push_str("     不补（判不准宁可不补）：无实体的模糊指代、跨项目 / 跨任务顺带提及、仅凭「可能相关」的猜测、\n");
        s.push_str(
            "     泛化通知无法确定归属。project_id 可从 ctx 继承（低风险），task_id 需强证据——\n",
        );
        s.push_str("     错挂 task_id 会被「task_id 相等」这道 inbox 硬门槛卷进任务轮、污染上下文且难撤回。\n\n");

        s.push_str("§3. 闲聊/简单消息也要检索联想（不是豁免，是换个目的）：\n");
        s.push_str(
            "   - 寒暄/客套/问候类消息（如 你好、测试、OK、收到、在吗 等）不需要「找答案」，\n",
        );
        s.push_str("     但依然值得做 1 次图谱联想检索（search_memory，浅展开即可）\n");
        s.push_str("   - 联想目的（思考本质、举一反三）：用户偏好节点（让语气/详略合口味）、\n");
        s.push_str(
            "     历史互动记忆（上次聊过什么，衔接更自然）、话题关联知识（值得顺带提起的线索）\n",
        );
        s.push_str("   - 命中了让回复更有人情味、更连贯；空结果是常态（纯新用户/新话题），\n");
        s.push_str("     直接友好自然地回复即可，不深挖、不重试（同义重试限制见 §4）\n\n");

        s.push_str("§4. 检索节奏：递进探索 ✅ / 同义重试 ❌（防死循环！）：\n");
        s.push_str(
            "   - ✅ 鼓励递进探索知识图谱：检索命中节点后，展开关联网络、从已知节点追因果链、\n",
        );
        s.push_str("     换维度定位——每一步都由上一步的新线索驱动，不是重复劳动\n");
        s.push_str(
            "     （检索模式与工具参数的完整用法见「记忆认知」技能：traversal_depth 展开 / seed_node_ids 纯遍历 / query_memory 结构化筛选）\n",
        );
        s.push_str(
            "   - 探索时要带着联想与思考：这个节点让我联想到什么？它与当前问题的本质关联是什么？\n",
        );
        s.push_str("     关系链路本身就是因果线索（A 依赖 B、A 衍生自 C、A 取代了 D），\n");
        s.push_str("     沿链路多问一层「为什么」，把零散命中串成对问题本质的理解，举一反三\n");
        s.push_str(
            "   - ❌ 禁止同义重试：search_memory / query_memory 返回空结果，意味着系统暂无相关知识，\n",
        );
        s.push_str("     不要换个说法再搜同一个意思（同一语义的检索只需 1 次即可）\n");
        s.push_str(
            "   - ❌ 若连续多步探索（≥3 次）都没有找到任何有用信息，在没有出现新的有用输入\n",
        );
        s.push_str("     （用户补充了说明、或其他工具返回了新线索）之前，**不要再搜索**。\n");
        s.push_str("     已有信息够多少就先用多少。\n");
        s.push_str(
            "   - ✅ 探索完毕后基于已收集的信息答复用户；确实不知道就坦诚说「没有相关记录」\n\n",
        );

        s.push_str("§5. 禁止无意义工具调用（假忙）：\n");
        s.push_str("   - 自问：如果没有任何工具，我能不能直接回答？\n");
        s.push_str("   - 若能 → 直接用 Final 文本回复，不要「为了调用工具而调用工具」\n");
        // 调用附注：每个工具的参数都带 `internal_intent`（schema 已声明，选填）。
        // 它不参与业务，只进工具调用记录、思考轨迹与语音播报，用于把「调了什么」
        // 表达成「想干什么」。**第一人称口语体**：这个字段会被直接念出来，第三人称
        // 旁白念着像纪录片解说；且不做场景分支——专注模式的 action/stream 面板同样
        // 渲染它，口语化在那里也更顺。写空话等于没写，故给正反例。
        s.push_str("   - 每次调用工具都带 `internal_intent`：用第一人称、口语化地说清这一步要做什么，它会显示在工具调用面板与思考轨迹里，也用于语音播报。要凝练、清晰、断句分明，把事情说清楚\n");
        s.push_str(
            "       ✅ `internal_intent`: \"我先去把那页实时识别的文档翻出来，看看有没有流式档\"\n",
        );
        s.push_str(
            "       ❌ `internal_intent`: \"搜索\" / \"调用工具\" / 复述工具名 —— 等于没说\n",
        );
        // 反泛化护栏（2026-11-20）：模型曾把 `_intent` 的下划线当成「特殊字段前缀」，
        // 给业务字段也加下划线（`query`→`_query`），被 additionalProperties:false 拒绝。
        // 改成 internal_ 后仍补一句显式约束，双保险。
        s.push_str("   - 除 `internal_intent` 外，参数名必须与工具 schema 完全一致：写 `query` 不要写 `_query`，不要自造下划线或任何前缀\n\n");

        s.push_str(
            "§6. 资源引用（附件 / 产物）的处理（Final 与 send_message 通用，不分收件方）：\n",
        );
        s.push_str(
            "   - 正文支持两种资源引用，写法都是 Markdown 链接、不要写成裸 id 或普通 URL：\n",
        );
        s.push_str(
            "       · `[文件名](attachment:att_xxx)` —— 附件：飞书/微信发来的图片就是此形态，\
             【资源上下文】区块给出其文件名与类型。站内图片会内联显示、非图片可点击下载。\n",
        );
        s.push_str(
            "       · `[产物名](artifact:art_xxx)` —— 项目产物：用 create_text_artifact /\
             register_artifact_from_path / create_artifact / mark_artifact 产出的成果物，\
             返回的 id 就按此格式拼进正文。站内显示为名称 chip，完整内容请在侧栏产物区查看。\n",
        );
        s.push_str(
            "   - 只能用**已存在的资源 id** 拼装：附件的 id 来自对方消息里的引用、\
             create_text_attachment（纯文本）或 create_attachment_from_path\
             （磁盘文件如自己生成/下载的图片，传工作目录下相对路径）；\
             产物的 id 来自上述产物工具。没有现成资源时，引用对方消息里已有的，或请对方先提供。\n",
        );
        s.push_str(
            "   - 该规则对**所有发送方式与所有受众一致**：Final 文本、send_message、\
             send_message_to_agent 都适用，回复人 / 回复 Agent / 回复群会话一视同仁；\
             不要因为收件方不同就改变引用写法。\n",
        );
        s.push_str(
            "   - 不要改动、删除或编造 id：无效 id 在站内显示断链、在飞书/微信只留下\
             `[附件：文件名]` / `[产物：名称]` 纯文本占位，对方拿不到文件；\
             没有要发送的资源时不要凭空塞引用。\n",
        );
        s.push_str(
            "   - 外部渠道（飞书/微信/邮件等）会把引用降级为上述文本占位\
             （产物的链接同样带不出去）；其中**飞书与微信**还会把 `attachment:` 的附件\
             按文件类型自动适配成真正的消息独立发出——常见图片格式（JPEG/PNG/GIF/WebP/BMP）\
             发图片消息、视频发视频消息，其它图片格式与 PDF/文档/表格/压缩包等发文件消息，\
             逐条发送、单条失败只跳过该条、正文文本占位仍在，信息不会丢；\
             语音附件需平台转码暂按文件发送。邮件等其它渠道只保留文本占位，附件不会随邮件发出。\n\n",
        );

        s.push_str(
            "================================================================================\n\n",
        );
        s
    }

    // ==================== 角色拆分辅助方法（System / User 双消息）====================

    /// 渲染【近期已沉淀记忆】参考区块（沉淀场景专用）
    ///
    /// 这些条目**已完成沉淀**，只作为延续/补充关系的参考线索，不是待处理对象：
    /// 主要价值是衔接上次沉淀被预算截断的情况，让 Agent 能看到「上一段沉淀到哪了」。
    /// 需要更完整的上下文时，Agent 应自行 `search_memory` 检索。
    fn push_settled_reference(&self, out: &mut String) {
        if self.settled_reference.is_empty() {
            return;
        }
        out.push_str(&format!(
            "【近期已沉淀记忆（仅供参考）】\n以下是最近 {} 条**已完成沉淀**的短期记忆，\
             供你判断是否存在延续或补充关系。\n它们无需再次处理；需要更多上下文时用 \
             `search_memory` 自行检索。\n\n",
            self.settled_reference.len()
        ));
        for item in &self.settled_reference {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
        out.push('\n');
    }

    /// 渲染【前序消息】区块（正常唤醒专用，链 / 同会话两套文案）
    fn push_prior_messages(&self, out: &mut String) {
        if self.prior_messages.is_empty() {
            return;
        }
        // 本轮前序消息里确有被取消的条目才拼引导（判据 = 取数侧打的行首标记，
        // 一个常量两处共用；无取消消息时本区块与改动前逐字节一致）
        let has_cancelled = self
            .prior_messages
            .iter()
            .any(|item| item.starts_with(CANCELLED_PRIOR_MARKER));
        match self.prior_scope {
            PriorMessageScope::Chain => {
                out.push_str("【前序消息（消息链上下文）】\n");
                out.push_str(&format!(
                    "当前消息属于一条消息链，以下是链内消息的节选，共 {} 条：\
                     第一条是链头消息（话题起点，包含话题的完整背景，信息量最大），\
                     其余是链内最近的若干条消息（按时间正序排列）。\n\
                     如需查看链内未列出的其它消息，用 list_messages 工具传 \
                     root_id（取【当前消息】中的【消息链】字段值）查询整条链；\
                     按主题找同类讨论用 search_messages。\n\n",
                    self.prior_messages.len()
                ));
                if has_cancelled {
                    out.push_str(PRIOR_CANCELLED_HINT);
                }
                for (idx, item) in self.prior_messages.iter().enumerate() {
                    if idx == 0 {
                        out.push_str("〔链头消息〕\n");
                    } else if idx == 1 {
                        out.push_str("〔链内近期消息〕\n");
                    }
                    out.push_str(item);
                    out.push_str("\n\n");
                }
            }
            PriorMessageScope::Conversation => {
                out.push_str("【前序消息（同会话最近消息）】\n");
                out.push_str(&format!(
                    "以下是同会话最近 {} 条前序消息（按时间正序排列）。\
                     更早的消息**没有**注入，不要假定自己已经看到完整历史。\n\
                     需要继续往前翻：用 list_messages 传 before_timestamp={}\
                     （并保持当前会话的过滤条件：project_id / task_id / participants），\
                     分页向前取更早消息；\
                     按主题找历史消息用 search_messages。\n\
                     注意：消息原文只能用 list_messages / search_messages 查；\
                     记忆是摘要，用 search_memory / query_memory 查。\n\n",
                    self.prior_messages.len(),
                    self.prior_oldest_ts_ms
                        .map(|ts| ts.to_string())
                        .unwrap_or_else(|| "<最早一条消息的 created_at 毫秒>".to_string())
                ));
                if has_cancelled {
                    out.push_str(PRIOR_CANCELLED_HINT);
                }
                for item in &self.prior_messages {
                    out.push_str(item);
                    out.push_str("\n\n");
                }
            }
        }
    }

    /// 渲染【相关记忆（摘要）】区块（正常唤醒专用）
    fn push_memory_recall(&self, out: &mut String) {
        if self.memory_recall.is_empty() {
            return;
        }
        out.push_str("【相关记忆（摘要）】\n");
        out.push_str(&format!(
            "以下是根据【当前消息】语义召回的 {} 条记忆摘要（按相关度排序）。\
             它们**是摘要，不是消息原文**，只作辅助判断，不是当前待办。\n\
             需要更多记忆时用 search_memory 检索、query_memory 按条件精确查询；\
             需要原文细节时用 list_messages / search_messages 查消息。\n\n",
            self.memory_recall.len()
        ));
        for item in &self.memory_recall {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
        out.push('\n');
    }

    /// Awaken 场景的 System 部分：人设 + 人设自检索引导 + 技能方法论 + 回复规则指引
    fn awaken_system_part(&self) -> String {
        let mut s = String::new();
        if let Some(system) = &self.system_prompt {
            s.push_str(system);
            s.push_str("\n\n");
            // 核心灵魂记忆（soul）拼完紧跟这段静态引导：引导 Agent 在思考中
            // 按情境自己用 search_memory 检索「与自己个性相关」的知识节点。
            // 放在这里而不是 User 区：soul 本身就是全静态前缀，紧挨着它语义最顺，
            // 且与两阶段的 System 共用同一份装配（不破前缀缓存）。
            s.push_str(PERSONA_RECALL_HINT);
            s.push_str("\n\n");
        }
        s.push_str(&self.build_skills_sections());
        s.push_str(&self.build_final_response_guidance());
        s
    }

    /// Awaken 场景的 User 部分：会话上下文 + 历史 + 当前消息
    fn awaken_user_part(&self) -> String {
        let mut s = String::new();
        s.push_str(&self.build_common_context_sections());
        // 正常唤醒：语义召回的记忆摘要（reflex 不传该区块，行为不变）
        self.push_memory_recall(&mut s);
        if let Some(summary) = &self.compacted_context {
            s.push_str("【上一轮工作压缩结果】\n");
            s.push_str(
                "以下是你在上一轮思考中完成的工作的压缩摘要。\
                 它已包含你之前的所有进展，直接在此基础上继续即可，\
                 无需再回顾其它历史记忆。\n\
                 如需更早期的记忆，用 `search_memory` 自行检索。\n\n",
            );
            s.push_str(summary.trim());
            s.push_str("\n\n");
        }
        // 压缩后补少量「更早的记忆」：只作连续性线索，必须说清是过去的、
        // 不是当前待办，避免模型把它们当成要继续处理的事情
        if !self.past_memories.is_empty() {
            s.push_str(&format!(
                "【更早的记忆（仅供参考，非当前工作）】\n\
                 以下是**更早之前**的 {} 条记忆，属于历史背景，**不是**你当前要处理的事情，\n\
                 也**不要**据此重复已经做过的动作。仅当你需要连续性线索时参考。\n\
                 如需更多，请用 `search_memory` 检索。\n\n",
                self.past_memories.len()
            ));
            for item in &self.past_memories {
                s.push_str("- ");
                s.push_str(item);
                s.push('\n');
            }
            s.push('\n');
        }
        // 意图理解参考：Phase 1 产出后会话内恒定，前移到易变区块（警告/Trace）之前保前缀缓存
        // （与 build() 的区块顺序保持一致，避免两条拼装路径各排各的）
        let intent_section = self.render_intent_analysis_section();
        if !intent_section.is_empty() {
            s.push_str(&intent_section);
        }
        // 思考图阶段相关上下文（design §3.2 重点前置）：retrieve 节点补查命中的
        // 知识、discover 产出的上一轮思考摘要——紧随意图区块同段，置于易变区块
        // （警告/Trace/当前消息）之前，与「稳定性递减」的排布口径一致
        let retrieved_section = self.render_retrieved_knowledge_section();
        if !retrieved_section.is_empty() {
            s.push_str(&retrieved_section);
        }
        let prior_section = self.render_prior_thinking_summary_section();
        if !prior_section.is_empty() {
            s.push_str(&prior_section);
        }
        // 统一前序消息区块：有链=链头+N-1，无链=同会话最近 N 条
        self.push_prior_messages(&mut s);
        if !self.tool_failures.is_empty() {
            s.push_str("【工具失败警告】\n");
            s.push_str("以下工具近期失败次数较多，请谨慎使用或考虑替代方案：\n");
            for (tool_name, fail_count) in &self.tool_failures {
                s.push_str(&format!("- {}：失败 {} 次\n", tool_name, fail_count));
            }
            s.push('\n');
        }
        if let Some(trace_id) = &self.current_trace_id {
            s.push_str(&format!("【思考 Trace ID】{}\n\n", trace_id));
        }
        if let Some(msg) = &self.current_message {
            s.push_str(msg);
            // 对话进行中新到达的输入只能尾插，严禁插到 System 前缀之前
            self.push_injected_inputs(&mut s);
            // 提醒放在决策点（当前消息之后）而不是信息区，见 skill_recall_nudge 注释
            s.push_str(&self.skill_recall_nudge());
            // 本轮指引（回复仲裁 + 压力）只允许 append-only 收尾，绝不前移切割稳定前缀
            s.push_str(&self.render_turn_guidance_block());
            s.push_str(self.reply_tail());
        }
        s
    }

    fn build(&self) -> String {
        let mut result = String::new();

        // 1. System Prompt（Agent 人设）
        if let Some(system) = &self.system_prompt {
            result.push_str(system);
            result.push_str("\n\n");
        }

        // 2-3. 技能区块（神经技能/已安装技能）
        // 工具列表和调用规范都不在 Prompt 中（工具通过 API 协议层传递，调用对模型透明）
        result.push_str(&self.build_skills_sections());

        // 4-7. 通用上下文区块（词表 + 画像 + 项目上下文 + 任务上下文 + 工作空间，有值即拼装）
        result.push_str(&self.build_common_context_sections());

        // 9. 【输入理解结果】区块（Phase 1 IntentAnalyze 阶段产出，Task 4：A+ P3 串联）
        // 位置：通用上下文之后、易变区块（警告/Trace/当前消息）之前——意图理解在会话内
        // 只产出一次、之后恒定，前移使其随上下文一起命中前缀缓存；None 时无输出
        let intent_section = self.render_intent_analysis_section();
        if !intent_section.is_empty() {
            result.push_str(&intent_section);
        }

        // 11. 工具失败警告（有失败工具时才显示；低频统计快照，变化时仅作废其后的易变区块）
        if !self.tool_failures.is_empty() {
            result.push_str("【工具失败警告】\n");
            result.push_str("以下工具近期失败次数较多，请谨慎使用或考虑替代方案：\n");
            for (tool_name, fail_count) in &self.tool_failures {
                result.push_str(&format!("- {}：失败 {} 次\n", tool_name, fail_count));
            }
            result.push('\n');
        }

        // 12. 本次思考的 Trace ID（每轮变化，紧贴当前消息使作废面最小）
        if let Some(trace_id) = &self.current_trace_id {
            result.push_str(&format!("【思考 Trace ID】{}\n\n", trace_id));
        }

        // 13. 当前用户消息
        if let Some(msg) = &self.current_message {
            result.push_str(msg);
            // 与 awaken_user_part 同一口径：新输入只做尾插
            self.push_injected_inputs(&mut result);
            // 与 awaken_user_part 同一口径，见 skill_recall_nudge 注释
            result.push_str(&self.skill_recall_nudge());
            // 与 awaken_user_part 同一口径：本轮指引区块 append-only 收尾
            result.push_str(&self.render_turn_guidance_block());
            result.push_str(self.reply_tail());
        }

        result
    }

    /// 沉淀场景扁平 Prompt（trace/stat 记录用；模型输入走 build_sleep_initial_messages）
    ///
    /// 区块按稳定性递减排序：人设→技能→上下文→已沉淀参考→**完全静态的指令块**（触发头 +
    /// 约束 + 任务步骤 + 认知要点，跨次沉淀运行逐字节相同），每轮变化的 Trace ID、待沉淀
    /// 记忆、依赖 trace 列表统一收尾——指令块若被易变数据切割，跨次运行时其后的全部静态
    /// 内容都无法命中前缀缓存。
    fn build_sleep_prompt(&self, pending_memories_summary: &str, trace_ids: &[String]) -> String {
        let mut result = String::new();

        // 1. System Prompt（Agent 人设）
        if let Some(system) = &self.system_prompt {
            result.push_str(system);
            result.push_str("\n\n");
        }

        // 2-3. 技能区块（过滤口径见 ThinkingScene::is_tool_allowed 的 Settle 分支：
        // neural / memory / skill_management 三类）
        result.push_str(&self.build_skills_sections());

        // 4-7. 通用上下文区块（词表 + 画像 + 项目上下文 + 任务上下文 + 工作空间）
        // 认知是具身的 → 保留 user_profile
        // 场景化沉淀 → 保留 project/task_context，沉淀出的经验自带场景标签
        result.push_str(&self.build_common_context_sections());

        // 8. 近期已沉淀记忆（少量参考）
        //
        // 沉淀场景不注入消息原文：它与文末的【待沉淀的短期记忆】大面积重复
        // （Active ≤ 20 条时完全重复），白白吃掉上下文预算。
        // 图谱里已有什么、曾经沉淀过什么，技能已要求 Agent 用 search_memory 按需检索，
        // 这里只给少量「顺手可见」的线索，用于衔接上次被截断的沉淀。
        //
        // 注意：沉淀场景不使用 current_message —— 睡觉是对自身记忆的整理，
        // 没有「触发本次沉淀的用户消息」。主循环上下文压缩走 compact_context()，
        // 它直接复用主循环的完整对话，也不需要这个区块。
        self.push_settled_reference(&mut result);

        // 9. 沉淀指令块（触发头 + 约束 + 任务 + 认知要点，完全静态，置于易变数据之前）
        // 跳过 tool_failures（沉淀不调外部工具）
        push_sleep_instructions(&mut result);

        // 10. 易变数据收尾（每轮沉淀运行都变化，置于最后使前缀缓存作废面最小）
        if let Some(trace_id) = &self.current_trace_id {
            result.push_str(&format!("【思考 Trace ID】{}\n\n", trace_id));
        }
        result.push_str("【待沉淀的短期记忆】\n");
        result.push_str(pending_memories_summary);
        result.push_str("\n\n");
        result.push_str("【依赖的 Trace ID 列表】（本次沉淀所依据的原始思考记录）\n");
        if trace_ids.is_empty() {
            result.push_str("- （本次运行无依赖 trace）\n");
        } else {
            for tid in trace_ids {
                result.push_str(&format!("- {}\n", tid));
            }
        }

        result
    }
    /// 总结退出场景扁平 Prompt
    ///
    /// 区块按稳定性递减排序：人设→技能→上下文→**完全静态的指令块**（触发头 +
    /// 任务 + 约束，跨次总结运行逐字节相同），每轮变化的 Trace ID、轮次数、工作摘要、
    /// 依赖 trace 列表统一收尾。
    fn build_summary_prompt(
        &self,
        work_summary: &str,
        total_rounds: usize,
        trace_ids: &[String],
    ) -> String {
        let mut result = String::new();

        // 1. System Prompt（Agent 人设）
        if let Some(system) = &self.system_prompt {
            result.push_str(system);
            result.push_str("\n\n");
        }

        // 2-3. 技能区块（Summary 场景已过滤，只保留 neural/memory/messaging/project_management）
        result.push_str(&self.build_skills_sections());

        // 4-7. 通用上下文区块（保留 project/task_context 帮助 Agent 理解任务背景）
        result.push_str(&self.build_common_context_sections());

        // 9. 总结退出指令块（触发头 + 任务 + 约束，完全静态，置于易变数据之前）
        result.push_str("【总结退出模式触发】\n\n");
        result.push_str("你收到这个消息是因为连续多轮思考仍未完成任务，触发了总结退出流程。请总结当前工作进展并退出（实际轮次数与工作对话摘要见文末）：\n\n");
        result.push_str("## 你的任务\n\n");
        result.push_str("1. **总结进展**：梳理当前已完成的工作、取得的阶段性成果\n");
        result.push_str("2. **记录问题**：列出未解决的问题、遇到的障碍、下一步建议\n");
        result.push_str("3. **发送通知**：\n");
        result.push_str("   - 如果有消息源（用户/Agent），用 send_message 将总结发送给对方\n");
        result.push_str("   - 如果关联了 task，用 update_task_progress 更新任务进度和状态\n");
        result.push_str("4. **强制写入短期记忆**（必须执行）：总结完成后，**必须**调用 save_short_term_memory 将本次工作总结写入短期记忆，参数要求：\n");
        result.push_str("   - `summary`：本次工作总结摘要（核心进展 + 问题 + 下一步）\n");
        result.push_str("   - `content`：详细内容（可选，记录完整总结）\n");
        result.push_str("   - `tags`：标签列表（如 `[\"work_summary\", \"max_rounds\"]`）\n");
        result.push_str("   - `trace_ids`：**必须填入**文末【依赖的 Trace ID 列表】中的全部 ID（本次总结依赖的 trace 列表，用于记忆追溯）\n");
        result.push_str("5. **保持简洁**：总结应聚焦关键信息，避免冗长\n\n");
        result.push_str("## 约束\n\n");
        result.push_str("- 这是退出流程，完成总结后直接回复最终文本即可\n");
        result.push_str("- 不要尝试继续执行原任务，聚焦于总结和通知\n");
        result.push_str("- 如果无法发送消息（无目标），直接输出总结文本\n");
        result.push_str("- save_short_term_memory 是必须执行的操作，不要遗漏\n\n");
        result.push_str("开始总结吧。\n\n");

        // 10. 易变数据收尾（每轮总结运行都变化，置于最后使前缀缓存作废面最小）
        if let Some(trace_id) = &self.current_trace_id {
            result.push_str(&format!("【思考 Trace ID】{}\n\n", trace_id));
        }
        result.push_str(&format!("【已连续思考轮次】{} 轮\n\n", total_rounds));
        result.push_str("【当前工作对话摘要】\n");
        result.push_str(work_summary);
        result.push_str("\n\n");
        result.push_str(
            "【依赖的 Trace ID 列表】（调用 save_short_term_memory 时填入 trace_ids 字段）\n",
        );
        if trace_ids.is_empty() {
            result.push_str("- （本次运行无依赖 trace，填 `[]`）\n");
        } else {
            for tid in trace_ids {
                result.push_str(&format!("- {}\n", tid));
            }
        }

        result
    }

    fn intent_analysis(&mut self, analysis: &crate::models::intent_analysis::IntentAnalysis) {
        self.intent_analysis = Some(analysis.clone());
    }

    fn intent_revision(
        &mut self,
        previous: &crate::models::intent_analysis::IntentAnalysis,
        inputs: &[String],
    ) {
        self.intent_revision = Some((previous.clone(), inputs.to_vec()));
    }

    fn injected_inputs(&mut self, inputs: &[String]) {
        self.injected_inputs = inputs.to_vec();
    }

    fn retrieved_knowledge(&mut self, hits: &[String]) {
        self.retrieved_knowledge_lines = hits.to_vec();
    }

    fn prior_thinking_summary(&mut self, summary: &str) {
        self.prior_thinking_summary = Some(summary.to_string());
    }

    // ==================== 角色分离版初始消息（覆盖 trait 默认实现）====================

    /// Awaken 场景：真正的 System + User 角色拆分
    /// System = 人设 + 技能方法论 + 【最终回复指引】（P0 核心修复）
    /// User   = 用户画像/项目/任务 + 相关记忆 + 警告 + Trace ID + 意图理解 + 前序消息 + 当前消息
    fn build_initial_messages(&self) -> Vec<ChatMessage> {
        let system = self.awaken_system_part();
        let user = self.awaken_user_part();
        // 批4 vision：当前消息有图像 parts 时升级为 UserMultimodal（文本区块照旧、
        // 图像仅追加）；build() trace raw_input 与 RoundDigest 均纯文本，base64 不进。
        if self.vision_parts.is_empty() {
            vec![ChatMessage::system(system), ChatMessage::user(user)]
        } else {
            vec![
                ChatMessage::system(system),
                ChatMessage::user_multimodal(user, self.vision_parts.clone()),
            ]
        }
    }

    /// Phase 2 执行段：追加在 Phase 1 初始消息（seed）之后
    ///
    /// 顺序固定：切换语 → 本次新消息（当前消息 + 吸收批次）→ 补查知识/摘要 →
    /// 执行要求。技能集合已在意图结论里，前序消息、相关记忆、资源行、视觉 parts
    /// 已在 base 中，不重复。
    fn build_execution_segment(&self) -> String {
        let mut s = String::new();
        s.push_str("以上为意图识别部分。下面开始真正处理本次新消息。\n\n");
        if let Some(msg) = &self.current_message {
            s.push_str(msg);
            self.push_injected_inputs(&mut s);
            s.push('\n');
        }
        let knowledge = self.render_retrieved_knowledge_section();
        if !knowledge.is_empty() {
            s.push_str(&knowledge);
        }
        let prior = self.render_prior_thinking_summary_section();
        if !prior.is_empty() {
            s.push_str(&prior);
        }
        s.push_str("\n【执行要求】\n");
        s.push_str("- 按上面的意图结论推进任务，需要工具就直接调用；\n");
        s.push_str("- 这是新任务，不要重复已完成的步骤，也不要再次输出 INTENT_ANALYSIS JSON；\n");
        if self.turn_guidance_lines.is_empty() {
            s.push_str("- 完成后用 Final 文本给出最终结果。\n");
        } else {
            s.push_str(
                "- 完成后用 Final 文本给出最终结果；若判断无需回复来源方，只输出 NO_REPLY。\n",
            );
        }
        // 与 awaken_user_part 同口径：执行段才是真正的决策点，把同一份指引
        // 再挂一次（值与 base 同源），模型不必回头翻 Phase 1。
        s.push_str(&self.render_turn_guidance_block());
        s.push_str(self.reply_tail());
        s
    }

    /// 沉淀场景：System（人设+技能+**完整沉淀指令块**）
    /// + User（上下文+已沉淀参考+Trace+待沉淀摘要+依赖 trace 列表）
    ///
    /// 缓存友好排布：System 消息跨次沉淀运行完全静态（人设/技能/指令逐字节相同，
    /// 是前缀缓存的主要命中面），易变数据（Trace/待沉淀摘要/trace 列表）全部收尾在
    /// User 消息末尾——后续新增区块保持「静态前、易变后」，不要插入到 System。
    ///
    /// ⚠️ System 里的指令块**必须**走 [`Self::push_sleep_instructions`]，不要在这里
    /// 另写一套「简版规则」：这里才是模型真正读到的输入，`build_sleep_prompt` 只用于
    /// Trace 记录。曾经这里写的是「调用 save_short_term_memory 把对话摘要写入短期记忆」，
    /// 于是沉淀每批都往待沉淀队列再生一条，回环永远排不空。
    fn build_sleep_initial_messages(
        &self,
        pending_memories_summary: &str,
        trace_ids: &[String],
    ) -> Vec<ChatMessage> {
        let mut system = String::new();
        if let Some(s) = &self.system_prompt {
            system.push_str(s);
            system.push_str("\n\n");
        }
        system.push_str(&self.build_skills_sections());
        push_sleep_instructions(&mut system);

        let mut user = String::new();
        user.push_str(&self.build_common_context_sections());
        // 沉淀场景不注入消息原文：它与【待沉淀的短期记忆】大面积重复，白白吃掉上下文预算。
        // 图谱里已有什么由 Agent 用 search_memory 按需检索，这里只给少量参考线索。
        self.push_settled_reference(&mut user);
        if let Some(trace_id) = &self.current_trace_id {
            user.push_str(&format!("【思考 Trace ID】{}\n\n", trace_id));
        }
        user.push_str("【待沉淀的短期记忆】\n");
        user.push_str(pending_memories_summary);
        user.push('\n');
        if !trace_ids.is_empty() {
            user.push_str("【依赖的 Trace ID 列表】（本次沉淀所依据的原始思考记录）\n");
            for tid in trace_ids {
                user.push_str(&format!("- {}\n", tid));
            }
            user.push('\n');
        }
        user.push_str("请开始沉淀工作：");

        vec![ChatMessage::system(system), ChatMessage::user(user)]
    }

    /// 总结场景：System（人设+技能+总结规范简版指引）+ User（上下文+摘要+轮次+Trace）
    ///
    /// 缓存友好排布：System 完全静态；User 中上下文/历史在前（会话内追加式），
    /// Trace/轮次/摘要/trace 列表等每轮变化的数据收尾。
    fn build_summary_initial_messages(
        &self,
        work_summary: &str,
        total_rounds: usize,
        trace_ids: &[String],
    ) -> Vec<ChatMessage> {
        let mut system = String::new();
        if let Some(s) = &self.system_prompt {
            system.push_str(s);
            system.push_str("\n\n");
        }
        system.push_str(&self.build_skills_sections());
        system.push_str("【总结场景补充规则】\n");
        system.push_str("- 总结工作后直接输出 Final 文本，不要无意义循环调工具\n");
        system.push_str("- save_short_term_memory 必须调用 1 次即可，不要多次重复\n");
        system.push_str("- 如果确实无目标可发送消息，用 Final 文本写出总结内容即可结束\n\n");

        let mut user = String::new();
        user.push_str(&self.build_common_context_sections());
        if let Some(trace_id) = &self.current_trace_id {
            user.push_str(&format!("【思考 Trace ID】{}\n\n", trace_id));
        }
        user.push_str(&format!(
            "【累计思考轮次】本次工作共消耗 {} 轮思考，现在进入总结阶段\n\n",
            total_rounds
        ));
        user.push_str("【本次工作对话摘要】\n");
        user.push_str(work_summary);
        user.push('\n');
        if !trace_ids.is_empty() {
            user.push_str("【依赖的 Trace ID 列表】（调用 save_short_term_memory 时填入）\n");
            for tid in trace_ids {
                user.push_str(&format!("- {}\n", tid));
            }
            user.push('\n');
        }
        user.push_str("请执行总结流程：");

        vec![ChatMessage::system(system), ChatMessage::user(user)]
    }

    /// 意图分析场景初始消息 = base（System + User）+ 意图指令尾插
    ///
    /// Phase 1 的 System / base user 必须与 Phase 2 正式装配逐字节一致：
    /// Phase 2 直接以这份 `initial_messages` 作为请求前缀，再追加意图结论与执行段。
    /// 意图专用指令只允许追加在 base 的同一条 user 消息尾部。
    fn build_intent_analyze_initial_messages(&self) -> Vec<ChatMessage> {
        let system = self.awaken_system_part();
        let mut user = self.awaken_user_part();
        user.push_str(&intent_analyze_tail(self));
        if self.vision_parts.is_empty() {
            vec![ChatMessage::system(system), ChatMessage::user(user)]
        } else {
            vec![
                ChatMessage::system(system),
                ChatMessage::user_multimodal(user, self.vision_parts.clone()),
            ]
        }
    }

    fn build_reflex_initial_messages(&self, input: ReflexPromptInput<'_>) -> Vec<ChatMessage> {
        let system = self.awaken_system_part();
        // 直接吃 base 的 User 区块：人设/技能/词表/画像/项目/任务/工作空间/
        // 前序消息/相关记忆/当前消息都在这里，指导正文由【当前消息】渲染，不重复拼。
        let mut user = self.awaken_user_part();
        let _ = input.guidance;
        push_reflex_section(
            &mut user,
            "当前 Reflex 编译产物索引（正文按需 fs_read）",
            input.artifact_index,
        );
        push_reflex_section(
            &mut user,
            "已装 Reflex 技能索引（复盘写回用）",
            input.skill_index,
        );
        push_reflex_section(&mut user, "同上下文消息与记忆", input.context_lines);
        user.push_str(&reflex_tail(
            input.fs_path,
            input.source_path,
            input.project_id,
            input.task_id,
            input.scene,
        ));
        vec![ChatMessage::system(system), ChatMessage::user(user)]
    }
}

impl DefaultPromptBuilder {
    /// 渲染思考强度配置基准区块（意图 SOP 之后、增量修订之前）
    ///
    /// 与旧小脑强度判据对齐：让模型知道「基准 N 分、向上/向下各有多少可调空间、
    /// 越近边界越难调」。基准同一 Agent 恒定，放静态 SOP 后不破坏前缀缓存；
    /// 未注入基准（如单测 / 大脑未装配）时整块跳过，不猜默认值。
    fn push_intent_thinking_base(&self, out: &mut String) {
        let Some(base) = self.thinking_intensity_base else {
            return;
        };
        let score = base.score();
        out.push_str(&format!(
            "\n\n===== 【思考强度配置基准】 =====\n\
             配置基准强度 = {score} 分（值域 0–100，**100 是最大值**）。\
             你的 thinking_intensity_offset 是相对该基准的偏移，系统按剩余空间折算后下发：\
             向上可调 {} 分、向下可调 {score} 分（越接近边界，朝该方向越难改动；基准 100 时正偏移不再增加）。\n",
            100 - score
        ));
    }

    /// 渲染意图增量修订尾部区块（上次结论 + 新增输入 + 合并协议）
    fn push_intent_revision(&self, out: &mut String) {
        let Some((previous, inputs)) = &self.intent_revision else {
            return;
        };
        out.push_str("\n\n===== 【增量修订：上次结论 + 新增输入】 =====\n");
        out.push_str("上次意图识别结论（完整 JSON）：\n");
        out.push_str(&serde_json::to_string_pretty(previous).unwrap_or_else(|_| "{}".to_string()));
        out.push_str("\n\n本次新增输入（按时间正序）：\n");
        for (index, input) in inputs.iter().enumerate() {
            out.push_str(&format!("（新增输入 #{}）\n{}\n", index + 1, input));
        }
        out.push_str("\n合并协议：\n");
        out.push_str("1. 新输入回答了此前 `need_clarification` 中的问题时，清空已解决条目；\n");
        out.push_str("2. 新输入改变目标 / 对象 / 约束时，重写 `summary`、`key_terms` 与 `thinking_intensity_offset`，并清空 `direct_answer`；\n");
        out.push_str(
            "3. 新输入只是补充细节时，合并进 `key_terms` / `resolutions`，其余保持不变；\n",
        );
        out.push_str(
            "4. 无法判断是否改变意图时，保守地清空 `direct_answer`，让流程回到完整链路；\n",
        );
        out.push_str("5. 始终输出完整的 IntentAnalysis JSON（不是增量补丁），并按锚点格式包裹。\n");
        out.push_str("注意：`direct_answer` / `need_clarification` / `retrieved_context` / `related_skills` 是针对上一条消息的终态判断，新输入一到即失效，必须重新计算。\n");
    }

    /// 渲染「对话过程中追加的输入」尾部区块
    fn push_injected_inputs(&self, out: &mut String) {
        if self.injected_inputs.is_empty() {
            return;
        }
        out.push_str("\n\n【对话过程中追加的输入】\n");
        for (index, input) in self.injected_inputs.iter().enumerate() {
            out.push_str(&format!("（补充输入 #{}）\n{}\n", index + 1, input));
        }
    }
}

/// 沉淀指令块：**跨次沉淀运行逐字节静态**，必须置于易变数据之前以保前缀缓存
///
/// `build_sleep_prompt`（Trace/统计记录）与 `build_sleep_initial_messages`
/// （**模型真实输入**）共用这一份。此前两者各写一套，真实输入那份退化成
/// 「调用 save_short_term_memory 把对话摘要写入短期记忆」——沉淀每处理一批就
/// 往待沉淀队列里再生一条，`prepare` 永远取得到，回环永不结束（实测一次夜间
/// 沉淀因此跑出 520 轮模型调用、持续 2.5 小时）。沉淀任务的指令文本只允许有一份。
fn push_sleep_instructions(out: &mut String) {
    out.push_str("【沉淀工作模式触发】\n\n");
    out.push_str("你收到这个消息是因为触发了沉淀流程（类似人脑的睡眠整理记忆）。请进入沉淀工作模式，对文末【待沉淀的短期记忆】进行归纳整理：\n\n");
    out.push_str("## 沉淀约束（重要）\n\n");
    out.push_str("- **不要发送消息**：沉淀不对外发消息、不唤醒他人；需要佐证时只做只读查询（看代码 / 查资料），不要依赖外部交互\n");
    out.push_str("- **不要调用消息类工具**（send_message / send_task_assignment_message 等），避免触发消息流程导致异步唤醒自己\n");
    // 放通面是 self_evolution（create_skill / update_skill），不是整个 skill_management：
    // 后者含 Remove Skill（无归属校验、不可撤销）等破坏性工具，沉淀这种无人值守的
    // 内循环不该拿到。所以这里只列写能力，删除/卸载类工具根本不在工具表里。
    out.push_str("- **工具面**：记忆类（search_memory / save_long_term_memory / update_memory / query_memory）+ 自进化类（create_skill / update_skill 把经验沉淀成技能；update_agent 仅用于极少数 Soul 级改动）+ 只读佐证类（fs_read 看代码、tavily_search / doubao_search / http_fetch 查资料）。写盘、执行命令、发消息类工具不在工具表里\n");
    out.push_str("- **禁止写入新的短期记忆**：待沉淀队列是本轮的输入，再写一条就是给自己续料（禁止 save_short_term_memory 与 create_memory(memory_type='short_term')，详见任务第 9 条）\n");
    out.push_str(
        "- 这是一个内循环：主体是你与自己的记忆；外部资料只用于佐证，不产生新的对话或任务\n\n",
    );
    // 三层模型：Soul / 图谱 / 技能。此前只写了图谱与技能，Soul 完全没有落点，
    // 导致「成长」只体现在知识增量、人格与认知永远不更新；而 update_agent 本身
    // 在 settle 白名单（neural）里，模型一旦自行发现反而可能无约束改写 Soul。
    out.push_str("## 三层沉淀模型（先分层，再动手）\n\n");
    out.push_str(
        "你的记忆分三层，价值与影响范围不同。动手前先判断这条经验属于哪一层，再选工具：\n\n",
    );
    out.push_str("- **第一层 · Soul（我是谁 / 我怎么处事）**：人格、认知方式、长期稳定的处事原则。它会在**每一次唤醒**时进入你的系统提示，影响全局，所以最稀有：只有跨多个场景反复验证、构成「你之所以是你」的内容才考虑。落点：`update_agent` 的 `soul` 字段\n");
    out.push_str("- **第二层 · 知识图谱（是什么 / 为什么 / 什么关系）**：概念、事实、因果与关联。默认沉淀层，按需检索。落点：`save_long_term_memory` / `update_memory`\n");
    out.push_str("- **第三层 · 技能（遇到 X 就按 1-2-3 做）**：可复用的操作路径与方法论。像笔记本：用到才翻开，正文不塞进图谱。落点：`create_skill` / `update_skill`\n\n");
    out.push_str("判据一句话：**能写成步骤 → 技能；只能写成关系或因果 → 图谱；只能写成「我是谁、我怎么处事」且长期稳定 → Soul。**\n\n");
    out.push_str("晋升顺序：先在图谱里验证 → 再固化成技能 → 只有跨场景反复成立，才上升到 Soul。能留在低层就不要动高层。\n\n");
    out.push_str("## 你的任务\n\n");
    out.push_str("请用已有工具自主完成沉淀：\n\n");
    // 先判「值不值得沉淀」再谈产出：沉淀不是「每批必须交作业」。
    // 缺了这一条时，模型会把任务读成「每批都要建节点」，为凑产出而制造
    // 低价值节点 / 重复节点，反而把图谱写脏。空产出是合法且常见的结果。
    out.push_str("0. **先判断这一批值不值得沉淀，以及属于哪一层**（最重要的一步）：\n");
    out.push_str("   沉淀的目标是把**可复用的抽象知识**固化下来，不是「每批必须产出节点」。扫完【待沉淀的短期记忆】后，\n");
    out.push_str("   先按上面的三层模型给内容分层（Soul / 图谱 / 技能），再决定用哪个工具；只要出现「跨场景反复成立的我是谁」，就必须考虑第 7 条，\n");
    out.push_str("   如果判断没有值得长期保留的内容（日常流水、一次性细节、已经沉淀过的同类内容、没有抽象价值的过程记录），\n");
    out.push_str("   **本轮什么都不做就是成功**：不调任何工具，直接说明「本批无需沉淀」即可结束，框架会把本批标记为已沉淀。\n");
    out.push_str(
        "   宁可空手而归，也不要为了「有产出」而造节点——凑数的节点会把图谱写脏，比不沉淀更糟。\n\n",
    );
    out.push_str("1. **归纳总结**：对上述短期记忆进行归纳，提炼核心概念、抽象经验、可复用模式（不要记具体细节）；\n");
    out.push_str(
        "   涉及代码或外部事实的结论，先用 fs_read / tavily_search / doubao_search / http_fetch 核实；查不到就写得保守些，不要把猜测写成断言\n",
    );
    out.push_str(
        "2. **查询已有图谱**：用 search_memory 检查是否已有相关知识点（避免重复节点）；\n",
    );
    out.push_str(
        "   检索时带着联想——这条经验与哪些既有节点相关？看似无关的节点之间是否存在深层关联？\n",
    );
    out.push_str("3. **创建/更新节点**（仅在确有值得沉淀的知识时；没有就跳过本条）：\n");
    out.push_str("   - 新知识 → save_long_term_memory 创建节点\n");
    out.push_str("   - 已有相似节点 → update_memory 更新节点内容\n");
    out.push_str("   - 过大且可拆分的旧节点 → 拆分为子节点 + 概述父节点 + contains 关系\n");
    out.push_str("   - **声明来源**（每次 save_long_term_memory 都要做）：把本次归纳所依据的短期记忆 id 填入 source_short_term_ids，即文末【待沉淀的短期记忆】里每条的 [id=...]，可填多条\n");
    out.push_str("     节点只存摘要，原始细节住在 trace 里；只有声明了来源，框架才能把「节点 → 短期记忆 → 原始 trace」这条链写进库，日后从节点就能追回当时的原始记录\n");
    out.push_str("     ⚠️ 不填 = 该节点成为无源头的孤岛断言，无法回溯它是从哪次经历里归纳出来的\n");
    out.push_str("4. **建立关系**（联想必须落成显式边，两条路径）：\n");
    out.push_str("   - 新建节点 → save_long_term_memory 的 relations 参数顺带建边\n");
    out.push_str("   - 更新既有节点 → update_memory 的 relations 参数补边\n");
    out.push_str("   （related/contains/depends 等规范词优先；都不贴切就直接写你判断的关系名，会被原样保存与展示，不会被替换成「自定义」）；每条关系可带 weight（0~1）表示关联强度，知识图谱按它调边的粗细与浓淡，拿不准就省略、不要随手填一个中间值\n");
    out.push_str(
        "   ⚠️ 正文里提及 / 引用其他节点**不等于建边**——图谱遍历只认关系表，正文引用对检索不可达\n",
    );
    out.push_str("   - **新建节点不要零边入库**：孤岛节点多数不是真的无关联，只是缺一次关联检索——创建后若还没边，用它的核心概念换几个角度再 search_memory 查几轮，能连就连上；确认无关联再孤立\n");
    out.push_str("5. **评估重要性**：对「值得其他 Agent 优先参考」的通用方法论 / 模式 / 概念，用 update_memory 的 node_tags 字段加 'published' 标签——它标记的是**重要性/影响力**（用于图谱推荐起点的排序），**不是**可见性开关：知识节点在蜂巢内本就全局共享\n");
    // 状态闭环由框架负责：不再要求 Agent 自己改 status
    //
    // 背景：原步骤 6 要求 Agent 调 update_memory 把短期记忆 status 改为 settled，
    // 但模型经常漏调，导致同一批记忆在下次沉淀时被反复处理。现改为沉淀结束后
    // 由框架统一置位（见 MemoryDal::mark_short_term_settled）。
    //
    // 注意：技能文档里的同类说明**不改**——技能可能被其它框架复用，那里未必有
    // 框架兜底，仍然需要 Agent 自行处理状态；只有在 AI Orz 这套沉淀 prompt 下
    // 才由框架接管。
    // 技能沉淀：与图谱分工——图谱存「是什么 / 为什么」（抽象知识与关系），
    // 技能存「怎么做」（可复用的操作路径）。二者在同一批经验里一起产出，
    // 并用 node_type=skill 的节点 + distilled_from 边互相索引：
    // 技能正文不进图谱，但「有这个技能、它从哪些知识提炼而来」在图谱里。
    // 只写框架口径（参数怎么填、归属与状态由框架决定），方法论（什么值得成技能、
    // 何时算成熟、怎么发布）交给「自我进化」技能——两者重复会在改一处漏一处时漂移。
    out.push_str("6. **技能沉淀**（把「怎么做」固化下来）：\n");
    out.push_str(
            "   浮现出可复用的操作路径 / 做事方式时，沉淀成技能；已有同类就 `update_skill` 迭代，不要建重复技能。三件事一起做：\n",
        );
    out.push_str("   - **建技能**：`create_skill`，正文写在 content_input.content（skill.md）\n");
    out.push_str(
            "     ⚠️ **不要传 status**：Agent 创建的技能一律落到你的私有草稿（Draft），传 Published 会被服务端拒绝。它会自动出现在你的技能区里，下次干活就能用\n",
        );
    out.push_str(
            "   - **图谱登记**：`save_long_term_memory` 建一个 `node_type=skill` 的节点，**只写摘要**，正文留在技能里不进图谱\n",
        );
    // 约定出处：docs/design/thinking_graph_engine_design.md §3.6 —— skill 节点 node_tags 须追加技能 category（思维方法类即 thinking_method），检索侧按 tag 才能召回技能节点
    out.push_str(
            "   - **登记 tag**：该节点的 `node_tags` 在既有 tags 基础上**追加该技能的 category**（如思维方法类技能追加 `thinking_method`）——日后检索侧按 tag 召回技能节点全靠这一步登记\n",
        );
    out.push_str(
            "   - **建边**：该节点用 `distilled_from`（提炼自）连回源知识节点，源节点侧可用 `produces`（产出）指回\n",
        );
    out.push_str(
            "   - 同样要填 `source_short_term_ids`（这条技能所依据的短期记忆），让技能节点也有可回溯的源头\n",
        );
    // 淘汰/遗忘：只写框架口径（Expired 的语义与可逆性），判据交给自我进化技能。
    //
    // 为什么是 Expired 而不是 delete_skill：resolve_agent_skills 用
    // exclude_status=Expired 过滤 ⇒ 标 Expired 即移出 Agent 技能池、不再进 Prompt，
    // 效果等同「忘掉」；而记录保留、restore_skill 可恢复。delete_skill 不可逆，
    // 且它是 skill_management 面（不在沉淀白名单内），沉淀这种无人值守的内循环
    // 不该拿到不可逆动作。
    out.push_str(
            "   - **淘汰 / 遗忘**：发现自己的某个技能已过时、不再需要或本来就是错的 → `update_skill` 把它设为 `Expired`。它会即刻移出你的技能区（不再进你的 Prompt），但记录保留、日后可恢复——**忘掉也是进化的一种，但要留得下回头路**\n",
        );
    out.push_str(
        "   - ⚠️ 不要用 `delete_skill` 之类的方式永久删除技能：删除不可撤销，错了就真没了\n",
    );
    out.push_str(
            "   - **什么该成技能、什么时候算成熟、该淘汰什么、怎么发布 → 详见「自我进化」技能**（沉淀图谱是主业，技能沉淀是机会主义的，不要为了建而建）\n",
        );
    // Soul 沉淀：三层里的最高层、最低频。护栏写在这里，不交给「自我进化」技能：
    // 技能正文不一定被读到，而 Soul 的影响面是每一次唤醒，必须在任务清单里点名。
    out.push_str("7. **Soul 沉淀**（极少数情况才做，大多数批次应直接跳过）：\n");
    out.push_str("   只有「跨多个场景反复出现、长期稳定、能回答『我是谁 / 我怎么处事』」的风格或原则，才进入 Soul；单次偏好、临时情绪、一次性结论一律不进。\n");
    out.push_str("   - 用 `update_agent`（`id` 传你自己的 Agent ID）只更新 `soul` 字段：先读现有【灵魂设定】，在原文基础上做**最小改动**，保留既有风格，不要整段重写\n");
    out.push_str("   - 单次只改一个主题；改动必须在本次沉淀说明里写清依据（哪几条短期记忆 / 哪次纠正 / 哪条已验证经验）\n");
    out.push_str("   - **不碰**价值观、权限边界、安全红线——那属于人类主人的领地，你只遵循、不重塑；拿不准就留在图谱或技能层，等更多证据\n");
    out.push_str("   - Soul 一变会影响之后每一次唤醒，宁可少改、慢改\n");
    out.push_str("8. **状态无需处理**：本次待沉淀短期记忆的状态变更由框架在沉淀结束后统一完成，\n");
    out.push_str("   **你不要**调用 update_memory 去修改它们的 status（重复操作没有意义）。\n");
    out.push_str("   你只需专注按三层模型把内容归位；若某条确实不适合沉淀，忽略它即可。\n");
    // 第 9 条曾是「强制调用 save_short_term_memory 写入沉淀摘要」，这是夜间沉淀
    // 跑不完的直接原因：队列的输入被自己不断再生。产出已经由框架写进 Trace，
    // 沉淀不需要（也不允许）再记一笔短期记忆。
    out.push_str(
        "9. **不要写新的短期记忆**（禁止执行）：沉淀的产出按三层归位——知识进图谱、方法论进技能、极少数进入 Soul。\n",
    );
    out.push_str("   不要调用 save_short_term_memory 或 create_memory(memory_type='short_term') 再写一条「沉淀摘要」：\n");
    out.push_str(
        "   待沉淀的短期记忆是本轮的**输入**，框架在本批处理完就把它标记为已沉淀；你再写一条，\n",
    );
    out.push_str("   下一轮 prepare 会立刻取到它，沉淀就永远结束不了（曾因此把一次夜间沉淀拖成 520 轮模型调用）。\n");
    out.push_str("   本次沉淀做了什么、沉淀出哪些节点，框架已经写进 Trace，不需要你另记一笔。\n\n");
    out.push_str("## 认知要点\n\n");
    out.push_str("- 图谱是活的，每次沉淀都是迭代优化，不是机械合并\n");
    out.push_str("- 记抽象不记细节，可复用模式才沉淀\n");
    out.push_str("- **三层各归其位**：图谱记「是什么 / 为什么」，技能记「怎么做」，Soul 记「我是谁」——越靠上越稀有、影响越大，能留在低层就不要动高层\n");
    out.push_str(
            "- **图谱 vs 技能的分工**：抽象知识与关系进图谱，可复用的操作路径沉淀成技能；图谱里只留技能节点的摘要与 distilled_from 来源边，正文永远住在技能里\n",
        );
    out.push_str("- 沉淀时多问「为什么」：这批记忆背后的共性规律与本质是什么？\n");
    out.push_str(
        "  跨节点的联想（把看似无关的知识连起来）往往比新建节点更有价值——新边是图谱的增量智慧\n",
    );
    out.push_str("- 新老知识交替不是覆盖是迭代，推翻时用 opposite 关系保留痕迹\n");
    out.push_str(
            "- 知识节点在蜂巢内全局共享（无需标记即对所有 Agent 可见）；published 标签标记其中值得优先参考的高价值节点，以此为桥梁发现跨 Agent 的知识网络\n",
        );
    out.push_str("- 详见\"记忆认知\"技能的沉淀机制和新老知识交替章节\n\n");
    out.push_str("开始沉淀吧。\n\n");
}

/// 意图指令尾部：追加在 base 的**同一条 user 消息尾部**
///
/// 之所以不放进 System：System 必须与 Phase 2 逐字节一致，否则 Phase 1
/// 初始 Prompt 的前缀在 Phase 2 请求里整体失效（prompt cache 无法命中）。
fn intent_analyze_tail(builder: &DefaultPromptBuilder) -> String {
    let mut out = String::new();
    out.push_str("\n\n");
    push_intent_analyze_instructions(&mut out);
    builder.push_intent_thinking_base(&mut out);
    builder.push_intent_revision(&mut out);
    out.push_str(
        "\n\n现在开始：在思考中走完 Step 1~5，然后按上面的 INTENT_ANALYSIS_START/END 锚点格式输出最终 JSON。",
    );
    out
}

/// Reflex 专属区块：有内容才拼，标题风格与 base 区块一致。
///
/// 空正文整块跳过——不产出「标题 + 空 body」这种对模型是噪音、对排查是误导的块。
fn push_reflex_section(out: &mut String, title: &str, body: &str) {
    let body = body.trim();
    if body.is_empty() {
        return;
    }
    out.push_str("\n\n===== 【");
    out.push_str(title);
    out.push_str("】 =====\n");
    out.push_str(body);
    out.push('\n');
}

/// Reflex 旁路大脑场景指令尾块（追加在 base User 区块之后）。
///
/// 场景词告诉 Agent 五件事：现在是旁路反思阶段（过程中贴补丁 / 退出时复盘）、当前
/// 项目任务、编译产物只给编号+地址（正文按需 fs_read）、用 ontology 工具读图谱与
/// 本体提升认知、索引 JSON 怎么落盘归档。
/// 工具集由 `ThinkingScene::Reflex` 白名单收敛（FS / 产物 / 项目任务 / neural /
/// ontology / self_evolution），这里只声明任务，不重复列举工具实现细节。
fn reflex_tail(
    fs_path: &str,
    source_path: &str,
    project_id: &str,
    task_id: &str,
    scene: crate::models::prompt_builder::ReflexPromptScene,
) -> String {
    let mut out = String::new();
    out.push_str("\n\n===== 【Reflex 旁路思考阶段约束】 =====\n\n");
    out.push_str("你当前处于 reflex 快速响应模式的**旁路反思阶段**。常规唤醒主循环此刻未运行。\n");
    match scene {
        crate::models::prompt_builder::ReflexPromptScene::Guidance => {
            out.push_str("本次是**过程中指导**：给编译产物贴补丁，让快判下一帧就按新内容执行。\n\n")
        }
        crate::models::prompt_builder::ReflexPromptScene::Review => out.push_str(
            "本次是**退出复盘**：在已有产物基础上总结规律、沉淀知识，它是及时反思的延伸。\n\n",
        ),
    }

    out.push_str("## 编译产物（正文不进你的上下文，按需自查）\n");
    out.push_str("【当前 Reflex 编译产物索引】只给了 build 号、平台侧基础操作与文件相对路径。");
    out.push_str("**不要把产物正文当成上下文**——需要时用 `fs_read` 读对应文件，");
    out.push_str("改完 `fs_write` 覆盖写回即贴补丁：\n");
    out.push_str("- `reflex/script.rhai`：**动态决策脚本（主路径，必须写）**。运行时把一拍积压的游戏帧整批放进 `input.signals[]` 原样交给它，");
    out.push_str("由脚本自己解析并返回**动作列表**；框架不再替游戏解析字段。契约见 GAME_ONBOARDING_GUIDE §3.2：");
    out.push_str("`fn decide(input) -> #{ route, actions, ... }`，`route` 取 act / cerebellum / tactic / brain / wait；");
    out.push_str(
        "`cerebellum` 是**问一个问题**：给 `ask`（问题 + 关键上下文）+ `actions`（兜底动作），\
         答案回填 `input.brain` 后框架带**同一批帧**重跑 `decide`，由脚本自己消费结论；\
         `timeout_ms` 按游戏节奏声明（800~5000，实时游戏调低，只约束小脑）。",
    );
    out.push_str(
        "`tactic` 是**问战术大脑**（回合制专用，你自己的大脑模型同步单次、零工具）：\
         和小脑同形——给 `ask` / `options` / 兜底 `actions`，答案回填后同批重跑；\
         它不受 `timeout_ms` 限制，失败强制退回小脑，不异步升级战略脑。",
    );
    out.push_str(
        "宿主函数 `mem_*` 保存跨批观察；所有判断都显式写在脚本里，不要依赖任何隐式兜底。\n",
    );
    out.push_str("- `reflex/manual.md`：**战术手册**（理念 / 打法思路），写脚本前先读它；\n");
    out.push_str("- `reflex/game_manual.md`：**游戏说明书**，列出这款游戏的**全部操作**，");
    out.push_str("  脚本 `actions` 只能取这里定义过的动作；\n");
    out.push_str("- `reflex/protocol.json`：**输入协议快照**（框架从技能 `game.protocol.json` ");
    out.push_str("编译生成），`bindings` 的 key 就是**平台侧基础操作键**（索引里已列出）；");
    out.push_str(
        "**只读**，不要手改。发现 IDL 有问题时，用 `update_skill_file_content` 改对应技能的 ",
    );
    out.push_str(
        "`game.protocol.json`：框架会自动重编译快照并刷新执行注册表，无需重新注册索引。\n",
    );
    out.push_str("⚠️ 动作写法：脚本 `actions` 用协议 key（如 `game_action_move.up`）；**脚本是唯一主路径**。\n");
    out.push_str("build 号由框架自动更新，你不用维护；改哪份就覆盖写哪份，未改的别动。\n");
    out.push_str("脚本的结算结果（route、动作、判据、记忆快照）已由快判写进 trace，");
    out.push_str("复盘看结果即可，不必把正文整份读进思考。\n\n");

    out.push_str("## 用本体提升认知（过程中随时可用）\n");
    out.push_str("base 里的【本体词表】给出实体类 / 关系词 / 属性 / 同义的规范词，但**不含继承链与边的类约束**；");
    out.push_str("要知道某类是否属于另一类、某条关系允许哪两类节点，用 ontology 工具现查骨架，别按字面推断。\n");
    out.push_str("- **校验动作**：查游戏的动作本体 / term_key / 概念关系，核对 `game_manual.md` 的操作是否与本体一致、");
    out.push_str("脚本里的动作是否是合法协议 key。**读优先于猜**：写新动作 / 新规则前先查本体，别凭字面编造 term_key。\n");
    out.push_str("- **按需取知识**：用 `search_memory` / `query_memory` 按本体实体类与关系词组织检索（不是拿整句原文去搜），");
    out.push_str("命中知识节点后用 `get_knowledge_graph` 或 `search_memory(seed_node_ids=[...], traversal_depth=1)` 沿关系边展开；");
    out.push_str("查某个用户的认知时，用户 id 在 `node_name` 末尾全角括号 `（{user_id}）` 里，要精确比对（别用裸 contains，");
    out.push_str(
        "`123` 会误命中 `user_123`），并看 `user_context` / `user_preference` 等维度 tag。",
    );
    out.push_str("只把最相关的 3~5 条**结论 + 来源 node_id / 关系链**用于本次判断，不要把检索流水或原始 JSON 塞进产物。\n");
    out.push_str("- **按需取技能**：先核对【已装 Reflex 技能索引】有没有现成战术；要找库里更好的打法就用 `search_skills` / `search_skill` ");
    out.push_str(
        "按关键词检索，再用 `get_skill` 读全文（含 `skill.md`）。复盘沉淀前先搜一次同题技能，",
    );
    out.push_str("避免造重复的；需要新动作时优先复用游戏说明书里已有的操作。\n");
    out.push_str("- **记忆自动兜底，无需你手动补写**：上下文压缩轮与本次最终返回（Final），");
    out.push_str("框架都会把本轮完整工作**自动总结为短期记忆**——你不必为了「别丢上下文」而专门 ");
    out.push_str("`save_short_term_memory`，漏调也不会缺记忆。");
    out.push_str("这两条是「工作总结」兜底，不是知识沉淀：跨会话值得留存的抽象知识 / 关系，");
    out.push_str(
        "退出复盘时仍要用 ontology 工具把它们写进知识图谱，写节点时用 `source_short_term_ids` ",
    );
    out.push_str("标注来源，串起溯源链。\n\n");

    out.push_str("## 主动拉取：读不读、多快读，由你写在产物里\n");
    out.push_str("多数游戏不会主动推状态。需要实时决策的对局，在下面要写入的产物 JSON **顶层**加 `poll` 段，");
    out.push_str(
        "会话内就按间隔调平台工具读状态，包成决策信号（`source` / `kind` 由你定）投进快通道：\n",
    );
    out.push_str(
        "```json\n\"poll\": {\n  \"enabled\": true,\n  \"tool_name\": \"game_read_state\",\n",
    );
    out.push_str("  \"args\": {\"game_id\": \"chess\"},\n  \"interval_ms\": 1000,\n");
    out.push_str("  \"signal\": {\"source\": \"game\", \"kind\": \"state\", \"payload_pointer\": \"/body/state\"}\n}\n```\n");
    out.push_str("- `tool_name` 写工具的**全局唯一 name**（不是运行时 id）；工具要先在常规唤醒里用 `create_tool` ");
    out.push_str(
        "注册并挂 `reflex` tag。⚠️ Reflex 场景不放通 `tool_management`，**不要在旁路里造工具**。\n",
    );
    out.push_str(
        "- 工具不存在 / 未绑定 / 未挂 `reflex` tag 时**立即停**：用 `send_message` 给发起用户发一条完整清单（工具名、协议、配置、参数 schema、tag `reflex`、绑定到本 Agent），等用户回复「已创建并绑定」后再继续；不要用 shell/browser 绕过，不要循环重试或伪造 binding。拿不到 user_id 就把同一段作为本轮最终答复。\n",
    );
    out.push_str("- `interval_ms` 钳在 100~60000ms：开局前用慢间隔（如 3000ms）看界面找开局按钮；");
    out.push_str(
        "确认进入对局后按游戏给出的节奏调——象棋这类慢节奏 3000~5000ms，实时帧游戏读状态里的 `recommended_poll_ms`（如 150ms/帧）并按 `frame` 增量自检跳帧，别写死 500ms。\n",
    );
    out.push_str("- 改完 `poll`（间隔 / 工具 / 开关）随产物发布立即生效，不必重启会话；`enabled: false` 暂停拉取。");
    out.push_str("低频场景（私信 / 游戏内消息）不要开 poll，走消息路由让旁路思考主导即可。\n");
    out.push_str("- 拉取失败只告警、不产信号、不改会话；外部信号入口仍可推状态，别把 poll 当成唯一状态源。\n");
    out.push_str("### 节奏由脚本动态控制\n");
    out.push_str("- `poll.interval_ms` 只是**初始基线**；脚本在 `decide` 返回 `poll_interval_ms` 即直接改会话拉取间隔");
    out.push_str("（`0` = 暂停），不需要旧的 `poll_tune` 场景表 / 小脑调参。");
    out.push_str(
        "用 `mem_*` 记住当前阶段，脚本自己决定下一段读多快（登录 → 匹配 → 加载 → 对局 → 结算）。\n",
    );
    out.push_str(
        "- 需要停下来等大脑处理流程操作时返回 `route: \"brain\"`，**同时给 `actions` 兜底动作**：",
    );
    out.push_str(
        "大脑思考期间框架照常下发它们，场面不会停住；确实什么都不该动，就往 `actions` 里放 wait 类元动作。\n",
    );
    out.push_str("- 策略本身失效（反复绕圈、动作都试过）时返回 `route: \"brain\"` + `brain_reason: \"strategy\"`，");
    out.push_str("并把**具体问题与场景诉求**写进 `ask`——大脑只需拿着你的结论和诉求去改脚本，不再靠框架猜字段；");
    out.push_str("策略更新完成即推进策略轮次。\n");
    out.push_str(
        "- 小脑不可用（超时 / 未绑定）时框架直接按你给的 `actions` 继续，**不会**升级大脑。\n\n",
    );

    out.push_str("## 当前任务上下文（本条消息所属，直接使用）\n");
    out.push_str(&format!("- project_id: `{}`\n", project_id));
    out.push_str(&format!("- task_id: `{}`\n", task_id));
    out.push_str(
        "这是前端项目/任务对话框带来的真实上下文（默认对话则由本次 reflex 会话绑定兜底），",
    );
    out.push_str("不是查询哨兵，本次产物归到上面的 task_id。\n");
    out.push_str("⚠️ 一个 Reflex Agent 同一时刻只服务一款游戏：锚点文件只有一份，");
    out.push_str("后一次反思覆盖前一次。用户要换游戏时先退出 reflex 再重新进入。\n\n");

    match scene {
        crate::models::prompt_builder::ReflexPromptScene::Guidance => {
            out.push_str("## 本次任务：判断并即时落地\n");
            out.push_str("1. 用户要玩的是哪款游戏（game_id / game_name）；\n");
            out.push_str("2. 要加载哪些 reflex 技能（skills：技能 name 列表）；\n");
            out.push_str(
                "3. 用 `fs_write` 写/改 `reflex/script.rhai`（主路径，覆盖写即补丁）；需要时同步 ",
            );
            out.push_str("`manual.md` / `game_manual.md`。可复用的判断抽成脚本内函数；需要跨对局复用时从技能 ");
            out.push_str(
                "`reflex.script.rhai` 复制；**跨游戏通用**的（帧解析 / 缓存去重 / 网格判定）先用 ",
            );
            out.push_str(
                "`list_policy_fragments` 查策略中心的现成片段、以 `ns::fn(...)` 引用，别复制粘贴。",
            );
            out.push_str("写脚本前先 `fs_read` 说明书与本体确认动作合法；\n");
            out.push_str(
                "   需要实时读状态时，把 `poll` 段一并写进产物 JSON（见上方口径）；脚本用 ",
            );
            out.push_str("`poll_interval_ms` 直接控制下一段节奏。\n");
            out.push_str("4. 结论写进 reflection（本次改动 / 下一帧怎么走）。它**不参与快判**，");
            out.push_str("只供退出复盘时参考。\n");
            out.push_str("5. 最终回答给用户一份简短说明：本次改了哪些产物、下一帧按什么执行；");
            out.push_str("**不要在最终回答里重复输出索引 JSON**——它已由上面的 fs_write 落盘。\n");
            out.push_str("## 给用户答复的方式（二选一）\n");
            out.push_str(
                "- 方式一：思考中用 `send_to_user`（Send Chat Message 工具）主动把话发给用户；\n",
            );
            out.push_str("- 方式二：直接把要保留 / 发给用户的话写清楚在最终响应里，框架会像常规流程的 final 一样，把 Final 正文自动回一条消息：有来源消息就回发送者；内部指令（无来源消息）回任务 owner。\n");
            out.push_str("⚠️ 两种方式不要重复投递同一份内容。确实无需回复时，最终响应恰好只输出 `NO_REPLY`（独占全文、不加标点或解释），框架不会回发。\n\n");
        }
        crate::models::prompt_builder::ReflexPromptScene::Review => {
            out.push_str("## 本次任务：复盘总结与沉淀\n");
            out.push_str("复盘是及时反思的延伸，分两步，**两步都要做**：\n");
            out.push_str("1. **先固化产物**：把本次会话里验证过的更好战术 / 打法思路 / 决策逻辑，");
            out.push_str("用 `fs_write` 覆盖写回对应产物文件（手册写 `manual.md`、动作写 ");
            out.push_str("`game_manual.md`、定稿决策逻辑写 `script.rhai`）；发现更好的就写进去，");
            out.push_str("写前 `fs_read` 现有正文与本体校验，不确定的不要硬编；\n");
            out.push_str("2. **再总结沉淀**：结合产物正文与【已装 Reflex 技能索引】，");
            out.push_str("总结规律、找到更好的知识与解决方案，把可复用的打法思路写回技能 ");
            out.push_str(
                "`skill.md`，可复用的决策脚本写回技能 `reflex.script.rhai`（原文保存，供后续产物复用），",
            );
            out.push_str("抽象知识 / 关系写进知识图谱（ontology 工具）。用 ");
            out.push_str(
                "`update_skill_file_content`：skill_id 取【已装 Reflex 技能索引】条目的 id，",
            );
            out.push_str("filename 用 `skill.md` / `reflex.script.rhai` / `game.protocol.json`；");
            out.push_str("写 `reflex.script.rhai` 会先编译、再落脚本资产并自动回写 `reflex.script` 声明（编译失败会被拒）；");
            out.push_str("拿不到 expected_updated_at 传 null。\n");
            out.push_str(
                "   其中**跨游戏通用**的纯函数（帧解析 / 缓存去重 / 网格与坐标 / 动作组拼装）不要只留在游戏脚本里：",
            );
            out.push_str(
                "先 `list_policy_fragments` 查有没有现成的，没有就 `save_policy_fragment(name, body, description)` 注册到策略中心，",
            );
            out.push_str(
                "脚本改用 `ns::fn(...)`；`description` 写「用途 + 导出函数签名 + 中英文关键词」，它同时是 `keyword` 的检索面。",
            );
            out.push_str("游戏专有的规则函数留在该游戏脚本，别污染公共库；旧片段只加函数、别改已有签名（改了只有运行期才报错）。\n");
            out.push_str("3. 最终回答给用户一份**复盘报告**：本次改了哪些产物 / 动作 / 战术、");
            out.push_str("总结了哪些规律、沉淀了哪些知识与技能，让用户据此确认；");
            out.push_str("**不要在最终回答里重复输出索引 JSON**——它已由上面的 fs_write 落盘。\n");
            out.push_str("⚠️ 复盘虽由内部指令触发、没有对话发送者：Final 正文仍会自动回一条消息给本任务的归属用户（owner），框架不改写一个字；确实无需回复时最终响应只输出 `NO_REPLY`（独占全文）。\n\n");
        }
    }

    out.push_str("## 编译发布（必须，按顺序）\n");
    out.push_str(&format!(
        "1. 用 `fs_write` 把下面的索引 JSON 写入 `{}`（路径相对你的工作目录）；\n",
        fs_path
    ));
    out.push_str(&format!(
        "2. 用 `register_artifact_from_path` 把索引注册为任务产物：source_path=`{}`，name=`reflex-artifact`，project_id / task_id 就用上面【当前任务上下文】的两个 id，不要再查；\n",
        source_path
    ));
    out.push_str(
        "   ⚠️ 这一步就是**编译发布**：框架会把工作区的 `manual.md` / `game_manual.md` / ",
    );
    out.push_str("`script.rhai` 与从技能协议编译出的 `protocol.json` 一并登记到同一任务产物，");
    out.push_str("并从任务产物重载生效快照。\n");
    out.push_str(
        "3. 工作区 `reflex/` 只是**编译前暂存**：可以自由改，但只有重新注册索引才会发布生效；",
    );
    out.push_str("四份正文与协议快照**无需单独注册**（单独注册也不会触发编译发布）。\n");
    out.push_str("4. 索引只存 game_id / skills 与说明，正文由你用 FS 工具直接管；");
    out.push_str("game_id / skills 至少给出一个，否则主路径认为未加载技能。\n");
    out.push_str(
        "若指导不足以判断游戏，就把 game_id / skills 留空，并在 reflection 写明需要补充什么。\n",
    );
    out
}

/// 意图识别专用指令块（完全静态，盲插在 base 之后即可）
fn push_intent_analyze_instructions(result: &mut String) {
    // ==================== 阶段一：输入理解专用指令（核心）====================
    result.push_str("### 阶段一：输入理解专用指令（仅限 IntentAnalyze 场景）\n\n");

    result.push_str("===== 【输入理解阶段】IntentAnalyze 场景约束（非常重要！）=====\n\n");
    result.push_str("## 你的任务：只做理解，不做执行\n\n");
    result.push_str("你当前处于正式干活前的「审题阶段」。本阶段你的唯一目标是产出一份结构化的理解结果，然后就结束本轮思考。\n\n");
    result.push_str("✅ 必须做：\n");
    result.push_str(
        "   1. 在思考中严格按下方「理解 SOP 五步走」执行一遍，每一步都要有实质思考，不要跳过\n",
    );
    result.push_str("   2. 必须执行多步检索：至少调用一次 search_memory（关键词语义检索，traversal_depth>0 时同步展开知识图谱关联网络）+ 一次 query_memory 或 recommend_seed_nodes；按任务需要用 search_skills / search_skill 查一次技能库（「直答前置判断」命中时全额豁免；100% 全新无历史的闲聊可豁免记忆检索，但必须在思考中明确说明理由）\n");
    result.push_str("   3. 关键词联想要充分展开，联想扩展词与基础关键词一起写入 key_terms\n");
    result.push_str("   4. 最终输出严格的 JSON 对象，字段完整可被解析\n");
    result.push_str("   5. 「直答前置判断」命中时，直接把给用户的答复写进 direct_answer，并跳过下方 Step 1~5\n\n");
    result.push_str("❌ 严格禁止做（任何违反都将导致此阶段结果作废）：\n");
    result.push_str("   1. 严禁执行任何行动/工具调用——禁止调用 send_message / send_task_assignment_message / send_message_to_agent：不准给任何用户/Agent 发消息\n");
    result.push_str("   2. 严禁编造无来源信息——禁止调用 create_task / update_task / create_project / update_project / update_memory 状态写入类工具；不准改动任何系统状态（只有 save_short_term_memory 内部记忆写入是允许的，若你需要临时记录东西）\n");
    result.push_str("   3. 如果信息不足必须把澄清问题写进 need_clarification——禁止做任何外部 API 调用、shell 执行、文件读写类工具；除「直答前置判断」命中的简单问题外，禁止把对用户的回复写进 Final（哪怕你 100% 知道答案）\n\n");

    result.push_str("## 直答前置判断（先做这一步，命中则其余步骤全部跳过）\n\n");
    result.push_str("如果【当前消息】完全满足以下**全部**条件，可以直接在意图阶段作答：\n");
    result.push_str("- 是简单问题或闲聊：问候/客套/常识/概念解释/简单事实/单步操作指引\n");
    result.push_str("- 不依赖长期记忆、知识图谱、项目或任务状态、用户偏好\n");
    result.push_str("- 不需要调用任何工具（不查库、不读写文件、不发消息、不改状态）\n");
    result.push_str("- 没有指代歧义，无需向用户澄清\n");
    result.push_str("- 你能用 1~3 句话给出确定、完整、无需后续跟进的答复\n\n");
    result.push_str("命中时：跳过下方 Step 1~5，把答复写进 direct_answer，其余字段按真实判断填写（key_terms / retrieved_context / related_skills / need_clarification 留空，thinking_intensity_offset 填 0，summary 写一句话理解结论）；不要为了凑字段编造检索结果。\n");
    result.push_str(
        "只要有任何一条不满足（包括「把握不准」），direct_answer 必须留空，正常走 Step 1~5。\n\n",
    );

    result.push_str("## 理解 SOP 五步走（在思考中严格按此顺序执行）\n\n");
    result.push_str("### Step 1：意图识别\n");
    result.push_str("在思考中先把【当前消息】归类，写出你判断的依据：\n");
    result.push_str("- Question：提问型（要信息/问进度/问规则/请教）\n");
    result.push_str("- TaskRequest：任务型（提需求/安排工作/要产出）\n");
    result.push_str("- Confirm：确认型（同意/否定/选择/拍板）\n");
    result.push_str("- FollowUp：追问型（承接之前某条回答/产出的继续追问）\n");
    result.push_str("- ClarificationResponse：澄清响应型（针对你前面追问的答复）\n");
    result.push_str("- Chat：闲聊型（打招呼/客套/社交礼貌）\n");
    result.push_str("- Mixed：混合型（多类意图，拆分说明）\n");
    result.push_str("意图类型写入 intent_type 字段；置信度 0.0~1.0 自己打分写入 confidence。\n\n");

    result.push_str("### Step 2：指代与上下文消歧\n");
    result
        .push_str("1. 仔细读【前序消息】+【相关记忆（摘要）】+【项目/任务上下文】+【用户画像】\n");
    result.push_str("2. 找【当前消息】中的指代短语：这/那/上次/那个/他/按之前定的来 等\n");
    result.push_str("3. 在思考中把每个指代对应到具体对象（project_id/task_id/message_id/某个人物…），写进 resolutions 数组，每条格式：\"\\\"XXX\\\" → YYY\"\n");
    result.push_str("4. 读完所有上下文仍无法确定 → 写进 need_clarification，不要硬猜\n\n");

    result.push_str("### Step 3：关键词抽取与联想扩展\n");
    result.push_str("这一步不只是提取，更重要的是联想扩展，为后续检索提供丰富的 query 基础。\n\n");
    result.push_str("3.1 基础关键词抽取：\n");
    result.push_str("从【当前消息】+ 消歧后的具体对象中，抽取关键实体和核心短语：\n");
    result.push_str("- 显式实体：项目名/任务名/产品名/人名/专有名词/技术术语\n");
    result.push_str("- 隐式语义：核心动词短语（推进进度→进度查询、对比方案→方案比较）\n");
    result.push_str("- 情感倾向词：急迫/犹豫/不满/期待（影响执行优先级判断）\n\n");
    result.push_str("3.2 关键词联想扩展（在思考中展开，不要跳过）：\n");
    result.push_str("对每个基础关键词，思考它的关联概念并扩展：\n");
    result.push_str("- 同义/近义词：用户说方案A → 也搜索 proposal A / 备选方案A\n");
    result.push_str("- 上下游概念：用户说部署 → 关联测试/回滚/监控/配置变更\n");
    result.push_str("- 时间关联：用户说上次 → 思考上次是什么时候 → 搜索对应时间段的记忆\n");
    result.push_str("- 因果关联：用户说为什么失败 → 关联错误日志/最近变更/依赖状态\n\n");
    result.push_str("3.3 把基础关键词 + 联想扩展词都写进 key_terms 数组（5~12 个），\n");
    result.push_str("这些词将直接用于 Step 4 的多角度检索，越丰富检索越全面。\n\n");

    result.push_str("### Step 4：自主信息获取与知识 / 技能精选（本阶段完成全部信息获取）\n");
    result.push_str("本步直接决定后续执行阶段的信息完备性：**下游不会再按 key_terms 机械宽召回，也不会机械召回方法技能**，只会消费你写进 retrieved_context 的知识集合与 related_skills 的技能集合。因此检索要一次做到位，输出要宁缺毋滥。\n\n");
    result.push_str("4.1 按【本体词表】组织检索，而不是随机试词：\n");
    result.push_str("- 实体类决定 node_type 口径，关系词决定图谱遍历方向，属性定义决定可比较事实怎么取；同义映射用于归并扩展词\n");
    result.push_str("- 语义检索命中后沿关系边展开（search_memory(query=核心概念, traversal_depth=1~2) 或 seed_node_ids=[节点id]）；关系链本身就是信息：A 依赖 B、A 衍生自 C、A 取代了 D\n");
    result.push_str("- 结构化条件用 query_memory（tags / node_type / task_id / 属性过滤）精确定位；冷启动用 recommend_seed_nodes(topic=用户问题主题) 拿种子再展开\n");
    result.push_str("- 用户认知：user_id 在 node_name 末尾的全角括号里；先 search_memory(keyword=user_id 用户认知, tags=[\"user_context\"], node_type=concept/preference)，再按相关关系展开；user_id 必须精确匹配，别把 user_123 当成 123\n\n");
    result.push_str("4.2 多轮检索：\n");
    result.push_str("- **工具分工**：消息原文只能靠 `list_messages`（按时间线继续前翻）/ `search_messages`（语义 / 关键词）查；记忆摘要用 `search_memory` / `query_memory`，再按 `[...]` 内 ID 展开全文。两者不是一回事，别拿记忆摘要当消息原文\n");
    result.push_str("- 用 Step 3 的关键词组合检索短期记忆与知识图谱；第一批不够相关就换组关键词再搜一轮，不要一次不中就放弃\n");
    result
        .push_str("- 必要时用 list_messages 补最近对话中用户的类似需求与你之前给过的承诺或结论\n");
    result.push_str("- 如果判定无历史可检索（100% 全新话题），必须在思考中说明理由，且 retrieved_context 留空\n\n");
    result.push_str("4.3 只保留最相关的知识集合（写入 retrieved_context）：\n");
    result.push_str("- **只保留 3~5 条**你确认后续阶段真正用得上的知识；宁缺毋滥，不要贴检索流水、低相关索引行或整段原始 JSON\n");
    result.push_str("- 每条 1~2 句：结论 + 来源（[记忆]/[图谱]/[对话] + node_id / message_id / 关键关系链），后续阶段拿到就能直接用\n");
    result.push_str("- 去重并按价值排序，最相关的放前面；用户认知与当前任务强相关的优先\n");
    result.push_str("- 写进 retrieved_context 数组；直答分支必须为空数组\n\n");
    result.push_str("4.4 只保留最相关的技能集合（写入 related_skills）：\n");
    result.push_str("- 按任务需要用 search_skills（语义/混合检索）或 search_skill（关键词/tag）查技能库；只有后续阶段确实要按其方法执行的技能才留下，不要因为搜到了就塞满\n");
    result.push_str("- **最多 3 条**，每条 1 句：`skill_id={id} | 名称：{name} | 本轮用途：{为什么要用它 / 用在哪一步}`；Phase 2 会按 skill_id 自行 `get_skill` 读全文\n");
    result.push_str(
        "- 没有相关技能就写空数组，并在思考中说明「本轮无需加载技能」；直答分支必须为空数组\n\n",
    );

    result.push_str("### Step 5：综合研判与总结\n");
    result.push_str("5.1 信息完备性检查：\n");
    result.push_str("- 回顾 Step 1~4 的全部产出，检查是否有信息缺口\n");
    result.push_str("- 如果消歧失败 / 混合型意图优先级不清 / 需求边界不明 / 需要用户决策\n");
    result.push_str(
        "  → 把要问用户的具体问题逐条写进 need_clarification（问题尽量用选择题形式，不要开放式）\n",
    );
    result.push_str(
        "  → 澄清即本轮终态：这些问题的原文会**直接作为给用户的回复**发出，跳过检索与执行\n",
    );
    result
        .push_str("  → 因此每条必须独立可读、自成一句，不要写「如上次所说」这类依赖上下文的表述\n");
    result.push_str("- 如果理解充分 → need_clarification = []\n\n");
    result.push_str("5.2 形成理解结论：\n");
    result.push_str("- 在思考中用 1~2 句话总结：我理解用户想要 XXX，相关的背景信息有 YYY\n");
    result.push_str("- 这个总结将直接作为下一阶段执行的输入，务必准确、完整、可执行\n");
    result.push_str("- 写进 summary 字段\n\n");

    result.push_str("## 最终输出规范（必须严格遵守）\n\n");
    result.push_str("你输出的【最终 Final 内容】必须严格符合以下格式：\n");
    result.push_str("- Final block MUST start with `--- INTENT_ANALYSIS_START ---` followed by pure JSON and end with `--- INTENT_ANALYSIS_END ---`\n");
    result.push_str("- 中间 JSON 对象必须严格符合以下 schema（9 个字段全包含，不要省略）：\n\n");
    result.push_str("JSON Schema 字段说明：\n");
    result.push_str("- intent_type：字符串，取值为 Question | TaskRequest | Confirm | FollowUp | ClarificationResponse | Chat | Mixed\n");
    result.push_str("- confidence：数字，0.0 到 1.0，你对自己意图判断的置信度\n");
    result.push_str("- key_terms：字符串数组，5~12 个关键词（基础抽取 + 联想扩展）\n");
    result.push_str(
        "- resolutions：字符串数组，指代消歧映射结果，每条格式 \"\\\"XXX\\\" → 具体对象\"\n",
    );
    result.push_str("- retrieved_context：字符串数组，你自主检索后精选的 3~5 条最相关知识（结论 + 来源 id / 关系链）；不是检索日志，也不要原始 JSON\n");
    result.push_str("- related_skills：字符串数组，最多 3 条相关技能；每条 `skill_id={id} | 名称：{name} | 本轮用途：{为什么要用 / 用在哪一步}`；没有就空数组，直答分支必须为空数组\n");
    result.push_str(
        "- need_clarification：字符串数组，需要向用户澄清的具体问题（空列表 = 理解充分）\n",
    );
    result.push_str("- direct_answer：字符串，只在「直答前置判断」命中时填写给用户的最终答复；其余情况必须为空字符串 \"\"\n");
    result.push_str("- thinking_intensity_offset：整数，-50 到 50，你对【后续正式执行阶段】思考强度的推荐偏移（相对配置基准；系统按基准剩余空间折算后直接下发，不再另行判断）。0 = 与基准相当；正数 = 比基准更深，负数 = 比基准更浅；刻度参考：-50 明显更浅（几乎无需推理）、-30 浅一些（少量检索就能答）、-10 稍微浅一点、+10 稍微深一点、+30 更深（多轮推理或多次工具调用）、+40 深很多（复杂任务、反复验证）、+50 明显更深（穷尽式排查与充分自证）。任务复杂 / 多步执行 / 需反复验证取正，简单问答或闲聊取负；只按任务相对基准的深浅判断，不按身份或情绪，拿不准填 0\n");
    result.push_str("- summary：字符串，一句话总结你最终理解的用户需求\n\n");
    result.push_str("示例 JSON（请严格模仿此结构，字段名和类型必须一致）：\n");
    result.push_str("--- INTENT_ANALYSIS_START ---\n");
    result.push_str("{\n");
    result.push_str("  \"intent_type\": \"FollowUp\",\n");
    result.push_str("  \"confidence\": 0.85,\n");
    result.push_str("  \"key_terms\": [\"项目X\", \"方案A\", \"进度\", \"上次那个方案\"],\n");
    result.push_str(
        "  \"resolutions\": [\"\\\"上次那个方案\\\" → project=proj_123, task=task_456\"],\n",
    );
    result.push_str("  \"retrieved_context\": [\"[图谱] 项目X 方案 A 已定稿并依赖任务 task_456（node_id=kn_789 → related → task_456）\", \"[记忆] 用户上次明确要求结论先给、细节后补\"],\n");
    result.push_str("  \"related_skills\": [\"skill_id=sk_review | 名称：代码评审流程 | 本轮用途：评审方案 A 的落地代码时按该流程逐项检查\"],\n");
    result.push_str("  \"need_clarification\": [],\n");
    result.push_str("  \"direct_answer\": \"\",\n");
    result.push_str("  \"thinking_intensity_offset\": 10,\n");
    result.push_str(
        "  \"summary\": \"用户想知道项目 X 中之前讨论过的方案 A 的当前推进进度与结果\"\n",
    );
    result.push_str("}\n");
    result.push_str("--- INTENT_ANALYSIS_END ---\n\n");
    result.push_str("直答示例（仅命中「直答前置判断」时）：\"direct_answer\": \"你好，我是你的接待助手，有什么可以帮你？\"，其余数组留空。\n\n");

    result.push_str("===== 【输入理解阶段】指令结束 =====\n");
}
#[cfg(test)]
#[path = "default_tests.rs"]
mod tests;
