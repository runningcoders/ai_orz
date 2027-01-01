//! 反射旁路大脑：一次 `ThinkingScene::Reflex` 场景的唤醒
//!
//! 与 `awakening` / `legacy_settle` / `intent_analyze` 平级的一组 domain 实现。
//! 本文件只保留入口与输入值对象；真正的场景编排已收敛到
//! [`lifecycle::reflex::ReflexLifecycle`](super::lifecycle::reflex::ReflexLifecycle)，
//! 由 [`TurnRunner`](super::lifecycle::TurnRunner) 统一驱动
//! `prepare → execute → finish`，与常规唤醒共用同一套生命周期协议。
//!
//! ⚠️ 产物是**编译产物**（索引 + 四份文件）：索引给 game_id / skills 与 build 号，
//! 四份文件是 manual.md（战术理念）/ game_manual.md（操作全集）/ script.rhai（唯一决策入口）/
//! protocol.json（框架编译的输入协议快照）。
//! 产物正文**不进 Prompt**——只注入编号 + 相对路径，大脑需要时自己 `fs_read`；改产物
//! 即 `fs_write` 覆盖（贴补丁），写完下一帧快通道直接加载。快判侧由 `reflex_decision.rs`
//! 只读产物内联脚本，不回退规则集或技能表。一个 Agent 同一时刻只服务一款游戏。
//!
//! ⚠️ 思考过程中大脑可用 ontology 工具读图谱 / 读本体提升认知、校验动作合法性；
//! 退出复盘时写回技能（self_evolution）与知识图谱（ontology 写工具）。
//!
//! ⚠️ 流式追加：连发的多条指导不各起一个思考，而是进同一 `GuidanceStream` 锚点，
//! 由单 worker 跑一次思考图、每轮 LLM 前 drain 注入（见 `run_think`）；不查 messages
//! 表——信号已经过 reflex session 规划。宿主 `enqueue_guidance` 负责单飞与接力，
//! 退出状态不打断已启动的思考，复盘消息也走同一锚点。
//!
//! 入口：`ReflexBridgeImpl::handle_guidance` → `run_reflex_guidance_impl`。

use std::sync::Arc;
use std::time::Duration;

use crate::models::agent::Agent;
use crate::models::message::{Message, MessagePo};
use crate::models::prompt_builder::ReflexPromptScene;
use crate::models::reflex_artifact::{ReflexArtifact, ReflexArtifactScope};
use crate::models::skill::{Skill, SkillPo};
use crate::models::tool::Tool;
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::reflex::{REFLEX_GUIDANCE_BUSY_ID, REFLEX_REVIEW_BUSY_ID};
use crate::service::domain::runtime::RuntimeAwakening;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::awakening::build_scene_tool_descriptors;
use crate::service::domain::runtime::busy_guard::BusyGuard;
use crate::service::domain::runtime::reflex_context_pack::collect_keywords;
use crate::service::domain::runtime::soma_business::reflex_brain::{
    ReflexBrainInput, ReflexPromptSeed,
};
use crate::service::domain::runtime::types::ThinkingOptions;
use crate::service::domain::runtime::types::config_resolve;
use common::constants::reply::is_no_reply_sentinel;
use common::enums::{AgentRuntimeMode, MessageRole, MessageType, ThinkingScene};
use common::error::{Result, err};

/// 指导正文送入 Prompt 前的 token 上限（防止一条巨消息撑爆旁路上下文）。
const MAX_GUIDANCE_TOKENS: usize = 4000;

/// 反射通路抢占等待上限：抢不到（全局静默沉淀中 / 本通路已有在飞 run）时等待释放，
/// 超时则中止本次思考（绝不无 guard 地并发跑同一通路）。
const REFLEX_LANE_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
const REFLEX_LANE_WAIT_INTERVAL: Duration = Duration::from_millis(200);

/// 触发本次旁路思考的来源消息身份（Final 自动回写用）。
///
/// 内部指导（退出复盘 / 调参）没有来源消息，传 `None`：Final 回写任务 owner
/// （`root_user_id`）。有来源时 Final 正文即答复，由 bridge 按来源角色投递。
#[derive(Debug, Clone)]
pub(crate) struct ReflexReplyTarget {
    pub from_id: String,
    pub from_role: MessageRole,
    pub message_type: MessageType,
    /// 回发时挂的 `reply_to_id`，让用户在会话里看到这是一条针对原消息的答复。
    pub reply_to_id: String,
}

impl ReflexReplyTarget {
    /// Final 是否需要回发给该来源。
    ///
    /// 与常规 Consumer 的静态路由同口径：哨兵 / 系统来源 / 自触发 / 知会类消息
    /// 都不回发；其余来源的 Final 正文即答复。
    pub(crate) fn needs_reply(&self, content: &str, agent_id: &str) -> bool {
        if content.trim().is_empty() || is_no_reply_sentinel(content) {
            return false;
        }
        if self.from_role == MessageRole::System || self.from_id == agent_id {
            return false;
        }
        !matches!(
            self.message_type,
            MessageType::AgentNotify | MessageType::TaskCompleted | MessageType::TaskPendingReview
        )
    }
}

