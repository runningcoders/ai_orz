//! 反射快通道决策（domain 实现，经 trait 注入 ReflexHost）。
//!
//! 决策只有一条主路径：产物内联的决策脚本（`script.rhai`）。运行时把一拍里的
//! **整批**原始刺激交给脚本（framework ↔ script 是批量，不逐帧调用），由脚本自己
//! 解析并给出 `route`（act / cerebellum / tactic / brain / wait）与**动作列表**，
//! 运行时只做校验、路由与留痕。
//!
//! 四档决策阶梯（同步性 × 模型）：
//! - `act`：脚本直返，无模型调用；
//! - `cerebellum`：系统一小脑 `decide()` 单次 Pick（上下文轻、实时优先）；
//! - `tactic`：Agent 自己的大脑模型 `think` **单次零工具**裁决本回合动作——
//!   把大脑当小脑用，同步等待、无循环、不写产物；失败强制退回小脑（不再升级）；
//! - `brain`：异步战略脑 think loop（多轮 + 工具 + 改产物），走 GuidanceStream 单飞，
//!   与 `tactic` 物理隔离、互不占用。
//!
//! ⚠️ 没有脚本的旧产物不再走规则集 / 小脑兼容链：直接拦截并交给大脑，提示用户
//! 把产物更新到新版后重新发布。脚本抛错 / 输出非法同样只上报大脑；但小脑超时 /
//! 不可用不是脚本错误——按脚本自己给的兜底动作继续，既不阻塞也不升级大脑。

use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use crate::models::cortex_types::{ChatMessage, ImagePart, ModelCallOptions, ThinkResult};
use crate::models::reflex_artifact::{ReflexArtifact, ReflexPollSpec};
use crate::pkg::RequestContext;
use crate::pkg::policy::decision::{DecisionRequest, DecisionValue, QuestionSpec};
use crate::pkg::policy::rule_set::game::{Direction, GameAction};
use crate::pkg::reflex::bridge::{ReflexDecisionHook, ReflexPollHook, ReflexSessionClose};
use crate::pkg::reflex::decision::{ReflexDecision, ReflexTraceContext};
use crate::pkg::reflex::decision_history::STRATEGY_STUCK_CEREBELLUM_N;
use crate::pkg::reflex::script::{
    DEFAULT_ASK_TIMEOUT_MS, ScriptAction, ScriptOutput, ScriptProgram, ScriptRoute, build_input,
    memory_handle, memory_snapshot, restore_memory,
};
use crate::pkg::reflex::signal::SensorSignal;
use crate::pkg::reflex::state_view::project_state;
use crate::service::domain::runtime::cerebellum_context::share;
use crate::service::domain::runtime::think_trace::{ThinkTraceRound, TraceSink};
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
/// 脚本输入输出通常与相邻帧高度重复。关键帧（脚本标 `needs_reflection` /
/// 明显变化 / 错误）不参与抽样，一律落盘——它们才是事后复盘的原料。
const REFLEX_SUMMARY_EVERY_SECS: u64 = 3;
/// 小脑专用「交给大脑」选项：开局 / 匹配 / 结算等非游戏内的低频操作，
/// 需要理解画面再点击，只有大脑能主动调工具——快通道不硬塞成游戏动作。
///
/// ⚠️ 它不是 `GameAction`，不进协议 binding 表；宿主识别后转大脑指导链路，
/// `execute_action` 的 `resolve_action_tool_calls` 查不到它、天然不误执行。
pub(crate) const BRAIN_INTERVENE_ACTION_KEY: &str = "brain_intervene";
/// 交给大脑的选项说明：直接写进 `QuestionSpec::Pick`，让小脑知道何时选它。
pub(crate) const BRAIN_INTERVENE_DESCRIPTION: &str =
    "交给大脑处理（开局/匹配/结算等非游戏内低频操作，需理解画面再点击，由大脑调用工具执行）";
/// 小脑主动判定「策略失效、该由大脑重写规则」时选的一等选项。
/// 与 `brain_intervene`（非对局操作）区分：这个选项产出 `StrategyStuck`，
/// 提示大脑 `fs_write` 改规则树 / 手册，而不是去调工具完成一次性流程操作。
pub(crate) const STRATEGY_UPDATE_ACTION_KEY: &str = "update_strategy";
pub(crate) const STRATEGY_UPDATE_DESCRIPTION: &str =
    "请求大脑更新策略（现有规则 / 手册反复绕不出当前局面、动作全试过仍卡住时选它，由大脑改规则树）";
