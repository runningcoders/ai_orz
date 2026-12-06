//! 反射快通道决策（domain 实现，经 trait 注入 ReflexHost）。
//!
//! 规则集是死的候选生成器，技能手册是活的战术判据：
//! 1. 每套规则集跑 `decide_all`，收集**全部命中分支**（含集内优先级），
//!    按 (分支声明序, 技能声明序) 全局排序、按 action_key 去重；
//! 2. 最高优先级与次选的**优先级差距够大** → 规则集意见明确，直返最优；
//! 3. 差距小 / 零命中 → 升级小脑：把**全部可行操作**交小脑，结合战术手册选最优；
//!    state 里明确区分「规则集命中（带优先级）」与「全部可行操作」；
//! 4. 小脑置信度低 / 降级 / 答案缺失 → 标记 `needs_reflection` 供后续反思复盘，
//!    执行上回退到第一候选；连候选都没有则安全 `Wait`。
//! 5. poll 调参是同帧第二个小脑问题：动作一旦确定立即下发返回，调参作为
//!    `GuidanceKind::PollTune` 特殊内部消息交给小脑 worker 异步判定；
//!    判不了再转一条内部消息给大脑，绝不阻塞下一次拉取/执行。
//!
//! ⚠️ 优先级差距只比较**分支声明位置的差**，不用技能下标放大差距：跨技能的同级
//! 命中视为并列，仍交给小脑——这正是「规则集打架」需要战术判断的场景。

use async_trait::async_trait;
use common::api::PaginationParams;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::models::cortex_types::ImagePart;
use crate::models::reflex_artifact::{ReflexArtifact, ReflexPollSpec};
use crate::models::skill::{REFLEX_RULESET_FILE, REFLEX_SKILL_CATEGORY};
use crate::pkg::RequestContext;
use crate::pkg::policy::decision::{DecisionRequest, DecisionValue, QuestionSpec};
use crate::pkg::policy::rule_set::game::{Direction, GameAction};
use crate::pkg::policy::rule_set::{Facts, NoopJudgement};
use crate::pkg::reflex::bridge::{ReflexDecisionHook, ReflexPollHook, ReflexSessionClose};
use crate::pkg::reflex::decision::{
    REFLECTION_CONFIDENCE_THRESHOLD, ReflexDecision, ReflexDecisionSource, ReflexPollTune,
    ReflexTraceContext,
};
use crate::pkg::reflex::decision_history::HistoryFacts;
use crate::pkg::reflex::signal::{SensorSignal, redact_binary, sanitized_payload_text};
use crate::service::dal::policy::RuleSetDal;
use crate::service::domain::runtime::cerebellum_context::{ContextBundle, share};
use crate::service::domain::runtime::reflex_context_pack::collect_keywords;
use crate::service::domain::runtime::think_trace::{
    ThinkTraceCerebellum, ThinkTraceRound, TraceSink,
};
use crate::service::domain::runtime::{RuntimeAwakening, RuntimeDomainImpl, RuntimeToolExecution};

/// 同一 scene 固定一个 qid：决策请求只有一题，不做多题拼批。
const QUESTION_ID: &str = "action";
/// 反射会话在思考轨迹里的 scene（一条会话 = 一条 run）
const TRACE_SCENE: &str = "reflex";
/// 小脑 poll 调参的独立 scene：与动作裁决分开计量与留痕。
const POLL_TUNE_SCENE: &str = "reflex_poll_tune";
/// poll 调参题的 qid（单题，不做多题拼批）。
const POLL_TUNE_QUESTION_ID: &str = "poll_interval";
/// poll 调参是高频附属判断，预算比动作裁决更紧。
const POLL_TUNE_TIMEOUT_MS: u64 = 1000;
/// 小脑决策留痕的 scene（平表按此分列）
const DECISION_SCENE: &str = "reflex_decision";
/// 普通直返帧摘要的抽样写盘间隔：与 SSE 抽样共用会话时钟的 3 秒窗口。
///
/// 高频屏幕帧下「每帧一份 trace」会把 JSONL 撑到每分钟数 MB，而这些帧的
/// 规则集输入输出通常与相邻帧高度重复。关键帧（升级小脑 / 降级 / 不可用）
/// 不参与抽样，一律全量落盘——它们才是事后复盘的原料。
const REFLEX_SUMMARY_EVERY_SECS: u64 = 3;
/// 同步等待小脑的上限：人玩游戏对突发情况也有反应时间，超时即降级。
const DECISION_TIMEOUT_MS: u64 = 1500;
/// 小脑专用「交给大脑」选项：开局 / 匹配 / 结算等非游戏内的低频操作，
/// 需要理解画面再点击，只有大脑能主动调工具——快通道不硬塞成游戏动作。
///
/// ⚠️ 它不是 `GameAction`，不进协议 binding 表；宿主识别后转大脑指导链路，
/// `execute_action` 的 `resolve_action_tool_calls` 查不到它、天然不误执行。
pub(crate) const BRAIN_INTERVENE_ACTION_KEY: &str = "brain_intervene";
/// 交给大脑的选项说明：直接写进 `QuestionSpec::Pick`，让小脑知道何时选它。
pub(crate) const BRAIN_INTERVENE_DESCRIPTION: &str =
    "交给大脑处理（开局/匹配/结算等非游戏内低频操作，需理解画面再点击，由大脑调用工具执行）";
/// 优先级差距阈值：排序后相邻候选的分支序号差 >= 此值视为规则集意见明确，
/// 直接取最优；差距为 0 或 1 说明几个选择旗鼓相当，升级小脑。
const PRIORITY_GAP_THRESHOLD: usize = 2;

/// 按**模型推荐容量**的占比换算 token 预算并截断输入文本。
///
/// 容量未配置 ⇒ `None` ⇒ 逐字节不截（不猜兜底值）；有容量 ⇒ 一律走 token 口径，
/// 禁止各处再写「最多 N 字符」这种与模型无关的硬截——那会静默丢掉关键判据。
fn within_budget(text: &str, capacity: Option<u64>, bp: u32) -> String {
    match crate::pkg::text_budget::tokens_of(capacity, bp) {
        Some(tokens) => crate::pkg::tokens::truncate_to_tokens(text, tokens, "…"),
        None => text.to_string(),
    }
}

/// poll 调参升级到大脑的冷却表（session_id → 上次升级时间毫秒）。
fn poll_escalation_clock() -> &'static Mutex<HashMap<String, i64>> {
    static CLOCK: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    CLOCK.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 只有变化帧 / 判定帧才驱动小脑 poll 调参；抽样帧一律跳过。
///
/// 口径与 `pkg::reflex::decision::classify_frame` 的非 Sample 分支一致：
/// 规则集直返且无变化且无需反思 ⇒ 本帧只是轻量心跳，问小脑是浪费 LLM 往返。
fn should_tune_poll(decision: &ReflexDecision) -> bool {
    // 交给大脑的流程操作不属于对局节奏，不参与 poll 调参。
    if decision.needs_brain {
        return false;
    }
    decision.change.is_change()
        || decision.source != ReflexDecisionSource::Ruleset
        || decision.needs_reflection
}

/// 对一组摘要行逐行按 token 预算截断（结构化前缀在前，优先保住）。
fn budget_lines(lines: &[String], capacity: Option<u64>, bp: u32) -> Vec<String> {
    lines
        .iter()
        .map(|line| within_budget(line, capacity, bp))
        .collect()
}

static DECISION_RULE_SET_DAL: OnceLock<RuleSetDal<GameAction>> = OnceLock::new();

fn rule_set_dal() -> &'static RuleSetDal<GameAction> {
    DECISION_RULE_SET_DAL
        .get_or_init(|| RuleSetDal::new(crate::service::dao::policy::sqlite::dao()))
}

