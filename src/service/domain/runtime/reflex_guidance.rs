//! 反射旁路大脑：一次 `ThinkingScene::Reflex` 场景的唤醒
//!
//! 与 `awakening` / `legacy_settle` / `intent_analyze` 平级的一组 domain 实现。
//! 本文件只负责「场景编排」：Reflex 场景词 + 指导消息 + 最终文本产物解析；
//! 产物文件由 Agent 自己经 FS 工具写、经产物工具注册为任务产物，框架不手写。
//! 真正的能力来自共享思考底座（`fill_prompt_base` / `build_scene_tool_descriptors`
//! / `init_think_runtime_and_policy` / `run_think_loop`），一处实现、多处复用。
//!
//! ⚠️ 产物是**编译产物**（索引 + 三份文件）：索引给 game_id / skills 与 build 号，
//! 三份文件是 manual.md（战术理念）/ game_manual.md（操作全集）/ ruleset.json（规则树）。
//! 产物正文**不进 Prompt**——只注入编号 + 相对路径，大脑需要时自己 `fs_read`；改产物
//! 即 `fs_write` 覆盖（贴补丁），写完下一帧快通道直接加载。快判侧由 `reflex_decision.rs`
//! 优先读产物内联树，无树才回退技能三表。一个 Agent 同一时刻只服务一款游戏。
//!
//! ⚠️ 思考过程中大脑可用 ontology 工具读图谱 / 读本体提升认知、校验动作合法性；
//! 退出复盘时写回技能（self_evolution）与知识图谱（ontology 写工具）。
//!
//! ⚠️ 流式追加：连发的多条指导不各起一个思考，而是进同一 `GuidanceStream` 锚点，
//! 由单 worker 跑一次思考图、每轮 LLM 前 drain 注入（见 `run_think`）；不查 messages
//! 表——信号已经过 reflex session 规划。宿主 `enqueue_guidance` 负责单飞与接力，
//! 退出状态不打断已启动的思考，复盘消息也走同一锚点。
//!
//! 入口：`RuntimeAwakening::run_reflex_guidance` → `run_reflex_guidance_impl`。

use crate::models::message::{Message, MessagePo};
use crate::models::prompt_builder::{ReflexPromptInput, ReflexPromptScene};
use crate::models::reflex_artifact::{
    REFLEX_ARTIFACT_FS_PATH, REFLEX_ARTIFACT_SOURCE_PATH, ReflexArtifact, artifact_path,
};
use crate::models::skill::{Skill, SkillPo};
use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::service::domain::runtime::RuntimeAwakening;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::awakening::{
    PromptBaseInput, build_scene_tool_descriptors, fill_prompt_base, init_think_runtime_and_policy,
};
use crate::service::domain::runtime::busy_guard::BusyGuard;
use crate::service::domain::runtime::types::{ThinkLoopParams, ThinkLoopResult, ThinkingOptions};
use common::enums::{MessageRole, MessageType, ThinkingScene};
use common::error::{Result, err};

/// 指导正文送入 Prompt 前的长度上限（防止一条巨消息撑爆旁路上下文）。
const MAX_GUIDANCE_CHARS: usize = 4000;

/// 复盘期间占用 Busy 时使用的占位消息 ID（`current_message_id` 必须有值）。
/// 仅用于「取消/撤回按消息反查」，不会与真实消息 ID 冲突。
const REFLEX_REVIEW_BUSY_ID: &str = "reflex-review";

/// 一次旁路思考的输入包：正文 + 任务上下文 + 场景词 + 增量收件箱。
/// 收成值对象避免 `run_reflex_guidance_impl` 参数超过 clippy 上限。
pub(crate) struct ReflexGuidanceInput<'a> {
    pub guidance: &'a str,
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub inbox: Option<&'a super::reflex_inbox::ReflexInbox>,
    pub scene: ReflexPromptScene,
    /// 本次旁路思考的轨迹 run_id。
    ///
    /// ⚠️ 必须每次唯一：轨迹查询按 `(agent_id, run_id, scene)` 合并，用常量会把
    /// 同一个 Agent 的历次指导并成一条 run，轮次无限累加。
    pub run_id: &'a str,
}