/// 战术大脑提示词里「本回合」的说明：与异步战略脑（改产物 / 流程操作）区分开。
const TACTIC_SYSTEM_PROMPT: &str = "\
你是回合制游戏的战术决策助手。目标：只解决**当前这一回合**，从给定候选动作里选一个最能推进局面的动作。\
这不是战略反思——不要修改策略、不要写产物、不要调用工具、不要解释游戏规则。";
/// 战术大脑失败后的强制小脑提示词：逼它落在一个真实游戏动作上，不再升级。
const FORCED_CEREBELLUM_INSTRUCTIONS: &str = "\
战术大脑本回合决策失败，现在必须由你裁决。从候选里选一个能立即执行的游戏动作，\
不要选「交给大脑」或「更新策略」，不要再升级——本回合必须给出一个动作。";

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
    /// 若在这里吞掉决策，前端会拿不到判定帧，掩盖「脚本判对了但工具没发出去」。
    /// 工具调用统一走 Lightweight profile：高频下不发 AOP，避免几秒写满日志。
    async fn decide(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signals: &[SensorSignal],
        trace: &ReflexTraceContext,
    ) -> Option<ReflexDecision> {
        let decision = self
            .decide_inner(ctx, agent_id, artifact, signals, trace)
            .await?;
        // 需要大脑介入的决策是「非游戏内流程操作」：不当游戏动作执行，
        // 宿主读 needs_brain 转大脑指导链路，由大脑主动调工具完成开局/匹配/结算。
        //
        // ⚠️ 但脚本可以同时给兜底动作：大脑要思考几十秒，这期间不能站着不动。
        // 只有动作组全是元动作哨兵（brain_intervene / update_strategy）时才是纯转大脑。
        if decision.needs_brain {
            if decision
                .action_keys
                .iter()
                .all(|key| is_meta_action_key(key))
            {
                return Some(decision);
            }
            self.execute_action(ctx, artifact, &decision).await;
            return Some(decision);
        }
        // 动作一旦确定就立即下发并返回，不做任何额外 LLM 等待。
        self.execute_action(ctx, artifact, &decision).await;
        // 拉取节奏由脚本通过 `poll_interval_ms` 直接控制，决策侧不再调 poll。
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
        let calls = match resolve_group_tool_calls(&artifact.game_id, decision) {
            Ok(calls) => calls,
            Err(reason) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_action_resolve_failed",
                    game_id = %artifact.game_id,
                    action_key = %decision.action_key,
                    reason = %reason,
                    "反射动作参数合并失败，未下发工具调用"
                );
                return;
            }
        };
        for (tool_name, args) in calls {
            let tool_ctx = ctx
                .to_builder()
                .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
                .match_vars(artifact.match_vars.clone())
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

    async fn decide_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signals: &[SensorSignal],
        trace: &ReflexTraceContext,
    ) -> Option<ReflexDecision> {
        // 宿主保证非空；防御式空批直接不决策，避免后面 last() 解包。
        let signal = signals.last()?;
        let started = Instant::now();
        let sink = self.trace_sink(ctx, agent_id, trace);
        if !artifact.has_loadable_content() {
            return None;
        }
        // 脚本是唯一主路径。没有脚本的旧产物直接拦截并交给大脑，提示更新后重新发布；
        // 不再回退规则集 / 小脑兼容链，避免静默用旧口径继续执行。
        let Some(program) = artifact.script_program.as_deref() else {
            const HINT: &str = "旧产物缺少 script.rhai，当前版本已不支持；请更新产物并重新发布";
            let mut decision = ReflexDecision::brain_intervene(
                BRAIN_INTERVENE_ACTION_KEY,
                Vec::new(),
                0.0,
                BTreeMap::new(),
            );
            decision.brain_scene = Some("legacy_artifact".to_string());
            let decision = decision.with_brain_hint(HINT);
            let decision = track_change_script(trace, signal, decision);
            self.write_round(
                &sink,
                trace,
                &decision.action_key,
                started,
                serde_json::json!({
                    "source": "legacy_artifact",
                    "action": &decision.action_key,
                    "error": HINT,
                    "batch_size": signals.len(),
                }),
            );
            return Some(decision);
        };
        self.decide_by_script(ctx, agent_id, artifact, signals, trace, program)
            .await
    }

    /// 脚本主路径：一批原始信号 → 一次脚本执行 → 动作列表。
    ///
    /// 运行时不解析 `payload`、不做协议投影、不维护帧数缓存；脚本自己解析并
    /// 通过 `mem_*` 保存跨批观察。小脑介入时回滚 `mem_*` 快照、带同一批帧重放。
    /// 脚本抛错 / 输出非法说明脚本本身有问题，**直接上报大脑**，不再拿规则集接盘。
    async fn decide_by_script(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signals: &[SensorSignal],
        trace: &ReflexTraceContext,
        program: &ScriptProgram,
    ) -> Option<ReflexDecision> {
        let started = Instant::now();
        let sink = self.trace_sink(ctx, agent_id, trace);
        let signal = signals.last().expect("non-empty batch");
        let memory = memory_handle(&trace.session_id, &artifact.build);
        // 快照要在第一次执行**之前**：脚本一跑就可能写 `mem_*`，重放前得能撤销。
        let snapshot = memory_snapshot(&memory);
        let input = build_input(signals, artifact, &trace.session_id, trace.round, None);

        let mut output = match program.run(input, Arc::clone(&memory)) {
            Ok(output) => output,
            Err(error) => {
                let decision = track_change_script(
                    trace,
                    signal,
                    script_brain_fallback(None, error.to_string().as_str()),
                );
                self.write_script_round(
                    &sink,
                    trace,
                    &decision,
                    started,
                    ScriptRoute::Wait,
                    "",
                    &memory_snapshot(&memory),
                    Some(&error.to_string()),
                    signals.len(),
                );
                return Some(decision);
            }
        };

        // 脚本请求模型裁决（小脑 / 战术大脑）：问 → 回滚记忆 → 带结论重跑**同一批帧**，
        // 结论由脚本自己消费（`input.brain.pick`），两条路共用同一套 replay 机制。
        //
        // ⚠️ 只重放一次。重跑后仍在请求说明脚本没消费 `input.brain`，属契约问题，
        // 用脚本自己给的兜底动作收尾，绝不在这里循环问模型。
        if matches!(output.route, ScriptRoute::Cerebellum | ScriptRoute::Tactic) {
            let requested = output.route;
            let answer = if requested == ScriptRoute::Tactic {
                // 战术大脑（同步单次，Agent 自己的大脑模型）失败 → 强制退回小脑，
                // 逼它在本回合给出一个真实动作；不异步升级战略脑。
                match self
                    .ask_tactic_brain(ctx, agent_id, artifact, signal, trace, &output)
                    .await
                {
                    Some(answer) => Some(answer),
                    None => {
                        crate::sys_warn!(
                            ctx,
                            "reflex_tactic_brain_failed",
                            agent_id = %agent_id,
                            "战术大脑未产出动作：强制退回小脑裁决本回合"
                        );
                        self.ask_cerebellum_forced(ctx, agent_id, artifact, signal, trace, &output)
                            .await
                    }
                }
            } else {
                self.ask_cerebellum(ctx, agent_id, artifact, signal, trace, &output)
                    .await
            };
            match answer {
                Some(answer) => {
                    restore_memory(&memory, &snapshot);
                    let replay = build_input(
                        signals,
                        artifact,
                        &trace.session_id,
                        trace.round,
                        Some(&answer),
                    );
                    match program.run(replay, Arc::clone(&memory)) {
                        Ok(replayed)
                            if replayed.route != ScriptRoute::Cerebellum
                                && replayed.route != ScriptRoute::Tactic =>
                        {
                            output = replayed;
                        }
                        Ok(_) => {
                            output.route = fallback_route(&output.actions);
                            output.reason =
                                format!("重放后仍在请求{}：已用兜底动作收尾", requested.as_str());
                        }
                        Err(error) => {
                            output.route = fallback_route(&output.actions);
                            output.reason = format!("重放失败：{error}");
                        }
                    }
                }
                // 超时 / 不可用 / 超场景上限：不阻塞、不升级战略脑，直接执行兜底动作。
                None => {
                    output.route = fallback_route(&output.actions);
                }
            }
        }

        // 脚本是唯一有资格决定「读多快」的地方：它直接改会话内存节拍，
        // 不再走旧的 poll_tune 场景表 / 小脑调参。
        if let Some(interval_ms) = output.poll_interval_ms {
            crate::pkg::reflex::ReflexHost::global().apply_poll_interval(
                agent_id,
                &trace.session_id,
                interval_ms,
            );
        }

        let decision = match output.route {
            ScriptRoute::Act => match validate_script_actions(artifact, &output.actions) {
                Ok(actions) => {
                    ReflexDecision::from_script_actions(actions, output.needs_reflection)
                }
                Err(reason) => script_brain_fallback(Some(&output), &reason),
            },
            ScriptRoute::Wait => ReflexDecision::from_script(
                vec![GameAction::Wait.action_key().to_string()],
                output.needs_reflection,
            ),
            ScriptRoute::Brain => script_brain_decision(signal, &output),
            // 重放没能替换掉请求（脚本没消费 `input.brain`）：兜底动作收尾，不再问一次模型。
            ScriptRoute::Cerebellum | ScriptRoute::Tactic => ReflexDecision::from_script_actions(
                fallback_actions(&output.actions),
                output.needs_reflection,
            ),
        };
        let decision = track_change_script(trace, signal, decision);
        trace
            .hit_stats
            .record(decision.execution_keys().into_iter().map(str::to_string));
        self.write_script_round(
            &sink,
            trace,
            &decision,
            started,
            output.route,
            &output.reason,
            &memory_snapshot(&memory),
            None,
            signals.len(),
        );
        Some(decision)
    }

    /// 脚本请求战术大脑：用 Agent **自己的大脑模型**同步单次裁决本回合动作。
    ///
    /// 与小脑的关键差异：小脑是系统一模型（`/systemone` 的 Pick），上下文轻；
    /// 战术大脑走 cortex `think` 的**单次、零工具**调用——它读得懂玩法手册和协议
    /// 投影状态，专门解「当前这一步怎么走」。无循环、不写产物、不调用工具，
    /// 所以不会占用异步战略脑的单飞 worker，也不产生工具副作用。
    ///
    /// 输出解析成与 `input.brain.pick` 同形的 `{ pick, confidence }`，脚本无需
    /// 区分答案来自小脑还是战术大脑。`None` = 失败 / 超时 / 解析不出候选动作，
    /// 调用方据此强制退回小脑。
    async fn ask_tactic_brain(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
        output: &ScriptOutput,
    ) -> Option<Value> {
        let options = script_cerebellum_options(artifact, output);

        let mut agent = self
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
            .ok()
            .flatten()?;
        let brain_ctx = self
            .domain
            .wake_agent_brain(ctx.clone(), &mut agent)
            .await
            .ok()?;
        let brain = agent.brain.as_ref().cloned()?;
        // 战术大脑走 Agent 自己的大脑模型：容量必须取**该模型**的配置，
        // 不是默认小脑模型的。两者上下文窗口可能差数倍，按小脑裁会静默丢判据。
        // Cli/Remote 没有 model_provider ⇒ None = 不裁（未配置不猜不裁）。
        let capacity = brain
            .model_provider()
            .and_then(|provider| provider.context_capacity_tokens());

        // 上下文 = 小脑同款（脚本 ask + 局面 + 倾向动作 + 战术手册）再加玩法手册与
        // 协议投影状态——这正是战术大脑比小脑「多懂一层」的地方。
        let mut state_text = String::new();
        if !output.ask.trim().is_empty() {
            state_text.push_str(&format!("脚本请求：{}\n", output.ask.trim()));
        }
        state_text.push_str(&format!(
            "game_id={} game_name={}\nsignal={}/{}\nround={}\n",
            artifact.game_id, artifact.game_name, signal.source, signal.kind, trace.round,
        ));
        if let Some(hint) = cerebellum_hold_hint(&output.actions) {
            state_text.push_str(&hint);
        }
        if !artifact.manual.trim().is_empty() {
            state_text.push_str("战术手册（脚本/产物维护）：\n");
            state_text.push_str(&within_budget(
                artifact.manual.trim(),
                capacity,
                share::REFLEX_MANUAL_BP,
            ));
        }
        if !artifact.game_manual.trim().is_empty() {
            state_text.push_str("玩法手册（操作全集）：\n");
            state_text.push_str(&within_budget(
                artifact.game_manual.trim(),
                capacity,
                share::REFLEX_MANUAL_BP,
            ));
        }
        let projected = project_state(&signal.payload, artifact.protocol.as_ref());
        if projected.declared && !projected.is_empty() {
            state_text.push_str("协议重点字段：\n");
            state_text.push_str(&projected.render_within(512));
        }

        // 候选动作清单：让模型从**协议声明的可行动作**里挑，避免编造 bindings 外的键。
        let candidate_lines = options
            .iter()
            .map(|(key, desc)| format!("- {key}: {desc}"))
            .collect::<Vec<_>>()
            .join("\n");
        let user_text = format!(
            "当前局面：\n{state_text}\n\n候选动作：\n{candidate_lines}\n\n\
             只回复候选项里的一个动作 key，不要解释、不要加标点、不要写产物。\
             若确需交给大脑做流程操作才回 brain_intervene。"
        );

        // Cli/Remote Agent 的 think 只取最后一条 user 消息，system 约束会被丢掉；
        // 把同一份约束前置进 user_text，保证「只回候选 key / 不改策略」不被弱化。
        // Local 仍走标准 system + user 双消息，避免重复提示。
        let mut messages: Vec<ChatMessage> = Vec::new();
        let user_text = if brain.is_external() {
            format!("{TACTIC_SYSTEM_PROMPT}\n\n{user_text}")
        } else {
            messages.push(ChatMessage::system(TACTIC_SYSTEM_PROMPT));
            user_text
        };
        if signal.images().is_empty() {
            messages.push(ChatMessage::user(user_text));
        } else {
            messages.push(ChatMessage::UserMultimodal {
                text: user_text,
                images: signal.images(),
            });
        }

        // 零工具：单次问答，不进 think loop、不写产物、不产生外部副作用。
        // ⚠️ 大脑调用不设调用级短超时：大脑推理本就耗时几十秒（长上下文 / 工具循环），
        // 用脚本为实时小脑设计的 `timeout_ms`（钳到 800ms~5s）去砍它会腰斩回合制决策。
        // 等待上限交给底层 LLM 超时兜底（空闲 60s / 总时长 MAX_TIMEOUT），只在下游真
        // 挂死时中断；「这回合等到什么时候」由上层回合窗口 / 策略节奏决定，不是模型
        // 调用级的事。失败 / 解析不出动作 → 调用方强制退小脑，不留空帧。
        let result = self
            .domain
            .brain_dal()
            .think(
                brain_ctx,
                &brain,
                &messages,
                &[],
                &ModelCallOptions::default(),
            )
            .await
            .ok()?;
        let ThinkResult::Final { content, .. } = result else {
            return None;
        };
        parse_tactic_pick(&content, &options)
            .map(|pick| serde_json::json!({ "pick": pick, "confidence": 1.0 }))
    }

    /// 战术大脑失败后的强制小脑：同普通小脑，但无场景次数上限、提示词改为
    /// 「必须选一个真实游戏动作」，且剔除两个「升级到大脑」的一等选项——
    /// 这是决策链的最后兜底，再退回就只能空帧。
    async fn ask_cerebellum_forced(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
        output: &ScriptOutput,
    ) -> Option<Value> {
        self.ask_cerebellum_inner(ctx, agent_id, artifact, signal, trace, output, true)
            .await
    }

    /// 脚本请求小脑：问一个问题，拿回一个结论。
    ///
    /// 上下文由脚本给（`ask`），框架只在前面拼通用信息（game_id / 战术手册）；
    /// 结论回灌脚本、由脚本自己消费——小脑不再是「决策终点」。
    ///
    /// `None` = 这次没拿到结论（超时 / 不可用 / 超场景上限）：调用方直接用
    /// 脚本给的兜底动作，**不阻塞、也不升级大脑**。
    async fn ask_cerebellum(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
        output: &ScriptOutput,
    ) -> Option<Value> {
        self.ask_cerebellum_inner(ctx, agent_id, artifact, signal, trace, output, false)
            .await
    }

    /// 小脑决策内核：`forced=true` 时绕过场景上限、换强制提示词、剔除升级选项。
    #[allow(clippy::too_many_arguments)]
    async fn ask_cerebellum_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        trace: &ReflexTraceContext,
        output: &ScriptOutput,
        forced: bool,
    ) -> Option<Value> {
        let scene = script_scene(signal, output);
        // 硬上限：同场景连续问够次数就不再问，避免脚本退化成「拿不准就问」的定时器。
        // 强制兜底不受此限——它是战术大脑失败后的最后一环。
        if !forced
            && trace.decision_history.scene_cerebellum_count(&scene) >= STRATEGY_STUCK_CEREBELLUM_N
        {
            return None;
        }
        trace.decision_history.note_cerebellum(&scene);

        let mut options = script_cerebellum_options(artifact, output);
        if forced {
            options.remove(BRAIN_INTERVENE_ACTION_KEY);
            options.remove(STRATEGY_UPDATE_ACTION_KEY);
        }
        if options.is_empty() {
            return None;
        }
        let instructions = if forced {
            FORCED_CEREBELLUM_INSTRUCTIONS.to_string()
        } else {
            "决策脚本已解析过游戏输出并给出倾向动作。结合战术手册确认它是否可行：\
                       可行就选它，不可行则从候选中选一个更保守的；\
                       只有确定需要大脑介入时才选 brain_intervene / update_strategy。"
                .to_string()
        };
        let capacity = crate::service::dal::brain::cerebellum_context_capacity(ctx).await;

        let mut state_text = String::new();
        if !output.ask.trim().is_empty() {
            state_text.push_str(&format!("脚本请求：{}\n", output.ask.trim()));
        }
        state_text.push_str(&format!(
            "game_id={} game_name={}\nsignal={}/{}\nround={}\n",
            artifact.game_id, artifact.game_name, signal.source, signal.kind, trace.round,
        ));
        if let Some(hint) = cerebellum_hold_hint(&output.actions) {
            state_text.push_str(&hint);
        }
        if !artifact.manual.trim().is_empty() {
            state_text.push_str("战术手册（脚本/产物维护）：\n");
            state_text.push_str(&within_budget(
                artifact.manual.trim(),
                capacity,
                share::REFLEX_MANUAL_BP,
            ));
        }

        let request = DecisionRequest {
            scene: DECISION_SCENE,
            state: decision_state(&state_text, &signal.images()),
            questions: BTreeMap::from([(
                QUESTION_ID.to_string(),
                QuestionSpec::Pick {
                    instructions,
                    options: options.clone(),
                },
            )]),
            // 实时性优先：等多久由脚本声明（已在解析时钳到 [800ms, 5s]）。
            timeout_ms: Some(output.timeout_ms.unwrap_or(DEFAULT_ASK_TIMEOUT_MS)),
        };

        let mut agent = self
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
            .ok()
            .flatten()?;
        let brain_ctx = self
            .domain
            .wake_agent_brain(ctx.clone(), &mut agent)
            .await
            .ok()?;
        let brain = agent.brain.as_ref().cloned()?;
        let outcome = self
            .domain
            .brain_dal()
            .decide(brain_ctx, &brain, vec![request])
            .await;
        let Some(DecisionValue::Pick {
            chosen, confidence, ..
        }) = outcome.answers.get(QUESTION_ID)
        else {
            return None;
        };
        // 协议层只保证答案类型合法，不保证 chosen 属于本次请求的 options。
        // 候选外的 key 回灌给脚本可能被当成真实动作做语义映射，这里按
        // 「这轮没拿到结论」降级：普通脚本走兜底动作，forced 走最后一环。
        if !options.contains_key(chosen) {
            return None;
        }
        Some(serde_json::json!({ "pick": chosen, "confidence": confidence }))
    }

    /// 脚本帧是否值得写一份完整 round：普通帧随 3 秒抽样窗口，关键帧
    /// （脚本标 `needs_reflection` / 明显变化 / 决策错误）不受抽样限制。
    ///
    /// ⚠️ 与 SSE 的 `classify_frame` 共用 `sample_due` 与 `change`，但推帧与
    /// 落盘口径不同：这里只控 JSONL 写入密度。10 帧/秒的局若每帧都带记忆
    /// 快照写盘，几分钟就能把一轮 trace 撑到数 MB。
    fn should_write_script_round(sample_due: bool, decision: &ReflexDecision, error: bool) -> bool {
        error || sample_due || decision.change.is_change() || decision.needs_reflection
    }

    /// 脚本决策留痕：route、动作列表、判据（脚本 reason）、记忆快照一次写全。
    /// 一批 = 一个 round，`batch_size` 记录本批帧数，前端不会把「一批一次决策」
    /// 误读成「只处理了一帧」。
    #[allow(clippy::too_many_arguments)]
    fn write_script_round(
        &self,
        sink: &TraceSink,
        trace: &ReflexTraceContext,
        decision: &ReflexDecision,
        started: Instant,
        route: ScriptRoute,
        reason: &str,
        memory: &serde_json::Value,
        error: Option<&str>,
        batch_size: usize,
    ) {
        if !Self::should_write_script_round(trace.sample_due, decision, error.is_some()) {
            return;
        }
        let mut detail = serde_json::json!({
            "source": "script",
            "route": route.as_str(),
            "action": &decision.action_key,
            "actions": &decision.action_keys,
            "reason": reason,
            "needs_reflection": decision.needs_reflection,
            "batch_size": batch_size,
            "memory": memory,
        });
        if let Some(error) = error {
            detail["error"] = serde_json::json!(error);
        }
        self.write_round(sink, trace, &decision.action_key, started, detail);
    }

    async fn on_session_stopped_inner(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        trace: &ReflexTraceContext,
        close: ReflexSessionClose,
    ) {
        let sink = self.trace_sink(ctx, agent_id, trace);
        // 会话结束清脚本记忆，避免按会话累积。
        crate::pkg::reflex::script::clear_session(&trace.session_id);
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
    /// 一个策略周期 = 一条思考轨迹：run_id 由宿主按 `{session_id}_{strategy_round}` 生成，
    /// scene 用 `reflex` 与图 run 区分。大脑改完策略后轮次 +1，换下一条独立轨迹；
    /// 同轮内的反射判定、小脑判定与大脑思考共用本 run_id，查询侧自然合并展示。
    fn trace_sink(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        trace: &ReflexTraceContext,
    ) -> TraceSink {
        TraceSink::new(agent_id, &trace.run_id, TRACE_SCENE).with_scope(
            ctx.project_id().map(String::as_str),
            ctx.task_id().map(String::as_str),
        )
    }

    /// 脚本决策共用的 round 写入点。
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
        // 对局变量来自宿主最新产物快照（poll 只拿到 spec，不经 decide 传入 artifact）。
        let match_vars = crate::pkg::reflex::ReflexHost::global()
            .artifact(agent_id)
            .map(|artifact| artifact.match_vars)
            .unwrap_or_default();
        let poll_ctx = ctx
            .to_builder()
            .call_profile(crate::pkg::request_context::CallProfile::Lightweight)
            .match_vars(match_vars)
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
///
/// 脚本给该动作带了 args 时：要求 binding 恰好一个工具步骤，按「脚本值覆盖
/// binding 基础值」合并；多步骤无法确定合并目标，返回错误由调用方记录。
fn resolve_action_tool_calls(
    game_id: &str,
    action_key: &str,
    extra_args: Option<&serde_json::Value>,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    let tool_steps: Vec<_> = crate::pkg::adapter::game::translate(game_id, action_key)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|step| {
            step.tool_name()
                .map(|name| (name.to_string(), step.args.clone()))
        })
        .collect();
    if extra_args.is_some() && tool_steps.len() != 1 {
        return Err(format!(
            "动作 `{action_key}` 携带 args 需要协议 binding 恰好一个工具步骤（当前 {} 个）",
            tool_steps.len()
        ));
    }
    tool_steps
        .into_iter()
        .map(|(name, base_args)| {
            let args = match extra_args {
                Some(extra) => {
                    merge_tool_args(base_args.unwrap_or(serde_json::Value::Null), extra)?
                }
                None => base_args.unwrap_or(serde_json::Value::Null),
            };
            Ok((name, args))
        })
        .collect()
}

