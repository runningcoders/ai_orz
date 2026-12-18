//! 反射旁路生命周期：把 Reflex 场景的一次唤醒收进协议实现
//!
//! 与 `StandardLifecycle` 平级：同样由 [`TurnRunner`](super::TurnRunner) 驱动
//! `prepare → execute → finish`，只是准备阶段换成了「产物索引 + 技能索引 +
//! 同上下文消息与记忆」的旁路装配，执行阶段跑一次 Reflex 思考循环。
//!
//! 产物由 Agent 经 FS 工具写在工作区（暂存），注册索引即触发框架编译发布到任务产物；
//! 运行时加载以任务产物为权威源。真正的能力来自共享思考底座（`fill_prompt_base` /
//! `build_scene_tool_descriptors` / `init_think_runtime` / `run_think_loop`），
//! 一处实现、多处复用。

use async_trait::async_trait;
use std::sync::Arc;

use crate::models::agent::Agent;
use crate::models::cortex_types::{ChatMessage, ToolDescriptor};
use crate::models::message::{Message, MessagePo};
use crate::models::prompt_builder::{ReflexPromptInput, ReflexPromptScene};
use crate::models::reflex_artifact::{
    REFLEX_ARTIFACT_FS_PATH, REFLEX_ARTIFACT_SOURCE_PATH, ReflexArtifact, ReflexArtifactScope,
};
use crate::models::skill::{Skill, SkillPo};
use crate::pkg::agent_runtime_state::{AgentRuntimeStateManager, AgentThinkRuntime};
use crate::pkg::reflex::{REFLEX_GUIDANCE_BUSY_ID, REFLEX_REVIEW_BUSY_ID};
use crate::service::domain::runtime::RuntimeAwakening;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::awakening::{
    PromptBaseInput, build_scene_tool_descriptors, fill_prompt_base, init_think_runtime_in,
};
use crate::service::domain::runtime::busy_guard::BusyGuard;
use crate::service::domain::runtime::lifecycle::{AgentLifecycle, LifecycleSpec, LifecycleTurn};
use crate::service::domain::runtime::reflex_inbox::ReflexInbox;
use crate::service::domain::runtime::types::{ThinkLoopParams, ThinkLoopResult, ThinkingOptions};
use common::enums::AgentRuntimeMode;
use common::enums::{MessageRole, MessageType, ThinkingScene};
use common::error::{Error, Result, err};

// 内部旁路思考占用 Busy 时的占位消息 ID 详见 `crate::pkg::reflex`（`REFLEX_REVIEW_BUSY_ID` /
// `REFLEX_GUIDANCE_BUSY_ID`）：外部指导走真实触发消息 ID（撤回可按消息反查到 Agent），
// 只有无来源的内部复盘才用占位值。

/// 反射通路抢占等待上限：抢不到（全局静默沉淀中 / 本通路已有在飞 run）时等待释放，
/// 超时则中止本次思考（绝不无 guard 地并发跑同一通路）。
const REFLEX_LANE_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
const REFLEX_LANE_WAIT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// Reflex 场景一次唤醒的生命周期实现
pub(crate) struct ReflexLifecycle {
    domain: Arc<RuntimeDomainImpl>,
    agent_id: String,
    guidance: String,
    project_id: String,
    task_id: String,
    inbox: Option<ReflexInbox>,
    scene: ReflexPromptScene,
    /// 当帧视觉输入（游戏画面等），注入当前消息的多模态 part。
    images: Vec<crate::models::cortex_types::ImagePart>,
    /// 外部指导的真实触发消息 ID：登记 Busy 时写入 `current_message_id`，
    /// 撤回该消息可反查到正在思考的 Agent；内部复盘为 None。
    busy_message_id: Option<String>,
    /// 本次旁路大脑思考占用 Busy（drop 时释放）
    scene_busy: Option<BusyGuard>,
    /// prepare 阶段装配好的初始消息 / 工具 / 运行时 / 策略
    initial_messages: Vec<ChatMessage>,
    tool_descriptors: Vec<ToolDescriptor>,
    think_runtime: Option<Arc<AgentThinkRuntime>>,
    /// execute 产出的 Final 正文：由调用方取走回写触发者，生命周期不负责投递。
    final_content: Option<String>,
}

