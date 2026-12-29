//! 反射通路处理器与会话：神经中枢的「策略执行」组件（快通路）
//!
//! 反射通路的输入是**有规律、有节奏的帧流**：外部刺激经 AOP 输入网关投递、
//! 周期探针经 [`ReflexFrameSensor`](super::sensor::ReflexFrameSensor) 拉取，统一以
//! [`OrganismSignal::ReflexFrame`] 提交中枢，由本处理器开启的常驻会话按批消化：
//!
//! - 指导类信号（user / agent / system）→ 旁路大脑流式锚点（`brain_hook`）；
//! - 实时刺激攒成一批 → 策略脑端口（`decision_hook`）整批判决 → 动作/判定事件；
//! - 需要大脑介入（流程操作 / 策略卡住）→ 机械判重后入队指导，避免刷屏；
//! - 每帧/每批的输出事件经 [`OrganismAction::ReflexOutput`] 交效应器发布 AOP。
//!
//! 策略脑与计划执行解耦：会话只负责节拍、批处理、判重与事件投影，裁决由注入的
//! 端口给出（当前是脚本 + 小脑/战术大脑，未来可以直接替换成小模型策略中心）。
//!
//! 会话是**常驻型**：从首次信号唤醒起持续消费收件箱，直到退出反射模式时中枢取消
//! 该通路（`CancelToken`）才收尾。状态（策略轮次 / 判重表 / 抽样时钟等）放在
//! [`ReflexAgentState`]，随会话生命周期存亡，不落全局表。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use common::error::Result;

use crate::models::events::ReflexOutputEvent;
use crate::models::reflex_artifact::ReflexArtifact;
use crate::pkg::policy::rule_set::game::GameAction;
use crate::pkg::reflex::brain_report::{BrainReportEntry, BrainReportState};
use crate::pkg::reflex::decision::{
    BrainInterveneReason, ReflexDecision, ReflexFrameKind, classify_frame,
};
use crate::pkg::reflex::route::{ReflexRoute, route_signal};
use crate::pkg::reflex::scene::scene_fingerprint_with;
use crate::pkg::reflex::signal::SensorSignal;
use crate::pkg::reflex::state_view::project_state;
use crate::pkg::reflex::stream::GuidanceItem;
use crate::service::domain::runtime::soma::{CancelToken, Processor, RunContext, Session, SomaRun};
use crate::service::domain::runtime::soma_business::{OrganismAction, OrganismSignal};

use super::state::{ReflexAgentState, ReflexShared, non_empty_or_binding, system_ctx_for_agent};

/// 单批最多搬运的信号数：只防信号风暴让一轮决策无限长，不用于控速。
///
/// 脚本单帧是毫秒级，正常积压（几十帧）远低于此；取太小会让积压被切成好几轮、
/// 每轮都要重新入队一次节拍，反而更慢。
const MAX_SIGNALS_PER_TICK: usize = 512;

/// 大脑介入提示词引导语：按理由区分「流程操作」与「策略卡住」。
/// 策略卡住时明确要求大脑读产物、重写决策脚本并重新发布，闭环由大脑自己完成。
fn brain_intervene_lead(
    reason: BrainInterveneReason,
    scene: Option<&str>,
    cerebellum_count: i64,
) -> String {
    match reason {
        BrainInterveneReason::StrategyStuck => format!(
            "【反射快通道 · 策略卡住，请大脑重写决策脚本】\n\
             当前场景已反复升级小脑（{} 次）仍无改善（由同场景同动作重复判据或 \
             `update_strategy` 选项提交，再由小脑裁决），说明现有 `script.rhai` 在该场景失效。\
             请先 `fs_read` 产物手册（manual.md / game_manual.md）与运行态 `script.rhai`，\
             定位是输入解析错、分支缺失还是记忆没维护；再用 `fs_write` 改写 `work/reflex/script.rhai`：\
             针对场景 {} 增加/调整 `fn decide(input)` 的显式分支，跨帧历史用 \
             `mem_get` / `mem_incr` / `mem_push_bounded` 自己维护（框架不注入任何历史字段），\
             所有分支都必须显式返回 route，动作只用协议 key。\
             改完必须先用 `fs_write` 写回四份正文（含 script.rhai）与 artifact.json，\
             再调用 `register_artifact_from_path` 注册（编译发布同步完成，工具返回即生效）；\
             确认注册成功后再输出 Final，不要只写文件就宣称策略已生效。\n",
            cerebellum_count,
            scene.unwrap_or("当前场景"),
        ),
        BrainInterveneReason::FlowOperation => "【反射快通道 · 小脑请求大脑介入】\n\
             小脑判定当前不是对局内的移动/交互，而是需要理解画面后再操作的低频流程动作，\
             只有你能主动调用工具。请结合当前态势与战术手册，判断这是开局、匹配、加载、\
             结算还是其它流程节点，调用合适的工具完成；必要时按产物流程更新手册。\n"
            .to_string(),
    }
}