/// 一条规则集命中：技能声明序 + 规则内分支声明序，共同决定优先级。
#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    /// 主动作（兼容既有排序/去重口径）
    action: GameAction,
    /// 该分支的完整动作组；单动作节点也归一为 1 元素
    actions: Vec<GameAction>,
    skill_rank: usize,
    branch_priority: usize,
}

/// 小脑降级留痕的上下文：避免 helper 形参过长（clippy::too_many_arguments）。
struct DegradedContext<'a> {
    ruleset_detail: &'a serde_json::Value,
    request_detail: &'a serde_json::Value,
    reason: &'a str,
    degraded: Option<&'a str>,
    latency_ms: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct ReflexDecisionImpl {
    domain: Arc<RuntimeDomainImpl>,
}

impl ReflexDecisionImpl {
    pub(crate) fn new(domain: Arc<RuntimeDomainImpl>) -> Self {
        Self { domain }
    }
}

#[async_trait]
impl ReflexDecisionHook for ReflexDecisionImpl {
    /// 决策产出后按协议把 `action_key` 翻译成工具调用并执行。
    ///
    /// ⚠️ 执行失败只告警、不改决策：快通道照常推帧，工具副作用由 TraceSink 独立留痕；
    /// 若在这里吞掉决策，前端会拿不到判定帧，掩盖「规则集判对了但工具没发出去」。
    /// 工具调用统一走 Lightweight profile：高频下不发 AOP，避免几秒写满日志。
    async fn decide(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
    ) -> Option<ReflexDecision> {
        let decision = self
            .decide_inner(ctx, agent_id, artifact, signal, trace)
            .await?;
        // 需要大脑介入的决策是「非游戏内流程操作」：不当游戏动作执行、也不调 poll 节奏，
        // 宿主读 needs_brain 转大脑指导链路，由大脑主动调工具完成开局/匹配/结算。
        if decision.needs_brain {
            return Some(decision);
        }
        // 动作一旦确定就立即下发并返回，不做任何额外 LLM 等待。
        self.execute_action(ctx, artifact, &decision).await;
        // poll 调参是第二个小脑问题（与动作裁决同帧、不同问）：异步发起，
        // 成功只改会话内存节拍；判不了再由后台转大脑，绝不挡下一次拉取/执行。
        // poll 调参是第二个小脑问题：作为特殊内部消息投递，由独立小脑 worker
        // 异步消费；动作已返回，消息入队不挡下一次拉取/执行。
        if should_tune_poll(&decision) && trace.poll_tune_clock.tick() {
            crate::pkg::reflex::ReflexHost::global().enqueue_poll_tune(
                ctx,
                agent_id,
                crate::pkg::reflex::GuidanceItem::poll_tune(
                    signal.clone(),
                    decision.change.reason(),
                    ctx.project_id.clone().unwrap_or_default(),
                    ctx.task_id.clone().unwrap_or_default(),
                ),
                trace,
            );
        }
        Some(decision)
    }

    async fn on_session_stopped(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        trace: &ReflexTraceContext,
        close: ReflexSessionClose,
    ) {
        self.on_session_stopped_inner(ctx, agent_id, trace, close)
            .await;
    }
}

impl ReflexDecisionImpl {
    /// 把一次决策的动作组按游戏协议翻译成工具调用并执行。
    ///
    /// 协议注册表只放无状态编译产物（`pkg::adapter::game::registry`），加载侧在
    /// 产物就绪时已 upsert；这里纯查表，零 I/O。动作组优先走协议 `batch` 声明的
    /// 工具一次提交；协议未声明批量（或动作无法展开）时按 bindings 逐条单发。
    /// 非 `tool:` 前缀的步骤是按键/手柄等直连语义，普通游戏链路暂不处理。
    async fn execute_action(
        &self,
        ctx: &RequestContext,
        artifact: &ReflexArtifact,
        decision: &ReflexDecision,
    ) {
        for (tool_name, args) in resolve_group_tool_calls(&artifact.game_id, decision) {
            let tool_ctx = ctx
                .to_builder()
                .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
                .build();
            if let Err(e) = self
                .domain
                .call_tool_by_name(tool_ctx, tool_name.clone(), args)
                .await
            {
                crate::sys_warn!(
                    ctx,
                    "reflex_action_tool_failed",
                    game_id = %artifact.game_id,
                    tool_name = %tool_name,
                    action_key = %decision.action_key,
                    err = %e,
                    "反射动作的工具调用失败，决策保留、副作用未发出"
                );
            }
        }
    }

    /// 小脑判断不了：不改内存、写 trace，并由后台转一条内部消息给大脑改产物。
    fn escalate_poll_tune(
        &self,
        sink: &TraceSink,
        trace: &ReflexTraceContext,
        agent_id: &str,
        reason: &str,
    ) {
        self.record_poll_tune(
            sink,
            trace,
            ReflexPollTune {
                chosen: "keep".to_string(),
                interval_ms: None,
                confidence: 0.0,
                escalated: true,
            },
            reason,
        );
        self.notify_brain_poll_tune(trace, agent_id, reason);
    }

    /// 调参失败转大脑：发一条内部指导，不阻塞快通道。
    ///
    /// 同一会话 30s 冷却，避免低置信度连续关键帧把大脑刷爆。
    fn notify_brain_poll_tune(&self, trace: &ReflexTraceContext, agent_id: &str, reason: &str) {
        let now = common::constants::utils::current_timestamp_ms();
        {
            let mut map = poll_escalation_clock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let last = map.entry(trace.session_id.clone()).or_insert(0);
            if *last != 0 && now.saturating_sub(*last) < 30_000 {
                return;
            }
            *last = now;
        }
        let host = crate::pkg::reflex::ReflexHost::global();
        let Some(binding) = host.context(agent_id) else {
            return;
        };
        let guidance_ctx = crate::pkg::reflex::host::system_ctx_for_agent(agent_id, Some(&binding));
        host.enqueue_guidance_with_frames(
            &guidance_ctx,
            agent_id,
            crate::pkg::reflex::GuidanceItem::inline(
                format!(
                    "【系统内部】小脑 poll 调参失败（{}）。请检查产物 artifact.json 的 poll 配置\
                     与战术手册；需要调整就改产物并重新注册，不要臆测间隔。",
                    reason
                ),
                binding.project_id.as_str(),
                binding.task_id.as_str(),
            )
            .with_scene(crate::models::prompt_builder::ReflexPromptScene::Guidance),
            Some(Arc::clone(&trace.key_frames)),
        );
    }

    /// 小脑调参留痕：关键帧判据 + 结论同步写 TraceSink（不进 AOP）。
    fn record_poll_tune(
        &self,
        sink: &TraceSink,
        trace: &ReflexTraceContext,
        tune: ReflexPollTune,
        reason: &str,
    ) {
        sink.fact(
            "poll_tune",
            serde_json::json!({
                "round": trace.round,
                "source": "cerebellum",
                "chosen": tune.chosen,
                "interval_ms": tune.interval_ms,
                "confidence": tune.confidence,
                "escalated": tune.escalated,
                "reason": reason,
            }),
        );
    }