impl ReflexLifecycle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        domain: Arc<RuntimeDomainImpl>,
        agent_id: String,
        guidance: String,
        project_id: String,
        task_id: String,
        inbox: Option<ReflexInbox>,
        scene: ReflexPromptScene,
        images: Vec<crate::models::cortex_types::ImagePart>,
        busy_message_id: Option<String>,
    ) -> Self {
        Self {
            domain,
            agent_id,
            guidance,
            project_id,
            task_id,
            inbox,
            scene,
            images,
            busy_message_id,
            scene_busy: None,
            initial_messages: Vec::new(),
            tool_descriptors: Vec::new(),
            think_runtime: None,
            final_content: None,
        }
    }

    /// 取走 Final 正文（只取一次）：由调用方 bridge 回写触发者。
    pub(crate) fn take_final_content(&mut self) -> Option<String> {
        self.final_content.take()
    }
}

#[async_trait]
impl AgentLifecycle for ReflexLifecycle {
    fn spec(&self) -> LifecycleSpec {
        LifecycleSpec {
            name: "reflex",
            scene: ThinkingScene::Reflex,
            streaming_inbox: self.inbox.is_some(),
            context_compaction: false,
            artifact_emission: true,
        }
    }

    async fn prepare(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        // ⚠️ 反射通路独立运行态上下文（`ReflexRuntime`）：本 run 只抢**反射通路**的槽，
        // 不碰常规通路（常规 run 可以同时在跑，各槽各的 think_runtime/state）。
        // 反射通路内单飞（idle 才抢得到）；全局 Resting（沉淀）期间抢不到。
        // 复盘同样占用反射通路的 Busy（与指导 run 互斥，但都不影响常规通路）。
        // 循环退出（含 ? 提前返回 / panic）时 guard drop → 清**反射通路** think_runtime 并置 Idle。
        // 抢不到时：状态由原持有者收尾，思考仍照常跑（不打断），只是不挂 guard。
        let busy_message_id = self.busy_message_id.clone().unwrap_or_else(|| {
            match self.scene {
                ReflexPromptScene::Review => REFLEX_REVIEW_BUSY_ID,
                ReflexPromptScene::Guidance => REFLEX_GUIDANCE_BUSY_ID,
            }
            .to_string()
        });
        // ⚠️ 反射通路独立运行态上下文（`ReflexRuntime`）：本 run 只抢**反射通路**的槽，
        // 不碰常规通路（常规 run 可以同时在跑，各槽各的 think_runtime/state）。
        // 道内串行：抢不到（全局 Resting 沉淀中 / 本通路已有在飞 run）时等待释放，超时
        // 则中止本次思考 —— **绝不无 guard 继续跑**（否则并发覆盖同一槽的 think_runtime，
        // 且 Resting 窗口里会留下无人清理的 think_runtime 残留）。
        // 抢到后立刻挂 BusyGuard：此后任何 `?` 提前返回 / panic 都由 `finish` / Drop 兜底：
        // 清**反射通路** think_runtime 并置 Idle（焦点已回常规时顺带解锁锁定上下文）。
        let mgr = AgentRuntimeStateManager::global();
        let deadline = tokio::time::Instant::now() + REFLEX_LANE_WAIT_TIMEOUT;
        loop {
            if mgr.try_set_busy_in(
                &self.agent_id,
                AgentRuntimeMode::Reflex,
                &busy_message_id,
                Some(&self.task_id),
                Some(&self.project_id),
            ) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(err!(
                    Conflict,
                    "反射通路不可用（全局静默或本通路已有 run 在跑），跳过本次思考"
                ));
            }
            tokio::time::sleep(REFLEX_LANE_WAIT_INTERVAL).await;
        }
        self.scene_busy = Some(BusyGuard::for_lane(
            self.agent_id.clone(),
            AgentRuntimeMode::Reflex,
        ));