/// 合并动作参数：脚本 args 必须是 JSON 对象，同名键覆盖 binding 基础值。
fn merge_tool_args(
    base: serde_json::Value,
    extra: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let Some(extra_object) = extra.as_object() else {
        return Err("动作 args 必须是 JSON 对象".to_string());
    };
    match base {
        serde_json::Value::Null => Ok(serde_json::Value::Object(extra_object.clone())),
        serde_json::Value::Object(mut object) => {
            for (key, value) in extra_object {
                object.insert(key.clone(), value.clone());
            }
            Ok(serde_json::Value::Object(object))
        }
        _ => Err("协议 binding 的基础 args 不是 JSON 对象，无法合并动作参数".to_string()),
    }
}

/// 动作组 → 工具调用序列（纯查表，零 I/O）。
///
/// 优先按协议 `batch` 声明合成**一次**批量调用；未声明批量 / 动作无法展开 /
/// 任一动作携带脚本 args 时，逐条按 bindings 翻译单发（批量模板不承载每动作参数）。
fn resolve_group_tool_calls(
    game_id: &str,
    decision: &ReflexDecision,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    let keys: Vec<&str> = decision
        .execution_keys()
        .into_iter()
        .filter(|key| !is_meta_action_key(key))
        .collect();
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let has_action_args = keys
        .iter()
        .any(|key| decision.action_args.contains_key(*key));
    if !has_action_args && let Some(call) = crate::pkg::adapter::game::batch_call(game_id, &keys) {
        return Ok(vec![call]);
    }
    let mut calls = Vec::new();
    for key in keys {
        calls.extend(resolve_action_tool_calls(
            game_id,
            key,
            decision.action_args.get(key),
        )?);
    }
    Ok(calls)
}