    /// 关键帧 → 小脑调参：由特殊内部消息触发，只改会话内存，不写产物文件。
    ///
    /// 优先级：大脑文件基线最高（产物热更新经 `update_poll_spec` 覆盖本建议）；
    /// 小脑在两次产物发布之间按阶段快速调整（登录 → 匹配 → 加载 → 对局）。
    /// 判断不了就转大脑，不擅自改间隔。
    pub(crate) async fn tune_poll(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
        change_reason: &str,
    ) {
        let Some(spec) = artifact.poll.as_ref().filter(|s| s.is_actionable()) else {
            return;
        };
        let sink = self.trace_sink(ctx, agent_id, trace);
        let capacity = crate::service::dal::brain::cerebellum_context_capacity(ctx).await;

        // 一律按模型推荐容量切份额：容量未配 ⇒ 不截，不再写死字符上限漏判据。
        let payload_text = sanitized_payload_text(&signal.payload);
        let images = signal.images();
        let payload = within_budget(&payload_text, capacity, share::REFLEX_SITUATION_BP);
        let manual = within_budget(artifact.manual.trim(), capacity, share::REFLEX_MANUAL_BP);
        let situation = format!(
            "game_id={} game_name={}\n当前 poll: enabled={} interval_ms={} tool_name={}\n\
                 本帧 stimulus: {}/{} payload={}\n变化判定: {}\n\
                 关键帧判断经验（来自产物手册，持续沉淀）：\n{}",
            artifact.game_id,
            artifact.game_name,
            spec.enabled,
            spec.interval_ms,
            spec.tool_name,
            signal.source,
            signal.kind,
            payload,
            change_reason,
            manual,
        );
        let mut bundle = ContextBundle::new()
            .with_identity(agent_id, "")
            .with_scene(POLL_TUNE_SCENE)
            .with_user_message(&situation);
        if !trace.key_frames.is_empty() {
            bundle.push(
                "历史关键帧（时间正序，越近越清晰）",
                trace
                    .key_frames
                    .render_block(crate::pkg::text_budget::tokens_of(
                        capacity,
                        share::REFLEX_KEY_FRAME_BP,
                    )),
            );
        }
        // 最近 5 秒普通帧流水：关键帧之间的「怎么打的」过程，只留输入类型 → 输出动作，
        // 按预算等距抽样覆盖整个窗口，与关键帧互补还原这一段的操作节奏。
        if !trace.key_frames.recent_frames().is_empty() {
            bundle.push(
                "最近 5 秒普通帧流水（输入→输出，等距抽样）",
                trace
                    .key_frames
                    .render_recent_block(crate::pkg::text_budget::tokens_of(
                        capacity,
                        share::REFLEX_RECENT_FRAME_BP,
                    )),
            );
        }
        let state_text = bundle.render_within(capacity);
        let state = decision_state(&state_text, &images);
        let request = DecisionRequest {
            scene: POLL_TUNE_SCENE,
            state,
            questions: BTreeMap::from([(
                POLL_TUNE_QUESTION_ID.to_string(),
                QuestionSpec::Pick {
                    instructions:
                        "根据当前阶段与关键帧判据，决定下一段状态拉取节奏。无法判断就选 keep，\
                         由大脑在反思里改产物文件，不要猜。"
                            .to_string(),
                    options: poll_tune_options(),
                },
            )]),
            timeout_ms: Some(POLL_TUNE_TIMEOUT_MS),
        };

        let Ok(Some(mut agent)) = self
            .domain
            .agent_dal
            .get_agent(
                ctx.clone(),
                agent_id,
                crate::service::dal::agent::AgentFetchOptions {
                    with_tools: Some(false),
                    with_skills: Some(false),
                    ..Default::default()
                },
            )
            .await
        else {
            self.escalate_poll_tune(&sink, trace, agent_id, "agent_unavailable");
            return;
        };
        let brain_ctx = match self.domain.wake_agent_brain(ctx.clone(), &mut agent).await {
            Ok(brain_ctx) => brain_ctx,
            Err(_) => {
                self.escalate_poll_tune(&sink, trace, agent_id, "brain_unavailable");
                return;
            }
        };
        let Some(brain) = agent.brain.as_ref().cloned() else {
            self.escalate_poll_tune(&sink, trace, agent_id, "brain_unavailable");
            return;
        };
        let outcome = self
            .domain
            .brain_dal()
            .decide(brain_ctx, &brain, vec![request])
            .await;
        if let Some(reason) = outcome.degraded.as_ref() {
            self.escalate_poll_tune(&sink, trace, agent_id, reason.as_str());
            return;
        }
        match outcome.answers.get(POLL_TUNE_QUESTION_ID) {
            Some(DecisionValue::Pick {
                chosen, confidence, ..
            }) => {
                let Some(interval_ms) = parse_poll_tune_choice(chosen) else {
                    self.escalate_poll_tune(&sink, trace, agent_id, "unknown_choice");
                    return;
                };
                if *confidence < REFLECTION_CONFIDENCE_THRESHOLD {
                    self.escalate_poll_tune(&sink, trace, agent_id, "low_confidence");
                    return;
                }
                self.record_poll_tune(
                    &sink,
                    trace,
                    ReflexPollTune {
                        chosen: chosen.clone(),
                        interval_ms,
                        confidence: *confidence,
                        escalated: false,
                    },
                    "ok",
                );
                // 动作已返回；这里只把建议落到会话内存节拍上，失败也无副作用。
                if let Some(ms) = interval_ms {
                    crate::pkg::reflex::ReflexHost::global().apply_poll_tune(
                        agent_id,
                        &trace.session_id,
                        ms,
                    );
                }
            }
            _ => self.escalate_poll_tune(&sink, trace, agent_id, "no_answer"),
        }
    }