        // 1. Agent 由上层经 HR domain 装配（tools + skills）后随 turn 传入。
        //    ⚠️ 绝不退回 `RuntimeDomainImpl.agent_dal`：DAL 的 `get_agent` 忽略
        //    `with_tools/with_skills`，会静默产出 0 工具的 Agent，模型只能把工具调用
        //    写成纯文本（生产实测 Reflex tool_count=0）。场景白名单放通 FS / 产物 /
        //    项目任务 / 神经工具，由 `build_scene_tool_descriptors` 统一收敛。
        let mut agent = turn.agent.take().ok_or_else(|| {
            err!(
                Internal,
                "reflex brain: agent 未由上层装配（必须通过 HR domain）"
            )
        })?;

        // 2. 装配 Brain（内部解析 ModelProvider），并把补充后的 ctx 写回通用上下文
        turn.ctx = self
            .domain
            .wake_agent_brain(turn.ctx.clone(), &mut agent)
            .await?;
        turn.set_agent(agent);

        // 3. 反射专属上下文：编译产物**索引**（build 号 + game/skills + 产物路径
        //    + 平台侧操作集合，不含正文/规则树）+ 已装技能 name/id 索引 + 同上下文
        //    消息与记忆。
        //    产物正文按需 fs_read，给大脑的只有地址，认知靠 ontology 工具自查。
        let artifact =
            load_artifact_snapshot(&turn.ctx, &self.agent_id, &self.project_id, &self.task_id)
                .await;
        let artifact_index = artifact
            .as_ref()
            .map(|a| a.render_index())
            .unwrap_or_default();
        // 与快通道同一选技能口径：产物声明了 skills 就只列这些技能；首次配置才用
        // Agent 全量。只给 name/id（复盘写回用），不拼技能正文与规则集全文。
        // 借用 turn.agent 的选择结果先渲染成自有字符串，避免与后续 turn 可变借用冲突。
        let (skill_names, skill_index) = {
            let selected = selected_reflex_skills(turn.agent()?, artifact.as_ref());
            let names: Vec<String> = selected.iter().map(|s| s.name().to_string()).collect();
            let index = reflex_skill_index(&selected);
            (names, index)
        };
        let keywords = crate::service::domain::runtime::reflex_context_pack::collect_keywords(
            artifact
                .as_ref()
                .map(|a| a.game_name.as_str())
                .unwrap_or_default(),
            &skill_names,
            &self.guidance,
        );
        let pack = self
            .domain
            .collect_reflex_context_pack(
                &turn.ctx,
                &self.agent_id,
                &self.project_id,
                &self.task_id,
                &keywords,
            )
            .await;

        // 4. 项目 / 任务实体：让 base 渲染真实【项目上下文】【任务上下文】，
        //    不再只有两个 id 字符串。失败只降级为不带实体，不影响思考链路。
        let project = crate::service::dal::project::dal()
            .find_by_id(turn.ctx.clone(), &self.project_id)
            .await
            .ok()
            .flatten();
        let task = crate::service::dal::task::dal()
            .find_by_id(turn.ctx.clone(), &self.task_id)
            .await
            .ok()
            .flatten();
        turn.options = ThinkingOptions {
            scene: ThinkingScene::Reflex,
            project,
            task,
            ..Default::default()
        };
        // 构造仅用于 Prompt 公共区块渲染的最小指导消息，放进通用上下文
        turn.set_message(reflex_guidance_message(&self.agent_id, &self.guidance));