/// 校验脚本给出的动作组：非空、非元动作、且都在当前游戏协议 bindings 内。
/// 协议为空（未编译 / 旧产物）时不做白名单过滤，但仍拒绝元动作哨兵。
/// 动作带 args 时要求 args 是对象，且协议 binding 恰好一个工具步骤。
fn validate_script_actions(
    artifact: &ReflexArtifact,
    actions: &[ScriptAction],
) -> Result<Vec<ScriptAction>, String> {
    let mut validated = Vec::with_capacity(actions.len());
    for action in actions {
        let key = action.action_key.trim();
        if key.is_empty() {
            continue;
        }
        if is_meta_action_key(key)
            || key == BRAIN_INTERVENE_ACTION_KEY
            || key == STRATEGY_UPDATE_ACTION_KEY
        {
            return Err(format!("动作 `{key}` 是元动作哨兵，不能作为游戏动作下发"));
        }
        if !artifact.protocol_actions.is_empty()
            && !artifact
                .protocol_actions
                .iter()
                .any(|declared| declared.eq_ignore_ascii_case(key))
        {
            return Err(format!("动作 `{key}` 不在当前游戏协议 bindings 内"));
        }
        if let Some(args) = action.args.as_ref() {
            if !args.is_object() {
                return Err(format!("动作 `{key}` 的 args 必须是 JSON 对象"));
            }
            if let Some(protocol) = artifact.protocol.as_ref() {
                let tool_step_count = protocol
                    .bindings
                    .get(key)
                    .map(|steps| {
                        steps
                            .iter()
                            .filter(|step| step.tool_name().is_some())
                            .count()
                    })
                    .unwrap_or(0);
                if tool_step_count != 1 {
                    return Err(format!(
                        "动作 `{key}` 携带 args 需要协议 binding 恰好一个工具步骤（当前 {tool_step_count} 个）"
                    ));
                }
            }
        }
        validated.push(ScriptAction {
            action_key: key.to_string(),
            args: action.args.clone(),
        });
    }
    if validated.is_empty() {
        return Err("脚本没有给出任何有效动作".to_string());
    }
    Ok(validated)
}