impl RuntimeDomainImpl {
    /// 跑一次 Reflex 场景的思考图，校验最终文本里的 JSON 产物。
    ///
    /// 产物文件由 Agent 经 FS 工具写到固定锚点、经产物工具注册为任务产物；
    /// 这里只解析 Final 里的同一份 JSON 作为结构化确认，不再手写文件。
    pub(crate) async fn run_reflex_guidance_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        input: ReflexGuidanceInput<'_>,
    ) -> Result<()> {
        let ReflexGuidanceInput {
            guidance,
            project_id,
            task_id,
            inbox,
            scene,
            run_id,
        } = input;
        let guidance: String = guidance.chars().take(MAX_GUIDANCE_CHARS).collect();
        if guidance.trim().is_empty() {
            return Ok(());
        }

        // 复盘在「已退出反射模式」后运行，会和常规唤醒争同一个 Agent 的思考资源。
        // 复盘期间占用 Busy：常规唤醒的 try_set_busy 会被拒、消息留在队列等复盘结束；
        // 循环退出（含 ? 提前返回 / panic）时 guard drop → 清 think_runtime 并置 Idle。
        // 已在 Busy / Resting 时不抢占：状态由原持有者收尾，复盘仍照常跑（退出不打断）。
        let _review_busy = (scene == ReflexPromptScene::Review
            && AgentRuntimeStateManager::global().try_set_busy(
                agent_id,
                REFLEX_REVIEW_BUSY_ID,
                Some(task_id),
                Some(project_id),
            ))
        .then(|| BusyGuard::new(agent_id.to_string()));

        // 1. 加载 Agent（含工具 + 技能）；场景白名单放通 FS / 产物 / 项目任务 / 神经工具
        let fetch = crate::service::dal::agent::AgentFetchOptions {
            with_tools: Some(true),
            with_skills: Some(true),
            ..Default::default()
        };
        let mut agent = self
            .agent_dal
            .get_agent(ctx.clone(), agent_id, fetch)
            .await?
            .ok_or_else(|| err!(NotFound, "reflex brain: agent {} not found", agent_id))?;

        // 2. 装配 Brain（内部解析 ModelProvider）
        let ctx = self.wake_agent_brain(ctx.clone(), &mut agent).await?;

        // 3. 反射专属上下文：编译产物**索引**（build 号 + game/skills + 三份路径，
        //    不含正文/规则树）+ 已装技能 name/id 索引 + 同上下文消息与记忆。
        //    产物正文按需 fs_read，Pass 给大脑的只有地址，认知靠 ontology 工具自查。
        let artifact = load_artifact_snapshot(agent_id).await;
        let artifact_index = artifact
            .as_ref()
            .map(|a| a.render_index())
            .unwrap_or_default();
        // 与快通道同一选技能口径：产物声明了 skills 就只列这些技能；首次配置才用
        // Agent 全量。只给 name/id（复盘写回用），不拼技能正文与规则集全文。
        let selected_skills = selected_reflex_skills(&agent, artifact.as_ref());
        let skill_names: Vec<String> = selected_skills
            .iter()
            .map(|s| s.name().to_string())
            .collect();
        let skill_index = reflex_skill_index(&selected_skills);
        let keywords = crate::service::domain::runtime::reflex_context_pack::collect_keywords(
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

        // 4. 项目 / 任务实体：让 base 渲染真实【项目上下文】【任务上下文】，
        //    不再只有两个 id 字符串。失败只降级为不带实体，不影响思考链路。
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

        // 5. 公共 base：人设 + 技能 + 历史/项目/任务/词表/当前消息。
        //    ⚠️ 只在这里调一次 `skills()`：fill_prompt_base 内部也会注入，
        //    重复调用会让技能索引摘要出现两遍。
        let mut builder = self.prompt_builder(&agent);
        let skills: Vec<SkillPo> = agent.skills().iter().map(|s| s.po.clone()).collect();
        let guidance_msg = reflex_guidance_message(agent_id, &guidance);
        fill_prompt_base(
            builder.as_mut(),
            PromptBaseInput {
                ctx: &ctx,
                agent: &agent,
                message: &guidance_msg,
                options: &options,
                trace_id: "reflex-guidance",
                recent_memories: &pack.short_term,
                skills: &skills,
                compacted: None,
                past_memories: &[],
                message_thread: &pack.recent_messages,
                resource_lines: &[],
                vision_parts: &[],
            },
        )
        .await;

        let context_lines = pack.render_lines();
        let initial_messages = builder.build_reflex_initial_messages(ReflexPromptInput {
            scene,
            guidance: &guidance,
            fs_path: REFLEX_ARTIFACT_FS_PATH,
            source_path: REFLEX_ARTIFACT_SOURCE_PATH,
            project_id,
            task_id,
            artifact_index: &artifact_index,
            skill_index: &skill_index,
            context_lines: &context_lines,
        });

        // 4. 场景工具集：FS 写锚点 + 产物注册 + 项目任务上下文 + 神经工具
        let tool_descriptors = build_scene_tool_descriptors(&agent, ThinkingScene::Reflex);

        // 5. 跑思考图（独立 runtime / policy，不污染主路径）
        let (think_runtime, policy) =
            init_think_runtime_and_policy(&agent, ThinkingScene::Reflex, run_id);
        let mut params = ThinkLoopParams::new(
            ctx.clone(),
            &agent,
            ThinkingScene::Reflex,
            run_id,
            initial_messages,
            &tool_descriptors,
        )
        // 轮次 / 超时沿用 ThinkLoopParams::new 的 Agent 配置解析
        // （config_resolve::max_thinking_rounds / think_timeout_secs）：
        // 反思可能是战术战略总结、写脚本辅助，不在这里另设上限。
        .with_monitoring(&think_runtime, &policy);
        // 增量收件箱：思考期间落库的新指导由 run_think 每轮 LLM 前按游标查库注入，
        // 感知实时消息而不重起一次独立思考（信号只做唤醒，正文在 messages 表）。
        if let Some(inbox) = inbox {
            params = params.with_reflex_inbox(inbox);
        }
        // Final 是给用户看的报告（复盘报告 / 本次改动说明），由 run_think 内的
        // `publish_think_output` 事件展示。产物落地全靠思考循环里的工具调用完成：
        // `fs_write` 写三份正文 + 索引、`register_artifact_from_path` 注册。
        // ⚠️ 框架不从 Final 解析 JSON、不做任何兜底写入——避免替 Agent 包揽输出后的事。
        match self.run_think_loop(params).await? {
            ThinkLoopResult::Final { .. } => Ok(()),
            _ => Err(err!(Internal, "reflex brain 未产出 Final")),
        }
    }
}

