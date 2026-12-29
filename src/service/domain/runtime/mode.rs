//! Runtime 运行模式切换（Domain 单点）
//!
//! `mode` 与 `state` 正交：这里翻状态位并调用 `ReflexHost` 启停每 Agent 的
//! Soma 常驻实例（反射通路），不抢占 Busy、不取消正在跑的思考。反射实例由
//! `ReflexHost` 独占持有，handler 不碰；状态位与实例生命周期在这一个 Domain
//! 入口里成对变更，避免前端看到模式却没循环。

use crate::pkg::RequestContext;
use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use crate::pkg::reflex::context::ReflexContext;
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::soma_business::ReflexHost;
use common::enums::{AgentRuntimeMode, AgentRuntimeState};
use common::error::{Result, err};

/// 模式切换结果（幂等：重复设置返回 `Unchanged` 而非错误）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeModeOutcome {
    Entered,
    Exited,
    Unchanged(AgentRuntimeMode),
    /// 已在反射模式、显式请求绑定到另一个任务：本次不做任何状态变更。
    /// 当前会话与运行时详情回给前端确认，走「先退出旧会话、再重进」的切换流程。
    SwitchRequired(ReflexSwitchConflict),
}

impl RuntimeModeOutcome {
    /// 切换后的实际模式（冲突分支仍停在 Reflex：本次没有做任何变更）
    pub fn mode(&self) -> AgentRuntimeMode {
        match self {
            Self::Entered | Self::SwitchRequired(_) => AgentRuntimeMode::Reflex,
            Self::Exited => AgentRuntimeMode::Standard,
            Self::Unchanged(mode) => *mode,
        }
    }
}

/// 切换被拦下时回显的「旧会话现场」（一次性展示用，不落库）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflexSwitchConflict {
    /// 当前反射会话绑定的项目 ID（无会话 / 未绑定时为 None）
    pub bound_project_id: Option<String>,
    /// 当前反射会话绑定的任务 ID
    pub bound_task_id: Option<String>,
    /// 当前 Agent 运行时状态（`idle` / `busy` / `resting`）
    pub runtime_state: String,
    /// 当前正在处理的消息 ID（仅 Busy 时有值）
    pub current_message_id: Option<String>,
    /// 运行时关联的任务 ID（慢通道上下文，可能与会话绑定不同）
    pub runtime_task_id: Option<String>,
    /// 运行时关联的项目 ID
    pub runtime_project_id: Option<String>,
    /// 请求切换到的目标项目 ID
    pub target_project_id: String,
    /// 请求切换到的目标任务 ID
    pub target_task_id: String,
}

impl ReflexSwitchConflict {
    /// 映射为对外 DTO（handler 不重复拼装字段）。
    pub fn to_dto(&self) -> common::api::ReflexSwitchInfo {
        common::api::ReflexSwitchInfo {
            bound_project_id: self.bound_project_id.clone(),
            bound_task_id: self.bound_task_id.clone(),
            runtime_state: self.runtime_state.clone(),
            current_message_id: self.current_message_id.clone(),
            runtime_task_id: self.runtime_task_id.clone(),
            runtime_project_id: self.runtime_project_id.clone(),
            target_project_id: self.target_project_id.clone(),
            target_task_id: self.target_task_id.clone(),
        }
    }
}

/// 解析进入反射模式时显式传入的任务上下文。
///
/// 只有 project/task 同时为 `Some` 且都非空才算「显式指定」；缺一、空串都按
/// 「未指定」处理，避免半绑定导致产物归到错误的项目/任务。
fn explicit_reflex_context<'a>(
    project_id: Option<&'a str>,
    task_id: Option<&'a str>,
) -> Option<(&'a str, &'a str)> {
    project_id
        .zip(task_id)
        .filter(|(p, t)| !p.is_empty() && !t.is_empty())
}