    async fn decide_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
    ) -> Option<ReflexDecision> {
        let started = Instant::now();
        let sink = self.trace_sink(ctx, agent_id, trace);
        if !artifact.has_loadable_content() {
            return None;
        }

        // 1~2. 选源：产物自带可执行树 → 直接用（零 I/O、写完即生效）；
        // 旧产物无树才回退「按 skills 名查技能表 + 策略三表」的兼容路径。
        // 产物里的 game_id 是权威上下文，放在 payload 之后写入以免被单帧覆盖。
        let mut facts = signal_facts(signal);
        facts.insert("game_id".to_string(), serde_json::json!(artifact.game_id));
        // 历史决策聚合：规则集据此写守护分支（连续同动作 / 振荡 / 同场景小脑次数）。
        // ⚠️ 场景键 = signal.kind；此刻本帧动作还没产出，不能依赖 action_key。
        let scene_key = signal.kind.clone();
        inject_history_facts(
            &mut facts,
            trace.decision_history.snapshot(&scene_key, signal.at_ms),
        );
        let judgement: Arc<dyn crate::pkg::policy::rule_set::Judgement> = Arc::new(NoopJudgement);
        let mut hits: Vec<Candidate> = Vec::new();
        let mut manuals: Vec<String> = Vec::new();
        let mut skill_names: Vec<String> = artifact.skills.clone();
        let mut ruleset_source = "artifact_inline";

        let inline = super::reflex_ruleset::load_artifact_ruleset(artifact);
        if let Some(rule_set) = inline {
            // 编译产物路径：树与手册都来自产物快照，不查库。
            // 详情帧不截断：手册是复盘判据，频率由抽样控制而非牺牲单帧完整性。
            if !artifact.manual.trim().is_empty() {
                manuals.push(format!("## 产物战术手册\n{}", artifact.manual.trim()));
            }
            for hit in rule_set.decide_all(Facts::new(), facts.clone(), 0.0, Arc::clone(&judgement))
            {
                hits.push(Candidate {
                    action: hit.action.clone(),
                    actions: hit.actions,
                    skill_rank: 0,
                    branch_priority: hit.priority,
                });
            }
        } else {
            // 兼容路径：只认 reflex_manual 分类的技能，按产物声明顺序取。
            ruleset_source = "skill_three_tables";
            let page = crate::service::dal::skill::dal()
                .query(
                    ctx.clone(),
                    crate::service::dao::skill::SkillQuery {
                        category: Some(REFLEX_SKILL_CATEGORY.to_string()),
                        visible_to_agent_id: Some(agent_id.to_string()),
                        pagination: PaginationParams {
                            limit: Some(100),
                            offset: Some(0),
                        },
                        ..Default::default()
                    },
                )
                .await
                .ok()?;
            let skills: Vec<_> = artifact
                .skills
                .iter()
                .filter_map(|name| page.items.iter().find(|s| s.name() == name).cloned())
                .collect();
            if skills.is_empty() {
                self.write_round(
                    &sink,
                    trace,
                    "unavailable",
                    started,
                    serde_json::json!({
                        "source": "unavailable",
                        "reason": "没有可加载的反射技能",
                        "game_id": artifact.game_id,
                    }),
                );
                return None;
            }
            skill_names = skills.iter().map(|s| s.name().to_string()).collect();
            for (skill_rank, skill) in skills.iter().enumerate() {
                let Some(name) = skill
                    .file_content(REFLEX_RULESET_FILE)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if let Some(manual) = skill.main_content() {
                    manuals.push(format!("## {}\n{}", skill.name(), manual));
                }
                let Ok(Some(rule_set)) = rule_set_dal().get(ctx.clone(), name).await else {
                    continue;
                };
                for hit in
                    rule_set.decide_all(Facts::new(), facts.clone(), 0.0, Arc::clone(&judgement))
                {
                    hits.push(Candidate {
                        action: hit.action.clone(),
                        actions: hit.actions,
                        skill_rank,
                        branch_priority: hit.priority,
                    });
                }
            }
        }

        // 3. 按 (分支序, 技能序) 全局排序，按 action_key 去重（保留最高优先级那条）。
        // ⚠️ 必须让**分支声明序**作为第一排序键：若先按技能分组，跨技能的同级命中
        // （各技能都认为自己的第 0 条最优）会被技能下标隔开，`priority_gap` 只看到
        // 同技能的下一条，从而误判为「意见明确」，违背「跨技能同级视为并列」的语义。
        hits.sort_by_key(|c| (c.branch_priority, c.skill_rank));
        // 元动作（reflex.ask_*）是升级信号，不是游戏操作：不进协议过滤、
        // 不算 unsupported，且在「意见明确」之前判定——让大脑写的守护分支能压过直返。
        let meta_escalation = hits
            .iter()
            .find(|c| c.action.is_meta())
            .map(|c| c.action.clone());
        // 协议声明的动作集合：规则集直返的动作必须能被当前游戏翻译，否则会静默不发。
        // 协议为空（未编译 / 旧产物）时不做过滤，保持兼容。
        let supported: Option<HashSet<&str>> = if artifact.protocol_actions.is_empty() {
            None
        } else {
            Some(
                artifact
                    .protocol_actions
                    .iter()
                    .map(String::as_str)
                    .collect(),
            )
        };
        let unsupported_actions: Vec<String> = supported
            .as_ref()
            .map(|set| {
                hits.iter()
                    .flat_map(|c| c.actions.iter())
                    .filter(|action| !action.is_meta() && !set.contains(action.action_key()))
                    .map(|action| action.action_key().to_string())
                    .collect()
            })
            .unwrap_or_default();
        // ⚠️ ranked 与 action_groups 必须共用同一份过滤+去重结果：否则含协议外动作
        // （或元动作）的高优先级分支虽被 ranked 剔除，却仍占住 action_key 对应的动作组，
        // 直返时会取到它、把协议不支持的动作下发。
        let mut seen = BTreeMap::new();
        let eligible: Vec<&Candidate> = hits
            .iter()
            .filter(|c| !c.action.is_meta())
            .filter(|c| {
                supported.as_ref().is_none_or(|set| {
                    c.actions
                        .iter()
                        .all(|action| set.contains(action.action_key()))
                })
            })
            .filter(|c| seen.insert(c.action.action_key().to_string(), ()).is_none())
            .collect();
        let ranked: Vec<(String, usize)> = eligible
            .iter()
            .map(|c| (c.action.action_key().to_string(), c.branch_priority))
            .collect();
        // 主动作 key → 该分支完整动作组；同 key 只保留最高优先级那条。
        let mut action_groups: HashMap<String, Vec<String>> = HashMap::new();
        for candidate in eligible {
            let key = candidate.action.action_key().to_string();
            if action_groups.contains_key(&key) {
                continue;
            }
            action_groups.insert(
                key,
                candidate
                    .actions
                    .iter()
                    .map(|action| action.action_key().to_string())
                    .collect(),
            );
        }

        // 命中聚合：普通帧每 20 次才写一条 trace，但**每一帧**都在这里记命中，
        // 只在内存累加；收尾 fact 一次性落盘，所以「某规则命中几次」是精确值。
        trace
            .hit_stats
            .record(ranked.iter().map(|(key, _)| key.clone()));

        // 3.5 元动作升级（大脑写的守护分支）：压过「意见明确」直返。
        // AskBrain → 策略卡住，直接转大脑；AskCerebellum → 强制落入下方小脑段。
        let history_snapshot = trace.decision_history.snapshot(&scene_key, signal.at_ms);
        if let Some(meta) = &meta_escalation
            && *meta == GameAction::AskBrain
        {
            let decision = track_change(
                trace,
                signal,
                ReflexDecision::strategy_stuck(
                    &scene_key,
                    history_snapshot.scene_cerebellum_n,
                    ranked,
                ),
            );
            trace.decision_history.clear_scene(&scene_key);
            self.write_round(
                &sink,
                trace,
                &decision.action_key,
                started,
                serde_json::json!({
                    "source": "ruleset_meta",
                    "escalation": "ask_brain",
                    "scene": scene_key,
                    "scene_cerebellum_n": history_snapshot.scene_cerebellum_n,
                    "history": history_snapshot,
                }),
            );
            return Some(decision);
        }

        // 4. 优先级差距够大（或只有一个候选）→ 规则集意见明确，直返最优。
        // 零命中不在此分支，交给小脑从全集里选。
        // ⚠️ AskCerebellum 元Action 命中时强制降级为「意见不明确」，落入小脑段。
        let gap = priority_gap(&ranked);
        let opinions_clear = meta_escalation.is_none()
            && (ranked.len() == 1
                || (ranked.len() > 1 && gap.is_some_and(|gap| gap >= PRIORITY_GAP_THRESHOLD)));
        if opinions_clear {
            let action_key = ranked
                .first()
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| GameAction::Wait.action_key().to_string());
            let action_keys = action_groups
                .remove(&action_key)
                .unwrap_or_else(|| vec![action_key.clone()]);
            let decision = track_change(
                trace,
                signal,
                ReflexDecision::from_action_group(action_key, action_keys, ranked),
            );
            // 抽样帧只留轻量证据；变化帧不受 3 秒窗口限制，额外带刺激原文供复盘。
            if trace.sample_due || decision.change.is_change() {
                let mut detail = serde_json::json!({
                    "source": "ruleset",
                    "kind": if decision.change.is_change() { "change" } else { "sample" },
                    "change": decision.change.reason(),
                    "action": &decision.action_key,
                    "action_keys": &decision.action_keys,
                    "signal": format!("{}/{}", signal.source, signal.kind),
                    "candidates": decision.candidates.len(),
                    "sample_interval_secs": REFLEX_SUMMARY_EVERY_SECS,
                });
                if decision.change.is_change() {
                    detail["payload"] =
                        serde_json::to_value(redact_binary(&signal.payload)).unwrap_or_default();
                }
                if !unsupported_actions.is_empty() {
                    detail["unsupported_actions"] =
                        serde_json::to_value(&unsupported_actions).unwrap_or_default();
                }
                self.write_round(&sink, trace, &decision.action_key, started, detail);
            }
            return Some(decision);
        }

        // 关键帧才构造完整详情：facts / 命中分支 / 手册 / 刺激原文一律不截断。
        let ruleset_detail = serde_json::json!({
            "signal": {
                "source": signal.source,
                "kind": signal.kind,
                "at_ms": signal.at_ms,
                "payload": sanitized_payload_text(&signal.payload),
            },
            "game_id": artifact.game_id,
            "game_name": artifact.game_name,
            "skills": skill_names.clone(),
            "ruleset_source": ruleset_source,
            "manual_chars": manuals.iter().map(|m| m.chars().count()).sum::<usize>(),
            "facts": serde_json::to_string(&facts).unwrap_or_default(),
            "hits": hits.iter().map(|c| serde_json::json!({
                "action_key": c.action.action_key(),
                "skill_rank": c.skill_rank,
                "priority": c.branch_priority,
            })).collect::<Vec<_>>(),
            "ranked_candidates": ranked.clone(),
            "priority_gap": gap,
            "opinions_clear": opinions_clear,
            // 规则集引用了当前游戏协议未声明的动作：已从候选剔除，交给小脑在合法集合里选。
            "unsupported_actions": unsupported_actions,
        });

        // 5. 升级小脑：全部可行操作作选项，活手册作判据，state 明确区分两类来源。
        // 每次真正问小脑都给当前场景 +1，规则里的 `hist_scene_cerebellum_n Gte N`
        // 才能在反复升级后触发 AskBrain（大脑据此重写策略）。
        trace.decision_history.note_cerebellum(&scene_key);
        let ruleset_hits = ranked
            .iter()
            .map(|(key, priority)| format!("{key}(priority={priority})"))
            .collect::<Vec<_>>()
            .join(", ");
        let all_keys = all_action_keys(artifact);
        // 小脑只负责游戏内的高频反应动作；开局/匹配/结算这类需要理解画面再点击的
        // 低频非游戏内操作，必须选 brain_intervene 交给大脑——只有大脑能主动调工具。
        let base_instruction = if ranked.is_empty() {
            "规则集没有命中任何操作。请结合战术手册与当前态势，从全部可行操作中选择最合理的一个。"
        } else {
            "下面是规则集按优先级排序的命中操作，它们只是初始建议，未必适合当前场景。请结合战术手册与当前态势，从全部可行操作中选择最优方案；你可以推翻规则集的建议。"
        };
        let instruction = format!(
            "{base_instruction} 注意：{BRAIN_INTERVENE_ACTION_KEY} 选项用于非游戏内的低频操作\
             （开局、匹配、加载、结算、需要理解画面后再点击/确认等）。只要当前态势属于这类\
             「一次性流程操作」而非对局内的移动/交互，就必须选它交给大脑调用工具，\
             不要把它硬塞成游戏动作或原地等待。"
        );
        // 进入小脑才取容量：规则集直返的高频帧不为一次用不上的查表买单。
        // 所有片段一律按模型推荐容量切 token 份额，容量未配则不猜、不截。
        let capacity = crate::service::dal::brain::cerebellum_context_capacity(ctx).await;
        let payload_text = sanitized_payload_text(&signal.payload);
        let images = signal.images();
        let payload_for_llm = within_budget(&payload_text, capacity, share::REFLEX_SITUATION_BP);

        // 同上下文最近消息 + 相关短期/长期记忆：用与旁路大脑同一套取数口径。
        // 失败只降级为空块，不拖垮 1.5s 快通道。
        let keywords = collect_keywords(&artifact.game_name, &skill_names, &payload_for_llm);
        let project_id = ctx.project_id().cloned().unwrap_or_default();
        let task_id = ctx.task_id().cloned().unwrap_or_default();
        let pack = self
            .domain
            .collect_reflex_context_pack(ctx, agent_id, &project_id, &task_id, &keywords)
            .await;

        // 分块注册序 = 裁剪优先级：身份/场景 → 刺激+手册（核心判据）→ 规则集命中
        // → 近期关键帧 → 最近消息 → 相关记忆 → 候选动作。容量不足时从尾部整块砍。
        let manuals: Vec<String> = manuals
            .iter()
            .map(|m| within_budget(m, capacity, share::REFLEX_MANUAL_BP))
            .collect();
        let mut bundle = ContextBundle::new()
            .with_identity(agent_id, "")
            .with_scene(DECISION_SCENE)
            .with_user_message(&format!(
                "game_id={} game_name={}\nsignal.source={} signal.kind={}\nsignal.payload={}",
                artifact.game_id, artifact.game_name, signal.source, signal.kind, payload_for_llm,
            ));
        if !project_id.is_empty() || !task_id.is_empty() {
            bundle.push(
                "当前业务上下文",
                format!("project_id={project_id}\ntask_id={task_id}"),
            );
        }
        // 逐份截后再按同一份额约束合并值：多份手册叠加也不能把整块撑出预算
        // （`render_within` 从尾部整块砍会连核心判据一起丢）。
        bundle.push(
            "战术手册",
            within_budget(
                &manuals.join("\n\n---\n\n"),
                capacity,
                share::REFLEX_MANUAL_BP,
            ),
        );
        // 游戏说明书补操作语义与规则约束：协议只说明「支持哪些键」，说明书说明
        // 「这些键在游戏里意味着什么」，两者互补；只取摘要，避免挤占战术判据。
        if !artifact.game_manual.trim().is_empty() {
            bundle.push(
                "游戏说明书（操作语义 / 规则约束）",
                within_budget(
                    artifact.game_manual.trim(),
                    capacity,
                    share::REFLEX_GAME_MANUAL_BP,
                ),
            );
        }
        bundle.push(
            "规则集命中",
            format!("{}（{} 条候选）", ruleset_hits, ranked.len()),
        );
        // 历史关键帧：让小脑看到动作切换 / 调参 / 待反思的因果链，
        // 按份额预算由近到远分四档——骨架（轮次/时间戳/类型/来源/动作/变化）恒保住，
        // 辅助判据与载荷越远越简，容量不足时更早的帧不进块。
        if !trace.key_frames.is_empty() {
            bundle.push(
                "历史关键帧（时间正序，越近越清晰）",
                trace
                    .key_frames
                    .render_block(crate::pkg::text_budget::tokens_of(
                        capacity,
                        share::REFLEX_KEY_FRAME_BP,
                    )),
            );
        }
        // 最近 5 秒普通帧流水：关键帧之间的「怎么打的」过程，只留输入类型 → 输出动作，
        // 按预算等距抽样覆盖整个窗口，与关键帧互补还原这一段的操作节奏。
        if !trace.key_frames.recent_frames().is_empty() {
            bundle.push(
                "最近 5 秒普通帧流水（输入→输出，等距抽样）",
                trace
                    .key_frames
                    .render_recent_block(crate::pkg::text_budget::tokens_of(
                        capacity,
                        share::REFLEX_RECENT_FRAME_BP,
                    )),
            );
        }
        let recent = budget_lines(&pack.recent_messages, capacity, share::REFLEX_SNIPPET_BP);
        if !recent.is_empty() {
            bundle.push("同上下文最近消息", recent.join("\n"));
        }
        let short_lines =
            budget_lines(&pack.short_term_lines(), capacity, share::REFLEX_SNIPPET_BP);
        if !short_lines.is_empty() {
            bundle.push("相关短期记忆", short_lines.join("\n"));
        }
        let knowledge = budget_lines(&pack.knowledge, capacity, share::REFLEX_SNIPPET_BP);
        if !knowledge.is_empty() {
            bundle.push("相关长期知识", knowledge.join("\n"));
        }
        let related = budget_lines(&pack.related, capacity, share::REFLEX_SNIPPET_BP);
        if !related.is_empty() {
            bundle.push("关联知识", related.join("\n"));
        }
        bundle.push("全部可行操作", all_keys.join(", "));

        let state_text = bundle.render_within(capacity);
        // 画面输入：小脑模型支持视觉，图片走 OpenAI vision content parts；
        // 无图时保持原单键对象，协议零变化。
        let state = decision_state(&state_text, &images);
        let request = DecisionRequest {
            scene: DECISION_SCENE,
            state: state.clone(),
            questions: BTreeMap::from([(
                QUESTION_ID.to_string(),
                QuestionSpec::Pick {
                    instructions: instruction.clone(),
                    options: all_action_options(artifact),
                },
            )]),
            timeout_ms: Some(DECISION_TIMEOUT_MS),
        };
        let request_detail = serde_json::json!({
            "instruction": instruction,
            "options": all_keys.clone(),
            "state": trace_state(&state_text, &images),
            "timeout_ms": request.timeout_ms,
        });

        // 小脑是可选增强：装配/唤醒失败不能拖垮快通道，按降级回退并留痕。
        let mut agent = match self
            .domain
            .agent_dal
            .get_agent(
                ctx.clone(),
                agent_id,
                crate::service::dal::agent::AgentFetchOptions {
                    with_tools: Some(false),
                    with_skills: Some(false),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(Some(agent)) => agent,
            _ => {
                let decision = track_change(trace, signal, fallback_decision(&ranked));
                self.write_degraded_round(
                    &sink,
                    trace,
                    &decision,
                    started,
                    DegradedContext {
                        ruleset_detail: &ruleset_detail,
                        request_detail: &request_detail,
                        reason: "agent_unavailable",
                        degraded: None,
                        latency_ms: None,
                    },
                );
                return Some(decision);
            }
        };
        let brain_ctx = match self.domain.wake_agent_brain(ctx.clone(), &mut agent).await {
            Ok(brain_ctx) => brain_ctx,
            Err(_) => {
                let decision = track_change(trace, signal, fallback_decision(&ranked));
                self.write_degraded_round(
                    &sink,
                    trace,
                    &decision,
                    started,
                    DegradedContext {
                        ruleset_detail: &ruleset_detail,
                        request_detail: &request_detail,
                        reason: "brain_unavailable",
                        degraded: None,
                        latency_ms: None,
                    },
                );
                return Some(decision);
            }
        };
        let Some(brain) = agent.brain.as_ref().cloned() else {
            let decision = track_change(trace, signal, fallback_decision(&ranked));
            self.write_degraded_round(
                &sink,
                trace,
                &decision,
                started,
                DegradedContext {
                    ruleset_detail: &ruleset_detail,
                    request_detail: &request_detail,
                    reason: "brain_unavailable",
                    degraded: None,
                    latency_ms: None,
                },
            );
            return Some(decision);
        };
        let outcome = self
            .domain
            .brain_dal()
            .decide(brain_ctx, &brain, vec![request])
            .await;
        let degraded = outcome
            .degraded
            .as_ref()
            .map(|reason| reason.as_str().to_string());
        let latency_ms = outcome.traced_latency_ms();

        // 6. 答案可用则取小脑裁决（低置信度由值对象自动打反思标记）；
        //    降级 / 缺答案回退第一候选，并标记待反思（零命中且降级 → 安全 Wait）。
        match outcome.answers.get(QUESTION_ID) {
            // 小脑判定「需要大脑介入」：产出带 needs_brain 标记的哨兵决策。
            // 不执行游戏动作、不调 poll 参数，宿主据此转大脑指导链路。
            Some(DecisionValue::Pick {
                chosen,
                confidence,
                weights,
            }) if chosen == BRAIN_INTERVENE_ACTION_KEY => {
                let decision = track_change(
                    trace,
                    signal,
                    ReflexDecision::brain_intervene(
                        chosen.clone(),
                        ranked,
                        *confidence,
                        weights.clone(),
                    ),
                );
                self.write_round(
                    &sink,
                    trace,
                    &decision.action_key,
                    started,
                    serde_json::json!({
                        "source": "cerebellum",
                        "needs_brain": true,
                        "ruleset": ruleset_detail,
                        "request": request_detail,
                        "cerebellum": {
                            "chosen": chosen,
                            "confidence": confidence,
                            "weights": weights,
                            "degraded": degraded.clone(),
                            "latency_ms": latency_ms,
                        },
                    }),
                );
                sink.cerebellum(
                    ThinkTraceCerebellum::new(
                        DECISION_SCENE,
                        chosen.clone(),
                        Some(*confidence),
                        degraded.as_deref(),
                        true,
                        latency_ms,
                    )
                    .with_detail(serde_json::json!({
                        "round": trace.round,
                        "needs_brain": true,
                        "ruleset_hits": ruleset_hits,
                        "weights": weights,
                    })),
                );
                Some(decision)
            }
            Some(DecisionValue::Pick {
                chosen,
                confidence,
                weights,
            }) if all_keys.contains(chosen) => {
                let decision = track_change(
                    trace,
                    signal,
                    ReflexDecision::from_cerebellum(
                        chosen.clone(),
                        ranked,
                        *confidence,
                        weights.clone(),
                    ),
                );
                self.write_round(
                    &sink,
                    trace,
                    &decision.action_key,
                    started,
                    serde_json::json!({
                        "source": "cerebellum",
                        "ruleset": ruleset_detail,
                        "request": request_detail,
                        "cerebellum": {
                            "chosen": chosen,
                            "confidence": confidence,
                            "weights": weights,
                            "degraded": degraded.clone(),
                            "latency_ms": latency_ms,
                            "needs_reflection": decision.needs_reflection,
                        },
                    }),
                );
                sink.cerebellum(
                    ThinkTraceCerebellum::new(
                        DECISION_SCENE,
                        chosen.clone(),
                        Some(*confidence),
                        degraded.as_deref(),
                        true,
                        latency_ms,
                    )
                    .with_detail(serde_json::json!({
                        "round": trace.round,
                        "ruleset_hits": ruleset_hits,
                        "weights": weights,
                        "needs_reflection": decision.needs_reflection,
                    })),
                );
                Some(decision)
            }
            _ => {
                let decision = track_change(trace, signal, fallback_decision(&ranked));
                self.write_degraded_round(
                    &sink,
                    trace,
                    &decision,
                    started,
                    DegradedContext {
                        ruleset_detail: &ruleset_detail,
                        request_detail: &request_detail,
                        reason: degraded.as_deref().unwrap_or("no_usable_answer"),
                        degraded: degraded.as_deref(),
                        latency_ms,
                    },
                );
                Some(decision)
            }
        }
    }

    async fn on_session_stopped_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        trace: &ReflexTraceContext,
        close: ReflexSessionClose,
    ) {
        let sink = self.trace_sink(ctx, agent_id, trace);
        // 会话结束清冷却表，避免按会话累积。
        poll_escalation_clock()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&trace.session_id);
        // 会话级总账：一行给出「本次一共判了多少次」。未抽中的普通帧不写文件，
        // 但计数在这里补齐，前端不会把抽样的稀疏轮次误读成只判过这么几次。
        sink.fact(
            "reflex_session_summary",
            serde_json::json!({
                "session_id": trace.session_id,
                "total_decisions": trace.round,
                "summary_interval_secs": REFLEX_SUMMARY_EVERY_SECS,
                "close": close.reason().unwrap_or("stopped"),
            }),
        );
        // 规则命中聚合：每帧内存累计、收尾一次性落盘（含异常中断）。
        // 未抽中的普通帧也计入 ⇒ 命中数精确；decisions / elapsed_ms 可直接换算会话平均 QPS。
        let (hits, decisions, elapsed_ms) = trace.hit_stats.snapshot();
        // ⚠️ 载荷必须嵌在 `reflex_hit_stats` 下：fact 行是平铺写入的，检索事实
        // `retrieval` 也用 `hits` 键（数组）。顶层同名会让 ThinkTraceEntry 的
        // `hits: BTreeMap` 反序列化失败，整条历史轨迹随之丢失。
        sink.fact(
            "reflex_hit_summary",
            serde_json::json!({
                "reflex_hit_stats": {
                    "session_id": &trace.session_id,
                    "decisions": decisions,
                    "elapsed_ms": elapsed_ms,
                    "avg_qps": if elapsed_ms > 0 {
                        Some(decisions as f64 / (elapsed_ms as f64 / 1000.0))
                    } else {
                        None
                    },
                    "hits": hits,
                }
            }),
        );
        if let Some(reason) = close.reason() {
            // 中断事实独立于 close 行：即使前端只看摘要，也能从 fact 拿到原因。
            sink.fact(
                "reflex_session_interrupted",
                serde_json::json!({
                    "session_id": trace.session_id,
                    "last_round": trace.round,
                    "reason": reason,
                }),
            );
        }
        let close_reason = match close {
            ReflexSessionClose::Stopped => "reflex_session_stopped".to_string(),
            ReflexSessionClose::Interrupted { reason } => {
                format!("{}: {}", ReflexSessionClose::INTERRUPTED_PREFIX, reason)
            }
        };
        sink.close_once(&close_reason);
    }
}