/// 快通路处理器：每次 Run 打开一个独立的常驻 [`ReflexSession`]
///
/// 处理器持注入的共享端口与 Agent 级运行态；会话本身只做批处理与事件投影。
pub struct ReflexProcessor {
    shared: Arc<ReflexShared>,
    state: Arc<ReflexAgentState>,
}

impl ReflexProcessor {
    /// 装配处理器（共享端口 + 该 Agent 的运行态）
    pub(crate) fn new(shared: Arc<ReflexShared>, state: Arc<ReflexAgentState>) -> Self {
        Self { shared, state }
    }
}

impl Processor<OrganismSignal, OrganismAction> for ReflexProcessor {
    fn name(&self) -> &str {
        "reflex-processor"
    }

    fn open(&self, _run: &SomaRun) -> Result<Box<dyn Session<OrganismSignal, OrganismAction>>> {
        Ok(Box::new(ReflexSession {
            shared: Arc::clone(&self.shared),
            state: Arc::clone(&self.state),
            pending: VecDeque::new(),
        }))
    }
}

/// 常驻反射会话：按批消费收件箱里的 `ReflexFrame`，交给策略脑裁决并输出事件
struct ReflexSession {
    shared: Arc<ReflexShared>,
    state: Arc<ReflexAgentState>,
    /// 超过单批上限的余量信号（上游一帧携带大量信号时下一轮继续消化）
    pending: VecDeque<SensorSignal>,
}

#[async_trait]
impl Session<OrganismSignal, OrganismAction> for ReflexSession {
    async fn run(&mut self, cx: RunContext<OrganismSignal, OrganismAction>) -> Result<()> {
        let cancel = cx.cancel_token();
        loop {
            if cx.is_cancelled() {
                break;
            }
            if self.pending.is_empty() {
                let Some(signal) = recv(&cx, &cancel).await else {
                    break;
                };
                self.collect_signal(signal);
                // 一拍里已到但尚未取走的帧一并搬走：上一轮（可能等策略脑）结束后，
                // 积压的帧在这一轮按序全部消化，不再被切成一帧一轮。
                while self.pending.len() < MAX_SIGNALS_PER_TICK {
                    match cx.inbox().try_recv() {
                        Some(next) => self.collect_signal(next),
                        None => break,
                    }
                }
            }
            if self.pending.is_empty() {
                continue;
            }
            let take = self.pending.len().min(MAX_SIGNALS_PER_TICK);
            let batch: Vec<SensorSignal> = self.pending.drain(..take).collect();
            if let Err(e) = self.process_batch(&cx, batch).await {
                crate::sys_error!(
                    "[reflex] tick failed: agent_id={}, err={}",
                    self.state.agent_id,
                    e
                );
            }
        }
        Ok(())
    }
}

impl ReflexSession {
    fn collect_signal(&mut self, signal: OrganismSignal) {
        match signal {
            OrganismSignal::ReflexFrame { signals } => self.pending.extend(signals),
            other => {
                crate::sys_warn!(
                    "[reflex] 快通路收到非帧信号，已忽略: agent_id={}, signal={:?}",
                    self.state.agent_id,
                    other
                );
            }
        }
    }