/// 脚本执行错误 / 输出违反协议时：**直接上报大脑**。
///
/// 这类失败说明脚本 / 策略本身有问题，拿别的动作接盘只会把错误藏起来；让大脑
/// 看到脚本给出的 `ask` 与失败原因，重写脚本后再发布。小脑超时 / 不可用走另一条
/// 路：那不是脚本错误，按脚本给的兜底动作继续（见 `decide_by_script`）。
fn script_brain_fallback(output: Option<&ScriptOutput>, reason: &str) -> ReflexDecision {
    let scene = output
        .map(|output| output.scene.trim())
        .filter(|scene| !scene.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| "script_fallback".to_string());
    let hint = match output {
        Some(output) if !output.ask.trim().is_empty() => {
            format!("{}（脚本降级：{reason}）", output.ask.trim())
        }
        _ => format!("决策脚本降级（{reason}），请接管本帧；修正后可重新发布脚本。"),
    };
    let mut decision = ReflexDecision::brain_intervene(
        BRAIN_INTERVENE_ACTION_KEY,
        Vec::new(),
        0.0,
        BTreeMap::new(),
    );
    decision.brain_scene = Some(scene);
    decision.with_brain_hint(hint)
}

/// `route=brain`：脚本明确要求大脑介入（流程操作 / 策略失效）。
fn script_brain_decision(signal: &SensorSignal, output: &ScriptOutput) -> ReflexDecision {
    let scene = script_scene(signal, output);
    let confidence = output.confidence.unwrap_or(1.0);
    let mut decision = if output.strategy_stuck {
        ReflexDecision::strategy_stuck_by_cerebellum(
            STRATEGY_UPDATE_ACTION_KEY,
            &scene,
            0,
            Vec::new(),
            confidence,
            BTreeMap::new(),
        )
    } else {
        ReflexDecision::brain_intervene(
            BRAIN_INTERVENE_ACTION_KEY,
            Vec::new(),
            confidence,
            BTreeMap::new(),
        )
    };
    decision.brain_scene = Some(scene);
    // 脚本给了兜底动作就一起带上：`needs_brain` 只负责转大脑，动作仍照常下发。
    if !output.actions.is_empty() {
        decision.action_key = output.actions[0].action_key.clone();
        decision.action_keys = output
            .actions
            .iter()
            .map(|action| action.action_key.clone())
            .collect();
        decision.action_args = output
            .actions
            .iter()
            .filter_map(|action| {
                action
                    .args
                    .clone()
                    .map(|args| (action.action_key.clone(), args))
            })
            .collect();
    }
    decision.with_brain_hint(output.ask.clone())
}