/// 是否需要走「先退出再重进」的切换流程。
///
/// 三条件同时满足才拦：已在 Reflex、显式指定 project/task、目标与当前绑定不同。
/// 同一任务重复点击保持幂等（返回 `Unchanged`），不打扰用户；无显式上下文沿用
/// 老语义（Agent 工具自切 / workspace 深链重复进入都不重绑）。
///
/// ⚠️ 直接重绑会丢掉旧会话的关键帧、上下文预算与产物快照——切换流程目前只有
/// 「退出 → 重进」一条，所以宁可拦下让用户确认，也不静默覆盖。
fn needs_mode_switch(
    explicit: Option<(&str, &str)>,
    already: bool,
    current: Option<&ReflexContext>,
) -> bool {
    if !already {
        return false;
    }
    let Some((project_id, task_id)) = explicit else {
        return false;
    };
    !current.is_some_and(|c| c.project_id == project_id && c.task_id == task_id)
}

/// 运行时状态的前端展示标签（与 `RuntimeStatusResponse.state` 同口径）。
fn runtime_state_label(state: &AgentRuntimeState) -> &'static str {
    match state {
        AgentRuntimeState::Idle => "idle",
        AgentRuntimeState::Resting => "resting",
        AgentRuntimeState::Busy => "busy",
    }
}