/// 一次旁路思考的输入包：正文 + 任务上下文 + 场景词 + 增量收件箱。
/// 收成值对象避免 `run_reflex_guidance_impl` 参数超过 clippy 上限。
pub(crate) struct ReflexGuidanceInput<'a> {
    pub guidance: &'a str,
    /// 由上层编排用 HR domain 加载的 Agent（含 tools + skills）。
    ///
    /// ⚠️ 不能在这里退回 `RuntimeDomainImpl.agent_dal`：DAL 的 `get_agent` 不处理
    /// `with_tools/with_skills`，会静默产出 0 工具的 Agent，模型只能把工具调用写成
    /// 纯文本。装配必须走 HR domain，由调用方作为参数传入（域之间只通过参数交互）。
    pub agent: crate::models::agent::Agent,
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub inbox: Option<&'a super::reflex_inbox::ReflexInbox>,
    pub scene: ReflexPromptScene,
    /// 本次旁路思考的轨迹 run_id。
    ///
    /// ⚠️ 必须每次唯一：轨迹查询按 `(agent_id, run_id, scene)` 合并，用常量会把
    /// 同一个 Agent 的历次指导并成一条 run，轮次无限累加。
    pub run_id: &'a str,
    /// 当帧视觉输入（游戏画面等）：作为多模态 part 注入当前消息。
    pub images: &'a [crate::models::cortex_types::ImagePart],
    /// 外部指导的真实触发消息 ID：生命周期据此登记 Busy 的 `current_message_id`，
    /// 撤回该消息可按消息反查到正在思考的 Agent；内部复盘 / 调参传 None。
    pub busy_message_id: Option<&'a str>,
}