/// 没拿到小脑结论时的去向：脚本给了兜底动作就执行它，否则等待。
fn fallback_route(actions: &[ScriptAction]) -> ScriptRoute {
    if actions.is_empty() {
        ScriptRoute::Wait
    } else {
        ScriptRoute::Act
    }
}

/// 兜底动作组：空则退回 `wait`，不留空帧。
fn fallback_actions(actions: &[ScriptAction]) -> Vec<ScriptAction> {
    if actions.is_empty() {
        vec![ScriptAction {
            action_key: GameAction::Wait.action_key().to_string(),
            args: None,
        }]
    } else {
        actions.to_vec()
    }
}

/// 把小脑要审的「脚本倾向」写进请求：它据此判断「确认」还是「换更保守的」。
fn cerebellum_hold_hint(actions: &[ScriptAction]) -> Option<String> {
    let keys = actions
        .iter()
        .map(|action| action.action_key.trim())
        .filter(|action| !action.is_empty())
        .collect::<Vec<_>>();
    if keys.is_empty() {
        None
    } else {
        Some(format!("脚本倾向的动作：{}\n", keys.join(", ")))
    }
}

/// 脚本交给大脑时的去重场景：脚本没给就退回刺激类型，不再按协议投影。
fn script_scene(signal: &SensorSignal, output: &ScriptOutput) -> String {
    let scene = output.scene.trim();
    if scene.is_empty() {
        format!("{}:{}", signal.source, signal.kind)
    } else {
        scene.to_string()
    }
}