    /// 一拍：先按来源分流（指导 → 旁路大脑锚点；实时刺激整批 → 策略脑），
    /// 再按裁决结果分类帧并通过动作交效应器发布。
    async fn process_batch(
        &self,
        cx: &RunContext<OrganismSignal, OrganismAction>,
        signals: Vec<SensorSignal>,
    ) -> Result<()> {
        let agent_id = self.state.agent_id.clone();
        let binding = self.shared.binding(&agent_id);

        // 一拍里先按来源分流：指导消息走大脑锚点（低频、逐条），
        // 实时刺激攒成**一批**，整批只调用一次策略脑，不逐帧回调。
        let mut game_signals = Vec::with_capacity(signals.len());
        for signal in signals {
            let route = route_signal(&signal);
            let mut event = ReflexOutputEvent::observed(&agent_id, &signal);
            event.payload["route"] = serde_json::json!(route.as_str());
            if route == ReflexRoute::Brain {
                // 指导信号：入流式锚点，单 worker 追加式处理，会话不等待。
                // 连发的多条消息只抢一次 worker，其余在同一轮思考的下一帧 LLM 注入。
                let hook_ctx = system_ctx_for_agent(&agent_id, binding.as_ref());
                let message_id = signal
                    .payload
                    .get("message_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                // 信号自带上下文优先；路由收紧后进入这里的信号都已显式匹配绑定，
                // 这里的 bound 回退只作防御——注意不能让期望值留空，否则 ReflexInbox
                // 的期望值为空会变成「接受所有上下文」，破坏会话隔离。
                let project_id = non_empty_or_binding(
                    signal.payload.get("project_id").and_then(|v| v.as_str()),
                    binding.as_ref().map(|b| b.project_id.as_str()),
                );
                let task_id = non_empty_or_binding(
                    signal.payload.get("task_id").and_then(|v| v.as_str()),
                    binding.as_ref().map(|b| b.task_id.as_str()),
                );
                if !message_id.trim().is_empty() {
                    let item = GuidanceItem::from_message(message_id, project_id, task_id);
                    let spawned = self.shared.enqueue_guidance(&hook_ctx, &agent_id, item);
                    event.payload["brain"] = serde_json::json!({
                        "mode": "inbox",
                        "worker": if spawned { "started" } else { "appended" },
                    });
                } else {
                    event.payload["brain"] = serde_json::json!("empty_guidance");
                }
                cx.emit_action(OrganismAction::ReflexOutput { event })?;
            } else {
                game_signals.push(signal);
            }
        }

        if game_signals.is_empty() {
            return Ok(());
        }
        // 事件取代表帧（最新一帧）做时间线展示，另带批量跨度；
        // 决策本身看整批 signals，不会被这里截断。
        let newest = game_signals.last().expect("non-empty batch");
        let mut event = ReflexOutputEvent::observed(&agent_id, newest);
        event.payload["route"] = serde_json::json!(ReflexRoute::Ruleset.as_str());
        event.payload["batch_size"] = serde_json::json!(game_signals.len());
        event.payload["batch_at_ms"] = serde_json::json!({
            "from": game_signals.first().map(|signal| signal.at_ms),
            "to": newest.at_ms,
        });
        // 普通直返且未命中抽样时不下发，避免高频刺激灌满 SSE。
        let mut emit_frame = true;

        // 游戏实时刺激：先确认脚本编译快照就绪，再同步等策略脑对整批裁决。
        let artifact = self.shared.artifact(&agent_id);
        match artifact {
            Some(a) if a.has_compiled_snapshot() => {
                event.payload["load_state"] = serde_json::json!("ready");
                event.payload["game_id"] = serde_json::json!(a.game_id);
                event.payload["skills"] = serde_json::json!(a.skills);
                let run_id = self.state.current_run_id();
                let trace = self.state.trace_context(self.state.sample_clock.tick());
                event.payload["trace_run_id"] = serde_json::json!(run_id);
                event.payload["trace_round"] = serde_json::json!(trace.round);
                let decision = match self.shared.decision_hook() {
                    Some(hook) => {
                        let decision_ctx = system_ctx_for_agent(&agent_id, binding.as_ref());
                        hook.decide(&decision_ctx, &agent_id, &a, &game_signals, &trace)
                            .await
                    }
                    None => None,
                };
                // 拉取节奏由脚本在 `decide` 里用 `poll_interval_ms` 直接改会话内存，
                // 不在这里改、也不在返回值里携带；这里只负责动作结果与帧记录。
                match decision {
                    Some(decision) => {
                        if decision.needs_brain {
                            // 非游戏内流程操作 / 策略失效：转大脑指导链路，
                            // 由大脑主动调工具或改脚本。判重键用「场景 + 本批动作组」。
                            let action_fp = decision.execution_keys().join(",");
                            self.dispatch_brain_intervene(
                                &a, newest, &decision, &action_fp, &mut event,
                            );
                        } else {
                            match classify_frame(trace.sample_due, &decision) {
                                Some(kind) => {
                                    event.output_kind = kind.as_str().to_string();
                                    event.action_key = Some(decision.action_key.clone());
                                    event.payload["frame_kind"] = serde_json::json!(kind.as_str());
                                    event.payload["action_key"] =
                                        serde_json::json!(decision.action_key);
                                    event.payload["decision"] = serde_json::json!({
                                        "source": decision.source.as_str(),
                                        "actions": decision.action_keys,
                                        "needs_reflection": decision.needs_reflection,
                                    });
                                    if kind == ReflexFrameKind::Change {
                                        event.payload["change"] = serde_json::json!({
                                            "reason": decision.change.reason(),
                                            "kind_changed": decision.change.kind_changed,
                                            "action_changed": decision.change.action_changed,
                                        });
                                    }
                                }
                                None => {
                                    // 普通帧不推 SSE：关键帧由脚本用
                                    // `needs_reflection` 自己标，框架只做统计。
                                    emit_frame = false;
                                }
                            }
                        }
                    }
                    None => {
                        // 决策不可用：判定帧照推，但按 decision 型标记。
                        event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
                        event.payload["frame_kind"] =
                            serde_json::json!(ReflexFrameKind::Decision.as_str());
                        event.payload["action_key"] = serde_json::json!(null);
                        event.payload["decision"] = serde_json::json!("unavailable");
                    }
                }
            }
            _ => {
                event.payload["load_state"] = serde_json::json!("not_loaded");
                event.payload["hint"] = serde_json::json!("策略脚本尚未就绪，等待大脑写入产物");
            }
        }
        if emit_frame {
            cx.emit_action(OrganismAction::ReflexOutput { event })?;
        }
        Ok(())
    }

    /// 大脑自动唤醒的唯一闸：小脑判非游戏内操作 / 策略卡住都从这里入队。
    ///
    /// 机械判重（零 LLM）：按 **(产物 build, 场景指纹|上次真实动作指纹)** 查本会话
    /// 「已反馈大脑」集合。同版本同情况已反馈 ⇒ 不再唤醒，降级 Wait 兜底帧；
    /// 未命中 ⇒ 记录本次并入队。build 是四份产物的内容摘要，编译发布成功才变，
    /// 所以新策略会自动清空旧记录、重新接受判定。
    ///
    /// 用户在对话里直接给大脑的消息、退出复盘等不走本闸（它们本来就是不同消息）。
    /// 拦下时仍按 Decision 帧留痕，便于复盘看到这次判定确实发生过。
    fn dispatch_brain_intervene(
        &self,
        artifact: &ReflexArtifact,
        signal: &SensorSignal,
        decision: &ReflexDecision,
        action_fp: &str,
        event: &mut ReflexOutputEvent,
    ) {
        let agent_id = self.state.agent_id.as_str();
        let binding = self.shared.binding(agent_id);
        let binding_ref = binding.as_ref();
        let round = self.state.strategy_round.load(Ordering::Relaxed);
        // 脚本给出场景 / 现场说明时直接使用，不再按协议投影猜字段；
        // 只有旧产物（无脚本）才回退到投影与场景指纹。
        let brain_hint = decision
            .brain_hint
            .as_deref()
            .map(str::trim)
            .filter(|hint| !hint.is_empty());
        let projected = if brain_hint.is_some() {
            None
        } else {
            Some(project_state(&signal.payload, artifact.protocol.as_ref()))
        };
        let scene_fp = decision
            .brain_scene
            .as_deref()
            .map(str::trim)
            .filter(|scene| !scene.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| scene_fingerprint_with(signal, projected.as_ref()));
        let key = BrainReportState::fingerprint(&scene_fp, action_fp);
        let duplicated = {
            let mut report = self
                .state
                .brain_report
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            report.sync_build(&artifact.build);
            report.contains(&key)
        };
        if duplicated {
            // 被拦：降级为 Wait 兜底。清掉 needs_brain 标记，前端不再挂「等待大脑」；
            // 本帧按普通决策帧下发 game_action_wait（本能操作原地等待，不空转催大脑）。
            event.payload["brain"] = serde_json::json!({
                "mode": "intervene",
                "dispatched": false,
                "reason": "already_reported",
                "fallback": "wait",
                "round": round,
                "build": artifact.build,
                "key": key,
            });
            event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
            event.payload["frame_kind"] = serde_json::json!(ReflexFrameKind::Decision.as_str());
            event.payload["needs_brain"] = serde_json::json!(false);
            event.payload["action_key"] = serde_json::json!(GameAction::Wait.action_key());
            event.action_key = Some(GameAction::Wait.action_key().to_string());
            return;
        }
        // 放行后先构造正文，再记录「已反馈」——不把半成品记进判重集合。
        // 留痕：按判定帧推 SSE，标记 needs_brain，前端据此显示「等待大脑操作」。
        event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
        event.payload["frame_kind"] = serde_json::json!(ReflexFrameKind::Decision.as_str());
        event.payload["needs_brain"] = serde_json::json!(true);
        event.payload["brain_reason"] = serde_json::json!(decision.brain_reason);
        event.payload["action_key"] = serde_json::json!(decision.action_key);

        let project_id = binding_ref.map(|b| b.project_id.as_str()).unwrap_or("");
        let task_id = binding_ref.map(|b| b.task_id.as_str()).unwrap_or("");
        // 给大脑的现场：脚本已解析好就直接用它的说明；旧产物才按协议投影兜底。
        let situation = match brain_hint {
            Some(hint) => hint.to_string(),
            None => {
                let projected = projected
                    .unwrap_or_else(|| project_state(&signal.payload, artifact.protocol.as_ref()));
                if projected.declared {
                    if projected.is_empty() {
                        let payload =
                            crate::pkg::reflex::signal::sanitized_payload_text(&signal.payload);
                        format!(
                            "协议重点字段：本次未命中任何声明字段（检查 state.fields / root_pointer）。原始载荷备查：{}",
                            crate::pkg::tokens::truncate_to_tokens(&payload, 512, "…")
                        )
                    } else {
                        format!(
                            "协议重点字段（按游戏协议声明）：\n{}",
                            projected.render_within(512)
                        )
                    }
                } else {
                    let payload =
                        crate::pkg::reflex::signal::sanitized_payload_text(&signal.payload);
                    format!(
                        "原始刺激载荷：{}",
                        crate::pkg::tokens::truncate_to_tokens(&payload, 512, "…")
                    )
                }
            }
        };
        let lead = brain_intervene_lead(
            decision.brain_reason,
            decision.brain_scene.as_deref(),
            decision.brain_cerebellum_n,
        );
        let content = format!(
            "{lead}game_id={} game_name={}\n\
             当前刺激：{}/{}\n{}\n\
             大脑介入理由：{:?} 脚本置信度：{:?} 本帧兜底动作：{}",
            artifact.game_id,
            artifact.game_name,
            signal.source,
            signal.kind,
            situation,
            decision.brain_reason,
            decision.confidence,
            decision.execution_keys().join(","),
        );
        // 先确认大脑 hook 存在：没有 hook 时消息只会滞留队列，不能把“已反馈”
        // 记进判重表，否则这个场景会被永久拦住、再也唤不醒大脑。
        let hook_ctx = system_ctx_for_agent(agent_id, binding_ref);
        let Some(_hook) = self.shared.brain_hook() else {
            event.payload["brain"] = serde_json::json!({
                "mode": "intervene",
                "dispatched": false,
                "reason": "brain_hook_missing",
                "fallback": "wait",
            });
            // 没有 hook 就没人会执行这次介入：降级 Wait，避免前端一直挂“等待大脑”。
            event.output_kind = ReflexFrameKind::Decision.as_str().to_string();
            event.payload["frame_kind"] = serde_json::json!(ReflexFrameKind::Decision.as_str());
            event.payload["needs_brain"] = serde_json::json!(false);
            event.payload["action_key"] = serde_json::json!(GameAction::Wait.action_key());
            event.action_key = Some(GameAction::Wait.action_key().to_string());
            return;
        };
        let summary = BrainReportState::summary(&content);
        let spawned = self.shared.enqueue_guidance(
            &hook_ctx,
            agent_id,
            GuidanceItem::inline(content, project_id, task_id)
                // 画面是小脑判定介入的依据：原样带给大脑，避免只凭文字二次猜。
                .with_images(signal.images())
                // 思考失败时按这个键精确回滚，不误清其他场景。
                .with_report_key(key.clone()),
        );
        // 入队成功后才记录“已反馈”：同时清掉该场景的重复计数——新策略要重新
        // 累计，不能一发布就带着旧计数再升级。
        self.state.decision_history.clear_scene(&scene_fp);
        {
            let mut report = self
                .state
                .brain_report
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            report.record(
                &artifact.build,
                BrainReportEntry {
                    key,
                    reason: format!("{:?}", decision.brain_reason),
                    summary,
                    failed_at_ms: None,
                    attempts: 0,
                },
            );
        }
        event.payload["brain"] = serde_json::json!({
            "mode": "intervene",
            "dispatched": true,
            "worker": if spawned { "started" } else { "appended" },
        });
    }
}

/// 等一条收件箱信号；取消优先于入队信号
async fn recv(
    cx: &RunContext<OrganismSignal, OrganismAction>,
    cancel: &CancelToken,
) -> Option<OrganismSignal> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        signal = cx.inbox().recv() => signal,
    }
}

#[cfg(test)]
#[path = "processor_tests.rs"]
mod tests;