impl ReflexDecisionImpl {
    /// 一次 reflex 会话 = 一条思考轨迹；scene 用 `reflex` 与图 run 区分。
    fn trace_sink(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        trace: &ReflexTraceContext,
    ) -> TraceSink {
        TraceSink::new(agent_id, &trace.session_id, TRACE_SCENE).with_scope(
            ctx.project_id().map(String::as_str),
            ctx.task_id().map(String::as_str),
        )
    }

    /// 规则集直返 / 小脑裁决共用的 round 写入点。
    fn write_round(
        &self,
        sink: &TraceSink,
        trace: &ReflexTraceContext,
        action_key: &str,
        started: Instant,
        detail: serde_json::Value,
    ) {
        let mut round = ThinkTraceRound::default();
        round.round = trace.round;
        round.decision = Some(action_key.to_string());
        round.duration_ms = started.elapsed().as_millis() as u64;
        round.reflex = Some(detail);
        sink.round("", &round);
    }

    /// 小脑降级 / 装配失败的唯一留痕出口：round 摘要 + cerebellum 降级行。
    fn write_degraded_round(
        &self,
        sink: &TraceSink,
        trace: &ReflexTraceContext,
        decision: &ReflexDecision,
        started: Instant,
        context: DegradedContext<'_>,
    ) {
        self.write_round(
            sink,
            trace,
            &decision.action_key,
            started,
            serde_json::json!({
                "source": "fallback",
                "reason": context.reason,
                "ruleset": context.ruleset_detail,
                "request": context.request_detail,
                "cerebellum": {
                    "chosen": decision.action_key.clone(),
                    "confidence": null,
                    "degraded": context.degraded,
                    "latency_ms": context.latency_ms,
                    "needs_reflection": decision.needs_reflection,
                },
            }),
        );
        sink.cerebellum(
            ThinkTraceCerebellum::new(
                DECISION_SCENE,
                decision.action_key.clone(),
                None,
                context.degraded.or(Some(context.reason)),
                false,
                context.latency_ms,
            )
            .with_detail(serde_json::json!({
                "round": trace.round,
                "reason": context.reason,
                "needs_reflection": decision.needs_reflection,
            })),
        );
    }
}