/// 小脑候选：脚本显式声明优先；未声明则用协议支持的动作全集。
/// 两个「交给大脑」的一等选项始终保留，小脑仍可升级。
fn script_cerebellum_options(
    artifact: &ReflexArtifact,
    output: &ScriptOutput,
) -> BTreeMap<String, String> {
    if output.options.is_empty() {
        return all_action_options(artifact);
    }
    let mut options = BTreeMap::new();
    for key in &output.options {
        let key = key.trim();
        if key.is_empty()
            || is_meta_action_key(key)
            || key == BRAIN_INTERVENE_ACTION_KEY
            || key == STRATEGY_UPDATE_ACTION_KEY
        {
            continue;
        }
        if !artifact.protocol_actions.is_empty()
            && !artifact
                .protocol_actions
                .iter()
                .any(|declared| declared.eq_ignore_ascii_case(key))
        {
            continue;
        }
        let description = describe_key(key).unwrap_or_else(|| "脚本声明的候选动作".to_string());
        options.entry(key.to_string()).or_insert(description);
    }
    options.insert(
        BRAIN_INTERVENE_ACTION_KEY.to_string(),
        BRAIN_INTERVENE_DESCRIPTION.to_string(),
    );
    options.insert(
        STRATEGY_UPDATE_ACTION_KEY.to_string(),
        STRATEGY_UPDATE_DESCRIPTION.to_string(),
    );
    options
}