        // 5. 公共 base：人设 + 技能 + 历史/项目/任务/词表/当前消息。
        //    ⚠️ 只在这里调一次 `skills()`：fill_prompt_base 内部也会注入，
        //    重复调用会让技能索引摘要出现两遍。
        let mut builder = self.domain.prompt_builder(turn.agent()?);
        let skills: Vec<SkillPo> = turn
            .agent()?
            .skills()
            .iter()
            .map(|s| s.po.clone())
            .collect();
        // 与正常唤醒共用【前序消息】/【相关记忆（摘要）】区块及其引导词：
        // 本场景只负责取数口径（消息按 to_id+项目/任务隔离、记忆按游戏/技能关键词召回），
        // 渲染与「窗口外怎么查」的文案全部交给共享 builder，避免两套口径漂移。
        let prior = crate::service::domain::runtime::awakening::PriorMessages {
            scope: crate::models::prompt_builder::PriorMessageScope::Conversation,
            items: pack.recent_messages.clone(),
            oldest_ts_ms: pack.recent_oldest_ts_ms,
        };
        fill_prompt_base(
            builder.as_mut(),
            PromptBaseInput {
                ctx: &turn.ctx,
                agent: turn.agent()?,
                message: turn.message()?,
                options: &turn.options,
                trace_id: "reflex-guidance",
                memory_recall: &pack.short_term_summaries,
                prior_messages: &prior,
                skills: &skills,
                compacted: None,
                past_memories: &[],
                resource_lines: &[],
                vision_parts: &self.images,
            },
        )
        .await;

        // 历史帧不再自动拼进大脑上下文：脚本用 `needs_reflection` 自己标关键帧，
        // 框架只按标注计数，上下文由脚本按需写进 `ask`。
        let context_lines = pack.render_lines();
        let initial_messages = builder.build_reflex_initial_messages(ReflexPromptInput {
            scene: self.scene,
            guidance: &self.guidance,
            fs_path: REFLEX_ARTIFACT_FS_PATH,
            source_path: REFLEX_ARTIFACT_SOURCE_PATH,
            project_id: &self.project_id,
            task_id: &self.task_id,
            artifact_index: &artifact_index,
            skill_index: &skill_index,
            context_lines: &context_lines,
        });

        // 6. 场景工具集：FS 写锚点 + 产物注册 + 项目任务上下文 + 神经工具
        let tool_descriptors = build_scene_tool_descriptors(turn.agent()?, ThinkingScene::Reflex);

        // 7. 反射通路独立的 think_runtime（挂到反射槽，不污染常规通路的槽；
        //    退出脚本由 run_think_loop 装载）
        let think_runtime =
            init_think_runtime_in(turn.agent()?, &turn.run_id, AgentRuntimeMode::Reflex);

        self.initial_messages = initial_messages;
        self.tool_descriptors = tool_descriptors;
        self.think_runtime = Some(think_runtime);
        Ok(())
    }

    /// 收尾：显式释放反射通路 Busy 与思考运行时句柄
    ///
    /// `scene_busy.take()` drop 会清反射槽 `think_runtime` 并置 Idle（焦点已回常规时
    /// 顺手解锁锁定 task/project）。成功 / 失败 / prepare 半途返回都由 TurnRunner 恰好
    /// 调一次；panic 由字段 Drop 兜底。
    async fn finish(&mut self, _turn: &LifecycleTurn, _failure: Option<&Error>) -> Result<()> {
        self.scene_busy.take();
        self.think_runtime.take();
        Ok(())
    }

    async fn execute(&mut self, turn: &mut LifecycleTurn) -> Result<()> {
        let think_runtime = self
            .think_runtime
            .as_ref()
            .ok_or_else(|| err!(Internal, "reflex lifecycle: think_runtime 未准备"))?;
        let initial_messages = std::mem::take(&mut self.initial_messages);

        // 轮次 / 超时沿用 ThinkLoopParams::new 的 Agent 配置解析
        // （config_resolve::max_thinking_rounds / think_timeout_secs）：
        // 反思可能是战术战略总结、写脚本辅助，不在这里另设上限。
        let mut params = ThinkLoopParams::new(
            turn.ctx.clone(),
            turn.agent()?,
            ThinkingScene::Reflex,
            &turn.run_id,
            initial_messages,
            &self.tool_descriptors,
        )
        .with_brain_dal(self.domain.brain_dal_handle())
        .with_monitoring(think_runtime);
        // 增量收件箱：思考期间落库的新指导由 run_think 每轮 LLM 前按游标查库注入，
        // 感知实时消息而不重起一次独立思考（信号只做唤醒，正文在 messages 表）。
        if let Some(inbox) = &self.inbox {
            params = params.with_reflex_inbox(inbox);
        }
        // Final 是给用户看的报告（复盘报告 / 本次改动说明），同时是**给触发者的
        // 答复正文**：由 `publish_think_output` 事件展示，并由调用方 bridge 按来源
        // 回写一条消息（等价于常规 Consumer 的 Final 处理）。产物落地全靠思考循环
        // 里的工具调用完成：`fs_write` 写四份正文 + 索引、`register_artifact_from_path`
        // 注册。⚠️ 框架不从 Final 解析 JSON、不做任何兜底写入——避免替 Agent 包揽
        // 输出后的事；回写只发原文，不改写一个字。
        match self.domain.run_think_loop(params).await? {
            ThinkLoopResult::Final { content, .. } => {
                self.final_content = Some(content);
                Ok(())
            }
            _ => Err(err!(Internal, "reflex brain 未产出 Final")),
        }
    }
}

