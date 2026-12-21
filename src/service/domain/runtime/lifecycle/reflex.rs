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
use crate::models::message::{Message, MessagePo};
use crate::models::prompt_builder::ReflexPromptScene;
use crate::models::reflex_artifact::{ReflexArtifact, ReflexArtifactScope};
use crate::models::skill::{Skill, SkillPo};
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::reflex::{REFLEX_GUIDANCE_BUSY_ID, REFLEX_REVIEW_BUSY_ID};
use crate::service::domain::runtime::RuntimeAwakening;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::awakening::{
    build_scene_tool_descriptors, init_think_runtime_in,
};
use crate::service::domain::runtime::busy_guard::BusyGuard;
use crate::service::domain::runtime::lifecycle::{AgentLifecycle, LifecycleSpec, LifecycleTurn};
use crate::service::domain::runtime::reflex_graph::{self, ReflexDeps, ReflexPromptSeed};
use crate::service::domain::runtime::reflex_inbox::ReflexInbox;
use crate::service::domain::runtime::types::config_resolve;
use crate::service::domain::runtime::types::{ThinkingOptions, WakeUsage};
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
    /// prepare 装配好的外层图依赖（含初始消息 / 工具 / 运行时 / prompt 素材）
    graph_deps: Option<Arc<ReflexDeps>>,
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
            graph_deps: None,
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
            context_compaction: true,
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

        // 5. 公共 base 素材：人设 + 技能 + 历史/项目/任务/词表/当前消息。
        //    ⚠️ 只在这里取一次 `skills()` 并缓存素材：溢出压缩回环要用同一份素材
        //    + 压缩摘要重建 prompt，重复取数既浪费预算也会让召回结果漂移。
        let skills: Vec<SkillPo> = turn
            .agent()?
            .skills()
            .iter()
            .map(|s| s.po.clone())
            .collect();
        let seed = ReflexPromptSeed {
            pack,
            artifact_index,
            skill_index,
            skills,
        };

        // 6. 场景工具集：FS 写锚点 + 产物注册 + 项目任务上下文 + 神经工具
        let tool_descriptors = build_scene_tool_descriptors(turn.agent()?, ThinkingScene::Reflex);

        // 7. 反射通路独立的 think_runtime（挂到反射槽，不污染常规通路的槽；
        //    退出脚本由 run_think_loop 装载）
        let think_runtime =
            init_think_runtime_in(turn.agent()?, &turn.run_id, AgentRuntimeMode::Reflex);

        // 8. 装配外层图依赖（owned，节点是 `'static`）。Initial messages 由 deps
        //    的共享 builder 渲染；溢出回环时同一 deps 用压缩摘要重建 prompt。
        let max_rounds = config_resolve::max_thinking_rounds(turn.agent()?);
        let runtime = reflex_graph::new_runtime(Vec::new(), WakeUsage::shared());
        let deps = Arc::new(ReflexDeps {
            domain: Arc::clone(&self.domain),
            ctx: turn.ctx.clone(),
            agent: Arc::new(turn.agent()?.clone()),
            message: turn.message()?.clone(),
            options: turn.options.clone(),
            run_id: turn.run_id.clone(),
            tool_descriptors,
            think_runtime,
            brain_dal: self.domain.brain_dal_handle(),
            inbox: self.inbox.clone(),
            max_rounds,
            scene: self.scene,
            guidance: self.guidance.clone(),
            project_id: self.project_id.clone(),
            task_id: self.task_id.clone(),
            images: self.images.clone(),
            seed,
            runtime: Arc::clone(&runtime),
        });
        // 历史帧不再自动拼进大脑上下文：脚本用 `needs_reflection` 自己标关键帧，
        // 框架只按标注计数，上下文由脚本按需写进 `ask`。
        let initial_messages = deps.assemble_messages(None).await?;
        {
            let mut state = reflex_graph::lock_state(&runtime)?;
            state.messages = initial_messages;
        }
        self.graph_deps = Some(deps);
        Ok(())
    }

    /// 收尾：显式释放反射通路 Busy
    ///
    /// `scene_busy.take()` drop 会清反射槽 `think_runtime` 并置 Idle（焦点已回常规时
    /// 顺手解锁锁定 task/project）。思考运行时句柄本身随 `ReflexDeps` 在外层图
    /// 结束时释放，生命周期不再单独持有。成功 / 失败 / prepare 半途返回都由
    /// TurnRunner 恰好调一次；panic 由字段 Drop 兜底。
    async fn finish(&mut self, _turn: &LifecycleTurn, _failure: Option<&Error>) -> Result<()> {
        self.scene_busy.take();
        Ok(())
    }

    /// 执行：驱动反射外层图（与 awaken / think_round 同一台引擎）
    ///
    /// 原先这里是手写循环（装配 → 思考 → 溢出压缩回环 → Final 归档）。现在编排
    /// 逻辑收敛进 `reflex_graph` 蓝图与节点；生命周期只负责跑图、取回 Final 正文
    /// 与最终结论。BusyGuard / 双通路状态机仍在 prepare / finish 图外持有。
    async fn execute(&mut self, _turn: &mut LifecycleTurn) -> Result<()> {
        let deps = self
            .graph_deps
            .as_ref()
            .ok_or_else(|| err!(Internal, "reflex lifecycle: graph deps 未准备"))?;
        let (final_content, outcome) = reflex_graph::run(Arc::clone(deps)).await?;
        self.final_content = final_content;
        outcome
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