/// 已知动作键 → 中文说明；未知键返回 None。
fn describe_key(key: &str) -> Option<String> {
    all_actions()
        .into_iter()
        .find(|action| action.action_key().eq_ignore_ascii_case(key))
        .map(|action| describe_action(&action))
}

/// 脚本帧的变化检测：只推进会话基线（上一帧 kind / 动作组），不做场景投影、
/// 不写任何历史帧集合；脚本跨帧观察一律用 `mem_*`。
fn track_change_script(
    trace: &ReflexTraceContext,
    signal: &SensorSignal,
    decision: ReflexDecision,
) -> ReflexDecision {
    let action_group = decision.execution_keys().join(",");
    let change = trace.change_detector.observe(&signal.kind, &action_group);
    decision.with_change(change)
}

/// 从战术大脑的自由文本回复里提取一个候选动作 key。
///
/// 只认候选项里的 key（大小写不敏感、忽略空白）：先取整段，再退而求其次找
/// 唯一出现在回复里的候选；匹配到多个或零个都视为失败（`None`），由调用方
/// 强制退回小脑——绝不猜 bindings 外的键，也不让模型发明动作。
fn parse_tactic_pick(content: &str, options: &BTreeMap<String, String>) -> Option<String> {
    let trimmed = content.trim().trim_matches(['`', '"', '\'']).trim();
    if trimmed.is_empty() {
        return None;
    }
    // 整段恰好是一个候选 key（最常见、最可靠）。
    if let Some(exact) = options.keys().find(|key| key.eq_ignore_ascii_case(trimmed)) {
        return Some(exact.clone());
    }
    // 退而求其次：回复里只出现了一个候选 key 才算命中；多个 = 模型没决断。
    // 用「key 边界」而非裸 contains：候选常有前缀关系（move.up / move.up_long），
    // 裸 contains 会把只提到长 key 的回复同时算成两个候选命中，误判成模型没决断。
    let lower = content.to_ascii_lowercase();
    let mut matched = options
        .keys()
        .filter(|key| contains_key_with_boundary(&lower, &key.to_ascii_lowercase()))
        .cloned();
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

/// `haystack` 中是否出现完整的 `key`：前后都不能是 key 组成字符。
///
/// 动作键常见分隔符 `_` `-` `.` 都算 key 字符，所以 `move.up` 不会在
/// `move.up_long` 里命中。用 `match_indices` 而非手写切片，UTF-8 文本也安全
/// （匹配位置一定是字符边界）。
fn contains_key_with_boundary(haystack: &str, key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    haystack.match_indices(key).any(|(idx, _)| {
        let before = haystack[..idx].chars().next_back();
        let after = haystack[idx + key.len()..].chars().next();
        !before.is_some_and(is_key_char) && !after.is_some_and(is_key_char)
    })
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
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

/// 小脑选项：当前游戏协议支持的可行操作 + 两个一等「交给大脑」选项。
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
    // 一等选项：小脑判定现有策略反复失效时，主动请求大脑改规则。
    options.insert(
        STRATEGY_UPDATE_ACTION_KEY.to_string(),
        STRATEGY_UPDATE_DESCRIPTION.to_string(),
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