/// 读取已有 Reflex 产物：任务产物是权威源，新任务尚未发布时回退工作区暂存。
///
/// 让旁路大脑看到当前生效的 game_id / skills / build 号，避免把上一次的结论全忘掉。
/// build 是 `serde(skip)` 的内存态，由加载器按四份正文现算；正文不进任何 Prompt
/// 结构（`render_index` 只输出编号 + 路径）。加载失败视为首次配置。
async fn load_artifact_snapshot(
    ctx: &crate::pkg::RequestContext,
    agent_id: &str,
    project_id: &str,
    task_id: &str,
) -> Option<ReflexArtifact> {
    let scope = ReflexArtifactScope {
        project_id: project_id.to_string(),
        task_id: task_id.to_string(),
    };
    crate::service::domain::runtime::reflex_brain::load_from_task(ctx, agent_id, &scope)
        .await
        .ok()
}

/// 本次参与快判的技能：产物声明优先，未声明时（首次配置）用 Agent 已安装技能。
///
/// 与 `reflex_decision.rs` 按 `artifact.skills` 选技能的口径一致：大脑看到的技能索引
/// 就是快通道会加载规则集的那批技能，不会把无关技能塞进反思上下文。
fn selected_reflex_skills<'a>(
    agent: &'a Agent,
    artifact: Option<&ReflexArtifact>,
) -> Vec<&'a Skill> {
    let declared = artifact.filter(|a| !a.skills.is_empty());
    agent
        .skills()
        .iter()
        .filter(|skill| {
            declared.is_none_or(|a| a.skills.iter().any(|name| name.as_str() == skill.name()))
        })
        .collect()
}

/// 已装 Reflex 技能的 name / id 索引（复盘写回 `update_skill_file_content` 用）。
///
/// ⚠️ 只给 name + id，**不拼技能正文 / 规则集全文**：技能正文属主干源码，编译产物
/// 才是运行时权威；大脑想看正文自行 `fs_read` 对应技能文件，不想看就不烧 token。
fn reflex_skill_index(skills: &[&Skill]) -> String {
    let mut out = String::new();
    for skill in skills {
        out.push_str(&format!("- {}（id: {}）\n", skill.name(), skill.po.id));
    }
    out
}

/// 构造仅用于 Prompt 公共区块渲染的最小指导消息。
fn reflex_guidance_message(agent_id: &str, guidance: &str) -> Message {
    let po = MessagePo {
        id: format!("reflex-guidance-{}", agent_id),
        to_id: agent_id.to_string(),
        from_role: MessageRole::User,
        to_role: MessageRole::Agent,
        message_type: MessageType::Text,
        content: guidance.to_string(),
        ..Default::default()
    };
    Message::from_po(po)
}