impl RuntimeDomainImpl {
    /// 跑一次 Reflex 场景的旁路思考（Soma `Lane::ReflexBrain`）。
    ///
    /// 产物文件由 Agent 经 FS 工具写到固定锚点、经产物工具注册为任务产物；
    /// 框架不手写产物，也不从 Final 兜底写入。
    ///
    /// 返回 Final 正文交给 bridge 回写触发者（`None` = 未产出 Final / 内部指令
    /// 无需回写）。回写判定与投递不放在思考链路里，保持「思考只产出结论」。
    pub(crate) async fn run_reflex_guidance_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        input: ReflexGuidanceInput<'_>,
    ) -> Result<Option<String>> {
        let ReflexGuidanceInput {
            guidance,
            agent,
            project_id,
            task_id,
            inbox,
            scene,
            run_id,
            images,
            busy_message_id,
        } = input;
        let guidance = crate::pkg::tokens::truncate_to_tokens(guidance, MAX_GUIDANCE_TOKENS, "…");
        if guidance.trim().is_empty() {
            return Ok(None);
        }

        // 反射通路独立 Busy 槽：本 run 只抢反射通路的槽，不碰常规通路。
        // 道内串行（idle 才抢得到）；全局 Resting（沉淀）期间抢不到时等待释放，
        // 超时则中止本次思考，绝不无 guard 并发跑同一通路。
        let busy_id = busy_message_id.map(str::to_string).unwrap_or_else(|| {
            match scene {
                ReflexPromptScene::Review => REFLEX_REVIEW_BUSY_ID,
                ReflexPromptScene::Guidance => REFLEX_GUIDANCE_BUSY_ID,
            }
            .to_string()
        });
        let mgr = AgentRuntimeStateManager::global();
        let deadline = tokio::time::Instant::now() + REFLEX_LANE_WAIT_TIMEOUT;
        loop {
            if mgr.try_set_busy_in(
                agent_id,
                AgentRuntimeMode::Reflex,
                &busy_id,
                Some(task_id),
                Some(project_id),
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
        let _scene_busy = BusyGuard::for_lane(agent_id.to_string(), AgentRuntimeMode::Reflex);

        self.execute_reflex_brain(
            ctx,
            agent_id,
            guidance,
            agent,
            project_id,
            task_id,
            inbox.cloned(),
            scene,
            run_id,
            images,
        )
        .await
    }

    /// 准备素材并交给 Soma 反射旁路会话执行
    #[allow(clippy::too_many_arguments)]
    async fn execute_reflex_brain(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        guidance: String,
        agent: Agent,
        project_id: &str,
        task_id: &str,
        inbox: Option<crate::service::domain::runtime::reflex_inbox::ReflexInbox>,
        scene: ReflexPromptScene,
        run_id: &str,
        images: &[crate::models::cortex_types::ImagePart],
    ) -> Result<Option<String>> {
        // 1. 装配 Brain（内部解析 ModelProvider），并把补充后的 ctx 写回
        let mut agent = agent;
        let ctx = self.wake_agent_brain(ctx, &mut agent).await?;

        // 2. 反射专属上下文：产物索引 + 技能索引 + 同上下文消息与记忆
        let artifact = load_artifact_snapshot(&ctx, agent_id, project_id, task_id).await;
        let artifact_index = artifact
            .as_ref()
            .map(|a| a.render_index())
            .unwrap_or_default();
        let (skill_names, skill_index) = {
            let selected = selected_reflex_skills(&agent, artifact.as_ref());
            let names: Vec<String> = selected.iter().map(|s| s.name().to_string()).collect();
            let index = reflex_skill_index(&selected);
            (names, index)
        };
        let keywords = collect_keywords(
            artifact
                .as_ref()
                .map(|a| a.game_name.as_str())
                .unwrap_or_default(),
            &skill_names,
            &guidance,
        );
        let pack = self
            .collect_reflex_context_pack(&ctx, agent_id, project_id, task_id, &keywords)
            .await;

        // 3. 项目 / 任务实体：让 base 渲染真实上下文；失败只降级为不带实体
        let project = crate::service::dal::project::dal()
            .find_by_id(ctx.clone(), project_id)
            .await
            .ok()
            .flatten();
        let task = crate::service::dal::task::dal()
            .find_by_id(ctx.clone(), task_id)
            .await
            .ok()
            .flatten();
        let options = ThinkingOptions {
            scene: ThinkingScene::Reflex,
            project,
            task,
            ..Default::default()
        };
        // 构造仅用于 Prompt 公共区块渲染的最小指导消息
        let message = reflex_guidance_message(agent_id, &guidance);

        // 4. 公共 base 素材只取一次，溢出压缩回环复用同一份素材重建 prompt
        let skills: Vec<SkillPo> = agent.skills().iter().map(|s| s.po.clone()).collect();
        let seed = ReflexPromptSeed {
            pack,
            artifact_index,
            skill_index,
            skills,
        };

        // 5. 场景工具集：FS 写锚点 + 产物注册 + 项目任务上下文 + 神经工具
        let tool_descriptors = build_scene_tool_descriptors(&agent, ThinkingScene::Reflex);
        let tools: Vec<Tool> = agent
            .tools()
            .iter()
            .filter(|t| ThinkingScene::Reflex.is_tool_allowed(&t.po.get_tags()))
            .cloned()
            .collect();
        let max_rounds = config_resolve::max_thinking_rounds(&agent);

        let input = ReflexBrainInput {
            domain: Arc::new(self.clone()),
            ctx,
            agent: Arc::new(agent),
            message,
            options,
            run_id: run_id.to_string(),
            tool_descriptors,
            tools,
            inbox,
            max_rounds,
            scene,
            guidance,
            project_id: project_id.to_string(),
            task_id: task_id.to_string(),
            images: images.to_vec(),
            seed,
        };
        crate::service::domain::runtime::soma_business::reflex_brain::run_guidance(input).await
    }
}

/// 读取已有 Reflex 产物：任务产物是权威源，新任务尚未发布时回退工作区暂存。
async fn load_artifact_snapshot(
    ctx: &RequestContext,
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

/// 本次参与快判的技能：产物声明优先，未声明时用 Agent 已安装技能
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

/// 已装 Reflex 技能的 name / id 索引（复盘写回用）
fn reflex_skill_index(skills: &[&Skill]) -> String {
    let mut out = String::new();
    for skill in skills {
        out.push_str(&format!("- {}（id: {}）\n", skill.name(), skill.po.id));
    }
    out
}

/// 构造仅用于 Prompt 公共区块渲染的最小指导消息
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

#[cfg(test)]
mod tests {
    use super::*;

    fn target(role: MessageRole, from_id: &str, message_type: MessageType) -> ReflexReplyTarget {
        ReflexReplyTarget {
            from_id: from_id.to_string(),
            from_role: role,
            message_type,
            reply_to_id: "msg-1".to_string(),
        }
    }

    /// Final 回写判定与常规 Consumer 静态路由同口径：哨兵独占全文才吞，
    /// 正文里提到「无需回复」仍是合法答复。
    #[test]
    fn final_reply_respects_sentinel() {
        let user = target(MessageRole::User, "user-1", MessageType::Text);
        assert!(user.needs_reply("已按新规则更新产物，下一帧开始执行", "agent-1"));
        assert!(user.needs_reply("这条消息无需回复，但我还有个问题", "agent-1"));
        assert!(!user.needs_reply("NO_REPLY", "agent-1"));
        assert!(!user.needs_reply("**无需回复**。", "agent-1"));
        assert!(!user.needs_reply("   ", "agent-1"));
    }

    /// 系统来源 / 自触发 / 知会类消息不回发，避免自唤醒循环与空洞转发。
    #[test]
    fn final_reply_respects_source_rules() {
        assert!(
            !target(MessageRole::System, "system", MessageType::Text)
                .needs_reply("巡检结论", "agent-1")
        );
        assert!(
            !target(MessageRole::User, "agent-1", MessageType::Text)
                .needs_reply("自触发", "agent-1")
        );
        assert!(
            !target(MessageRole::Agent, "agent-2", MessageType::AgentNotify)
                .needs_reply("知会", "agent-1")
        );
        assert!(
            !target(MessageRole::Agent, "agent-2", MessageType::TaskCompleted)
                .needs_reply("完成回执", "agent-1")
        );
        assert!(
            target(MessageRole::Agent, "agent-2", MessageType::Text)
                .needs_reply("结论已同步", "agent-1")
        );
    }
}
