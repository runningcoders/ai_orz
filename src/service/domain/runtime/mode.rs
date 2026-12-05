//! Runtime 运行模式切换（Domain 单点）
//!
//! `mode` 与 `state` 正交：这里翻状态位并调用 `ReflexHost` 启停常驻会话，
//! 不抢占 Busy、不取消正在跑的思考。会话由 `ReflexHost` 独占持有，handler 不碰；
//! 状态位与会话生命周期在这一个 Domain 入口里成对变更，避免前端看到模式却没循环。

use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::reflex::ReflexHost;
use crate::service::domain::runtime::RuntimeDomainImpl;
use common::enums::AgentRuntimeMode;
use common::error::{Result, err};

/// 模式切换结果（幂等：重复设置返回 `Unchanged` 而非错误）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeModeOutcome {
    Entered,
    Exited,
    Unchanged(AgentRuntimeMode),
}

impl RuntimeModeOutcome {
    /// 切换后的实际模式
    pub fn mode(&self) -> AgentRuntimeMode {
        match self {
            Self::Entered => AgentRuntimeMode::Reflex,
            Self::Exited => AgentRuntimeMode::Standard,
            Self::Unchanged(mode) => *mode,
        }
    }
}

impl RuntimeDomainImpl {
    /// 进入反射模式：存在性校验 → 确保会话 → 翻转正交状态位。
    ///
    /// 先起会话再翻 mode：任何时刻看到 `mode=Reflex` 都能指望 session 已存在，
    /// 窗口内先到的消息仍走常规链路（天然回退），不会投给一个不存在的会话。
    pub(crate) async fn enter_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        // 首次进入才分配 project/task：重复进入是幂等的，不该堆新任务。
        // 已有会话但循环意外死亡时，context 仍留在宿主里，监督者重建不会丢绑定。
        let already =
            AgentRuntimeStateManager::global().get_mode(agent_id) == AgentRuntimeMode::Reflex;
        let binding = if already {
            None
        } else {
            Some(self.bind_reflex_context(&ctx, agent_id).await?)
        };
        let project_id = binding.as_ref().map(|b| b.project_id.clone());
        let task_id = binding.as_ref().map(|b| b.task_id.clone());
        let started = ReflexHost::global().ensure_started_with(agent_id, binding);
        let changed = AgentRuntimeStateManager::global().enter_reflex(agent_id);
        // 首次/重新进入时先载入现有产物：快照刷新已改为事件驱动，进程重启后
        // 不会再有「轮询发现文件存在」这次机会，这里补一次初始加载（幂等，内容没变不替换）。
        // 放在 enter_reflex 之后：加载失败的通知只发给「当前处于反射模式」的 Agent。
        // 有任务上下文时按任务产物加载（权威源），否则回退工作区暂存。
        match (&project_id, &task_id) {
            (Some(project_id), Some(task_id)) => {
                let scope = crate::models::reflex_artifact::ReflexArtifactScope {
                    project_id: project_id.clone(),
                    task_id: task_id.clone(),
                };
                ReflexHost::global()
                    .refresh_artifact_scoped(&ctx, agent_id, &scope)
                    .await;
            }
            _ => ReflexHost::global().refresh_artifact(&ctx, agent_id).await,
        }
        log_info!(
            &ctx,
            "enter_reflex",
            agent_id = %agent_id,
            changed = changed,
            started = started,
            project_id = ?project_id,
            task_id = ?task_id,
            "会话宿主已确保启动并绑定任务上下文，反射模式状态位已设置"
        );