/// 读取已有 Reflex 产物索引 + 算 build：增量指导 / 重新配置时让旁路大脑看到当前
/// 生效的 game_id / skills / build 号，避免把上一次的结论全忘掉。
///
/// 索引文件缺失 / 坏格式 → 视为首次配置。build 是 `serde(skip)` 的内存态，需读三份
/// 正文现算；这里只读来计算摘要，**正文不进任何 Prompt 结构**（`render_index` 只输出
/// 编号 + 路径）。逻辑与 `reflex_brain.rs::load` 保持一致，避免两处 build 口径漂移。
async fn load_artifact_snapshot(agent_id: &str) -> Option<ReflexArtifact> {
    let base = crate::config::get().base_data_path();
    let text = tokio::fs::read_to_string(artifact_path(&base, agent_id))
        .await
        .ok()?;
    let mut artifact = serde_json::from_str::<ReflexArtifact>(&text).ok()?;
    let mut files = Vec::with_capacity(crate::models::reflex_artifact::COMPILED_FILES.len());
    for filename in crate::models::reflex_artifact::COMPILED_FILES {
        files.push(
            tokio::fs::read_to_string(crate::models::reflex_artifact::compiled_path(
                &base, agent_id, filename,
            ))
            .await
            .unwrap_or_default(),
        );
    }
    artifact.build = crate::models::reflex_artifact::compute_build(&files[0], &files[1], &files[2]);
    Some(artifact)
}

/// 本次参与快判的技能：产物声明优先，未声明时（首次配置）用 Agent 已安装技能。
///
/// 与 `reflex_decision.rs` 按 `artifact.skills` 选技能的口径一致：大脑看到的技能索引
/// 就是快通道会加载规则集的那批技能，不会把无关技能塞进反思上下文。
fn selected_reflex_skills<'a>(
    agent: &'a crate::models::agent::Agent,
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
/// 规则树更是纯计算规则，只由引擎消费——大脑用的是它的结算结果（trace 里已有）。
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