#[async_trait]
impl ReflexPollHook for ReflexDecisionImpl {
    async fn poll(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        spec: &ReflexPollSpec,
    ) -> Option<SensorSignal> {
        // 工具按 name 解析（工具 id 运行时生成，产物里只写稳定名字）。
        // call_tool_by_name 与 by_id 共用凭据编排 / 协议路由，仅取实例方式不同。
        let tool_name = spec.tool_name.clone();

        // 轻量档：高频 poll 不打 AOP，避免几秒写满日志；凭据编排仍复用同一入口。
        let poll_ctx = ctx
            .to_builder()
            .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
            .build();
        let result = self
            .domain
            .call_tool_by_name(poll_ctx, tool_name.clone(), spec.args.clone())
            .await
            .map_err(|e| {
                crate::sys_warn!(
                    ctx,
                    "reflex_poll_tool_failed",
                    agent_id = %agent_id,
                    tool_name = %tool_name,
                    err = %e,
                    "反射 poll 工具调用失败，跳过本拍"
                );
                e
            })
            .ok()?;

        // 按 pointer 抠载荷；缺省取整个工具结果。
        let payload = match &spec.signal.payload_pointer {
            Some(pointer) => result.result.pointer(pointer).cloned().unwrap_or_default(),
            None => result.result,
        };
        if payload.is_null() {
            crate::sys_warn!(
                ctx,
                "reflex_poll_empty_payload",
                agent_id = %agent_id,
                tool_name = %tool_name,
                pointer = ?spec.signal.payload_pointer,
                "反射 poll 载荷为空或 pointer 未命中，跳过本拍"
            );
            return None;
        }

        Some(SensorSignal::new(
            spec.signal.source.clone(),
            spec.signal.kind.clone(),
            payload,
        ))
    }
}