impl RuntimeDomainImpl {
    /// 进入反射模式：存在性校验 → 切换冲突判定 → 确保会话 → 翻转正交状态位。
    ///
    /// 先起会话再翻 mode：任何时刻看到 `mode=Reflex` 都能指望 session 已存在，
    /// 窗口内先到的消息仍走常规链路（天然回退），不会投给一个不存在的会话。
    ///
    /// 上下文绑定语义：
    /// - 未传（Agent 卡片 / 工具自切 / workspace 深链）：首次进入才分配 project/task，
    ///   重复进入幂等不重绑（不堆新任务）。
    /// - 成对传入 project/task（任务卡片快捷进入）：未在 Reflex 时直接复用该任务
    ///   上下文，不新建宿主任务；**已在 Reflex 且目标不同则拦下**，返回
    ///   [`RuntimeModeOutcome::SwitchRequired`] 并带上旧会话现场，由前端确认是否
    ///   先退出旧会话再重进。当前唯一可用的切换流程就是「退出 → 重进」，静默
    ///   重绑会丢掉旧会话的关键帧 / 上下文预算 / 产物快照。
    /// - 已在 Reflex 且目标与当前绑定相同：幂等返回 `Unchanged`，不弹窗打扰。
    pub(crate) async fn enter_reflex_impl(
        &self,
        ctx: RequestContext,
        agent_id: &str,
        explicit_project_id: Option<&str>,
        explicit_task_id: Option<&str>,
        task_title: Option<&str>,
    ) -> Result<RuntimeModeOutcome> {
        self.ensure_agent_exists(&ctx, agent_id).await?;

        // 显式上下文须成对且非空，否则按「未指定」处理（避免半绑定）。
        let explicit = explicit_reflex_context(explicit_project_id, explicit_task_id);
        let mgr = AgentRuntimeStateManager::global();
        let already = mgr.get_mode(agent_id) == AgentRuntimeMode::Reflex;
        let current = ReflexHost::global().context(agent_id);

        // 切换冲突：只在「已在 Reflex + 显式不同任务」时拦。不碰会话、不碰状态位，
        // 把旧会话与运行时现场交给前端弹窗；用户选「退出」后自己重新点击即可。
        if needs_mode_switch(explicit, already, current.as_ref()) {
            let (target_project_id, target_task_id) =
                explicit.expect("needs_mode_switch 已校验显式上下文");
            let (runtime_state, current_message_id, runtime_task_id, runtime_project_id) =
                match mgr.get(agent_id) {
                    Some(info) => {
                        let snap = info.focus_snapshot();
                        (
                            runtime_state_label(&snap.state).to_string(),
                            snap.current_message_id,
                            snap.task_id,
                            snap.project_id,
                        )
                    }
                    None => ("idle".to_string(), None, None, None),
                };
            return Ok(RuntimeModeOutcome::SwitchRequired(ReflexSwitchConflict {
                bound_project_id: current.as_ref().map(|c| c.project_id.clone()),
                bound_task_id: current.as_ref().map(|c| c.task_id.clone()),
                runtime_state,
                current_message_id,
                runtime_task_id,
                runtime_project_id,
                target_project_id: target_project_id.to_string(),
                target_task_id: target_task_id.to_string(),
            }));
        }

        let binding = if let Some((project_id, task_id)) = explicit {
            let user_id = ctx
                .user_id()
                .cloned()
                .unwrap_or_else(|| "system".to_string());
            let organization_id = ctx.organization_id().cloned().unwrap_or_default();
            Some(
                ReflexContext::new(project_id, task_id, user_id)
                    .with_organization_id(organization_id),
            )
        } else if already {
            None
        } else {
            Some(self.bind_reflex_context(&ctx, agent_id, task_title).await?)
        };
        let project_id = binding.as_ref().map(|b| b.project_id.clone());
        let task_id = binding.as_ref().map(|b| b.task_id.clone());
        let started = ReflexHost::global().ensure_started_with(agent_id, binding);
        // 反射进入即锁定上下文：随状态位一并写入 task/project，供 runtime-status
        // 在空闲期也回显关联项目/任务（工作台据此常驻展示）。已在 Reflex 时
        // manager 内部不覆盖锁定值（同任务幂等 / 换任务已被 switch_required 拦下）。
        let changed = AgentRuntimeStateManager::global().enter_reflex(
            agent_id,
            task_id.as_deref(),
            project_id.as_deref(),
        );
        // 首次/重新进入时先载入现有产物：快照刷新已改为事件驱动，进程重启后
        // 不会再有「轮询发现文件存在」这次机会，这里补一次初始加载（幂等，内容没变不替换）。
        // ⚠️ 入口加载走静默失败：首次尚无产物是正常初始态，不自动拉起大脑思考；
        // 运行期产物更新失败仍由事件消费者路径通知大脑修正。
        let scope = match (&project_id, &task_id) {
            (Some(project_id), Some(task_id)) => {
                Some(crate::models::reflex_artifact::ReflexArtifactScope {
                    project_id: project_id.clone(),
                    task_id: task_id.clone(),
                })
            }
            _ => None,
        };
        ReflexHost::global()
            .refresh_artifact_on_entry(&ctx, agent_id, scope.as_ref())
            .await;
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
        let stopped = ReflexHost::global().stop(agent_id).await;
        // 退出复盘：给异步大脑发一条用户消息，写明要它做的事（把本次经验整体
        // 复盘、写回技能与知识图谱）。走与实时指导同一个流式锚点——已在跑的思考
        // 会把这条追加进下一轮，没在跑就起一个 worker；退出状态不打断已启动思考。
        if changed {
            let review_ctx = review_ctx_for_agent(agent_id, binding.as_ref());
            // 会话绑定可能缺失/来自无组织信息的恢复会话：用退出请求 ctx 兜底，
            // 否则复盘回复落库 organization_id 仍为空，刷新后不可见。
            let review_ctx = if review_ctx.organization_id().is_none() {
                review_ctx
                    .to_builder()
                    .try_organization_id(ctx.organization_id().cloned())
                    .build()
            } else {
                review_ctx
            };
            ReflexHost::global().enqueue_guidance(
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
const EXIT_REVIEW_GUIDANCE: &str = "你已退出专注模式。请对本次 reflex 会话做一次整体复盘——\
它是及时反思的延伸，两步都要做：\
第一步先固化产物：把本次验证过的更好战术 / 打法思路 / 决策逻辑用 fs_write 覆盖写回 reflex/manual.md、\
reflex/game_manual.md、reflex/script.rhai（写前先 fs_read 现有正文与本体校验），\
写完后重新用 register_artifact_from_path 注册 reflex/artifact.json 触发编译发布（任务产物才生效）；\
第二步再总结沉淀：结合四份产物与已装技能总结规律，把有效的打法与经验写回技能 skill.md，\
定稿的决策脚本写回技能 reflex.script.rhai（框架会先编译、再落脚本资产并自动回写 reflex.script 声明），\
把可复用的抽象知识与关系写进知识图谱（ontology 工具）。\
新逻辑一律写脚本，不要新建规则集。\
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
        if !binding.organization_id.is_empty() {
            builder = builder.organization_id(binding.organization_id.clone());
        }
    }
    builder.build()
}

#[cfg(test)]
#[path = "mode_tests.rs"]
mod tests;