        Ok(if changed {
            RuntimeModeOutcome::Entered
        } else {
            RuntimeModeOutcome::Unchanged(AgentRuntimeMode::Reflex)
        })
    }

    /// 退出反射模式：先清状态位 → 再停会话，不取消慢通道思考。
    ///
    /// 清位在前形成**明确回退语义**：此后未消费的消息按 `mode=Standard` 走常规唤醒；
    /// 清位前已改道进 reflex 的信号不回放（快通道允许丢），丢弃由 output 事件留痕。
    pub(crate) async fn exit_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        let changed = AgentRuntimeStateManager::global().exit_reflex(agent_id);
        // 会话绑定的 project/task 在 stop 里会被清除：先取出来给退出复盘锚定归属。
        let binding = ReflexHost::global().context(agent_id);
        // 关键帧句柄也必须在 stop 前取：停机后会话被移除，复盘就看不到本次对局历史。
        let key_frames = ReflexHost::global().key_frames(agent_id);
        let stopped = ReflexHost::global().stop(agent_id).await;
        // 退出复盘：给异步大脑发一条用户消息，写明要它做的事（把本次经验整体
        // 复盘、写回技能与知识图谱）。走与实时指导同一个流式锚点——已在跑的思考
        // 会把这条追加进下一轮，没在跑就起一个 worker；退出状态不打断已启动思考。
        if changed {
            let review_ctx = review_ctx_for_agent(agent_id, binding.as_ref());
            ReflexHost::global().enqueue_guidance_with_frames(
                &review_ctx,
                agent_id,
                crate::pkg::reflex::GuidanceItem::inline(
                    EXIT_REVIEW_GUIDANCE,
                    binding
                        .as_ref()
                        .map(|b| b.project_id.as_str())
                        .unwrap_or(""),
                    binding.as_ref().map(|b| b.task_id.as_str()).unwrap_or(""),
                ),
                key_frames,
            );
        }
        log_info!(
            &ctx,
            "exit_reflex",
            agent_id = %agent_id,
            changed = changed,
            stopped = stopped,
            "模式位已清除（后续消息回退常规唤醒），反射会话已停机，退出复盘已入队"
        );

        Ok(if changed {
            RuntimeModeOutcome::Exited
        } else {
            RuntimeModeOutcome::Unchanged(AgentRuntimeMode::Standard)
        })
    }

    /// 与 `cancel_thinking` 同口径：只校验存在性，不设关系门。
    /// 静默接受拼错的 id 会让调用方以为切换成功，故必须显式 `NotFound`。
    async fn ensure_agent_exists(&self, ctx: &RequestContext, agent_id: &str) -> Result<()> {
        if self
            .agent_dal
            .find_by_id(ctx.clone(), agent_id)
            .await?
            .is_none()
        {
            return Err(err!(NotFound, "Agent {} 不存在", agent_id));
        }
        Ok(())
    }
}

/// 退出 reflex 时给旁路大脑的复盘指令（作为一条"用户消息"进流式锚点）。
/// 与思考过程中的「贴补丁」分工：退出时做整体复盘、写回主干。
const EXIT_REVIEW_GUIDANCE: &str = "你已退出反射模式。请对本次 reflex 会话做一次整体复盘——\
它是及时反思的延伸，两步都要做：\
第一步先固化产物：把本次验证过的更好战术 / 打法思路 / 规则用 fs_write 覆盖写回 reflex/manual.md、\
reflex/game_manual.md、reflex/ruleset.json（写前先 fs_read 现有正文与本体校验），\
写完后重新用 register_artifact_from_path 注册 reflex/artifact.json 触发编译发布（任务产物才生效）；\
第二步再总结沉淀：结合三份产物与已装技能总结规律，把有效的打法与经验写回技能 skill.md，\
定稿的规则写回 reflex.ruleset.json，把可复用的抽象知识与关系写进知识图谱（ontology 工具）。\
规则集名不能以 builtin. 开头。\
最终回答给用户一份复盘报告：说明本次改了哪些产物 / 动作 / 战术、总结了哪些规律、沉淀了哪些知识与技能，\
不要在最终回答里重复输出索引 JSON（它已由 fs_write 落盘）。";

/// 退出复盘用的 System ctx：带 agent_id 与会话绑定的 user/project/task，
/// 供旁路大脑写技能与知识图谱时定位工作区与归档归属。
fn review_ctx_for_agent(
    agent_id: &str,
    binding: Option<&crate::pkg::reflex::ReflexContext>,
) -> RequestContext {
    let mut builder = RequestContext::builder()
        .caller_type(common::enums::CallerType::System)
        .agent_id(agent_id);
    if let Some(binding) = binding {
        builder = builder
            .user_id(binding.user_id.clone())
            .project_id(binding.project_id.clone())
            .task_id(binding.task_id.clone());
    }
    builder.build()
}