/// 元动作 key（`reflex.ask_*`）不是游戏操作：绝不翻译成工具调用。
/// 用 GameAction 的权威常量判定，避免散落的裸字符串。
fn is_meta_action_key(key: &str) -> bool {
    key == GameAction::AskCerebellum.action_key() || key == GameAction::AskBrain.action_key()
}

/// 按游戏协议把 `action_key` 解析为工具调用序列（纯查表，零 I/O）。
///
/// `tool:` 步骤才产出调用；按键/手柄等 opaque target 留给后续直连后端。
/// 未注册游戏 / 未声明动作返回空，不猜工具——IDL 是白名单。
fn resolve_action_tool_calls(game_id: &str, action_key: &str) -> Vec<(String, serde_json::Value)> {
    crate::pkg::adapter::game::translate(game_id, action_key)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|step| {
            step.tool_name().map(|name| {
                (
                    name.to_string(),
                    step.args.clone().unwrap_or(serde_json::Value::Null),
                )
            })
        })
        .collect()
}

/// 动作组 → 工具调用序列（纯查表，零 I/O）。
///
/// 优先按协议 `batch` 声明合成**一次**批量调用；未声明批量 / 动作无法展开时，
/// 逐条按 bindings 翻译单发（调用方无需知道工具是否支持批量）。
fn resolve_group_tool_calls(
    game_id: &str,
    decision: &ReflexDecision,
) -> Vec<(String, serde_json::Value)> {
    let keys: Vec<&str> = decision
        .execution_keys()
        .into_iter()
        .filter(|key| !is_meta_action_key(key))
        .collect();
    if keys.is_empty() {
        return Vec::new();
    }
    if let Some(call) = crate::pkg::adapter::game::batch_call(game_id, &keys) {
        return vec![call];
    }
    keys.iter()
        .flat_map(|key| resolve_action_tool_calls(game_id, key))
        .collect()
}

/// 历史决策聚合量写成顶层标量 facts，供规则集 `Check` 节点读。
/// 键名统一 `hist_*` 前缀，避免与游戏状态字段撞名（payload 平铺在前，这里覆盖）。
fn inject_history_facts(facts: &mut Facts, history: HistoryFacts) {
    facts.insert(
        "hist_repeat_n".to_string(),
        serde_json::json!(history.repeat_n),
    );
    facts.insert(
        "hist_oscillating".to_string(),
        serde_json::json!(history.oscillating),
    );
    facts.insert(
        "hist_revisit_n".to_string(),
        serde_json::json!(history.revisit_n),
    );
    facts.insert(
        "hist_scene_cerebellum_n".to_string(),
        serde_json::json!(history.scene_cerebellum_n),
    );
}

/// 把开放结构的刺激摊平成规则集事实：`source` / `kind` 是两个固定键，
/// payload 的字段平铺覆盖同名键（上层约定，pkg 不解释语义）。
///
/// ⚠️ Shell 工具结果形如 `{success, exit_code, stdout: "<JSON 文本>", ...}`，
/// `payload_pointer=/stdout` 抠出的是字符串，直接摊平规则集读不到游戏状态。
/// 这里在对象字段平铺之后追加一步：若存在 `stdout` 字符串且能解析为 JSON **对象**，
/// 把其字段再平铺一层（键冲突时内层优先，CLI 的 compact 状态即由此进入 facts）。
/// 不是 Shell 结果 / stdout 非 JSON 对象时行为与原来一致，不猜不报错。
fn signal_facts(signal: &SensorSignal) -> Facts {
    let mut facts = Facts::new();
    facts.insert("source".to_string(), serde_json::json!(signal.source));
    facts.insert("kind".to_string(), serde_json::json!(signal.kind));
    if let Some(obj) = signal.payload.as_object() {
        for (key, value) in obj {
            facts.insert(key.clone(), value.clone());
        }
        if let Some(stdout) = obj.get("stdout").and_then(|value| value.as_str())
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(stdout)
            && let Some(inner) = parsed.as_object()
        {
            for (key, value) in inner {
                facts.insert(key.clone(), value.clone());
            }
        }
    }
    facts
}

