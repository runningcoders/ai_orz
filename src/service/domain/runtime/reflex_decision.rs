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
//!
//! ⚠️ 优先级差距只比较**分支声明位置的差**，不用技能下标放大差距：跨技能的同级
//! 命中视为并列，仍交给小脑——这正是「规则集打架」需要战术判断的场景。

use async_trait::async_trait;
use common::api::PaginationParams;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crate::models::reflex_artifact::ReflexArtifact;
use crate::models::skill::{REFLEX_RULESET_FILE, REFLEX_SKILL_CATEGORY};
use crate::pkg::RequestContext;
use crate::pkg::policy::decision::{DecisionRequest, DecisionValue, QuestionSpec};
use crate::pkg::policy::rule_set::game::{Direction, GameAction};
use crate::pkg::policy::rule_set::{Facts, NoopJudgement};
use crate::pkg::reflex::bridge::{ReflexDecisionHook, ReflexSessionClose};
use crate::pkg::reflex::decision::{ReflexDecision, ReflexTraceContext};
use crate::pkg::reflex::signal::SensorSignal;
use crate::service::dal::policy::RuleSetDal;
use crate::service::domain::runtime::cerebellum_context::ContextBundle;
use crate::service::domain::runtime::reflex_context_pack::collect_keywords;
use crate::service::domain::runtime::think_trace::{
    ThinkTraceCerebellum, ThinkTraceRound, TraceSink,
};
use crate::service::domain::runtime::{RuntimeAwakening, RuntimeDomainImpl, RuntimeToolExecution};

/// 同一 scene 固定一个 qid：决策请求只有一题，不做多题拼批。
const QUESTION_ID: &str = "action";
/// 反射会话在思考轨迹里的 scene（一条会话 = 一条 run）
const TRACE_SCENE: &str = "reflex";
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
/// 优先级差距阈值：排序后相邻候选的分支序号差 >= 此值视为规则集意见明确，
/// 直接取最优；差距为 0 或 1 说明几个选择旗鼓相当，升级小脑。
const PRIORITY_GAP_THRESHOLD: usize = 2;

static DECISION_RULE_SET_DAL: OnceLock<RuleSetDal<GameAction>> = OnceLock::new();

fn rule_set_dal() -> &'static RuleSetDal<GameAction> {
    DECISION_RULE_SET_DAL
        .get_or_init(|| RuleSetDal::new(crate::service::dao::policy::sqlite::dao()))
}

/// 一条规则集命中：技能声明序 + 规则内分支声明序，共同决定优先级。
#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    action: GameAction,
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
        self.execute_action(ctx, artifact, &decision).await;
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
    /// 把一次决策的 `action_key` 按游戏协议翻译成工具调用并执行。
    ///
    /// 协议注册表只放无状态编译产物（`pkg::adapter::game::registry`），加载侧在
    /// 产物就绪时已 upsert；这里纯查表，零 I/O。非 `tool:` 前缀的步骤是按键/手柄
    /// 等直连语义，普通游戏链路（HTTP/CLI 工具）暂不处理，留给后续流式后端。
    async fn execute_action(
        &self,
        ctx: &RequestContext,
        artifact: &ReflexArtifact,
        decision: &ReflexDecision,
    ) {
        for (tool_id, args) in resolve_action_tool_calls(&artifact.game_id, &decision.action_key) {
            let tool_ctx = ctx
                .to_builder()
                .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
                .build();
            if let Err(e) = self
                .domain
                .call_tool_by_id(tool_ctx, tool_id.to_string(), args)
                .await
            {
                crate::sys_warn!(
                    ctx,
                    "reflex_action_tool_failed",
                    game_id = %artifact.game_id,
                    tool_id = %tool_id,
                    action_key = %decision.action_key,
                    err = %e,
                    "反射动作的工具调用失败，决策保留、副作用未发出"
                );
            }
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
                    action: hit.action,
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
                        action: hit.action,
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
        let mut seen = BTreeMap::new();
        let ranked: Vec<(String, usize)> = hits
            .iter()
            .filter(|c| seen.insert(c.action.action_key().to_string(), ()).is_none())
            .map(|c| (c.action.action_key().to_string(), c.branch_priority))
            .collect();

        // 命中聚合：普通帧每 20 次才写一条 trace，但**每一帧**都在这里记命中，
        // 只在内存累加；收尾 fact 一次性落盘，所以「某规则命中几次」是精确值。
        trace
            .hit_stats
            .record(ranked.iter().map(|(key, _)| key.clone()));

        // 4. 优先级差距够大（或只有一个候选）→ 规则集意见明确，直返最优。
        // 零命中不在此分支，交给小脑从全集里选。
        let gap = priority_gap(&ranked);
        let opinions_clear = ranked.len() == 1
            || (ranked.len() > 1 && gap.is_some_and(|gap| gap >= PRIORITY_GAP_THRESHOLD));
        if opinions_clear {
            let action_key = ranked
                .first()
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| GameAction::Wait.action_key().to_string());
            let decision = track_change(
                trace,
                signal,
                ReflexDecision::from_ruleset(action_key, ranked),
            );
            // 抽样帧只留轻量证据；变化帧不受 3 秒窗口限制，额外带刺激原文供复盘。
            if trace.sample_due || decision.change.is_change() {
                let mut detail = serde_json::json!({
                    "source": "ruleset",
                    "kind": if decision.change.is_change() { "change" } else { "sample" },
                    "change": decision.change.reason(),
                    "action": &decision.action_key,
                    "signal": format!("{}/{}", signal.source, signal.kind),
                    "candidates": decision.candidates.len(),
                    "sample_interval_secs": REFLEX_SUMMARY_EVERY_SECS,
                });
                if decision.change.is_change() {
                    detail["payload"] = serde_json::to_value(&signal.payload).unwrap_or_default();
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
                "payload": serde_json::to_string(&signal.payload).unwrap_or_default(),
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
        });

        // 5. 升级小脑：全部可行操作作选项，活手册作判据，state 明确区分两类来源。
        let ruleset_hits = ranked
            .iter()
            .map(|(key, priority)| format!("{key}(priority={priority})"))
            .collect::<Vec<_>>()
            .join(", ");
        let all_keys = all_action_keys();
        let instruction = if ranked.is_empty() {
            "规则集没有命中任何操作。请结合战术手册与当前态势，从全部可行操作中选择最合理的一个。"
        } else {
            "下面是规则集按优先级排序的命中操作，它们只是初始建议，未必适合当前场景。请结合战术手册与当前态势，从全部可行操作中选择最优方案；你可以推翻规则集的建议。"
        }
        .to_string();
        // 同上下文最近消息 + 相关短期/长期记忆：用与旁路大脑同一套取数口径。
        // 失败只降级为空块，不拖垮 1.5s 快通道。
        let keywords = collect_keywords(
            &artifact.game_name,
            &skill_names,
            &serde_json::to_string(&signal.payload).unwrap_or_default(),
        );
        let project_id = ctx.project_id().cloned().unwrap_or_default();
        let task_id = ctx.task_id().cloned().unwrap_or_default();
        let pack = self
            .domain
            .collect_reflex_context_pack(ctx, agent_id, &project_id, &task_id, &keywords)
            .await;

        // 分块注册序 = 裁剪优先级：身份/场景 → 刺激 → 手册（核心判据）→ 规则集命中
        // → 最近消息 → 相关记忆 → 候选动作。容量不足时从尾部整块砍，手册恒保住。
        let mut bundle = ContextBundle::new()
            .with_identity(agent_id, "")
            .with_scene(DECISION_SCENE)
            .with_user_message(&format!(
                "game_id={} game_name={}\nsignal.source={} signal.kind={}\nsignal.payload={}",
                artifact.game_id,
                artifact.game_name,
                signal.source,
                signal.kind,
                serde_json::to_string(&signal.payload).unwrap_or_default(),
            ));
        if !project_id.is_empty() || !task_id.is_empty() {
            bundle.push(
                "当前业务上下文",
                format!("project_id={project_id}\ntask_id={task_id}"),
            );
        }
        bundle.push("战术手册", manuals.join("\n\n---\n\n"));
        bundle.push(
            "规则集命中",
            format!("{}（{} 条候选）", ruleset_hits, ranked.len()),
        );
        if !pack.recent_messages.is_empty() {
            bundle.push("同上下文最近消息", pack.recent_messages.join("\n"));
        }
        let short_lines = pack.short_term_lines();
        if !short_lines.is_empty() {
            bundle.push("相关短期记忆", short_lines.join("\n"));
        }
        if !pack.knowledge.is_empty() {
            bundle.push("相关长期知识", pack.knowledge.join("\n"));
        }
        if !pack.related.is_empty() {
            bundle.push("关联知识", pack.related.join("\n"));
        }
        bundle.push("全部可行操作", all_keys.join(", "));

        let capacity = crate::service::dal::brain::cerebellum_context_capacity(ctx).await;
        let state_text = bundle.render_within(capacity);
        let request = DecisionRequest {
            scene: DECISION_SCENE,
            // 与其他小脑场景同口径：单键 `context`，正文由 ContextBundle 统一装配。
            state: serde_json::json!({
                crate::service::domain::runtime::cerebellum_context::STATE_KEY: state_text
            }),
            questions: BTreeMap::from([(
                QUESTION_ID.to_string(),
                QuestionSpec::Pick {
                    instructions: instruction.clone(),
                    options: all_action_options(),
                },
            )]),
            timeout_ms: Some(DECISION_TIMEOUT_MS),
        };
        let request_detail = serde_json::json!({
            "instruction": instruction,
            "options": all_keys.clone(),
            "state": request.state.clone(),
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

/// 按游戏协议把 `action_key` 解析为工具调用序列（纯查表，零 I/O）。
///
/// `tool:` 步骤才产出调用；按键/手柄等 opaque target 留给后续直连后端。
/// 未注册游戏 / 未声明动作返回空，不猜工具——IDL 是白名单。
fn resolve_action_tool_calls(game_id: &str, action_key: &str) -> Vec<(String, serde_json::Value)> {
    crate::pkg::adapter::game::translate(game_id, action_key)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|step| {
            step.tool_id().map(|id| {
                (
                    id.to_string(),
                    step.args.clone().unwrap_or(serde_json::Value::Null),
                )
            })
        })
        .collect()
}

/// 把开放结构的刺激摊平成规则集事实：`source` / `kind` 是两个固定键，
/// payload 的字段平铺覆盖同名键（上层约定，pkg 不解释语义）。
fn signal_facts(signal: &SensorSignal) -> Facts {
    let mut facts = Facts::new();
    facts.insert("source".to_string(), serde_json::json!(signal.source));
    facts.insert("kind".to_string(), serde_json::json!(signal.kind));
    if let Some(obj) = signal.payload.as_object() {
        for (key, value) in obj {
            facts.insert(key.clone(), value.clone());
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
    let change = trace
        .change_detector
        .observe(&signal.kind, &decision.action_key);
    decision.with_change(change)
}

/// 小脑不可用时的安全回退：用第一候选；连候选都没有则 Wait。
fn fallback_decision(ranked: &[(String, usize)]) -> ReflexDecision {
    ReflexDecision::fallback(ranked)
        .unwrap_or_else(|| ReflexDecision::from_ruleset(GameAction::Wait.action_key(), vec![]))
}

/// 排序去重后，最高优先级与次选的分支序号差（只有一个候选时无差距）。
fn priority_gap(ranked: &[(String, usize)]) -> Option<usize> {
    let first = ranked.first()?;
    let second = ranked.get(1)?;
    Some(second.1.abs_diff(first.1))
}

/// 小脑选项：始终是全部可行操作（用户拍板「拼接全集一次判断」）。
fn all_action_options() -> BTreeMap<String, String> {
    all_actions()
        .into_iter()
        .map(|action| {
            let key = action.action_key().to_string();
            let description = describe_action(&action);
            (key, description)
        })
        .collect()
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

fn all_action_keys() -> Vec<String> {
    all_actions()
        .iter()
        .map(|a| a.action_key().to_string())
        .collect()
}

fn describe_action(action: &GameAction) -> String {
    match action {
        GameAction::Move(Direction::Up) => "向上移动".to_string(),
        GameAction::Move(Direction::Down) => "向下移动".to_string(),
        GameAction::Move(Direction::Left) => "向左移动".to_string(),
        GameAction::Move(Direction::Right) => "向右移动".to_string(),
        GameAction::Interact => "与对象交互 / 确认".to_string(),
        GameAction::Wait => "原地等待".to_string(),
    }
}

#[cfg(test)]
#[path = "reflex_decision_tests.rs"]
mod tests;