/// 决定性帧也要推进变化基线：把本帧的 `(kind, action_key)` 交会话检测器判一次，
/// 结果随决策值对象带回，trace detail 与 SSE 分类共用同一份判定。
///
/// ⚠️ 每条返回 `Some(decision)` 的路径都必须经过这里，否则基线停在旧帧，
/// 下一次直返帧会把「隔了几帧的动作切换」误报成变化。判定帧（小脑/降级）也在此
/// 推进基线，但其变化结果不写 detail、也不推 SSE——它们本就按 Decision 全量落盘，
/// 复盘时从 `cerebellum.chosen` / 相邻帧的 `decision` 即可定位动作切换。
fn track_change(
    trace: &ReflexTraceContext,
    signal: &SensorSignal,
    decision: ReflexDecision,
) -> ReflexDecision {
    // 变化判定按完整动作组：单动作历史口径不变，动作组内容变化也能被识别。
    let action_group = decision.execution_keys().join(",");
    let change = trace.change_detector.observe(&signal.kind, &action_group);
    // 历史决策窗口同步写回本帧（规则集下一帧读 hist_* facts 的唯一来源）。
    // 与各决策路径共用收口点，保证「每一帧」都记，不漏判定帧/降级帧。
    trace
        .decision_history
        .observe(&signal.kind, &action_group, signal.at_ms);
    decision.with_change(change)
}

/// 小脑不可用时的安全回退：用第一候选；连候选都没有则 Wait。
fn fallback_decision(ranked: &[(String, usize)]) -> ReflexDecision {
    ReflexDecision::fallback(ranked)
        .unwrap_or_else(|| ReflexDecision::from_ruleset(GameAction::Wait.action_key(), vec![]))
}

/// 小脑 poll 调参档位：id → 说明。选项少而稳定，便于模型在不确定的时候选 `keep`。
fn poll_tune_options() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "keep".to_string(),
            "保持产物文件里的当前间隔，不改变".to_string(),
        ),
        (
            "pause".to_string(),
            "暂停拉取：阶段已结束或无需再读状态".to_string(),
        ),
        (
            "slow".to_string(),
            "5000ms：慢节奏 / 匹配等待 / 加载中".to_string(),
        ),
        ("normal".to_string(), "1500ms：常规对局节奏".to_string()),
        (
            "fast".to_string(),
            "150ms：实时帧游戏 / 明显变化后的短时加速".to_string(),
        ),
    ])
}

/// 档位 → 内存间隔。外层 Option = 是否是可识别档位；内层 Option = None 保持文件基线。
fn parse_poll_tune_choice(chosen: &str) -> Option<Option<u64>> {
    match chosen {
        "keep" => Some(None),
        "pause" => Some(Some(0)),
        "slow" => Some(Some(5_000)),
        "normal" => Some(Some(1_500)),
        "fast" => Some(Some(150)),
        _ => None,
    }
}

/// 排序去重后，最高优先级与次选的分支序号差（只有一个候选时无差距）。
fn priority_gap(ranked: &[(String, usize)]) -> Option<usize> {
    let first = ranked.first()?;
    let second = ranked.get(1)?;
    Some(second.1.abs_diff(first.1))
}

/// 小脑 `state` 装配：无图保持单键对象；有图切 OpenAI vision content parts。
///
/// System One 协议的 `state` 允许字符串 / 对象 / 数组；视觉输入沿用主链路的
/// `{type:"image_url", image_url:{url:"data:<mime>;base64,..."}}` 标准形态。
fn decision_state(state_text: &str, images: &[ImagePart]) -> serde_json::Value {
    if images.is_empty() {
        return serde_json::json!({
            crate::service::domain::runtime::cerebellum_context::STATE_KEY: state_text
        });
    }
    let mut parts = vec![serde_json::json!({"type": "text", "text": state_text})];
    parts.extend(images.iter().map(|image| {
        serde_json::json!({
            "type": "image_url",
            "image_url": {"url": crate::pkg::reflex::signal::data_url(image)}
        })
    }));
    serde_json::Value::Array(parts)
}

/// Trace 用 state：绝不写 base64，只记图片数量。
fn trace_state(state_text: &str, images: &[ImagePart]) -> serde_json::Value {
    serde_json::json!({
        crate::service::domain::runtime::cerebellum_context::STATE_KEY: state_text,
        "images": images.len(),
    })
}

/// 小脑可选的游戏内动作：以**当前游戏协议声明**为准。
///
/// 全本体动作集只是认知全集，游戏协议才决定哪些动作真的能翻译成输入。协议为空
/// （尚未编译 / 旧产物）时保持全集兼容；协议与本体有交集时严格收敛，避免小脑选出
/// 游戏不支持、执行侧静默不发的动作。协议只声明自定义键（无通用动作）时回退全集，
/// 防止把选项清空成只剩「交给大脑」。
fn supported_actions(artifact: &ReflexArtifact) -> Vec<GameAction> {
    let all = all_actions();
    if artifact.protocol_actions.is_empty() {
        return all;
    }
    let filtered: Vec<GameAction> = all
        .into_iter()
        .filter(|action| {
            let key = action.action_key();
            artifact
                .protocol_actions
                .iter()
                .any(|declared| declared.eq_ignore_ascii_case(key))
        })
        .collect();
    if filtered.is_empty() {
        all_actions()
    } else {
        filtered
    }
}

/// 小脑选项：当前游戏协议支持的可行操作 + 一等「交给大脑」选项。
fn all_action_options(artifact: &ReflexArtifact) -> BTreeMap<String, String> {
    let mut options: BTreeMap<String, String> = supported_actions(artifact)
        .into_iter()
        .map(|action| {
            let key = action.action_key().to_string();
            let description = describe_action(&action);
            (key, description)
        })
        .collect();
    // 一等选项：与游戏动作同列，小脑可直接选「交给大脑」处理非游戏内操作。
    options.insert(
        BRAIN_INTERVENE_ACTION_KEY.to_string(),
        BRAIN_INTERVENE_DESCRIPTION.to_string(),
    );
    options
}

fn all_actions() -> Vec<GameAction> {
    vec![
        GameAction::Move(Direction::Up),
        GameAction::Move(Direction::Down),
        GameAction::Move(Direction::Left),
        GameAction::Move(Direction::Right),
        GameAction::Interact,
        GameAction::Wait,
    ]
}

fn all_action_keys(artifact: &ReflexArtifact) -> Vec<String> {
    let mut keys: Vec<String> = supported_actions(artifact)
        .iter()
        .map(|a| a.action_key().to_string())
        .collect();
    keys.push(BRAIN_INTERVENE_ACTION_KEY.to_string());
    keys
}

fn describe_action(action: &GameAction) -> String {
    match action {
        GameAction::Move(Direction::Up) => "向上移动".to_string(),
        GameAction::Move(Direction::Down) => "向下移动".to_string(),
        GameAction::Move(Direction::Left) => "向左移动".to_string(),
        GameAction::Move(Direction::Right) => "向右移动".to_string(),
        GameAction::Interact => "与对象交互 / 确认".to_string(),
        GameAction::Wait => "原地等待".to_string(),
        GameAction::AskCerebellum => "升级小脑裁决（元动作）".to_string(),
        GameAction::AskBrain => "升级大脑改策略（元动作）".to_string(),
    }
}

#[cfg(test)]
#[path = "reflex_decision_tests.rs"]
mod tests;
